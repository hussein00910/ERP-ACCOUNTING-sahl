//! Append-only audit log. Rows can only be inserted; the database rejects
//! UPDATE, DELETE and TRUNCATE on `audit_log`.

use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};

use crate::error::ApiError;

/// Records an audit row inside the caller's transaction, so it commits or
/// rolls back together with the work it describes.
///
/// `user` is `None` only when no user is identified (failed login, missing or
/// invalid token); authenticated handlers pass `Some(user.id)`.
pub async fn audit(
    tx: &mut Transaction<'_, Postgres>,
    user: Option<i64>,
    action: &str,
    target_type: &str,
    target_id: Option<i64>,
    details: Value,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO audit_log (user_id, action, target_type, target_id, details)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(user)
    .bind(action)
    .bind(target_type)
    .bind(target_id)
    .bind(details)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Records an audit row in its own committed transaction. Used for denied
/// attempts (401/403), whose request transaction is rolled back on error.
pub async fn audit_committed(
    pool: &PgPool,
    user: Option<i64>,
    action: &str,
    target_type: &str,
    target_id: Option<i64>,
    details: Value,
) -> Result<(), ApiError> {
    let mut tx = pool.begin().await?;
    audit(&mut tx, user, action, target_type, target_id, details).await?;
    tx.commit().await?;
    Ok(())
}
