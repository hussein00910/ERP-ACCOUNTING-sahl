//! Runs the built `erp-backup` binary. The database tests need `DATABASE_URL`
//! and `pg_dump`, `pg_restore` and `psql` on `PATH`, like `tests/backup.rs`.
#![cfg(unix)]

use erp_backup::{
    BackupConfig, PgConn, PgTools, Retention, archive_name, decrypt_file, encrypt_file,
    manifest_name, run_backup, verify_archive,
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::str::FromStr;
use std::time::Duration;

const STAMP: &str = "20261201T023000Z";
/// Used when `DATABASE_URL` has no password (a server with `trust` auth).
const FALLBACK_PASSWORD: &str = "t0ps3cret-Pw_42";
const IDENTITY_PREFIX: &str = "AGE-SECRET-KEY-1";

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_erp-backup"))
        .args(args)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn code(out: &Output) -> Option<i32> {
    out.status.code()
}

fn base_url() -> String {
    std::env::var("DATABASE_URL").expect("DATABASE_URL must be set for the integration tests")
}

/// The password the target URLs carry: the one in `DATABASE_URL` when it has
/// one (so the tests also run against a server with password auth), else
/// [`FALLBACK_PASSWORD`], which a `trust` server ignores.
fn password() -> String {
    let url = url::Url::parse(&base_url()).unwrap();
    match url.password() {
        Some(p) if !p.is_empty() => percent_decode(p),
        _ => FALLBACK_PASSWORD.to_owned(),
    }
}

fn percent_decode(s: &str) -> String {
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(hi << 4 | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).expect("DATABASE_URL password is not UTF-8")
}

/// [`password`] as it appears, percent-encoded, inside a target URL.
fn encoded_password() -> String {
    url::Url::parse(&url_with_password("x"))
        .unwrap()
        .password()
        .unwrap()
        .to_owned()
}

/// `DATABASE_URL` pointed at `database`, with a password (see [`password`]).
fn url_with_password(database: &str) -> String {
    let mut url = url::Url::parse(&base_url()).unwrap();
    // Keep a password that `DATABASE_URL` already has as it is written there:
    // `set_password` does not escape `%`, so writing back the decoded form
    // could produce an invalid escape.
    if url.password().is_none_or(str::is_empty) {
        url.set_password(Some(FALLBACK_PASSWORD)).unwrap();
    }
    url.set_path(&format!("/{database}"));
    url.to_string()
}

fn path_str(p: &Path) -> &str {
    p.to_str().unwrap()
}

async fn current_database(pool: &PgPool) -> String {
    sqlx::query_scalar("SELECT current_database()")
        .fetch_one(pool)
        .await
        .unwrap()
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

/// A key pair made by the CLI, and an archive of the test database made with it.
struct Fx {
    root: tempfile::TempDir,
    identity_file: PathBuf,
    identity: String,
    archive: PathBuf,
    manifest: PathBuf,
    source_db: String,
}

impl Fx {
    async fn new(pool: &PgPool) -> Fx {
        let root = tempfile::tempdir().unwrap();
        let identity_file = root.path().join("identity.txt");
        let out = run(&["keygen", "--out", path_str(&identity_file)]);
        assert_eq!(code(&out), Some(0), "{}", text(&out.stderr));
        let recipient = text(&out.stdout).trim().to_owned();
        let identity = std::fs::read_to_string(&identity_file)
            .unwrap()
            .trim()
            .to_owned();

        let source_db = current_database(pool).await;
        let cfg = BackupConfig {
            dir: root.path().join("backups"),
            recipient,
            conn: PgConn::from_url(&base_url())
                .unwrap()
                .with_database(&source_db),
            pg: PgTools::default(),
            offsite: None,
            retention: Retention {
                keep_recent: 2,
                keep_months: 1,
            },
            dump_timeout: Duration::from_secs(120),
        };
        run_backup(&cfg, STAMP).await.unwrap();
        Fx {
            archive: cfg.dir.join(archive_name(STAMP)),
            manifest: cfg.dir.join(manifest_name(STAMP)),
            identity_file,
            identity,
            source_db,
            root,
        }
    }

    fn work_dir(&self) -> PathBuf {
        let d = self.root.path().join("work");
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// An identity file that is a different, valid key.
    fn other_identity_file(&self) -> PathBuf {
        let p = self.root.path().join("other-identity.txt");
        let out = run(&["keygen", "--out", path_str(&p)]);
        assert_eq!(code(&out), Some(0));
        p
    }

    /// Must never appear on stdout or stderr.
    fn assert_no_secrets(&self, out: &Output, also: &[&str]) {
        for stream in [&out.stdout, &out.stderr] {
            let s = text(stream);
            assert!(!s.contains(IDENTITY_PREFIX), "identity leaked: {s}");
            assert!(!s.contains(&self.identity), "identity leaked: {s}");
            // Both forms: the decoded password and the percent-encoded one
            // that a target URL carries when it has reserved characters.
            let pw = password();
            assert!(!s.contains(&pw), "password leaked: {s}");
            let encoded = encoded_password();
            assert!(!s.contains(&encoded), "encoded password leaked: {s}");
            for secret in also {
                assert!(!s.contains(secret), "{secret} leaked: {s}");
            }
        }
    }
}

fn entries(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}

// ---------------------------------------------------------------- keygen

#[test]
fn keygen_writes_a_0600_identity_and_prints_a_recipient_that_encrypts() {
    let dir = tempfile::tempdir().unwrap();
    let identity_file = dir.path().join("id.txt");
    let out = run(&["keygen", "--out", path_str(&identity_file)]);
    assert_eq!(code(&out), Some(0), "{}", text(&out.stderr));

    let mode = std::fs::metadata(&identity_file)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);

    let recipient = text(&out.stdout).trim().to_owned();
    assert!(recipient.starts_with("age1"), "{recipient}");
    assert_eq!(text(&out.stdout).lines().count(), 1);

    // The printed recipient and the written identity are one working pair.
    let identity = std::fs::read_to_string(&identity_file).unwrap();
    assert!(identity.starts_with(IDENTITY_PREFIX));
    let plain = dir.path().join("plain");
    std::fs::write(&plain, b"ledger").unwrap();
    let enc = dir.path().join("plain.age");
    encrypt_file(&plain, &enc, &recipient).unwrap();
    let dec = dir.path().join("plain.out");
    decrypt_file(&enc, &dec, identity.trim()).unwrap();
    assert_eq!(std::fs::read(&dec).unwrap(), b"ledger");

    // The identity itself is never printed; the Arabic reminder says where
    // it belongs and what losing it means.
    for stream in [&out.stdout, &out.stderr] {
        assert!(!text(stream).contains(IDENTITY_PREFIX));
    }
    let reminder = text(&out.stderr);
    assert!(reminder.contains("خارج الخادم"), "{reminder}");
    assert!(reminder.contains("لا يمكن فك تشفير"), "{reminder}");
}

#[test]
fn keygen_refuses_to_overwrite_and_leaves_the_file_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let identity_file = dir.path().join("id.txt");
    assert_eq!(
        code(&run(&["keygen", "--out", path_str(&identity_file)])),
        Some(0)
    );
    let before = std::fs::read(&identity_file).unwrap();

    let out = run(&["keygen", "--out", path_str(&identity_file)]);
    assert_eq!(code(&out), Some(1));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    assert!(
        text(&out.stderr).contains("id.txt"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(std::fs::read(&identity_file).unwrap(), before);

    // Some other file that happens to be there, with its own mode.
    let other = dir.path().join("other.txt");
    std::fs::write(&other, b"keep me").unwrap();
    std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o644)).unwrap();
    let out = run(&["keygen", "--out", path_str(&other)]);
    assert_eq!(code(&out), Some(1));
    assert_eq!(std::fs::read(&other).unwrap(), b"keep me");
    assert_eq!(
        std::fs::metadata(&other).unwrap().permissions().mode() & 0o777,
        0o644
    );
}

#[test]
fn keygen_does_not_follow_a_symlink_at_the_output_path() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("victim.txt");
    let link = dir.path().join("id.txt");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let out = run(&["keygen", "--out", path_str(&link)]);
    assert_eq!(code(&out), Some(1));
    assert!(!target.exists());
}

