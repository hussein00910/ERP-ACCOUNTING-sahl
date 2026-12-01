//! Backup runs over HTTP: `GET /backups` and `POST /backups`, with a real
//! `BackupConfig` over the test database. The happy path uses the real
//! PostgreSQL client tools from `PATH`; stub `pg_dump` scripts (unix only)
//! hold or fail a run.
#![cfg(unix)]

mod common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use common::{count_audit, create_user, login_token, send, send_raw};
use erp_backup::{
    BackupConfig, Offsite, PgConn, PgTools, Retention, archive_name, generate_identity,
    manifest_name, sha256_file,
};
use erp_server::{
    AppState,
    backup::{
        BackupHandle, BackupSettings,
        schedule::{Schedule, startup_sweep, tick},
        sweep_stale,
    },
    router, router_with,
};
use serde_json::Value;
use sqlx::PgPool;

/// An old backup pair placed in the backup directory before a run: a
/// successful run with `keep_recent: 1` prunes it, a failed run must not.
const OLD_STAMP: &str = "20200101T000000Z";

struct Fx {
    root: tempfile::TempDir,
    recipient: String,
    database: String,
    cfg: BackupConfig,
}

impl Fx {
    async fn new(pool: &PgPool) -> Fx {
        let root = tempfile::tempdir().unwrap();
        let (_identity, recipient) = generate_identity();
        let database: String = sqlx::query_scalar("SELECT current_database()")
            .fetch_one(pool)
            .await
            .unwrap();
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
        let offsite = root.path().join("offsite");
        std::fs::create_dir(&offsite).unwrap();
        let cfg = BackupConfig {
            dir: root.path().join("backups"),
            recipient: recipient.clone(),
            conn: PgConn::from_url(&url).unwrap().with_database(&database),
            pg: PgTools::default(),
            offsite: Some(Offsite::Dir(offsite)),
            retention: Retention {
                keep_recent: 1,
                keep_months: 1,
            },
            dump_timeout: Duration::from_secs(120),
        };
        Fx {
            root,
            recipient,
            database,
            cfg,
        }
    }

    fn offsite_dir(&self) -> PathBuf {
        self.root.path().join("offsite")
    }

    /// A bin directory whose `pg_dump` runs `body` (after answering
    /// `--version`) and whose `pg_restore` is the real one.
    fn stub_tools(&mut self, body: &str) {
        let bin = self.root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let real_dump = real_tool("pg_dump");
        let real_restore = real_tool("pg_restore");
        install_script(
            &bin.join("pg_dump"),
            &format!(
                "if [ \"$1\" = \"--version\" ]; then exec '{}' --version; fi\n{}",
                real_dump.display(),
                body.replace("REAL_PG_DUMP", &real_dump.display().to_string())
            ),
        );
        install_script(
            &bin.join("pg_restore"),
            &format!("exec '{}' \"$@\"", real_restore.display()),
        );
        self.cfg.pg = PgTools { bin_dir: Some(bin) };
    }

    fn seed_old_backup(&self) {
        std::fs::create_dir_all(&self.cfg.dir).unwrap();
        for name in [archive_name(OLD_STAMP), manifest_name(OLD_STAMP)] {
            std::fs::write(self.cfg.dir.join(name), b"old").unwrap();
        }
    }

    fn handle(&self) -> BackupHandle {
        BackupHandle::new(BackupSettings {
            config: self.cfg.clone(),
        })
    }

    fn app(&self, pool: &PgPool) -> Router {
        router_with(AppState { pool: pool.clone() }, self.handle())
    }

    /// The raw body never carries a path, the recipient or the database name.
    fn assert_clean(&self, raw: &str) {
        let root = self.root.path().display().to_string();
        assert!(!raw.contains(&root), "temp dir path leaked: {raw}");
        assert!(!raw.contains(&self.recipient), "recipient leaked: {raw}");
        assert!(!raw.contains(&self.database), "database name leaked: {raw}");
    }
}

/// The real tool on `PATH`.
fn real_tool(name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap();
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("{name} must be on PATH"))
}

