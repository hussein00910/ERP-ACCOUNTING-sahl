use std::collections::HashSet;

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use erp_server::{
    ApiError, AppState,
    audit::audit,
    auth::{AuthUser, BootstrapError, bootstrap_admin},
    router,
};
use serde_json::{Value, json};
use sqlx::PgPool;

mod common;
use common::{count_audit, create_user, login_request, login_token, me_request, send};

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
        "audit.read",
        "backups.read",
        "backups.run",
        "inventory.post",
        "journal.post",
        "journal.reverse",
        "masters.write",
        "purchases.post",
        "reports.export",
        "reports.read",
        "sales.post",
        "settings.manage",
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

/// Usernames Postgres cannot store (NUL), other control characters and
/// over-long ones never reach the `users` lookup: same 401 as an unknown user,
/// and an audit row that carries a marker instead of the raw value.
#[sqlx::test(migrations = "../../migrations")]
async fn login_with_invalid_username_is_401_not_500(pool: PgPool) {
    create_user(&pool, "sara", "s3cret-pass", "admin", true).await;
    let app = router(AppState { pool: pool.clone() });

    let (status, unknown_user) = send(&app, login_request("ghost", "nope")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(count_audit(&pool, "auth.login_failed").await, 1);

    let too_long = "x".repeat(129);
    let invalid = [
        "a\u{0}",
        "\u{0}",
        "sa\u{0}ra",
        "a\nb",
        "a\u{7f}",
        too_long.as_str(),
    ];
    for (n, username) in invalid.into_iter().enumerate() {
        let (status, body) = send(&app, login_request(username, "nope")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{username:?}: {body}");
        assert_eq!(body, unknown_user, "{username:?}");
        assert_eq!(
            count_audit(&pool, "auth.login_failed").await,
            2 + n as i64,
            "{username:?} is audited"
        );
    }

    // The invalid-username rows hold only the marker: no NUL, no raw value.
    let details: Vec<Value> = sqlx::query_scalar(
        "SELECT details FROM audit_log
         WHERE action = 'auth.login_failed' AND details ? 'username_invalid'
         ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(details.len(), 6);
    for d in details {
        assert_eq!(d, json!({ "username_invalid": true }));
    }

    // A valid username at the 128-character limit still takes the normal path.
    let limit = "y".repeat(128);
    let (status, _) = send(&app, login_request(&limit, "nope")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let normal: Value = sqlx::query_scalar(
        "SELECT details FROM audit_log
         WHERE action = 'auth.login_failed' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(normal, json!({ "username": limit }));

    // A real user is unaffected, and a NUL in the password is only hashed.
    let (status, _) = send(&app, login_request("sara", "s3cret-pass")).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = send(&app, login_request("sara", "s3\u{0}cret")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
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
    let expected: HashSet<String> = [
        "inventory.post",
        "journal.post",
        "journal.reverse",
        "masters.write",
        "purchases.post",
        "reports.export",
        "reports.read",
        "sales.post",
    ]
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
    // accounts.write, audit.read, backups.read, backups.run, inventory.post, journal.post,
    // journal.reverse, masters.write, purchases.post, reports.export,
    // reports.read, sales.post, settings.manage, users.manage.
    assert_eq!(body["permissions"].as_array().unwrap().len(), 14);
    assert_eq!(body["username"], "admin");
    assert_eq!(body["role"], "admin");
    let (status, _) = send(&app, login_request("admin", "other")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

async fn user_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn bootstrap_admin_refuses_a_short_password(pool: PgPool) {
    for weak in [
        "short",
        "elevenchars",
        "  padded-1234  ",
        "ستة حروف",
        " ",
        "            ",
        "\t\n",
    ] {
        let result = bootstrap_admin(&pool, Some(weak.into())).await;
        assert!(
            matches!(result, Err(BootstrapError::WeakPassword)),
            "{weak:?}: {result:?}"
        );
    }
    assert_eq!(user_count(&pool).await, 0);

    // Only a truly empty value counts as "not set": a warning, no user.
    bootstrap_admin(&pool, Some(String::new())).await.unwrap();
    assert_eq!(user_count(&pool).await, 0);

    // Exactly 12 characters passes (counted in characters, after trimming).
    bootstrap_admin(&pool, Some("twelve-chars".into()))
        .await
        .unwrap();
    assert_eq!(user_count(&pool).await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn bootstrap_admin_is_race_safe_and_idempotent(pool: PgPool) {
    let pass = || Some("first-admin-pass".to_string());
    let (a, b, c, d) = tokio::join!(
        bootstrap_admin(&pool, pass()),
        bootstrap_admin(&pool, pass()),
        bootstrap_admin(&pool, pass()),
        bootstrap_admin(&pool, pass()),
    );
    for result in [a, b, c, d] {
        result.unwrap();
    }
    assert_eq!(user_count(&pool).await, 1);
    assert_eq!(count_audit(&pool, "user.bootstrap_admin").await, 1);

    // Running it again changes nothing.
    bootstrap_admin(&pool, pass()).await.unwrap();
    assert_eq!(user_count(&pool).await, 1);
    assert_eq!(count_audit(&pool, "user.bootstrap_admin").await, 1);
}

/// The scheme name of `Authorization` is case-insensitive (RFC 9110).
#[sqlx::test(migrations = "../../migrations")]
async fn bearer_scheme_is_case_insensitive(pool: PgPool) {
    create_user(&pool, "sara", "s3cret-pass", "admin", true).await;
    let app = router(AppState { pool: pool.clone() });
    let token = login_token(&app, "sara", "s3cret-pass").await;

    let with = |value: String| {
        Request::get("/auth/me")
            .header(header::AUTHORIZATION, value)
            .body(Body::empty())
            .unwrap()
    };
    for scheme in ["Bearer", "bearer", "BEARER", "bEaReR"] {
        let (status, body) = send(&app, with(format!("{scheme} {token}"))).await;
        assert_eq!(status, StatusCode::OK, "{scheme}: {body}");
    }
    for bad in [
        format!("Basic {token}"),
        format!("Bearer{token}"),
        format!("Bearerx {token}"),
        "Bearer".to_string(),
        "bearer ".to_string(),
    ] {
        let (status, _) = send(&app, with(bad.clone())).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{bad}");
    }
}

/// More logins at once than Argon2 permits still all succeed (they queue).
#[sqlx::test(migrations = "../../migrations")]
async fn parallel_logins_all_succeed(pool: PgPool) {
    create_user(&pool, "sara", "s3cret-pass", "admin", true).await;
    let app = router(AppState { pool: pool.clone() });
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let app = app.clone();
        tasks.spawn(async move { send(&app, login_request("sara", "s3cret-pass")).await });
    }
    let mut tokens = HashSet::new();
    while let Some(done) = tasks.join_next().await {
        let (status, body) = done.unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        tokens.insert(body["token"].as_str().unwrap().to_string());
    }
    assert_eq!(tokens.len(), 8);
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

#[sqlx::test(migrations = "../../migrations")]
async fn malformed_login_body_422_invalid_body(pool: PgPool) {
    let app = router(AppState { pool });

    let cases = [
        // Malformed JSON.
        Request::post("/auth/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{not json"))
            .unwrap(),
        // Missing field.
        Request::post("/auth/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "username": "sara" }).to_string()))
            .unwrap(),
        // Wrong content type.
        Request::post("/auth/login")
            .header(header::CONTENT_TYPE, "text/plain")
            .body(Body::from(
                json!({ "username": "sara", "password": "x" }).to_string(),
            ))
            .unwrap(),
    ];
    for request in cases {
        let (status, body) = send(&app, request).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["code"], "invalid_body");
        assert!(!body["message_ar"].as_str().unwrap().is_empty());
    }
}
