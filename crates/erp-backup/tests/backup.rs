//! End-to-end backup, verify and restore against the real PostgreSQL client
//! tools and a real server. They need `DATABASE_URL` and `pg_dump`,
//! `pg_restore` and `psql` on `PATH`.

use erp_backup::{
    BackupConfig, BackupError, Manifest, Offsite, OffsiteStatus, PgConn, PgTools, Retention,
    archive_name, generate_identity, manifest_name, restore_archive, run_backup, sha256_file,
    verify_archive,
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(120);
const STAMP: &str = "20261201T023000Z";

fn base_url() -> String {
    std::env::var("DATABASE_URL").expect("DATABASE_URL must be set for the integration tests")
}

async fn current_database(pool: &PgPool) -> String {
    sqlx::query_scalar("SELECT current_database()")
        .fetch_one(pool)
        .await
        .unwrap()
}

fn conn_for(database: &str) -> PgConn {
    PgConn::from_url(&base_url())
        .unwrap()
        .with_database(database)
}

async fn pool_for(database: &str) -> PgPool {
    let options = PgConnectOptions::from_str(&base_url())
        .unwrap()
        .database(database);
    PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .unwrap()
}

async fn count(pool: &PgPool, table: &str) -> i64 {
    sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Creates a blank database next to the test database; returns its name.
async fn create_blank(pool: &PgPool, source: &str, label: &str) -> String {
    let tail = &source[source.len().saturating_sub(40)..];
    let name = format!("{label}_{tail}");
    drop_database(pool, &name).await;
    sqlx::query(AssertSqlSafe(format!("CREATE DATABASE \"{name}\"")))
        .execute(pool)
        .await
        .unwrap();
    name
}

async fn drop_database(pool: &PgPool, name: &str) {
    sqlx::query(AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"
    )))
    .execute(pool)
    .await
    .unwrap();
}

struct Fx {
    root: tempfile::TempDir,
    identity: String,
    cfg: BackupConfig,
}

impl Fx {
    async fn new(pool: &PgPool, offsite: bool) -> Fx {
        let root = tempfile::tempdir().unwrap();
        let (identity, recipient) = generate_identity();
        let offsite = offsite.then(|| {
            let dir = root.path().join("offsite");
            std::fs::create_dir(&dir).unwrap();
            Offsite::Dir(dir)
        });
        let cfg = BackupConfig {
            dir: root.path().join("backups"),
            recipient,
            conn: conn_for(&current_database(pool).await),
            pg: PgTools::default(),
            offsite,
            retention: Retention {
                keep_recent: 2,
                // All stamps below are in one month; the monthly rule then
                // keeps only the newest archive, which keep_recent keeps anyway.
                keep_months: 1,
            },
            dump_timeout: TIMEOUT,
        };
        Fx {
            root,
            identity,
            cfg,
        }
    }

    fn archive(&self) -> PathBuf {
        self.cfg.dir.join(archive_name(STAMP))
    }

    fn manifest(&self) -> PathBuf {
        self.cfg.dir.join(manifest_name(STAMP))
    }

    /// A copy of the archive (and manifest) in a scratch place to tamper with.
    fn scratch_copy(&self) -> (PathBuf, PathBuf) {
        let d = self.root.path().join("scratch");
        std::fs::create_dir_all(&d).unwrap();
        let a = d.join(archive_name(STAMP));
        let m = d.join(manifest_name(STAMP));
        std::fs::copy(self.archive(), &a).unwrap();
        std::fs::copy(self.manifest(), &m).unwrap();
        (a, m)
    }
}

fn names(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}

fn pairs(stamps: &[&str]) -> BTreeSet<String> {
    stamps
        .iter()
        .flat_map(|s| [archive_name(s), manifest_name(s)])
        .collect()
}

#[sqlx::test(migrations = "../../migrations")]
async fn backup_writes_an_encrypted_archive_and_a_matching_manifest(pool: PgPool) {
    let fx = Fx::new(&pool, false).await;
    let report = run_backup(&fx.cfg, STAMP).await.unwrap();

    assert_eq!(names(&fx.cfg.dir), pairs(&[STAMP]));
    let manifest = Manifest::read(&fx.manifest()).unwrap();
    let size = std::fs::metadata(fx.archive()).unwrap().len();
    let sha = sha256_file(&fx.archive()).unwrap();
    assert_eq!(manifest.size_bytes, size);
    assert_eq!(manifest.sha256, sha);
    assert_eq!(
        (report.size_bytes, report.sha256.as_str()),
        (size, sha.as_str())
    );
    assert_eq!(manifest.database, fx.cfg.conn.database);
    assert!(manifest.pg_dump_version.starts_with("pg_dump (PostgreSQL)"));
    assert_eq!(report.offsite, OffsiteStatus::NotConfigured);

    // Without decrypting, the archive is not a pg_restore input.
    let err = fx.cfg.pg.toc_entries(&fx.archive()).await.unwrap_err();
    assert!(matches!(err, BackupError::Tool { .. }), "{err:?}");
    let bytes = std::fs::read(fx.archive()).unwrap();
    assert!(bytes.starts_with(b"age-encryption.org/v1"));
    assert!(!bytes.windows(5).any(|w| w == b"PGDMP"));
}

