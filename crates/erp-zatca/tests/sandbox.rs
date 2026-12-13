//! End to end against ZATCA's developer-portal sandbox. Needs network
//! access to gw-fatoora.zatca.gov.sa, so it is ignored by default:
//! `cargo test -p erp-zatca --test sandbox -- --ignored --nocapture`.

use erp_zatca::{
    Certificate, CsrFields, DocumentType, Environment, FIRST_PREVIOUS_HASH, Party, PrivateKey,
    Profile, api::Client, csr, samples, sign,
};

fn seller() -> Party {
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

fn uuid(n: u64) -> String {
    format!("6f4d20e0-6bfe-4a80-9389-{n:012}")
}

#[tokio::test]
#[ignore = "talks to the ZATCA sandbox"]
async fn onboard_check_clear_and_report() {
    let env = Environment::DeveloperPortal;
    let client = Client::new(env).unwrap();
    let key = PrivateKey::generate();
    let fields = CsrFields {
        common_name: "SahlERP-399999999900003".into(),
        egs_serial: "1-SahlERP|2-0.1|3-6f4d20e0-6bfe-4a80-9389-7dabe6620f12".into(),
        vat_number: "399999999900003".into(),
        branch_name: "الفرع الرئيسي".into(),
        organization: "شركة سهل التجريبية".into(),
        invoice_types: "1100".into(),
        address: "الرياض".into(),
        industry: "Trading".into(),
    };
    let csr_pem = csr::build(&key, env, &fields).unwrap();
    let ccsid = client.compliance_csid(&csr_pem, "123345").await.unwrap();
    println!("compliance CSID: {:?}", ccsid.disposition);
    let ccert = Certificate::from_security_token(&ccsid.token).unwrap();

    let now = "2026-12-13";
    let mut pih = FIRST_PREVIOUS_HASH.to_string();
    let mut counter = 0;
    for profile in [Profile::Standard, Profile::Simplified] {
        for doc in [
            DocumentType::Invoice,
            DocumentType::CreditNote,
            DocumentType::DebitNote,
        ] {
            counter += 1;
            let inv = samples::sample(
                &seller(),
                profile,
                doc,
                uuid(counter),
                counter,
                pih.clone(),
                now,
                "09:00:00",
            );
            let signed = sign(&inv, &ccert, &key, "2026-12-13T09:00:01").unwrap();
            let answer = client.compliance_check(&ccsid, &signed).await.unwrap();
            println!(
                "{profile:?} {doc:?}: {} {:?} {:?}",
                answer.status,
                answer.validation_status(),
                answer.outcome()
            );
            assert!(answer.accepted(), "{}", answer.body);
            pih = signed.hash;
        }
    }

    let pcsid = client.production_csid(&ccsid).await.unwrap();
    println!("production CSID: {:?}", pcsid.disposition);
    let pcert = Certificate::from_security_token(&pcsid.token).unwrap();

    counter += 1;
    let inv = samples::sample(
        &seller(),
        Profile::Standard,
        DocumentType::Invoice,
        uuid(counter),
        counter,
        pih.clone(),
        now,
        "09:05:00",
    );
    let signed = sign(&inv, &pcert, &key, "2026-12-13T09:05:01").unwrap();
    let answer = client.clear(&pcsid, &signed).await.unwrap();
    println!("clearance: {} {:?}", answer.status, answer.outcome());
    assert!(answer.accepted(), "{}", answer.body);
    let cleared = answer.cleared_xml().unwrap();
    assert!(erp_zatca::sign::qr_of(&cleared).is_some());
    pih = signed.hash;

    counter += 1;
    let inv = samples::sample(
        &seller(),
        Profile::Simplified,
        DocumentType::Invoice,
        uuid(counter),
        counter,
        pih,
        now,
        "09:06:00",
    );
    let signed = sign(&inv, &pcert, &key, "2026-12-13T09:06:01").unwrap();
    let answer = client.report(&pcsid, &signed).await.unwrap();
    println!("reporting: {} {:?}", answer.status, answer.outcome());
    assert!(answer.accepted(), "{}", answer.body);
}
