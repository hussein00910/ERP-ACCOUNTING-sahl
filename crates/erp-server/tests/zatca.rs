//! ZATCA phase 2 through the HTTP API.
//!
//! The tests that talk to ZATCA's developer-portal sandbox are `#[ignore]`d:
//! run them with `cargo test -p erp-server --test zatca -- --ignored` on a
//! machine that can reach gw-fatoora.zatca.gov.sa.

use axum::http::StatusCode;
use erp_server::{AppState, router};
use serde_json::{Value, json};
use sqlx::PgPool;

mod common;
use common::{count_audit, create_user, json_request, login_token, seed_standard_chart, send};

struct Setup {
    app: axum::Router,
    admin: String,
    item: i64,
}

async fn call(s: &Setup, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    send(&s.app, json_request(method, uri, Some(&s.admin), &body)).await
}

/// Chart, posting settings and one service item (15 % VAT).
async fn setup(pool: &PgPool) -> Setup {
    seed_standard_chart(pool).await;
    for (code, name, kind, parent, postable) in [
        ("1300", "العملاء - تفصيلي", "asset", "1000", false),
        ("1400", "المخزون", "asset", "1000", true),
        ("1500", "ضريبة المدخلات", "asset", "1000", true),
        ("2200", "الموردون", "liability", "2000", false),
        ("4200", "مردودات المبيعات", "revenue", "4000", true),
        ("5200", "تكلفة البضاعة المباعة", "expense", "5000", true),
        ("5300", "مشتريات خدمات", "expense", "5000", true),
    ] {
        sqlx::query(
            "INSERT INTO accounts (code, name_ar, kind, parent_id, is_postable)
             VALUES ($1, $2, $3, (SELECT id FROM accounts WHERE code = $4), $5)",
        )
        .bind(code)
        .bind(name)
        .bind(kind)
        .bind(parent)
        .bind(postable)
        .execute(pool)
        .await
        .unwrap();
    }
    create_user(pool, "boss", "boss-pass-123", "admin", true).await;
    let app = router(AppState { pool: pool.clone() });
    let admin = login_token(&app, "boss", "boss-pass-123").await;
    let mut s = Setup {
        app,
        admin,
        item: 0,
    };
    let (status, body) = call(
        &s,
        "PUT",
        "/settings/posting",
        json!({
            "customers_group": "1300", "suppliers_group": "2200", "cash": "1100",
            "sales": "4100", "sales_returns": "4200", "vat_output": "2100",
            "vat_input": "1500", "inventory": "1400", "cogs": "5200", "purchases": "5300"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, item) = call(
        &s,
        "POST",
        "/items",
        json!({ "code": "S", "name_ar": "خدمة صيانة", "unit_ar": "مرة", "kind": "service", "sale_price": "100" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{item}");
    s.item = item["id"].as_i64().unwrap();
    s
}

/// The seller data ZATCA's sandbox accepts (a test VAT number).
fn company() -> Value {
    json!({
        "name_ar": "شركة سهل التجريبية", "name_en": "Sahl Test Co",
        "vat_number": "399999999900003", "cr_number": "1010010000",
        "street": "الأمير سلطان", "building_no": "2322", "district": "المربع",
        "city": "الرياض", "postal_code": "23333", "phone": null
    })
}

async fn customer(s: &Setup, vat: Option<&str>) -> i64 {
    let mut body = json!({ "kind": "customer", "name_ar": "عميل تجريبي" });
    if let Some(vat) = vat {
        body = json!({
            "kind": "customer", "name_ar": "شركة المشتري المحدودة", "vat_number": vat,
            "street": "صلاح الدين", "building_no": "1111", "district": "المروج",
            "city": "الرياض", "postal_code": "12222"
        });
    }
    let (status, out) = call(s, "POST", "/parties", body).await;
    assert_eq!(status, StatusCode::CREATED, "{out}");
    out["id"].as_i64().unwrap()
}

async fn sale(s: &Setup, party: Option<i64>, payment: &str) -> i64 {
    let (status, out) = call(
        s,
        "POST",
        "/invoices",
        json!({ "kind": "sale", "date": "2026-12-13", "payment": payment, "party_id": party,
                "lines": [{ "item_id": s.item, "qty": "2" }] }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{out}");
    out["id"].as_i64().unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn party_address_digits_are_checked(pool: PgPool) {
    let s = setup(&pool).await;
    for (field, value, code) in [
        ("building_no", "12", "invalid_building_no"),
        ("building_no", "12a4", "invalid_building_no"),
        ("postal_code", "1234", "invalid_postal_code"),
    ] {
        let mut body = json!({ "kind": "customer", "name_ar": "عميل" });
        body[field] = json!(value);
        let (status, out) = call(&s, "POST", "/parties", body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}={value}");
        assert_eq!(out["code"], code);
    }
    let id = customer(&s, Some("399999999800003")).await;
    let (_, parties) = call(&s, "GET", "/parties?kind=customer", Value::Null).await;
    let p = parties
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id)
        .unwrap()
        .clone();
    assert_eq!(p["building_no"], "1111");
    assert_eq!(p["postal_code"], "12222");
    assert_eq!(p["city"], "الرياض");
}

#[sqlx::test(migrations = "../../migrations")]
async fn onboarding_input_is_checked_before_calling_zatca(pool: PgPool) {
    let s = setup(&pool).await;
    let (status, out) = call(&s, "GET", "/zatca", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["onboarded"], false);
    assert_eq!(out["counter"], 0);

    for (body, code) in [
        (
            json!({ "environment": "production", "otp": "123345" }),
            "zatca_invalid_environment",
        ),
        (
            json!({ "environment": "developer-portal", "otp": "12a" }),
            "zatca_invalid_otp",
        ),
        // No company data yet: the seller has no VAT number.
        (
            json!({ "environment": "developer-portal", "otp": "123345" }),
            "zatca_incomplete_seller_vat",
        ),
    ] {
        let (status, out) = call(&s, "POST", "/zatca/onboard", body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {out}");
        assert_eq!(out["code"], code, "{body}");
    }
    let mut partial = company();
    partial["building_no"] = Value::Null;
    let (status, out) = call(&s, "PUT", "/settings/company", partial).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let (status, out) = call(
        &s,
        "POST",
        "/zatca/onboard",
        json!({ "environment": "developer-portal", "otp": "123345" }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
    assert_eq!(out["code"], "zatca_incomplete_seller_address");
    assert_eq!(count_audit(&pool, "zatca.compliance_csid").await, 0);

    // An accountant may not onboard.
    create_user(&pool, "acc", "acc-pass-1234", "accountant", true).await;
    let acc = login_token(&s.app, "acc", "acc-pass-1234").await;
    let (status, _) = send(
        &s.app,
        json_request(
            "POST",
            "/zatca/onboard",
            Some(&acc),
            &json!({ "environment": "developer-portal", "otp": "123345" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = "../../migrations")]
async fn invoices_post_normally_before_onboarding(pool: PgPool) {
    let s = setup(&pool).await;
    let (status, out) = call(&s, "PUT", "/settings/company", company()).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let id = sale(&s, None, "cash").await;
    let (status, inv) = call(&s, "GET", &format!("/invoices/{id}"), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert!(inv["zatca"].is_null());
    // The phase 1 QR (tags 1-5) is still there for printing.
    assert!(inv["qr"].as_str().is_some_and(|q| !q.is_empty()));
    let (status, out) = call(&s, "POST", &format!("/invoices/{id}/zatca"), Value::Null).await;
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    assert_eq!(out["code"], "zatca_not_onboarded");
    let (status, out) = call(&s, "POST", "/zatca/retry", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["sent"], 0);
}

/// Onboards against the real developer-portal sandbox, then sends a
/// standard invoice (clearance), a simplified invoice (reporting) and a
/// credit note for the standard one.
#[sqlx::test(migrations = "../../migrations")]
#[ignore = "talks to the ZATCA sandbox"]
async fn sandbox_onboard_then_clear_report_and_credit(pool: PgPool) {
    let s = setup(&pool).await;
    let (status, out) = call(&s, "PUT", "/settings/company", company()).await;
    assert_eq!(status, StatusCode::OK, "{out}");

    let (status, out) = call(
        &s,
        "POST",
        "/zatca/onboard",
        json!({ "environment": "developer-portal", "otp": "123345", "branch_name": "الفرع الرئيسي" }),
    )
    .await;
    println!("onboard: {status} {out:#}");
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["status"], "ready", "{out}");
    assert!(
        out["steps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|st| st["ok"] == true),
        "{out}"
    );
    assert_eq!(count_audit(&pool, "zatca.production_csid").await, 1);
    let (_, st) = call(&s, "GET", "/zatca", Value::Null).await;
    assert_eq!(st["status"], "ready");
    assert!(
        !st.to_string().contains("PRIVATE KEY"),
        "the key never leaves the server"
    );

    let buyer = customer(&s, Some("399999999800003")).await;
    let standard = sale(&s, Some(buyer), "credit").await;
    let simplified = sale(&s, None, "cash").await;
    let (status, ret) = call(
        &s,
        "POST",
        "/invoices",
        json!({ "kind": "sale_return", "date": "2026-12-13", "payment": "credit",
                "original_id": standard, "memo": "إرجاع خدمة لم تُنفَّذ",
                "lines": [{ "original_line": 1, "qty": "1" }] }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{ret}");
    let credit = ret["id"].as_i64().unwrap();

    // Posting already signed and sent them in the background; sending again
    // waits for that and does not submit twice.
    for (id, want) in [
        (standard, "cleared"),
        (simplified, "reported"),
        (credit, "cleared"),
    ] {
        let (status, doc) = call(&s, "POST", &format!("/invoices/{id}/zatca"), Value::Null).await;
        println!("invoice {id}: {status} {doc:#}");
        assert_eq!(status, StatusCode::OK, "{doc}");
        assert_eq!(doc["status"], want, "{doc}");
        let (_, inv) = call(&s, "GET", &format!("/invoices/{id}"), Value::Null).await;
        assert_eq!(inv["qr"], doc["qr"]);
    }
    // One chain: counters 1..3 with each previous hash linked.
    let chain: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT counter, invoice_hash, previous_hash FROM zatca_documents ORDER BY counter",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(chain.iter().map(|c| c.0).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(chain[1].2, chain[0].1);
    assert_eq!(chain[2].2, chain[1].1);
    let submissions: i64 = sqlx::query_scalar("SELECT SUM(attempts)::BIGINT FROM zatca_documents")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(submissions, 3, "each invoice went to ZATCA once");
}
