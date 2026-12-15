//! The cryptographic stamp: invoice hash, ECDSA signature, XAdES signed
//! properties and the phase-2 QR code, put into the UBL document.

use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

use crate::{
    Error,
    cert::Certificate,
    invoice::{Invoice, Profile, esc, money},
    keys::PrivateKey,
};

const DS: &str = "http://www.w3.org/2000/09/xmldsig#";
const SHA256_URI: &str = "http://www.w3.org/2001/04/xmlenc#sha256";
const SIGNATURE_REF: &str = "<cac:Signature><cbc:ID>urn:oasis:names:specification:ubl:signature:Invoice</cbc:ID><cbc:SignatureMethod>urn:oasis:names:specification:ubl:dsig:enveloped:xades</cbc:SignatureMethod></cac:Signature>";

/// A signed document, ready to send.
#[derive(Clone, Debug)]
pub struct Signed {
    /// The full XML, with declaration.
    pub xml: String,
    /// Base64 SHA-256 of the canonical invoice (the next document's PIH).
    pub hash: String,
    /// Base64 TLV of QR tags 1 to 9 (1 to 8 on standard invoices).
    pub qr: String,
    pub uuid: String,
}

/// The XAdES SignedProperties as ZATCA's validator hashes them: compact,
/// with `xmlns:ds` repeated on each `ds:` element and an empty-element tag
/// for `ds:DigestMethod`.
fn signed_properties(time: &str, cert: &Certificate, for_hash: bool) -> String {
    let ns = if for_hash {
        format!(r#" xmlns:ds="{DS}""#)
    } else {
        String::new()
    };
    format!(
        concat!(
            r##"<xades:SignedProperties xmlns:xades="http://uri.etsi.org/01903/v1.3.2#" Id="xadesSignedProperties">"##,
            "<xades:SignedSignatureProperties><xades:SigningTime>{time}</xades:SigningTime>",
            "<xades:SigningCertificate><xades:Cert><xades:CertDigest>",
            r#"<ds:DigestMethod{ns} Algorithm="{alg}"/><ds:DigestValue{ns}>{digest}</ds:DigestValue>"#,
            "</xades:CertDigest><xades:IssuerSerial>",
            "<ds:X509IssuerName{ns}>{issuer}</ds:X509IssuerName>",
            "<ds:X509SerialNumber{ns}>{serial}</ds:X509SerialNumber>",
            "</xades:IssuerSerial></xades:Cert></xades:SigningCertificate>",
            "</xades:SignedSignatureProperties></xades:SignedProperties>"
        ),
        time = time,
        ns = ns,
        alg = SHA256_URI,
        digest = cert.digest(),
        issuer = esc(&cert.issuer),
        serial = cert.serial,
    )
}

fn tlv(tags: &[&[u8]]) -> Result<String, Error> {
    let mut out = Vec::new();
    for (i, value) in tags.iter().enumerate() {
        let len = u8::try_from(value.len()).map_err(|_| Error::QrValueTooLong)?;
        out.push(u8::try_from(i + 1).expect("few tags"));
        out.push(len);
        out.extend_from_slice(value);
    }
    Ok(STANDARD.encode(out))
}

/// Signs `invoice` with the EGS key and its CSID. `signing_time` is
/// `YYYY-MM-DDTHH:MM:SS` (UTC).
pub fn sign(
    invoice: &Invoice,
    cert: &Certificate,
    key: &PrivateKey,
    signing_time: &str,
) -> Result<Signed, Error> {
    invoice.validate()?;
    let parts = invoice.parts();
    let canonical = format!(
        "{}{}{}{}",
        parts.root_open, parts.head, parts.references, parts.tail
    );
    let digest = Sha256::digest(canonical.as_bytes());
    let hash = STANDARD.encode(digest);
    let signature = STANDARD.encode(key.sign(&digest));
    let props_hash = STANDARD.encode(hex::encode(Sha256::digest(
        signed_properties(signing_time, cert, true).as_bytes(),
    )));

    let totals = invoice.totals();
    let timestamp = format!("{}T{}", invoice.issue_date, invoice.issue_time);
    let seller = &invoice.seller;
    let vat_no = seller.vat_number.clone().unwrap_or_default();
    let total = money(totals.total);
    let vat = money(totals.vat);
    let mut tags: Vec<&[u8]> = vec![
        seller.name.as_bytes(),
        vat_no.as_bytes(),
        timestamp.as_bytes(),
        total.as_bytes(),
        vat.as_bytes(),
        hash.as_bytes(),
        signature.as_bytes(),
        &cert.public_key_info,
    ];
    if invoice.profile == Profile::Simplified {
        tags.push(&cert.signature);
    }
    let qr = tlv(&tags)?;

    let extensions = format!(
        concat!(
            "<ext:UBLExtensions><ext:UBLExtension>",
            "<ext:ExtensionURI>urn:oasis:names:specification:ubl:dsig:enveloped:xades</ext:ExtensionURI>",
            "<ext:ExtensionContent>",
            r#"<sig:UBLDocumentSignatures xmlns:sac="urn:oasis:names:specification:ubl:schema:xsd:SignatureAggregateComponents-2" xmlns:sbc="urn:oasis:names:specification:ubl:schema:xsd:SignatureBasicComponents-2" xmlns:sig="urn:oasis:names:specification:ubl:schema:xsd:CommonSignatureComponents-2">"#,
            "<sac:SignatureInformation>",
            "<cbc:ID>urn:oasis:names:specification:ubl:signature:1</cbc:ID>",
            "<sbc:ReferencedSignatureID>urn:oasis:names:specification:ubl:signature:Invoice</sbc:ReferencedSignatureID>",
            r##"<ds:Signature xmlns:ds="{ds}" Id="signature"><ds:SignedInfo>"##,
            r##"<ds:CanonicalizationMethod Algorithm="http://www.w3.org/2006/12/xml-c14n11"></ds:CanonicalizationMethod>"##,
            r##"<ds:SignatureMethod Algorithm="http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256"></ds:SignatureMethod>"##,
            r#"<ds:Reference Id="invoiceSignedData" URI=""><ds:Transforms>"#,
            r#"<ds:Transform Algorithm="http://www.w3.org/TR/1999/REC-xpath-19991116"><ds:XPath>not(//ancestor-or-self::ext:UBLExtensions)</ds:XPath></ds:Transform>"#,
            r#"<ds:Transform Algorithm="http://www.w3.org/TR/1999/REC-xpath-19991116"><ds:XPath>not(//ancestor-or-self::cac:Signature)</ds:XPath></ds:Transform>"#,
            r#"<ds:Transform Algorithm="http://www.w3.org/TR/1999/REC-xpath-19991116"><ds:XPath>not(//ancestor-or-self::cac:AdditionalDocumentReference[cbc:ID='QR'])</ds:XPath></ds:Transform>"#,
            r#"<ds:Transform Algorithm="http://www.w3.org/2006/12/xml-c14n11"></ds:Transform>"#,
            "</ds:Transforms>",
            r#"<ds:DigestMethod Algorithm="{sha}"></ds:DigestMethod><ds:DigestValue>{hash}</ds:DigestValue></ds:Reference>"#,
            r##"<ds:Reference Type="http://www.w3.org/2000/09/xmldsig#SignatureProperties" URI="#xadesSignedProperties">"##,
            r#"<ds:DigestMethod Algorithm="{sha}"></ds:DigestMethod><ds:DigestValue>{props_hash}</ds:DigestValue></ds:Reference>"#,
            "</ds:SignedInfo><ds:SignatureValue>{signature}</ds:SignatureValue>",
            "<ds:KeyInfo><ds:X509Data><ds:X509Certificate>{cert}</ds:X509Certificate></ds:X509Data></ds:KeyInfo>",
            r##"<ds:Object><xades:QualifyingProperties xmlns:xades="http://uri.etsi.org/01903/v1.3.2#" Target="signature">"##,
            "{props}</xades:QualifyingProperties></ds:Object></ds:Signature>",
            "</sac:SignatureInformation></sig:UBLDocumentSignatures>",
            "</ext:ExtensionContent></ext:UBLExtension></ext:UBLExtensions>"
        ),
        ds = DS,
        sha = SHA256_URI,
        hash = hash,
        props_hash = props_hash,
        signature = signature,
        cert = cert.base64,
        props = signed_properties(signing_time, cert, false),
    );
    let qr_ref = format!(
        "<cac:AdditionalDocumentReference><cbc:ID>QR</cbc:ID><cac:Attachment>\
         <cbc:EmbeddedDocumentBinaryObject mimeCode=\"text/plain\">{qr}</cbc:EmbeddedDocumentBinaryObject>\
         </cac:Attachment></cac:AdditionalDocumentReference>"
    );
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n{}{}{}{}{}{}{}",
        parts.root_open,
        extensions,
        parts.head,
        parts.references,
        qr_ref,
        SIGNATURE_REF,
        parts.tail
    );
    Ok(Signed {
        xml,
        hash,
        qr,
        uuid: invoice.uuid.clone(),
    })
}

