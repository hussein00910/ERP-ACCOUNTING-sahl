//! What the signature needs from the X.509 certificate ZATCA issues (the
//! CSID): issuer name, serial number, public key and ZATCA's signature.

use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

use crate::{Error, der};

#[derive(Clone, Debug)]
pub struct Certificate {
    /// The certificate body in Base64, as ZATCA's `binarySecurityToken`
    /// decodes to (no PEM armour, no line breaks).
    pub base64: String,
    /// Issuer as `CN=..., DC=..., ...`: the RDNs in reverse order.
    pub issuer: String,
    /// Serial number in decimal.
    pub serial: String,
    /// The DER SubjectPublicKeyInfo (QR tag 8).
    pub public_key_info: Vec<u8>,
    /// ZATCA's signature over the certificate, DER (QR tag 9).
    pub signature: Vec<u8>,
}

fn attr_name(oid: &str) -> String {
    match oid {
        "2.5.4.3" => "CN".into(),
        "2.5.4.6" => "C".into(),
        "2.5.4.7" => "L".into(),
        "2.5.4.8" => "ST".into(),
        "2.5.4.10" => "O".into(),
        "2.5.4.11" => "OU".into(),
        "0.9.2342.19200300.100.1.25" => "DC".into(),
        "0.9.2342.19200300.100.1.1" => "UID".into(),
        "1.2.840.113549.1.9.1" => "E".into(),
        other => other.into(),
    }
}

fn name_string(name: &[u8]) -> Option<String> {
    let mut rdns = Vec::new();
    for rdn in der::children(name)? {
        let mut parts = Vec::new();
        for atv in der::children(rdn.content)? {
            let kv = der::children(atv.content)?;
            let key = attr_name(&der::oid_string(kv.first()?.content));
            let value = String::from_utf8_lossy(kv.get(1)?.content).into_owned();
            parts.push(format!("{key}={value}"));
        }
        rdns.push(parts.join("+"));
    }
    rdns.reverse();
    Some(rdns.join(", "))
}

impl Certificate {
    /// From `binarySecurityToken` as the API returns it: Base64 of the
    /// Base64 of the DER certificate.
    pub fn from_security_token(token: &str) -> Result<Self, Error> {
        let inner = STANDARD
            .decode(token.trim())
            .map_err(|_| Error::InvalidCertificate)?;
        let inner = String::from_utf8(inner).map_err(|_| Error::InvalidCertificate)?;
        Self::from_base64(&inner)
    }

    pub fn from_base64(b64: &str) -> Result<Self, Error> {
        let b64: String = b64.split_whitespace().collect();
        let raw = STANDARD
            .decode(&b64)
            .map_err(|_| Error::InvalidCertificate)?;
        Self::parse(b64, &raw).ok_or(Error::InvalidCertificate)
    }

    fn parse(base64: String, raw: &[u8]) -> Option<Self> {
        let (cert, _) = der::read(raw)?;
        let top = der::children(cert.content)?;
        let tbs = der::children(top.first()?.content)?;
        // An explicit [0] version comes first in v3 certificates.
        let at = usize::from(tbs.first()?.tag == 0xa0);
        let serial = der::decimal(tbs.get(at)?.content);
        let issuer = name_string(tbs.get(at + 2)?.content)?;
        let public_key_info = tbs.get(at + 5)?.raw.to_vec();
        let sig = top.get(2)?;
        if sig.tag != der::BIT_STRING || sig.content.is_empty() {
            return None;
        }
        Some(Self {
            base64,
            issuer,
            serial,
            public_key_info,
            signature: sig.content[1..].to_vec(),
        })
    }

    /// The certificate digest the XAdES signed properties carry: Base64 of
    /// the lowercase hex SHA-256 of the certificate's Base64 text.
    pub fn digest(&self) -> String {
        STANDARD.encode(hex::encode(Sha256::digest(self.base64.as_bytes())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A compliance CSID the developer portal issued on 2026-12-13.
    pub(crate) const TOKEN: &str = include_str!("../tests/data/ccsid-token.txt");

    #[test]
    fn reads_the_developer_portal_certificate() {
        let c = Certificate::from_security_token(TOKEN).unwrap();
        assert_eq!(c.issuer, "CN=eInvoicing");
        assert_eq!(c.serial, "1797151051649");
        assert_eq!(c.public_key_info.len(), 88);
        assert!(!c.signature.is_empty());
        assert_eq!(c.digest().len(), 88);
    }
}