/// Installs an executable `/bin/sh` script. It answers `--probe` with exit 0;
/// that waits out `ETXTBSY` (another test thread may have forked while the
/// script was open for writing).
fn install_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let script = format!("#!/bin/sh\nif [ \"$1\" = \"--probe\" ]; then exit 0; fi\n{body}\n");
    {
        let f = std::fs::File::create(path).unwrap();
        std::io::Write::write_all(&mut &f, script.as_bytes()).unwrap();
        f.sync_all().unwrap();
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    for _ in 0..200 {
        match std::process::Command::new(path).arg("--probe").status() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(Duration::from_millis(10));
            }
            other => {
                other.unwrap();
                break;
            }
        }
    }
}

fn names(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}

fn request(method: &str, token: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri("/backups");
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    builder.body(Body::empty()).unwrap()
}

/// `GET /backups` as JSON plus the raw body text.
async fn get_backups(app: &Router, token: &str) -> (Value, String) {
    let (status, _, bytes) = send_raw(app, request("GET", Some(token))).await;
    assert_eq!(status, StatusCode::OK);
    let raw = String::from_utf8(bytes.to_vec()).unwrap();
    (serde_json::from_str(&raw).unwrap(), raw)
}

async fn post_backup(app: &Router, token: &str) -> (StatusCode, Value, String) {
    let (status, _, bytes) = send_raw(app, request("POST", Some(token))).await;
    let raw = String::from_utf8(bytes.to_vec()).unwrap();
    (status, serde_json::from_str(&raw).unwrap(), raw)
}

