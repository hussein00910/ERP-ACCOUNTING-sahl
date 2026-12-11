//! User management (`users.manage`) and the audit-log viewer (`audit.read`).
//!
//! Every change is audited in the same transaction as the change itself.
//! A change that would leave no active user able to manage users is refused
//! (`last_admin`), so the system can never be locked out from the API.

use axum::{
    Json,
    extract::{Path, Query, State, rejection::PathRejection},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};

use crate::{
    accounts::text_ok,
    audit::audit,
    auth::{AuthUser, hash_password, password_strong},
    error::ApiError,
    journal::parse_date,
    json::ApiJson,
    state::AppState,
};

/// Postgres SQLSTATE for `unique_violation`.
const UNIQUE_VIOLATION: &str = "23505";
/// Username length in characters. Keep in step with `invalid_username` in `error.rs`.
const USERNAME_MIN_CHARS: usize = 3;
const USERNAME_MAX_CHARS: usize = 64;
/// Audit rows per page: default and most.
const AUDIT_PAGE_DEFAULT: i64 = 100;
const AUDIT_PAGE_MAX: i64 = 500;
/// Offsets accepted for the viewer's local day, in minutes east of UTC.
const TZ_OFFSET_LIMIT: i32 = 14 * 60;

/// A username is 3 to 64 characters with no whitespace or control
/// characters. Arabic letters are allowed. It is stored trimmed.
fn parse_username(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim();
    let count = name.chars().count();
    if count < USERNAME_MIN_CHARS
        || !text_ok(name, USERNAME_MAX_CHARS)
        || name.chars().any(char::is_whitespace)
    {
        return Err(ApiError::Unprocessable("invalid_username"));
    }
    Ok(name.to_string())
}

fn check_password(password: &str) -> Result<(), ApiError> {
    if password_strong(password) && text_ok(password, 1024) {
        Ok(())
    } else {
        Err(ApiError::Unprocessable("weak_password"))
    }
}

async fn role_id(tx: &mut Transaction<'_, Postgres>, role: &str) -> Result<i64, ApiError> {
    sqlx::query_scalar("SELECT id FROM roles WHERE name = $1")
        .bind(role)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(ApiError::Unprocessable("unknown_role"))
}

/// Refuses the transaction's changes when no active user would be left with
/// `users.manage`.
async fn ensure_an_admin_remains(tx: &mut Transaction<'_, Postgres>) -> Result<(), ApiError> {
    let remains: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM users u
             JOIN role_permissions rp ON rp.role_id = u.role_id
             WHERE u.active AND rp.permission = 'users.manage')",
    )
    .fetch_one(&mut **tx)
    .await?;
    if remains {
        Ok(())
    } else {
        Err(ApiError::Unprocessable("last_admin"))
    }
}

