//! The invoice as UBL 2.1 XML, following ZATCA's E-Invoicing XML
//! Implementation Standard.
//!
//! The XML is written compact (no whitespace between elements), with each
//! element's attributes in lexical order and namespaces declared only on
//! the root, so that what we write is already its own Canonical XML 1.1
//! form. The invoice hash is then SHA-256 over the document without
//! `ext:UBLExtensions`, `cac:Signature` and the QR reference, exactly as
//! the signature's XPath transforms describe.

use crate::{Error, is_vat_number};

pub const NAMESPACES: &str = concat!(
    r#"xmlns="urn:oasis:names:specification:ubl:schema:xsd:Invoice-2" "#,
    r#"xmlns:cac="urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2" "#,
    r#"xmlns:cbc="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2" "#,
    r#"xmlns:ext="urn:oasis:names:specification:ubl:schema:xsd:CommonExtensionComponents-2""#
);

/// The first invoice's previous-invoice hash: Base64 of the hex SHA-256 of "0".
pub const FIRST_PREVIOUS_HASH: &str =
    "NWZlY2ViNjZmZmM4NmYzOGQ5NTI3ODZjNmQ2OTZjNzljMmRiYzIzOWRkNGU5MWI0NjcyOWQ3M2EyN2ZiNTdlOQ==";

/// Standard (B2B, cleared) or simplified (B2C, reported).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Standard,
    Simplified,
}

/// Tax invoice, credit note or debit note.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentType {
    Invoice,
    CreditNote,
    DebitNote,
}

impl DocumentType {
    fn code(self) -> &'static str {
        match self {
            Self::Invoice => "388",
            Self::CreditNote => "381",
            Self::DebitNote => "383",
        }
    }
}

/// A seller or buyer with a Saudi address.
#[derive(Clone, Debug, Default)]
pub struct Party {
    pub name: String,
    pub vat_number: Option<String>,
    /// Commercial registration number (seller: required).
    pub cr_number: Option<String>,
    pub street: String,
    /// Four digits.
    pub building_no: String,
    pub district: String,
    pub city: String,
    /// Five digits.
    pub postal_code: String,
}

impl Party {
    fn has_address(&self) -> bool {
        !self.street.trim().is_empty()
            && self.building_no.len() == 4
            && self.building_no.bytes().all(|b| b.is_ascii_digit())
            && !self.district.trim().is_empty()
            && !self.city.trim().is_empty()
            && self.postal_code.len() == 5
            && self.postal_code.bytes().all(|b| b.is_ascii_digit())
    }
}

#[derive(Clone, Debug)]
pub struct Line {
    pub name: String,
    /// Thousandths of a unit.
    pub qty_milli: i64,
    /// Unit price before VAT, in halalas.
    pub price: i64,
    /// Discount on the line, in halalas.
    pub discount: i64,
    /// Net amount (qty × price − discount), in halalas.
    pub net: i64,
    /// VAT rate in basis points (1500 = 15%).
    pub vat_rate_bp: i32,
    /// VAT on the line, in halalas.
    pub vat: i64,
}

/// Everything the XML carries. Amounts are in halalas.
#[derive(Clone, Debug)]
pub struct Invoice {
    pub profile: Profile,
    pub doc_type: DocumentType,
    /// The invoice number as printed (KSA-1 / BT-1).
    pub id: String,
    /// A UUID for this document.
    pub uuid: String,
    /// `YYYY-MM-DD` and `HH:MM:SS`.
    pub issue_date: String,
    pub issue_time: String,
    /// Invoice counter value (ICV), counting every document the EGS signs.
    pub counter: u64,
    /// Hash of the previous document the EGS signed (PIH).
    pub previous_hash: String,
    /// Credit or debit note: the invoice it corrects.
    pub billing_reference: Option<String>,
    /// Credit or debit note: why it was issued.
    pub reason: Option<String>,
    /// UN/ECE 4461: "10" cash, "30" credit, "42" bank, "48" card.
    pub payment_means: String,
    pub seller: Party,
    /// Simplified invoices may name only the buyer, or nobody.
    pub buyer: Option<Party>,
    pub delivery_date: Option<String>,
    pub lines: Vec<Line>,
}

pub(crate) fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\r' => out.push_str("&#xD;"),
            _ => out.push(c),
        }
    }
    out
}

pub fn money(h: i64) -> String {
    let sign = if h < 0 { "-" } else { "" };
    let a = h.unsigned_abs();
    format!("{sign}{}.{:02}", a / 100, a % 100)
}

fn qty(milli: i64) -> String {
    format!("{}.{:03}", milli / 1000, milli % 1000)
}

fn percent(bp: i32) -> String {
    format!("{}.{:02}", bp / 100, bp % 100)
}

