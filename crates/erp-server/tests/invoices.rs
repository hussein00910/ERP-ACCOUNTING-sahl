use axum::http::StatusCode;
use erp_server::{AppState, router};
use serde_json::{Value, json};
use sqlx::PgPool;

mod common;
use common::{count_audit, create_user, json_request, login_token, seed_standard_chart, send};

struct Setup {
    app: axum::Router,
    admin: String,
    customer: i64,
    supplier: i64,
    rice: i64,
    service: i64,
}

/// Standard chart plus the accounts invoices post to, every posting setting,
/// one customer, one supplier, a stock item (15 % VAT) and a service item.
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
    let call = |m: &'static str, u: &'static str, b: Value| {
        let app = app.clone();
        let admin = admin.clone();
        async move { send(&app, json_request(m, u, Some(&admin), &b)).await }
    };
    let (status, body) = call(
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
    let (_, c) = call(
        "POST",
        "/parties",
        json!({ "kind": "customer", "name_ar": "عميل" }),
    )
    .await;
    let (_, s) = call(
        "POST",
        "/parties",
        json!({ "kind": "supplier", "name_ar": "مورد" }),
    )
    .await;
    let (_, rice) = call(
        "POST",
        "/items",
        json!({ "code": "R", "name_ar": "أرز", "unit_ar": "كيس", "kind": "stock", "sale_price": "20" }),
    )
    .await;
    let (_, svc) = call(
        "POST",
        "/items",
        json!({ "code": "S", "name_ar": "توصيل", "unit_ar": "مرة", "kind": "service", "sale_price": "10" }),
    )
    .await;
    Setup {
        app: app.clone(),
        admin: admin.clone(),
        customer: c["id"].as_i64().unwrap(),
        supplier: s["id"].as_i64().unwrap(),
        rice: rice["id"].as_i64().unwrap(),
        service: svc["id"].as_i64().unwrap(),
    }
}

async fn call(s: &Setup, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    send(&s.app, json_request(method, uri, Some(&s.admin), &body)).await
}

async fn post(s: &Setup, body: Value) -> Value {
    let (status, out) = call(s, "POST", "/invoices", body).await;
    assert_eq!(status, StatusCode::CREATED, "{out}");
    out
}

/// Balance of an account: debit minus credit, in halalas.
async fn balance(pool: &PgPool, code: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT COALESCE(SUM(l.debit_halalas - l.credit_halalas), 0)::BIGINT
         FROM journal_lines l JOIN accounts a ON a.id = l.account_id WHERE a.code = $1",
    )
    .bind(code)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn stock_of(s: &Setup, item: i64) -> Value {
    let (_, rows) = call(s, "GET", "/stock", Value::Null).await;
    rows.as_array()
        .unwrap()
        .iter()
        .find(|r| r["item_id"] == item)
        .unwrap()
        .clone()
}

