//! Helpers shared by the HTTP-level integration tests.
#![allow(dead_code)] // each test binary uses a different subset

use argon2::{Argon2, Params, PasswordHasher};
use axum::{
    Router,
    body::{Body, Bytes},
    http::{HeaderMap, Request, StatusCode, header},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

/// Fast-but-valid Argon2id PHC hash for tests (production uses crate defaults).
pub fn fast_hash(password: &str) -> String {
    let params = Params::new(Params::MIN_M_COST, 1, 1, None).unwrap();
    Argon2::from(params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

pub async fn create_user(
    pool: &PgPool,
    username: &str,
    password: &str,
    role: &str,
    active: bool,
) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO users (username, password_hash, role_id, active)
         SELECT $1, $2, id, $4 FROM roles WHERE name = $3
         RETURNING id",
    )
    .bind(username)
    .bind(fast_hash(password))
    .bind(role)
    .bind(active)
    .fetch_one(pool)
    .await
    .unwrap()
}

pub async fn send(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, body)
}

pub fn login_request(username: &str, password: &str) -> Request<Body> {
    Request::post("/auth/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "username": username, "password": password }).to_string(),
        ))
        .unwrap()
}

pub fn me_request(token: Option<&str>) -> Request<Body> {
    let mut builder = Request::get("/auth/me");
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    builder.body(Body::empty()).unwrap()
}

/// JSON request with an optional bearer token.
pub fn json_request(method: &str, uri: &str, token: Option<&str>, body: &Value) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    builder.body(Body::from(body.to_string())).unwrap()
}

pub async fn count_audit(pool: &PgPool, action: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = $1")
        .bind(action)
        .fetch_one(pool)
        .await
        .unwrap()
}

pub async fn login_token(app: &Router, username: &str, password: &str) -> String {
    let (status, body) = send(app, login_request(username, password)).await;
    assert_eq!(status, StatusCode::OK, "login failed: {body}");
    body["token"].as_str().unwrap().to_string()
}

/// Sends a request and returns the raw response: status, headers and body
/// bytes (for file downloads, which are not JSON).
pub async fn send_raw(app: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, Bytes) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, bytes)
}

/// The shared report chart: `1000` group asset -> `1100` الصندوق, `1200`
/// العملاء; `2000` group liability -> `2100` ضريبة القيمة المضافة; `3000`
/// group equity -> `3100` رأس المال; `4000` group revenue -> `4100`
/// المبيعات; `5000` group expense -> `5100` الإيجار.
pub async fn seed_standard_chart(pool: &PgPool) {
    for (code, name, kind, parent, postable) in [
        ("1000", "الأصول", "asset", None, false),
        ("1100", "الصندوق", "asset", Some("1000"), true),
        ("1200", "العملاء", "asset", Some("1000"), true),
        ("2000", "الخصوم", "liability", None, false),
        (
            "2100",
            "ضريبة القيمة المضافة",
            "liability",
            Some("2000"),
            true,
        ),
        ("3000", "حقوق الملكية", "equity", None, false),
        ("3100", "رأس المال", "equity", Some("3000"), true),
        ("4000", "الإيرادات", "revenue", None, false),
        ("4100", "المبيعات", "revenue", Some("4000"), true),
        ("5000", "المصروفات", "expense", None, false),
        ("5100", "الإيجار", "expense", Some("5000"), true),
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
}

/// Posts one journal entry on the default branch and returns its id.
pub async fn post_entry(app: &Router, token: &str, date: &str, memo: &str, lines: Value) -> i64 {
    let body = json!({ "date": date, "branch_id": null, "memo": memo, "lines": lines });
    let (status, response) = send(app, json_request("POST", "/journal", Some(token), &body)).await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    response["id"].as_i64().unwrap()
}

/// The shared report scenario on [`seed_standard_chart`]: capital on
/// 2026-01-01 (Dr 1100 / Cr 3100 50000.00), a credit sale on 2026-02-10
/// (Dr 1200 1150.00 / Cr 4100 1000.00 / Cr 2100 150.00) and rent on
/// 2026-03-05 (Dr 5100 / Cr 1100 300.00). Returns the three entry ids.
pub async fn post_standard_entries(app: &Router, token: &str) -> (i64, i64, i64) {
    let capital = post_entry(
        app,
        token,
        "2026-01-01",
        "رأس المال",
        json!([
            { "account": "1100", "debit": "50000.00" },
            { "account": "3100", "credit": "50000.00" },
        ]),
    )
    .await;
    let sale = post_entry(
        app,
        token,
        "2026-02-10",
        "فاتورة بيع آجلة",
        json!([
            { "account": "1200", "debit": "1150.00" },
            { "account": "4100", "credit": "1000.00" },
            { "account": "2100", "credit": "150.00" },
        ]),
    )
    .await;
    let rent = post_entry(
        app,
        token,
        "2026-03-05",
        "إيجار",
        json!([
            { "account": "5100", "debit": "300.00" },
            { "account": "1100", "credit": "300.00" },
        ]),
    )
    .await;
    (capital, sale, rent)
}