/// The QR code ZATCA put into a cleared invoice it returned (Base64).
pub fn qr_of(xml: &str) -> Option<String> {
    let at = xml.find("<cbc:ID>QR</cbc:ID>")?;
    let rest = &xml[at..];
    let start = rest.find("<cbc:EmbeddedDocumentBinaryObject")?;
    let rest = &rest[start..];
    let open_end = rest.find('>')? + 1;
    let close = rest.find("</cbc:EmbeddedDocumentBinaryObject>")?;
    Some(rest[open_end..close].trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DocumentType, FIRST_PREVIOUS_HASH, Party, Profile, samples};

    pub(crate) fn seller() -> Party {
        Party {
            name: "شركة سهل التجريبية".into(),
            vat_number: Some("399999999900003".into()),
            cr_number: Some("1010010000".into()),
            street: "الامير سلطان".into(),
            building_no: "2322".into(),
            district: "المربع".into(),
            city: "الرياض".into(),
            postal_code: "23333".into(),
        }
    }

    fn cut(xml: &str, start: &str, end: &str) -> String {
        let a = xml.find(start).unwrap();
        let b = a + xml[a..].find(end).unwrap() + end.len();
        format!("{}{}", &xml[..a], &xml[b..])
    }

    #[test]
    fn hash_covers_the_document_without_signature_and_qr() {
        let cert = Certificate::from_security_token(include_str!("../tests/data/ccsid-token.txt"))
            .unwrap();
        let key = PrivateKey::generate();
        for profile in [Profile::Standard, Profile::Simplified] {
            for doc in [
                DocumentType::Invoice,
                DocumentType::CreditNote,
                DocumentType::DebitNote,
            ] {
                let inv = samples::sample(
                    &seller(),
                    profile,
                    doc,
                    "8e6000cf-1a98-4174-b3e7-b5d5954bc10d".into(),
                    1,
                    FIRST_PREVIOUS_HASH.into(),
                    "2026-12-13",
                    "10:00:00",
                );
                let s = sign(&inv, &cert, &key, "2026-12-13T10:00:01").unwrap();
                let body = s.xml.split_once('\n').unwrap().1;
                let body = cut(body, "<ext:UBLExtensions>", "</ext:UBLExtensions>");
                let body = cut(&body, "<cac:Signature>", "</cac:Signature>");
                let body = cut(
                    &body,
                    "<cac:AdditionalDocumentReference><cbc:ID>QR</cbc:ID>",
                    "</cac:AdditionalDocumentReference>",
                );
                let digest = Sha256::digest(body.as_bytes());
                assert_eq!(STANDARD.encode(digest), s.hash);
                let sig = s.xml.split("<ds:SignatureValue>").nth(1).unwrap();
                let sig = STANDARD.decode(sig.split('<').next().unwrap()).unwrap();
                assert!(key.verify(&digest, &sig));
                assert_eq!(qr_of(&s.xml).as_deref(), Some(s.qr.as_str()));
                let qr = STANDARD.decode(&s.qr).unwrap();
                // Tag 9 (ZATCA's signature) only on simplified documents.
                let mut tags = 0;
                let mut i = 0;
                while i < qr.len() {
                    tags += 1;
                    i += 2 + usize::from(qr[i + 1]);
                }
                assert_eq!(tags, if profile == Profile::Simplified { 9 } else { 8 });
            }
        }
    }

    #[test]
    fn signed_properties_forms() {
        let cert = Certificate::from_security_token(include_str!("../tests/data/pcsid-token.txt"))
            .unwrap();
        assert_eq!(
            cert.issuer,
            "CN=PRZEINVOICESCA4-CA, DC=extgazt, DC=gov, DC=local"
        );
        let hashed = signed_properties("2026-12-13T10:00:00", &cert, true);
        assert!(hashed.contains(r#"<ds:DigestMethod xmlns:ds="http://www.w3.org/2000/09/xmldsig#" Algorithm="http://www.w3.org/2001/04/xmlenc#sha256"/>"#));
        let embedded = signed_properties("2026-12-13T10:00:00", &cert, false);
        assert!(!embedded.contains("xmlns:ds"));
    }

    #[test]
    fn standard_invoice_needs_buyer_vat_and_address() {
        let cert = Certificate::from_security_token(include_str!("../tests/data/ccsid-token.txt"))
            .unwrap();
        let key = PrivateKey::generate();
        let mut inv = samples::sample(
            &seller(),
            Profile::Standard,
            DocumentType::Invoice,
            "x".into(),
            1,
            FIRST_PREVIOUS_HASH.into(),
            "2026-12-13",
            "10:00:00",
        );
        inv.buyer.as_mut().unwrap().postal_code = "12".into();
        assert_eq!(
            sign(&inv, &cert, &key, "t").unwrap_err().code(),
            "zatca_incomplete_buyer_address"
        );
    }
}