#[sqlx::test(migrations = "../../migrations")]
async fn purchase_then_sale_moves_stock_at_average_cost(pool: PgPool) {
    let s = setup(&pool).await;
    // Two purchases: 10 at 8.00 and 10 at 9.00 -> average 8.50.
    let p1 = post(
        &s,
        json!({
            "kind": "purchase", "date": "2026-12-01", "payment": "credit",
            "party_id": s.supplier, "party_ref": "INV-77",
            "lines": [{ "item_id": s.rice, "qty": "10", "price": "8" }]
        }),
    )
    .await;
    assert_eq!(p1["number"], 1);
    assert_eq!(p1["net"], "80.00");
    assert_eq!(p1["vat"], "12.00");
    assert_eq!(p1["total"], "92.00");
    post(
        &s,
        json!({
            "kind": "purchase", "date": "2026-12-02", "payment": "cash",
            "lines": [{ "item_id": s.rice, "qty": "10", "price": "9" }]
        }),
    )
    .await;
    let st = stock_of(&s, s.rice).await;
    assert_eq!(st["qty"], "20.000");
    assert_eq!(st["value"], "170.00");
    assert_eq!(st["avg_cost"], "8.50");

    // Credit sale of 4 at the item's price 20.00 with 5.00 discount, plus a
    // delivery service.
    let sale = post(
        &s,
        json!({
            "kind": "sale", "date": "2026-12-03", "payment": "credit", "party_id": s.customer,
            "lines": [
                { "item_id": s.rice, "qty": "4", "discount": "5" },
                { "item_id": s.service, "qty": "1" }
            ]
        }),
    )
    .await;
    assert_eq!(sale["net"], "85.00"); // 80 - 5 + 10
    assert_eq!(sale["vat"], "12.75");
    assert_eq!(sale["total"], "97.75");
    assert_eq!(sale["lines"][0]["net"], "75.00");
    assert_eq!(sale["lines"][0]["vat"], "11.25");

    let st = stock_of(&s, s.rice).await;
    assert_eq!(st["qty"], "16.000");
    assert_eq!(st["value"], "136.00");
    // The customer's own account carries the total.
    assert_eq!(balance(&pool, "13000001").await, 9775);
    assert_eq!(balance(&pool, "4100").await, -8500);
    assert_eq!(balance(&pool, "2100").await, -1275);
    assert_eq!(balance(&pool, "5200").await, 3400); // 4 x 8.50
    assert_eq!(balance(&pool, "1400").await, 13600);
    assert_eq!(balance(&pool, "1500").await, 2550); // input VAT 12 + 13.50
    assert_eq!(balance(&pool, "22000001").await, -9200);
    assert_eq!(count_audit(&pool, "invoice.post").await, 3);

    // Its entry cannot be reversed by hand.
    let entry = sale["entry_id"].as_i64().unwrap();
    let (status, body) = call(
        &s,
        "POST",
        &format!("/journal/{entry}/reverse"),
        json!({ "date": "2026-12-04" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "document_entry");
}

#[sqlx::test(migrations = "../../migrations")]
async fn sale_is_refused_beyond_the_stock_and_without_a_party_on_credit(pool: PgPool) {
    let s = setup(&pool).await;
    for (body, code) in [
        (
            json!({ "kind": "sale", "date": "2026-12-03", "payment": "cash",
                    "lines": [{ "item_id": s.rice, "qty": "1" }] }),
            "insufficient_stock",
        ),
        (
            json!({ "kind": "sale", "date": "2026-12-03", "payment": "credit",
                    "lines": [{ "item_id": s.service, "qty": "1" }] }),
            "party_required",
        ),
        (
            json!({ "kind": "sale", "date": "2026-12-03", "payment": "credit", "party_id": s.supplier,
                    "lines": [{ "item_id": s.service, "qty": "1" }] }),
            "unknown_party",
        ),
        (
            json!({ "kind": "sale", "date": "2026-12-03", "payment": "cash",
                    "lines": [{ "item_id": s.service, "qty": "1", "discount": "11" }] }),
            "invalid_discount",
        ),
        (
            json!({ "kind": "purchase", "date": "2026-12-03", "payment": "cash",
                    "lines": [{ "item_id": s.rice, "qty": "1" }] }),
            "invalid_amount",
        ),
        (
            json!({ "kind": "sale", "date": "2026-12-03", "payment": "later",
                    "lines": [{ "item_id": s.service, "qty": "1" }] }),
            "invalid_payment",
        ),
        (
            json!({ "kind": "sale", "date": "2026-12-03", "payment": "cash", "lines": [] }),
            "too_few_lines",
        ),
    ] {
        let (status, out) = call(&s, "POST", "/invoices", body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(out["code"], code, "{body}");
    }
    // Nothing was numbered or posted.
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM invoices")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
    let last: i64 = sqlx::query_scalar("SELECT last_no FROM invoice_sequences WHERE kind = 'sale'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(last, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn returns_follow_the_original_and_cannot_exceed_it(pool: PgPool) {
    let s = setup(&pool).await;
    post(
        &s,
        json!({ "kind": "purchase", "date": "2026-12-01", "payment": "cash",
                "lines": [{ "item_id": s.rice, "qty": "3", "price": "10" }] }),
    )
    .await;
    let sale = post(
        &s,
        json!({ "kind": "sale", "date": "2026-12-02", "payment": "credit", "party_id": s.customer,
                "lines": [{ "item_id": s.rice, "qty": "3", "price": "20" }] }),
    )
    .await;
    let id = sale["id"].as_i64().unwrap();
    assert_eq!(balance(&pool, "1400").await, 0);

    // Return 1, then try 3 more (only 2 left).
    let ret = post(
        &s,
        json!({ "kind": "sale_return", "date": "2026-12-05", "payment": "credit",
                "original_id": id, "lines": [{ "original_line": 1, "qty": "1" }] }),
    )
    .await;
    assert_eq!(ret["total"], "23.00");
    assert_eq!(ret["original_number"], 1);
    let (status, out) = call(
        &s,
        "POST",
        "/invoices",
        json!({ "kind": "sale_return", "date": "2026-12-05", "payment": "credit",
                "original_id": id, "lines": [{ "original_line": 1, "qty": "3" }] }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(out["code"], "return_exceeds");
    // A purchase cannot be the original of a sales return.
    let (_, out) = call(
        &s,
        "POST",
        "/invoices",
        json!({ "kind": "purchase_return", "date": "2026-12-05", "payment": "cash",
                "original_id": id, "lines": [{ "original_line": 1, "qty": "1" }] }),
    )
    .await;
    assert_eq!(out["code"], "invalid_original");

    // The returned unit comes back at the sale's cost (10.00).
    let st = stock_of(&s, s.rice).await;
    assert_eq!(st["qty"], "1.000");
    assert_eq!(st["value"], "10.00");
    assert_eq!(balance(&pool, "13000001").await, 6900 - 2300);
    assert_eq!(balance(&pool, "4200").await, 2000);
    assert_eq!(balance(&pool, "5200").await, 3000 - 1000);

    let (_, detail) = call(&s, "GET", &format!("/invoices/{id}"), Value::Null).await;
    assert_eq!(detail["lines"][0]["returned_qty"], "1.000");
}

#[sqlx::test(migrations = "../../migrations")]
async fn purchase_return_and_the_vat_report(pool: PgPool) {
    let s = setup(&pool).await;
    let p = post(
        &s,
        json!({ "kind": "purchase", "date": "2026-12-01", "payment": "credit", "party_id": s.supplier,
                "lines": [
                    { "item_id": s.rice, "qty": "10", "price": "10" },
                    { "item_id": s.service, "qty": "1", "price": "50" }
                ] }),
    )
    .await;
    post(
        &s,
        json!({ "kind": "purchase_return", "date": "2026-12-02", "payment": "credit",
                "original_id": p["id"], "lines": [{ "original_line": 1, "qty": "4" }] }),
    )
    .await;
    let st = stock_of(&s, s.rice).await;
    assert_eq!(st["qty"], "6.000");
    assert_eq!(st["value"], "60.00");
    assert_eq!(balance(&pool, "22000001").await, -(17250 - 4600));
    assert_eq!(balance(&pool, "5300").await, 5000);

    post(
        &s,
        json!({ "kind": "sale", "date": "2026-12-03", "payment": "cash",
                "lines": [{ "item_id": s.rice, "qty": "2" }] }),
    )
    .await;
    let (status, vat) = call(
        &s,
        "GET",
        "/reports/vat?from=2026-12-01&to=2026-12-31",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{vat}");
    assert_eq!(vat["output_vat"], "6.00"); // 40.00 x 15 %
    assert_eq!(vat["input_vat"], "16.50"); // (100 + 50) x 15 % - 40 x 15 %
    assert_eq!(vat["net_vat"], "-10.50");
    let (_, list) = call(&s, "GET", "/invoices?kind=purchase", Value::Null).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn posting_needs_the_kind_permission(pool: PgPool) {
    let s = setup(&pool).await;
    sqlx::query(
        "DELETE FROM role_permissions WHERE permission = 'purchases.post'
         AND role_id = (SELECT id FROM roles WHERE name = 'accountant')",
    )
    .execute(&pool)
    .await
    .unwrap();
    create_user(&pool, "huda", "h-pass-123", "accountant", true).await;
    let token = login_token(&s.app, "huda", "h-pass-123").await;
    let (status, _) = send(
        &s.app,
        json_request(
            "POST",
            "/invoices",
            Some(&token),
            &json!({ "kind": "purchase", "date": "2026-12-01", "payment": "cash",
                     "lines": [{ "item_id": s.service, "qty": "1", "price": "5" }] }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = send(
        &s.app,
        json_request(
            "POST",
            "/invoices",
            Some(&token),
            &json!({ "kind": "sale", "date": "2026-12-01", "payment": "cash",
                     "lines": [{ "item_id": s.service, "qty": "1" }] }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
}

/// Decodes the ZATCA TLV QR payload into its five values.
fn decode_qr(qr: &str) -> Vec<String> {
    const ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bits: u32 = 0;
    let mut nbits = 0;
    let mut bytes = Vec::new();
    for c in qr.chars().filter(|&c| c != '=') {
        bits = (bits << 6) | ALPHABET.find(c).unwrap() as u32;
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            bytes.push((bits >> nbits) as u8);
            bits &= (1 << nbits) - 1;
        }
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        assert_eq!(usize::from(bytes[i]), out.len() + 1, "tags 1..5 in order");
        let len = usize::from(bytes[i + 1]);
        out.push(String::from_utf8(bytes[i + 2..i + 2 + len].to_vec()).unwrap());
        i += 2 + len;
    }
    out
}

#[sqlx::test(migrations = "../../migrations")]
async fn sales_carry_the_zatca_qr_once_the_company_is_set(pool: PgPool) {
    let s = setup(&pool).await;
    let sale = post(
        &s,
        json!({ "kind": "sale", "date": "2026-12-10", "payment": "cash",
                "lines": [{ "item_id": s.service, "qty": "2", "price": "50" }] }),
    )
    .await;
    // No company profile yet: no QR.
    assert!(sale["qr"].is_null(), "{sale}");

    let (status, body) = call(&s, "PUT", "/settings/company", json!({ "name_ar": "  " })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "empty_company_name");
    let (status, body) = call(
        &s,
        "PUT",
        "/settings/company",
        json!({ "name_ar": "مؤسسة سهل", "vat_number": "123" }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_vat_number");
    let (status, body) = call(
        &s,
        "PUT",
        "/settings/company",
        json!({ "name_ar": " مؤسسة سهل ", "name_en": "Sahl Est.", "vat_number": "310122393500003",
                "city": "الرياض", "postal_code": "12345", "street": "" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name_ar"], "مؤسسة سهل");
    assert!(body["street"].is_null());
    let (_, got) = call(&s, "GET", "/settings/company", Value::Null).await;
    assert_eq!(got["city"], "الرياض");
    assert_eq!(count_audit(&pool, "settings.company").await, 1);

    let id = sale["id"].as_i64().unwrap();
    let uri = format!("/invoices/{id}");
    let (_, inv) = send(
        &s.app,
        json_request("GET", &uri, Some(&s.admin), &Value::Null),
    )
    .await;
    let issued = inv["issued_at"].as_str().unwrap();
    // The invoice date in Riyadh time, written in UTC.
    assert!(
        issued.starts_with("2026-12-10T") || issued.starts_with("2026-12-09T"),
        "{issued}"
    );
    assert!(issued.ends_with('Z') && issued.len() == 20, "{issued}");
    let values = decode_qr(inv["qr"].as_str().unwrap());
    assert_eq!(
        values,
        vec!["مؤسسة سهل", "310122393500003", issued, "115.00", "15.00"]
    );

    // Purchases are not ours to stamp.
    let purchase = post(
        &s,
        json!({ "kind": "purchase", "date": "2026-12-10", "payment": "cash",
                "lines": [{ "item_id": s.service, "qty": "1", "price": "5" }] }),
    )
    .await;
    assert!(purchase["qr"].is_null());

    // Only settings.manage may change the profile.
    create_user(&pool, "huda", "h-pass-123", "accountant", true).await;
    let token = login_token(&s.app, "huda", "h-pass-123").await;
    let (status, _) = send(
        &s.app,
        json_request(
            "PUT",
            "/settings/company",
            Some(&token),
            &json!({ "name_ar": "x" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}
