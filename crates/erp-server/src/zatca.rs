//! ZATCA e-invoicing phase 2: onboarding this server as an EGS unit and
//! sending each sale and sales return to ZATCA (clearance for standard
//! B2B invoices, reporting for simplified B2C ones).
//!
//! - `GET /zatca`: onboarding state and document counts (`settings.manage`).
//! - `POST /zatca/onboard`: new key and CSR, compliance CSID with the OTP,
//!   the compliance checks, then the production CSID (`settings.manage`).
//!   ZATCA's answers are returned as they came, step by step.
//! - `POST /invoices/{id}/zatca`: signs the invoice if it is not signed yet
//!   and sends it (`sales.post`).
//! - `POST /zatca/retry`: sends every signed document not accepted yet, in
//!   counter order (`sales.post`).
//!
//! Signing takes the next counter (ICV) and the previous document's hash
//! (PIH) under a row lock, so the chain never forks. A signed document is
//! never signed again: when ZATCA cannot be reached it stays `pending` and
//! the same XML is sent later.

use axum::{
    Json,
    extract::{Path, State, rejection::PathRejection},
};
use erp_zatca::{
    Certificate, CsrFields, DocumentType, Environment, FIRST_PREVIOUS_HASH, Line, Party,
    PrivateKey, Profile,
    api::{Answer, Client, Csid},
    samples,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    audit::audit, auth::AuthUser, company::Company, error::ApiError, json::ApiJson, state::AppState,
};

/// The solution name in the EGS serial number (SN `1-<solution>`).
const SOLUTION: &str = "SahlERP";

fn zatca_error(e: &erp_zatca::Error) -> ApiError {
    match e {
        erp_zatca::Error::Network(_) | erp_zatca::Error::Rejected { .. } => {
            ApiError::Conflict(e.code())
        }
        other => ApiError::Unprocessable(other.code()),
    }
}

/// A random (version 4) UUID.
fn new_uuid() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("the OS random generator works");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex::encode(b);
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// The ZATCA base URL: the environment's, unless `ZATCA_BASE_URL` points
/// elsewhere (tests use a local stand-in).
fn client(env: Environment) -> Result<Client, ApiError> {
    let made = match std::env::var("ZATCA_BASE_URL") {
        Ok(base) if !base.is_empty() => Client::with_base(base),
        _ => Client::new(env),
    };
    made.map_err(|e| {
        tracing::error!(error = %e, "ZATCA client");
        ApiError::Internal
    })
}

fn seller(c: &Company) -> Party {
    Party {
        name: c.name_ar.clone(),
        vat_number: c.vat_number.clone(),
        cr_number: c.cr_number.clone(),
        street: c.street.clone().unwrap_or_default(),
        building_no: c.building_no.clone().unwrap_or_default(),
        district: c.district.clone().unwrap_or_default(),
        city: c.city.clone().unwrap_or_default(),
        postal_code: c.postal_code.clone().unwrap_or_default(),
    }
}

async fn utc_now(pool: &sqlx::PgPool) -> Result<(String, String), ApiError> {
    Ok(sqlx::query_as(
        "SELECT to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD'),
                to_char(now() AT TIME ZONE 'UTC', 'HH24:MI:SS')",
    )
    .fetch_one(pool)
    .await?)
}

// ------------------------------------------------------------------ status

#[derive(sqlx::FromRow)]
struct EgsRow {
    environment: String,
    status: String,
    private_key_pem: String,
    egs_serial: String,
    common_name: String,
    invoice_types: String,
    production_token: Option<String>,
    production_secret: Option<String>,
    counter: i64,
    last_hash: String,
    onboarded_at: String,
}

