use axum::http::StatusCode;
use erp_server::{AppState, router};
use serde_json::{Value, json};
use sqlx::PgPool;

mod common;
use common::{count_audit, create_user, json_request, login_token, seed_standard_chart, send};

struct Setup {
    app: axum::Router,
    admin: String,
}

/// Standard chart plus a customers group `1300` and a suppliers group `2200`.
async fn setup(pool: &PgPool) -> Setup {
    seed_standard_chart(pool).await;
    for (code, name, kind, parent) in [
        ("1300", "العملاء - تفصيلي", "asset", "1000"),
        ("2200", "الموردون", "liability", "2000"),
    ] {
        sqlx::query(
            "INSERT INTO accounts (code, name_ar, kind, parent_id, is_postable)
             VALUES ($1, $2, $3, (SELECT id FROM accounts WHERE code = $4), FALSE)",
        )
        .bind(code)
        .bind(name)
        .bind(kind)
        .bind(parent)
        .execute(pool)
        .await
        .unwrap();
    }
    create_user(pool, "boss", "boss-pass-123", "admin", true).await;
    let app = router(AppState { pool: pool.clone() });
    let admin = login_token(&app, "boss", "boss-pass-123").await;
    Setup { app, admin }
}

async fn call(s: &Setup, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    send(&s.app, json_request(method, uri, Some(&s.admin), &body)).await
}

