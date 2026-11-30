//! Authentication and authorization: Argon2id passwords, opaque bearer
//! session tokens (only their SHA-256 is stored) and role permissions.

use std::{collections::HashSet, sync::LazyLock};

use argon2::{Argon2, PasswordHasher, PasswordVerifier};
use axum::{
    Json,
    extract::{FromRequestParts, State},
    http::{header, request::Parts},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use crate::{
    accounts::text_ok,
    audit::{audit, audit_committed},
    error::ApiError,
    json::ApiJson,
    state::AppState,
};

/// Raw session token length in bytes (sent to clients hex-encoded).
const TOKEN_BYTES: usize = 32;
/// Longest username that is looked up or copied into the audit log. A longer
/// one, or one with a control character (NUL cannot be stored by Postgres in
/// text or jsonb), cannot name a user and is treated like an unknown one.
const USERNAME_MAX_CHARS: usize = 128;

/// Verified against when the username does not exist, so a failed login costs
/// the same Argon2 work whether the username or the password was wrong.
static DUMMY_HASH: LazyLock<String> = LazyLock::new(|| {
    Argon2::default()
        .hash_password_with_salt(b"dummy-password-for-timing", b"erp-dummy-salt-16")
        .expect("Argon2 default params and a 17-byte salt are valid")
        .to_string()
});

/// An authenticated user, extracted from `Authorization: Bearer <token>`.
/// Missing, malformed, unknown or expired tokens and inactive users are
/// rejected with [`ApiError::Unauthorized`] and audited.
#[derive(Debug, Clone)]
pub struct AuthUser {
    pub id: i64,
    pub permissions: HashSet<String>,
}

impl AuthUser {
    /// Checks a permission without side effects.
    pub fn require(&self, perm: &str) -> Result<(), ApiError> {
        if self.permissions.contains(perm) {
            Ok(())
        } else {
            Err(ApiError::Forbidden)
        }
    }

    /// Like [`AuthUser::require`], but a denial is recorded in the audit log
    /// in its own committed transaction (the handler's transaction is rolled
    /// back on error). Handlers should use this.
    pub async fn authorize(&self, pool: &PgPool, perm: &str) -> Result<(), ApiError> {
        let result = self.require(perm);
        if result.is_err() {
            audit_committed(
                pool,
                Some(self.id),
                "auth.forbidden",
                "permission",
                None,
                json!({ "permission": perm }),
            )
            .await?;
        }
        result
    }
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let Some(header_value) = parts.headers.get(header::AUTHORIZATION) else {
            return deny(&state.pool, "missing_token").await;
        };
        let Some(token_hash) = header_value
            .to_str()
            .ok()
            .and_then(|v| v.strip_prefix("Bearer "))
            .and_then(|t| hex::decode(t.trim()).ok())
            .filter(|raw| raw.len() == TOKEN_BYTES)
            .map(|raw| Sha256::digest(&raw).to_vec())
        else {
            return deny(&state.pool, "malformed_token").await;
        };

        let row: Option<(i64, Vec<String>)> = sqlx::query_as(
            "SELECT u.id, array_remove(array_agg(rp.permission), NULL)
             FROM sessions s
             JOIN users u ON u.id = s.user_id
             LEFT JOIN role_permissions rp ON rp.role_id = u.role_id
             WHERE s.token_hash = $1 AND s.expires_at > now() AND u.active
             GROUP BY u.id",
        )
        .bind(token_hash)
        .fetch_optional(&state.pool)
        .await?;

        match row {
            Some((id, permissions)) => Ok(Self {
                id,
                permissions: permissions.into_iter().collect(),
            }),
            None => deny(&state.pool, "unknown_or_expired_token").await,
        }
    }
}

async fn deny(pool: &PgPool, reason: &str) -> Result<AuthUser, ApiError> {
    audit_committed(
        pool,
        None,
        "auth.denied",
        "session",
        None,
        json!({ "reason": reason }),
    )
    .await?;
    Err(ApiError::Unauthorized)
}

/// Hashes a password with Argon2id (crate defaults) into a PHC string.
/// Runs on the blocking pool: Argon2 is deliberately CPU- and memory-heavy.
pub async fn hash_password(password: String) -> Result<String, ApiError> {
    tokio::task::spawn_blocking(move || {
        Argon2::default()
            .hash_password(password.as_bytes())
            .map(|hash| hash.to_string())
    })
    .await
    .map_err(|_| ApiError::Internal)?
    .map_err(|err| {
        tracing::error!(error = %err, "password hashing failed");
        ApiError::Internal
    })
}

