//! End to end: a backup taken while the books are being written restores, with
//! the real PostgreSQL client tools from `PATH`, into a new empty database that
//! holds a consistent copy of the ledger and a server that keeps working on it.
//!
//! The router, login and posting helpers are copied here on purpose: this test
//! does not share code with the other test binaries.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;

use argon2::{Argon2, Params, PasswordHasher};
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use erp_backup::{
    BackupConfig, BackupError, Offsite, PgConn, PgTools, Retention, generate_identity,
    restore_archive, run_backup, sha256_file, verify_archive,
};
use erp_server::{AppState, router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::{
    AssertSqlSafe, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use tower::ServiceExt;

// ---------------------------------------------------------------- helpers --

/// Fast-but-valid Argon2id PHC hash for tests.
fn fast_hash(password: &str) -> String {
    let params = Params::new(Params::MIN_M_COST, 1, 1, None).unwrap();
    Argon2::from(params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

async fn create_admin(pool: &PgPool, username: &str, password: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO users (username, password_hash, role_id, active)
         SELECT $1, $2, id, true FROM roles WHERE name = 'admin'
         RETURNING id",
    )
    .bind(username)
    .bind(fast_hash(password))
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, body)
}

fn json_request(method: &str, uri: &str, token: Option<&str>, body: &Value) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    builder.body(Body::from(body.to_string())).unwrap()
}

async fn login_token(app: &Router, username: &str, password: &str) -> String {
    let body = json!({ "username": username, "password": password });
    let (status, body) = send(app, json_request("POST", "/auth/login", None, &body)).await;
    assert_eq!(status, StatusCode::OK, "login failed: {body}");
    body["token"].as_str().unwrap().to_string()
}

/// A small chart: `1100` cash, `1200` customers, `2100` VAT, `3100` capital,
/// `4100` sales, `5100` rent (each under its group account).
async fn seed_standard_chart(pool: &PgPool) {
    for (code, name, kind, parent, postable) in [
        ("1000", "الأصول", "asset", None, false),
        ("1100", "الصندوق", "asset", Some("1000"), true),
        ("1200", "العملاء", "asset", Some("1000"), true),
        ("2000", "الخصوم", "liability", None, false),
        (
            "2100",
            "ضريبة القيمة المضافة",
            "liability",
            Some("2000"),
            true,
        ),
        ("3000", "حقوق الملكية", "equity", None, false),
        ("3100", "رأس المال", "equity", Some("3000"), true),
        ("4000", "الإيرادات", "revenue", None, false),
        ("4100", "المبيعات", "revenue", Some("4000"), true),
        ("5000", "المصروفات", "expense", None, false),
        ("5100", "الإيجار", "expense", Some("5000"), true),
    ] {
        sqlx::query(
            "INSERT INTO accounts (code, name_ar, kind, parent_id, is_postable)
             VALUES ($1, $2, $3, (SELECT id FROM accounts WHERE code = $4), $5)",
        )
        .bind(code)
        .bind(name)
        .bind(kind)
        .bind(parent)
        .bind(postable)
        .execute(pool)
        .await
        .unwrap();
    }
}

/// Posts one journal entry on the default branch and returns its id.
async fn post_entry(app: &Router, token: &str, date: &str, memo: &str, lines: Value) -> i64 {
    let body = json!({ "date": date, "branch_id": null, "memo": memo, "lines": lines });
    let (status, response) = send(app, json_request("POST", "/journal", Some(token), &body)).await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    response["id"].as_i64().unwrap()
}

/// Posts a receipt voucher (cash 1100 against customers 1200); returns
/// `(entry id, voucher number)`.
async fn post_receipt(app: &Router, token: &str, date: &str, amount: &str) -> (i64, i64) {
    let body = json!({
        "date": date,
        "memo": "سند قبض",
        "cash_account": "1100",
        "counter_account": "1200",
        "amount": amount,
    });
    let (status, response) = send(
        app,
        json_request("POST", "/vouchers/receipt", Some(token), &body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    (
        response["id"].as_i64().unwrap(),
        response["voucher_no"].as_i64().unwrap(),
    )
}

/// Capital, a credit sale, rent, and a reversal of the rent.
async fn post_seed_entries(app: &Router, token: &str) {
    post_entry(
        app,
        token,
        "2026-01-01",
        "رأس المال",
        json!([
            { "account": "1100", "debit": "50000.00" },
            { "account": "3100", "credit": "50000.00" },
        ]),
    )
    .await;
    post_entry(
        app,
        token,
        "2026-02-10",
        "فاتورة بيع آجلة",
        json!([
            { "account": "1200", "debit": "1150.00" },
            { "account": "4100", "credit": "1000.00" },
            { "account": "2100", "credit": "150.00" },
        ]),
    )
    .await;
    let rent = post_entry(
        app,
        token,
        "2026-03-05",
        "إيجار",
        json!([
            { "account": "5100", "debit": "300.00" },
            { "account": "1100", "credit": "300.00" },
        ]),
    )
    .await;
    let body = json!({ "date": "2026-03-06", "memo": "عكس الإيجار" });
    let (status, response) = send(
        app,
        json_request(
            "POST",
            &format!("/journal/{rent}/reverse"),
            Some(token),
            &body,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    post_receipt(app, token, "2026-03-10", "500.00").await;
}

/// What the background writer did.
struct Written {
    entries: usize,
    vouchers: usize,
}

/// Halalas as the API's decimal text.
fn money(halalas: i64) -> String {
    format!("{}.{:02}", halalas / 100, halalas % 100)
}

/// Posts balanced entries (every third one with three lines) and, between
/// them, receipt vouchers, until `stop` is set. `posted` counts the requests
/// that succeeded so far.
async fn write_until_stopped(
    app: Router,
    token: String,
    stop: Arc<AtomicBool>,
    posted: Arc<AtomicUsize>,
) -> Result<Written, String> {
    let mut written = Written {
        entries: 0,
        vouchers: 0,
    };
    let mut i = 0i64;
    while !stop.load(Ordering::SeqCst) {
        i += 1;
        let halalas = 100 + (i % 97) * 100 + i % 100;
        let (uri, body) = if i % 2 == 0 {
            let body = json!({
                "date": "2026-04-15",
                "memo": "سند قبض أثناء النسخ",
                "cash_account": "1100",
                "counter_account": "1200",
                "amount": money(halalas),
            });
            ("/vouchers/receipt", body)
        } else if i % 3 == 0 {
            let vat = halalas / 10;
            let body = json!({
                "date": "2026-04-15", "branch_id": null, "memo": "بيع بثلاثة أسطر",
                "lines": [
                    { "account": "1200", "debit": money(halalas) },
                    { "account": "4100", "credit": money(halalas - vat) },
                    { "account": "2100", "credit": money(vat) },
                ],
            });
            ("/journal", body)
        } else {
            let body = json!({
                "date": "2026-04-15", "branch_id": null, "memo": "قيد أثناء النسخ",
                "lines": [
                    { "account": "1100", "debit": money(halalas) },
                    { "account": "4100", "credit": money(halalas) },
                ],
            });
            ("/journal", body)
        };
        let (status, response) = send(&app, json_request("POST", uri, Some(&token), &body)).await;
        if status != StatusCode::CREATED {
            return Err(format!("{uri} answered {status}: {response}"));
        }
        if uri == "/vouchers/receipt" {
            written.vouchers += 1;
        } else {
            written.entries += 1;
        }
        posted.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    Ok(written)
}

/// Every journal entry with its lines as one JSON value, by entry id.
const ENTRIES_SQL: &str = r#"
    SELECT e.id,
           jsonb_build_object(
               'entry', to_jsonb(e),
               'lines', COALESCE(
                   (SELECT jsonb_agg(to_jsonb(l) ORDER BY l.line_no)
                    FROM journal_lines l WHERE l.entry_id = e.id),
                   '[]'::jsonb))
    FROM journal_entries e
    ORDER BY e.id"#;

async fn entries_with_lines(pool: &PgPool) -> Vec<(i64, Value)> {
    sqlx::query_as(ENTRIES_SQL).fetch_all(pool).await.unwrap()
}

async fn scalar(pool: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

/// `(account code, debit, credit)` sums per account over the entries in `ids`
/// (`None`: all entries).
async fn account_sums(pool: &PgPool, ids: Option<&[i64]>) -> Vec<(String, i64, i64)> {
    sqlx::query_as(
        "SELECT a.code, SUM(l.debit_halalas)::bigint, SUM(l.credit_halalas)::bigint
         FROM journal_lines l JOIN accounts a ON a.id = l.account_id
         WHERE $1::bigint[] IS NULL OR l.entry_id = ANY($1)
         GROUP BY a.code ORDER BY a.code",
    )
    .bind(ids)
    .fetch_all(pool)
    .await
    .unwrap()
}

// ------------------------------------------------------------------- test --

#[sqlx::test(migrations = "../../migrations")]
async fn a_backup_taken_during_writes_restores_into_a_working_database(pool: PgPool) {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let live_db: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&pool)
        .await
        .unwrap();
    // Postgres cuts names at 63 bytes and sqlx's test database names are about
    // that long, so a suffix would turn into the live name itself.
    let restored_db = format!("restored_{}", &live_db[live_db.len() - 20..]);

    // Live system: users, chart, entries, a voucher.
    let app = router(AppState { pool: pool.clone() });
    create_admin(&pool, "admin1", "s3cret-pass").await;
    let token = login_token(&app, "admin1", "s3cret-pass").await;
    seed_standard_chart(&pool).await;
    post_seed_entries(&app, &token).await;

    // Backup configuration: a key pair, a backup directory and an off-machine
    // directory (the restore below uses the off-machine copy).
    let root = tempfile::tempdir().unwrap();
    let (identity, recipient) = generate_identity();
    let offsite_dir = root.path().join("offsite");
    std::fs::create_dir(&offsite_dir).unwrap();
    let cfg = BackupConfig {
        dir: root.path().join("backups"),
        recipient,
        conn: PgConn::from_url(&url).unwrap().with_database(&live_db),
        pg: PgTools::default(),
        offsite: Some(Offsite::Dir(offsite_dir.clone())),
        retention: Retention::default(),
        dump_timeout: Duration::from_secs(120),
    };

    // A writer keeps posting while the backup runs.
    let stop = Arc::new(AtomicBool::new(false));
    let posted = Arc::new(AtomicUsize::new(0));
    let writer = tokio::spawn(write_until_stopped(
        app.clone(),
        token.clone(),
        Arc::clone(&stop),
        Arc::clone(&posted),
    ));
    for _ in 0..500 {
        if posted.load(Ordering::SeqCst) >= 10 || writer.is_finished() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        posted.load(Ordering::SeqCst) >= 10,
        "the writer did not get going"
    );

    let n0 = scalar(&pool, "SELECT count(*) FROM journal_entries").await;
    let stamp: String =
        sqlx::query_scalar(r#"SELECT to_char(now() AT TIME ZONE 'UTC', 'YYYYMMDD"T"HH24MISS"Z"')"#)
            .fetch_one(&pool)
            .await
            .unwrap();
    let report = run_backup(&cfg, &stamp).await;
    stop.store(true, Ordering::SeqCst);
    let written = writer.await.unwrap().expect("the writer failed");
    let report = report.expect("the backup failed");
    assert_eq!(
        report.offsite,
        erp_backup::OffsiteStatus::Uploaded,
        "{report:?}"
    );
    assert!(
        written.entries > 0 && written.vouchers > 0,
        "the writer posted nothing"
    );

    // The off-machine copy is the one a disaster recovery would use.
    let archive = offsite_dir.join(&report.file_name);
    let manifest = offsite_dir.join(report.file_name.replace(".dump.age", ".manifest.json"));
    assert_eq!(
        sha256_file(&archive).unwrap(),
        report.sha256,
        "the off-machine copy differs from the local archive"
    );
    let scratch = root.path().join("scratch");
    let verified = verify_archive(&archive, Some(&manifest), &identity, &cfg.pg, &scratch)
        .await
        .expect("verify");
    assert!(verified.sha256_checked && verified.toc_entries > 0);

    // Restore into a new empty database.
    sqlx::query(AssertSqlSafe(format!(
        r#"DROP DATABASE IF EXISTS "{restored_db}""#
    )))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(AssertSqlSafe(format!(r#"CREATE DATABASE "{restored_db}""#)))
        .execute(&pool)
        .await
        .unwrap();
    let target = cfg.conn.with_database(&restored_db);
    restore_archive(
        &archive,
        Some(&manifest),
        &identity,
        &target,
        &cfg.pg,
        &scratch,
        Duration::from_secs(120),
    )
    .await
    .expect("restore");
    assert_eq!(
        std::fs::read_dir(&scratch).unwrap().count(),
        0,
        "the decrypted dump was left in the work directory"
    );

    // A second restore into the now non-empty database is refused.
    let again = restore_archive(
        &archive,
        Some(&manifest),
        &identity,
        &target,
        &cfg.pg,
        &scratch,
        Duration::from_secs(120),
    )
    .await;
    assert!(
        matches!(again, Err(BackupError::TargetNotEmpty)),
        "{again:?}"
    );

    let restored_options = url
        .parse::<PgConnectOptions>()
        .unwrap()
        .database(&restored_db);
    let restored = PgPoolOptions::new()
        .max_connections(4)
        .connect_with(restored_options)
        .await
        .unwrap();

    // The ledger is consistent: two or more lines per entry, debit = credit.
    assert_eq!(
        scalar(
            &restored,
            "SELECT count(*) FROM journal_entries e
             WHERE (SELECT count(*) FROM journal_lines l WHERE l.entry_id = e.id) < 2"
        )
        .await,
        0,
        "an entry has fewer than two lines"
    );
    assert_eq!(
        scalar(
            &restored,
            "SELECT count(*) FROM (
                 SELECT entry_id FROM journal_lines GROUP BY entry_id
                 HAVING SUM(debit_halalas) <> SUM(credit_halalas)) unbalanced"
        )
        .await,
        0,
        "an entry is not balanced"
    );
    assert_eq!(
        scalar(
            &restored,
            "SELECT count(*) FROM journal_lines l
             WHERE NOT EXISTS (SELECT 1 FROM journal_entries e WHERE e.id = l.entry_id)"
        )
        .await,
        0,
        "a line has no entry"
    );
    let (debit, credit): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(debit_halalas), 0)::bigint, COALESCE(SUM(credit_halalas), 0)::bigint
         FROM journal_lines",
    )
    .fetch_one(&restored)
    .await
    .unwrap();
    assert_eq!(debit, credit);

    // Nothing the backup could have seen is missing, and nothing differs.
    let live_entries = entries_with_lines(&pool).await;
    let restored_entries = entries_with_lines(&restored).await;
    let n_restored = restored_entries.len() as i64;
    assert!(
        n_restored >= n0,
        "restored {n_restored} entries, {n0} existed before the backup began"
    );
    assert!(n_restored <= live_entries.len() as i64);
    for (id, value) in &restored_entries {
        let live = live_entries
            .iter()
            .find(|(live_id, _)| live_id == id)
            .unwrap_or_else(|| panic!("restored entry {id} does not exist in the live database"));
        assert_eq!(&live.1, value, "entry {id} differs from the live one");
    }
    let restored_ids: Vec<i64> = restored_entries.iter().map(|(id, _)| *id).collect();
    assert_eq!(
        account_sums(&pool, Some(&restored_ids)).await,
        account_sums(&restored, None).await,
        "per-account sums differ"
    );

    // Voucher numbering is gap-free and consistent with the restored entries.
    let last_receipt = scalar(
        &restored,
        "SELECT last_no FROM voucher_sequences WHERE kind = 'receipt'",
    )
    .await;
    assert_eq!(
        last_receipt,
        scalar(
            &restored,
            "SELECT count(*) FROM journal_entries WHERE source_type = 'receipt_voucher'"
        )
        .await,
        "the receipt counter does not match the restored receipt entries"
    );
    let max_entry = scalar(&restored, "SELECT max(id) FROM journal_entries").await;

    // Users, roles and the audit log came back, and the audit log is still
    // append-only.
    assert_eq!(
        scalar(&restored, "SELECT count(*) FROM users").await,
        scalar(&pool, "SELECT count(*) FROM users").await
    );
    assert!(scalar(&restored, "SELECT count(*) FROM audit_log").await > 0);
    let tamper = sqlx::query("UPDATE audit_log SET action = 'tampered'")
        .execute(&restored)
        .await
        .expect_err("the audit log must reject updates after a restore");
    assert!(
        tamper.to_string().contains("append-only"),
        "unexpected error: {tamper}"
    );
    let tamper = sqlx::query("DELETE FROM journal_lines")
        .execute(&restored)
        .await
        .expect_err("journal lines must reject deletes after a restore");
    assert!(
        tamper.to_string().contains("append-only") || tamper.to_string().contains("not allowed"),
        "unexpected error: {tamper}"
    );

    // A server over the restored database works: the restored user logs in,
    // new entries and vouchers are accepted, and their numbers continue.
    let restored_app = router(AppState {
        pool: restored.clone(),
    });
    let restored_token = login_token(&restored_app, "admin1", "s3cret-pass").await;
    let new_entry = post_entry(
        &restored_app,
        &restored_token,
        "2026-05-01",
        "قيد بعد الاستعادة",
        json!([
            { "account": "1100", "debit": "10.00" },
            { "account": "4100", "credit": "10.00" },
        ]),
    )
    .await;
    assert!(
        new_entry > max_entry,
        "new entry id {new_entry} does not continue after {max_entry}"
    );
    let (voucher_entry, voucher_no) =
        post_receipt(&restored_app, &restored_token, "2026-05-01", "20.00").await;
    assert_eq!(voucher_no, last_receipt + 1);
    assert!(voucher_entry > new_entry);

    eprintln!(
        "restore test: live {} entries, restored {n_restored} (n0 {n0}), writer posted {} entries and {} vouchers, archive {} bytes",
        live_entries.len(),
        written.entries,
        written.vouchers,
        report.size_bytes
    );

    restored.close().await;
    sqlx::query(AssertSqlSafe(format!(
        r#"DROP DATABASE IF EXISTS "{restored_db}" WITH (FORCE)"#
    )))
    .execute(&pool)
    .await
    .unwrap();
}