#[sqlx::test(migrations = "../../migrations")]
async fn retention_keeps_the_two_newest_locally_and_offsite(pool: PgPool) {
    let fx = Fx::new(&pool, true).await;
    let stamps = [
        "20261201T010000Z",
        "20261202T010000Z",
        "20261203T010000Z",
        "20261204T010000Z",
    ];
    let mut reports = Vec::new();
    for s in stamps {
        let r = run_backup(&fx.cfg, s).await.unwrap();
        assert_eq!(r.offsite, OffsiteStatus::Uploaded, "{s}");
        reports.push(r);
    }
    let kept = pairs(&stamps[2..]);
    assert_eq!(names(&fx.cfg.dir), kept);
    let Some(Offsite::Dir(offsite)) = &fx.cfg.offsite else {
        unreachable!()
    };
    assert_eq!(names(offsite), kept);

    // Run 3 expired run 1, run 4 expired run 2, locally and remotely alike.
    for (i, expired) in [(2, stamps[0]), (3, stamps[1])] {
        let want = vec![archive_name(expired), manifest_name(expired)];
        assert_eq!(reports[i].pruned_local, want);
        assert_eq!(reports[i].pruned_offsite, want);
    }
    assert!(reports[0].pruned_local.is_empty() && reports[1].pruned_local.is_empty());
}

#[sqlx::test(migrations = "../../migrations")]
async fn the_monthly_rule_keeps_an_older_month_beyond_keep_recent(pool: PgPool) {
    let mut fx = Fx::new(&pool, true).await;
    fx.cfg.retention = Retention {
        keep_recent: 2,
        keep_months: 2,
    };
    let stamps = [
        "20261115T010000Z",
        "20261201T010000Z",
        "20261202T010000Z",
        "20261203T010000Z",
    ];
    let mut last = None;
    for s in stamps {
        let r = run_backup(&fx.cfg, s).await.unwrap();
        assert_eq!(r.offsite, OffsiteStatus::Uploaded, "{s}");
        assert!(r.prune_warnings.is_empty(), "{s}: {:?}", r.prune_warnings);
        last = Some(r);
    }
    // keep_recent keeps 12-02 and 12-03; the monthly rule keeps December's
    // newest (12-03, already kept) and November's newest, 11-15, although it is
    // older than the two most recent. Only 12-01 expires (in the last run).
    let kept = pairs(&[stamps[0], stamps[2], stamps[3]]);
    assert_eq!(names(&fx.cfg.dir), kept);
    let Some(Offsite::Dir(offsite)) = &fx.cfg.offsite else {
        unreachable!()
    };
    assert_eq!(names(offsite), kept);
    let last = last.unwrap();
    let want = vec![archive_name(stamps[1]), manifest_name(stamps[1])];
    assert_eq!(last.pruned_local, want);
    assert_eq!(last.pruned_offsite, want);
}