/// Verifies a password against a stored PHC string, or against a dummy hash
/// when `stored` is `None` (the result is then always `false`).
async fn verify_password(password: String, stored: Option<String>) -> Result<bool, ApiError> {
    tokio::task::spawn_blocking(move || {
        let matches = Argon2::default()
            .verify_password(
                password.as_bytes(),
                stored.as_deref().unwrap_or(DUMMY_HASH.as_str()),
            )
            .is_ok();
        matches && stored.is_some()
    })
    .await
    .map_err(|_| ApiError::Internal)
}

/// Login request body. Deliberately not `Debug`, so the password cannot be logged.
#[derive(Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Serialize)]
pub struct LoginResponse {
    pub token: String,
}

/// `POST /auth/login`. Wrong username, wrong password, inactive user and a
/// username that cannot exist (control characters, over 128 characters) all
/// give the same 401 after the same Argon2 work, and each failure is audited.
/// An invalid username skips the database lookup and is audited as
/// `{"username_invalid": true}` instead of being copied into the log.
pub async fn login(
    State(state): State<AppState>,
    ApiJson(req): ApiJson<LoginRequest>,
) -> Result<Json<LoginResponse>, ApiError> {
    let username_ok = text_ok(&req.username, USERNAME_MAX_CHARS);
    let row: Option<(i64, String, bool)> = if username_ok {
        sqlx::query_as("SELECT id, password_hash, active FROM users WHERE username = $1")
            .bind(&req.username)
            .fetch_optional(&state.pool)
            .await?
    } else {
        None
    };

    let (user, stored_hash) = match row {
        Some((id, hash, active)) => (Some((id, active)), Some(hash)),
        None => (None, None),
    };
    let password_ok = verify_password(req.password, stored_hash).await?;

    let id = match user {
        Some((id, true)) if password_ok => id,
        _ => {
            let details = if username_ok {
                json!({ "username": req.username })
            } else {
                json!({ "username_invalid": true })
            };
            audit_committed(
                &state.pool,
                None,
                "auth.login_failed",
                "user",
                user.map(|(id, _)| id),
                details,
            )
            .await?;
            return Err(ApiError::Unauthorized);
        }
    };

    let mut raw = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut raw).map_err(|err| {
        tracing::error!(error = %err, "OS random number generator failed");
        ApiError::Internal
    })?;
    let token_hash = Sha256::digest(raw).to_vec();

    let mut tx = state.pool.begin().await?;
    sqlx::query(
        "INSERT INTO sessions (token_hash, user_id, expires_at)
         VALUES ($1, $2, now() + interval '12 hours')",
    )
    .bind(token_hash)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    audit(&mut tx, Some(id), "auth.login", "user", Some(id), json!({})).await?;
    tx.commit().await?;

    Ok(Json(LoginResponse {
        token: hex::encode(raw),
    }))
}

/// `GET /auth/me`: the authenticated user's id and permissions.
pub async fn me(user: AuthUser) -> Json<Value> {
    let mut permissions: Vec<String> = user.permissions.into_iter().collect();
    permissions.sort();
    Json(json!({ "id": user.id, "permissions": permissions }))
}

/// Creates the first `admin` user when the users table is empty. With no
/// password configured it logs a warning and continues. Never logs the password.
pub async fn bootstrap_admin(pool: &PgPool, password: Option<String>) -> Result<(), ApiError> {
    let has_users: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users)")
        .fetch_one(pool)
        .await?;
    if has_users {
        return Ok(());
    }
    let Some(password) = password.filter(|p| !p.is_empty()) else {
        tracing::warn!("no users exist and ADMIN_PASSWORD is not set: nobody can log in");
        return Ok(());
    };
    let password_hash = hash_password(password).await?;

    let mut tx = pool.begin().await?;
    let created: Option<i64> = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash, role_id)
         SELECT 'admin', $1, r.id FROM roles r
         WHERE r.name = 'admin' AND NOT EXISTS (SELECT 1 FROM users)
         RETURNING id",
    )
    .bind(password_hash)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(id) = created {
        audit(
            &mut tx,
            None,
            "user.bootstrap_admin",
            "user",
            Some(id),
            json!({}),
        )
        .await?;
        tracing::info!(user_id = id, "created first admin user 'admin'");
    }
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_checks_permission_set() {
        let user = AuthUser {
            id: 1,
            permissions: ["journal.post", "journal.reverse", "reports.read"]
                .map(String::from)
                .into(),
        };
        assert!(user.require("journal.post").is_ok());
        assert!(matches!(
            user.require("accounts.write"),
            Err(ApiError::Forbidden)
        ));
    }
}
