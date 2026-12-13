//! Sample documents for the compliance checks ZATCA runs before it issues
//! a production CSID: one invoice, credit note and debit note for each
//! profile the EGS is onboarded for.

use crate::{DocumentType, Invoice, Line, Party, Profile};

/// A buyer for the standard samples (a format-valid test VAT number).
pub fn sample_buyer() -> Party {
    Party {
        name: "عميل اختبار الامتثال".into(),
        vat_number: Some("399999999800003".into()),
        cr_number: None,
        street: "صلاح الدين".into(),
        building_no: "1111".into(),
        district: "المروج".into(),
        city: "الرياض".into(),
        postal_code: "12222".into(),
    }
}

/// The compliance sample for `profile` and `doc_type`, sold by `seller`.
#[allow(clippy::too_many_arguments)]
pub fn sample(
    seller: &Party,
    profile: Profile,
    doc_type: DocumentType,
    uuid: String,
    counter: u64,
    previous_hash: String,
    date: &str,
    time: &str,
) -> Invoice {
    let prefix = match profile {
        Profile::Standard => "STD",
        Profile::Simplified => "SMP",
    };
    let suffix = match doc_type {
        DocumentType::Invoice => "INV",
        DocumentType::CreditNote => "CRN",
        DocumentType::DebitNote => "DBN",
    };
    let note = doc_type != DocumentType::Invoice;
    Invoice {
        profile,
        doc_type,
        id: format!("COMPLIANCE-{prefix}-{suffix}-{counter}"),
        uuid,
        issue_date: date.into(),
        issue_time: time.into(),
        counter,
        previous_hash,
        billing_reference: note.then(|| format!("COMPLIANCE-{prefix}-INV-1")),
        reason: note.then(|| "تعديل على الفاتورة".to_string()),
        payment_means: "10".into(),
        seller: seller.clone(),
        buyer: Some(match profile {
            Profile::Standard => sample_buyer(),
            Profile::Simplified => Party {
                name: "عميل نقدي".into(),
                ..Party::default()
            },
        }),
        delivery_date: Some(date.into()),
        lines: vec![Line {
            name: "صنف اختبار".into(),
            qty_milli: 2000,
            price: 5000,
            discount: 0,
            net: 10000,
            vat_rate_bp: 1500,
            vat: 1500,
        }],
    }
}
