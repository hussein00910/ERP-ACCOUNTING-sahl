//! Backup runs: the server side of `erp-backup`.
//!
//! A run is a `backup_runs` row. [`start_run`] inserts it as `running` (a
//! partial unique index allows one at a time), [`execute_run`] makes the backup
//! and then, in one transaction, moves the row to `succeeded` or `failed` and
//! writes the `backup.run` audit row. [`sweep_stale`] fails rows left `running`
//! by a server that stopped mid-run; it is called at startup.
//!
//! Texts stored in `error` and `warnings` (and so shown by the API) are free of
//! the backup, off-machine and tool directory paths, the recipient, the
//! database password and name, and the `rclone` remote, and at most
//! [`TEXT_MAX_CHARS`] characters.

pub mod api;

use std::path::Path;
use std::sync::Arc;

use erp_backup::{BackupConfig, BackupReport, Offsite, OffsiteStatus, run_backup};
use serde_json::json;
use sqlx::PgPool;

use crate::{audit::audit, error::ApiError};

/// Longest `error` or `warnings` text stored, in characters.
pub const TEXT_MAX_CHARS: usize = 2000;

/// The partial unique index that allows one `running` row.
const ONE_RUNNING_INDEX: &str = "backup_runs_one_running";

/// The backup stamp (`YYYYMMDDTHHMMSSZ`) from the database clock.
const STAMP_SQL: &str = r#"SELECT to_char(now() AT TIME ZONE 'UTC', 'YYYYMMDD"T"HH24MISS"Z"')"#;

/// What the server backs up and where. Holds the recipient and the database
/// connection: deliberately not `Debug`, and never serialized.
pub struct BackupSettings {
    pub config: BackupConfig,
}

/// Whether and how backups are configured; cheap to clone into handlers and
/// background tasks.
#[derive(Clone)]
pub struct BackupHandle(Option<Arc<BackupSettings>>);

impl BackupHandle {
    pub fn unconfigured() -> Self {
        Self(None)
    }

    pub fn new(settings: BackupSettings) -> Self {
        Self(Some(Arc::new(settings)))
    }

    pub fn is_configured(&self) -> bool {
        self.0.is_some()
    }

    pub fn offsite_configured(&self) -> bool {
        self.0.as_ref().is_some_and(|s| s.config.offsite.is_some())
    }
}

/// Inserts a `running` row for a new run and returns its id.
///
/// Errors: backups not configured → `Unprocessable("backup_not_configured")`;
/// another run still `running` → `Conflict("backup_running")`.
pub async fn start_run(
    pool: &PgPool,
    handle: &BackupHandle,
    trigger: &str,
    requested_by: Option<i64>,
) -> Result<i64, ApiError> {
    if !handle.is_configured() {
        return Err(ApiError::Unprocessable("backup_not_configured"));
    }
    let inserted = sqlx::query_scalar(
        "INSERT INTO backup_runs (trigger, requested_by, status)
         VALUES ($1, $2, 'running')
         RETURNING id",
    )
    .bind(trigger)
    .bind(requested_by)
    .fetch_one(pool)
    .await;
    match inserted {
        Ok(id) => Ok(id),
        Err(err) if is_one_running_violation(&err) => Err(ApiError::Conflict("backup_running")),
        Err(err) => Err(err.into()),
    }
}

fn is_one_running_violation(err: &sqlx::Error) -> bool {
    err.as_database_error().is_some_and(|db| {
        db.code().as_deref() == Some("23505") && db.constraint() == Some(ONE_RUNNING_INDEX)
    })
}

/// Makes the backup for run `run_id` (started by [`start_run`]) and records
/// the outcome and its audit row in one transaction. Never panics: a panic in
/// the backup code fails the run, and if recording fails a second, best-effort
/// attempt marks the run `failed`; should that fail too, the row stays
/// `running` until [`sweep_stale`] at the next start. Failures are logged.
pub async fn execute_run(pool: PgPool, handle: BackupHandle, run_id: i64) {
    let outcome = produce(&pool, &handle).await;
    if let Some(reason) = outcome
        .error
        .as_deref()
        .filter(|_| outcome.status == "failed")
    {
        tracing::error!(run_id, %reason, "backup run failed");
    }
    if let Err(err) = finish(&pool, run_id, &outcome).await {
        tracing::error!(run_id, ?err, "recording the backup run result failed");
        let fallback = Outcome::failed("the result of this run could not be recorded".into());
        if let Err(err) = finish(&pool, run_id, &fallback).await {
            tracing::error!(
                run_id,
                ?err,
                "marking the backup run failed did not work either; \
                 the startup sweep will mark it interrupted"
            );
        }
    }
}

/// Fails every run left `running` (by a server that stopped mid-run) with the
/// error `interrupted`; returns how many. Call it at startup, before any run.
pub async fn sweep_stale(pool: &PgPool) -> Result<u64, ApiError> {
    let swept = sqlx::query(
        "UPDATE backup_runs
         SET status = 'failed', finished_at = now(), error = 'interrupted'
         WHERE status = 'running'",
    )
    .execute(pool)
    .await?;
    Ok(swept.rows_affected())
}