#[test]
fn keygen_into_a_missing_directory_fails_without_leaving_anything() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(&["keygen", "--out", path_str(&dir.path().join("nope/id.txt"))]);
    assert_eq!(code(&out), Some(1));
    assert!(out.stdout.is_empty());
    assert!(!dir.path().join("nope").exists());
}

// ---------------------------------------------------------------- verify

#[sqlx::test(migrations = "../../migrations")]
async fn verify_succeeds_and_reports_the_entry_count(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let work = fx.work_dir();
    let backups_before = entries(fx.archive.parent().unwrap());

    let expected = verify_archive(
        &fx.archive,
        Some(&fx.manifest),
        &fx.identity,
        &PgTools::default(),
        &work,
    )
    .await
    .unwrap()
    .toc_entries;

    let out = run(&[
        "verify",
        "--archive",
        path_str(&fx.archive),
        "--identity",
        path_str(&fx.identity_file),
        "--work-dir",
        path_str(&work),
    ]);
    assert_eq!(code(&out), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(stdout.contains(&format!("{expected} entries")), "{stdout}");
    assert!(stdout.contains("sha256 checked"), "{stdout}");
    assert!(out.stderr.is_empty(), "{}", text(&out.stderr));
    fx.assert_no_secrets(&out, &[]);

    // Nothing was written beside the archive; the work dir is left clean.
    assert_eq!(entries(fx.archive.parent().unwrap()), backups_before);
    assert!(entries(&work).is_empty(), "{:?}", entries(&work));
}

#[sqlx::test(migrations = "../../migrations")]
async fn verify_without_a_manifest_needs_no_manifest_and_says_sha_was_not_checked(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let lone = fx.root.path().join("lone");
    std::fs::create_dir(&lone).unwrap();
    let archive = lone.join(archive_name(STAMP));
    std::fs::copy(&fx.archive, &archive).unwrap();
    let id = path_str(&fx.identity_file);

    // No sibling manifest and no flag: an error, not a silent downgrade.
    let out = run(&["verify", "--archive", path_str(&archive), "--identity", id]);
    assert_eq!(code(&out), Some(1));
    assert!(out.stdout.is_empty());
    let stderr = text(&out.stderr);
    assert!(stderr.contains("manifest"), "{stderr}");
    assert!(stderr.contains("--no-manifest"), "{stderr}");
    fx.assert_no_secrets(&out, &[]);

    let out = run(&[
        "verify",
        "--archive",
        path_str(&archive),
        "--identity",
        id,
        "--no-manifest",
    ]);
    assert_eq!(code(&out), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("sha256 not checked"));

    // An explicit manifest from elsewhere is accepted.
    let out = run(&[
        "verify",
        "--archive",
        path_str(&archive),
        "--identity",
        id,
        "--manifest",
        path_str(&fx.manifest),
    ]);
    assert_eq!(code(&out), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("sha256 checked"));

    // The two manifest options exclude each other.
    let out = run(&[
        "verify",
        "--archive",
        path_str(&archive),
        "--identity",
        id,
        "--manifest",
        path_str(&fx.manifest),
        "--no-manifest",
    ]);
    assert_eq!(code(&out), Some(1));
}

#[sqlx::test(migrations = "../../migrations")]
async fn verify_with_the_wrong_identity_fails_without_leaking_either_key(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let other = fx.other_identity_file();
    let other_text = std::fs::read_to_string(&other).unwrap();
    let out = run(&[
        "verify",
        "--archive",
        path_str(&fx.archive),
        "--identity",
        path_str(&other),
    ]);
    assert_eq!(code(&out), Some(1));
    assert!(out.stdout.is_empty());
    assert!(!out.stderr.is_empty());
    fx.assert_no_secrets(&out, &[other_text.trim()]);
}

#[sqlx::test(migrations = "../../migrations")]
async fn verify_reports_a_missing_or_garbage_identity_file_without_printing_it(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let archive = path_str(&fx.archive);

    let missing = fx.root.path().join("absent.txt");
    let out = run(&[
        "verify",
        "--archive",
        archive,
        "--identity",
        path_str(&missing),
    ]);
    assert_eq!(code(&out), Some(1));
    assert!(text(&out.stderr).contains("absent.txt"));

    let garbage = fx.root.path().join("garbage.txt");
    std::fs::write(&garbage, "not-a-key-but-private-text\n").unwrap();
    let out = run(&[
        "verify",
        "--archive",
        archive,
        "--identity",
        path_str(&garbage),
    ]);
    assert_eq!(code(&out), Some(1));
    fx.assert_no_secrets(&out, &["not-a-key-but-private-text"]);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_missing_postgres_tool_directory_is_an_error(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let missing = fx.root.path().join("no-such-bin");
    let out = run(&[
        "verify",
        "--archive",
        path_str(&fx.archive),
        "--identity",
        path_str(&fx.identity_file),
        "--pg-bin-dir",
        path_str(&missing),
    ]);
    assert_eq!(code(&out), Some(1));
    assert!(
        text(&out.stderr).contains("not found"),
        "{}",
        text(&out.stderr)
    );
}

// --------------------------------------------------------------- restore

#[sqlx::test(migrations = "../../migrations")]
async fn restore_into_a_fresh_database_copies_the_data(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let target = create_blank(&pool, &fx.source_db, "cli_restore").await;
    let url = url_with_password(&target);
    let work = fx.work_dir();

    let out = run(&[
        "restore",
        "--archive",
        path_str(&fx.archive),
        "--identity",
        path_str(&fx.identity_file),
        "--target-url",
        &url,
        "--work-dir",
        path_str(&work),
    ]);
    assert_eq!(code(&out), Some(0), "{}", text(&out.stderr));
    fx.assert_no_secrets(&out, &[]);
    assert!(entries(&work).is_empty(), "{:?}", entries(&work));

    let restored = pool_for(&target).await;
    let roles = count(&pool, "roles").await;
    assert!(roles > 0);
    assert_eq!(count(&restored, "roles").await, roles);
    restored.close().await;
    drop_database(&pool, &target).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn restore_into_a_non_empty_database_fails_and_changes_nothing(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let roles = count(&pool, "roles").await;
    let url = url_with_password(&fx.source_db);

    let out = run(&[
        "restore",
        "--archive",
        path_str(&fx.archive),
        "--identity",
        path_str(&fx.identity_file),
        "--target-url",
        &url,
    ]);
    assert_eq!(code(&out), Some(1));
    assert!(out.stdout.is_empty());
    let stderr = text(&out.stderr);
    assert!(stderr.contains("not empty"), "{stderr}");
    // The target password never reaches any output, not even on this failure.
    fx.assert_no_secrets(&out, &[]);
    assert_eq!(count(&pool, "roles").await, roles);
}

#[sqlx::test(migrations = "../../migrations")]
async fn restore_has_no_default_target_and_never_reads_database_url(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let roles = count(&pool, "roles").await;
    // DATABASE_URL points at the (non-empty) source database; it must be ignored.
    let out = Command::new(env!("CARGO_BIN_EXE_erp-backup"))
        .env("DATABASE_URL", url_with_password(&fx.source_db))
        .args([
            "restore",
            "--archive",
            path_str(&fx.archive),
            "--identity",
            path_str(&fx.identity_file),
        ])
        .output()
        .unwrap();
    assert_eq!(code(&out), Some(1));
    assert!(out.stdout.is_empty());
    let stderr = text(&out.stderr);
    assert!(stderr.contains("--target-url"), "{stderr}");
    // Had it used DATABASE_URL the error would be "not empty".
    assert!(!stderr.contains("not empty"), "{stderr}");
    fx.assert_no_secrets(&out, &[]);
    assert_eq!(count(&pool, "roles").await, roles);
}

#[sqlx::test(migrations = "../../migrations")]
async fn restore_checks_the_manifest_and_the_identity_before_touching_the_target(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let target = create_blank(&pool, &fx.source_db, "cli_restore_bad").await;
    let url = url_with_password(&target);
    let target_pool = pool_for(&target).await;
    let archive = path_str(&fx.archive);
    let id = path_str(&fx.identity_file);

    // No sibling manifest (archive copied alone) and no --no-manifest.
    let lone = fx.root.path().join("lone");
    std::fs::create_dir(&lone).unwrap();
    let lone_archive = lone.join(archive_name(STAMP));
    std::fs::copy(&fx.archive, &lone_archive).unwrap();
    let out = run(&[
        "restore",
        "--archive",
        path_str(&lone_archive),
        "--identity",
        id,
        "--target-url",
        &url,
    ]);
    assert_eq!(code(&out), Some(1));
    assert!(
        text(&out.stderr).contains("manifest"),
        "{}",
        text(&out.stderr)
    );
    fx.assert_no_secrets(&out, &[]);

    // Wrong identity.
    let other = fx.other_identity_file();
    let out = run(&[
        "restore",
        "--archive",
        archive,
        "--identity",
        path_str(&other),
        "--target-url",
        &url,
    ]);
    assert_eq!(code(&out), Some(1));
    fx.assert_no_secrets(&out, &[std::fs::read_to_string(&other).unwrap().trim()]);

    // A malformed manifest path.
    let out = run(&[
        "restore",
        "--archive",
        archive,
        "--identity",
        id,
        "--target-url",
        &url,
        "--manifest",
        path_str(&fx.root.path().join("absent.manifest.json")),
    ]);
    assert_eq!(code(&out), Some(1));

    // None of the failures left anything in the target.
    let objects: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public'",
    )
    .fetch_one(&target_pool)
    .await
    .unwrap();
    assert_eq!(objects, 0);
    target_pool.close().await;
    drop_database(&pool, &target).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn restore_without_the_manifest_flag_restores_when_asked(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let target = create_blank(&pool, &fx.source_db, "cli_restore_nm").await;
    let url = url_with_password(&target);
    let lone = fx.root.path().join("lone");
    std::fs::create_dir(&lone).unwrap();
    let archive = lone.join(archive_name(STAMP));
    std::fs::copy(&fx.archive, &archive).unwrap();

    let out = run(&[
        "restore",
        "--archive",
        path_str(&archive),
        "--identity",
        path_str(&fx.identity_file),
        "--target-url",
        &url,
        "--no-manifest",
    ]);
    assert_eq!(code(&out), Some(0), "{}", text(&out.stderr));
    fx.assert_no_secrets(&out, &[]);
    let restored = pool_for(&target).await;
    assert_eq!(count(&restored, "roles").await, count(&pool, "roles").await);
    restored.close().await;
    drop_database(&pool, &target).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn the_target_password_appears_nowhere_even_in_usage_and_url_errors(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let url = url_with_password(&fx.source_db);
    let archive = path_str(&fx.archive);
    let id = path_str(&fx.identity_file);
    let base = ["restore", "--archive", archive, "--identity", id];

    // Each case fails; none may print the password, in either form of option.
    let stray = format!("--target-url={url}");
    let unknown_param = format!("{url}?host=evil");
    let bad_port = url.replace("127.0.0.1:5544", "127.0.0.1:notaport");
    let bad_scheme = url.replace("postgres://", "mysql://");
    let cases: Vec<Vec<&str>> = vec![
        // A stray positional argument (the URL pasted a second time).
        [&base[..], &["--target-url", &url, &url]].concat(),
        // The same option twice.
        [&base[..], &["--target-url", &url, "--target-url", &url]].concat(),
        // Unknown option next to the `=` form.
        [&base[..], &[&stray, "--bogus"]].concat(),
        // URLs the library rejects.
        [&base[..], &["--target-url", &unknown_param]].concat(),
        [&base[..], &["--target-url", &bad_port]].concat(),
        [&base[..], &["--target-url", &bad_scheme]].concat(),
        // Contradictory manifest options.
        [
            &base[..],
            &["--target-url", &url, "--manifest", "x", "--no-manifest"],
        ]
        .concat(),
    ];
    for args in cases {
        let out = run(&args);
        assert_eq!(code(&out), Some(1), "{args:?}: {}", text(&out.stderr));
        assert!(out.stdout.is_empty());
        assert!(!out.stderr.is_empty());
        fx.assert_no_secrets(&out, &[]);
    }
}

#[test]
fn help_and_version_style_requests_succeed_on_stdout() {
    let out = run(&["--help"]);
    assert_eq!(code(&out), Some(0));
    let stdout = text(&out.stdout);
    for word in ["keygen", "verify", "restore"] {
        assert!(stdout.contains(word), "{stdout}");
    }
    assert!(out.stderr.is_empty());

    let out = run(&[]);
    assert_eq!(code(&out), Some(1));
}

// ------------------------------------------------- target URL from file/stdin

/// Runs the binary with `input` on its stdin.
fn run_with_stdin(args: &[&str], input: &str) -> Output {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = Command::new(env!("CARGO_BIN_EXE_erp-backup"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn write_url_file(fx: &Fx, content: &str) -> PathBuf {
    let p = fx.root.path().join("target-url.txt");
    std::fs::write(&p, content).unwrap();
    p
}

#[sqlx::test(migrations = "../../migrations")]
async fn restore_reads_the_target_url_from_a_file(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let target = create_blank(&pool, &fx.source_db, "cli_restore_file").await;
    let url = url_with_password(&target);
    let url_file = write_url_file(&fx, &format!("{url}\n"));

    let out = run(&[
        "restore",
        "--archive",
        path_str(&fx.archive),
        "--identity",
        path_str(&fx.identity_file),
        "--target-url-file",
        path_str(&url_file),
    ]);
    assert_eq!(code(&out), Some(0), "{}", text(&out.stderr));
    fx.assert_no_secrets(&out, &[&url]);

    let restored = pool_for(&target).await;
    let roles = count(&pool, "roles").await;
    assert!(roles > 0);
    assert_eq!(count(&restored, "roles").await, roles);
    restored.close().await;
    drop_database(&pool, &target).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn restore_reads_the_target_url_from_stdin(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let target = create_blank(&pool, &fx.source_db, "cli_restore_stdin").await;
    let url = url_with_password(&target);

    let out = run_with_stdin(
        &[
            "restore",
            "--archive",
            path_str(&fx.archive),
            "--identity",
            path_str(&fx.identity_file),
            "--target-url-file",
            "-",
        ],
        &format!("{url}\r\n"),
    );
    assert_eq!(code(&out), Some(0), "{}", text(&out.stderr));
    fx.assert_no_secrets(&out, &[&url]);

    let restored = pool_for(&target).await;
    assert_eq!(count(&restored, "roles").await, count(&pool, "roles").await);
    restored.close().await;
    drop_database(&pool, &target).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn exactly_one_target_option_is_required(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let url = url_with_password(&fx.source_db);
    let url_file = write_url_file(&fx, &url);
    let base = [
        "restore",
        "--archive",
        path_str(&fx.archive),
        "--identity",
        path_str(&fx.identity_file),
    ];

    let both = [
        &base[..],
        &[
            "--target-url",
            &url,
            "--target-url-file",
            path_str(&url_file),
        ],
    ]
    .concat();
    let neither = base.to_vec();
    for args in [both, neither] {
        let out = run(&args);
        assert_eq!(code(&out), Some(1), "{args:?}");
        assert!(out.stdout.is_empty());
        let stderr = text(&out.stderr);
        assert!(stderr.contains("--target-url"), "{stderr}");
        fx.assert_no_secrets(&out, &[&url]);
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_failing_restore_via_the_url_file_leaks_nothing(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let roles = count(&pool, "roles").await;
    let url = url_with_password(&fx.source_db);
    let url_file = write_url_file(&fx, &url);
    let archive = path_str(&fx.archive);
    let id = path_str(&fx.identity_file);

    // The source database is not empty.
    let out = run(&[
        "restore",
        "--archive",
        archive,
        "--identity",
        id,
        "--target-url-file",
        path_str(&url_file),
    ]);
    assert_eq!(code(&out), Some(1));
    assert!(out.stdout.is_empty());
    assert!(
        text(&out.stderr).contains("not empty"),
        "{}",
        text(&out.stderr)
    );
    fx.assert_no_secrets(&out, &[&url]);
    assert_eq!(count(&pool, "roles").await, roles);

    // URLs the library rejects, read from the file and from stdin.
    for bad in [
        url.replace("127.0.0.1:5544", "127.0.0.1:notaport"),
        format!("{url}?host=evil"),
        url.replace("postgres://", "mysql://"),
    ] {
        std::fs::write(&url_file, &bad).unwrap();
        let out = run(&[
            "restore",
            "--archive",
            archive,
            "--identity",
            id,
            "--target-url-file",
            path_str(&url_file),
        ]);
        assert_eq!(code(&out), Some(1), "{}", text(&out.stderr));
        assert!(!out.stderr.is_empty());
        fx.assert_no_secrets(&out, &[&bad]);

        let out = run_with_stdin(
            &[
                "restore",
                "--archive",
                archive,
                "--identity",
                id,
                "--target-url-file",
                "-",
            ],
            &bad,
        );
        assert_eq!(code(&out), Some(1));
        fx.assert_no_secrets(&out, &[&bad]);
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_empty_or_unreadable_url_file_is_a_clear_error(pool: PgPool) {
    let fx = Fx::new(&pool).await;
    let archive = path_str(&fx.archive);
    let id = path_str(&fx.identity_file);
    let args = |file: &str| {
        run(&[
            "restore",
            "--archive",
            archive,
            "--identity",
            id,
            "--target-url-file",
            file,
        ])
    };

    for content in ["", " \n\t\r\n"] {
        let url_file = write_url_file(&fx, content);
        let out = args(path_str(&url_file));
        assert_eq!(code(&out), Some(1));
        assert!(out.stdout.is_empty());
        let stderr = text(&out.stderr);
        assert!(stderr.contains("empty"), "{stderr}");
    }
    let out = run_with_stdin(
        &[
            "restore",
            "--archive",
            archive,
            "--identity",
            id,
            "--target-url-file",
            "-",
        ],
        "\n",
    );
    assert_eq!(code(&out), Some(1));
    assert!(text(&out.stderr).contains("empty"), "{}", text(&out.stderr));

    let missing = fx.root.path().join("no-such-url-file");
    let out = args(path_str(&missing));
    assert_eq!(code(&out), Some(1));
    assert!(text(&out.stderr).contains("no-such-url-file"));
}