macro_rules! select_egs {
    () => {
        "SELECT environment, status, private_key_pem, egs_serial, common_name, invoice_types,
                production_token,
                production_secret, counter, last_hash,
                to_char(onboarded_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS onboarded_at
         FROM zatca_egs WHERE id = 1"
    };
}

impl EgsRow {
    fn environment(&self) -> Environment {
        Environment::parse(&self.environment).unwrap_or(Environment::DeveloperPortal)
    }

    /// The production CSID, once onboarding finished.
    fn production(&self) -> Option<Csid> {
        Some(Csid {
            request_id: Value::Null,
            token: self.production_token.clone()?,
            secret: self.production_secret.clone()?,
            disposition: None,
        })
    }
}

#[derive(Serialize)]
pub struct StatusOut {
    onboarded: bool,
    environment: Option<String>,
    /// `compliance` (checks not all passed) or `ready`.
    status: Option<String>,
    common_name: Option<String>,
    egs_serial: Option<String>,
    invoice_types: Option<String>,
    onboarded_at: Option<String>,
    /// Documents signed so far (the last invoice counter value).
    counter: i64,
    pending: i64,
    cleared: i64,
    reported: i64,
    rejected: i64,
}

/// `GET /zatca`.
pub async fn status(
    user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<StatusOut>, ApiError> {
    user.authorize(&state.pool, "settings.manage").await?;
    let egs: Option<EgsRow> = sqlx::query_as(select_egs!())
        .fetch_optional(&state.pool)
        .await?;
    let counts: Vec<(String, i64)> =
        sqlx::query_as("SELECT status, COUNT(*) FROM zatca_documents GROUP BY status")
            .fetch_all(&state.pool)
            .await?;
    let count = |s: &str| counts.iter().find(|(k, _)| k == s).map_or(0, |(_, n)| *n);
    Ok(Json(StatusOut {
        onboarded: egs.as_ref().is_some_and(|e| e.status == "ready"),
        environment: egs.as_ref().map(|e| e.environment.clone()),
        status: egs.as_ref().map(|e| e.status.clone()),
        common_name: egs.as_ref().map(|e| e.common_name.clone()),
        egs_serial: egs.as_ref().map(|e| e.egs_serial.clone()),
        invoice_types: egs.as_ref().map(|e| e.invoice_types.clone()),
        onboarded_at: egs.as_ref().map(|e| e.onboarded_at.clone()),
        counter: egs.as_ref().map_or(0, |e| e.counter),
        pending: count("pending"),
        cleared: count("cleared"),
        reported: count("reported"),
        rejected: count("rejected"),
    }))
}

// -------------------------------------------------------------- onboarding

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OnboardIn {
    /// `developer-portal`, `simulation` or `core`.
    environment: String,
    /// From the Fatoora portal (the developer portal accepts 123345).
    otp: String,
    /// OU: the branch name. Defaults to the company name.
    branch_name: Option<String>,
    /// businessCategory: the industry. Defaults to "Trading".
    industry: Option<String>,
}

/// One step of onboarding, with ZATCA's answer when there was one.
#[derive(Serialize)]
struct Step {
    step: String,
    ok: bool,
    http_status: Option<u16>,
    validation_status: Option<String>,
    outcome: Option<String>,
    /// ZATCA's error and warning messages (code: message).
    messages: Vec<String>,
    error: Option<String>,
}

fn messages(body: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["errorMessages", "warningMessages"] {
        if let Some(list) = body
            .pointer(&format!("/validationResults/{key}"))
            .and_then(Value::as_array)
        {
            for m in list {
                out.push(format!(
                    "{}: {}",
                    m.get("code").and_then(Value::as_str).unwrap_or(""),
                    m.get("message").and_then(Value::as_str).unwrap_or("")
                ));
            }
        }
    }
    if let Some(list) = body.get("errors").and_then(Value::as_array) {
        for m in list {
            out.push(m.to_string());
        }
    }
    out
}

impl Step {
    fn answer(step: String, a: &Answer) -> Self {
        Self {
            step,
            ok: a.accepted(),
            http_status: Some(a.status),
            validation_status: a.validation_status().map(str::to_string),
            outcome: a.outcome().map(str::to_string),
            messages: messages(&a.body),
            error: None,
        }
    }

    fn failed(step: &str, e: &erp_zatca::Error) -> Self {
        let (status, msgs) = match e {
            erp_zatca::Error::Rejected { status, body } => (Some(*status), {
                let mut m = messages(body);
                if m.is_empty() {
                    m.push(body.to_string());
                }
                m
            }),
            _ => (None, Vec::new()),
        };
        Self {
            step: step.into(),
            ok: false,
            http_status: status,
            validation_status: None,
            outcome: None,
            messages: msgs,
            error: Some(match e {
                erp_zatca::Error::Network(m) => format!("{}: {m}", e.code()),
                other => other.code().to_string(),
            }),
        }
    }

    fn done(step: &str) -> Self {
        Self {
            step: step.into(),
            ok: true,
            http_status: Some(200),
            validation_status: None,
            outcome: None,
            messages: Vec::new(),
            error: None,
        }
    }
}

#[derive(Serialize)]
pub struct OnboardOut {
    /// `ready` when the production CSID was issued.
    status: String,
    environment: String,
    steps: Vec<Step>,
}

/// `POST /zatca/onboard`.
pub async fn onboard(
    user: AuthUser,
    State(state): State<AppState>,
    body: Result<ApiJson<OnboardIn>, ApiError>,
) -> Result<Json<OnboardOut>, ApiError> {
    user.authorize(&state.pool, "settings.manage").await?;
    let ApiJson(req) = body?;
    let env = Environment::parse(req.environment.trim())
        .ok_or(ApiError::Unprocessable("zatca_invalid_environment"))?;
    let otp = req.otp.trim().to_string();
    if otp.len() != 6 || !otp.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ApiError::Unprocessable("zatca_invalid_otp"));
    }
    let company = crate::company::load(&state.pool).await?;
    let seller = seller(&company);
    let (date, time) = utc_now(&state.pool).await?;

    // Check the seller data with a sample before asking ZATCA for anything.
    let probe = samples::sample(
        &seller,
        Profile::Simplified,
        DocumentType::Invoice,
        new_uuid(),
        1,
        FIRST_PREVIOUS_HASH.into(),
        &date,
        &time,
    );
    probe.validate().map_err(|e| zatca_error(&e))?;

    let vat = seller.vat_number.clone().unwrap_or_default();
    let egs_serial = format!(
        "1-{SOLUTION}|2-{}|3-{}",
        env!("CARGO_PKG_VERSION"),
        new_uuid()
    );
    let fields = CsrFields {
        common_name: format!("{SOLUTION}-{vat}"),
        egs_serial: egs_serial.clone(),
        vat_number: vat,
        branch_name: req
            .branch_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| company.name_ar.clone()),
        organization: company.name_ar.clone(),
        invoice_types: "1100".into(),
        address: [&seller.street, &seller.district, &seller.city]
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("، "),
        industry: req
            .industry
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Trading".into()),
    };
    let key = PrivateKey::generate();
    let csr_pem = erp_zatca::csr::build(&key, env, &fields).map_err(|e| zatca_error(&e))?;
    let api = client(env)?;
    let mut steps = Vec::new();

    let ccsid = match api.compliance_csid(&csr_pem, &otp).await {
        Ok(c) => c,
        Err(e) => {
            steps.push(Step::failed("compliance_csid", &e));
            return Ok(Json(OnboardOut {
                status: "failed".into(),
                environment: env.as_str().into(),
                steps,
            }));
        }
    };
    steps.push(Step::done("compliance_csid"));
    let ccert = Certificate::from_security_token(&ccsid.token).map_err(|e| zatca_error(&e))?;
    let request_id = match &ccsid.request_id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };

    // Keep the key and the compliance CSID before the checks, so a failed
    // check does not lose them. The hash chain carries over a re-onboarding.
    let mut tx = state.pool.begin().await?;
    sqlx::query(
        "INSERT INTO zatca_egs (id, environment, status, private_key_pem, csr_pem, egs_serial,
                               common_name, invoice_types, compliance_request_id,
                               compliance_token, compliance_secret, last_hash)
         VALUES (1, $1, 'compliance', $2, $3, $4, $5, $6, $7, $8, $9, $10)
         ON CONFLICT (id) DO UPDATE SET
            environment = EXCLUDED.environment, status = 'compliance',
            private_key_pem = EXCLUDED.private_key_pem, csr_pem = EXCLUDED.csr_pem,
            egs_serial = EXCLUDED.egs_serial, common_name = EXCLUDED.common_name,
            invoice_types = EXCLUDED.invoice_types,
            compliance_request_id = EXCLUDED.compliance_request_id,
            compliance_token = EXCLUDED.compliance_token,
            compliance_secret = EXCLUDED.compliance_secret,
            production_token = NULL, production_secret = NULL,
            onboarded_at = now(), updated_at = now()",
    )
    .bind(env.as_str())
    .bind(key.to_pem())
    .bind(&csr_pem)
    .bind(&egs_serial)
    .bind(&fields.common_name)
    .bind(&fields.invoice_types)
    .bind(&request_id)
    .bind(&ccsid.token)
    .bind(&ccsid.secret)
    .bind(FIRST_PREVIOUS_HASH)
    .execute(&mut *tx)
    .await?;
    audit(
        &mut tx,
        Some(user.id),
        "zatca.compliance_csid",
        "zatca",
        None,
        json!({ "environment": env.as_str(), "egs_serial": egs_serial }),
    )
    .await?;
    tx.commit().await?;

    // The compliance checks: every document type of both profiles. These
    // samples have their own little chain; it is not the invoices' chain.
    let mut all_passed = true;
    let mut pih = FIRST_PREVIOUS_HASH.to_string();
    let mut n = 0;
    for profile in [Profile::Standard, Profile::Simplified] {
        for doc in [
            DocumentType::Invoice,
            DocumentType::CreditNote,
            DocumentType::DebitNote,
        ] {
            n += 1;
            let name = format!(
                "compliance_{}_{}",
                if profile == Profile::Standard {
                    "standard"
                } else {
                    "simplified"
                },
                match doc {
                    DocumentType::Invoice => "invoice",
                    DocumentType::CreditNote => "credit_note",
                    DocumentType::DebitNote => "debit_note",
                }
            );
            let inv = samples::sample(
                &seller,
                profile,
                doc,
                new_uuid(),
                n,
                pih.clone(),
                &date,
                &time,
            );
            let signed = erp_zatca::sign(&inv, &ccert, &key, &format!("{date}T{time}"))
                .map_err(|e| zatca_error(&e))?;
            match api.compliance_check(&ccsid, &signed).await {
                Ok(a) => {
                    all_passed &= a.accepted();
                    steps.push(Step::answer(name, &a));
                }
                Err(e) => {
                    all_passed = false;
                    steps.push(Step::failed(&name, &e));
                }
            }
            pih = signed.hash;
        }
    }
    if !all_passed {
        return Ok(Json(OnboardOut {
            status: "compliance".into(),
            environment: env.as_str().into(),
            steps,
        }));
    }

    let pcsid = match api.production_csid(&ccsid).await {
        Ok(c) => c,
        Err(e) => {
            steps.push(Step::failed("production_csid", &e));
            return Ok(Json(OnboardOut {
                status: "compliance".into(),
                environment: env.as_str().into(),
                steps,
            }));
        }
    };
    Certificate::from_security_token(&pcsid.token).map_err(|e| zatca_error(&e))?;
    steps.push(Step::done("production_csid"));
    let mut tx = state.pool.begin().await?;
    sqlx::query(
        "UPDATE zatca_egs SET status = 'ready', production_token = $1, production_secret = $2,
                updated_at = now() WHERE id = 1",
    )
    .bind(&pcsid.token)
    .bind(&pcsid.secret)
    .execute(&mut *tx)
    .await?;
    audit(
        &mut tx,
        Some(user.id),
        "zatca.production_csid",
        "zatca",
        None,
        json!({ "environment": env.as_str(), "egs_serial": egs_serial }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(OnboardOut {
        status: "ready".into(),
        environment: env.as_str().into(),
        steps,
    }))
}

