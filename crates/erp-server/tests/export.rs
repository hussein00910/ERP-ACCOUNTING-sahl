//! HTTP-level tests of the PDF/Excel export of the trial balance, the
//! account statement, the general ledger, the income statement and the
//! balance sheet. Figures read back from the workbook are compared in
//! halalas with the JSON report of the same request.

use std::io::Cursor;

use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, Request, StatusCode, header},
};
use calamine::{Data, Range, Reader, Xlsx, open_workbook_from_rs};
use erp_core::Money;
use erp_server::{AppState, router};
use serde_json::{Value, json};
use sqlx::PgPool;

mod common;
use common::{
    count_audit, create_user, login_token, post_entry, post_standard_entries, seed_standard_chart,
    send, send_raw,
};

const XLSX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";

struct Setup {
    app: axum::Router,
    /// Token of `huda`, an accountant (reads and exports reports).
    token: String,
    huda: i64,
}

async fn setup(pool: &PgPool) -> Setup {
    seed_standard_chart(pool).await;
    let huda = create_user(pool, "huda", "h-pass-123", "accountant", true).await;
    let app = router(AppState { pool: pool.clone() });
    let token = login_token(&app, "huda", "h-pass-123").await;
    Setup { app, token, huda }
}

fn get_request(uri: &str, token: &str) -> Request<Body> {
    Request::get(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

async fn get_json(s: &Setup, uri: &str) -> (StatusCode, Value) {
    send(&s.app, get_request(uri, &s.token)).await
}

async fn get_raw(s: &Setup, uri: &str) -> (StatusCode, HeaderMap, Bytes) {
    send_raw(&s.app, get_request(uri, &s.token)).await
}

fn header_str(headers: &HeaderMap, name: header::HeaderName) -> &str {
    headers
        .get(&name)
        .unwrap_or_else(|| panic!("missing {name}"))
        .to_str()
        .unwrap()
}

/// A successful download: 200 with the content type, file name and no-store.
fn assert_download(status: StatusCode, headers: &HeaderMap, content_type: &str, filename: &str) {
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header_str(headers, header::CONTENT_TYPE), content_type);
    assert_eq!(
        header_str(headers, header::CONTENT_DISPOSITION),
        format!("attachment; filename=\"{filename}\"")
    );
    assert_eq!(header_str(headers, header::CACHE_CONTROL), "no-store");
}

/// The only worksheet of an `.xlsx` file.
fn sheet(bytes: &Bytes) -> Range<Data> {
    let mut book: Xlsx<_> =
        open_workbook_from_rs(Cursor::new(bytes.to_vec())).expect("workbook opens");
    let name = book.sheet_names()[0].clone();
    book.worksheet_range(&name).expect("sheet loads")
}

fn at(range: &Range<Data>, row: u32, col: u32) -> Data {
    range.get_value((row, col)).cloned().unwrap_or(Data::Empty)
}

fn text(range: &Range<Data>, row: u32, col: u32) -> String {
    match at(range, row, col) {
        Data::String(s) => s,
        other => panic!("({row}, {col}) is not text: {other:?}"),
    }
}

/// A money cell in halalas (number cells hold riyals with two decimals).
fn halalas(range: &Range<Data>, row: u32, col: u32) -> i64 {
    match at(range, row, col) {
        Data::Float(f) => (f * 100.0).round() as i64,
        Data::Int(i) => i * 100,
        other => panic!("({row}, {col}) is not money: {other:?}"),
    }
}

/// A JSON money string in halalas.
fn json_halalas(value: &Value) -> i64 {
    Money::parse(value.as_str().unwrap()).unwrap().halalas()
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The Excel serial number of a `YYYY-MM-DD` date.
fn excel_serial(date: &str) -> f64 {
    let part = |r: std::ops::Range<usize>| date[r].parse::<i64>().unwrap();
    let days = days_from_civil(part(0..4), part(5..7), part(8..10));
    (days - days_from_civil(1899, 12, 30)) as f64
}

fn date_serial(range: &Range<Data>, row: u32, col: u32) -> f64 {
    match at(range, row, col) {
        Data::DateTime(dt) => dt.as_f64(),
        other => panic!("({row}, {col}) is not a date: {other:?}"),
    }
}

/// Creates the `reader` role (only `reports.read`) and a user in it.
async fn reader(pool: &PgPool, app: &axum::Router) -> (i64, String) {
    sqlx::query("INSERT INTO roles (name) VALUES ('reader')")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO role_permissions (role_id, permission)
         SELECT id, 'reports.read' FROM roles WHERE name = 'reader'",
    )
    .execute(pool)
    .await
    .unwrap();
    let id = create_user(pool, "rami", "r-pass-123", "reader", true).await;
    let token = login_token(app, "rami", "r-pass-123").await;
    (id, token)
}

/// `(user_id, details)` of every audit row with `action`, oldest first.
async fn audit_rows(pool: &PgPool, action: &str) -> Vec<(Option<i64>, Value)> {
    sqlx::query_as("SELECT user_id, details FROM audit_log WHERE action = $1 ORDER BY id")
        .bind(action)
        .fetch_all(pool)
        .await
        .unwrap()
}

// ---------------------------------------------------------------- trial balance

#[sqlx::test(migrations = "../../migrations")]
async fn trial_balance_json_format_equals_the_default_body(pool: PgPool) {
    let s = setup(&pool).await;
    post_standard_entries(&s.app, &s.token).await;

    let (status, plain) = get_json(&s, "/reports/trial-balance?as_of=2026-03-31").await;
    assert_eq!(status, StatusCode::OK, "{plain}");
    for uri in [
        "/reports/trial-balance?as_of=2026-03-31&format=json",
        "/reports/trial-balance?as_of=2026-03-31&format=json&lang=en",
        "/reports/trial-balance?as_of=2026-03-31&lang=ar",
    ] {
        let (status, body) = get_json(&s, uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        assert_eq!(body, plain, "{uri}");
    }
    assert_eq!(count_audit(&pool, "report.export").await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn trial_balance_pdf_download(pool: PgPool) {
    let s = setup(&pool).await;
    post_standard_entries(&s.app, &s.token).await;

    let (status, headers, body) = get_raw(&s, "/reports/trial-balance?format=pdf").await;
    assert_download(status, &headers, "application/pdf", "trial-balance-all.pdf");
    assert!(body.starts_with(b"%PDF-"));

    let (status, headers, body) = get_raw(
        &s,
        "/reports/trial-balance?format=pdf&as_of=2026-03-31&lang=en",
    )
    .await;
    assert_download(
        status,
        &headers,
        "application/pdf",
        "trial-balance-2026-03-31.pdf",
    );
    assert!(body.starts_with(b"%PDF-"));
}

#[sqlx::test(migrations = "../../migrations")]
async fn trial_balance_xlsx_figures_equal_the_json(pool: PgPool) {
    let s = setup(&pool).await;
    post_standard_entries(&s.app, &s.token).await;

    let (_, json_body) = get_json(&s, "/reports/trial-balance").await;
    let (status, headers, bytes) = get_raw(&s, "/reports/trial-balance?format=xlsx").await;
    assert_download(status, &headers, XLSX, "trial-balance-all.xlsx");
    let range = sheet(&bytes);

    // Title, three meta lines, a blank row, the header row, then the data.
    assert_eq!(text(&range, 0, 0), "ميزان المراجعة");
    assert_eq!(text(&range, 1, 0), "حتى تاريخ");
    assert_eq!(text(&range, 1, 1), "كل التواريخ");
    assert_eq!(text(&range, 2, 0), "الفرع");
    assert_eq!(text(&range, 2, 1), "جميع الفروع");
    assert_eq!(text(&range, 3, 0), "الحالة");
    assert_eq!(text(&range, 3, 1), "متوازن");
    assert_eq!(text(&range, 5, 2), "مدين");
    assert_eq!(text(&range, 5, 3), "دائن");

    let rows = json_body["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 6);
    let first = 6;
    for (i, row) in rows.iter().enumerate() {
        let r = first + i as u32;
        assert_eq!(text(&range, r, 0), row["code"].as_str().unwrap());
        assert_eq!(text(&range, r, 1), row["name_ar"].as_str().unwrap());
        assert_eq!(halalas(&range, r, 2), json_halalas(&row["debit"]), "{row}");
        assert_eq!(halalas(&range, r, 3), json_halalas(&row["credit"]), "{row}");
    }
    let total = first + rows.len() as u32;
    assert_eq!(text(&range, total, 1), "الإجمالي");
    assert_eq!(
        halalas(&range, total, 2),
        json_halalas(&json_body["total_debit"])
    );
    assert_eq!(
        halalas(&range, total, 3),
        json_halalas(&json_body["total_credit"])
    );
    assert_eq!(halalas(&range, total, 2), 5_115_000);
    // Nothing after the total row.
    assert_eq!(at(&range, total + 1, 1), Data::Empty);
}

#[sqlx::test(migrations = "../../migrations")]
async fn trial_balance_titles_follow_lang(pool: PgPool) {
    let s = setup(&pool).await;
    post_standard_entries(&s.app, &s.token).await;

    let (_, _, en) = get_raw(&s, "/reports/trial-balance?format=xlsx&lang=en&branch_id=1").await;
    let en = sheet(&en);
    assert_eq!(text(&en, 0, 0), "Trial Balance");
    assert_eq!(text(&en, 1, 0), "As of");
    assert_eq!(text(&en, 1, 1), "All dates");
    assert_eq!(text(&en, 2, 0), "Branch");
    assert_eq!(text(&en, 2, 1), "01 — Main branch");
    assert_eq!(text(&en, 3, 1), "Balanced");
    assert_eq!(text(&en, 12, 1), "Total");

    let (_, _, ar) = get_raw(
        &s,
        "/reports/trial-balance?format=xlsx&lang=ar&branch_id=1&as_of=2026-03-31",
    )
    .await;
    let ar = sheet(&ar);
    assert_eq!(text(&ar, 0, 0), "ميزان المراجعة");
    assert_eq!(text(&ar, 1, 1), "2026-03-31");
    assert_eq!(text(&ar, 2, 1), "01 — الفرع الرئيسي");
}

#[sqlx::test(migrations = "../../migrations")]
async fn branch_without_english_name_uses_the_arabic_one(pool: PgPool) {
    let s = setup(&pool).await;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO branches (code, name_ar) VALUES ('02', 'فرع جدة') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let (status, _, bytes) = get_raw(
        &s,
        &format!("/reports/trial-balance?format=xlsx&lang=en&branch_id={id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text(&sheet(&bytes), 2, 1), "02 — فرع جدة");
}

#[sqlx::test(migrations = "../../migrations")]
async fn empty_books_give_valid_files(pool: PgPool) {
    let s = setup(&pool).await;

    let (status, headers, pdf) = get_raw(&s, "/reports/trial-balance?format=pdf").await;
    assert_download(status, &headers, "application/pdf", "trial-balance-all.pdf");
    assert!(pdf.starts_with(b"%PDF-"));

    let (status, headers, bytes) = get_raw(&s, "/reports/trial-balance?format=xlsx&lang=en").await;
    assert_download(status, &headers, XLSX, "trial-balance-all.xlsx");
    let range = sheet(&bytes);
    assert_eq!(text(&range, 6, 1), "No data");
    assert_eq!(text(&range, 7, 1), "Total");
    assert_eq!(halalas(&range, 7, 2), 0);
    assert_eq!(halalas(&range, 7, 3), 0);

    let uri = "/reports/account-statement?account=1100&from=2026-01-01&to=2026-03-31";
    let (status, headers, pdf) = get_raw(&s, &format!("{uri}&format=pdf")).await;
    assert_download(
        status,
        &headers,
        "application/pdf",
        "account-statement-1100-2026-01-01_2026-03-31.pdf",
    );
    assert!(pdf.starts_with(b"%PDF-"));
    let (status, _, bytes) = get_raw(&s, &format!("{uri}&format=xlsx")).await;
    assert_eq!(status, StatusCode::OK);
    let range = sheet(&bytes);
    // Opening row then the totals row.
    assert_eq!(text(&range, 7, 2), "رصيد افتتاحي");
    assert_eq!(halalas(&range, 7, 5), 0);
    assert_eq!(text(&range, 8, 2), "الإجمالي والرصيد الختامي");
    assert_eq!(halalas(&range, 8, 5), 0);
}

// ------------------------------------------------------------ account statement

#[sqlx::test(migrations = "../../migrations")]
async fn statement_xlsx_rows_equal_the_json_rows(pool: PgPool) {
    let s = setup(&pool).await;
    post_standard_entries(&s.app, &s.token).await;

    let uri = "/reports/account-statement?account=1100&from=2026-01-01&to=2026-03-31";
    let (_, json_body) = get_json(&s, uri).await;
    let (status, headers, bytes) = get_raw(&s, &format!("{uri}&format=xlsx")).await;
    assert_download(
        status,
        &headers,
        XLSX,
        "account-statement-1100-2026-01-01_2026-03-31.xlsx",
    );
    let range = sheet(&bytes);

    assert_eq!(text(&range, 0, 0), "كشف حساب");
    assert_eq!(text(&range, 1, 1), "1100 — الصندوق");
    assert_eq!(text(&range, 2, 1), "2026-01-01");
    assert_eq!(text(&range, 3, 1), "2026-03-31");
    assert_eq!(text(&range, 4, 1), "جميع الفروع");
    assert_eq!(text(&range, 6, 1), "القيد");
    assert_eq!(text(&range, 6, 2), "البيان");
    assert_eq!(text(&range, 6, 5), "الرصيد");

    // Opening row.
    assert_eq!(text(&range, 7, 2), "رصيد افتتاحي");
    assert_eq!(
        halalas(&range, 7, 5),
        json_halalas(&json_body["opening_balance"])
    );

    let rows = json_body["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for (i, row) in rows.iter().enumerate() {
        let r = 8 + i as u32;
        assert_eq!(
            date_serial(&range, r, 0),
            excel_serial(row["date"].as_str().unwrap())
        );
        assert_eq!(
            text(&range, r, 1),
            row["entry_id"].as_i64().unwrap().to_string()
        );
        assert_eq!(text(&range, r, 2), row["memo"].as_str().unwrap());
        assert_eq!(halalas(&range, r, 3), json_halalas(&row["debit"]));
        assert_eq!(halalas(&range, r, 4), json_halalas(&row["credit"]));
        assert_eq!(halalas(&range, r, 5), json_halalas(&row["running_balance"]));
    }
    let total = 8 + rows.len() as u32;
    assert_eq!(text(&range, total, 2), "الإجمالي والرصيد الختامي");
    assert_eq!(
        halalas(&range, total, 3),
        json_halalas(&json_body["total_debit"])
    );
    assert_eq!(
        halalas(&range, total, 4),
        json_halalas(&json_body["total_credit"])
    );
    assert_eq!(
        halalas(&range, total, 5),
        json_halalas(&json_body["closing_balance"])
    );
    assert_eq!(halalas(&range, total, 5), 4_970_000);
}

#[sqlx::test(migrations = "../../migrations")]
async fn statement_opening_balance_and_english_labels(pool: PgPool) {
    let s = setup(&pool).await;
    post_standard_entries(&s.app, &s.token).await;

    let uri = "/reports/account-statement?account=1100&from=2026-02-01&to=2026-03-31";
    let (_, json_body) = get_json(&s, uri).await;
    let (status, _, bytes) = get_raw(&s, &format!("{uri}&format=xlsx&lang=en")).await;
    assert_eq!(status, StatusCode::OK);
    let range = sheet(&bytes);
    assert_eq!(text(&range, 0, 0), "Account Statement");
    assert_eq!(text(&range, 4, 1), "All branches");
    assert_eq!(text(&range, 7, 2), "Opening balance");
    assert_eq!(halalas(&range, 7, 5), 5_000_000);
    assert_eq!(
        halalas(&range, 7, 5),
        json_halalas(&json_body["opening_balance"])
    );
    assert_eq!(text(&range, 9, 2), "Totals and closing balance");
    assert_eq!(halalas(&range, 9, 5), 4_970_000);

    let (status, headers, pdf) = get_raw(&s, &format!("{uri}&format=pdf&lang=en")).await;
    assert_download(
        status,
        &headers,
        "application/pdf",
        "account-statement-1100-2026-02-01_2026-03-31.pdf",
    );
    assert!(pdf.starts_with(b"%PDF-"));
}

#[sqlx::test(migrations = "../../migrations")]
async fn statement_memo_bidi_override_is_removed(pool: PgPool) {
    let s = setup(&pool).await;
    post_entry(
        &s.app,
        &s.token,
        "2026-01-05",
        "دفعة \u{202E}1234 نقدًا",
        json!([
            { "account": "1100", "debit": "10.00" },
            { "account": "3100", "credit": "10.00" },
        ]),
    )
    .await;

    let uri = "/reports/account-statement?account=1100&from=2026-01-01&to=2026-01-31";
    let (status, _, pdf) = get_raw(&s, &format!("{uri}&format=pdf")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(pdf.starts_with(b"%PDF-"));
    let (status, _, bytes) = get_raw(&s, &format!("{uri}&format=xlsx")).await;
    assert_eq!(status, StatusCode::OK);
    let memo = text(&sheet(&bytes), 8, 2);
    assert!(!memo.contains('\u{202E}'), "{memo:?}");
    assert_eq!(memo, "دفعة 1234 نقدًا");
}

#[sqlx::test(migrations = "../../migrations")]
async fn file_stem_replaces_unsafe_characters(pool: PgPool) {
    let s = setup(&pool).await;
    sqlx::query(
        "INSERT INTO accounts (code, name_ar, kind, parent_id, is_postable)
         VALUES ($1, 'حساب تجريبي', 'asset', (SELECT id FROM accounts WHERE code = '1000'), TRUE)",
    )
    .bind("ح 1\"x")
    .execute(&pool)
    .await
    .unwrap();

    // `ح 1"x` percent-encoded.
    let uri = "/reports/account-statement?account=%D8%AD%201%22x&from=2026-01-01&to=2026-03-31";
    let (status, headers, _) = get_raw(&s, &format!("{uri}&format=xlsx")).await;
    assert_download(
        status,
        &headers,
        XLSX,
        "account-statement-__1_x-2026-01-01_2026-03-31.xlsx",
    );
}

// ------------------------------------------------------------ validation order

#[sqlx::test(migrations = "../../migrations")]
async fn unknown_format_or_lang_is_422(pool: PgPool) {
    let s = setup(&pool).await;
    for (uri, code) in [
        ("/reports/trial-balance?format=docx", "invalid_format"),
        ("/reports/trial-balance?format=PDF", "invalid_format"),
        ("/reports/trial-balance?format=", "invalid_format"),
        ("/reports/trial-balance?lang=fr", "invalid_lang"),
        ("/reports/trial-balance?format=pdf&lang=", "invalid_lang"),
        ("/reports/trial-balance?format=json&lang=fr", "invalid_lang"),
        (
            "/reports/account-statement?account=1100&from=2026-01-01&to=2026-03-31&format=docx",
            "invalid_format",
        ),
        (
            "/reports/account-statement?account=1100&from=2026-01-01&to=2026-03-31&lang=fr",
            "invalid_lang",
        ),
        // The format is checked before the report's own parameters.
        (
            "/reports/trial-balance?as_of=bad&format=docx",
            "invalid_format",
        ),
        ("/reports/account-statement?format=xml", "invalid_format"),
    ] {
        let (status, body) = get_json(&s, uri).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{uri}: {body}");
        assert_eq!(body["code"], code, "{uri}");
        assert!(!body["message_ar"].as_str().unwrap().is_empty());
    }
    assert_eq!(count_audit(&pool, "report.export").await, 0);
    assert_eq!(count_audit(&pool, "auth.forbidden").await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn without_reports_read_any_format_is_403(pool: PgPool) {
    let s = setup(&pool).await;
    sqlx::query("INSERT INTO roles (name) VALUES ('clerk')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO role_permissions (role_id, permission)
         SELECT id, 'journal.post' FROM roles WHERE name = 'clerk'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let clerk = create_user(&pool, "omar", "o-pass-123", "clerk", true).await;
    let token = login_token(&s.app, "omar", "o-pass-123").await;

    let uris = [
        "/reports/trial-balance?format=bad",
        "/reports/trial-balance?format=pdf",
        "/reports/account-statement?format=bad&lang=xx",
    ];
    for uri in uris {
        let (status, body) = send(&s.app, get_request(uri, &token)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
    }
    let denied = audit_rows(&pool, "auth.forbidden").await;
    assert_eq!(denied.len(), uris.len());
    for (user, details) in denied {
        assert_eq!(user, Some(clerk));
        assert_eq!(details, json!({ "permission": "reports.read" }));
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn reader_without_reports_export_gets_403_for_files_only(pool: PgPool) {
    let s = setup(&pool).await;
    post_standard_entries(&s.app, &s.token).await;
    let (reader_id, token) = reader(&pool, &s.app).await;

    // Files are refused before the report's own validation runs (an unknown
    // branch or a bad date is still a 403, so nothing is read).
    let uris = [
        "/reports/trial-balance?format=pdf",
        "/reports/trial-balance?format=xlsx&lang=en",
        "/reports/trial-balance?format=pdf&branch_id=999",
        "/reports/trial-balance?format=pdf&as_of=bad",
        "/reports/account-statement?account=1100&from=2026-01-01&to=2026-03-31&format=xlsx",
        "/reports/account-statement?format=pdf",
    ];
    for uri in uris {
        let (status, body) = send(&s.app, get_request(uri, &token)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
        assert_eq!(body["code"], "forbidden");
    }
    let denied = audit_rows(&pool, "auth.forbidden").await;
    assert_eq!(denied.len(), uris.len());
    for (user, details) in denied {
        assert_eq!(user, Some(reader_id));
        assert_eq!(details, json!({ "permission": "reports.export" }));
    }

    // JSON needs only reports.read.
    for uri in [
        "/reports/trial-balance?format=json",
        "/reports/trial-balance",
        "/reports/account-statement?account=1100&from=2026-01-01&to=2026-03-31&format=json",
    ] {
        let (status, body) = send(&s.app, get_request(uri, &token)).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    }
    // A bad format is still a 422, checked before reports.export.
    let (status, body) = send(
        &s.app,
        get_request("/reports/trial-balance?format=docx", &token),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_format");

    assert_eq!(
        count_audit(&pool, "auth.forbidden").await,
        uris.len() as i64
    );
    assert_eq!(count_audit(&pool, "report.export").await, 0);
}

// ------------------------------------------------------------------- auditing

#[sqlx::test(migrations = "../../migrations")]
async fn successful_export_writes_one_audit_row(pool: PgPool) {
    let s = setup(&pool).await;
    post_standard_entries(&s.app, &s.token).await;

    let (status, _, _) = get_raw(
        &s,
        "/reports/trial-balance?format=pdf&lang=en&as_of=2026-03-31&branch_id=1",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = audit_rows(&pool, "report.export").await;
    assert_eq!(
        rows,
        vec![(
            Some(s.huda),
            json!({
                "report": "trial-balance",
                "format": "pdf",
                "lang": "en",
                "filters": { "as_of": "2026-03-31", "branch_id": 1 },
            })
        )]
    );
    let target: (String, Option<i64>) = sqlx::query_as(
        "SELECT target_type, target_id FROM audit_log WHERE action = 'report.export'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(target, ("report".to_string(), None));

    // Absent filters are null; the statement echoes its account code.
    let (status, _, _) = get_raw(&s, "/reports/trial-balance?format=xlsx").await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = get_raw(
        &s,
        "/reports/account-statement?account=%201100%20&from=2026-01-01&to=2026-03-31&format=xlsx",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = audit_rows(&pool, "report.export").await;
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows[1].1,
        json!({
            "report": "trial-balance",
            "format": "xlsx",
            "lang": "ar",
            "filters": { "as_of": null, "branch_id": null },
        })
    );
    assert_eq!(
        rows[2],
        (
            Some(s.huda),
            json!({
                "report": "account-statement",
                "format": "xlsx",
                "lang": "ar",
                "filters": {
                    "account": "1100",
                    "from": "2026-01-01",
                    "to": "2026-03-31",
                    "branch_id": null,
                },
            })
        )
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn json_and_failed_exports_write_no_audit_row(pool: PgPool) {
    let s = setup(&pool).await;
    post_standard_entries(&s.app, &s.token).await;

    let (status, _) = get_json(&s, "/reports/trial-balance?format=json").await;
    assert_eq!(status, StatusCode::OK);
    for (uri, code) in [
        (
            "/reports/trial-balance?format=pdf&branch_id=999",
            "unknown_branch",
        ),
        (
            "/reports/trial-balance?format=xlsx&as_of=2026-02-30",
            "invalid_date",
        ),
        (
            "/reports/account-statement?account=9999&from=2026-01-01&to=2026-03-31&format=pdf",
            "unknown_account",
        ),
        (
            "/reports/account-statement?account=1000&from=2026-01-01&to=2026-03-31&format=xlsx",
            "not_postable",
        ),
        (
            "/reports/account-statement?account=1100&from=2026-03-01&to=2026-01-31&format=pdf",
            "invalid_range",
        ),
    ] {
        let (status, body) = get_json(&s, uri).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{uri}: {body}");
        assert_eq!(body["code"], code, "{uri}");
    }
    assert_eq!(count_audit(&pool, "report.export").await, 0);
}

// ------------------------------------------------- general ledger / financials

const LEDGER_WINDOW: &str = "from=2026-01-01&to=2026-03-31";

/// Rows of a financial section in the workbook (heading, header row, one row
/// per account, the total row, a blank row): checks the heading and every
/// figure against the JSON `{rows, total}` object and returns the first row
/// after the section.
fn financial_section(
    range: &Range<Data>,
    start: u32,
    heading: &str,
    json_section: &Value,
    total_label: &str,
) -> u32 {
    assert_eq!(text(range, start, 0), heading);
    let rows = json_section["rows"].as_array().unwrap();
    let mut r = start + 2;
    for row in rows {
        assert_eq!(text(range, r, 0), row["code"].as_str().unwrap());
        assert_eq!(text(range, r, 1), row["name_ar"].as_str().unwrap());
        assert_eq!(halalas(range, r, 2), json_halalas(&row["amount"]), "{row}");
        r += 1;
    }
    assert_eq!(at(range, r, 0), Data::Empty);
    assert_eq!(text(range, r, 1), total_label);
    assert_eq!(halalas(range, r, 2), json_halalas(&json_section["total"]));
    assert_eq!(at(range, r + 1, 1), Data::Empty);
    r + 2
}

/// Inserts `entries` balanced two-line entries (1100/4100, 1.00 each) dated
/// 2026-02-10 directly (the API would take minutes).
async fn fill(pool: &PgPool, entries: i64) {
    fill_with_memo(pool, entries, None).await;
}

/// [`fill`], every line with `memo`.
async fn fill_with_memo(pool: &PgPool, entries: i64, memo: Option<&str>) {
    sqlx::query(
        "WITH e AS (
             INSERT INTO journal_entries (entry_date, branch_id, created_by)
             SELECT '2026-02-10', 1, (SELECT id FROM users LIMIT 1)
             FROM generate_series(1, $1) RETURNING id)
         INSERT INTO journal_lines
             (entry_id, line_no, account_id, debit_halalas, credit_halalas, memo)
         SELECT e.id, 1, (SELECT id FROM accounts WHERE code = '1100'), 100, 0, $2 FROM e
         UNION ALL
         SELECT e.id, 2, (SELECT id FROM accounts WHERE code = '4100'), 0, 100, $2 FROM e",
    )
    .bind(entries)
    .bind(memo)
    .execute(pool)
    .await
    .unwrap();
}

#[sqlx::test(migrations = "../../migrations")]
async fn ledger_xlsx_has_one_block_per_account_equal_to_the_json(pool: PgPool) {
    let s = setup(&pool).await;
    post_standard_entries(&s.app, &s.token).await;

    let uri = format!("/reports/general-ledger?{LEDGER_WINDOW}");
    let (status, json_body) = get_json(&s, &uri).await;
    assert_eq!(status, StatusCode::OK, "{json_body}");
    let (status, headers, bytes) = get_raw(&s, &format!("{uri}&format=xlsx")).await;
    assert_download(
        status,
        &headers,
        XLSX,
        "general-ledger-2026-01-01_2026-03-31.xlsx",
    );
    let range = sheet(&bytes);

    assert_eq!(text(&range, 0, 0), "الأستاذ العام");
    assert_eq!(text(&range, 1, 0), "من");
    assert_eq!(text(&range, 1, 1), "2026-01-01");
    assert_eq!(text(&range, 2, 0), "إلى");
    assert_eq!(text(&range, 2, 1), "2026-03-31");
    assert_eq!(text(&range, 3, 0), "الفرع");
    assert_eq!(text(&range, 3, 1), "جميع الفروع");
    // No account bounds were given: no "from/to account" lines.
    assert_eq!(at(&range, 4, 0), Data::Empty);

    let accounts = json_body["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 6);
    let mut r = 5;
    for entry in accounts {
        let account = &entry["account"];
        assert_eq!(
            text(&range, r, 0),
            format!(
                "{} — {}",
                account["code"].as_str().unwrap(),
                account["name_ar"].as_str().unwrap()
            )
        );
        // Header row.
        assert_eq!(text(&range, r + 1, 2), "البيان");
        // Opening row.
        assert_eq!(text(&range, r + 2, 2), "رصيد افتتاحي");
        assert_eq!(
            halalas(&range, r + 2, 5),
            json_halalas(&entry["opening_balance"])
        );
        let lines = entry["rows"].as_array().unwrap();
        for (i, line) in lines.iter().enumerate() {
            let lr = r + 3 + i as u32;
            assert_eq!(
                date_serial(&range, lr, 0),
                excel_serial(line["date"].as_str().unwrap())
            );
            assert_eq!(
                text(&range, lr, 1),
                line["entry_id"].as_i64().unwrap().to_string()
            );
            assert_eq!(text(&range, lr, 2), line["memo"].as_str().unwrap());
            assert_eq!(halalas(&range, lr, 3), json_halalas(&line["debit"]));
            assert_eq!(halalas(&range, lr, 4), json_halalas(&line["credit"]));
            assert_eq!(
                halalas(&range, lr, 5),
                json_halalas(&line["running_balance"])
            );
        }
        let total = r + 3 + lines.len() as u32;
        assert_eq!(text(&range, total, 2), "الإجمالي والرصيد الختامي");
        assert_eq!(
            halalas(&range, total, 3),
            json_halalas(&entry["total_debit"])
        );
        assert_eq!(
            halalas(&range, total, 4),
            json_halalas(&entry["total_credit"])
        );
        assert_eq!(
            halalas(&range, total, 5),
            json_halalas(&entry["closing_balance"])
        );
        // A blank row separates the blocks.
        assert_eq!(at(&range, total + 1, 2), Data::Empty);
        r = total + 2;
    }
    // 1100 closes at 49,700.00: a figure that does not come from the JSON.
    assert_eq!(halalas(&range, 10, 5), 4_970_000);
    assert_eq!(at(&range, r, 0), Data::Empty);

    let (status, headers, pdf) = get_raw(&s, &format!("{uri}&format=pdf&lang=en")).await;
    assert_download(
        status,
        &headers,
        "application/pdf",
        "general-ledger-2026-01-01_2026-03-31.pdf",
    );
    assert!(pdf.starts_with(b"%PDF-"));
}

#[sqlx::test(migrations = "../../migrations")]
async fn ledger_export_honours_the_account_range(pool: PgPool) {
    let s = setup(&pool).await;
    post_standard_entries(&s.app, &s.token).await;

    let uri = format!(
        "/reports/general-ledger?{LEDGER_WINDOW}&account_from=1200&account_to=2100&format=xlsx&lang=en"
    );
    let (status, _, bytes) = get_raw(&s, &uri).await;
    assert_eq!(status, StatusCode::OK);
    let range = sheet(&bytes);
    assert_eq!(text(&range, 0, 0), "General Ledger");
    assert_eq!(text(&range, 3, 0), "Branch");
    assert_eq!(text(&range, 4, 0), "From account");
    assert_eq!(text(&range, 4, 1), "1200");
    assert_eq!(text(&range, 5, 0), "To account");
    assert_eq!(text(&range, 5, 1), "2100");
    // Two blocks only: 1200 (opening, one line, total) and 2100.
    assert_eq!(text(&range, 7, 0), "1200 — العملاء");
    assert_eq!(text(&range, 8, 2), "Memo");
    assert_eq!(text(&range, 9, 2), "Opening balance");
    assert_eq!(text(&range, 11, 2), "Totals and closing balance");
    assert_eq!(halalas(&range, 11, 5), 115_000);
    assert_eq!(text(&range, 13, 0), "2100 — ضريبة القيمة المضافة");
    assert_eq!(halalas(&range, 17, 5), 15_000);
    assert_eq!(at(&range, 18, 0), Data::Empty);
    assert_eq!(at(&range, 19, 0), Data::Empty);

    // Arabic labels; only the bound that was given is listed.
    let uri = format!("/reports/general-ledger?{LEDGER_WINDOW}&account_to=1100&format=xlsx");
    let (_, _, bytes) = get_raw(&s, &uri).await;
    let range = sheet(&bytes);
    assert_eq!(text(&range, 4, 0), "إلى حساب");
    assert_eq!(text(&range, 4, 1), "1100");
    assert_eq!(text(&range, 6, 0), "1100 — الصندوق");
}

#[sqlx::test(migrations = "../../migrations")]
async fn ledger_without_accounts_is_one_section_with_no_data(pool: PgPool) {
    let s = setup(&pool).await;

    let uri = format!("/reports/general-ledger?{LEDGER_WINDOW}");
    let (status, headers, pdf) = get_raw(&s, &format!("{uri}&format=pdf")).await;
    assert_download(
        status,
        &headers,
        "application/pdf",
        "general-ledger-2026-01-01_2026-03-31.pdf",
    );
    assert!(pdf.starts_with(b"%PDF-"));
    let (status, _, bytes) = get_raw(&s, &format!("{uri}&format=xlsx&lang=en")).await;
    assert_eq!(status, StatusCode::OK);
    let range = sheet(&bytes);
    // Title, three meta lines, a blank row, the column headers, "No data".
    assert_eq!(text(&range, 5, 2), "Memo");
    assert_eq!(text(&range, 6, 2), "No data");
    assert_eq!(at(&range, 7, 0), Data::Empty);
    assert_eq!(at(&range, 7, 2), Data::Empty);
}

#[sqlx::test(migrations = "../../migrations")]
async fn income_statement_xlsx_figures_equal_the_json(pool: PgPool) {
    let s = setup(&pool).await;
    post_standard_entries(&s.app, &s.token).await;

    let uri = format!("/reports/income-statement?{LEDGER_WINDOW}");
    let (status, json_body) = get_json(&s, &uri).await;
    assert_eq!(status, StatusCode::OK, "{json_body}");
    let (status, headers, bytes) = get_raw(&s, &format!("{uri}&format=xlsx")).await;
    assert_download(
        status,
        &headers,
        XLSX,
        "income-statement-2026-01-01_2026-03-31.xlsx",
    );
    let range = sheet(&bytes);

    assert_eq!(text(&range, 0, 0), "قائمة الدخل");
    assert_eq!(text(&range, 1, 0), "من");
    assert_eq!(text(&range, 1, 1), "2026-01-01");
    assert_eq!(text(&range, 2, 0), "إلى");
    assert_eq!(text(&range, 2, 1), "2026-03-31");
    assert_eq!(text(&range, 3, 0), "الفرع");
    assert_eq!(text(&range, 3, 1), "جميع الفروع");

    let next = financial_section(
        &range,
        5,
        "الإيرادات",
        &json_body["revenue"],
        "إجمالي الإيرادات",
    );
    // Heading, header row, 4000 and 4100, total, blank.
    assert_eq!(next, 11);
    assert_eq!(text(&range, 6, 0), "الرمز");
    assert_eq!(text(&range, 6, 1), "اسم الحساب");
    assert_eq!(text(&range, 6, 2), "المبلغ");
    let next = financial_section(
        &range,
        next,
        "المصروفات",
        &json_body["expenses"],
        "إجمالي المصروفات",
    );
    assert_eq!(next, 17);
    // The result section: one total row with the net income.
    assert_eq!(text(&range, next, 0), "النتيجة");
    assert_eq!(text(&range, next + 2, 1), "صافي الدخل");
    assert_eq!(
        halalas(&range, next + 2, 2),
        json_halalas(&json_body["net_income"])
    );
    assert_eq!(halalas(&range, next + 2, 2), 70_000);
    assert_eq!(at(&range, next + 3, 1), Data::Empty);
    // Spot checks that do not come from the JSON.
    assert_eq!(halalas(&range, 7, 2), 100_000);
    assert_eq!(halalas(&range, 15, 2), 30_000);
}

#[sqlx::test(migrations = "../../migrations")]
async fn income_statement_without_entries_lists_every_account_at_zero(pool: PgPool) {
    let s = setup(&pool).await;
    post_standard_entries(&s.app, &s.token).await;

    // A window with no entries.
    let uri = "/reports/income-statement?from=2025-01-01&to=2025-12-31";
    let (_, json_body) = get_json(&s, uri).await;
    let (status, headers, bytes) = get_raw(&s, &format!("{uri}&format=xlsx&lang=en")).await;
    assert_download(
        status,
        &headers,
        XLSX,
        "income-statement-2025-01-01_2025-12-31.xlsx",
    );
    let range = sheet(&bytes);
    assert_eq!(text(&range, 0, 0), "Income Statement");
    let next = financial_section(&range, 5, "Revenue", &json_body["revenue"], "Total revenue");
    let next = financial_section(
        &range,
        next,
        "Expenses",
        &json_body["expenses"],
        "Total expenses",
    );
    assert_eq!(text(&range, next, 0), "Result");
    assert_eq!(text(&range, next + 2, 1), "Net income");
    assert_eq!(halalas(&range, next + 2, 2), 0);
    for r in [7, 8, 9, 13, 14, 15] {
        assert_eq!(halalas(&range, r, 2), 0, "row {r}");
    }
    assert_eq!(text(&range, 7, 0), "4000");
    assert_eq!(text(&range, 8, 0), "4100");

    let (status, _, pdf) = get_raw(&s, &format!("{uri}&format=pdf")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(pdf.starts_with(b"%PDF-"));
}

#[sqlx::test(migrations = "../../migrations")]
async fn balance_sheet_xlsx_figures_equal_the_json(pool: PgPool) {
    let s = setup(&pool).await;
    post_standard_entries(&s.app, &s.token).await;

    let uri = "/reports/balance-sheet?as_of=2026-03-31";
    let (status, json_body) = get_json(&s, uri).await;
    assert_eq!(status, StatusCode::OK, "{json_body}");
    let (status, headers, bytes) = get_raw(&s, &format!("{uri}&format=xlsx")).await;
    assert_download(status, &headers, XLSX, "balance-sheet-2026-03-31.xlsx");
    let range = sheet(&bytes);

    assert_eq!(text(&range, 0, 0), "الميزانية العمومية");
    assert_eq!(text(&range, 1, 0), "كما في");
    assert_eq!(text(&range, 1, 1), "2026-03-31");
    assert_eq!(text(&range, 2, 0), "الفرع");
    assert_eq!(text(&range, 2, 1), "جميع الفروع");
    assert_eq!(text(&range, 3, 0), "الحالة");
    assert_eq!(text(&range, 3, 1), "متوازنة");

    let next = financial_section(&range, 5, "الأصول", &json_body["assets"], "إجمالي الأصول");
    let next = financial_section(
        &range,
        next,
        "الخصوم",
        &json_body["liabilities"],
        "إجمالي الخصوم",
    );
    let next = financial_section(
        &range,
        next,
        "حقوق الملكية",
        &json_body["equity"],
        "إجمالي حقوق الملكية",
    );
    // Three sections of 1000/1100/1200, 2000/2100 and 3000/3100.
    assert_eq!(next, 24);
    assert_eq!(text(&range, next, 0), "الإجمالي");
    assert_eq!(text(&range, next + 2, 1), "صافي الدخل التراكمي");
    assert_eq!(
        halalas(&range, next + 2, 2),
        json_halalas(&json_body["net_income"])
    );
    assert_eq!(text(&range, next + 3, 1), "إجمالي الخصوم وحقوق الملكية");
    assert_eq!(
        halalas(&range, next + 3, 2),
        json_halalas(&json_body["total_liabilities_and_equity"])
    );
    assert_eq!(halalas(&range, next + 2, 2), 70_000);
    assert_eq!(halalas(&range, next + 3, 2), 5_085_000);
    assert_eq!(halalas(&range, 10, 2), 5_085_000);
    assert_eq!(at(&range, next + 4, 1), Data::Empty);

    // A balance sheet without a date says so, and the PDF is named "all".
    let (status, headers, pdf) = get_raw(&s, "/reports/balance-sheet?format=pdf&lang=en").await;
    assert_download(status, &headers, "application/pdf", "balance-sheet-all.pdf");
    assert!(pdf.starts_with(b"%PDF-"));
}

#[sqlx::test(migrations = "../../migrations")]
async fn balance_sheet_on_empty_books_is_balanced(pool: PgPool) {
    let s = setup(&pool).await;

    let (status, headers, pdf) = get_raw(&s, "/reports/balance-sheet?format=pdf").await;
    assert_download(status, &headers, "application/pdf", "balance-sheet-all.pdf");
    assert!(pdf.starts_with(b"%PDF-"));
    let (status, headers, bytes) = get_raw(&s, "/reports/balance-sheet?format=xlsx&lang=en").await;
    assert_download(status, &headers, XLSX, "balance-sheet-all.xlsx");
    let range = sheet(&bytes);
    assert_eq!(text(&range, 0, 0), "Balance Sheet");
    assert_eq!(text(&range, 1, 0), "As of");
    assert_eq!(text(&range, 1, 1), "All dates");
    assert_eq!(text(&range, 3, 0), "Status");
    assert_eq!(text(&range, 3, 1), "Balanced");
    assert_eq!(text(&range, 5, 0), "Assets");
    assert_eq!(text(&range, 10, 1), "Total assets");
    assert_eq!(halalas(&range, 10, 2), 0);
    assert_eq!(text(&range, 24, 0), "Totals");
    assert_eq!(text(&range, 26, 1), "Cumulative net income");
    assert_eq!(text(&range, 27, 1), "Total liabilities and equity");
    assert_eq!(halalas(&range, 26, 2), 0);
    assert_eq!(halalas(&range, 27, 2), 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn balance_sheet_branch_and_english_labels(pool: PgPool) {
    let s = setup(&pool).await;
    post_standard_entries(&s.app, &s.token).await;

    let (_, _, bytes) = get_raw(
        &s,
        "/reports/balance-sheet?format=xlsx&lang=en&branch_id=1&as_of=2026-03-31",
    )
    .await;
    let range = sheet(&bytes);
    assert_eq!(text(&range, 2, 1), "01 — Main branch");
    assert_eq!(text(&range, 12, 0), "Liabilities");
    assert_eq!(text(&range, 18, 0), "Equity");
    assert_eq!(text(&range, 16, 1), "Total liabilities");
    assert_eq!(text(&range, 22, 1), "Total equity");
}

#[sqlx::test(migrations = "../../migrations")]
async fn new_reports_json_format_equals_the_default_body(pool: PgPool) {
    let s = setup(&pool).await;
    post_standard_entries(&s.app, &s.token).await;

    for base in [
        "/reports/general-ledger?from=2026-01-01&to=2026-03-31",
        "/reports/income-statement?from=2026-01-01&to=2026-03-31",
        "/reports/balance-sheet?as_of=2026-03-31",
    ] {
        let (status, plain) = get_json(&s, base).await;
        assert_eq!(status, StatusCode::OK, "{base}: {plain}");
        for suffix in ["&format=json", "&format=json&lang=en", "&lang=ar"] {
            let uri = format!("{base}{suffix}");
            let (status, body) = get_json(&s, &uri).await;
            assert_eq!(status, StatusCode::OK, "{uri}: {body}");
            assert_eq!(body, plain, "{uri}");
        }
    }
    assert_eq!(count_audit(&pool, "report.export").await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn new_reports_reject_unknown_format_and_lang(pool: PgPool) {
    let s = setup(&pool).await;
    for (uri, code) in [
        (
            "/reports/general-ledger?from=2026-01-01&to=2026-03-31&format=docx",
            "invalid_format",
        ),
        (
            "/reports/general-ledger?from=2026-01-01&to=2026-03-31&lang=fr",
            "invalid_lang",
        ),
        (
            "/reports/income-statement?from=2026-01-01&to=2026-03-31&format=PDF",
            "invalid_format",
        ),
        (
            "/reports/income-statement?from=2026-01-01&to=2026-03-31&format=pdf&lang=",
            "invalid_lang",
        ),
        ("/reports/balance-sheet?format=csv", "invalid_format"),
        ("/reports/balance-sheet?format=json&lang=EN", "invalid_lang"),
        // The format is checked before the report's own parameters.
        ("/reports/general-ledger?format=xml", "invalid_format"),
        ("/reports/income-statement?format=xml", "invalid_format"),
        (
            "/reports/balance-sheet?as_of=bad&format=xml",
            "invalid_format",
        ),
    ] {
        let (status, body) = get_json(&s, uri).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{uri}: {body}");
        assert_eq!(body["code"], code, "{uri}");
        assert!(!body["message_ar"].as_str().unwrap().is_empty());
    }
    assert_eq!(count_audit(&pool, "report.export").await, 0);
    assert_eq!(count_audit(&pool, "auth.forbidden").await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn new_reports_need_reports_export_for_files(pool: PgPool) {
    let s = setup(&pool).await;
    post_standard_entries(&s.app, &s.token).await;
    let (reader_id, token) = reader(&pool, &s.app).await;

    // Refused before the report's own validation runs, so nothing is read.
    let uris = [
        "/reports/general-ledger?from=2026-01-01&to=2026-03-31&format=pdf",
        "/reports/general-ledger?format=xlsx&lang=en",
        "/reports/general-ledger?from=2026-01-01&to=2026-03-31&format=pdf&branch_id=999",
        "/reports/income-statement?from=2026-01-01&to=2026-03-31&format=xlsx",
        "/reports/income-statement?format=pdf&from=bad",
        "/reports/balance-sheet?format=pdf",
        "/reports/balance-sheet?format=xlsx&as_of=bad&branch_id=999",
    ];
    for uri in uris {
        let (status, body) = send(&s.app, get_request(uri, &token)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
        assert_eq!(body["code"], "forbidden");
    }
    let denied = audit_rows(&pool, "auth.forbidden").await;
    assert_eq!(denied.len(), uris.len());
    for (user, details) in denied {
        assert_eq!(user, Some(reader_id));
        assert_eq!(details, json!({ "permission": "reports.export" }));
    }

    // JSON needs only reports.read; a bad format is still a 422.
    for uri in [
        "/reports/general-ledger?from=2026-01-01&to=2026-03-31",
        "/reports/income-statement?from=2026-01-01&to=2026-03-31&format=json",
        "/reports/balance-sheet",
    ] {
        let (status, body) = send(&s.app, get_request(uri, &token)).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    }
    for uri in [
        "/reports/general-ledger?format=docx",
        "/reports/income-statement?format=docx",
        "/reports/balance-sheet?format=docx",
    ] {
        let (status, body) = send(&s.app, get_request(uri, &token)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{uri}: {body}");
        assert_eq!(body["code"], "invalid_format");
    }
    assert_eq!(
        count_audit(&pool, "auth.forbidden").await,
        uris.len() as i64
    );
    assert_eq!(count_audit(&pool, "report.export").await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn new_reports_need_reports_read_before_anything_else(pool: PgPool) {
    let s = setup(&pool).await;
    sqlx::query("INSERT INTO roles (name) VALUES ('clerk')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO role_permissions (role_id, permission)
         SELECT id, 'reports.export' FROM roles WHERE name = 'clerk'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let clerk = create_user(&pool, "omar", "o-pass-123", "clerk", true).await;
    let token = login_token(&s.app, "omar", "o-pass-123").await;

    let uris = [
        "/reports/general-ledger?format=bad&lang=xx",
        "/reports/income-statement?format=pdf",
        "/reports/balance-sheet?format=xlsx",
    ];
    for uri in uris {
        let (status, body) = send(&s.app, get_request(uri, &token)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
    }
    let denied = audit_rows(&pool, "auth.forbidden").await;
    assert_eq!(denied.len(), uris.len());
    for (user, details) in denied {
        assert_eq!(user, Some(clerk));
        assert_eq!(details, json!({ "permission": "reports.read" }));
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn each_new_export_writes_one_audit_row_with_its_filters(pool: PgPool) {
    let s = setup(&pool).await;
    post_standard_entries(&s.app, &s.token).await;

    for (uri, report, format, lang, filters) in [
        (
            "/reports/general-ledger?from=2026-01-01&to=2026-03-31&branch_id=1&account_from=1100&account_to=%201200&format=pdf&lang=en",
            "general-ledger",
            "pdf",
            "en",
            json!({
                "from": "2026-01-01",
                "to": "2026-03-31",
                "branch_id": 1,
                "account_from": "1100",
                "account_to": "1200",
            }),
        ),
        (
            "/reports/general-ledger?from=2026-01-01&to=2026-03-31&format=xlsx",
            "general-ledger",
            "xlsx",
            "ar",
            json!({
                "from": "2026-01-01",
                "to": "2026-03-31",
                "branch_id": null,
                "account_from": null,
                "account_to": null,
            }),
        ),
        (
            "/reports/income-statement?from=2026-01-01&to=2026-03-31&branch_id=1&format=xlsx&lang=en",
            "income-statement",
            "xlsx",
            "en",
            json!({ "from": "2026-01-01", "to": "2026-03-31", "branch_id": 1 }),
        ),
        (
            "/reports/balance-sheet?as_of=2026-03-31&format=pdf",
            "balance-sheet",
            "pdf",
            "ar",
            json!({ "as_of": "2026-03-31", "branch_id": null }),
        ),
        (
            "/reports/balance-sheet?format=xlsx&branch_id=1",
            "balance-sheet",
            "xlsx",
            "ar",
            json!({ "as_of": null, "branch_id": 1 }),
        ),
    ] {
        let before = audit_rows(&pool, "report.export").await.len();
        let (status, _, _) = get_raw(&s, uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        let rows = audit_rows(&pool, "report.export").await;
        assert_eq!(rows.len(), before + 1, "{uri}");
        assert_eq!(
            rows.last().unwrap(),
            &(
                Some(s.huda),
                json!({
                    "report": report,
                    "format": format,
                    "lang": lang,
                    "filters": filters,
                })
            ),
            "{uri}"
        );
    }
    let target: Vec<(String, Option<i64>)> = sqlx::query_as(
        "SELECT target_type, target_id FROM audit_log WHERE action = 'report.export'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(target.len(), 5);
    assert!(target.iter().all(|t| *t == ("report".to_string(), None)));
}

#[sqlx::test(migrations = "../../migrations")]
async fn failed_new_exports_write_no_audit_row(pool: PgPool) {
    let s = setup(&pool).await;
    post_standard_entries(&s.app, &s.token).await;

    for (uri, code) in [
        (
            "/reports/general-ledger?from=2026-01-01&to=2026-03-31&branch_id=999&format=pdf",
            "unknown_branch",
        ),
        ("/reports/general-ledger?format=xlsx", "invalid_date"),
        (
            "/reports/general-ledger?from=2026-03-01&to=2026-01-31&format=pdf",
            "invalid_range",
        ),
        (
            "/reports/general-ledger?from=2026-01-01&to=2026-03-31&account_from=2&account_to=1&format=xlsx",
            "invalid_range",
        ),
        (
            "/reports/general-ledger?from=2026-01-01&to=2026-03-31&account_from=&format=pdf",
            "invalid_code",
        ),
        (
            "/reports/income-statement?from=2026-01-01&to=2026-03-31&branch_id=999&format=xlsx",
            "unknown_branch",
        ),
        ("/reports/income-statement?format=pdf", "invalid_date"),
        (
            "/reports/income-statement?from=2026-03-01&to=2026-01-31&format=xlsx",
            "invalid_range",
        ),
        (
            "/reports/balance-sheet?format=pdf&branch_id=999",
            "unknown_branch",
        ),
        (
            "/reports/balance-sheet?format=xlsx&as_of=2026-02-30",
            "invalid_date",
        ),
    ] {
        let (status, body) = get_json(&s, uri).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{uri}: {body}");
        assert_eq!(body["code"], code, "{uri}");
    }
    assert_eq!(count_audit(&pool, "report.export").await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn ledger_export_over_the_row_cap_is_422_without_audit(pool: PgPool) {
    let s = setup(&pool).await;
    // 10,001 entries are 20,002 lines, two over the cap of 20,000.
    fill(&pool, 10_001).await;

    let uri = format!("/reports/general-ledger?{LEDGER_WINDOW}");
    for format in ["pdf", "xlsx"] {
        let (status, body) = get_json(&s, &format!("{uri}&format={format}")).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["code"], "too_many_rows");
    }
    assert_eq!(count_audit(&pool, "report.export").await, 0);

    // One account of the range is within the cap and exports fine.
    let (status, headers, _) = get_raw(
        &s,
        &format!("{uri}&account_from=4100&account_to=4100&format=xlsx"),
    )
    .await;
    assert_download(
        status,
        &headers,
        XLSX,
        "general-ledger-2026-01-01_2026-03-31.xlsx",
    );
    assert_eq!(count_audit(&pool, "report.export").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_chart_nested_deeper_than_the_page_still_exports(pool: PgPool) {
    let s = setup(&pool).await;
    // 4200 -> 4201 -> ... -> 4211: twelve more levels under the group 4000.
    let mut parent = "4000".to_string();
    for level in 0..12 {
        let code = format!("42{level:02}");
        sqlx::query(
            "INSERT INTO accounts (code, name_ar, kind, parent_id, is_postable)
             VALUES ($1, 'فرع عميق', 'revenue', (SELECT id FROM accounts WHERE code = $2), FALSE)",
        )
        .bind(&code)
        .bind(&parent)
        .execute(&pool)
        .await
        .unwrap();
        parent = code;
    }

    let uri = "/reports/income-statement?from=2026-01-01&to=2026-03-31";
    let (status, json_body) = get_json(&s, uri).await;
    assert_eq!(status, StatusCode::OK, "{json_body}");
    assert_eq!(json_body["revenue"]["rows"].as_array().unwrap().len(), 14);
    let (status, _, bytes) = get_raw(&s, &format!("{uri}&format=xlsx")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text(&sheet(&bytes), 20, 0), "4211");
    let (status, _, pdf) = get_raw(&s, &format!("{uri}&format=pdf")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(pdf.starts_with(b"%PDF-"));
}

#[sqlx::test(migrations = "../../migrations")]
async fn pdf_over_the_layout_budget_is_422_without_audit(pool: PgPool) {
    let s = setup(&pool).await;
    // 10,000 entries are 20,000 lines, within the row cap; with 500-character
    // memos (the longest allowed) the PDF is over the layout budget of
    // erp_export, while the workbook is still built.
    fill_with_memo(&pool, 10_000, Some(&"ق".repeat(500))).await;

    let ledger = format!("/reports/general-ledger?{LEDGER_WINDOW}");
    let statement = format!("/reports/account-statement?account=1100&{LEDGER_WINDOW}");
    for uri in [&ledger, &statement] {
        let started = std::time::Instant::now();
        let (status, body) = get_json(&s, &format!("{uri}&format=pdf")).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{uri}: {body}");
        assert_eq!(body["code"], "too_many_rows", "{uri}");
        // Refused before any layout (rendering it took minutes).
        assert!(
            started.elapsed() < std::time::Duration::from_secs(30),
            "{uri}"
        );
    }
    assert_eq!(count_audit(&pool, "report.export").await, 0);

    let (status, headers, _) = get_raw(&s, &format!("{ledger}&format=xlsx")).await;
    assert_download(
        status,
        &headers,
        XLSX,
        "general-ledger-2026-01-01_2026-03-31.xlsx",
    );
    assert_eq!(count_audit(&pool, "report.export").await, 1);
}
