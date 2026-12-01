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
//!
//! [`config`] reads the settings from the environment; [`schedule`] starts the
//! daily run and cleans up after an interrupted process.

pub mod api;
pub mod config;
pub mod schedule;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use erp_backup::{BackupConfig, BackupReport, Offsite, OffsiteStatus, parse_stamp, run_backup};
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

/// Waits between the attempts to record a run's outcome: 5 attempts over about
/// 1 min 42 s, so a database restart or a burst of pool exhaustion does not
/// leave the run `running` (which blocks every new run) until a restart.
pub const FINISH_RETRY_DELAYS: [Duration; 4] = [
    Duration::from_secs(2),
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
];

/// Makes the backup for run `run_id` (started by [`start_run`]) and records
/// the outcome and its audit row in one transaction. Never panics: a panic in
/// the backup code fails the run. Recording is retried with the real outcome
/// ([`FINISH_RETRY_DELAYS`]); only then is a stored backup recorded as
/// `failed`, still naming its file. Should that fail too, the row stays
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
    record(run_id, outcome, &FINISH_RETRY_DELAYS, |o| {
        finish(pool.clone(), run_id, o)
    })
    .await;
}

/// Records `outcome` with `finish`, retrying after each of `delays`. If every
/// attempt fails and a backup was stored, records it as `failed` with its file
/// (same retries); a failed outcome has nothing more to fall back to.
async fn record<F, Fut>(run_id: i64, outcome: Outcome, delays: &[Duration], mut finish: F)
where
    F: FnMut(Outcome) -> Fut,
    Fut: Future<Output = Result<(), ApiError>>,
{
    let fallback = outcome.unrecorded();
    if attempt(run_id, &outcome, delays, &mut finish).await {
        return;
    }
    if let Some(fallback) = fallback
        && attempt(run_id, &fallback, delays, &mut finish).await
    {
        return;
    }
    tracing::error!(
        run_id,
        "giving up recording the backup run; the startup sweep will mark it interrupted"
    );
}

/// `1 + delays.len()` attempts; whether one succeeded.
async fn attempt<F, Fut>(run_id: i64, o: &Outcome, delays: &[Duration], finish: &mut F) -> bool
where
    F: FnMut(Outcome) -> Fut,
    Fut: Future<Output = Result<(), ApiError>>,
{
    for n in 0..=delays.len() {
        match finish(o.clone()).await {
            Ok(()) => return true,
            Err(err) => tracing::error!(
                run_id,
                attempt = n + 1,
                status = o.status,
                ?err,
                "recording the backup run result failed"
            ),
        }
        if let Some(delay) = delays.get(n) {
            tokio::time::sleep(*delay).await;
        }
    }
    false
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
#[derive(Debug, Clone, PartialEq, Eq)]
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

    /// What to record when this outcome cannot be: a stored backup becomes a
    /// `failed` run that still names its file; a failed run has no fallback.
    fn unrecorded(&self) -> Option<Self> {
        self.file_name.as_ref()?;
        Some(Self {
            status: "failed",
            error: Some(
                "the backup file was stored, but the run record could not be \
                 completed with its real outcome"
                    .into(),
            ),
            ..self.clone()
        })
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
        Err(_) => {
            // No panic payload in the log: it could carry anything.
            tracing::error!("the backup task panicked");
            Err("the backup task stopped unexpectedly".into())
        }
    };
    Outcome::from_result(result, &settings.config)
}

/// Moves the run out of `running` and writes its audit row, atomically. A run
/// that is no longer `running` (swept meanwhile) is left as it is.
async fn finish(pool: PgPool, run_id: i64, o: Outcome) -> Result<(), ApiError> {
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

/// `text` without the configuration's paths and secrets (the database name as
/// [`mask_database`] says), without control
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
    let out = mask_database(&out, &cfg.conn.database);
    out.chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .take(TEXT_MAX_CHARS)
        .collect()
}

/// A database name shorter than this is masked only as a quoted identifier.
const DATABASE_MASK_MIN_CHARS: usize = 4;

