//! The certificate signing request for ZATCA onboarding, with the fields
//! of the Fatoora onboarding guide: subject C, OU, O, CN; extension
//! certificateTemplateName (1.3.6.1.4.1.311.20.2) naming the environment;
//! and a subjectAltName directory name holding SN (EGS serial), UID (VAT
//! number), title (invoice types), registeredAddress and businessCategory.

use base64::{Engine, engine::general_purpose::STANDARD};

use crate::{Environment, Error, der, keys::PrivateKey};

/// What the CSR says about the taxpayer and the EGS unit.
#[derive(Clone, Debug)]
pub struct CsrFields {
    /// CN: a name for this EGS unit.
    pub common_name: String,
    /// SN: `1-<solution>|2-<version or model>|3-<serial>`.
    pub egs_serial: String,
    /// UID: the 15-digit VAT number.
    pub vat_number: String,
    /// OU: the branch name (or the 10-digit TIN for a VAT group).
    pub branch_name: String,
    /// O: the taxpayer's name.
    pub organization: String,
    /// title: four flags, standard / simplified / future / future, e.g. `1100`.
    pub invoice_types: String,
    /// registeredAddress: the branch address.
    pub address: String,
    /// businessCategory: the industry.
    pub industry: String,
}

fn attr(oid: &str, tag: u8, value: &str) -> Vec<u8> {
    der::cons(
        der::SET,
        &[der::cons(
            der::SEQUENCE,
            &[der::oid(oid), der::tlv(tag, value.as_bytes())],
        )],
    )
}

fn validate(f: &CsrFields) -> Result<(), Error> {
    let all = [
        &f.common_name,
        &f.egs_serial,
        &f.vat_number,
        &f.branch_name,
        &f.organization,
        &f.invoice_types,
        &f.address,
        &f.industry,
    ];
    if all.iter().any(|v| v.trim().is_empty()) {
        return Err(Error::InvalidCsrField("empty"));
    }
    if !crate::is_vat_number(&f.vat_number) {
        return Err(Error::InvalidCsrField("vat_number"));
    }
    if f.invoice_types.len() != 4
        || !f.invoice_types.bytes().all(|b| b == b'0' || b == b'1')
        || f.invoice_types.starts_with("00")
    {
        return Err(Error::InvalidCsrField("invoice_types"));
    }
    Ok(())
}

/// The CSR in PEM, signed with `key`.
pub fn build(key: &PrivateKey, env: Environment, f: &CsrFields) -> Result<String, Error> {
    validate(f)?;
    let subject = der::cons(
        der::SEQUENCE,
        &[
            attr("2.5.4.6", der::PRINTABLE_STRING, "SA"),
            attr("2.5.4.11", der::UTF8_STRING, &f.branch_name),
            attr("2.5.4.10", der::UTF8_STRING, &f.organization),
            attr("2.5.4.3", der::UTF8_STRING, &f.common_name),
        ],
    );
    let dir_name = der::cons(
        der::SEQUENCE,
        &[
            attr("2.5.4.4", der::UTF8_STRING, &f.egs_serial),
            attr("0.9.2342.19200300.100.1.1", der::UTF8_STRING, &f.vat_number),
            attr("2.5.4.12", der::UTF8_STRING, &f.invoice_types),
            attr("2.5.4.26", der::UTF8_STRING, &f.address),
            attr("2.5.4.15", der::UTF8_STRING, &f.industry),
        ],
    );
    // GeneralNames ::= SEQUENCE OF GeneralName; directoryName is [4] EXPLICIT Name.
    let san = der::cons(der::SEQUENCE, &[der::tlv(0xa4, &dir_name)]);
    let template = der::tlv(der::PRINTABLE_STRING, env.certificate_template().as_bytes());
    let extensions = der::cons(
        der::SEQUENCE,
        &[
            der::cons(
                der::SEQUENCE,
                &[
                    der::oid("1.3.6.1.4.1.311.20.2"),
                    der::tlv(der::OCTET_STRING, &template),
                ],
            ),
            der::cons(
                der::SEQUENCE,
                &[der::oid("2.5.29.17"), der::tlv(der::OCTET_STRING, &san)],
            ),
        ],
    );
    let ext_request = der::cons(
        der::SEQUENCE,
        &[
            der::oid("1.2.840.113549.1.9.14"),
            der::cons(der::SET, &[extensions]),
        ],
    );
    let info = der::cons(
        der::SEQUENCE,
        &[
            der::tlv(der::INTEGER, &[0]),
            subject,
            key.public_key_info(),
            der::tlv(0xa0, &ext_request),
        ],
    );
    let mut sig_bits = vec![0u8];
    sig_bits.extend(key.sign(&info));
    let csr = der::cons(
        der::SEQUENCE,
        &[
            info,
            der::cons(der::SEQUENCE, &[der::oid("1.2.840.10045.4.3.2")]),
            der::tlv(der::BIT_STRING, &sig_bits),
        ],
    );
    let b64 = STANDARD.encode(csr);
    let mut pem = String::from("-----BEGIN CERTIFICATE REQUEST-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(chunk).expect("base64 is ascii"));
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE REQUEST-----\n");
    Ok(pem)
}

#[cfg(test)]
pub(crate) fn sample_fields() -> CsrFields {
    CsrFields {
        common_name: "SahlERP-399999999900003".into(),
        egs_serial: "1-SahlERP|2-0.1|3-ed22f1d8-e6a2-1118-9b58-d9a8f11e445f".into(),
        vat_number: "399999999900003".into(),
        branch_name: "الفرع الرئيسي".into(),
        organization: "شركة سهل التجريبية".into(),
        invoice_types: "1100".into(),
        address: "الرياض".into(),
        industry: "Trading".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csr_is_well_formed_and_self_signed() {
        let key = PrivateKey::generate();
        let pem = build(&key, Environment::DeveloperPortal, &sample_fields()).unwrap();
        let b64: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
        let raw = STANDARD.decode(b64).unwrap();
        let (csr, rest) = der::read(&raw).unwrap();
        assert!(rest.is_empty());
        let parts = der::children(csr.content).unwrap();
        assert_eq!(parts.len(), 3);
        let sig = &parts[2].content[1..];
        assert!(key.verify(parts[0].raw, sig));
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains("TSTZATCA-Code-Signing"));
        assert!(text.contains("399999999900003"));
    }

    #[test]
    fn rejects_bad_fields() {
        let key = PrivateKey::generate();
        let mut f = sample_fields();
        f.invoice_types = "0011".into();
        assert!(build(&key, Environment::Simulation, &f).is_err());
        let mut f = sample_fields();
        f.vat_number = "123".into();
        assert!(build(&key, Environment::Simulation, &f).is_err());
    }
}
