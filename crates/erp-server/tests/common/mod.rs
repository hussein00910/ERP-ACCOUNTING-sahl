//! Helpers shared by the HTTP-level integration tests.
#![allow(dead_code)] // each test binary uses a different subset

use argon2::{Argon2, Params, PasswordHasher};
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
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
