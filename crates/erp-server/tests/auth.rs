use std::collections::HashSet;

use argon2::{Argon2, Params, PasswordHasher};
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use erp_server::{
    ApiError, AppState,
    audit::audit,
    auth::{AuthUser, bootstrap_admin},
    router,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

/// Fast-but-valid Argon2id PHC hash for tests (production uses crate defaults).
fn fast_hash(password: &str) -> String {
    let params = Params::new(Params::MIN_M_COST, 1, 1, None).unwrap();
    Argon2::from(params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

async fn create_user(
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

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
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

fn login_request(username: &str, password: &str) -> Request<Body> {
    Request::post("/auth/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "username": username, "password": password }).to_string(),
        ))
        .unwrap()
}

fn me_request(token: Option<&str>) -> Request<Body> {
    let mut builder = Request::get("/auth/me");
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    builder.body(Body::empty()).unwrap()
}

async fn count_audit(pool: &PgPool, action: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = $1")
        .bind(action)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn login_token(app: &Router, username: &str, password: &str) -> String {
    let (status, body) = send(app, login_request(username, password)).await;
    assert_eq!(status, StatusCode::OK, "login failed: {body}");
    body["token"].as_str().unwrap().to_string()
}

#[sqlx::test(migrations = "../../migrations")]
async fn login_ok_returns_token(pool: PgPool) {
    let id = create_user(&pool, "sara", "s3cret-pass", "admin", true).await;
    let app = router(AppState { pool: pool.clone() });

    let token = login_token(&app, "sara", "s3cret-pass").await;
    assert_eq!(token.len(), 64, "32 random bytes hex-encoded");

    // Only the SHA-256 hash of the token is stored, never the token itself.
    let stored: Vec<u8> = sqlx::query_scalar("SELECT token_hash FROM sessions WHERE user_id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stored.len(), 32);
    assert_ne!(hex::encode(&stored), token);

    // The token works on a protected route and carries the role's permissions.
    let (status, body) = send(&app, me_request(Some(&token))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["id"], id);
    let perms: HashSet<&str> = body["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    let expected: HashSet<&str> = [
        "accounts.write",
        "journal.post",
        "journal.reverse",
        "reports.read",
        "users.manage",
    ]
    .into();
    assert_eq!(perms, expected);

    // Successful login is audited against the user.
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE action = 'auth.login' AND user_id = $1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(audited, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn login_wrong_password_401_and_audited(pool: PgPool) {
    create_user(&pool, "sara", "s3cret-pass", "admin", true).await;
    let app = router(AppState { pool: pool.clone() });

    let (status, wrong_password) = send(&app, login_request("sara", "nope")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(wrong_password["code"], "unauthorized");

    // Unknown username gives the identical response (no user enumeration).
    let (status, unknown_user) = send(&app, login_request("ghost", "nope")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(unknown_user, wrong_password);

    assert_eq!(count_audit(&pool, "auth.login_failed").await, 2);
    let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sessions, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn inactive_user_cannot_log_in(pool: PgPool) {
    create_user(&pool, "old", "s3cret-pass", "accountant", false).await;
    let app = router(AppState { pool: pool.clone() });

    let (status, _) = send(&app, login_request("old", "s3cret-pass")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(count_audit(&pool, "auth.login_failed").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn protected_route_without_token_401(pool: PgPool) {
    let app = router(AppState { pool: pool.clone() });

    let (status, body) = send(&app, me_request(None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "unauthorized");

    let (status, _) = send(&app, me_request(Some("deadbeef"))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    assert_eq!(count_audit(&pool, "auth.denied").await, 2);
}

#[sqlx::test(migrations = "../../migrations")]
async fn expired_token_401(pool: PgPool) {
    create_user(&pool, "sara", "s3cret-pass", "admin", true).await;
    let app = router(AppState { pool: pool.clone() });
    let token = login_token(&app, "sara", "s3cret-pass").await;

    // Sessions last 12 hours.
    let hours: f64 = sqlx::query_scalar(
        "SELECT (EXTRACT(EPOCH FROM expires_at - now()) / 3600)::float8 FROM sessions",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!((11.9..=12.0).contains(&hours), "expiry was {hours}h");

    sqlx::query("UPDATE sessions SET expires_at = now() - interval '1 second'")
        .execute(&pool)
        .await
        .unwrap();

    let (status, _) = send(&app, me_request(Some(&token))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(count_audit(&pool, "auth.denied").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn deactivated_user_token_401(pool: PgPool) {
    let id = create_user(&pool, "sara", "s3cret-pass", "admin", true).await;
    let app = router(AppState { pool: pool.clone() });
    let token = login_token(&app, "sara", "s3cret-pass").await;

    sqlx::query("UPDATE users SET active = false WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();

    let (status, _) = send(&app, me_request(Some(&token))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrations = "../../migrations")]
async fn accountant_lacks_accounts_write(pool: PgPool) {
    create_user(&pool, "ali", "s3cret-pass", "accountant", true).await;
    let app = router(AppState { pool: pool.clone() });
    let token = login_token(&app, "ali", "s3cret-pass").await;

    let (status, body) = send(&app, me_request(Some(&token))).await;
    assert_eq!(status, StatusCode::OK);
    let user = AuthUser {
        id: body["id"].as_i64().unwrap(),
        permissions: body["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap().to_string())
            .collect(),
    };
    let expected: HashSet<String> = ["journal.post", "journal.reverse", "reports.read"]
        .map(String::from)
        .into();
    assert_eq!(user.permissions, expected);

    assert!(matches!(
        user.require("accounts.write"),
        Err(ApiError::Forbidden)
    ));
    assert!(matches!(
        user.require("users.manage"),
        Err(ApiError::Forbidden)
    ));
    assert!(user.require("journal.post").is_ok());
}

#[sqlx::test(migrations = "../../migrations")]
async fn forbidden_attempt_is_audited_in_own_transaction(pool: PgPool) {
    let id = create_user(&pool, "ali", "s3cret-pass", "accountant", true).await;
    let user = AuthUser {
        id,
        permissions: ["journal.post".to_string()].into(),
    };

    // A handler's transaction is open when the permission check fails…
    let mut tx = pool.begin().await.unwrap();
    audit(
        &mut tx,
        Some(id),
        "handler.work",
        "account",
        None,
        json!({}),
    )
    .await
    .unwrap();
    let denied = user.authorize(&pool, "accounts.write").await;
    assert!(matches!(denied, Err(ApiError::Forbidden)));
    // …and is rolled back because the handler returns the error.
    tx.rollback().await.unwrap();

    assert_eq!(count_audit(&pool, "handler.work").await, 0);
    let row: (Option<i64>, Value) =
        sqlx::query_as("SELECT user_id, details FROM audit_log WHERE action = 'auth.forbidden'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(row.0, Some(id));
    assert_eq!(row.1["permission"], "accounts.write");

    // Allowed permissions pass without an audit row.
    user.authorize(&pool, "journal.post").await.unwrap();
    assert_eq!(count_audit(&pool, "auth.forbidden").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn audit_log_rejects_update_and_delete(pool: PgPool) {
    let mut tx = pool.begin().await.unwrap();
    audit(
        &mut tx,
        None,
        "test.event",
        "test",
        Some(1),
        json!({ "k": "v" }),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    for sql in [
        "UPDATE audit_log SET action = 'tampered'",
        "DELETE FROM audit_log",
        "TRUNCATE audit_log",
    ] {
        let err = sqlx::query(sql).execute(&pool).await.unwrap_err();
        assert!(
            err.to_string().contains("not allowed"),
            "{sql} gave unexpected error: {err}"
        );
    }
    assert_eq!(count_audit(&pool, "test.event").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn bootstrap_admin_creates_first_admin_once(pool: PgPool) {
    // No password and no users: warn and continue, nothing created.
    bootstrap_admin(&pool, None).await.unwrap();
    let users: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(users, 0);

    bootstrap_admin(&pool, Some("first-admin-pass".into()))
        .await
        .unwrap();
    // Running again with users present is a no-op.
    bootstrap_admin(&pool, Some("other".into())).await.unwrap();

    let app = router(AppState { pool: pool.clone() });
    let token = login_token(&app, "admin", "first-admin-pass").await;
    let (_, body) = send(&app, me_request(Some(&token))).await;
    assert_eq!(body["permissions"].as_array().unwrap().len(), 5);
    let (status, _) = send(&app, login_request("admin", "other")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrations = "../../migrations")]
async fn journal_created_by_references_users(pool: PgPool) {
    let fk: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_constraint
         WHERE conrelid = 'journal_entries'::regclass AND contype = 'f'
           AND confrelid = 'users'::regclass",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(fk, 1);
}