async fn configure_groups(s: &Setup) {
    let (status, body) = call(
        s,
        "PUT",
        "/settings/posting",
        json!({ "customers_group": "1300", "suppliers_group": "2200" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[sqlx::test(migrations = "../../migrations")]
async fn posting_settings_are_validated_and_listed(pool: PgPool) {
    let s = setup(&pool).await;
    let (status, body) = call(&s, "GET", "/settings/posting", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let rows = body.as_array().unwrap();
    assert_eq!(rows.len(), 10);
    assert!(rows.iter().all(|r| r["account_code"].is_null()));

    for (req, code) in [
        (json!({}), "invalid_body"),
        (json!({ "bonus": "4100" }), "unknown_setting"),
        (json!({ "sales": "9999" }), "unknown_account"),
        (json!({ "sales": "5100" }), "setting_kind_mismatch"),
        (json!({ "sales": "4000" }), "not_postable"),
        (json!({ "customers_group": "1200" }), "setting_needs_group"),
    ] {
        let (status, body) = call(&s, "PUT", "/settings/posting", req.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{req}");
        assert_eq!(body["code"], code, "{req}");
    }

    let (status, body) = call(
        &s,
        "PUT",
        "/settings/posting",
        json!({ "sales": "4100", "vat_output": "2100", "cash": "1100" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let get = |k: &str| {
        body.as_array()
            .unwrap()
            .iter()
            .find(|r| r["key"] == k)
            .unwrap()["account_code"]
            .clone()
    };
    assert_eq!(get("sales"), "4100");
    assert_eq!(get("vat_output"), "2100");
    assert_eq!(get("cash"), "1100");
    assert!(get("cogs").is_null());
    assert_eq!(count_audit(&pool, "settings.posting").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn party_gets_its_own_account_under_the_group(pool: PgPool) {
    let s = setup(&pool).await;
    let new_customer = json!({ "kind": "customer", "name_ar": "مؤسسة النور" });
    let (status, body) = call(&s, "POST", "/parties", new_customer.clone()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "group_not_configured");

    configure_groups(&s).await;
    let (status, body) = call(
        &s,
        "POST",
        "/parties",
        json!({
            "kind": "customer",
            "name_ar": " مؤسسة النور ",
            "vat_number": "300000000000003",
            "phone": "0500000000"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["account_code"], "13000001");
    assert_eq!(body["name_ar"], "مؤسسة النور");
    let id = body["id"].as_i64().unwrap();

    let (_, body) = call(
        &s,
        "POST",
        "/parties",
        json!({ "kind": "customer", "name_ar": "ب" }),
    )
    .await;
    assert_eq!(body["account_code"], "13000002");
    let (_, body) = call(
        &s,
        "POST",
        "/parties",
        json!({ "kind": "supplier", "name_ar": "مورد" }),
    )
    .await;
    assert_eq!(body["account_code"], "22000001");

    // The account is a postable asset sub-account of 1300 with the party's name.
    let (kind, postable, parent): (String, bool, String) = sqlx::query_as(
        "SELECT a.kind, a.is_postable, p.code FROM accounts a
         JOIN accounts p ON p.id = a.parent_id WHERE a.code = '13000001'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (kind.as_str(), postable, parent.as_str()),
        ("asset", true, "1300")
    );

    // Renaming the party renames its account too.
    let (status, body) = call(
        &s,
        "PATCH",
        &format!("/parties/{id}"),
        json!({ "name_ar": "شركة النور", "active": false }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let name: String = sqlx::query_scalar("SELECT name_ar FROM accounts WHERE code = '13000001'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(name, "شركة النور");

    let (_, body) = call(&s, "GET", "/parties?kind=customer", Value::Null).await;
    let list = body.as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["name_ar"], "شركة النور");
    assert_eq!(list[0]["active"], false);
    assert_eq!(count_audit(&pool, "party.create").await, 3);
    assert_eq!(count_audit(&pool, "party.update").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn party_input_is_validated(pool: PgPool) {
    let s = setup(&pool).await;
    configure_groups(&s).await;
    for (req, code) in [
        (
            json!({ "kind": "agent", "name_ar": "س" }),
            "invalid_party_kind",
        ),
        (json!({ "kind": "customer", "name_ar": " " }), "empty_name"),
        (
            json!({ "kind": "customer", "name_ar": "س", "vat_number": "123" }),
            "invalid_vat_number",
        ),
        (
            json!({ "kind": "customer", "name_ar": "س", "vat_number": "100000000000003" }),
            "invalid_vat_number",
        ),
        (
            json!({ "kind": "customer", "name_ar": "س", "phone": "0".repeat(41) }),
            "invalid_phone",
        ),
    ] {
        let (status, body) = call(&s, "POST", "/parties", req.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{req}");
        assert_eq!(body["code"], code, "{req}");
    }
    let (status, _) = call(&s, "PATCH", "/parties/999", json!({ "active": false })).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "../../migrations")]
async fn items_and_warehouses(pool: PgPool) {
    let s = setup(&pool).await;
    let (status, body) = call(&s, "GET", "/warehouses", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(body[0]["code"], "01");

    let (status, body) = call(
        &s,
        "POST",
        "/warehouses",
        json!({ "code": "02", "name_ar": "مستودع جدة" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, body) = call(
        &s,
        "POST",
        "/warehouses",
        json!({ "code": "02", "name_ar": "x" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "duplicate_warehouse");

    let (status, body) = call(
        &s,
        "POST",
        "/items",
        json!({
            "code": "A-1", "barcode": "6281000000001", "name_ar": "أرز بسمتي",
            "unit_ar": "كيس", "kind": "stock", "sale_price": "45.5",
            "min_qty": "2.5"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["sale_price"], "45.50");
    assert_eq!(body["vat_rate"], "15.00");
    assert_eq!(body["min_qty"], "2.500");
    let id = body["id"].as_i64().unwrap();

    for (req, status, code) in [
        (
            json!({ "code": "A-1", "name_ar": "x", "unit_ar": "حبة", "kind": "stock" }),
            StatusCode::CONFLICT,
            "duplicate_item",
        ),
        (
            json!({ "code": "B", "barcode": "6281000000001", "name_ar": "x", "unit_ar": "حبة", "kind": "stock" }),
            StatusCode::CONFLICT,
            "duplicate_item",
        ),
        (
            json!({ "code": "B", "name_ar": "x", "unit_ar": "حبة", "kind": "stock", "vat_rate": "101" }),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_vat_rate",
        ),
        (
            json!({ "code": "B", "name_ar": "x", "unit_ar": "حبة", "kind": "stock", "min_qty": "1.0005" }),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_quantity",
        ),
        (
            json!({ "code": "B", "name_ar": "x", "unit_ar": "حبة", "kind": "thing" }),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_item_kind",
        ),
        (
            json!({ "code": "B", "name_ar": "x", "unit_ar": "حبة", "kind": "stock", "sale_price": "-1" }),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_amount",
        ),
    ] {
        let (got, body) = call(&s, "POST", "/items", req.clone()).await;
        assert_eq!(got, status, "{req}: {body}");
        assert_eq!(body["code"], code, "{req}");
    }

    let (status, body) = call(
        &s,
        "PATCH",
        &format!("/items/{id}"),
        json!({ "vat_rate": "0", "sale_price": "50" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["vat_rate"], "0.00");
    assert_eq!(body["sale_price"], "50.00");
    let (_, body) = call(&s, "GET", "/items", Value::Null).await;
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(count_audit(&pool, "item.create").await, 1);
    assert_eq!(count_audit(&pool, "item.update").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn accountant_writes_master_data_but_not_settings(pool: PgPool) {
    let s = setup(&pool).await;
    create_user(&pool, "huda", "h-pass-123", "accountant", true).await;
    let acc = login_token(&s.app, "huda", "h-pass-123").await;
    // Accountants keep master data but not the posting settings.
    let (status, _) = send(
        &s.app,
        json_request(
            "PUT",
            "/settings/posting",
            Some(&acc),
            &json!({ "sales": "4100" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = send(
        &s.app,
        json_request(
            "POST",
            "/items",
            Some(&acc),
            &json!({ "code": "Z", "name_ar": "ز", "unit_ar": "حبة", "kind": "service" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}
