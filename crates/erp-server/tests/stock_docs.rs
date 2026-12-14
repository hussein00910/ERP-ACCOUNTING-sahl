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

/// Standard chart (with an inventory adjustments account) plus the accounts invoices post to, every posting setting,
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
        ("5400", "فروقات جرد المخزون", "expense", "5000", true),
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
            "vat_input": "1500", "inventory": "1400", "cogs": "5200", "purchases": "5300",
            "stock_adjustment": "5400"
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

async fn second_warehouse(s: &Setup) -> i64 {
    let (status, w) = call(
        s,
        "POST",
        "/warehouses",
        json!({ "code": "02", "name_ar": "فرع جدة" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{w}");
    w["id"].as_i64().unwrap()
}

async fn stock_in(s: &Setup, item: i64, warehouse: i64) -> (String, String) {
    let (_, rows) = call(
        s,
        "GET",
        &format!("/stock?warehouse_id={warehouse}"),
        Value::Null,
    )
    .await;
    let r = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["item_id"] == item)
        .unwrap()
        .clone();
    (
        r["qty"].as_str().unwrap().to_string(),
        r["value"].as_str().unwrap().to_string(),
    )
}

async fn main_warehouse(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT id FROM warehouses WHERE code = '01'")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn quotation_converts_once_into_a_sales_invoice(pool: PgPool) {
    let s = setup(&pool).await;
    post(
        &s,
        json!({
            "kind": "purchase", "date": "2026-12-01", "payment": "cash",
            "lines": [{ "item_id": s.rice, "qty": "10", "price": "8" }]
        }),
    )
    .await;
    let (status, q) = call(
        &s,
        "POST",
        "/quotations",
        json!({
            "date": "2026-12-02", "valid_until": "2026-12-10", "party_id": s.customer,
            "memo": "عرض خاص",
            "lines": [
                { "item_id": s.rice, "qty": "3", "discount": "1.50" },
                { "item_id": s.service, "qty": "1", "price": "12.34" }
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{q}");
    assert_eq!(q["number"], 1);
    assert_eq!(q["status"], "open");
    assert_eq!(q["net"], "70.84"); // 60 - 1.50 + 12.34
    assert_eq!(q["vat"], "10.63"); // 8.775 -> 8.78, 1.851 -> 1.85
    assert_eq!(q["total"], "81.47");
    assert_eq!(q["lines"][0]["price"], "20.00");
    // A quotation posts nothing and moves no stock.
    assert_eq!(balance(&pool, "4100").await, 0);
    assert_eq!(stock_of(&s, s.rice).await["qty"], "10.000");

    // Too late: past its last valid day.
    let id = q["id"].as_i64().unwrap();
    let (status, body) = call(
        &s,
        "POST",
        &format!("/quotations/{id}/convert"),
        json!({ "date": "2026-12-11", "payment": "credit" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "quotation_expired");

    let (status, inv) = call(
        &s,
        "POST",
        &format!("/quotations/{id}/convert"),
        json!({ "date": "2026-12-05", "payment": "credit" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{inv}");
    assert_eq!(inv["kind"], "sale");
    assert_eq!(inv["party_id"], s.customer);
    assert_eq!(inv["total"], "81.47");
    assert_eq!(inv["memo"], "عرض سعر رقم 1");
    assert_eq!(stock_of(&s, s.rice).await["qty"], "7.000");
    assert_eq!(balance(&pool, "13000001").await, 8147);

    let (_, q) = call(&s, "GET", &format!("/quotations/{id}"), Value::Null).await;
    assert_eq!(q["status"], "converted");
    assert_eq!(q["invoice_number"], inv["number"]);
    // Only once, and a converted quotation cannot be cancelled.
    let (status, body) = call(
        &s,
        "POST",
        &format!("/quotations/{id}/convert"),
        json!({ "date": "2026-12-05", "payment": "cash" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, body) = call(&s, "POST", &format!("/quotations/{id}/cancel"), Value::Null).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "quotation_closed");
    assert_eq!(count_audit(&pool, "quotation.convert").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn quotation_rules(pool: PgPool) {
    let s = setup(&pool).await;
    // Walk-in quotation: cash only.
    let (status, q) = call(
        &s,
        "POST",
        "/quotations",
        json!({ "date": "2026-12-02", "lines": [{ "item_id": s.service, "qty": "2" }] }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{q}");
    let id = q["id"].as_i64().unwrap();
    let (status, body) = call(
        &s,
        "POST",
        &format!("/quotations/{id}/convert"),
        json!({ "date": "2026-12-03", "payment": "credit" }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "party_required");
    // The failed conversion left it open.
    let (_, list) = call(&s, "GET", "/quotations?status=open", Value::Null).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let (status, c) = call(&s, "POST", &format!("/quotations/{id}/cancel"), Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{c}");
    assert_eq!(c["status"], "cancelled");

    for (body, code) in [
        (
            json!({ "date": "2026-12-02", "valid_until": "2026-12-01", "lines": [{ "item_id": s.rice, "qty": "1" }] }),
            "invalid_valid_until",
        ),
        (
            json!({ "date": "2026-12-02", "party_id": s.supplier, "lines": [{ "item_id": s.rice, "qty": "1" }] }),
            "unknown_party",
        ),
        (
            json!({ "date": "2026-12-02", "lines": [{ "item_id": s.rice, "qty": "1", "discount": "21" }] }),
            "invalid_discount",
        ),
        (
            json!({ "date": "2026-12-02", "lines": [] }),
            "too_few_lines",
        ),
    ] {
        let (status, out) = call(&s, "POST", "/quotations", body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
        assert_eq!(out["code"], code);
    }

    // Quotations need sales.post.
    sqlx::query("INSERT INTO roles (name) VALUES ('clerk')")
        .execute(&pool)
        .await
        .unwrap();
    create_user(&pool, "viewer1", "viewer-pass-123", "clerk", true).await;
    let token = login_token(&s.app, "viewer1", "viewer-pass-123").await;
    let (status, _) = send(
        &s.app,
        json_request(
            "POST",
            "/quotations",
            Some(&token),
            &json!({ "date": "2026-12-02", "lines": [{ "item_id": s.rice, "qty": "1" }] }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = "../../migrations")]
async fn adjustments_and_stocktake_post_the_value_difference(pool: PgPool) {
    let s = setup(&pool).await;
    let main = main_warehouse(&pool).await;
    post(
        &s,
        json!({
            "kind": "purchase", "date": "2026-12-01", "payment": "cash",
            "lines": [{ "item_id": s.rice, "qty": "10", "price": "8" },
                      { "item_id": s.rice, "qty": "10", "price": "9" }]
        }),
    )
    .await;
    // 20 at 170.00. Two bags damaged: out at the average 8.50.
    let (status, a) = call(
        &s,
        "POST",
        "/stock/adjustments",
        json!({
            "kind": "adjust", "date": "2026-12-02", "warehouse_id": main, "memo": "تالف",
            "lines": [{ "item_id": s.rice, "qty": "-2" }]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{a}");
    assert_eq!(a["number"], 1);
    assert_eq!(a["value"], "-17.00");
    assert_eq!(a["lines"][0]["book_qty"], "20.000");
    assert_eq!(balance(&pool, "5400").await, 1700);
    assert_eq!(balance(&pool, "1400").await, 15300);
    assert_eq!(
        stock_in(&s, s.rice, main).await,
        ("18.000".into(), "153.00".into())
    );

    // Found 1 bag, valued at a given cost.
    let (status, a) = call(
        &s,
        "POST",
        "/stock/adjustments",
        json!({
            "kind": "adjust", "date": "2026-12-03", "warehouse_id": main,
            "lines": [{ "item_id": s.rice, "qty": "+1", "unit_cost": "10" }]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{a}");
    assert_eq!(a["value"], "10.00");
    assert_eq!(
        stock_in(&s, s.rice, main).await,
        ("19.000".into(), "163.00".into())
    );

    // Stocktake: 17 counted -> 2 short at the average 163/19.
    let (status, a) = call(
        &s,
        "POST",
        "/stock/adjustments",
        json!({
            "kind": "count", "date": "2026-12-04", "warehouse_id": main,
            "lines": [{ "item_id": s.rice, "counted": "17" }]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{a}");
    assert_eq!(a["kind"], "count");
    assert_eq!(a["lines"][0]["counted_qty"], "17.000");
    assert_eq!(a["lines"][0]["qty"], "-2.000");
    assert_eq!(a["value"], "-17.16"); // 163 x 2 / 19 = 17.157
    assert_eq!(
        stock_in(&s, s.rice, main).await,
        ("17.000".into(), "145.84".into())
    );
    // Inventory account still matches the stock value.
    assert_eq!(balance(&pool, "1400").await, 14584);

    // A stocktake that matches the books posts no entry.
    let (status, a) = call(
        &s,
        "POST",
        "/stock/adjustments",
        json!({
            "kind": "count", "date": "2026-12-05", "warehouse_id": main,
            "lines": [{ "item_id": s.rice, "counted": "17" }]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{a}");
    assert!(a["entry_id"].is_null());

    // Its entry cannot be reversed by hand.
    let entry: i64 = sqlx::query_scalar("SELECT entry_id FROM stock_adjustments WHERE number = 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    let (status, body) = call(
        &s,
        "POST",
        &format!("/journal/{entry}/reverse"),
        json!({ "date": "2026-12-06" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "document_entry");

    // Rules.
    let w2 = second_warehouse(&s).await;
    for (body, code) in [
        (
            json!({ "kind": "adjust", "date": "2026-12-06", "warehouse_id": main, "lines": [{ "item_id": s.rice, "qty": "-18" }] }),
            "insufficient_stock",
        ),
        (
            json!({ "kind": "adjust", "date": "2026-12-06", "warehouse_id": w2, "lines": [{ "item_id": s.rice, "qty": "1" }] }),
            "cost_required",
        ),
        (
            json!({ "kind": "adjust", "date": "2026-12-06", "warehouse_id": main, "lines": [{ "item_id": s.service, "qty": "1" }] }),
            "unknown_item",
        ),
        (
            json!({ "kind": "count", "date": "2026-12-06", "warehouse_id": main, "lines": [{ "item_id": s.rice, "counted": "1" }, { "item_id": s.rice, "counted": "2" }] }),
            "duplicate_line",
        ),
        (
            json!({ "kind": "adjust", "date": "2026-12-06", "warehouse_id": main, "lines": [{ "item_id": s.rice, "qty": "0" }] }),
            "invalid_quantity",
        ),
        (
            json!({ "kind": "lost", "date": "2026-12-06", "warehouse_id": main, "lines": [{ "item_id": s.rice, "qty": "1" }] }),
            "invalid_kind",
        ),
    ] {
        let (status, out) = call(&s, "POST", "/stock/adjustments", body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
        assert_eq!(out["code"], code);
    }
    assert_eq!(count_audit(&pool, "stock_adjustment.post").await, 4);
}

#[sqlx::test(migrations = "../../migrations")]
async fn transfers_move_stock_at_average_cost_and_movement_report_follows(pool: PgPool) {
    let s = setup(&pool).await;
    let main = main_warehouse(&pool).await;
    let w2 = second_warehouse(&s).await;
    post(
        &s,
        json!({
            "kind": "purchase", "date": "2026-12-01", "payment": "credit", "party_id": s.supplier,
            "lines": [{ "item_id": s.rice, "qty": "3", "price": "10" }]
        }),
    )
    .await;
    let (status, t) = call(
        &s,
        "POST",
        "/stock/transfers",
        json!({
            "date": "2026-12-02", "from_warehouse_id": main, "to_warehouse_id": w2,
            "lines": [{ "item_id": s.rice, "qty": "1" }]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{t}");
    assert_eq!(t["value"], "10.00");
    assert_eq!(t["to_warehouse_code"], "02");
    assert_eq!(
        stock_in(&s, s.rice, main).await,
        ("2.000".into(), "20.00".into())
    );
    assert_eq!(
        stock_in(&s, s.rice, w2).await,
        ("1.000".into(), "10.00".into())
    );
    // No entry: the inventory account is unchanged.
    assert_eq!(balance(&pool, "1400").await, 3000);

    for (body, code) in [
        (
            json!({ "date": "2026-12-02", "from_warehouse_id": main, "to_warehouse_id": main, "lines": [{ "item_id": s.rice, "qty": "1" }] }),
            "same_warehouse",
        ),
        (
            json!({ "date": "2026-12-02", "from_warehouse_id": w2, "to_warehouse_id": main, "lines": [{ "item_id": s.rice, "qty": "2" }] }),
            "insufficient_stock",
        ),
    ] {
        let (status, out) = call(&s, "POST", "/stock/transfers", body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
        assert_eq!(out["code"], code);
    }

    post(
        &s,
        json!({
            "kind": "sale", "date": "2026-12-03", "payment": "credit", "party_id": s.customer,
            "warehouse_id": w2, "lines": [{ "item_id": s.rice, "qty": "1" }]
        }),
    )
    .await;

    // Movement in the second warehouse from the 2nd: opening 0, in 1, out 1.
    let (status, r) = call(
        &s,
        "GET",
        &format!(
            "/reports/item-movement?item_id={}&warehouse_id={w2}&from=2026-12-02&to=2026-12-31",
            s.rice
        ),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["opening_qty"], "0.000");
    let rows = r["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["doc_type"], "transfer_in");
    assert_eq!(rows[0]["qty_in"], "1.000");
    assert_eq!(rows[1]["doc_type"], "sale");
    assert_eq!(rows[1]["party_name"], "عميل");
    assert_eq!(rows[1]["qty_out"], "1.000");
    assert_eq!(r["closing_qty"], "0.000");
    assert_eq!(r["closing_value"], "0.00");

    // All warehouses from the 2nd: the purchase is in the opening balance.
    let (_, r) = call(
        &s,
        "GET",
        &format!(
            "/reports/item-movement?item_id={}&from=2026-12-02&to=2026-12-31",
            s.rice
        ),
        Value::Null,
    )
    .await;
    assert_eq!(r["opening_qty"], "3.000");
    assert_eq!(r["opening_value"], "30.00");
    assert_eq!(r["rows"].as_array().unwrap().len(), 3);
    assert_eq!(r["total_in"], "1.000");
    assert_eq!(r["total_out"], "2.000");
    assert_eq!(r["closing_qty"], "2.000");
    assert_eq!(r["closing_value"], "20.00");
}
