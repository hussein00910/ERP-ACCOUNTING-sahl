use axum::http::StatusCode;
use erp_server::{AppState, router};
use serde_json::{Value, json};
use sqlx::PgPool;

mod common;
use common::{count_audit, create_user, json_request, login_token, send};

struct Setup {
    app: axum::Router,
    admin: String,
}

async fn setup(pool: &PgPool) -> Setup {
    create_user(pool, "sara", "s3cret-pass", "admin", true).await;
    let app = router(AppState { pool: pool.clone() });
    let admin = login_token(&app, "sara", "s3cret-pass").await;
    Setup { app, admin }
}

async fn post_account(s: &Setup, body: Value) -> (StatusCode, Value) {
    send(
        &s.app,
        json_request("POST", "/accounts", Some(&s.admin), &body),
    )
    .await
}

async fn account_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM accounts")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn create_group_then_leaf(pool: PgPool) {
    let s = setup(&pool).await;

    let (status, group) = post_account(
        &s,
        json!({ "code": "1000", "name_ar": "الأصول", "name_en": "Assets",
                "kind": "asset", "postable": false }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{group}");
    assert_eq!(group["code"], "1000");
    assert_eq!(group["name_ar"], "الأصول");
    assert_eq!(group["name_en"], "Assets");
    assert_eq!(group["kind"], "asset");
    assert_eq!(group["parent_code"], Value::Null);
    assert_eq!(group["postable"], false);
    assert_eq!(group["active"], true);
    let group_id = group["id"].as_i64().unwrap();

    // `postable` defaults to true; name_en is optional.
    let (status, leaf) = post_account(
        &s,
        json!({ "code": "1100", "name_ar": "الصندوق", "kind": "asset", "parent_code": "1000" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{leaf}");
    assert_eq!(leaf["parent_code"], "1000");
    assert_eq!(leaf["postable"], true);
    assert_eq!(leaf["name_en"], Value::Null);
    let leaf_id = leaf["id"].as_i64().unwrap();

    // The rows are stored with the parent link.
    let parent_id: i64 = sqlx::query_scalar("SELECT parent_id FROM accounts WHERE code = '1100'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(parent_id, group_id);

    // Each creation is audited with the new account's id.
    let audited: Vec<(i64, String, Option<i64>)> = sqlx::query_as(
        "SELECT user_id, target_type, target_id FROM audit_log
         WHERE action = 'accounts.create' ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let admin_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'sara'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        audited,
        vec![
            (admin_id, "account".to_string(), Some(group_id)),
            (admin_id, "account".to_string(), Some(leaf_id)),
        ]
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn leaf_kind_must_match_parent_422(pool: PgPool) {
    let s = setup(&pool).await;
    post_account(
        &s,
        json!({ "code": "1000", "name_ar": "الأصول", "kind": "asset", "postable": false }),
    )
    .await;

    let (status, body) = post_account(
        &s,
        json!({ "code": "5100", "name_ar": "مصروف", "kind": "expense", "parent_code": "1000" }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "kind_mismatch");
    assert!(!body["message_ar"].as_str().unwrap().is_empty());

    assert_eq!(account_count(&pool).await, 1);
    assert_eq!(count_audit(&pool, "accounts.create").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn duplicate_code_409(pool: PgPool) {
    let s = setup(&pool).await;
    let first = json!({ "code": "1000", "name_ar": "الأصول", "kind": "asset", "postable": false });
    let (status, _) = post_account(&s, first.clone()).await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, body) = post_account(&s, first).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "duplicate_code");

    assert_eq!(account_count(&pool).await, 1);
    assert_eq!(count_audit(&pool, "accounts.create").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn viewer_without_permission_403_and_audited(pool: PgPool) {
    setup(&pool).await;
    let accountant = create_user(&pool, "ali", "s3cret-pass", "accountant", true).await;
    let app = router(AppState { pool: pool.clone() });
    let token = login_token(&app, "ali", "s3cret-pass").await;

    let (status, body) = send(
        &app,
        json_request(
            "POST",
            "/accounts",
            Some(&token),
            &json!({ "code": "1000", "name_ar": "الأصول", "kind": "asset" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "forbidden");

    // The denial is audited against the acting user and committed.
    let row: (Option<i64>, Value) =
        sqlx::query_as("SELECT user_id, details FROM audit_log WHERE action = 'auth.forbidden'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(row.0, Some(accountant));
    assert_eq!(row.1["permission"], "accounts.write");

    // Nothing was created, and no creation was audited.
    assert_eq!(account_count(&pool).await, 0);
    assert_eq!(count_audit(&pool, "accounts.create").await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn forbidden_is_checked_before_body_validation(pool: PgPool) {
    setup(&pool).await;
    create_user(&pool, "ali", "s3cret-pass", "accountant", true).await;
    let app = router(AppState { pool: pool.clone() });
    let token = login_token(&app, "ali", "s3cret-pass").await;

    // A malformed body from a user without permission is still a 403.
    let (status, body) = send(
        &app,
        json_request("POST", "/accounts", Some(&token), &json!({ "oops": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "forbidden");
    assert_eq!(count_audit(&pool, "auth.forbidden").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn rule_violations_have_specific_codes(pool: PgPool) {
    let s = setup(&pool).await;
    post_account(
        &s,
        json!({ "code": "1000", "name_ar": "الأصول", "kind": "asset", "postable": false }),
    )
    .await;
    post_account(
        &s,
        json!({ "code": "1100", "name_ar": "الصندوق", "kind": "asset", "parent_code": "1000" }),
    )
    .await;

    let cases = [
        (
            json!({ "code": "1200", "name_ar": "س", "kind": "bogus" }),
            "invalid_kind",
        ),
        (
            json!({ "code": "1200", "name_ar": "س", "kind": "Asset" }),
            "invalid_kind",
        ),
        (
            json!({ "code": "1200", "name_ar": "س", "kind": "asset", "parent_code": "9999" }),
            "unknown_parent",
        ),
        (
            json!({ "code": "1110", "name_ar": "س", "kind": "asset", "parent_code": "1100" }),
            "parent_not_group",
        ),
        (
            json!({ "code": "  ", "name_ar": "س", "kind": "asset" }),
            "empty_code",
        ),
        (
            json!({ "code": "1200", "name_ar": "  ", "kind": "asset" }),
            "empty_name",
        ),
        // Missing required field and wrong types use the shared body error.
        (json!({ "code": "1200", "kind": "asset" }), "invalid_body"),
        (
            json!({ "code": 1200, "name_ar": "س", "kind": "asset" }),
            "invalid_body",
        ),
    ];
    for (body, expected) in cases {
        let (status, response) = post_account(&s, body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(response["code"], expected, "{body}");
    }
    assert_eq!(account_count(&pool).await, 2);
}

#[sqlx::test(migrations = "../../migrations")]
async fn control_characters_and_overlong_text_are_422_not_500(pool: PgPool) {
    let s = setup(&pool).await;
    post_account(
        &s,
        json!({ "code": "1000", "name_ar": "الأصول", "kind": "asset", "postable": false }),
    )
    .await;

    let long_code = "9".repeat(33);
    let huge_code = "9".repeat(5000);
    let long_name = "أ".repeat(201);
    let cases = [
        (
            json!({ "code": "12\u{0}0", "name_ar": "س", "kind": "asset" }),
            "invalid_code",
        ),
        (
            json!({ "code": "1200", "name_ar": "س\u{0}", "kind": "asset" }),
            "invalid_name",
        ),
        (
            json!({ "code": "1200", "name_ar": "س", "name_en": "a\u{0}b", "kind": "asset" }),
            "invalid_name",
        ),
        (
            json!({ "code": "1200", "name_ar": "س", "kind": "asset", "parent_code": "10\u{0}0" }),
            "invalid_code",
        ),
        (
            json!({ "code": "1200", "name_ar": "س\nص", "kind": "asset" }),
            "invalid_name",
        ),
        (
            json!({ "code": long_code, "name_ar": "س", "kind": "asset" }),
            "invalid_code",
        ),
        (
            json!({ "code": huge_code, "name_ar": "س", "kind": "asset" }),
            "invalid_code",
        ),
        (
            json!({ "code": "1200", "name_ar": long_name, "kind": "asset" }),
            "invalid_name",
        ),
        (
            json!({ "code": "1200", "name_ar": "س", "name_en": "e".repeat(201), "kind": "asset" }),
            "invalid_name",
        ),
        (
            json!({ "code": "1200", "name_ar": "س", "kind": "asset", "parent_code": "9".repeat(33) }),
            "invalid_code",
        ),
    ];
    for (body, expected) in cases {
        let (status, response) = post_account(&s, body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{expected}");
        assert_eq!(response["code"], expected);
    }
    assert_eq!(account_count(&pool).await, 1);
    assert_eq!(count_audit(&pool, "accounts.create").await, 1);

    // Limits are inclusive, and Arabic text is fine.
    let (status, _) = post_account(
        &s,
        json!({ "code": "9".repeat(32), "name_ar": "أ".repeat(200),
                "name_en": "e".repeat(200), "kind": "asset" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
}

#[sqlx::test(migrations = "../../migrations")]
async fn unprocessable_messages_depend_on_the_code(pool: PgPool) {
    let s = setup(&pool).await;
    let (_, kind) = post_account(&s, json!({ "code": "1", "name_ar": "س", "kind": "x" })).await;
    let (_, name) = post_account(&s, json!({ "code": "1", "name_ar": " ", "kind": "asset" })).await;
    let (_, body) = post_account(&s, json!({ "code": "1" })).await;
    assert_eq!(kind["code"], "invalid_kind");
    assert_eq!(name["code"], "empty_name");
    assert_eq!(body["code"], "invalid_body");
    let messages = [
        &kind["message_ar"],
        &name["message_ar"],
        &body["message_ar"],
    ];
    assert!(messages[0] != messages[1] && messages[1] != messages[2] && messages[0] != messages[2]);
}

#[sqlx::test(migrations = "../../migrations")]
async fn list_is_ordered_by_code_and_open_to_any_user(pool: PgPool) {
    let s = setup(&pool).await;
    // Created out of order on purpose.
    for body in [
        json!({ "code": "2000", "name_ar": "الخصوم", "kind": "liability", "postable": false }),
        json!({ "code": "1000", "name_ar": "الأصول", "kind": "asset", "postable": false }),
        json!({ "code": "1100", "name_ar": "الصندوق", "kind": "asset", "parent_code": "1000" }),
    ] {
        let (status, _) = post_account(&s, body).await;
        assert_eq!(status, StatusCode::CREATED);
    }

    // An accountant (no accounts.write) may read the chart.
    create_user(&pool, "ali", "s3cret-pass", "accountant", true).await;
    let token = login_token(&s.app, "ali", "s3cret-pass").await;
    let (status, body) = send(
        &s.app,
        json_request("GET", "/accounts", Some(&token), &json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list = body.as_array().unwrap();
    let codes: Vec<&str> = list.iter().map(|a| a["code"].as_str().unwrap()).collect();
    assert_eq!(codes, ["1000", "1100", "2000"]);
    assert_eq!(list[1]["parent_code"], "1000");
    assert_eq!(list[1]["postable"], true);
    assert_eq!(list[2]["kind"], "liability");
    assert_eq!(count_audit(&pool, "auth.forbidden").await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn unauthenticated_requests_401(pool: PgPool) {
    let s = setup(&pool).await;

    let (status, body) = send(&s.app, json_request("GET", "/accounts", None, &json!({}))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "unauthorized");

    let (status, _) = send(
        &s.app,
        json_request(
            "POST",
            "/accounts",
            None,
            &json!({ "code": "1000", "name_ar": "الأصول", "kind": "asset" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(account_count(&pool).await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn load_chart_loads_all_accounts_parents_first(pool: PgPool) {
    // Insert a child with a LOWER id than its parent, which a plain
    // ORDER BY id load would feed to Chart::add in the wrong order.
    sqlx::query(
        "INSERT INTO accounts (id, code, name_ar, kind, parent_id, is_postable)
         OVERRIDING SYSTEM VALUE VALUES (1, '1100', 'الصندوق', 'asset', 2, true),
                                        (2, '1000', 'الأصول',  'asset', NULL, false)",
    )
    .execute(&pool)
    .await
    .unwrap();

    let chart = erp_server::accounts::load_chart(&pool).await.unwrap();
    assert_eq!(chart.len(), 2);
    let leaf = chart.get("1100").unwrap();
    assert_eq!(leaf.parent.as_deref(), Some("1000"));
    assert!(leaf.postable);
    assert!(!chart.get("1000").unwrap().postable);
}

#[sqlx::test(migrations = "../../migrations")]
async fn unknown_fields_are_rejected_on_accounts(pool: PgPool) {
    let s = setup(&pool).await;
    let (status, body) = post_account(
        &s,
        json!({ "code": "1000", "name_ar": "الأصول", "kind": "asset", "postible": false }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_body");
    assert_eq!(account_count(&pool).await, 0);
    assert_eq!(count_audit(&pool, "accounts.create").await, 0);
}