/// The final state of a run, as stored and audited.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    status: &'static str,
    file_name: Option<String>,
    size_bytes: Option<i64>,
    sha256: Option<String>,
    offsite_status: Option<&'static str>,
    error: Option<String>,
    warnings: Option<String>,
}

impl Outcome {
    /// A failed run; `reason` must already be clean.
    fn failed(reason: String) -> Self {
        Self {
            status: "failed",
            file_name: None,
            size_bytes: None,
            sha256: None,
            offsite_status: None,
            error: Some(reason),
            warnings: None,
        }
    }

    /// `Err` from `run_backup` always means no backup was stored.
    fn from_result(result: Result<BackupReport, String>, cfg: &BackupConfig) -> Self {
        let report = match result {
            Ok(report) => report,
            Err(reason) => return Self::failed(clean(&reason, cfg)),
        };
        let (offsite_status, error) = match &report.offsite {
            OffsiteStatus::NotConfigured => ("not_configured", None),
            OffsiteStatus::Uploaded => ("uploaded", None),
            OffsiteStatus::Failed(reason) => ("failed", Some(clean(reason, cfg))),
        };
        let warnings = (!report.prune_warnings.is_empty())
            .then(|| clean(&report.prune_warnings.join("\n"), cfg));
        Self {
            status: "succeeded",
            file_name: Some(report.file_name),
            size_bytes: Some(i64::try_from(report.size_bytes).unwrap_or(i64::MAX)),
            sha256: Some(report.sha256),
            offsite_status: Some(offsite_status),
            error,
            warnings,
        }
    }
}

async fn produce(pool: &PgPool, handle: &BackupHandle) -> Outcome {
    let Some(settings) = handle.0.clone() else {
        return Outcome::failed("backups are not configured".into());
    };
    let stamp: String = match sqlx::query_scalar(STAMP_SQL).fetch_one(pool).await {
        Ok(stamp) => stamp,
        Err(err) => {
            tracing::error!(error = %err, "reading the database clock failed");
            return Outcome::failed("the database clock could not be read".into());
        }
    };
    // Its own task, so a panic in the backup code fails this run instead of
    // leaving it `running`.
    let task_settings = Arc::clone(&settings);
    let task = tokio::spawn(async move { run_backup(&task_settings.config, &stamp).await });
    let result = match task.await {
        Ok(result) => result.map_err(|e| e.to_string()),
        Err(err) => {
            tracing::error!(error = %err, "the backup task panicked");
            Err("the backup task stopped unexpectedly".into())
        }
    };
    Outcome::from_result(result, &settings.config)
}

