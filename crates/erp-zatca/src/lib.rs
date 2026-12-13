//! ZATCA e-invoicing phase 2 (integration) for the ERP.
//!
//! - [`keys`]: the EGS unit's secp256k1 key.
//! - [`csr`]: the onboarding certificate signing request.
//! - [`cert`]: reading the CSID certificate ZATCA issues.
//! - [`invoice`]: the invoice as UBL 2.1 XML.
//! - [`sign`]: invoice hash, signature, XAdES properties and QR.
//! - [`api`]: the Fatoora API (onboarding, compliance, clearance, reporting).
//!
//! Sources: ZATCA's E-Invoicing Detailed Technical Guideline, the XML
//! Implementation Standard, the Security Features Implementation Standard
//! and the Fatoora developer portal API. The exact byte forms the
//! validator expects were confirmed against the developer-portal sandbox.

pub mod api;
pub mod cert;
pub mod csr;
pub mod der;
pub mod invoice;
pub mod keys;
pub mod samples;
pub mod sign;

pub use cert::Certificate;
pub use csr::CsrFields;
pub use invoice::{DocumentType, FIRST_PREVIOUS_HASH, Invoice, Line, Party, Profile};
pub use keys::PrivateKey;
pub use sign::{Signed, sign};

use std::fmt;

/// Which Fatoora platform to talk to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Environment {
    /// The developer-portal sandbox: fixed OTP, test certificates.
    DeveloperPortal,
    /// The simulation platform: OTP from the Fatoora simulation portal.
    Simulation,
    /// Production.
    Core,
}

impl Environment {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "developer-portal" => Some(Self::DeveloperPortal),
            "simulation" => Some(Self::Simulation),
            "core" => Some(Self::Core),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::DeveloperPortal => "developer-portal",
            Self::Simulation => "simulation",
            Self::Core => "core",
        }
    }

    pub fn base_url(self) -> String {
        format!(
            "https://gw-fatoora.zatca.gov.sa/e-invoicing/{}",
            self.as_str()
        )
    }

    /// The certificateTemplateName the CSR must carry.
    pub fn certificate_template(self) -> &'static str {
        match self {
            Self::DeveloperPortal => "TSTZATCA-Code-Signing",
            Self::Simulation => "PREZATCA-Code-Signing",
            Self::Core => "ZATCA-Code-Signing",
        }
    }
}

/// A KSA VAT number: 15 digits, first and last 3.
pub fn is_vat_number(s: &str) -> bool {
    s.len() == 15 && s.bytes().all(|b| b.is_ascii_digit()) && s.starts_with('3') && s.ends_with('3')
}

#[derive(Debug)]
pub enum Error {
    InvalidKey,
    InvalidCertificate,
    InvalidCsrField(&'static str),
    /// A required value is missing or malformed (which one).
    Incomplete(&'static str),
    Unsupported(&'static str),
    QrValueTooLong,
    /// The request did not reach ZATCA or got no readable answer.
    Network(String),
    /// ZATCA answered with an error status.
    Rejected {
        status: u16,
        body: serde_json::Value,
    },
}

impl Error {
    /// A stable code for API clients.
    pub fn code(&self) -> String {
        match self {
            Self::InvalidKey => "zatca_invalid_key".into(),
            Self::InvalidCertificate => "zatca_invalid_certificate".into(),
            Self::InvalidCsrField(f) => format!("zatca_invalid_csr_{f}"),
            Self::Incomplete(f) => format!("zatca_incomplete_{f}"),
            Self::Unsupported(f) => format!("zatca_unsupported_{f}"),
            Self::QrValueTooLong => "zatca_qr_value_too_long".into(),
            Self::Network(_) => "zatca_unreachable".into(),
            Self::Rejected { .. } => "zatca_rejected".into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(e) => write!(f, "ZATCA unreachable: {e}"),
            Self::Rejected { status, body } => write!(f, "ZATCA rejected ({status}): {body}"),
            other => f.write_str(&other.code()),
        }
    }
}

impl std::error::Error for Error {}