/// Serialises user changes so two concurrent requests cannot each remove a
/// different last admin. Reads (and logins) are not blocked.
async fn lock_users(tx: &mut Transaction<'_, Postgres>) -> Result<(), ApiError> {
    sqlx::query("LOCK TABLE users IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[derive(Serialize, sqlx::FromRow)]
pub struct UserOut {
    pub id: i64,
    pub username: String,
    pub role: String,
    pub active: bool,
    pub created_at: String,
}

/// `GET /users`: every user, ordered by username. Requires `users.manage`.
pub async fn list(
    user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<UserOut>>, ApiError> {
    user.authorize(&state.pool, "users.manage").await?;
    let users = sqlx::query_as(
        r#"SELECT u.id, u.username, r.name AS role, u.active,
                  to_char(u.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS created_at
           FROM users u JOIN roles r ON r.id = u.role_id
           ORDER BY u.username"#,
    )
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(users))
}

#[derive(Serialize, sqlx::FromRow)]
pub struct RoleOut {
    pub name: String,
    pub permissions: Vec<String>,
}

/// `GET /roles`: every role with its sorted permissions. Requires `users.manage`.
pub async fn roles(
    user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<RoleOut>>, ApiError> {
    user.authorize(&state.pool, "users.manage").await?;
    let roles = sqlx::query_as(
        "SELECT r.name,
                COALESCE(array_agg(rp.permission ORDER BY rp.permission)
                         FILTER (WHERE rp.permission IS NOT NULL), '{}') AS permissions
         FROM roles r LEFT JOIN role_permissions rp ON rp.role_id = r.id
         GROUP BY r.id, r.name
         ORDER BY r.id",
    )
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(roles))
}

/// Body of `POST /users`. Not `Debug`, so the password cannot be logged.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewUser {
    username: String,
    password: String,
    role: String,
}

/// `POST /users`: creates an active user. Requires `users.manage`.
pub async fn create(
    user: AuthUser,
    State(state): State<AppState>,
    body: Result<ApiJson<NewUser>, ApiError>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    user.authorize(&state.pool, "users.manage").await?;
    let ApiJson(req) = body?;
    let username = parse_username(&req.username)?;
    check_password(&req.password)?;

    // Roles are never deleted, so checking the role before the slow hash is safe.
    let mut tx = state.pool.begin().await?;
    let role = role_id(&mut tx, &req.role).await?;
    tx.rollback().await?;
    let password_hash = hash_password(req.password).await?;

    let mut tx = state.pool.begin().await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash, role_id) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(&username)
    .bind(password_hash)
    .bind(role)
    .fetch_one(&mut *tx)
    .await
    .map_err(|err| match &err {
        sqlx::Error::Database(db) if db.code().as_deref() == Some(UNIQUE_VIOLATION) => {
            ApiError::Conflict("duplicate_username")
        }
        _ => err.into(),
    })?;
    audit(
        &mut tx,
        Some(user.id),
        "user.create",
        "user",
        Some(id),
        json!({ "username": username, "role": req.role }),
    )
    .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

/// Body of `PATCH /users/{id}`: any non-empty subset of the fields.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserChange {
    role: Option<String>,
    active: Option<bool>,
    password: Option<String>,
}

/// `PATCH /users/{id}`: changes a user's role, active flag or password.
/// Deactivating a user or setting a password ends that user's sessions.
/// Requires `users.manage`.
pub async fn update(
    user: AuthUser,
    State(state): State<AppState>,
    path: Result<Path<i64>, PathRejection>,
    body: Result<ApiJson<UserChange>, ApiError>,
) -> Result<Json<Value>, ApiError> {
    user.authorize(&state.pool, "users.manage").await?;
    let Path(target) = path.map_err(|_| ApiError::NotFound)?;
    let ApiJson(req) = body?;
    if req.role.is_none() && req.active.is_none() && req.password.is_none() {
        return Err(ApiError::Unprocessable("invalid_body"));
    }
    let password_hash = match req.password {
        Some(password) => {
            check_password(&password)?;
            Some(hash_password(password).await?)
        }
        None => None,
    };

    let mut tx = state.pool.begin().await?;
    lock_users(&mut tx).await?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE id = $1)")
        .bind(target)
        .fetch_one(&mut *tx)
        .await?;
    if !exists {
        return Err(ApiError::NotFound);
    }

    let mut details = serde_json::Map::new();
    if let Some(role) = &req.role {
        let role_id = role_id(&mut tx, role).await?;
        sqlx::query("UPDATE users SET role_id = $2 WHERE id = $1")
            .bind(target)
            .bind(role_id)
            .execute(&mut *tx)
            .await?;
        details.insert("role".into(), json!(role));
    }
    if let Some(active) = req.active {
        sqlx::query("UPDATE users SET active = $2 WHERE id = $1")
            .bind(target)
            .bind(active)
            .execute(&mut *tx)
            .await?;
        details.insert("active".into(), json!(active));
    }
    if let Some(hash) = password_hash {
        sqlx::query("UPDATE users SET password_hash = $2 WHERE id = $1")
            .bind(target)
            .bind(hash)
            .execute(&mut *tx)
            .await?;
        details.insert("password_changed".into(), json!(true));
    }
    ensure_an_admin_remains(&mut tx).await?;

    let end_sessions = req.active == Some(false) || details.contains_key("password_changed");
    if end_sessions {
        sqlx::query("DELETE FROM sessions WHERE user_id = $1")
            .bind(target)
            .execute(&mut *tx)
            .await?;
    }
    audit(
        &mut tx,
        Some(user.id),
        "user.update",
        "user",
        Some(target),
        Value::Object(details),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({ "id": target })))
}