/// Moves the run out of `running` and writes its audit row, atomically. A run
/// that is no longer `running` (swept meanwhile) is left as it is.
async fn finish(pool: &PgPool, run_id: i64, o: &Outcome) -> Result<(), ApiError> {
    let mut tx = pool.begin().await?;
    let row: Option<(String, Option<i64>)> = sqlx::query_as(
        "UPDATE backup_runs
         SET status = $2, finished_at = now(), file_name = $3, size_bytes = $4,
             sha256 = $5, offsite_status = $6, error = $7, warnings = $8
         WHERE id = $1 AND status = 'running'
         RETURNING trigger, requested_by",
    )
    .bind(run_id)
    .bind(o.status)
    .bind(&o.file_name)
    .bind(o.size_bytes)
    .bind(&o.sha256)
    .bind(o.offsite_status)
    .bind(&o.error)
    .bind(&o.warnings)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((trigger, requested_by)) = row else {
        tracing::error!(
            run_id,
            "backup run is no longer running; its result is not recorded"
        );
        return Ok(());
    };
    let details = json!({
        "trigger": trigger,
        "status": o.status,
        "file_name": o.file_name,
        "size_bytes": o.size_bytes,
        "sha256": o.sha256,
        "offsite_status": o.offsite_status,
        "warnings": o.warnings,
    });
    audit(
        &mut tx,
        requested_by,
        "backup.run",
        "backup",
        Some(run_id),
        details,
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// `text` without the configuration's paths and secrets, without control
/// characters other than newline and tab (PostgreSQL cannot store NUL), and at
/// most [`TEXT_MAX_CHARS`] characters.
fn clean(text: &str, cfg: &BackupConfig) -> String {
    let mut paths: Vec<String> = Vec::new();
    let mut add = |p: &Path| {
        paths.push(p.display().to_string());
        if let Ok(abs) = std::path::absolute(p) {
            paths.push(abs.display().to_string());
        }
    };
    add(&cfg.dir);
    if let Some(bin) = &cfg.pg.bin_dir {
        add(bin);
    }
    let mut secrets: Vec<(&str, &str)> = vec![(cfg.recipient.trim(), "***")];
    match &cfg.offsite {
        Some(Offsite::Dir(dir)) => add(dir),
        Some(Offsite::Rclone { remote, bin }) => {
            add(bin);
            secrets.push((remote, "<remote>"));
        }
        None => {}
    }
    if let Some(password) = &cfg.conn.password {
        secrets.push((password, "***"));
    }
    secrets.push((&cfg.conn.database, "<database>"));

    // Longest first, so a path is never half replaced by its own prefix.
    paths.retain(|p| !p.is_empty());
    paths.sort_by_key(|p| std::cmp::Reverse(p.len()));
    let mut out = text.to_owned();
    for p in &paths {
        out = out.replace(p.as_str(), "<dir>");
    }
    for (secret, mask) in secrets.into_iter().filter(|(s, _)| !s.is_empty()) {
        out = out.replace(secret, mask);
    }
    out.chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .take(TEXT_MAX_CHARS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use erp_backup::{PgConn, PgTools, Retention};
    use std::path::PathBuf;
    use std::time::Duration;

    fn cfg(offsite: Option<Offsite>) -> BackupConfig {
        BackupConfig {
            dir: PathBuf::from("/srv/erp/backups"),
            recipient: "age1recipientkey".into(),
            conn: PgConn::from_url("postgres://erp_user:s3cr3t@db.local:5432/erp_prod").unwrap(),
            pg: PgTools {
                bin_dir: Some(PathBuf::from("/opt/pg/bin")),
            },
            offsite,
            retention: Retention::default(),
            dump_timeout: Duration::from_secs(60),
        }
    }

    fn report(offsite: OffsiteStatus, prune_warnings: Vec<String>) -> BackupReport {
        BackupReport {
            file_name: "erp-20261201T023000Z.dump.age".into(),
            size_bytes: 1234,
            sha256: "ab".repeat(32),
            pg_dump_version: "pg_dump (PostgreSQL) 16.4".into(),
            offsite,
            pruned_local: vec![],
            pruned_offsite: vec![],
            prune_warnings,
        }
    }

    #[test]
    fn clean_removes_paths_and_secrets() {
        let rclone = Offsite::Rclone {
            remote: "mega:erp-backups".into(),
            bin: PathBuf::from("/usr/local/bin/rclone"),
        };
        let text = "cannot create /srv/erp/backups/.tmp-x: denied; /opt/pg/bin/pg_dump; \
                    /usr/local/bin/rclone mega:erp-backups/a; age1recipientkey; \
                    password s3cr3t; database \"erp_prod\"";
        let out = clean(text, &cfg(Some(rclone)));
        for leaked in [
            "/srv",
            "/opt",
            "/usr",
            "mega:",
            "age1recipientkey",
            "s3cr3t",
            "erp_prod",
        ] {
            assert!(!out.contains(leaked), "{leaked} in {out}");
        }
        assert!(out.contains("<dir>/.tmp-x"), "{out}");
        assert!(out.contains("<remote>/a"), "{out}");
        assert!(out.contains("\"<database>\""), "{out}");

        let dir = cfg(Some(Offsite::Dir(PathBuf::from("/mnt/share"))));
        assert_eq!(
            clean("copy to /mnt/share/x failed", &dir),
            "copy to <dir>/x failed"
        );
    }

    #[test]
    fn clean_drops_control_characters_and_truncates_to_2000_chars() {
        let c = cfg(None);
        assert_eq!(clean("a\0b\r\nc\td", &c), "ab\nc\td");
        let long = "é".repeat(TEXT_MAX_CHARS + 10);
        let out = clean(&long, &c);
        assert_eq!(out.chars().count(), TEXT_MAX_CHARS);
    }

    #[test]
    fn an_error_is_a_failed_run_without_a_file() {
        let c = cfg(None);
        let o = Outcome::from_result(Err("pg_dump failed: /srv/erp/backups/x".into()), &c);
        assert_eq!(o, Outcome::failed("pg_dump failed: <dir>/x".into()));
    }

    #[test]
    fn a_report_is_a_succeeded_run_with_its_offsite_status() {
        let c = cfg(None);
        let ok = Outcome::from_result(Ok(report(OffsiteStatus::Uploaded, vec![])), &c);
        assert_eq!(ok.status, "succeeded");
        assert_eq!(
            ok.file_name.as_deref(),
            Some("erp-20261201T023000Z.dump.age")
        );
        assert_eq!(ok.size_bytes, Some(1234));
        assert_eq!(ok.offsite_status, Some("uploaded"));
        assert_eq!((ok.error, ok.warnings), (None, None));

        let none = Outcome::from_result(Ok(report(OffsiteStatus::NotConfigured, vec![])), &c);
        assert_eq!(none.offsite_status, Some("not_configured"));

        let warned = vec!["local: a".to_string(), "offsite: b".to_string()];
        let failed = Outcome::from_result(
            Ok(report(OffsiteStatus::Failed("no route".into()), warned)),
            &c,
        );
        assert_eq!(failed.status, "succeeded");
        assert_eq!(failed.offsite_status, Some("failed"));
        assert_eq!(failed.error.as_deref(), Some("no route"));
        assert_eq!(failed.warnings.as_deref(), Some("local: a\noffsite: b"));
    }
}