/// `text` with the database name masked: always where it is a quoted
/// identifier (`"name"`, as PostgreSQL quotes it in its messages), and, when
/// it has at least [`DATABASE_MASK_MIN_CHARS`] characters, anywhere else
/// except inside a backup file name. The archives are named `erp-<stamp>...`,
/// so a database called `erp` would otherwise turn every file name in a
/// diagnostic into `<database>-<stamp>...`.
fn mask_database(text: &str, database: &str) -> String {
    if database.is_empty() {
        return text.to_owned();
    }
    let quoted = format!("\"{database}\"");
    let text = text.replace(&quoted, "\"<database>\"");
    if database.chars().count() < DATABASE_MASK_MIN_CHARS {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for span in backup_file_name_spans(&text) {
        out.push_str(&text[from..span.start].replace(database, "<database>"));
        out.push_str(&text[span.clone()]);
        from = span.end;
    }
    out.push_str(&text[from..].replace(database, "<database>"));
    out
}

/// The byte ranges of `text` that are exactly a backup file name
/// ([`parse_stamp`]): a run of letters, digits, `-`, `_` and `.`, without a
/// full stop that ends a sentence.
fn backup_file_name_spans(text: &str) -> Vec<std::ops::Range<usize>> {
    let is_name_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    // The sentinel closes a word that runs to the end of the text.
    for (i, c) in text.char_indices().chain([(text.len(), ' ')]) {
        match (is_name_char(c), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                let word = text[s..i].trim_end_matches('.');
                if parse_stamp(word).is_some() {
                    spans.push(s..s + word.len());
                }
                start = None;
            }
            _ => {}
        }
    }
    spans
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
    fn clean_keeps_backup_file_names_when_the_database_is_called_erp() {
        let rclone = Offsite::Rclone {
            remote: "mega:erp-backups".into(),
            bin: PathBuf::from("/usr/local/bin/rclone"),
        };
        let mut c = cfg(Some(rclone));
        c.conn = PgConn::from_url("postgres://erp_user:s3cr3t@db.local:5432/erp").unwrap();
        let text = "cannot delete erp-20261201T023000Z.dump.age and \
                    erp-20261201T023000Z.manifest.json (mega:erp-backups/erp-20261201T023000Z.dump.age); \
                    FATAL: database \"erp\" does not exist; password s3cr3t; age1recipientkey; \
                    the last was erp-20261130T023000Z.dump.age.";
        let out = clean(text, &c);
        for kept in [
            "erp-20261201T023000Z.dump.age and",
            "erp-20261201T023000Z.manifest.json",
            "<remote>/erp-20261201T023000Z.dump.age",
            "was erp-20261130T023000Z.dump.age.",
        ] {
            assert!(out.contains(kept), "{kept} not in {out}");
        }
        assert!(
            out.contains("database \"<database>\" does not exist"),
            "{out}"
        );
        for leaked in ["s3cr3t", "age1recipientkey", "mega:", "/srv"] {
            assert!(!out.contains(leaked), "{leaked} in {out}");
        }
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

    const FAST: [Duration; 4] = [Duration::from_millis(1); 4];

    async fn running_row(pool: &PgPool) -> i64 {
        sqlx::query_scalar(
            "INSERT INTO backup_runs (trigger, status) VALUES ('manual', 'running') RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }

    fn stored() -> Outcome {
        Outcome::from_result(Ok(report(OffsiteStatus::Uploaded, vec![])), &cfg(None))
    }

    /// `record` over the real `finish`, failing the first `fail` attempts;
    /// returns how many attempts were made.
    async fn record_failing(pool: &PgPool, run_id: i64, outcome: Outcome, fail: usize) -> usize {
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = std::sync::Arc::clone(&calls);
        record(run_id, outcome, &FAST, move |o| {
            let n = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            let pool = pool.clone();
            async move {
                if n <= fail {
                    Err(ApiError::Internal)
                } else {
                    finish(pool, run_id, o).await
                }
            }
        })
        .await;
        calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    type Row = (
        String,
        Option<String>,
        Option<i64>,
        Option<String>,
        Option<String>,
        Option<String>,
        bool,
    );

    async fn row(pool: &PgPool, id: i64) -> Row {
        sqlx::query_as(
            "SELECT status, file_name, size_bytes, sha256, offsite_status, error,
                    finished_at IS NOT NULL
             FROM backup_runs WHERE id = $1",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn audits(pool: &PgPool, id: i64) -> Vec<serde_json::Value> {
        sqlx::query_scalar(
            "SELECT details FROM audit_log WHERE action = 'backup.run' AND target_id = $1",
        )
        .bind(id)
        .fetch_all(pool)
        .await
        .unwrap()
    }

    #[test]
    fn the_production_schedule_is_five_attempts_over_about_a_hundred_seconds() {
        let secs: Vec<u64> = FINISH_RETRY_DELAYS.iter().map(Duration::as_secs).collect();
        assert_eq!(secs, [2, 10, 30, 60]);
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn transient_finish_failures_are_retried_with_the_real_outcome(pool: PgPool) {
        let id = running_row(&pool).await;
        assert_eq!(record_failing(&pool, id, stored(), 4).await, 5);

        let (status, file, size, sha, offsite, error, finished) = row(&pool, id).await;
        assert_eq!(status, "succeeded");
        assert_eq!(file.as_deref(), Some("erp-20261201T023000Z.dump.age"));
        assert_eq!(size, Some(1234));
        assert_eq!(sha, Some("ab".repeat(32)));
        assert_eq!(offsite.as_deref(), Some("uploaded"));
        assert_eq!(error, None);
        assert!(finished);
        let audits = audits(&pool, id).await;
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0]["status"], "succeeded");
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn after_five_failures_a_stored_backup_is_failed_but_keeps_its_file(pool: PgPool) {
        let id = running_row(&pool).await;
        // Five attempts with the real outcome, then the fallback (whose own
        // first attempt succeeds here).
        assert_eq!(record_failing(&pool, id, stored(), 5).await, 6);

        let (status, file, size, sha, offsite, error, finished) = row(&pool, id).await;
        assert_eq!(status, "failed");
        assert_eq!(file.as_deref(), Some("erp-20261201T023000Z.dump.age"));
        assert_eq!(size, Some(1234));
        assert_eq!(sha, Some("ab".repeat(32)));
        assert_eq!(offsite.as_deref(), Some("uploaded"));
        assert!(finished);
        let error = error.unwrap();
        assert!(error.contains("backup file was stored"), "{error}");
        assert!(!error.contains('/'), "{error}");
        let audits = audits(&pool, id).await;
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0]["status"], "failed");
        assert_eq!(audits[0]["file_name"], "erp-20261201T023000Z.dump.age");
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn when_even_the_fallback_fails_the_row_is_left_for_the_sweep(pool: PgPool) {
        let id = running_row(&pool).await;
        assert_eq!(record_failing(&pool, id, stored(), usize::MAX).await, 10);
        assert_eq!(row(&pool, id).await.0, "running");
        assert!(audits(&pool, id).await.is_empty());
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn a_failed_outcome_has_no_fallback_round(pool: PgPool) {
        let id = running_row(&pool).await;
        let failed = Outcome::failed("pg_dump failed".into());
        assert_eq!(record_failing(&pool, id, failed, usize::MAX).await, 5);
        assert_eq!(row(&pool, id).await.0, "running");
    }
}
