//! HTTP-level tests of the trial balance and account statement reports.
//! Money assertions use exact halalas (against the stored rows) and exact
//! JSON money strings.

use axum::http::{Request, StatusCode, header};
use erp_server::{AppState, router};
use serde_json::{Value, json};
use sqlx::PgPool;

mod common;
use common::{count_audit, create_user, json_request, login_token, send};

struct Setup {
    app: axum::Router,
    /// Token of `huda`, an accountant (journal.post, journal.reverse, reports.read).
    token: String,
}

/// Groups 1000/2000/4000; leaves cash, customers, suppliers, VAT, sales and
/// one leaf (5100) that never gets any activity.
async fn seed_chart(pool: &PgPool) {
    for (code, name, kind, parent, postable) in [
        ("1000", "الأصول", "asset", None, false),
        ("1100", "الصندوق", "asset", Some("1000"), true),
        ("1200", "العملاء", "asset", Some("1000"), true),
        ("2000", "الخصوم", "liability", None, false),
        ("2100", "الموردون", "liability", Some("2000"), true),
        (
            "2200",
            "ضريبة القيمة المضافة المستحقة",
            "liability",
            Some("2000"),
            true,
        ),
        ("4000", "الإيرادات", "revenue", None, false),
        ("4100", "المبيعات", "revenue", Some("4000"), true),
        ("5000", "المصروفات", "expense", None, false),
        ("5100", "مصروف غير مستخدم", "expense", Some("5000"), true),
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
    create_user(pool, "huda", "h-pass-123", "accountant", true).await;
    let app = router(AppState { pool: pool.clone() });
    let token = login_token(&app, "huda", "h-pass-123").await;
    Setup { app, token }
}

/// Inserts a second branch and returns its id (the seeded one has id 1).
async fn second_branch(pool: &PgPool) -> i64 {
    sqlx::query_scalar("INSERT INTO branches (code, name_ar) VALUES ('02', 'فرع جدة') RETURNING id")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn get(s: &Setup, uri: &str) -> (StatusCode, Value) {
    send(
        &s.app,
        Request::get(uri)
            .header(header::AUTHORIZATION, format!("Bearer {}", s.token))
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await
}

async fn post_ok(s: &Setup, uri: &str, body: Value) -> i64 {
    let (status, response) = send(&s.app, json_request("POST", uri, Some(&s.token), &body)).await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    response["id"].as_i64().unwrap()
}

async fn journal(s: &Setup, date: &str, branch: Option<i64>, memo: &str, lines: Value) -> i64 {
    post_ok(
        s,
        "/journal",
        json!({ "date": date, "branch_id": branch, "memo": memo, "lines": lines }),
    )
    .await
}

async fn voucher(
    s: &Setup,
    kind: &str,
    date: &str,
    branch: Option<i64>,
    memo: &str,
    (cash, counter): (&str, &str),
    amount: &str,
) -> i64 {
    post_ok(
        s,
        &format!("/vouchers/{kind}"),
        json!({
            "date": date, "branch_id": branch, "memo": memo,
            "cash_account": cash, "counter_account": counter, "amount": amount,
        }),
    )
    .await
}

async fn reverse(s: &Setup, entry: i64, date: &str, memo: &str) -> i64 {
    post_ok(
        s,
        &format!("/journal/{entry}/reverse"),
        json!({ "date": date, "memo": memo }),
    )
    .await
}

/// Ids of the entries `mixed_activity` posts.
struct Mixed {
    sale: i64,
    reversal: i64,
}

/// Receipts, a payment, a journal sale and its reversal in branch 1, and a
/// receipt in branch 2. Net balances over all branches (halalas):
/// 1100 debit 23975, 1200 credit 54000, 2100 debit 30025, 2200 and 4100 net
/// to zero. Branch 1 only: 1100 debit 19975, 1200 credit 50000, 2100 debit
/// 30025, 2200 and 4100 zero.
async fn mixed_activity(s: &Setup, branch2: i64) -> Mixed {
    voucher(
        s,
        "receipt",
        "2026-11-01",
        None,
        "سند قبض",
        ("1100", "1200"),
        "500.00",
    )
    .await;
    let sale = journal(
        s,
        "2026-11-10",
        None,
        "فاتورة بيع",
        json!([
            { "account": "1200", "debit": "1150.00" },
            { "account": "4100", "credit": "1000.00" },
            { "account": "2200", "credit": "150.00" },
        ]),
    )
    .await;
    voucher(
        s,
        "receipt",
        "2026-11-12",
        Some(branch2),
        "قبض فرع جدة",
        ("1100", "1200"),
        "40.00",
    )
    .await;
    voucher(
        s,
        "payment",
        "2026-11-15",
        None,
        "سند صرف",
        ("1100", "2100"),
        "300.25",
    )
    .await;
    let reversal = reverse(s, sale, "2026-11-20", "عكس فاتورة البيع").await;
    Mixed { sale, reversal }
}

/// (code, debit, credit) of the rows of a trial balance response.
fn tb_rows(body: &Value) -> Vec<(String, String, String)> {
    body["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["code"].as_str().unwrap().to_string(),
                r["debit"].as_str().unwrap().to_string(),
                r["credit"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn row(code: &str, debit: &str, credit: &str) -> (String, String, String) {
    (code.to_string(), debit.to_string(), credit.to_string())
}

#[sqlx::test(migrations = "../../migrations")]
async fn trial_balance_totals_equal(pool: PgPool) {
    let s = setup(&pool).await;
    let b2 = second_branch(&pool).await;
    mixed_activity(&s, b2).await;

    let (status, body) = get(&s, "/reports/trial-balance").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Zero-activity accounts (groups and the unused leaf 5100) are omitted;
    // accounts whose activity nets to zero stay, with 0.00 on both sides.
    assert_eq!(
        tb_rows(&body),
        vec![
            row("1100", "239.75", "0.00"),
            row("1200", "0.00", "540.00"),
            row("2100", "300.25", "0.00"),
            row("2200", "0.00", "0.00"),
            row("4100", "0.00", "0.00"),
        ]
    );
    assert_eq!(body["total_debit"], "540.00");
    assert_eq!(body["total_credit"], "540.00");
    assert_eq!(body["balanced"], true);

    // The names come from the chart; ids match the stored accounts.
    let first = &body["rows"][0];
    assert_eq!(first["name_ar"], "الصندوق");
    let id: i64 = sqlx::query_scalar("SELECT id FROM accounts WHERE code = '1100'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(first["account_id"], id);

    // Independent check against the stored halalas: net per account.
    let stored: Vec<(String, i64)> = sqlx::query_as(
        "SELECT a.code, SUM(l.debit_halalas - l.credit_halalas)::bigint
         FROM journal_lines l JOIN accounts a ON a.id = l.account_id
         GROUP BY a.code ORDER BY a.code",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        stored,
        vec![
            ("1100".to_string(), 23_975),
            ("1200".to_string(), -54_000),
            ("2100".to_string(), 30_025),
            ("2200".to_string(), 0),
            ("4100".to_string(), 0),
        ]
    );
    let total_debit: i64 = stored.iter().map(|(_, n)| (*n).max(0)).sum();
    let total_credit: i64 = stored.iter().map(|(_, n)| (-*n).max(0)).sum();
    assert_eq!((total_debit, total_credit), (54_000, 54_000));
}

#[sqlx::test(migrations = "../../migrations")]
async fn trial_balance_limited_to_branch(pool: PgPool) {
    let s = setup(&pool).await;
    let b2 = second_branch(&pool).await;
    mixed_activity(&s, b2).await;

    let (status, body) = get(&s, &format!("/reports/trial-balance?branch_id={b2}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        tb_rows(&body),
        vec![row("1100", "40.00", "0.00"), row("1200", "0.00", "40.00")]
    );
    assert_eq!(body["total_debit"], "40.00");
    assert_eq!(body["total_credit"], "40.00");
    assert_eq!(body["balanced"], true);

    let (status, body) = get(&s, "/reports/trial-balance?branch_id=1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        tb_rows(&body),
        vec![
            row("1100", "199.75", "0.00"),
            row("1200", "0.00", "500.00"),
            row("2100", "300.25", "0.00"),
            row("2200", "0.00", "0.00"),
            row("4100", "0.00", "0.00"),
        ]
    );
    assert_eq!(body["total_debit"], "500.00");
    assert_eq!(body["total_credit"], "500.00");
}

#[sqlx::test(migrations = "../../migrations")]
async fn trial_balance_as_of_filters_by_entry_date(pool: PgPool) {
    let s = setup(&pool).await;
    let b2 = second_branch(&pool).await;
    mixed_activity(&s, b2).await;

    // The branch-2 receipt is dated 2026-11-12: included on its own date, the
    // payment (11-15), and the reversal (11-20) are not.
    let (status, body) = get(&s, "/reports/trial-balance?as_of=2026-11-12").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        tb_rows(&body),
        vec![
            row("1100", "540.00", "0.00"),
            row("1200", "610.00", "0.00"),
            row("2200", "0.00", "150.00"),
            row("4100", "0.00", "1000.00"),
        ]
    );
    assert_eq!(body["total_debit"], "1150.00");
    assert_eq!(body["total_credit"], "1150.00");

    // The day before: only the first receipt.
    let (_, body) = get(&s, "/reports/trial-balance?as_of=2026-11-11").await;
    assert_eq!(body["total_debit"], "1150.00");
    assert_eq!(
        tb_rows(&body),
        vec![
            row("1100", "500.00", "0.00"),
            row("1200", "650.00", "0.00"),
            row("2200", "0.00", "150.00"),
            row("4100", "0.00", "1000.00"),
        ]
    );

    // Before any activity: no rows, zero totals, still balanced.
    let (status, body) = get(&s, "/reports/trial-balance?as_of=2026-10-31").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["rows"], json!([]));
    assert_eq!(body["total_debit"], "0.00");
    assert_eq!(body["total_credit"], "0.00");
    assert_eq!(body["balanced"], true);

    // Both filters together.
    let (_, body) = get(
        &s,
        &format!("/reports/trial-balance?branch_id={b2}&as_of=2026-11-11"),
    )
    .await;
    assert_eq!(body["rows"], json!([]));
}

#[sqlx::test(migrations = "../../migrations")]
async fn trial_balance_with_no_entries_is_empty(pool: PgPool) {
    let s = setup(&pool).await;
    let (status, body) = get(&s, "/reports/trial-balance").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["rows"], json!([]));
    assert_eq!(body["total_debit"], "0.00");
    assert_eq!(body["total_credit"], "0.00");
    assert_eq!(body["balanced"], true);
}

/// The statement of 1200 (customers, debit-normal) and 4100 (sales,
/// credit-normal) used by the statement tests. Branch 1 only.
///
/// 1200: 10-31 +200.00 (before the window), 11-01 receipt -500.00,
/// 11-10 sale +1150.00, 11-20 reversal of the sale -1150.00, 11-30 +50.00,
/// 12-01 +999.00 (after the window).
async fn statement_activity(s: &Setup) -> Mixed {
    let two = |amount: &str| {
        json!([
            { "account": "1200", "debit": amount },
            { "account": "4100", "credit": amount },
        ])
    };
    journal(s, "2026-10-31", None, "رصيد سابق", two("200.00")).await;
    voucher(
        s,
        "receipt",
        "2026-11-01",
        None,
        "سند قبض",
        ("1100", "1200"),
        "500.00",
    )
    .await;
    let sale = journal(
        s,
        "2026-11-10",
        None,
        "فاتورة بيع",
        json!([
            { "account": "1200", "debit": "1150.00" },
            { "account": "4100", "credit": "1000.00" },
            { "account": "2200", "credit": "150.00" },
        ]),
    )
    .await;
    let reversal = reverse(s, sale, "2026-11-20", "عكس فاتورة البيع").await;
    journal(
        s,
        "2026-11-30",
        None,
        "آخر الشهر",
        json!([
            { "account": "1200", "debit": "50.00", "memo": "بيان السطر" },
            { "account": "4100", "credit": "50.00" },
        ]),
    )
    .await;
    journal(s, "2026-12-01", None, "بعد الفترة", two("999.00")).await;
    Mixed { sale, reversal }
}

/// (date, debit, credit, running_balance) of the rows of a statement response.
fn st_rows(body: &Value) -> Vec<(String, String, String, String)> {
    body["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["date"].as_str().unwrap().to_string(),
                r["debit"].as_str().unwrap().to_string(),
                r["credit"].as_str().unwrap().to_string(),
                r["running_balance"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn srow(
    date: &str,
    debit: &str,
    credit: &str,
    running_balance: &str,
) -> (String, String, String, String) {
    (
        date.to_string(),
        debit.to_string(),
        credit.to_string(),
        running_balance.to_string(),
    )
}

const WINDOW: &str = "from=2026-11-01&to=2026-11-30";

#[sqlx::test(migrations = "../../migrations")]
async fn statement_running_balance_asset_vs_revenue(pool: PgPool) {
    let s = setup(&pool).await;
    let m = statement_activity(&s).await;

    // Debit-normal: balance += debit - credit. It dips below zero and the
    // sign is kept.
    let (status, body) = get(
        &s,
        &format!("/reports/account-statement?account=1200&{WINDOW}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["account"]["code"], "1200");
    assert_eq!(body["account"]["name_ar"], "العملاء");
    assert_eq!(body["account"]["kind"], "asset");
    assert_eq!(body["account"]["normal_side"], "debit");
    assert_eq!(body["from"], "2026-11-01");
    assert_eq!(body["to"], "2026-11-30");
    assert_eq!(body["branch_id"], Value::Null);
    assert_eq!(body["opening_balance"], "200.00");
    assert_eq!(
        st_rows(&body),
        vec![
            srow("2026-11-01", "0.00", "500.00", "-300.00"),
            srow("2026-11-10", "1150.00", "0.00", "850.00"),
            srow("2026-11-20", "0.00", "1150.00", "-300.00"),
            srow("2026-11-30", "50.00", "0.00", "-250.00"),
        ]
    );
    assert_eq!(body["total_debit"], "1200.00");
    assert_eq!(body["total_credit"], "1650.00");
    assert_eq!(body["closing_balance"], "-250.00");

    // Memos: the entry memo, or the line's own memo when it has one.
    let memos: Vec<&str> = body["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["memo"].as_str().unwrap())
        .collect();
    assert_eq!(
        memos,
        ["سند قبض", "فاتورة بيع", "عكس فاتورة البيع", "بيان السطر"]
    );
    // Entry ids: the sale and its reversal are both there.
    let ids: Vec<i64> = body["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["entry_id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids[1], m.sale);
    assert_eq!(ids[2], m.reversal);

    // Credit-normal: balance += credit - debit.
    let (status, body) = get(
        &s,
        &format!("/reports/account-statement?account=4100&{WINDOW}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["account"]["kind"], "revenue");
    assert_eq!(body["account"]["normal_side"], "credit");
    assert_eq!(body["opening_balance"], "200.00");
    assert_eq!(
        st_rows(&body),
        vec![
            srow("2026-11-10", "0.00", "1000.00", "1200.00"),
            srow("2026-11-20", "1000.00", "0.00", "200.00"),
            srow("2026-11-30", "0.00", "50.00", "250.00"),
        ]
    );
    assert_eq!(body["total_debit"], "1000.00");
    assert_eq!(body["total_credit"], "1050.00");
    assert_eq!(body["closing_balance"], "250.00");
}

#[sqlx::test(migrations = "../../migrations")]
async fn statement_opening_balance_before_from_date(pool: PgPool) {
    let s = setup(&pool).await;
    statement_activity(&s).await;

    // Window of a single day, the 10th: everything dated before it is the
    // opening balance (200 - 500 = -300), nothing dated after counts.
    let (status, body) = get(
        &s,
        "/reports/account-statement?account=1200&from=2026-11-10&to=2026-11-10",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["opening_balance"], "-300.00");
    assert_eq!(
        st_rows(&body),
        vec![srow("2026-11-10", "1150.00", "0.00", "850.00")]
    );
    assert_eq!(body["closing_balance"], "850.00");

    // `from` on the day of the first entry: that entry is in the window, not
    // in the opening balance; the day after, it is the opening balance.
    let (_, body) = get(
        &s,
        "/reports/account-statement?account=1200&from=2026-10-31&to=2026-10-31",
    )
    .await;
    assert_eq!(body["opening_balance"], "0.00");
    assert_eq!(
        st_rows(&body),
        vec![srow("2026-10-31", "200.00", "0.00", "200.00")]
    );
    let (_, body) = get(
        &s,
        "/reports/account-statement?account=1200&from=2026-11-01&to=2026-11-01",
    )
    .await;
    assert_eq!(body["opening_balance"], "200.00");

    // An empty window still reports the opening and closing balances.
    let (_, body) = get(
        &s,
        "/reports/account-statement?account=1200&from=2026-11-21&to=2026-11-29",
    )
    .await;
    assert_eq!(body["opening_balance"], "-300.00");
    assert_eq!(body["rows"], json!([]));
    assert_eq!(body["total_debit"], "0.00");
    assert_eq!(body["total_credit"], "0.00");
    assert_eq!(body["closing_balance"], "-300.00");

    // An account without any activity.
    let (status, body) = get(
        &s,
        &format!("/reports/account-statement?account=5100&{WINDOW}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["opening_balance"], "0.00");
    assert_eq!(body["closing_balance"], "0.00");
    assert_eq!(body["rows"], json!([]));
}

#[sqlx::test(migrations = "../../migrations")]
async fn reversed_entry_nets_to_zero_in_statement(pool: PgPool) {
    let s = setup(&pool).await;
    let sale = journal(
        &s,
        "2026-11-10",
        None,
        "فاتورة بيع",
        json!([
            { "account": "1200", "debit": "1150.00" },
            { "account": "4100", "credit": "1150.00" },
        ]),
    )
    .await;
    let reversal = reverse(&s, sale, "2026-11-12", "عكس").await;

    for (account, first, second) in [
        // (debit-normal, credit-normal) see the sale and its reversal, in
        // order, and end at zero.
        (
            "1200",
            srow("2026-11-10", "1150.00", "0.00", "1150.00"),
            srow("2026-11-12", "0.00", "1150.00", "0.00"),
        ),
        (
            "4100",
            srow("2026-11-10", "0.00", "1150.00", "1150.00"),
            srow("2026-11-12", "1150.00", "0.00", "0.00"),
        ),
    ] {
        let (status, body) = get(
            &s,
            &format!("/reports/account-statement?account={account}&from=2026-11-01&to=2026-11-30"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(st_rows(&body), vec![first, second]);
        assert_eq!(body["rows"][0]["entry_id"], sale);
        assert_eq!(body["rows"][1]["entry_id"], reversal);
        assert_eq!(body["total_debit"], "1150.00");
        assert_eq!(body["total_credit"], "1150.00");
        assert_eq!(body["closing_balance"], "0.00");
    }

    // Seen from after both: zero opening balance, no rows.
    let (_, body) = get(
        &s,
        "/reports/account-statement?account=1200&from=2026-11-13&to=2026-11-30",
    )
    .await;
    assert_eq!(body["opening_balance"], "0.00");
    assert_eq!(body["rows"], json!([]));
}

#[sqlx::test(migrations = "../../migrations")]
async fn statement_same_day_lines_ordered_by_entry_then_line(pool: PgPool) {
    let s = setup(&pool).await;
    // Two entries on one day, the second one with two lines on the account.
    journal(
        &s,
        "2026-11-10",
        None,
        "الأول",
        json!([
            { "account": "1200", "debit": "10.00" },
            { "account": "4100", "credit": "10.00" },
        ]),
    )
    .await;
    journal(
        &s,
        "2026-11-10",
        None,
        "الثاني",
        json!([
            { "account": "1200", "debit": "20.00" },
            { "account": "4100", "credit": "35.00" },
            { "account": "1200", "credit": "5.00" },
            { "account": "1100", "debit": "20.00" },
        ]),
    )
    .await;
    let (_, body) = get(
        &s,
        &format!("/reports/account-statement?account=1200&{WINDOW}"),
    )
    .await;
    assert_eq!(
        st_rows(&body),
        vec![
            srow("2026-11-10", "10.00", "0.00", "10.00"),
            srow("2026-11-10", "20.00", "0.00", "30.00"),
            srow("2026-11-10", "0.00", "5.00", "25.00"),
        ]
    );
    assert_eq!(body["closing_balance"], "25.00");
}

#[sqlx::test(migrations = "../../migrations")]
async fn statement_branch_filter(pool: PgPool) {
    let s = setup(&pool).await;
    let b2 = second_branch(&pool).await;
    statement_activity(&s).await; // branch 1
    voucher(
        &s,
        "receipt",
        "2026-10-15",
        Some(b2),
        "قبض قديم فرع جدة",
        ("1100", "1200"),
        "30.00",
    )
    .await;
    voucher(
        &s,
        "receipt",
        "2026-11-12",
        Some(b2),
        "قبض فرع جدة",
        ("1100", "1200"),
        "40.00",
    )
    .await;

    // Branch 2 alone: opening -30.00, one row.
    let (status, body) = get(
        &s,
        &format!("/reports/account-statement?account=1200&{WINDOW}&branch_id={b2}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["branch_id"], b2);
    assert_eq!(body["opening_balance"], "-30.00");
    assert_eq!(
        st_rows(&body),
        vec![srow("2026-11-12", "0.00", "40.00", "-70.00")]
    );
    assert_eq!(body["closing_balance"], "-70.00");

    // Branch 1 alone is the branch-1 statement, unaffected by branch 2.
    let (_, body) = get(
        &s,
        &format!("/reports/account-statement?account=1200&{WINDOW}&branch_id=1"),
    )
    .await;
    assert_eq!(body["opening_balance"], "200.00");
    assert_eq!(body["closing_balance"], "-250.00");
    assert_eq!(body["rows"].as_array().unwrap().len(), 4);

    // All branches: both.
    let (_, body) = get(
        &s,
        &format!("/reports/account-statement?account=1200&{WINDOW}"),
    )
    .await;
    assert_eq!(body["opening_balance"], "170.00");
    assert_eq!(body["rows"].as_array().unwrap().len(), 5);
    assert_eq!(body["closing_balance"], "-320.00");
}

#[sqlx::test(migrations = "../../migrations")]
async fn reports_work_for_a_closed_branch(pool: PgPool) {
    let s = setup(&pool).await;
    let b2 = second_branch(&pool).await;
    voucher(
        &s,
        "receipt",
        "2026-11-12",
        Some(b2),
        "قبض فرع جدة",
        ("1100", "1200"),
        "40.00",
    )
    .await;
    sqlx::query("UPDATE branches SET is_active = false WHERE id = $1")
        .bind(b2)
        .execute(&pool)
        .await
        .unwrap();

    let (status, body) = get(&s, &format!("/reports/trial-balance?branch_id={b2}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total_debit"], "40.00");
    let (status, body) = get(
        &s,
        &format!("/reports/account-statement?account=1100&{WINDOW}&branch_id={b2}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["closing_balance"], "40.00");

    // Posting to it is still refused: only reads ignore the flag.
    let (status, body) = send(
        &s.app,
        json_request(
            "POST",
            "/journal",
            Some(&s.token),
            &json!({
                "date": "2026-11-13", "branch_id": b2,
                "lines": [
                    { "account": "1100", "debit": "1.00" },
                    { "account": "1200", "credit": "1.00" },
                ],
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
}

#[sqlx::test(migrations = "../../migrations")]
async fn bad_query_parameters_are_422_with_specific_codes(pool: PgPool) {
    let s = setup(&pool).await;
    statement_activity(&s).await;

    let cases = [
        // Trial balance.
        ("/reports/trial-balance?as_of=2026-02-30", "invalid_date"),
        ("/reports/trial-balance?as_of=2026-1-05", "invalid_date"),
        ("/reports/trial-balance?as_of=", "invalid_date"),
        ("/reports/trial-balance?as_of=yesterday", "invalid_date"),
        (
            "/reports/trial-balance?as_of=2026-11-01&as_of=2026-11-02",
            "invalid_body",
        ),
        ("/reports/trial-balance?branch_id=999", "unknown_branch"),
        ("/reports/trial-balance?branch_id=abc", "unknown_branch"),
        // Account statement.
        (
            "/reports/account-statement?account=9999&from=2026-11-01&to=2026-11-30",
            "unknown_account",
        ),
        (
            "/reports/account-statement?from=2026-11-01&to=2026-11-30",
            "invalid_code",
        ),
        (
            "/reports/account-statement?account=%00&from=2026-11-01&to=2026-11-30",
            "invalid_code",
        ),
        (
            "/reports/account-statement?account=12%000&from=2026-11-01&to=2026-11-30",
            "invalid_code",
        ),
        // Negative, huge and non-numeric branch ids name no branch.
        ("/reports/trial-balance?branch_id=-1", "unknown_branch"),
        (
            "/reports/trial-balance?branch_id=99999999999999999999",
            "unknown_branch",
        ),
        (
            "/reports/account-statement?account=1200&from=2026-11-01&to=2026-11-30&branch_id=-1",
            "unknown_branch",
        ),
        (
            "/reports/account-statement?account=1200&from=2026-11-01&to=2026-11-30&branch_id=99999999999999999999",
            "unknown_branch",
        ),
        (
            "/reports/account-statement?account=%20%20&from=2026-11-01&to=2026-11-30",
            "invalid_code",
        ),
        (
            "/reports/account-statement?account=&from=2026-11-01&to=2026-11-30",
            "invalid_code",
        ),
        (
            "/reports/account-statement?account=123456789012345678901234567890123&from=2026-11-01&to=2026-11-30",
            "invalid_code",
        ),
        (
            "/reports/account-statement?account=1200&from=2026-02-30&to=2026-11-30",
            "invalid_date",
        ),
        (
            "/reports/account-statement?account=1200&from=2026-11-01&to=2026-13-01",
            "invalid_date",
        ),
        (
            "/reports/account-statement?account=1200&to=2026-11-30",
            "invalid_date",
        ),
        (
            "/reports/account-statement?account=1200&from=2026-11-01",
            "invalid_date",
        ),
        (
            "/reports/account-statement?account=1200&from=2026-11-30&to=2026-11-01",
            "invalid_range",
        ),
        (
            "/reports/account-statement?account=1200&from=2026-11-01&to=2026-11-30&branch_id=999",
            "unknown_branch",
        ),
        (
            "/reports/account-statement?account=1200&from=2026-11-01&to=2026-11-30&branch_id=x",
            "unknown_branch",
        ),
        // A group account holds no lines of its own.
        (
            "/reports/account-statement?account=1000&from=2026-11-01&to=2026-11-30",
            "not_postable",
        ),
    ];
    for (uri, code) in cases {
        let (status, body) = get(&s, uri).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{uri}: {body}");
        assert_eq!(body["code"], code, "{uri}: {body}");
        assert!(!body["message_ar"].as_str().unwrap().is_empty());
    }

    // A one-day window (from == to) is a valid range.
    let (status, _) = get(
        &s,
        "/reports/account-statement?account=1200&from=2026-11-01&to=2026-11-01",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // Surrounding whitespace around the code is trimmed.
    let (status, body) = get(
        &s,
        "/reports/account-statement?account=%201200%20&from=2026-11-01&to=2026-11-30",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["account"]["code"], "1200");
}

#[sqlx::test(migrations = "../../migrations")]
async fn forbidden_without_reports_read_403_audited(pool: PgPool) {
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

    // A bad query parameter with no permission is a 403, not a 422.
    let uris = [
        "/reports/trial-balance",
        "/reports/trial-balance?as_of=not-a-date&branch_id=zzz",
        "/reports/account-statement?account=1200&from=2026-11-01&to=2026-11-30",
        "/reports/account-statement?from=garbage&to=2026-11-01&account=%20",
        "/reports/account-statement",
    ];
    for uri in uris {
        let (status, body) = send(
            &s.app,
            Request::get(uri)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
        assert_eq!(body["code"], "forbidden");
    }

    let denied: Vec<(Option<i64>, Value)> = sqlx::query_as(
        "SELECT user_id, details FROM audit_log WHERE action = 'auth.forbidden' ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(denied.len(), uris.len());
    for (user, details) in denied {
        assert_eq!(user, Some(clerk));
        assert_eq!(details, json!({ "permission": "reports.read" }));
    }
    // Reads write nothing else.
    assert_eq!(count_audit(&pool, "journal.post").await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn admin_and_accountant_can_read_reports(pool: PgPool) {
    let s = setup(&pool).await;
    create_user(&pool, "sara", "s-pass-123", "admin", true).await;
    let admin = login_token(&s.app, "sara", "s-pass-123").await;
    for token in [&s.token, &admin] {
        for uri in [
            "/reports/trial-balance",
            "/reports/account-statement?account=1200&from=2026-11-01&to=2026-11-30",
        ] {
            let (status, body) = send(
                &s.app,
                Request::get(uri)
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        }
    }
    // Reads do not audit anything.
    assert_eq!(count_audit(&pool, "auth.forbidden").await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn unauthenticated_401(pool: PgPool) {
    let s = setup(&pool).await;
    for uri in [
        "/reports/trial-balance",
        "/reports/account-statement?account=1200&from=2026-11-01&to=2026-11-30",
        "/reports/trial-balance?as_of=bad",
    ] {
        let (status, body) = send(
            &s.app,
            Request::get(uri).body(axum::body::Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}: {body}");
        assert_eq!(body["code"], "unauthorized");
    }
    // A bad token is also a 401.
    let (status, _) = send(
        &s.app,
        Request::get("/reports/trial-balance")
            .header(header::AUTHORIZATION, "Bearer nope")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// Two balanced entries of about 9e18 halalas each on 1200/4100 (inserted
/// directly: the posting API caps nothing, but the amounts are absurd).
async fn insert_huge_entries(pool: &PgPool) {
    let mut tx = pool.begin().await.unwrap();
    for date in ["2026-11-05", "2026-11-06"] {
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO journal_entries (entry_date, branch_id, created_by)
             VALUES ($1::date, 1, (SELECT id FROM users LIMIT 1)) RETURNING id",
        )
        .bind(date)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO journal_lines (entry_id, line_no, account_id, debit_halalas, credit_halalas)
             SELECT $1, 1, (SELECT id FROM accounts WHERE code = '1200'), 9000000000000000000, 0
             UNION ALL
             SELECT $1, 2, (SELECT id FROM accounts WHERE code = '4100'), 0, 9000000000000000000",
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
}

#[sqlx::test(migrations = "../../migrations")]
async fn overflow_is_a_422_not_a_panic(pool: PgPool) {
    let s = setup(&pool).await;
    insert_huge_entries(&pool).await;

    // The running balance of 1200 passes i64::MAX on the second row.
    let (status, body) = get(
        &s,
        &format!("/reports/account-statement?account=1200&{WINDOW}"),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "amount_overflow");
    // So does an opening balance of both.
    let (status, body) = get(
        &s,
        "/reports/account-statement?account=1200&from=2026-12-01&to=2026-12-31",
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "amount_overflow");
    // The trial balance cannot add the two sides up either.
    let (status, body) = get(&s, "/reports/trial-balance").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "amount_overflow");
    // One of the two entries is fine.
    let (status, body) = get(&s, "/reports/trial-balance?as_of=2026-11-05").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total_debit"], "90000000000000000.00");
}

/// Inserts one balanced two-line entry directly (bypassing the API, so the
/// amounts and the count are not limited by it).
async fn insert_raw_entry(pool: &PgPool, date: &str, debit: &str, credit: &str, halalas: i64) {
    sqlx::query(
        "WITH e AS (
             INSERT INTO journal_entries (entry_date, branch_id, created_by)
             VALUES ($1::date, 1, (SELECT id FROM users LIMIT 1)) RETURNING id)
         INSERT INTO journal_lines (entry_id, line_no, account_id, debit_halalas, credit_halalas)
         SELECT e.id, 1, (SELECT id FROM accounts WHERE code = $2), $4, 0 FROM e
         UNION ALL
         SELECT e.id, 2, (SELECT id FROM accounts WHERE code = $3), 0, $4 FROM e",
    )
    .bind(date)
    .bind(debit)
    .bind(credit)
    .bind(halalas)
    .execute(pool)
    .await
    .unwrap();
}

/// The opening balance is the net of the lines, computed by the database:
/// gross debits and credits that each overflow i64 but net to zero are fine.
#[sqlx::test(migrations = "../../migrations")]
async fn opening_balance_uses_the_net_not_the_gross_sums(pool: PgPool) {
    let s = setup(&pool).await;
    for _ in 0..2 {
        insert_raw_entry(
            &pool,
            "2026-10-05",
            "1200",
            "4100",
            9_000_000_000_000_000_000,
        )
        .await;
        insert_raw_entry(
            &pool,
            "2026-10-06",
            "4100",
            "1200",
            9_000_000_000_000_000_000,
        )
        .await;
    }
    insert_raw_entry(&pool, "2026-11-10", "1200", "4100", 12_345).await;

    let (status, body) = get(
        &s,
        &format!("/reports/account-statement?account=1200&{WINDOW}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["opening_balance"], "0.00");
    assert_eq!(body["closing_balance"], "123.45");
    // The credit-normal side negates the same net.
    let (status, body) = get(
        &s,
        &format!("/reports/account-statement?account=4100&{WINDOW}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["opening_balance"], "0.00");
    assert_eq!(body["closing_balance"], "123.45");
}

#[sqlx::test(migrations = "../../migrations")]
async fn expense_and_liability_statements_have_exact_halalas(pool: PgPool) {
    let s = setup(&pool).await;
    // Opening (October): expense 300.00 owed to the supplier.
    journal(
        &s,
        "2026-10-15",
        None,
        "مصروف مستحق",
        json!([
            { "account": "5100", "debit": "300.00" },
            { "account": "2100", "credit": "300.00" },
        ]),
    )
    .await;
    journal(
        &s,
        "2026-11-05",
        None,
        "مصروف نقدي",
        json!([
            { "account": "5100", "debit": "125.50" },
            { "account": "1100", "credit": "125.50" },
        ]),
    )
    .await;
    journal(
        &s,
        "2026-11-20",
        None,
        "سداد المورد",
        json!([
            { "account": "2100", "debit": "100.25" },
            { "account": "1100", "credit": "100.25" },
        ]),
    )
    .await;
    journal(
        &s,
        "2026-11-25",
        None,
        "استرداد مصروف",
        json!([
            { "account": "1100", "debit": "20.00" },
            { "account": "5100", "credit": "20.00" },
        ]),
    )
    .await;

    // Expense: debit-normal.
    let (status, body) = get(
        &s,
        &format!("/reports/account-statement?account=5100&{WINDOW}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["account"]["kind"], "expense");
    assert_eq!(body["account"]["normal_side"], "debit");
    assert_eq!(body["opening_balance"], "300.00");
    assert_eq!(
        st_rows(&body),
        vec![
            srow("2026-11-05", "125.50", "0.00", "425.50"),
            srow("2026-11-25", "0.00", "20.00", "405.50"),
        ]
    );
    assert_eq!(body["total_debit"], "125.50");
    assert_eq!(body["total_credit"], "20.00");
    assert_eq!(body["closing_balance"], "405.50");

    // Liability: credit-normal, so a payment (debit) reduces it.
    let (status, body) = get(
        &s,
        &format!("/reports/account-statement?account=2100&{WINDOW}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["account"]["kind"], "liability");
    assert_eq!(body["account"]["normal_side"], "credit");
    assert_eq!(body["opening_balance"], "300.00");
    assert_eq!(
        st_rows(&body),
        vec![srow("2026-11-20", "100.25", "0.00", "199.75")]
    );
    assert_eq!(body["total_debit"], "100.25");
    assert_eq!(body["total_credit"], "0.00");
    assert_eq!(body["closing_balance"], "199.75");
}

/// The statement is capped at 20,000 rows (inserted directly: 20,001 entries
/// through the API would take minutes). Exactly 20,000 is returned; one more
/// is a 422 and the query itself is limited, not loaded and counted.
#[sqlx::test(migrations = "../../migrations")]
async fn statement_row_cap(pool: PgPool) {
    let s = setup(&pool).await;
    let fill = |n: i64| {
        sqlx::query(
            "WITH e AS (
                 INSERT INTO journal_entries (entry_date, branch_id, created_by)
                 SELECT '2026-11-10', 1, (SELECT id FROM users LIMIT 1)
                 FROM generate_series(1, $1) RETURNING id)
             INSERT INTO journal_lines
                 (entry_id, line_no, account_id, debit_halalas, credit_halalas)
             SELECT e.id, 1, (SELECT id FROM accounts WHERE code = '1100'), 100, 0 FROM e
             UNION ALL
             SELECT e.id, 2, (SELECT id FROM accounts WHERE code = '4100'), 0, 100 FROM e",
        )
        .bind(n)
        .execute(&pool)
    };
    fill(20_000).await.unwrap();

    let uri = format!("/reports/account-statement?account=1100&{WINDOW}");
    let (status, body) = get(&s, &uri).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["rows"].as_array().unwrap().len(), 20_000);
    assert_eq!(body["closing_balance"], "20000.00");

    fill(1).await.unwrap();
    let (status, body) = get(&s, &uri).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "too_many_rows");
    assert!(!body["message_ar"].as_str().unwrap().is_empty());
    // A narrower window of the same account still works.
    let (status, _) = get(
        &s,
        "/reports/account-statement?account=1100&from=2026-11-11&to=2026-11-30",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}