fn run_of(body: &Value, id: i64) -> Value {
    body["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap_or_else(|| panic!("run {id} missing: {body}"))
        .clone()
}

/// Polls `GET /backups` (bounded, ~20 s) until run `id` is no longer
/// `running`; returns the whole body, its raw text and the run.
async fn wait_finished(app: &Router, token: &str, id: i64) -> (Value, String, Value) {
    for _ in 0..200 {
        let (body, raw) = get_backups(app, token).await;
        let run = run_of(&body, id);
        if run["status"] != "running" {
            return (body, raw, run);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("run {id} did not finish within 20 s");
}

async fn admin(pool: &PgPool, app: &Router) -> (i64, String) {
    let id = create_user(pool, "admin1", "s3cret-pass", "admin", true).await;
    (id, login_token(app, "admin1", "s3cret-pass").await)
}

async fn audit_rows(pool: &PgPool) -> Vec<(Option<i64>, String, Option<i64>, Value)> {
    sqlx::query_as(
        "SELECT user_id, target_type, target_id, details FROM audit_log
         WHERE action = 'backup.run' ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

fn is_timestamp(v: &Value) -> bool {
    let s = v.as_str().unwrap_or_default();
    s.len() == 20 && s.ends_with('Z') && s.as_bytes()[10] == b'T'
}

#[sqlx::test(migrations = "../../migrations")]
async fn unauthenticated_requests_are_rejected(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let app = fx.app(&pool);
    for method in ["GET", "POST"] {
        let (status, body) = send(&app, request(method, None)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method}");
        assert_eq!(body["code"], "unauthorized");
    }
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM backup_runs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(runs, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_accountant_is_forbidden_and_the_attempts_are_audited(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let app = fx.app(&pool);
    create_user(&pool, "acc", "s3cret-pass", "accountant", true).await;
    let token = login_token(&app, "acc", "s3cret-pass").await;

    for (method, perm) in [("GET", "backups.read"), ("POST", "backups.run")] {
        let (status, body) = send(&app, request(method, Some(&token))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method}");
        assert_eq!(body["code"], "forbidden");
        let audited: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit_log
             WHERE action = 'auth.forbidden' AND details->>'permission' = $1",
        )
        .bind(perm)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(audited, 1, "{perm}");
    }
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM backup_runs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(runs, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn unconfigured_server_reports_it_and_refuses_to_run(pool: PgPool) {
    let app = router(AppState { pool: pool.clone() });
    let (_, token) = admin(&pool, &app).await;

    let (body, _) = get_backups(&app, &token).await;
    assert_eq!(body["configured"], false);
    assert_eq!(body["offsite_configured"], false);
    assert_eq!(body["healthy"], false);
    assert_eq!(body["last_success_at"], Value::Null);
    assert_eq!(body["runs"], serde_json::json!([]));

    let (status, body, _) = post_backup(&app, &token).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "backup_not_configured");
    assert_eq!(body["message_ar"], "النسخ الاحتياطي غير مُعدّ على السيرفر");
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM backup_runs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(runs, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_manual_run_stores_an_archive_copies_it_offsite_and_is_audited(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    fx.seed_old_backup();
    let app = fx.app(&pool);
    let (admin_id, token) = admin(&pool, &app).await;

    let (body, _) = get_backups(&app, &token).await;
    assert_eq!(body["configured"], true);
    assert_eq!(body["offsite_configured"], true);
    assert_eq!(body["healthy"], false, "no run yet");

    let (status, body, raw) = post_backup(&app, &token).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    fx.assert_clean(&raw);
    let id = body["id"].as_i64().unwrap();

    let (body, raw, run) = wait_finished(&app, &token, id).await;
    fx.assert_clean(&raw);
    assert_eq!(run["status"], "succeeded", "{run}");
    assert_eq!(run["trigger"], "manual");
    assert_eq!(run["offsite_status"], "uploaded");
    assert_eq!(run["error"], Value::Null);
    assert_eq!(run["warnings"], Value::Null);
    assert!(is_timestamp(&run["started_at"]), "{run}");
    assert!(is_timestamp(&run["finished_at"]), "{run}");

    // The run names the one archive left in the backup directory (the old
    // pair was pruned) and in the off-machine copy, with its size and hash.
    let file = run["file_name"].as_str().unwrap().to_string();
    let stamp = erp_backup::parse_stamp(&file).unwrap().to_string();
    let expected = BTreeSet::from([file.clone(), manifest_name(&stamp)]);
    assert_eq!(names(&fx.cfg.dir), expected);
    assert_eq!(names(&fx.offsite_dir()), expected);
    let local = fx.cfg.dir.join(&file);
    let size = std::fs::metadata(&local).unwrap().len();
    let sha = sha256_file(&local).unwrap();
    assert_eq!(run["size_bytes"].as_u64().unwrap(), size);
    assert_eq!(run["sha256"].as_str().unwrap(), sha);
    assert_eq!(sha256_file(&fx.offsite_dir().join(&file)).unwrap(), sha);

    assert_eq!(body["healthy"], true);
    assert_eq!(body["last_success_at"], run["finished_at"]);

    let audits = audit_rows(&pool).await;
    assert_eq!(audits.len(), 1);
    let (user, target, target_id, details) = &audits[0];
    assert_eq!(*user, Some(admin_id));
    assert_eq!(target, "backup");
    assert_eq!(*target_id, Some(id));
    assert_eq!(
        *details,
        serde_json::json!({
            "trigger": "manual",
            "status": "succeeded",
            "file_name": file,
            "size_bytes": size,
            "sha256": sha,
            "offsite_status": "uploaded",
            "warnings": null,
        })
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_second_run_while_one_is_running_is_a_conflict(pool: PgPool) {
    let mut fx = Fx::new(&pool).await;
    fx.stub_tools("sleep 3\nexec 'REAL_PG_DUMP' \"$@\"");
    let app = fx.app(&pool);
    let (_, token) = admin(&pool, &app).await;

    let (status, body, _) = post_backup(&app, &token).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let id = body["id"].as_i64().unwrap();

    let (body, raw) = get_backups(&app, &token).await;
    fx.assert_clean(&raw);
    let run = run_of(&body, id);
    assert_eq!(run["status"], "running");
    assert_eq!(run["finished_at"], Value::Null);

    let (status, body, _) = post_backup(&app, &token).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "backup_running");
    assert_eq!(
        body["message_ar"],
        "توجد عملية نسخ احتياطي قيد التنفيذ بالفعل"
    );

    let (body, _, run) = wait_finished(&app, &token, id).await;
    assert_eq!(run["status"], "succeeded", "{run}");
    assert_eq!(body["runs"].as_array().unwrap().len(), 1);
    assert_eq!(count_audit(&pool, "backup.run").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_failing_pg_dump_records_a_failed_run_and_prunes_nothing(pool: PgPool) {
    let mut fx = Fx::new(&pool).await;
    fx.stub_tools("echo 'pg_dump: error: simulated dump failure' >&2\nexit 1");
    fx.seed_old_backup();
    let app = fx.app(&pool);
    let (admin_id, token) = admin(&pool, &app).await;

    let (status, body, _) = post_backup(&app, &token).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let id = body["id"].as_i64().unwrap();

    let (body, raw, run) = wait_finished(&app, &token, id).await;
    fx.assert_clean(&raw);
    assert_eq!(run["status"], "failed", "{run}");
    let error = run["error"].as_str().unwrap();
    assert!(error.contains("simulated dump failure"), "{error}");
    assert_eq!(run["file_name"], Value::Null);
    assert_eq!(run["size_bytes"], Value::Null);
    assert_eq!(run["sha256"], Value::Null);
    assert_eq!(run["offsite_status"], Value::Null);
    assert!(is_timestamp(&run["finished_at"]), "{run}");
    assert_eq!(body["healthy"], false);
    assert_eq!(body["last_success_at"], Value::Null);

    // Nothing new under a final name, no temporary leftovers, nothing pruned.
    let old = BTreeSet::from([archive_name(OLD_STAMP), manifest_name(OLD_STAMP)]);
    assert_eq!(names(&fx.cfg.dir), old);
    assert!(names(&fx.offsite_dir()).is_empty());

    let audits = audit_rows(&pool).await;
    assert_eq!(audits.len(), 1);
    let (user, _, target_id, details) = &audits[0];
    assert_eq!((*user, *target_id), (Some(admin_id), Some(id)));
    assert_eq!(details["status"], "failed");
    assert_eq!(details["file_name"], Value::Null);
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_unreachable_offsite_target_leaves_a_local_backup_but_is_unhealthy(pool: PgPool) {
    let mut fx = Fx::new(&pool).await;
    let missing = fx.root.path().join("no-such-mount");
    fx.cfg.offsite = Some(Offsite::Dir(missing.clone()));
    let app = fx.app(&pool);
    let (_, token) = admin(&pool, &app).await;

    let (status, body, _) = post_backup(&app, &token).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let id = body["id"].as_i64().unwrap();

    let (body, raw, run) = wait_finished(&app, &token, id).await;
    fx.assert_clean(&raw);
    assert_eq!(run["status"], "succeeded", "{run}");
    assert_eq!(run["offsite_status"], "failed");
    assert!(!run["error"].as_str().unwrap().is_empty(), "{run}");
    let file = run["file_name"].as_str().unwrap();
    assert!(fx.cfg.dir.join(file).is_file());
    assert!(!missing.exists());
    assert_eq!(body["healthy"], false);
    assert_eq!(body["last_success_at"], run["finished_at"]);

    let audits = audit_rows(&pool).await;
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].3["status"], "succeeded");
    assert_eq!(audits[0].3["offsite_status"], "failed");
}

#[sqlx::test(migrations = "../../migrations")]
async fn sweep_stale_fails_a_leftover_running_row_so_a_new_run_can_start(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let app = fx.app(&pool);
    let (_, token) = admin(&pool, &app).await;
    let stale: i64 = sqlx::query_scalar(
        "INSERT INTO backup_runs (trigger, status) VALUES ('scheduled', 'running') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let (status, body, _) = post_backup(&app, &token).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "backup_running");

    assert_eq!(sweep_stale(&pool).await.unwrap(), 1);
    assert_eq!(sweep_stale(&pool).await.unwrap(), 0);
    let (body, _) = get_backups(&app, &token).await;
    let run = run_of(&body, stale);
    assert_eq!(run["status"], "failed");
    assert_eq!(run["error"], "interrupted");
    assert_eq!(run["trigger"], "scheduled");
    assert!(is_timestamp(&run["finished_at"]), "{run}");
    assert_eq!(body["healthy"], false);

    let (status, body, _) = post_backup(&app, &token).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let id = body["id"].as_i64().unwrap();
    let (body, _, run) = wait_finished(&app, &token, id).await;
    assert_eq!(run["status"], "succeeded", "{run}");
    assert_eq!(body["healthy"], true);
    // Newest first.
    assert_eq!(body["runs"][0]["id"], id);
    assert_eq!(body["runs"][1]["id"], stale);
}

async fn insert_finished(pool: &PgPool, status: &str, offsite: Option<&str>, hours_ago: i32) {
    let succeeded = status == "succeeded";
    sqlx::query(
        "INSERT INTO backup_runs (trigger, status, started_at, finished_at, file_name,
                                  size_bytes, sha256, offsite_status, error)
         VALUES ('scheduled', $1, now() - make_interval(hours => $2) - interval '1 minute',
                 now() - make_interval(hours => $2), $3, $4, $5, $6, $7)",
    )
    .bind(status)
    .bind(hours_ago)
    .bind(succeeded.then_some("erp-20261201T000000Z.dump.age"))
    .bind(succeeded.then_some(10_i64))
    .bind(succeeded.then_some("ab".repeat(32)))
    .bind(offsite)
    .bind((!succeeded).then_some("boom"))
    .execute(pool)
    .await
    .unwrap();
}

async fn healthy(app: &Router, token: &str) -> bool {
    get_backups(app, token).await.0["healthy"]
        .as_bool()
        .unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn healthy_means_the_newest_finished_run_succeeded_recently_and_was_copied(pool: PgPool) {
    let mut fx = Fx::new(&pool).await;
    let with_offsite = fx.app(&pool);
    let (_, token) = admin(&pool, &with_offsite).await;
    fx.cfg.offsite = None;
    let local_only = fx.app(&pool);

    // Older than 36 h: unhealthy, but it is the last success.
    insert_finished(&pool, "succeeded", Some("uploaded"), 37).await;
    assert!(!healthy(&with_offsite, &token).await);
    let (body, _) = get_backups(&with_offsite, &token).await;
    assert!(is_timestamp(&body["last_success_at"]));

    // Recent but not copied off-machine: healthy only without an offsite.
    insert_finished(&pool, "succeeded", Some("not_configured"), 1).await;
    assert!(!healthy(&with_offsite, &token).await);
    assert!(healthy(&local_only, &token).await);

    insert_finished(&pool, "succeeded", Some("uploaded"), 1).await;
    assert!(healthy(&with_offsite, &token).await);

    // A newer failure, or a run still going after it, decides / does not decide.
    sqlx::query("INSERT INTO backup_runs (trigger, status) VALUES ('manual', 'running')")
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        healthy(&with_offsite, &token).await,
        "running runs do not count"
    );
    insert_finished(&pool, "failed", None, 0).await;
    assert!(!healthy(&with_offsite, &token).await);
    assert!(!healthy(&local_only, &token).await);
}

// ---- the scheduler -------------------------------------------------------

/// The database clock, as unix seconds.
async fn db_now(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT floor(extract(epoch FROM now()))::bigint")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// A schedule (UTC) whose latest slot started `secs_ago` seconds ago.
async fn slot_started(pool: &PgPool, secs_ago: i64) -> Schedule {
    Schedule {
        time_of_day_secs: u32::try_from((db_now(pool).await - secs_ago).rem_euclid(86_400))
            .unwrap(),
        utc_offset_secs: 0,
    }
}

/// A run that started `secs_ago` seconds ago and, unless `running`, finished
/// then as well.
async fn insert_run(pool: &PgPool, status: &str, secs_ago: i32) {
    let succeeded = status == "succeeded";
    sqlx::query(
        "INSERT INTO backup_runs (trigger, status, started_at, finished_at, file_name,
                                  size_bytes, sha256, offsite_status, error)
         VALUES ('scheduled', $1, now() - make_interval(secs => $2),
                 CASE WHEN $1 = 'running' THEN NULL
                      ELSE now() - make_interval(secs => $2) END,
                 $3, $4, $5, $6, $7)",
    )
    .bind(status)
    .bind(secs_ago)
    .bind(succeeded.then_some("erp-20261201T000000Z.dump.age"))
    .bind(succeeded.then_some(10_i64))
    .bind(succeeded.then_some("ab".repeat(32)))
    .bind(succeeded.then_some("uploaded"))
    .bind((status == "failed").then_some("boom"))
    .execute(pool)
    .await
    .unwrap();
}

async fn run_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM backup_runs")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_due_tick_makes_one_scheduled_backup_and_the_next_tick_does_nothing(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let handle = fx.handle();
    let schedule = slot_started(&pool, 3600).await;

    assert!(tick(&pool, &handle, &schedule).await.unwrap());

    let (trigger, status, requested_by, file, offsite): (
        String,
        String,
        Option<i64>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT trigger, status, requested_by, file_name, offsite_status FROM backup_runs",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(trigger, "scheduled");
    assert_eq!(status, "succeeded");
    assert_eq!(requested_by, None);
    assert_eq!(offsite.as_deref(), Some("uploaded"));
    let file = file.unwrap();
    assert!(names(&fx.cfg.dir).contains(&file));
    assert!(names(&fx.offsite_dir()).contains(&file));
    let audits = audit_rows(&pool).await;
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].0, None, "a scheduled run has no user");
    assert_eq!(audits[0].3["trigger"], "scheduled");

    assert!(!tick(&pool, &handle, &schedule).await.unwrap());
    assert_eq!(run_count(&pool).await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_success_inside_the_current_slot_means_no_run(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let schedule = slot_started(&pool, 7200).await;

    // Yesterday's backup does not count ...
    insert_run(&pool, "succeeded", 7200 + 3600).await;
    // ... one finished after the slot does.
    insert_run(&pool, "succeeded", 3600).await;
    assert!(!tick(&pool, &fx.handle(), &schedule).await.unwrap());
    assert_eq!(run_count(&pool).await, 2);
    assert!(!fx.cfg.dir.exists(), "no backup was made");
}

#[sqlx::test(migrations = "../../migrations")]
async fn yesterdays_success_leaves_todays_backup_due(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let schedule = slot_started(&pool, 7200).await;
    insert_run(&pool, "succeeded", 7200 + 3600).await;

    assert!(tick(&pool, &fx.handle(), &schedule).await.unwrap());
    assert_eq!(run_count(&pool).await, 2);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_failed_attempt_is_retried_only_after_30_minutes(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let handle = fx.handle();
    let schedule = slot_started(&pool, 4 * 3600).await;

    insert_run(&pool, "failed", 10 * 60).await;
    assert!(
        !tick(&pool, &handle, &schedule).await.unwrap(),
        "10 min ago"
    );
    assert_eq!(run_count(&pool).await, 1);

    sqlx::query("DELETE FROM backup_runs")
        .execute(&pool)
        .await
        .unwrap();
    insert_run(&pool, "failed", 31 * 60).await;
    assert!(tick(&pool, &handle, &schedule).await.unwrap(), "31 min ago");
    assert_eq!(run_count(&pool).await, 2);
    let newest: String =
        sqlx::query_scalar("SELECT status FROM backup_runs ORDER BY id DESC LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(newest, "succeeded");
}

/// A failed run that started `started_ago` seconds ago and finished
/// `finished_ago` seconds ago with `error`.
async fn insert_failed_run(pool: &PgPool, started_ago: i32, finished_ago: i32, error: &str) {
    sqlx::query(
        "INSERT INTO backup_runs (trigger, status, started_at, finished_at, error)
         VALUES ('scheduled', 'failed', now() - make_interval(secs => $1),
                 now() - make_interval(secs => $2), $3)",
    )
    .bind(started_ago)
    .bind(finished_ago)
    .bind(error)
    .execute(pool)
    .await
    .unwrap();
}

#[sqlx::test(migrations = "../../migrations")]
async fn the_retry_delay_counts_from_when_a_long_failed_run_finished(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let schedule = slot_started(&pool, 4 * 3600).await;
    // Started 2 hours ago, failed 5 minutes ago: the last attempt ended 5
    // minutes ago, so the 30 minutes have not passed.
    insert_failed_run(&pool, 2 * 3600, 5 * 60, "boom").await;

    assert!(!tick(&pool, &fx.handle(), &schedule).await.unwrap());
    assert_eq!(run_count(&pool).await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_interrupted_run_swept_just_now_does_not_delay_the_catch_up(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let schedule = slot_started(&pool, 4 * 3600).await;
    // `sweep_stale` fails a leftover running row at startup: it started long
    // ago and "finished" a second ago, which says nothing about a retry.
    insert_failed_run(&pool, 3 * 3600, 1, "interrupted").await;

    assert!(tick(&pool, &fx.handle(), &schedule).await.unwrap());
    assert_eq!(run_count(&pool).await, 2);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_failing_scheduled_backup_is_recorded_and_not_repeated_at_once(pool: PgPool) {
    let mut fx = Fx::new(&pool).await;
    fx.stub_tools("echo 'pg_dump: boom' >&2; exit 1");
    let handle = fx.handle();
    let schedule = slot_started(&pool, 3600).await;

    assert!(
        tick(&pool, &handle, &schedule).await.unwrap(),
        "a run was made"
    );
    let (status, error): (String, Option<String>) =
        sqlx::query_as("SELECT status, error FROM backup_runs")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "failed");
    assert!(error.unwrap().contains("boom"));

    assert!(!tick(&pool, &handle, &schedule).await.unwrap());
    assert_eq!(run_count(&pool).await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_unconfigured_server_never_starts_a_scheduled_run(pool: PgPool) {
    let schedule = slot_started(&pool, 3600).await;
    let handle = BackupHandle::unconfigured();
    assert!(!tick(&pool, &handle, &schedule).await.unwrap());
    assert_eq!(run_count(&pool).await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_run_still_going_blocks_the_scheduled_one(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let schedule = slot_started(&pool, 3 * 3600).await;
    // Started 2 hours ago: past the retry delay, so the backup is due, but the
    // run has not finished and only one may run at a time.
    insert_run(&pool, "running", 2 * 3600).await;

    assert!(!tick(&pool, &fx.handle(), &schedule).await.unwrap());
    assert_eq!(run_count(&pool).await, 1);
    let running: i64 =
        sqlx::query_scalar("SELECT count(*) FROM backup_runs WHERE status = 'running'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(running, 1, "the hand-inserted row is untouched");
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_manual_success_inside_the_slot_counts_for_the_schedule(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let app = fx.app(&pool);
    let (_, token) = admin(&pool, &app).await;
    let (status, body, _) = post_backup(&app, &token).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let (_, _, run) = wait_finished(&app, &token, body["id"].as_i64().unwrap()).await;
    assert_eq!(run["status"], "succeeded");

    let schedule = slot_started(&pool, 3600).await;
    assert!(!tick(&pool, &fx.handle(), &schedule).await.unwrap());
    assert_eq!(run_count(&pool).await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn startup_sweep_fails_leftover_runs_and_removes_temp_dirs_only(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    insert_run(&pool, "running", 600).await;
    let dir = &fx.cfg.dir;
    std::fs::create_dir_all(dir.join(".tmp-20261201T023000Z")).unwrap();
    std::fs::write(dir.join(".tmp-20261201T023000Z/partial"), b"x").unwrap();
    fx.seed_old_backup();
    std::fs::write(dir.join("notes.txt"), b"keep").unwrap();
    let before: BTreeSet<String> = names(dir)
        .into_iter()
        .filter(|n| !n.starts_with(".tmp-"))
        .collect();

    startup_sweep(&pool, &fx.handle()).await;

    let (status, error): (String, Option<String>) =
        sqlx::query_as("SELECT status, error FROM backup_runs")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        (status.as_str(), error.as_deref()),
        ("failed", Some("interrupted"))
    );
    assert_eq!(names(dir), before, "only the temporary directory went");

    // Backups unconfigured: the stale row is still failed, nothing else breaks.
    insert_run(&pool, "running", 60).await;
    startup_sweep(&pool, &BackupHandle::unconfigured()).await;
    let running: i64 =
        sqlx::query_scalar("SELECT count(*) FROM backup_runs WHERE status = 'running'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(running, 0);
}
