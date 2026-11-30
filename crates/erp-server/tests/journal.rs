use std::time::Duration;

use axum::http::StatusCode;
use erp_core::{BranchId, Date, JournalEntry, JournalLine, Money};
use erp_server::{ApiError, AppState, journal::post_entry, router};
use serde_json::{Value, json};
use sqlx::PgPool;

mod common;
use common::{count_audit, create_user, json_request, login_token, send};

struct Setup {
    app: axum::Router,
    /// Token of `huda`, an accountant (journal.post + journal.reverse).
    token: String,
    user_id: i64,
}

/// Chart used by every test: three groups with one leaf each.
async fn seed_chart(pool: &PgPool) {
    for (code, name, kind, parent, postable) in [
        ("1000", "الأصول", "asset", None, false),
        ("1200", "العملاء", "asset", Some("1000"), true),
        ("2000", "الخصوم", "liability", None, false),
        (
            "2200",
            "ضريبة القيمة المضافة المستحقة",
            "liability",
            Some("2000"),
            true,
        ),
        ("4000", "الإيرادات", "revenue", None, false),
        ("4100", "المبيعات", "revenue", Some("4000"), true),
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

async fn setup(pool: &PgPool) -> Setup {
    seed_chart(pool).await;
    let user_id = create_user(pool, "huda", "h-pass-123", "accountant", true).await;
    let app = router(AppState { pool: pool.clone() });
    let token = login_token(&app, "huda", "h-pass-123").await;
    Setup {
        app,
        token,
        user_id,
    }
}

/// The core's sale scenario: 1000.00 + 15% VAT = 1150.00.
fn sale_body() -> Value {
    json!({
        "date": "2026-11-30",
        "memo": "فاتورة مبيعات رقم 1",
        "lines": [
            { "account": "1200", "debit": "1150.00", "memo": "العميل" },
            { "account": "4100", "credit": "1000.00" },
            { "account": "2200", "credit": "150.00" },
        ]
    })
}

async fn post_journal(s: &Setup, body: &Value) -> (StatusCode, Value) {
    send(
        &s.app,
        json_request("POST", "/journal", Some(&s.token), body),
    )
    .await
}

async fn reverse(s: &Setup, id: i64, body: &Value) -> (StatusCode, Value) {
    send(
        &s.app,
        json_request(
            "POST",
            &format!("/journal/{id}/reverse"),
            Some(&s.token),
            body,
        ),
    )
    .await
}

async fn post_sale(s: &Setup) -> i64 {
    let (status, body) = post_journal(s, &sale_body()).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body["id"].as_i64().unwrap()
}

async fn count(pool: &PgPool, table: &str) -> i64 {
    let sql = match table {
        "journal_entries" => "SELECT count(*) FROM journal_entries",
        "journal_lines" => "SELECT count(*) FROM journal_lines",
        other => panic!("unexpected table {other}"),
    };
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

/// Asserts a 422 with the given code and that nothing was written.
async fn assert_rejected(pool: &PgPool, (status, body): (StatusCode, Value), code: &str) {
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], code, "{body}");
    assert!(!body["message_ar"].as_str().unwrap().is_empty());
    assert_eq!(count(pool, "journal_entries").await, 0);
    assert_eq!(count(pool, "journal_lines").await, 0);
    assert_eq!(count_audit(pool, "journal.post").await, 0);
}

/// Lines of an entry as (line_no, account code, debit, credit), in order.
async fn lines_of(pool: &PgPool, entry: i64) -> Vec<(i32, String, i64, i64)> {
    sqlx::query_as(
        "SELECT l.line_no, a.code, l.debit_halalas, l.credit_halalas
         FROM journal_lines l JOIN accounts a ON a.id = l.account_id
         WHERE l.entry_id = $1 ORDER BY l.line_no",
    )
    .bind(entry)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Trial balance as (code, debit balance, credit balance), ordered by code.
async fn trial_balance(pool: &PgPool) -> Vec<(String, i64, i64)> {
    sqlx::query_as(
        "SELECT code, debit_balance_halalas::bigint, credit_balance_halalas::bigint
         FROM trial_balance ORDER BY code",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn branch_id(pool: &PgPool, code: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM branches WHERE code = $1")
        .bind(code)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn post_balanced_entry_201(pool: PgPool) {
    let s = setup(&pool).await;
    let id = post_sale(&s).await;

    let (date, branch, memo, source_type, source_id, reverses, created_by): (
        String,
        i64,
        String,
        String,
        Option<i64>,
        Option<i64>,
        Option<i64>,
    ) = sqlx::query_as(
        "SELECT entry_date::text, branch_id, memo, source_type, source_id,
                reverses_entry_id, created_by
         FROM journal_entries WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(date, "2026-11-30");
    assert_eq!(branch, branch_id(&pool, "01").await);
    assert_eq!(memo, "فاتورة مبيعات رقم 1");
    assert_eq!(source_type, "manual");
    assert_eq!(source_id, None);
    assert_eq!(reverses, None);
    assert_eq!(created_by, Some(s.user_id));

    assert_eq!(
        lines_of(&pool, id).await,
        vec![
            (1, "1200".to_string(), 115_000, 0),
            (2, "4100".to_string(), 0, 100_000),
            (3, "2200".to_string(), 0, 15_000),
        ]
    );
    let line_memo: Option<String> =
        sqlx::query_scalar("SELECT memo FROM journal_lines WHERE entry_id = $1 AND line_no = 1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(line_memo.as_deref(), Some("العميل"));

    let tb = trial_balance(&pool).await;
    assert_eq!(
        tb,
        vec![
            ("1200".to_string(), 115_000, 0),
            ("2200".to_string(), 0, 15_000),
            ("4100".to_string(), 0, 100_000),
        ]
    );
    let debit: i64 = tb.iter().map(|r| r.1).sum();
    let credit: i64 = tb.iter().map(|r| r.2).sum();
    assert_eq!(debit, 115_000);
    assert_eq!(debit, credit);

    let audited: Vec<(Option<i64>, String, Option<i64>)> = sqlx::query_as(
        "SELECT user_id, target_type, target_id FROM audit_log WHERE action = 'journal.post'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        audited,
        vec![(Some(s.user_id), "journal_entry".to_string(), Some(id))]
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn unbalanced_422_nothing_written(pool: PgPool) {
    let s = setup(&pool).await;
    let mut body = sale_body();
    body["lines"][1]["credit"] = json!("999.99");
    assert_rejected(&pool, post_journal(&s, &body).await, "unbalanced").await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn single_line_422(pool: PgPool) {
    let s = setup(&pool).await;
    let body = json!({ "date": "2026-11-30", "lines": [{ "account": "1200", "debit": "10.00" }] });
    assert_rejected(&pool, post_journal(&s, &body).await, "too_few_lines").await;
    let body = json!({ "date": "2026-11-30", "lines": [] });
    assert_rejected(&pool, post_journal(&s, &body).await, "too_few_lines").await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn group_account_422(pool: PgPool) {
    let s = setup(&pool).await;
    let mut body = sale_body();
    body["lines"][0]["account"] = json!("1000");
    assert_rejected(&pool, post_journal(&s, &body).await, "not_postable").await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn bad_amount_strings_422(pool: PgPool) {
    let s = setup(&pool).await;
    for bad in [
        "10.999",
        "-5",
        "",
        "99999999999999999999",
        "abc",
        "1e3",
        "+5",
    ] {
        let body = json!({
            "date": "2026-11-30",
            "lines": [
                { "account": "1200", "debit": bad },
                { "account": "4100", "credit": "10.00" },
            ]
        });
        let response = post_journal(&s, &body).await;
        assert_eq!(response.1["code"], "invalid_amount", "amount {bad:?}");
        assert_rejected(&pool, response, "invalid_amount").await;
    }
    // A JSON number instead of a string is a malformed body.
    let body = json!({
        "date": "2026-11-30",
        "lines": [{ "account": "1200", "debit": 10 }, { "account": "4100", "credit": "10" }]
    });
    assert_rejected(&pool, post_journal(&s, &body).await, "invalid_body").await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn line_with_both_or_neither_side_422(pool: PgPool) {
    let s = setup(&pool).await;
    for line in [
        json!({ "account": "1200", "debit": "10.00", "credit": "10.00" }),
        json!({ "account": "1200" }),
        json!({ "account": "1200", "debit": "0.00" }),
        json!({ "account": "1200", "debit": "0", "credit": "0" }),
    ] {
        let body = json!({
            "date": "2026-11-30",
            "lines": [line, { "account": "4100", "credit": "10.00" }]
        });
        assert_rejected(&pool, post_journal(&s, &body).await, "invalid_line").await;
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn amount_overflow_422(pool: PgPool) {
    let s = setup(&pool).await;
    let max = "92233720368547758.07"; // i64::MAX halalas
    let body = json!({
        "date": "2026-11-30",
        "lines": [
            { "account": "1200", "debit": max },
            { "account": "1200", "debit": "0.01" },
            { "account": "4100", "credit": max },
        ]
    });
    assert_rejected(&pool, post_journal(&s, &body).await, "amount_overflow").await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn unknown_account_422(pool: PgPool) {
    let s = setup(&pool).await;
    let mut body = sale_body();
    body["lines"][2]["account"] = json!("9999");
    assert_rejected(&pool, post_journal(&s, &body).await, "unknown_account").await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn unknown_or_inactive_branch_422(pool: PgPool) {
    let s = setup(&pool).await;
    let mut body = sale_body();
    body["branch_id"] = json!(999_999);
    assert_rejected(&pool, post_journal(&s, &body).await, "unknown_branch").await;
    body["branch_id"] = json!(-1);
    assert_rejected(&pool, post_journal(&s, &body).await, "unknown_branch").await;

    let inactive: i64 = sqlx::query_scalar(
        "INSERT INTO branches (code, name_ar, is_active) VALUES ('09', 'فرع مغلق', false)
         RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    body["branch_id"] = json!(inactive);
    assert_rejected(&pool, post_journal(&s, &body).await, "unknown_branch").await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn invalid_date_422(pool: PgPool) {
    let s = setup(&pool).await;
    for bad in [
        "2026-02-30",
        "2026-13-01",
        "2026-1-5",
        "26-11-30",
        "0000-01-01",
        "2026/11/30",
        "abc",
        "",
        "2026-11-30T00:00:00",
    ] {
        let mut body = sale_body();
        body["date"] = json!(bad);
        let response = post_journal(&s, &body).await;
        assert_eq!(response.1["code"], "invalid_date", "date {bad:?}");
        assert_rejected(&pool, response, "invalid_date").await;
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn text_hygiene_422(pool: PgPool) {
    let s = setup(&pool).await;

    let mut body = sale_body();
    body["memo"] = json!("a\u{0}b");
    assert_rejected(&pool, post_journal(&s, &body).await, "invalid_memo").await;
    body["memo"] = json!("م".repeat(501));
    assert_rejected(&pool, post_journal(&s, &body).await, "invalid_memo").await;

    let mut body = sale_body();
    body["lines"][1]["memo"] = json!("x\u{0}");
    assert_rejected(&pool, post_journal(&s, &body).await, "invalid_memo").await;

    let mut body = sale_body();
    body["lines"][0]["account"] = json!("12\u{0}00");
    assert_rejected(&pool, post_journal(&s, &body).await, "invalid_code").await;

    // Surrounding whitespace is trimmed, as in the accounts endpoint; 500 chars is allowed.
    let mut body = sale_body();
    body["lines"][0]["account"] = json!("  1200 ");
    body["memo"] = json!(format!(" {} ", "م".repeat(500)));
    let (status, created) = post_journal(&s, &body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
}

#[sqlx::test(migrations = "../../migrations")]
async fn too_many_lines_422(pool: PgPool) {
    let s = setup(&pool).await;
    let mut lines = vec![json!({ "account": "1200", "debit": "250.00" })];
    lines.extend((0..500).map(|_| json!({ "account": "4100", "credit": "0.50" })));
    let body = json!({ "date": "2026-11-30", "lines": lines });
    assert_rejected(&pool, post_journal(&s, &body).await, "too_many_lines").await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn branch_defaults_to_01(pool: PgPool) {
    let s = setup(&pool).await;
    let id = post_sale(&s).await;
    let branch: i64 = sqlx::query_scalar("SELECT branch_id FROM journal_entries WHERE id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(branch, branch_id(&pool, "01").await);

    // An explicit branch is honoured.
    let second: i64 = sqlx::query_scalar(
        "INSERT INTO branches (code, name_ar) VALUES ('02', 'فرع جدة') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let mut body = sale_body();
    body["branch_id"] = json!(second);
    let (status, created) = post_journal(&s, &body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let branch: i64 = sqlx::query_scalar("SELECT branch_id FROM journal_entries WHERE id = $1")
        .bind(created["id"].as_i64().unwrap())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(branch, second);
}

#[sqlx::test(migrations = "../../migrations")]
async fn reverse_twice_409(pool: PgPool) {
    let s = setup(&pool).await;
    let original = post_sale(&s).await;

    let (status, body) = reverse(
        &s,
        original,
        &json!({ "date": "2026-12-01", "memo": "إلغاء الفاتورة 1" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let reversal = body["id"].as_i64().unwrap();
    assert_ne!(reversal, original);

    let row: (
        String,
        String,
        String,
        Option<i64>,
        Option<i64>,
        Option<i64>,
    ) = sqlx::query_as(
        "SELECT entry_date::text, memo, source_type, source_id, reverses_entry_id, created_by
         FROM journal_entries WHERE id = $1",
    )
    .bind(reversal)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        row,
        (
            "2026-12-01".to_string(),
            "إلغاء الفاتورة 1".to_string(),
            "journal_reversal".to_string(),
            Some(original),
            Some(original),
            Some(s.user_id),
        )
    );
    // Every line swapped, same accounts, same order; line memos carried over.
    assert_eq!(
        lines_of(&pool, reversal).await,
        vec![
            (1, "1200".to_string(), 0, 115_000),
            (2, "4100".to_string(), 100_000, 0),
            (3, "2200".to_string(), 15_000, 0),
        ]
    );
    let line_memo: Option<String> =
        sqlx::query_scalar("SELECT memo FROM journal_lines WHERE entry_id = $1 AND line_no = 1")
            .bind(reversal)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(line_memo.as_deref(), Some("العميل"));
    // The books net to zero.
    assert!(
        trial_balance(&pool)
            .await
            .iter()
            .all(|(_, d, c)| *d == 0 && *c == 0)
    );

    let audited: Vec<(Option<i64>, String, Option<i64>)> = sqlx::query_as(
        "SELECT user_id, target_type, target_id FROM audit_log WHERE action = 'journal.reverse'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        audited,
        vec![(Some(s.user_id), "journal_entry".to_string(), Some(reversal))]
    );

    let (status, body) = reverse(&s, original, &json!({ "date": "2026-12-02" })).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "already_reversed");
    assert_eq!(count(&pool, "journal_entries").await, 2);
    assert_eq!(count_audit(&pool, "journal.reverse").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn reverse_a_reversal_409(pool: PgPool) {
    let s = setup(&pool).await;
    let original = post_sale(&s).await;
    let (status, body) = reverse(&s, original, &json!({ "date": "2026-12-01" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let reversal = body["id"].as_i64().unwrap();

    let (status, body) = reverse(&s, reversal, &json!({ "date": "2026-12-02" })).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "cannot_reverse_reversal");
    assert_eq!(count(&pool, "journal_entries").await, 2);
    assert_eq!(count_audit(&pool, "journal.reverse").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn concurrent_reverse_exactly_one_wins(pool: PgPool) {
    let s = setup(&pool).await;
    let original = post_sale(&s).await;

    let body_a = json!({ "date": "2026-12-01", "memo": "أ" });
    let body_b = json!({ "date": "2026-12-01", "memo": "ب" });
    let (a, b) = tokio::join!(
        reverse(&s, original, &body_a),
        reverse(&s, original, &body_b)
    );
    let mut statuses = [a.0, b.0];
    statuses.sort();
    assert_eq!(
        statuses,
        [StatusCode::CREATED, StatusCode::CONFLICT],
        "{} / {}",
        a.1,
        b.1
    );
    let loser = if a.0 == StatusCode::CONFLICT {
        &a.1
    } else {
        &b.1
    };
    assert_eq!(loser["code"], "already_reversed");

    let reversals: i64 =
        sqlx::query_scalar("SELECT count(*) FROM journal_entries WHERE reverses_entry_id = $1")
            .bind(original)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(reversals, 1);
    assert_eq!(count(&pool, "journal_entries").await, 2);
    assert_eq!(count(&pool, "journal_lines").await, 6);
    assert_eq!(count_audit(&pool, "journal.reverse").await, 1);
    assert!(
        trial_balance(&pool)
            .await
            .iter()
            .all(|(_, d, c)| *d == 0 && *c == 0)
    );
}

/// Forces the race deterministically: another transaction inserts a reversal
/// but has not committed when the request runs, so the request passes the
/// "already reversed?" pre-check and then waits on the UNIQUE index. When the
/// other transaction commits, the request must get 409 and leave nothing.
#[sqlx::test(migrations = "../../migrations")]
async fn race_loser_maps_unique_violation_to_409(pool: PgPool) {
    let s = setup(&pool).await;
    let original = post_sale(&s).await;

    let mut other = pool.begin().await.unwrap();
    let competing: i64 = sqlx::query_scalar(
        "INSERT INTO journal_entries (entry_date, branch_id, source_type, source_id,
                                      reverses_entry_id, created_by)
         SELECT '2026-12-01', branch_id, 'journal_reversal', id, id, $2
         FROM journal_entries WHERE id = $1
         RETURNING id",
    )
    .bind(original)
    .bind(s.user_id)
    .fetch_one(&mut *other)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO journal_lines (entry_id, line_no, account_id, debit_halalas, credit_halalas)
         SELECT $1, line_no, account_id, credit_halalas, debit_halalas
         FROM journal_lines WHERE entry_id = $2",
    )
    .bind(competing)
    .bind(original)
    .execute(&mut *other)
    .await
    .unwrap();

    let app = s.app.clone();
    let token = s.token.clone();
    let request = tokio::spawn(async move {
        send(
            &app,
            json_request(
                "POST",
                &format!("/journal/{original}/reverse"),
                Some(&token),
                &json!({ "date": "2026-12-01" }),
            ),
        )
        .await
    });

    // Wait until the request's INSERT is blocked on the competing row lock.
    let mut waited = Duration::ZERO;
    loop {
        let blocked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        if blocked > 0 {
            break;
        }
        assert!(
            waited < Duration::from_secs(10),
            "request never blocked on the unique index"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
        waited += Duration::from_millis(20);
    }
    other.commit().await.unwrap();

    let (status, body) = request.await.unwrap();
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "already_reversed");
    assert_eq!(count(&pool, "journal_entries").await, 2);
    assert_eq!(count(&pool, "journal_lines").await, 6);
    assert_eq!(count_audit(&pool, "journal.reverse").await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn reversal_lands_in_original_branch(pool: PgPool) {
    let s = setup(&pool).await;
    let second: i64 = sqlx::query_scalar(
        "INSERT INTO branches (code, name_ar) VALUES ('02', 'فرع جدة') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let mut body = sale_body();
    body["branch_id"] = json!(second);
    let (status, created) = post_journal(&s, &body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let original = created["id"].as_i64().unwrap();

    // Even after the branch is closed, the entry can still be corrected.
    sqlx::query("UPDATE branches SET is_active = false WHERE id = $1")
        .bind(second)
        .execute(&pool)
        .await
        .unwrap();

    let (status, body) = reverse(&s, original, &json!({ "date": "2026-12-01" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let branch: i64 = sqlx::query_scalar("SELECT branch_id FROM journal_entries WHERE id = $1")
        .bind(body["id"].as_i64().unwrap())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(branch, second);
}

#[sqlx::test(migrations = "../../migrations")]
async fn reverse_validation_errors(pool: PgPool) {
    let s = setup(&pool).await;

    let (status, body) = reverse(&s, 424_242, &json!({ "date": "2026-12-01" })).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found");

    let original = post_sale(&s).await;
    let (status, body) = reverse(&s, original, &json!({ "date": "2026-02-30" })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_date");
    let (status, body) = reverse(
        &s,
        original,
        &json!({ "date": "2026-12-01", "memo": "\u{0}" }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_memo");
    let (status, body) = reverse(&s, original, &json!({})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_body");

    // A non-numeric id is simply not found.
    let (status, _) = send(
        &s.app,
        json_request(
            "POST",
            "/journal/abc/reverse",
            Some(&s.token),
            &json!({ "date": "2026-12-01" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    assert_eq!(count(&pool, "journal_entries").await, 1);
    assert_eq!(count_audit(&pool, "journal.reverse").await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn reversal_validation_failure_is_mapped_not_500(pool: PgPool) {
    let s = setup(&pool).await;
    let original = post_sale(&s).await;
    // Simulate a chart change after posting: the leaf 1200 becomes a group.
    // (No API does this today; a reversal must still fail cleanly, not 500.)
    sqlx::query("UPDATE accounts SET is_postable = false WHERE code = '1200'")
        .execute(&pool)
        .await
        .unwrap();
    let (status, body) = reverse(&s, original, &json!({ "date": "2026-12-01" })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "not_postable");
    assert_eq!(count(&pool, "journal_entries").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn forbidden_without_permission_403_audited(pool: PgPool) {
    let s = setup(&pool).await;
    let original = post_sale(&s).await;

    sqlx::query("INSERT INTO roles (name) VALUES ('viewer')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO role_permissions (role_id, permission)
         SELECT id, 'reports.read' FROM roles WHERE name = 'viewer'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let viewer = create_user(&pool, "omar", "o-pass-123", "viewer", true).await;
    let token = login_token(&s.app, "omar", "o-pass-123").await;

    // Even a malformed body gets the 403: authorization runs first.
    for body in [sale_body(), json!({ "nonsense": true })] {
        let (status, response) = send(
            &s.app,
            json_request("POST", "/journal", Some(&token), &body),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{response}");
        assert_eq!(response["code"], "forbidden");
    }
    let (status, response) = send(
        &s.app,
        json_request(
            "POST",
            &format!("/journal/{original}/reverse"),
            Some(&token),
            &json!({ "date": "2026-12-01" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{response}");

    let denied: Vec<(Option<i64>, Value)> = sqlx::query_as(
        "SELECT user_id, details FROM audit_log WHERE action = 'auth.forbidden' ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        denied,
        vec![
            (Some(viewer), json!({ "permission": "journal.post" })),
            (Some(viewer), json!({ "permission": "journal.post" })),
            (Some(viewer), json!({ "permission": "journal.reverse" })),
        ]
    );
    assert_eq!(count(&pool, "journal_entries").await, 1);
    assert_eq!(count_audit(&pool, "journal.reverse").await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn unauthenticated_401(pool: PgPool) {
    let s = setup(&pool).await;
    let original = post_sale(&s).await;
    let (status, body) = send(&s.app, json_request("POST", "/journal", None, &sale_body())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    let (status, body) = send(
        &s.app,
        json_request(
            "POST",
            &format!("/journal/{original}/reverse"),
            None,
            &json!({ "date": "2026-12-01" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(count(&pool, "journal_entries").await, 1);
}

fn simple_entry(branch: i64) -> JournalEntry {
    let line = |account: &str, debit: i64, credit: i64| JournalLine {
        account: account.to_string(),
        debit: Money::from_halalas(debit),
        credit: Money::from_halalas(credit),
        memo: None,
    };
    JournalEntry {
        date: Date::new(2026, 11, 30).unwrap(),
        branch: BranchId(u64::try_from(branch).unwrap()),
        memo: String::new(),
        lines: vec![line("1200", 10_000, 0), line("4100", 0, 10_000)],
    }
}

/// Calls `post_entry` directly (the entry point later phases use). A failure
/// must leave nothing behind in the transaction; success is committed.
async fn direct_post(
    pool: &PgPool,
    user: i64,
    branch: i64,
    source_type: &str,
    source_id: Option<i64>,
) -> Result<i64, ApiError> {
    let mut tx = pool.begin().await.unwrap();
    let result = post_entry(&mut tx, user, &simple_entry(branch), source_type, source_id).await;
    if result.is_err() {
        let rows: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM journal_entries), (SELECT count(*) FROM journal_lines)",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(rows, (0, 0), "rows written despite the error");
        let audited: i64 =
            sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = 'journal.post'")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_eq!(audited, 0, "audit row written despite the error");
    } else {
        tx.commit().await.unwrap();
    }
    result
}

async fn add_branch(pool: &PgPool, code: &str, active: bool) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO branches (code, name_ar, is_active) VALUES ($1, 'فرع', $2) RETURNING id",
    )
    .bind(code)
    .bind(active)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn post_entry_rejects_inactive_or_unknown_branch(pool: PgPool) {
    let s = setup(&pool).await;
    let closed = add_branch(&pool, "09", false).await;
    for branch in [closed, 999_999] {
        let result = direct_post(&pool, s.user_id, branch, "manual", None).await;
        assert!(
            matches!(result, Err(ApiError::Unprocessable("unknown_branch"))),
            "branch {branch}: {result:?}"
        );
    }
    assert_eq!(count(&pool, "journal_entries").await, 0);

    // An active branch still posts.
    let open = add_branch(&pool, "02", true).await;
    direct_post(&pool, s.user_id, open, "manual", None)
        .await
        .unwrap();
    assert_eq!(count(&pool, "journal_entries").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn post_entry_rejects_blank_unknown_and_reversal_source_types(pool: PgPool) {
    let s = setup(&pool).await;
    for source_type in [
        "",
        "   ",
        "\t",
        "journal_reversal",
        "invoice",
        "Manual",
        "manual ",
    ] {
        let result = direct_post(&pool, s.user_id, 1, source_type, Some(1)).await;
        assert!(
            matches!(result, Err(ApiError::Unprocessable("invalid_source"))),
            "{source_type:?}: {result:?}"
        );
    }
    assert_eq!(count(&pool, "journal_entries").await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn post_entry_accepts_the_known_source_types(pool: PgPool) {
    let s = setup(&pool).await;
    for (source_type, source_id) in [
        ("manual", None),
        ("receipt_voucher", Some(1)),
        ("payment_voucher", Some(1)),
    ] {
        let id = direct_post(&pool, s.user_id, 1, source_type, source_id)
            .await
            .unwrap();
        let stored: (String, Option<i64>) =
            sqlx::query_as("SELECT source_type, source_id FROM journal_entries WHERE id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(stored, (source_type.to_string(), source_id));
    }
    assert_eq!(count(&pool, "journal_entries").await, 3);
}

/// The active-branch check lives in `post_entry`, not in the shared insert, so
/// a reversal still lands in its original branch after that branch is closed.
#[sqlx::test(migrations = "../../migrations")]
async fn reversal_still_works_after_its_branch_is_closed(pool: PgPool) {
    let s = setup(&pool).await;
    let branch = add_branch(&pool, "02", true).await;
    let original = direct_post(&pool, s.user_id, branch, "manual", None)
        .await
        .unwrap();
    sqlx::query("UPDATE branches SET is_active = false WHERE id = $1")
        .bind(branch)
        .execute(&pool)
        .await
        .unwrap();

    let (status, body) = send(
        &s.app,
        json_request(
            "POST",
            &format!("/journal/{original}/reverse"),
            Some(&s.token),
            &json!({ "date": "2026-12-01" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let reversal_branch: i64 =
        sqlx::query_scalar("SELECT branch_id FROM journal_entries WHERE id = $1")
            .bind(body["id"].as_i64().unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(reversal_branch, branch);
}

#[sqlx::test(migrations = "../../migrations")]
async fn reversal_date_must_not_precede_the_original(pool: PgPool) {
    let s = setup(&pool).await;
    let original = post_sale(&s).await; // dated 2026-11-30
    let audited = count_audit(&pool, "journal.reverse").await;

    let (status, body) = reverse(&s, original, &json!({ "date": "2026-11-29" })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_reversal_date");
    assert!(!body["message_ar"].as_str().unwrap().is_empty());
    assert_eq!(count(&pool, "journal_entries").await, 1);
    assert_eq!(count(&pool, "journal_lines").await, 3);
    assert_eq!(count_audit(&pool, "journal.reverse").await, audited);

    // The same day is fine...
    let (status, body) = reverse(&s, original, &json!({ "date": "2026-11-30" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    // ...and so is a later one.
    let second = post_sale(&s).await;
    let (status, body) = reverse(&s, second, &json!({ "date": "2027-01-15" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

#[sqlx::test(migrations = "../../migrations")]
async fn posting_dates_are_limited_to_2000_through_2100(pool: PgPool) {
    let s = setup(&pool).await;
    for bad in ["0026-11-30", "1999-12-31", "2101-01-01", "9999-12-31"] {
        let mut body = sale_body();
        body["date"] = json!(bad);
        assert_rejected(&pool, post_journal(&s, &body).await, "date_out_of_range").await;
    }
    // A malformed date keeps its own code.
    let mut body = sale_body();
    body["date"] = json!("2026-02-30");
    assert_rejected(&pool, post_journal(&s, &body).await, "invalid_date").await;

    for good in ["2000-01-01", "2100-12-31"] {
        let mut body = sale_body();
        body["date"] = json!(good);
        let (status, response) = post_journal(&s, &body).await;
        assert_eq!(status, StatusCode::CREATED, "{good}: {response}");
    }

    // A reversal's own date is held to the same window.
    let original = post_sale(&s).await;
    let before = count(&pool, "journal_entries").await;
    let (status, body) = reverse(&s, original, &json!({ "date": "2101-01-01" })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "date_out_of_range");
    assert_eq!(count(&pool, "journal_entries").await, before);
}

#[sqlx::test(migrations = "../../migrations")]
async fn unknown_fields_are_rejected_on_journal(pool: PgPool) {
    let s = setup(&pool).await;
    let mut top = sale_body();
    top["memoo"] = json!("typo");
    assert_rejected(&pool, post_journal(&s, &top).await, "invalid_body").await;

    let mut line = sale_body();
    line["lines"][0]["debitt"] = json!("1.00");
    assert_rejected(&pool, post_journal(&s, &line).await, "invalid_body").await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn created_by_is_not_nullable(pool: PgPool) {
    let err =
        sqlx::query("INSERT INTO journal_entries (entry_date, branch_id) VALUES ('2026-11-30', 1)")
            .execute(&pool)
            .await
            .unwrap_err();
    assert_eq!(
        err.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("23502"),
        "{err}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn unknown_fields_are_rejected_on_reverse(pool: PgPool) {
    let s = setup(&pool).await;
    let original = post_sale(&s).await;
    let audited = count_audit(&pool, "journal.reverse").await;

    let (status, body) = reverse(
        &s,
        original,
        &json!({ "date": "2026-12-01", "memoo": "typo" }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_body");
    assert_eq!(count(&pool, "journal_entries").await, 1);
    assert_eq!(count_audit(&pool, "journal.reverse").await, audited);

    // The correct body still works.
    let (status, body) = reverse(&s, original, &json!({ "date": "2026-12-01" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}