fn amount(tag: &str, h: i64) -> String {
    format!(r#"<cbc:{tag} currencyID="SAR">{}</cbc:{tag}>"#, money(h))
}

fn el(tag: &str, text: &str) -> String {
    format!("<cbc:{tag}>{}</cbc:{tag}>", esc(text))
}

fn address(p: &Party) -> String {
    format!(
        "<cac:PostalAddress>{}{}{}{}{}<cac:Country>{}</cac:Country></cac:PostalAddress>",
        el("StreetName", &p.street),
        el("BuildingNumber", &p.building_no),
        el("CitySubdivisionName", &p.district),
        el("CityName", &p.city),
        el("PostalZone", &p.postal_code),
        el("IdentificationCode", "SA"),
    )
}

fn tax_scheme(p: &Party) -> String {
    p.vat_number.as_deref().map_or_else(String::new, |vat| {
        format!(
            "<cac:PartyTaxScheme>{}<cac:TaxScheme>{}</cac:TaxScheme></cac:PartyTaxScheme>",
            el("CompanyID", vat),
            el("ID", "VAT")
        )
    })
}

fn legal(p: &Party) -> String {
    format!(
        "<cac:PartyLegalEntity>{}</cac:PartyLegalEntity>",
        el("RegistrationName", &p.name)
    )
}

/// The parts of the document around which the signature and the QR go.
pub(crate) struct Parts {
    /// From the root start tag to just before the ICV reference.
    pub head: String,
    /// The ICV and PIH references.
    pub references: String,
    /// From the supplier party to the end of the document.
    pub tail: String,
    pub root_open: String,
}

/// Totals the QR carries.
pub(crate) struct Totals {
    pub vat: i64,
    pub total: i64,
}

impl Invoice {
    /// Checks that ZATCA's required values are there and well formed.
    pub fn validate(&self) -> Result<(), Error> {
        let s = &self.seller;
        if s.name.trim().is_empty() || !s.vat_number.as_deref().is_some_and(is_vat_number) {
            return Err(Error::Incomplete("seller_vat"));
        }
        if s.cr_number.as_deref().is_none_or(|c| c.trim().is_empty()) {
            return Err(Error::Incomplete("seller_cr_number"));
        }
        if !s.has_address() {
            return Err(Error::Incomplete("seller_address"));
        }
        if self.profile == Profile::Standard {
            let Some(b) = &self.buyer else {
                return Err(Error::Incomplete("buyer"));
            };
            if b.name.trim().is_empty() || !b.vat_number.as_deref().is_some_and(is_vat_number) {
                return Err(Error::Incomplete("buyer_vat"));
            }
            if !b.has_address() {
                return Err(Error::Incomplete("buyer_address"));
            }
        }
        if self.doc_type != DocumentType::Invoice
            && (self.billing_reference.is_none()
                || self.reason.as_deref().is_none_or(|r| r.trim().is_empty()))
        {
            return Err(Error::Incomplete("note_reference"));
        }
        if self.lines.is_empty() {
            return Err(Error::Incomplete("lines"));
        }
        for l in &self.lines {
            if l.vat_rate_bp <= 0 {
                // Zero-rated and exempt lines need an exemption reason code
                // (VATEX-SA-...), which the item master does not hold yet.
                return Err(Error::Unsupported("zero_rated_line"));
            }
            if l.qty_milli <= 0 || l.price < 0 || l.discount < 0 || l.net < 0 || l.vat < 0 {
                return Err(Error::Incomplete("line_amounts"));
            }
        }
        Ok(())
    }

    pub(crate) fn totals(&self) -> Totals {
        let net: i64 = self.lines.iter().map(|l| l.net).sum();
        let vat: i64 = self.lines.iter().map(|l| l.vat).sum();
        Totals {
            vat,
            total: net + vat,
        }
    }

    pub(crate) fn parts(&self) -> Parts {
        let root_open = format!("<Invoice {NAMESPACES}>");
        let name = match self.profile {
            Profile::Standard => "0100000",
            Profile::Simplified => "0200000",
        };
        let mut head = String::new();
        head.push_str(&el("ProfileID", "reporting:1.0"));
        head.push_str(&el("ID", &self.id));
        head.push_str(&el("UUID", &self.uuid));
        head.push_str(&el("IssueDate", &self.issue_date));
        head.push_str(&el("IssueTime", &self.issue_time));
        head.push_str(&format!(
            r#"<cbc:InvoiceTypeCode name="{name}">{}</cbc:InvoiceTypeCode>"#,
            self.doc_type.code()
        ));
        head.push_str(&el("DocumentCurrencyCode", "SAR"));
        head.push_str(&el("TaxCurrencyCode", "SAR"));
        if let Some(r) = &self.billing_reference {
            head.push_str(&format!(
                "<cac:BillingReference><cac:InvoiceDocumentReference>{}</cac:InvoiceDocumentReference></cac:BillingReference>",
                el("ID", r)
            ));
        }
        let references = format!(
            "<cac:AdditionalDocumentReference>{}{}</cac:AdditionalDocumentReference>\
             <cac:AdditionalDocumentReference>{}<cac:Attachment>\
             <cbc:EmbeddedDocumentBinaryObject mimeCode=\"text/plain\">{}</cbc:EmbeddedDocumentBinaryObject>\
             </cac:Attachment></cac:AdditionalDocumentReference>",
            el("ID", "ICV"),
            el("UUID", &self.counter.to_string()),
            el("ID", "PIH"),
            esc(&self.previous_hash),
        );

        let mut tail = String::new();
        let s = &self.seller;
        tail.push_str("<cac:AccountingSupplierParty><cac:Party>");
        if let Some(cr) = &s.cr_number {
            tail.push_str(&format!(
                r#"<cac:PartyIdentification><cbc:ID schemeID="CRN">{}</cbc:ID></cac:PartyIdentification>"#,
                esc(cr)
            ));
        }
        tail.push_str(&address(s));
        tail.push_str(&tax_scheme(s));
        tail.push_str(&legal(s));
        tail.push_str("</cac:Party></cac:AccountingSupplierParty>");
        tail.push_str("<cac:AccountingCustomerParty>");
        if let Some(b) = &self.buyer {
            tail.push_str("<cac:Party>");
            if b.has_address() {
                tail.push_str(&address(b));
            }
            tail.push_str(&tax_scheme(b));
            tail.push_str(&legal(b));
            tail.push_str("</cac:Party>");
        }
        tail.push_str("</cac:AccountingCustomerParty>");
        if let Some(d) = &self.delivery_date {
            tail.push_str(&format!(
                "<cac:Delivery>{}</cac:Delivery>",
                el("ActualDeliveryDate", d)
            ));
        }
        tail.push_str("<cac:PaymentMeans>");
        tail.push_str(&el("PaymentMeansCode", &self.payment_means));
        if self.doc_type != DocumentType::Invoice
            && let Some(r) = &self.reason
        {
            tail.push_str(&el("InstructionNote", r));
        }
        tail.push_str("</cac:PaymentMeans>");

        // Tax totals: one subtotal per rate.
        let mut rates: Vec<i32> = self.lines.iter().map(|l| l.vat_rate_bp).collect();
        rates.sort_unstable();
        rates.dedup();
        let t = self.totals();
        let net: i64 = self.lines.iter().map(|l| l.net).sum();
        tail.push_str(&format!(
            "<cac:TaxTotal>{}</cac:TaxTotal>",
            amount("TaxAmount", t.vat)
        ));
        tail.push_str("<cac:TaxTotal>");
        tail.push_str(&amount("TaxAmount", t.vat));
        for r in rates {
            let (taxable, tax) = self
                .lines
                .iter()
                .filter(|l| l.vat_rate_bp == r)
                .fold((0, 0), |(a, b), l| (a + l.net, b + l.vat));
            tail.push_str(&format!(
                "<cac:TaxSubtotal>{}{}<cac:TaxCategory>\
                 <cbc:ID schemeAgencyID=\"6\" schemeID=\"UN/ECE 5305\">S</cbc:ID>{}\
                 <cac:TaxScheme><cbc:ID schemeAgencyID=\"6\" schemeID=\"UN/ECE 5153\">VAT</cbc:ID></cac:TaxScheme>\
                 </cac:TaxCategory></cac:TaxSubtotal>",
                amount("TaxableAmount", taxable),
                amount("TaxAmount", tax),
                el("Percent", &percent(r)),
            ));
        }
        tail.push_str("</cac:TaxTotal>");
        tail.push_str(&format!(
            "<cac:LegalMonetaryTotal>{}{}{}{}{}{}</cac:LegalMonetaryTotal>",
            amount("LineExtensionAmount", net),
            amount("TaxExclusiveAmount", net),
            amount("TaxInclusiveAmount", t.total),
            amount("AllowanceTotalAmount", 0),
            amount("PrepaidAmount", 0),
            amount("PayableAmount", t.total),
        ));
        for (i, l) in self.lines.iter().enumerate() {
            tail.push_str("<cac:InvoiceLine>");
            tail.push_str(&el("ID", &(i + 1).to_string()));
            tail.push_str(&format!(
                r#"<cbc:InvoicedQuantity unitCode="PCE">{}</cbc:InvoicedQuantity>"#,
                qty(l.qty_milli)
            ));
            tail.push_str(&amount("LineExtensionAmount", l.net));
            if l.discount > 0 {
                tail.push_str(&format!(
                    "<cac:AllowanceCharge>{}{}{}</cac:AllowanceCharge>",
                    el("ChargeIndicator", "false"),
                    el("AllowanceChargeReason", "discount"),
                    amount("Amount", l.discount),
                ));
            }
            tail.push_str(&format!(
                "<cac:TaxTotal>{}{}</cac:TaxTotal>",
                amount("TaxAmount", l.vat),
                amount("RoundingAmount", l.net + l.vat)
            ));
            tail.push_str(&format!(
                "<cac:Item>{}<cac:ClassifiedTaxCategory>{}{}<cac:TaxScheme>{}</cac:TaxScheme></cac:ClassifiedTaxCategory></cac:Item>",
                el("Name", &l.name),
                el("ID", "S"),
                el("Percent", &percent(l.vat_rate_bp)),
                el("ID", "VAT"),
            ));
            tail.push_str(&format!(
                "<cac:Price>{}</cac:Price>",
                amount("PriceAmount", l.price)
            ));
            tail.push_str("</cac:InvoiceLine>");
        }
        tail.push_str("</Invoice>");
        Parts {
            head,
            references,
            tail,
            root_open,
        }
    }
}
