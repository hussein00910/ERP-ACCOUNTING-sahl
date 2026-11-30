//! HTTP-level tests of the income statement. Money assertions use exact JSON
//! money strings. The scenario: capital on 2026-01-01, a credit sale on
//! 2026-02-10 (revenue 1000.00, VAT 150.00) and rent on 2026-03-05 (300.00).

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

/// Inserts one account under the account with code `parent` (if any).
async fn add_account(
    pool: &PgPool,
    code: &str,
    name: &str,
    kind: &str,
    parent: Option<&str>,
    postable: bool,
) {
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

/// `1000` group asset -> `1100` Cash, `1200` Receivables; `2000` group
/// liability -> `2100` VAT payable; `3000` group equity -> `3100` Capital;
/// `4000` group revenue -> `4100` Sales; `5000` group expense -> `5100` Rent.
async fn seed_chart(pool: &PgPool) {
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
        add_account(pool, code, name, kind, parent, postable).await;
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

/// The shared scenario; returns the ids of the three entries.
async fn scenario(s: &Setup) -> (i64, i64, i64) {
    let capital = journal(
        s,
        "2026-01-01",
        None,
        "رأس المال",
        json!([
            { "account": "1100", "debit": "50000.00" },
            { "account": "3100", "credit": "50000.00" },
        ]),
    )
    .await;
    let sale = journal(
        s,
        "2026-02-10",
        None,
        "فاتورة بيع آجلة",
        json!([
            { "account": "1200", "debit": "1150.00" },
            { "account": "4100", "credit": "1000.00" },
            { "account": "2100", "credit": "150.00" },
        ]),
    )
    .await;
    let rent = journal(
        s,
        "2026-03-05",
        None,
        "إيجار",
        json!([
            { "account": "5100", "debit": "300.00" },
            { "account": "1100", "credit": "300.00" },
        ]),
    )
    .await;
    (capital, sale, rent)
}

const Q1: &str = "from=2026-01-01&to=2026-03-31";

/// `(code, depth, postable, amount)` of every row of a section.
fn rows(section: &Value) -> Vec<(String, u64, bool, String)> {
    section["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["code"].as_str().unwrap().to_string(),
                r["depth"].as_u64().unwrap(),
                r["postable"].as_bool().unwrap(),
                r["amount"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn row(code: &str, depth: u64, postable: bool, amount: &str) -> (String, u64, bool, String) {
    (code.to_string(), depth, postable, amount.to_string())
}

#[sqlx::test(migrations = "../../migrations")]
async fn income_statement_q1(pool: PgPool) {
    let s = setup(&pool).await;
    scenario(&s).await;

    let (status, body) = get(&s, &format!("/reports/income-statement?{Q1}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "from": "2026-01-01",
            "to": "2026-03-31",
            "branch_id": null,
            "revenue": {
                "rows": [
                    { "code": "4000", "name_ar": "الإيرادات", "depth": 0,
                      "postable": false, "amount": "1000.00" },
                    { "code": "4100", "name_ar": "المبيعات", "depth": 1,
                      "postable": true, "amount": "1000.00" },
                ],
                "total": "1000.00",
            },
            "expenses": {
                "rows": [
                    { "code": "5000", "name_ar": "المصروفات", "depth": 0,
                      "postable": false, "amount": "300.00" },
                    { "code": "5100", "name_ar": "الإيجار", "depth": 1,
                      "postable": true, "amount": "300.00" },
                ],
                "total": "300.00",
            },
            "net_income": "700.00",
        })
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn income_statement_february_only(pool: PgPool) {
    let s = setup(&pool).await;
    scenario(&s).await;

    let (status, body) = get(
        &s,
        "/reports/income-statement?from=2026-02-01&to=2026-02-28",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["revenue"]["total"], "1000.00");
    // Rent is dated in March but is still listed, at zero.
    assert_eq!(
        rows(&body["expenses"]),
        [row("5000", 0, false, "0.00"), row("5100", 1, true, "0.00")]
    );
    assert_eq!(body["expenses"]["total"], "0.00");
    assert_eq!(body["net_income"], "1000.00");

    // The range is inclusive on both ends: the one day of the sale.
    let (_, one_day) = get(
        &s,
        "/reports/income-statement?from=2026-02-10&to=2026-02-10",
    )
    .await;
    assert_eq!(one_day["net_income"], "1000.00");
    let (_, day_before) = get(
        &s,
        "/reports/income-statement?from=2026-02-09&to=2026-02-09",
    )
    .await;
    assert_eq!(day_before["net_income"], "0.00");
    let (_, day_after) = get(
        &s,
        "/reports/income-statement?from=2026-02-11&to=2026-02-11",
    )
    .await;
    assert_eq!(day_after["net_income"], "0.00");
}

#[sqlx::test(migrations = "../../migrations")]
async fn income_statement_only_revenue_and_expense_kinds(pool: PgPool) {
    let s = setup(&pool).await;
    scenario(&s).await;

    // Assets, liabilities and equity move in the window but never appear.
    let (_, body) = get(&s, &format!("/reports/income-statement?{Q1}")).await;
    let codes: Vec<String> = ["revenue", "expenses"]
        .iter()
        .flat_map(|section| rows(&body[*section]))
        .map(|r| r.0)
        .collect();
    assert_eq!(codes, ["4000", "4100", "5000", "5100"]);
    assert_eq!(body.as_object().unwrap().len(), 6);
}

#[sqlx::test(migrations = "../../migrations")]
async fn income_statement_loss_is_negative(pool: PgPool) {
    let s = setup(&pool).await;
    scenario(&s).await;

    // March alone has only the rent: a loss of 300.00.
    let (status, body) = get(
        &s,
        "/reports/income-statement?from=2026-03-01&to=2026-03-31",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["revenue"]["total"], "0.00");
    assert_eq!(body["expenses"]["total"], "300.00");
    assert_eq!(body["net_income"], "-300.00");

    // Expenses above revenue over the whole quarter.
    journal(
        &s,
        "2026-03-20",
        None,
        "إيجار إضافي",
        json!([
            { "account": "5100", "debit": "5000.00" },
            { "account": "1100", "credit": "5000.00" },
        ]),
    )
    .await;
    let (_, body) = get(&s, &format!("/reports/income-statement?{Q1}")).await;
    assert_eq!(body["revenue"]["total"], "1000.00");
    assert_eq!(body["expenses"]["total"], "5300.00");
    assert_eq!(body["net_income"], "-4300.00");
}

#[sqlx::test(migrations = "../../migrations")]
async fn income_statement_rollup_three_levels(pool: PgPool) {
    let s = setup(&pool).await;
    add_account(
        &pool,
        "4200",
        "إيرادات الخدمات",
        "revenue",
        Some("4000"),
        false,
    )
    .await;
    add_account(&pool, "4210", "صيانة", "revenue", Some("4200"), true).await;
    add_account(&pool, "4220", "استشارات", "revenue", Some("4200"), true).await;
    // Of the kind but without lines: a postable leaf, and a group with no
    // children at all. Both are listed at zero.
    add_account(&pool, "4300", "إيرادات أخرى", "revenue", Some("4000"), true).await;
    add_account(&pool, "4400", "مجموعة فارغة", "revenue", None, false).await;
    add_account(
        &pool,
        "5200",
        "مصروفات إدارية",
        "expense",
        Some("5000"),
        false,
    )
    .await;
    add_account(&pool, "5210", "قرطاسية", "expense", Some("5200"), true).await;
    scenario(&s).await;
    journal(
        &s,
        "2026-03-01",
        None,
        "خدمات",
        json!([
            { "account": "1100", "debit": "250.00" },
            { "account": "4210", "credit": "200.00" },
            { "account": "4220", "credit": "50.00" },
        ]),
    )
    .await;
    journal(
        &s,
        "2026-03-02",
        None,
        "قرطاسية",
        json!([
            { "account": "5210", "debit": "40.25" },
            { "account": "1100", "credit": "40.25" },
        ]),
    )
    .await;

    let (status, body) = get(&s, &format!("/reports/income-statement?{Q1}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Depth-first, siblings by code, each group the sum of its descendants.
    assert_eq!(
        rows(&body["revenue"]),
        [
            row("4000", 0, false, "1250.00"),
            row("4100", 1, true, "1000.00"),
            row("4200", 1, false, "250.00"),
            row("4210", 2, true, "200.00"),
            row("4220", 2, true, "50.00"),
            row("4300", 1, true, "0.00"),
            row("4400", 0, false, "0.00"),
        ]
    );
    assert_eq!(body["revenue"]["total"], "1250.00");
    assert_eq!(
        rows(&body["expenses"]),
        [
            row("5000", 0, false, "340.25"),
            row("5100", 1, true, "300.00"),
            row("5200", 1, false, "40.25"),
            row("5210", 2, true, "40.25"),
        ]
    );
    // The total counts every account once (the roots), not the rolled rows.
    assert_eq!(body["expenses"]["total"], "340.25");
    assert_eq!(body["net_income"], "909.75");
}

#[sqlx::test(migrations = "../../migrations")]
async fn income_statement_reversal_nets_to_zero(pool: PgPool) {
    let s = setup(&pool).await;
    let (_, sale, _) = scenario(&s).await;
    post_ok(
        &s,
        &format!("/journal/{sale}/reverse"),
        json!({ "date": "2026-03-10", "memo": "عكس الفاتورة" }),
    )
    .await;

    // The sale and its reversal are both inside the quarter.
    let (status, body) = get(&s, &format!("/reports/income-statement?{Q1}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        rows(&body["revenue"]),
        [row("4000", 0, false, "0.00"), row("4100", 1, true, "0.00")]
    );
    assert_eq!(body["revenue"]["total"], "0.00");
    assert_eq!(body["net_income"], "-300.00");

    // The reversal alone debits the revenue account: negative revenue.
    let (_, after) = get(
        &s,
        "/reports/income-statement?from=2026-03-10&to=2026-03-31",
    )
    .await;
    assert_eq!(
        rows(&after["revenue"]),
        [
            row("4000", 0, false, "-1000.00"),
            row("4100", 1, true, "-1000.00")
        ]
    );
    assert_eq!(after["revenue"]["total"], "-1000.00");
    assert_eq!(after["net_income"], "-1000.00");
}

#[sqlx::test(migrations = "../../migrations")]
async fn income_statement_branch_filter(pool: PgPool) {
    let s = setup(&pool).await;
    scenario(&s).await;
    let branch2 = second_branch(&pool).await;
    journal(
        &s,
        "2026-02-20",
        Some(branch2),
        "فرع جدة: مبيعات",
        json!([
            { "account": "1100", "debit": "200.00" },
            { "account": "4100", "credit": "200.00" },
        ]),
    )
    .await;
    journal(
        &s,
        "2026-02-21",
        Some(branch2),
        "فرع جدة: إيجار",
        json!([
            { "account": "5100", "debit": "20.00" },
            { "account": "1100", "credit": "20.00" },
        ]),
    )
    .await;

    // Branch 1 only: unchanged by branch 2.
    let (status, body) = get(&s, &format!("/reports/income-statement?{Q1}&branch_id=1")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["branch_id"], 1);
    assert_eq!(body["revenue"]["total"], "1000.00");
    assert_eq!(body["expenses"]["total"], "300.00");
    assert_eq!(body["net_income"], "700.00");

    // Branch 2 only.
    let (status, body) = get(
        &s,
        &format!("/reports/income-statement?{Q1}&branch_id={branch2}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["branch_id"], branch2);
    assert_eq!(body["revenue"]["total"], "200.00");
    assert_eq!(body["expenses"]["total"], "20.00");
    assert_eq!(body["net_income"], "180.00");
    assert_eq!(
        rows(&body["revenue"]),
        [
            row("4000", 0, false, "200.00"),
            row("4100", 1, true, "200.00")
        ]
    );

    // All branches together.
    let (_, all) = get(&s, &format!("/reports/income-statement?{Q1}")).await;
    assert_eq!(all["revenue"]["total"], "1200.00");
    assert_eq!(all["expenses"]["total"], "320.00");
    assert_eq!(all["net_income"], "880.00");

    // A closed branch stays readable; an unknown one is a 422.
    sqlx::query("UPDATE branches SET is_active = false WHERE id = $1")
        .bind(branch2)
        .execute(&pool)
        .await
        .unwrap();
    let (status, body) = get(
        &s,
        &format!("/reports/income-statement?{Q1}&branch_id={branch2}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["net_income"], "180.00");
}

/// Inserts one balanced two-line entry directly (bypassing the API, so the
/// amounts are not limited by it): debit `debit_code`, credit `credit_code`.
async fn insert_raw_entry(
    pool: &PgPool,
    date: &str,
    debit_code: &str,
    credit_code: &str,
    halalas: i64,
) {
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
    .bind(debit_code)
    .bind(credit_code)
    .bind(halalas)
    .execute(pool)
    .await
    .unwrap();
}

/// `i64::MAX / 2 + 1` halalas: two of them are exactly 2^63.
const HALF: i64 = i64::MAX / 2 + 1;
/// 9e18 halalas: fits on its own, two do not.
const HUGE: i64 = 9_000_000_000_000_000_000;

fn assert_overflow(status: StatusCode, body: &Value) {
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "amount_overflow", "{body}");
    assert!(!body["message_ar"].as_str().unwrap().is_empty());
}

/// Every place a total can leave `i64` halalas is a 422 `amount_overflow`.
/// Each case has a control that differs only by what is needed to fit.
#[sqlx::test(migrations = "../../migrations")]
async fn income_statement_overflow_422(pool: PgPool) {
    let s = setup(&pool).await;

    // (a) Negating a credit-normal balance. Two credits of 2^62 on the same
    // revenue account make the database's debit-minus-credit exactly
    // -2^63, which is `i64::MIN` and so still parses; the revenue amount
    // 2^63 does not fit, which only the checked negation catches.
    insert_raw_entry(&pool, "2026-02-10", "1100", "4100", HALF).await;
    let uri = |from: &str, to: &str| format!("/reports/income-statement?from={from}&to={to}");
    // Control: one such credit is 46116860184273879.04 of revenue.
    let (status, body) = get(&s, &uri("2026-02-10", "2026-02-10")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["revenue"]["total"], "46116860184273879.04");
    assert_eq!(body["net_income"], "46116860184273879.04");
    insert_raw_entry(&pool, "2026-02-11", "1100", "4100", HALF).await;
    let (status, body) = get(&s, &uri("2026-02-10", "2026-02-11")).await;
    assert_overflow(status, &body);
    // Each entry alone still fits.
    let (status, body) = get(&s, &uri("2026-02-11", "2026-02-11")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["revenue"]["total"], "46116860184273879.04");

    // (b) The database's own sum does not fit `i64` (2 x 9e18 credits).
    insert_raw_entry(&pool, "2026-03-01", "1100", "4100", HUGE).await;
    insert_raw_entry(&pool, "2026-03-02", "1100", "4100", HUGE).await;
    let (status, body) = get(&s, &uri("2026-03-01", "2026-03-02")).await;
    assert_overflow(status, &body);
    let (status, body) = get(&s, &uri("2026-03-01", "2026-03-01")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["revenue"]["total"], "90000000000000000.00");

    // (c) Every account fits but a group's roll-up does not: two sibling
    // revenue accounts of 2^62 each.
    add_account(&pool, "4200", "الخدمات", "revenue", Some("4000"), true).await;
    insert_raw_entry(&pool, "2026-04-01", "1100", "4100", HALF).await;
    let (status, body) = get(&s, &uri("2026-04-01", "2026-04-01")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["revenue"]["total"], "46116860184273879.04");
    insert_raw_entry(&pool, "2026-04-02", "1100", "4200", HALF).await;
    let (status, body) = get(&s, &uri("2026-04-01", "2026-04-02")).await;
    assert_overflow(status, &body);

    // (d) Revenue and expenses each fit, the net does not: revenue of 9e18
    // against expenses of -9e18 (a credit to an expense account).
    insert_raw_entry(&pool, "2026-05-01", "1100", "4100", HUGE).await;
    let (status, body) = get(&s, &uri("2026-05-01", "2026-05-01")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["net_income"], "90000000000000000.00");
    insert_raw_entry(&pool, "2026-05-02", "1100", "5100", HUGE).await;
    let (status, body) = get(&s, &uri("2026-05-02", "2026-05-02")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["expenses"]["total"], "-90000000000000000.00");
    assert_eq!(body["net_income"], "90000000000000000.00");
    let (status, body) = get(&s, &uri("2026-05-01", "2026-05-02")).await;
    assert_overflow(status, &body);
}

#[sqlx::test(migrations = "../../migrations")]
async fn income_statement_bad_params_422(pool: PgPool) {
    let s = setup(&pool).await;
    scenario(&s).await;

    let cases = [
        ("/reports/income-statement", "invalid_date"),
        ("/reports/income-statement?from=2026-01-01", "invalid_date"),
        ("/reports/income-statement?to=2026-03-31", "invalid_date"),
        (
            "/reports/income-statement?from=&to=2026-03-31",
            "invalid_date",
        ),
        (
            "/reports/income-statement?from=2026-02-30&to=2026-03-31",
            "invalid_date",
        ),
        (
            "/reports/income-statement?from=2026-01-01&to=yesterday",
            "invalid_date",
        ),
        (
            "/reports/income-statement?from=2026-03-31&to=2026-01-01",
            "invalid_range",
        ),
        // Malformed query string: a repeated parameter.
        (
            "/reports/income-statement?from=2026-01-01&from=2026-01-02&to=2026-03-31",
            "invalid_body",
        ),
    ];
    for (uri, code) in cases {
        let (status, body) = get(&s, uri).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{uri}: {body}");
        assert_eq!(body["code"], code, "{uri}: {body}");
        assert!(!body["message_ar"].as_str().unwrap().is_empty());
    }

    for branch in ["999", "abc", "-1", "99999999999999999999"] {
        let uri = format!("/reports/income-statement?{Q1}&branch_id={branch}");
        let (status, body) = get(&s, &uri).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{uri}: {body}");
        assert_eq!(body["code"], "unknown_branch", "{uri}: {body}");
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn income_statement_without_permission_403_audited(pool: PgPool) {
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

    // Even a malformed query is a 403 first.
    let uris = [
        "/reports/income-statement",
        "/reports/income-statement?from=2026-01-01&to=2026-03-31",
        "/reports/income-statement?from=garbage&to=2026-03-31&branch_id=zzz",
        "/reports/income-statement?from=2026-01-01&from=2026-01-02",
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
    assert_eq!(count_audit(&pool, "journal.post").await, 0);

    // No token at all is a 401.
    let (status, _) = send(
        &s.app,
        Request::get(format!("/reports/income-statement?{Q1}"))
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrations = "../../migrations")]
async fn income_statement_empty_books_200(pool: PgPool) {
    let s = setup(&pool).await;
    let (status, body) = get(&s, &format!("/reports/income-statement?{Q1}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // No entries at all: every revenue and expense account is still listed.
    assert_eq!(
        body,
        json!({
            "from": "2026-01-01",
            "to": "2026-03-31",
            "branch_id": null,
            "revenue": {
                "rows": [
                    { "code": "4000", "name_ar": "الإيرادات", "depth": 0,
                      "postable": false, "amount": "0.00" },
                    { "code": "4100", "name_ar": "المبيعات", "depth": 1,
                      "postable": true, "amount": "0.00" },
                ],
                "total": "0.00",
            },
            "expenses": {
                "rows": [
                    { "code": "5000", "name_ar": "المصروفات", "depth": 0,
                      "postable": false, "amount": "0.00" },
                    { "code": "5100", "name_ar": "الإيجار", "depth": 1,
                      "postable": true, "amount": "0.00" },
                ],
                "total": "0.00",
            },
            "net_income": "0.00",
        })
    );
}
