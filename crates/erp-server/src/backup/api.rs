//! `GET /backups` (status and the latest runs) and `POST /backups` (start a
//! manual run). Responses never contain paths, the recipient, the database
//! connection or the remote: only the run rows, whose texts are cleaned before
//! they are stored.

use axum::{Extension, Json, extract::State, http::StatusCode};
use serde::Serialize;
use serde_json::{Value, json};

use super::{BackupHandle, execute_run, start_run};
use crate::{auth::AuthUser, error::ApiError, state::AppState};

/// How many runs `GET /backups` lists, newest first.
const RUNS_LIMIT: i64 = 50;

#[derive(Serialize, sqlx::FromRow)]
pub struct RunOut {
    pub id: i64,
    pub trigger: String,
    pub status: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub file_name: Option<String>,
    pub size_bytes: Option<i64>,
    pub sha256: Option<String>,
    pub offsite_status: Option<String>,
    pub error: Option<String>,
    pub warnings: Option<String>,
}

#[derive(Serialize)]
pub struct BackupsOut {
    pub configured: bool,
    pub offsite_configured: bool,
    /// The newest finished run succeeded less than 36 hours ago and, when an
    /// off-machine target is configured, was copied there.
    pub healthy: bool,
    pub last_success_at: Option<String>,
    pub runs: Vec<RunOut>,
}

const RUNS_SQL: &str = r#"
    SELECT id, trigger, status,
           to_char(started_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS started_at,
           to_char(finished_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS finished_at,
           file_name, size_bytes, sha256, offsite_status, error, warnings
    FROM backup_runs
    ORDER BY id DESC
    LIMIT $1"#;

/// `$1`: whether an off-machine target is configured.
const HEALTH_SQL: &str = r#"
    SELECT
        (SELECT to_char(finished_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')
         FROM backup_runs
         WHERE status = 'succeeded'
         ORDER BY finished_at DESC, id DESC
         LIMIT 1),
        COALESCE(
            (SELECT status = 'succeeded'
                    AND finished_at > now() - interval '36 hours'
                    AND (NOT $1 OR offsite_status = 'uploaded')
             FROM backup_runs
             WHERE finished_at IS NOT NULL
             ORDER BY finished_at DESC, id DESC
             LIMIT 1),
            false)"#;

/// `GET /backups` (`backups.read`).
pub async fn list(
    State(state): State<AppState>,
    user: AuthUser,
    Extension(handle): Extension<BackupHandle>,
) -> Result<Json<BackupsOut>, ApiError> {
    user.authorize(&state.pool, "backups.read").await?;
    // One snapshot for the list and the health figures.
    let mut tx = state.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let runs: Vec<RunOut> = sqlx::query_as(RUNS_SQL)
        .bind(RUNS_LIMIT)
        .fetch_all(&mut *tx)
        .await?;
    let (last_success_at, healthy): (Option<String>, bool) = sqlx::query_as(HEALTH_SQL)
        .bind(handle.offsite_configured())
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(BackupsOut {
        configured: handle.is_configured(),
        offsite_configured: handle.offsite_configured(),
        healthy: healthy && handle.is_configured(),
        last_success_at,
        runs,
    }))
}

/// `POST /backups` (`backups.run`): starts a manual run in the background and
/// answers `202 {"id": <run id>}`; its progress shows in `GET /backups`.
pub async fn run(
    State(state): State<AppState>,
    user: AuthUser,
    Extension(handle): Extension<BackupHandle>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    user.authorize(&state.pool, "backups.run").await?;
    let id = start_run(&state.pool, &handle, "manual", Some(user.id)).await?;
    tokio::spawn(execute_run(state.pool.clone(), handle, id));
    Ok((StatusCode::ACCEPTED, Json(json!({ "id": id }))))
}
