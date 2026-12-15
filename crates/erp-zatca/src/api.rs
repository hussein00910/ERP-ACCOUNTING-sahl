//! The Fatoora API: compliance CSID, compliance checks, production CSID,
//! clearance and reporting.

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Environment, Error, Signed};

/// A CSID: the certificate token and its secret, as ZATCA returns them.
#[derive(Clone, Debug, Deserialize)]
pub struct Csid {
    #[serde(rename = "requestID")]
    pub request_id: Value,
    #[serde(rename = "binarySecurityToken")]
    pub token: String,
    pub secret: String,
    #[serde(rename = "dispositionMessage", default)]
    pub disposition: Option<String>,
}

/// ZATCA's answer to an invoice: HTTP status and body.
#[derive(Clone, Debug)]
pub struct Answer {
    pub status: u16,
    pub body: Value,
}

impl Answer {
    /// The validation status: PASS, WARNING or ERROR.
    pub fn validation_status(&self) -> Option<&str> {
        self.body
            .pointer("/validationResults/status")
            .and_then(Value::as_str)
    }

    /// REPORTED / CLEARED / NOT_REPORTED / NOT_CLEARED.
    pub fn outcome(&self) -> Option<&str> {
        ["/clearanceStatus", "/reportingStatus"]
            .iter()
            .find_map(|p| self.body.pointer(p).and_then(Value::as_str))
    }

    /// Accepted: cleared or reported (with or without warnings).
    pub fn accepted(&self) -> bool {
        matches!(self.status, 200 | 202) && matches!(self.outcome(), Some("CLEARED" | "REPORTED"))
    }

    /// The cleared XML ZATCA stamped, decoded.
    pub fn cleared_xml(&self) -> Option<String> {
        let b64 = self.body.get("clearedInvoice")?.as_str()?;
        String::from_utf8(STANDARD.decode(b64).ok()?).ok()
    }
}

pub struct Client {
    http: reqwest::Client,
    base: String,
}

impl Client {
    pub fn new(env: Environment) -> Result<Self, Error> {
        Self::with_base(env.base_url())
    }

    pub fn with_base(base: String) -> Result<Self, Error> {
        // reqwest is built without a bundled crypto provider; use ring.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|e| Error::Network(e.to_string()))?;
        Ok(Self { http, base })
    }

    async fn post(
        &self,
        path: &str,
        auth: Option<(&str, &str)>,
        headers: &[(&str, &str)],
        body: Value,
    ) -> Result<Answer, Error> {
        let mut req = self
            .http
            .post(format!("{}{path}", self.base))
            .header("Accept", "application/json")
            .header("Accept-Version", "V2")
            .header("Accept-Language", "en")
            .json(&body);
        if let Some((user, pass)) = auth {
            req = req.basic_auth(user, Some(pass));
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| Error::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        let text = resp
            .text()
            .await
            .map_err(|e| Error::Network(e.to_string()))?;
        let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
        Ok(Answer { status, body })
    }

    fn csid(answer: Answer) -> Result<Csid, Error> {
        if answer.status != 200 {
            return Err(Error::Rejected {
                status: answer.status,
                body: answer.body,
            });
        }
        serde_json::from_value(answer.body.clone()).map_err(|_| Error::Rejected {
            status: answer.status,
            body: answer.body,
        })
    }

    /// Step 1: the compliance CSID for a CSR (PEM) and the OTP from the
    /// Fatoora portal.
    pub async fn compliance_csid(&self, csr_pem: &str, otp: &str) -> Result<Csid, Error> {
        let answer = self
            .post(
                "/compliance",
                None,
                &[("OTP", otp)],
                json!({ "csr": STANDARD.encode(csr_pem) }),
            )
            .await?;
        Self::csid(answer)
    }

    fn invoice_body(signed: &Signed) -> Value {
        json!({
            "invoiceHash": signed.hash,
            "uuid": signed.uuid,
            "invoice": STANDARD.encode(&signed.xml),
        })
    }

    /// Step 2: one compliance check, signed with the compliance CSID.
    pub async fn compliance_check(&self, csid: &Csid, signed: &Signed) -> Result<Answer, Error> {
        self.post(
            "/compliance/invoices",
            Some((&csid.token, &csid.secret)),
            &[],
            Self::invoice_body(signed),
        )
        .await
    }

    /// Step 3: the production CSID, once the compliance checks pass.
    pub async fn production_csid(&self, compliance: &Csid) -> Result<Csid, Error> {
        let id = match &compliance.request_id {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let answer = self
            .post(
                "/production/csids",
                Some((&compliance.token, &compliance.secret)),
                &[],
                json!({ "compliance_request_id": id }),
            )
            .await?;
        Self::csid(answer)
    }

    /// Clearance of a standard invoice (or note).
    pub async fn clear(&self, csid: &Csid, signed: &Signed) -> Result<Answer, Error> {
        self.post(
            "/invoices/clearance/single",
            Some((&csid.token, &csid.secret)),
            &[("Clearance-Status", "1")],
            Self::invoice_body(signed),
        )
        .await
    }

    /// Reporting of a simplified invoice (or note).
    pub async fn report(&self, csid: &Csid, signed: &Signed) -> Result<Answer, Error> {
        self.post(
            "/invoices/reporting/single",
            Some((&csid.token, &csid.secret)),
            &[("Clearance-Status", "0")],
            Self::invoice_body(signed),
        )
        .await
    }
}