#[sqlx::test(migrations = "../../migrations")]
async fn verify_passes_and_every_kind_of_damage_fails(pool: PgPool) {
    let fx = Fx::new(&pool, false).await;
    run_backup(&fx.cfg, STAMP).await.unwrap();
    let pg = &fx.cfg.pg;

    let ok = verify_archive(
        &fx.archive(),
        Some(&fx.manifest()),
        &fx.identity,
        pg,
        &fx.cfg.dir,
    )
    .await
    .unwrap();
    assert!(ok.sha256_checked && ok.toc_entries > 0);
    let ok = verify_archive(&fx.archive(), None, &fx.identity, pg, &fx.cfg.dir)
        .await
        .unwrap();
    assert!(!ok.sha256_checked && ok.toc_entries > 0);

    // Wrong identity.
    let (wrong, _) = generate_identity();
    let err = verify_archive(&fx.archive(), Some(&fx.manifest()), &wrong, pg, &fx.cfg.dir)
        .await
        .unwrap_err();
    assert!(matches!(err, BackupError::Crypto(_)), "{err:?}");

    // A flipped byte: the manifest catches it; without one, decryption does.
    let (a, m) = fx.scratch_copy();
    let mut bytes = std::fs::read(&a).unwrap();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0x01;
    std::fs::write(&a, &bytes).unwrap();
    let err = verify_archive(&a, Some(&m), &fx.identity, pg, &fx.cfg.dir)
        .await
        .unwrap_err();
    assert!(matches!(err, BackupError::Integrity(_)), "{err:?}");
    let err = verify_archive(&a, None, &fx.identity, pg, &fx.cfg.dir)
        .await
        .unwrap_err();
    assert!(matches!(err, BackupError::Crypto(_)), "{err:?}");

    // A truncated archive.
    let (a, m) = fx.scratch_copy();
    let bytes = std::fs::read(&a).unwrap();
    std::fs::write(&a, &bytes[..bytes.len() - 100]).unwrap();
    let err = verify_archive(&a, Some(&m), &fx.identity, pg, &fx.cfg.dir)
        .await
        .unwrap_err();
    assert!(matches!(err, BackupError::Integrity(_)), "{err:?}");
    let err = verify_archive(&a, None, &fx.identity, pg, &fx.cfg.dir)
        .await
        .unwrap_err();
    assert!(matches!(err, BackupError::Crypto(_)), "{err:?}");

    // A manifest whose sha256 was edited (the archive itself is intact).
    let (a, m) = fx.scratch_copy();
    let mut manifest = Manifest::read(&m).unwrap();
    manifest.sha256 = "0".repeat(64);
    std::fs::remove_file(&m).unwrap();
    manifest.write(&m).unwrap();
    let err = verify_archive(&a, Some(&m), &fx.identity, pg, &fx.cfg.dir)
        .await
        .unwrap_err();
    assert!(matches!(err, BackupError::Integrity(_)), "{err:?}");

    // No temporary directory is left anywhere.
    for d in [fx.cfg.dir.clone(), fx.root.path().join("scratch")] {
        assert!(names(&d).iter().all(|n| !n.starts_with(".tmp-")), "{d:?}");
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn restore_into_an_empty_database_reproduces_the_data(pool: PgPool) {
    // Rows in every table that is compared, beyond what the migrations seed.
    sqlx::raw_sql(
        "INSERT INTO users (username, password_hash, role_id) \
           SELECT 'backup-test', 'x', id FROM roles WHERE name = 'admin'; \
         INSERT INTO audit_log (user_id, action, target_type) \
           SELECT id, 'backup.test', 'user' FROM users WHERE username = 'backup-test';",
    )
    .execute(&pool)
    .await
    .unwrap();
    let fx = Fx::new(&pool, false).await;
    run_backup(&fx.cfg, STAMP).await.unwrap();

    let source = current_database(&pool).await;
    let target = create_blank(&pool, &source, "restore").await;
    restore_archive(
        &fx.archive(),
        Some(&fx.manifest()),
        &fx.identity,
        &conn_for(&target),
        &fx.cfg.pg,
        &fx.cfg.dir,
        TIMEOUT,
    )
    .await
    .unwrap();

    let target_pool = pool_for(&target).await;
    for table in [
        "roles",
        "role_permissions",
        "users",
        "audit_log",
        "_sqlx_migrations",
    ] {
        let expected = count(&pool, table).await;
        assert!(expected > 0, "{table} should have rows");
        assert_eq!(count(&target_pool, table).await, expected, "{table}");
    }
    target_pool.close().await;
    drop_database(&pool, &target).await;
    assert!(names(&fx.cfg.dir).iter().all(|n| !n.starts_with(".tmp-")));
}

#[sqlx::test(migrations = "../../migrations")]
async fn restore_into_a_non_empty_database_is_refused_before_decrypting(pool: PgPool) {
    let fx = Fx::new(&pool, false).await;
    run_backup(&fx.cfg, STAMP).await.unwrap();
    let roles = count(&pool, "roles").await;

    // A wrong identity: if anything were decrypted first, this would be Crypto.
    let (wrong, _) = generate_identity();
    let err = restore_archive(
        &fx.archive(),
        Some(&fx.manifest()),
        &wrong,
        &fx.cfg.conn,
        &fx.cfg.pg,
        &fx.cfg.dir,
        TIMEOUT,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, BackupError::TargetNotEmpty), "{err:?}");
    assert_eq!(count(&pool, "roles").await, roles);
}