/// Query of `GET /audit`. Dates are the viewer's local days: `tz_offset` is
/// the viewer's offset east of UTC in minutes (Riyadh is 180).
#[derive(Deserialize)]
pub struct AuditQuery {
    from: Option<String>,
    to: Option<String>,
    tz_offset: Option<i32>,
    user_id: Option<i64>,
    /// Exact action, e.g. `journal.post`, or a prefix ending in `.`, e.g. `user.`.
    action: Option<String>,
    /// Rows with a smaller id than this (the previous page's `next_before_id`).
    before_id: Option<i64>,
    limit: Option<i64>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct AuditRow {
    pub id: i64,
    pub at: String,
    pub user_id: Option<i64>,
    pub username: Option<String>,
    pub action: String,
    pub target_type: String,
    pub target_id: Option<i64>,
    pub details: Value,
}

/// `GET /audit`: the audit log, newest first, one page at a time.
/// Requires `audit.read`. Reading it is not itself audited, to keep the log
/// about changes and denials rather than about its own viewers.
pub async fn audit_log(
    user: AuthUser,
    State(state): State<AppState>,
    query: Result<Query<AuditQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>, ApiError> {
    user.authorize(&state.pool, "audit.read").await?;
    let Query(q) = query.map_err(|_| ApiError::Unprocessable("invalid_body"))?;

    let from = q.from.as_deref().map(parse_date).transpose()?;
    let to = q.to.as_deref().map(parse_date).transpose()?;
    if let (Some(from), Some(to)) = (from, to)
        && from > to
    {
        return Err(ApiError::Unprocessable("invalid_range"));
    }
    let offset = q.tz_offset.unwrap_or(0);
    if !(-TZ_OFFSET_LIMIT..=TZ_OFFSET_LIMIT).contains(&offset) {
        return Err(ApiError::Unprocessable("invalid_tz_offset"));
    }
    let action = match q.action.as_deref().map(str::trim) {
        Some("") | None => None,
        Some(a) if text_ok(a, 64) => Some(a.to_string()),
        Some(_) => return Err(ApiError::Unprocessable("invalid_action")),
    };
    let limit = q
        .limit
        .unwrap_or(AUDIT_PAGE_DEFAULT)
        .clamp(1, AUDIT_PAGE_MAX);

    // Local midnight of `from` is UTC midnight minus the offset; `to` is
    // inclusive, so the bound is the next local midnight.
    let rows: Vec<AuditRow> = sqlx::query_as(
        r#"SELECT a.id,
                  to_char(a.at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS at,
                  a.user_id, u.username, a.action, a.target_type, a.target_id, a.details
           FROM audit_log a LEFT JOIN users u ON u.id = a.user_id
           WHERE ($1::text IS NULL
                  OR a.at >= ($1::date::timestamp - make_interval(mins => $3)) AT TIME ZONE 'UTC')
             AND ($2::text IS NULL
                  OR a.at < ($2::date::timestamp + interval '1 day' - make_interval(mins => $3)) AT TIME ZONE 'UTC')
             AND ($4::bigint IS NULL OR a.user_id = $4)
             AND ($5::text IS NULL
                  OR (right($5, 1) = '.' AND starts_with(a.action, $5))
                  OR a.action = $5)
             AND ($6::bigint IS NULL OR a.id < $6)
           ORDER BY a.id DESC
           LIMIT $7"#,
    )
    .bind(q.from.filter(|_| from.is_some()))
    .bind(q.to.filter(|_| to.is_some()))
    .bind(offset)
    .bind(q.user_id)
    .bind(action)
    .bind(q.before_id)
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await?;

    let mut rows = rows;
    let more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    let next_before_id = if more {
        rows.last().map(|r| r.id)
    } else {
        None
    };
    Ok(Json(
        json!({ "rows": rows, "next_before_id": next_before_id }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::USER_PASSWORD_MIN_CHARS;

    #[test]
    fn usernames() {
        assert_eq!(parse_username("  sara ").unwrap(), "sara");
        assert_eq!(parse_username("هدى").unwrap(), "هدى");
        assert!(parse_username("ab").is_err());
        assert!(parse_username("two words").is_err());
        assert!(parse_username("tab\tname").is_err());
        assert!(parse_username(&"x".repeat(65)).is_err());
    }

    #[test]
    fn passwords() {
        assert!(check_password("twelve-chars").is_ok());
        assert!(check_password("short").is_err());
        assert!(check_password("nul\0inside-it").is_err());
    }

    #[test]
    fn min_password_matches_admin_rule() {
        assert_eq!(USER_PASSWORD_MIN_CHARS, 12);
    }
}