// ---------------------------------------------------------------- documents

#[derive(sqlx::FromRow)]
struct InvoiceRow {
    kind: String,
    number: i64,
    payment: String,
    invoice_date: String,
    memo: String,
    issue_date: String,
    issue_time: String,
    original_number: Option<i64>,
    party_name: Option<String>,
    party_vat: Option<String>,
    street: Option<String>,
    building_no: Option<String>,
    district: Option<String>,
    city: Option<String>,
    postal_code: Option<String>,
}

#[derive(sqlx::FromRow)]
struct LineRow {
    name_ar: String,
    qty_milli: i64,
    price_halalas: i64,
    discount_halalas: i64,
    net_halalas: i64,
    vat_rate_bp: i32,
    vat_halalas: i64,
}

fn number_text(kind: &str, number: i64) -> String {
    match kind {
        "sale_return" => format!("CRN-{number}"),
        _ => format!("INV-{number}"),
    }
}

/// The document as ZATCA sees it, without counter, hash or UUID yet.
async fn build(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    invoice_id: i64,
    seller: Party,
) -> Result<erp_zatca::Invoice, ApiError> {
    let row: Option<InvoiceRow> = sqlx::query_as(
        "SELECT i.kind, i.number, i.payment, to_char(i.invoice_date, 'YYYY-MM-DD') AS invoice_date,
                i.memo,
                to_char(i.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD') AS issue_date,
                to_char(i.created_at AT TIME ZONE 'UTC', 'HH24:MI:SS') AS issue_time,
                o.number AS original_number, p.name_ar AS party_name, p.vat_number AS party_vat,
                p.street, p.building_no, p.district, p.city, p.postal_code
         FROM invoices i
         LEFT JOIN invoices o ON o.id = i.original_id
         LEFT JOIN parties p ON p.id = i.party_id
         WHERE i.id = $1",
    )
    .bind(invoice_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(r) = row else {
        return Err(ApiError::NotFound);
    };
    let doc_type = match r.kind.as_str() {
        "sale" => DocumentType::Invoice,
        "sale_return" => DocumentType::CreditNote,
        _ => return Err(ApiError::Unprocessable("zatca_not_a_sale")),
    };
    let lines: Vec<LineRow> = sqlx::query_as(
        "SELECT it.name_ar, l.qty_milli, l.price_halalas, l.discount_halalas, l.net_halalas,
                l.vat_rate_bp, l.vat_halalas
         FROM invoice_lines l JOIN items it ON it.id = l.item_id
         WHERE l.invoice_id = $1 ORDER BY l.line_no",
    )
    .bind(invoice_id)
    .fetch_all(&mut **tx)
    .await?;
    // A buyer with a VAT number gets a standard (B2B) tax invoice.
    let profile = if r.party_vat.is_some() {
        Profile::Standard
    } else {
        Profile::Simplified
    };
    let buyer = r.party_name.map(|name| Party {
        name,
        vat_number: r.party_vat,
        cr_number: None,
        street: r.street.unwrap_or_default(),
        building_no: r.building_no.unwrap_or_default(),
        district: r.district.unwrap_or_default(),
        city: r.city.unwrap_or_default(),
        postal_code: r.postal_code.unwrap_or_default(),
    });
    let note = doc_type == DocumentType::CreditNote;
    let memo = r.memo.trim().to_string();
    Ok(erp_zatca::Invoice {
        profile,
        doc_type,
        id: number_text(&r.kind, r.number),
        uuid: String::new(),
        issue_date: r.issue_date,
        issue_time: r.issue_time,
        counter: 0,
        previous_hash: String::new(),
        billing_reference: if note {
            r.original_number.map(|n| number_text("sale", n))
        } else {
            None
        },
        reason: note.then(|| {
            if memo.is_empty() {
                "مرتجع مبيعات".to_string()
            } else {
                memo
            }
        }),
        payment_means: if r.payment == "credit" { "30" } else { "10" }.into(),
        seller,
        buyer,
        delivery_date: Some(r.invoice_date),
        lines: lines
            .into_iter()
            .map(|l| Line {
                name: l.name_ar,
                qty_milli: l.qty_milli,
                price: l.price_halalas,
                discount: l.discount_halalas,
                net: l.net_halalas,
                vat_rate_bp: l.vat_rate_bp,
                vat: l.vat_halalas,
            })
            .collect(),
    })
}

/// Signs the invoice with the next counter and the previous hash. Does
/// nothing when it is signed already.
pub(crate) async fn sign_invoice(pool: &sqlx::PgPool, invoice_id: i64) -> Result<(), ApiError> {
    let mut tx = pool.begin().await?;
    let egs: Option<EgsRow> = sqlx::query_as(concat!(select_egs!(), " FOR UPDATE"))
        .fetch_optional(&mut *tx)
        .await?;
    let Some(egs) = egs.filter(|e| e.status == "ready") else {
        return Err(ApiError::Conflict("zatca_not_onboarded"));
    };
    let signed_already: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM zatca_documents WHERE invoice_id = $1)")
            .bind(invoice_id)
            .fetch_one(&mut *tx)
            .await?;
    if signed_already {
        return Ok(());
    }
    let company = crate::company::load(pool).await?;
    let mut inv = build(&mut tx, invoice_id, seller(&company)).await?;
    let csid = egs
        .production()
        .ok_or(ApiError::Conflict("zatca_not_onboarded"))?;
    let cert = Certificate::from_security_token(&csid.token).map_err(|e| zatca_error(&e))?;
    let key = PrivateKey::from_pem(&egs.private_key_pem).map_err(|e| zatca_error(&e))?;
    let counter = egs.counter + 1;
    inv.counter = u64::try_from(counter).map_err(|_| ApiError::Internal)?;
    inv.previous_hash = egs.last_hash.clone();
    inv.uuid = new_uuid();
    let (date, time) = utc_now(pool).await?;
    let signed = erp_zatca::sign(&inv, &cert, &key, &format!("{date}T{time}"))
        .map_err(|e| zatca_error(&e))?;
    sqlx::query(
        "INSERT INTO zatca_documents (invoice_id, counter, uuid, profile, invoice_hash,
                                      previous_hash, signed_xml, qr)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(invoice_id)
    .bind(counter)
    .bind(&signed.uuid)
    .bind(match inv.profile {
        Profile::Standard => "standard",
        Profile::Simplified => "simplified",
    })
    .bind(&signed.hash)
    .bind(&inv.previous_hash)
    .bind(&signed.xml)
    .bind(&signed.qr)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE zatca_egs SET counter = $1, last_hash = $2, updated_at = now() WHERE id = 1",
    )
    .bind(counter)
    .bind(&signed.hash)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct DocRow {
    profile: String,
    invoice_hash: String,
    signed_xml: String,
    uuid: String,
    qr: String,
    status: String,
}

/// Sends the signed document of `invoice_id` unless ZATCA accepted it
/// already. A network failure leaves it pending for a later retry.
///
/// The document row stays locked while ZATCA answers, so a background send
/// and a manual one never submit the same invoice twice.
pub(crate) async fn submit(pool: &sqlx::PgPool, invoice_id: i64) -> Result<(), ApiError> {
    let mut tx = pool.begin().await?;
    let doc: Option<DocRow> = sqlx::query_as(
        "SELECT profile, invoice_hash, signed_xml, uuid, qr, status
         FROM zatca_documents WHERE invoice_id = $1 FOR UPDATE",
    )
    .bind(invoice_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(doc) = doc else {
        return Err(ApiError::NotFound);
    };
    if doc.status != "pending" {
        return Ok(());
    }
    let egs: Option<EgsRow> = sqlx::query_as(select_egs!())
        .fetch_optional(&mut *tx)
        .await?;
    let egs = egs.ok_or(ApiError::Conflict("zatca_not_onboarded"))?;
    let csid = egs
        .production()
        .ok_or(ApiError::Conflict("zatca_not_onboarded"))?;
    let signed = erp_zatca::Signed {
        xml: doc.signed_xml,
        hash: doc.invoice_hash,
        qr: doc.qr,
        uuid: doc.uuid,
    };
    let api = client(egs.environment())?;
    let result = if doc.profile == "standard" {
        api.clear(&csid, &signed).await
    } else {
        api.report(&csid, &signed).await
    };
    match result {
        Err(e) => {
            sqlx::query(
                "UPDATE zatca_documents SET attempts = attempts + 1, last_error = $2,
                        submitted_at = now() WHERE invoice_id = $1",
            )
            .bind(invoice_id)
            .bind(e.to_string())
            .execute(&mut *tx)
            .await?;
        }
        Ok(a) => {
            let status = if a.accepted() {
                if doc.profile == "standard" {
                    "cleared"
                } else {
                    "reported"
                }
            } else if a.status == 400 {
                // ZATCA validated the document and refused it.
                "rejected"
            } else {
                // Authentication, throttling or a server error: try again later.
                "pending"
            };
            let cleared = a.cleared_xml();
            let qr = cleared.as_deref().and_then(erp_zatca::sign::qr_of);
            sqlx::query(
                "UPDATE zatca_documents SET status = $2, response = $3, cleared_xml = $4,
                        qr = COALESCE($5, qr), attempts = attempts + 1,
                        last_error = $6, submitted_at = now()
                 WHERE invoice_id = $1",
            )
            .bind(invoice_id)
            .bind(status)
            .bind(&a.body)
            .bind(&cleared)
            .bind(&qr)
            .bind((status == "pending").then(|| format!("HTTP {}", a.status)))
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

/// What the invoice screen shows about the ZATCA document.
#[derive(Serialize, Clone)]
pub struct DocOut {
    pub status: String,
    pub profile: String,
    pub counter: i64,
    pub uuid: String,
    pub invoice_hash: String,
    pub qr: String,
    pub attempts: i32,
    pub last_error: Option<String>,
    /// ZATCA's validation messages (code: message), errors then warnings.
    pub messages: Vec<String>,
    pub submitted_at: Option<String>,
}

#[derive(sqlx::FromRow)]
struct DocOutRow {
    status: String,
    profile: String,
    counter: i64,
    uuid: String,
    invoice_hash: String,
    qr: String,
    attempts: i32,
    last_error: Option<String>,
    response: Option<Value>,
    submitted_at: Option<String>,
}

pub(crate) async fn document(
    pool: &sqlx::PgPool,
    invoice_id: i64,
) -> Result<Option<DocOut>, ApiError> {
    let row: Option<DocOutRow> = sqlx::query_as(
        "SELECT status, profile, counter, uuid, invoice_hash, qr, attempts, last_error, response,
                to_char(submitted_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS submitted_at
         FROM zatca_documents WHERE invoice_id = $1",
    )
    .bind(invoice_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| DocOut {
        status: r.status,
        profile: r.profile,
        counter: r.counter,
        uuid: r.uuid,
        invoice_hash: r.invoice_hash,
        qr: r.qr,
        attempts: r.attempts,
        last_error: r.last_error,
        messages: r.response.as_ref().map(messages).unwrap_or_default(),
        submitted_at: r.submitted_at,
    }))
}

/// `POST /invoices/{id}/zatca`: signs (once) and sends.
pub async fn send_invoice(
    user: AuthUser,
    State(state): State<AppState>,
    path: Result<Path<i64>, PathRejection>,
) -> Result<Json<DocOut>, ApiError> {
    user.authorize(&state.pool, "sales.post").await?;
    let Path(id) = path.map_err(|_| ApiError::NotFound)?;
    sign_invoice(&state.pool, id).await?;
    submit(&state.pool, id).await?;
    document(&state.pool, id)
        .await?
        .map(Json)
        .ok_or(ApiError::Internal)
}

/// After a sale or return is posted: sign it and send it in the background,
/// when this server is onboarded. Failures stay on the document (or, for
/// incomplete data, leave the invoice unsigned) and never undo the posting.
pub(crate) fn after_posting(pool: sqlx::PgPool, invoice_id: i64) {
    tokio::spawn(async move {
        let ready: Result<Option<String>, _> =
            sqlx::query_scalar("SELECT status FROM zatca_egs WHERE id = 1")
                .fetch_optional(&pool)
                .await;
        if !matches!(ready, Ok(Some(ref s)) if s == "ready") {
            return;
        }
        if let Err(e) = sign_invoice(&pool, invoice_id).await {
            tracing::warn!(invoice_id, error = ?e, "ZATCA: invoice not signed");
            return;
        }
        if let Err(e) = submit(&pool, invoice_id).await {
            tracing::warn!(invoice_id, error = ?e, "ZATCA: invoice not sent");
        }
    });
}

#[derive(Serialize)]
pub struct RetryOut {
    sent: i64,
    still_pending: i64,
}

/// `POST /zatca/retry`: every pending document, oldest counter first.
pub async fn retry(
    user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<RetryOut>, ApiError> {
    user.authorize(&state.pool, "sales.post").await?;
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT invoice_id FROM zatca_documents WHERE status = 'pending' ORDER BY counter",
    )
    .fetch_all(&state.pool)
    .await?;
    for &id in &ids {
        submit(&state.pool, id).await?;
    }
    let still_pending: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM zatca_documents WHERE status = 'pending'")
            .fetch_one(&state.pool)
            .await?;
    Ok(Json(RetryOut {
        sent: i64::try_from(ids.len()).unwrap_or(i64::MAX),
        still_pending,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_v4_shape() {
        let u = new_uuid();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert!(matches!(&u[19..20], "8" | "9" | "a" | "b"));
        assert_ne!(u, new_uuid());
    }
}
