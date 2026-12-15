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
use tokio::sync::Semaphore;

use crate::{
    accounts::text_ok,
    audit::{audit, audit_committed},
    error::ApiError,
    json::ApiJson,
    state::AppState,
};

/// Raw session token length in bytes (sent to clients hex-encoded).
const TOKEN_BYTES: usize = 32;
/// Shortest `ADMIN_PASSWORD` accepted when the first admin is created.
pub const ADMIN_PASSWORD_MIN_CHARS: usize = 12;
/// Most Argon2 hash/verify operations running at once: each one is CPU- and
/// memory-heavy, so a burst of logins queues instead of exhausting the host.
const ARGON2_CONCURRENCY: usize = 4;
static ARGON2_PERMITS: Semaphore = Semaphore::const_new(ARGON2_CONCURRENCY);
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
            .and_then(bearer_token)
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

/// The token of an `Authorization: Bearer <token>` value. The scheme name is
/// case-insensitive (RFC 9110), and it must be followed by one space.
fn bearer_token(value: &str) -> Option<&str> {
    const SCHEME: &str = "Bearer ";
    value
        .get(..SCHEME.len())
        .filter(|prefix| prefix.eq_ignore_ascii_case(SCHEME))
        .map(|_| &value[SCHEME.len()..])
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

/// Runs `work` on the blocking pool while holding one slot of `limit`. The
/// permit moves into the blocking closure, so the slot is freed only when the
/// work itself ends: a caller that is dropped (client disconnect) cannot
/// release it early and let Argon2 jobs (or report renders) pile up.
pub(crate) async fn run_limited<T: Send + 'static>(
    limit: &'static Semaphore,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ApiError> {
    // The semaphore is never closed, so acquiring cannot fail.
    let permit = limit.acquire().await.map_err(|_| ApiError::Internal)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(|_| ApiError::Internal)
}

/// Hashes a password with Argon2id (crate defaults) into a PHC string.
/// Runs on the blocking pool: Argon2 is deliberately CPU- and memory-heavy.
pub async fn hash_password(password: String) -> Result<String, ApiError> {
    run_limited(&ARGON2_PERMITS, move || {
        Argon2::default()
            .hash_password(password.as_bytes())
            .map(|hash| hash.to_string())
    })
    .await?
    .map_err(|err| {
        tracing::error!(error = %err, "password hashing failed");
        ApiError::Internal
    })
}

/// Verifies a password against a stored PHC string, or against a dummy hash
/// when `stored` is `None` (the result is then always `false`).
async fn verify_password(password: String, stored: Option<String>) -> Result<bool, ApiError> {
    run_limited(&ARGON2_PERMITS, move || {
        let matches = Argon2::default()
            .verify_password(
                password.as_bytes(),
                stored.as_deref().unwrap_or(DUMMY_HASH.as_str()),
            )
            .is_ok();
        matches && stored.is_some()
    })
    .await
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

/// `GET /auth/me`: the authenticated user's id, username, role and permissions.
pub async fn me(user: AuthUser, State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let (username, role): (String, String) = sqlx::query_as(
        "SELECT u.username, r.name FROM users u JOIN roles r ON r.id = u.role_id WHERE u.id = $1",
    )
    .bind(user.id)
    .fetch_one(&state.pool)
    .await?;
    let mut permissions: Vec<String> = user.permissions.into_iter().collect();
    permissions.sort();
    Ok(Json(json!({
        "id": user.id,
        "username": username,
        "role": role,
        "permissions": permissions,
    })))
}

/// Why [`bootstrap_admin`] failed.
#[derive(Debug)]
pub enum BootstrapError {
    /// `ADMIN_PASSWORD` is shorter than [`ADMIN_PASSWORD_MIN_CHARS`] characters
    /// (after trimming). The server refuses to start rather than create an
    /// admin with a weak password.
    WeakPassword,
    Api(ApiError),
}

impl From<ApiError> for BootstrapError {
    fn from(err: ApiError) -> Self {
        Self::Api(err)
    }
}

impl From<sqlx::Error> for BootstrapError {
    fn from(err: sqlx::Error) -> Self {
        Self::Api(err.into())
    }
}

impl std::fmt::Display for BootstrapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WeakPassword => write!(
                f,
                "ADMIN_PASSWORD قصيرة: يجب ألا تقل عن {ADMIN_PASSWORD_MIN_CHARS} حرفًا بعد حذف الفراغات من طرفيها"
            ),
            Self::Api(err) => write!(f, "{err:?}"),
        }
    }
}

impl std::error::Error for BootstrapError {}

