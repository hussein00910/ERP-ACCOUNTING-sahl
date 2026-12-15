use axum::http::StatusCode;
use erp_server::{AppState, router};
use serde_json::{Value, json};
use sqlx::PgPool;

mod common;
use common::{count_audit, create_user, json_request, login_request, login_token, send};

struct Setup {
    app: axum::Router,
    admin: String,
    admin_id: i64,
}

async fn setup(pool: &PgPool) -> Setup {
    let admin_id = create_user(pool, "boss", "boss-pass-123", "admin", true).await;
    let app = router(AppState { pool: pool.clone() });
    let admin = login_token(&app, "boss", "boss-pass-123").await;
    Setup {
        app,
        admin,
        admin_id,
    }
}

async fn call(s: &Setup, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    send(&s.app, json_request(method, uri, Some(&s.admin), &body)).await
}

fn new_user(name: &str, role: &str) -> Value {
    json!({ "username": name, "password": "a-strong-pass-1", "role": role })
}

#[sqlx::test(migrations = "../../migrations")]
async fn admin_creates_lists_and_the_user_logs_in(pool: PgPool) {
    let s = setup(&pool).await;
    let (status, body) = call(&s, "POST", "/users", new_user(" سارة ", "accountant")).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id = body["id"].as_i64().unwrap();

    let (status, body) = call(&s, "GET", "/users", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let users = body.as_array().unwrap();
    assert_eq!(users.len(), 2);
    let sara = users.iter().find(|u| u["id"] == id).unwrap();
    assert_eq!(sara["username"], "سارة");
    assert_eq!(sara["role"], "accountant");
    assert_eq!(sara["active"], true);

    let token = login_token(&s.app, "سارة", "a-strong-pass-1").await;
    let (_, me) = send(
        &s.app,
        json_request("GET", "/auth/me", Some(&token), &Value::Null),
    )
    .await;
    assert_eq!(me["username"], "سارة");
    assert_eq!(me["role"], "accountant");
    assert_eq!(count_audit(&pool, "user.create").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn create_rejects_bad_input(pool: PgPool) {
    let s = setup(&pool).await;
    for (body, status, code) in [
        (
            new_user("ab", "admin"),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_username",
        ),
        (
            new_user("two words", "admin"),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_username",
        ),
        (
            json!({ "username": "sami", "password": "short", "role": "admin" }),
            StatusCode::UNPROCESSABLE_ENTITY,
            "weak_password",
        ),
        (
            new_user("sami", "owner"),
            StatusCode::UNPROCESSABLE_ENTITY,
            "unknown_role",
        ),
        (
            new_user("boss", "admin"),
            StatusCode::CONFLICT,
            "duplicate_username",
        ),
    ] {
        let (got, body) = call(&s, "POST", "/users", body).await;
        assert_eq!(got, status, "{body}");
        assert_eq!(body["code"], code);
    }
    assert_eq!(count_audit(&pool, "user.create").await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn accountant_cannot_manage_users_or_read_the_log(pool: PgPool) {
    let s = setup(&pool).await;
    create_user(&pool, "huda", "h-pass-123", "accountant", true).await;
    let token = login_token(&s.app, "huda", "h-pass-123").await;
    for (method, uri, body) in [
        ("GET", "/users", Value::Null),
        ("GET", "/roles", Value::Null),
        ("GET", "/audit", Value::Null),
        ("POST", "/users", new_user("sami", "admin")),
        ("PATCH", "/users/1", json!({ "active": false })),
    ] {
        let (status, _) = send(&s.app, json_request(method, uri, Some(&token), &body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
    }
    assert_eq!(count_audit(&pool, "auth.forbidden").await, 5);
}

#[sqlx::test(migrations = "../../migrations")]
async fn deactivating_ends_sessions_and_blocks_login(pool: PgPool) {
    let s = setup(&pool).await;
    let id = create_user(&pool, "huda", "h-pass-123", "accountant", true).await;
    let token = login_token(&s.app, "huda", "h-pass-123").await;

    let (status, body) = call(
        &s,
        "PATCH",
        &format!("/users/{id}"),
        json!({ "active": false }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _) = send(
        &s.app,
        json_request("GET", "/auth/me", Some(&token), &Value::Null),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = send(&s.app, login_request("huda", "h-pass-123")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Reactivate with a new password and a new role.
    let (status, _) = call(
        &s,
        "PATCH",
        &format!("/users/{id}"),
        json!({ "active": true, "password": "new-pass-12345", "role": "admin" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let token = login_token(&s.app, "huda", "new-pass-12345").await;
    let (_, me) = send(
        &s.app,
        json_request("GET", "/auth/me", Some(&token), &Value::Null),
    )
    .await;
    assert_eq!(me["role"], "admin");
    assert_eq!(count_audit(&pool, "user.update").await, 2);
}

#[sqlx::test(migrations = "../../migrations")]
async fn the_last_admin_cannot_be_removed(pool: PgPool) {
    let s = setup(&pool).await;
    let uri = format!("/users/{}", s.admin_id);
    for body in [json!({ "active": false }), json!({ "role": "accountant" })] {
        let (status, body) = call(&s, "PATCH", &uri, body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["code"], "last_admin");
    }
    // With a second admin, the first can step down.
    create_user(&pool, "deputy", "deputy-pass-1", "admin", true).await;
    let (status, _) = call(&s, "PATCH", &uri, json!({ "role": "accountant" })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(count_audit(&pool, "user.update").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn update_unknown_user_or_empty_body(pool: PgPool) {
    let s = setup(&pool).await;
    let (status, _) = call(&s, "PATCH", "/users/9999", json!({ "active": true })).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = call(&s, "PATCH", &format!("/users/{}", s.admin_id), json!({})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_body");
}

#[sqlx::test(migrations = "../../migrations")]
async fn roles_list_their_permissions(pool: PgPool) {
    let s = setup(&pool).await;
    let (status, body) = call(&s, "GET", "/roles", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let roles = body.as_array().unwrap();
    assert_eq!(roles[0]["name"], "admin");
    assert!(
        roles[0]["permissions"]
            .as_array()
            .unwrap()
            .contains(&json!("audit.read"))
    );
    assert_eq!(roles[1]["name"], "accountant");
    assert!(
        !roles[1]["permissions"]
            .as_array()
            .unwrap()
            .contains(&json!("users.manage"))
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn audit_log_filters_and_pages(pool: PgPool) {
    let s = setup(&pool).await;
    for name in ["user-one", "user-two", "user-three"] {
        call(&s, "POST", "/users", new_user(name, "accountant")).await;
    }
    // boss logged in once, then created three users.
    let (status, body) = call(&s, "GET", "/audit?action=user.&limit=2", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows = body["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["action"], "user.create");
    assert_eq!(rows[0]["username"], "boss");
    assert_eq!(rows[0]["details"]["username"], "user-three");
    let next = body["next_before_id"].as_i64().unwrap();

    let (_, body) = call(
        &s,
        "GET",
        &format!("/audit?action=user.&before_id={next}"),
        Value::Null,
    )
    .await;
    let rows = body["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["details"]["username"], "user-one");
    assert!(body["next_before_id"].is_null());

    let (_, body) = call(&s, "GET", "/audit?action=auth.login", Value::Null).await;
    assert_eq!(body["rows"].as_array().unwrap().len(), 1);

    // Today in any zone includes the rows; a past day does not.
    let (_, body) = call(
        &s,
        "GET",
        "/audit?from=2000-01-01&to=2000-01-02&tz_offset=180",
        Value::Null,
    )
    .await;
    assert!(body["rows"].as_array().unwrap().is_empty());

    for (uri, code) in [
        ("/audit?from=2026-02-30", "invalid_date"),
        ("/audit?from=2026-03-02&to=2026-03-01", "invalid_range"),
        ("/audit?tz_offset=9000", "invalid_tz_offset"),
    ] {
        let (status, body) = call(&s, "GET", uri, Value::Null).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{uri}");
        assert_eq!(body["code"], code);
    }
}