/// True when `password` has at least [`ADMIN_PASSWORD_MIN_CHARS`] characters
/// once surrounding whitespace is trimmed.
fn admin_password_ok(password: &str) -> bool {
    password_strong(password)
}

/// Shortest password accepted for any user created or changed through the
/// API: the same rule as the first admin's.
pub const USER_PASSWORD_MIN_CHARS: usize = ADMIN_PASSWORD_MIN_CHARS;

/// True when `password` has at least [`USER_PASSWORD_MIN_CHARS`] characters
/// once surrounding whitespace is trimmed.
pub fn password_strong(password: &str) -> bool {
    password.trim().chars().count() >= USER_PASSWORD_MIN_CHARS
}

/// Creates the first `admin` user when the users table is empty. With no
/// password configured (unset, or the empty string) it logs a warning and
/// continues; any other password with fewer than [`ADMIN_PASSWORD_MIN_CHARS`]
/// characters after trimming (whitespace-only included) is
/// [`BootstrapError::WeakPassword`], so the server does not start. When users
/// already exist the password is ignored. Safe to run concurrently or
/// repeatedly: `ON CONFLICT (username) DO NOTHING` makes the loser a no-op.
/// Never logs the password.
pub async fn bootstrap_admin(
    pool: &PgPool,
    password: Option<String>,
) -> Result<(), BootstrapError> {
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
    if !admin_password_ok(&password) {
        return Err(BootstrapError::WeakPassword);
    }
    let password_hash = hash_password(password).await?;

    let mut tx = pool.begin().await?;
    let created: Option<i64> = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash, role_id)
         SELECT 'admin', $1, r.id FROM roles r
         WHERE r.name = 'admin' AND NOT EXISTS (SELECT 1 FROM users)
         ON CONFLICT (username) DO NOTHING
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
    fn admin_password_needs_12_characters_after_trim() {
        assert!(admin_password_ok("twelve-chars"));
        assert!(admin_password_ok("  twelve-chars  "));
        assert!(admin_password_ok("كلمة-مرور-قوية"));
        assert!(!admin_password_ok("elevenchars"));
        assert!(!admin_password_ok("  elevenchars  "));
        assert!(!admin_password_ok("ستة حروف"));
        assert!(!admin_password_ok(""));
    }

    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    async fn wait_until(mut done: impl FnMut() -> bool) {
        for _ in 0..500 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("condition not reached within 5 s");
    }

    #[test]
    fn production_limit_is_four_and_idle() {
        assert_eq!(ARGON2_CONCURRENCY, 4);
        assert_eq!(ARGON2_PERMITS.available_permits(), ARGON2_CONCURRENCY);
    }

    /// Never more than the limit run at once, however many callers queue.
    #[tokio::test]
    async fn run_limited_never_exceeds_the_limit() {
        static LIMIT: Semaphore = Semaphore::const_new(2);
        static RUNNING: AtomicUsize = AtomicUsize::new(0);
        static PEAK: AtomicUsize = AtomicUsize::new(0);

        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..8 {
            tasks.spawn(run_limited(&LIMIT, || {
                let now = RUNNING.fetch_add(1, Ordering::SeqCst) + 1;
                PEAK.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(40));
                RUNNING.fetch_sub(1, Ordering::SeqCst);
            }));
        }
        while let Some(done) = tasks.join_next().await {
            done.unwrap().unwrap();
        }
        assert_eq!(PEAK.load(Ordering::SeqCst), 2);
        assert_eq!(LIMIT.available_permits(), 2);
    }

    /// A caller that is dropped (client disconnect) must not free the slot of
    /// work that is still running on the blocking pool.
    #[tokio::test]
    async fn slot_stays_taken_until_the_blocking_work_ends() {
        static LIMIT: Semaphore = Semaphore::const_new(1);
        static STARTED: AtomicBool = AtomicBool::new(false);
        static RELEASE: AtomicBool = AtomicBool::new(false);
        /// Lets the blocking closure finish even when an assertion fails.
        struct Release;
        impl Drop for Release {
            fn drop(&mut self) {
                RELEASE.store(true, Ordering::SeqCst);
            }
        }
        let release = Release;

        let caller = tokio::spawn(run_limited(&LIMIT, || {
            STARTED.store(true, Ordering::SeqCst);
            while !RELEASE.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }));
        wait_until(|| STARTED.load(Ordering::SeqCst)).await;

        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        // The closure is still running, so its slot must still be taken.
        assert_eq!(
            LIMIT.available_permits(),
            0,
            "slot freed by a dropped caller"
        );

        drop(release);
        wait_until(|| LIMIT.available_permits() == 1).await;
    }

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
