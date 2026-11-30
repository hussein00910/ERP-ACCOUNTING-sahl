//! HTTP-level tests of the general ledger report. Money assertions use exact
//! JSON money strings. The scenario: capital on 2026-01-01, a credit sale on
//! 2026-02-10 and rent on 2026-03-05.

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

const WINDOW: &str = "from=2026-02-01&to=2026-03-31";

fn codes(body: &Value) -> Vec<&str> {
    body["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["account"]["code"].as_str().unwrap())
        .collect()
}

/// The ledger entry of one account.
fn account<'a>(body: &'a Value, code: &str) -> &'a Value {
    body["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["account"]["code"] == code)
        .unwrap_or_else(|| panic!("account {code} not listed: {body}"))
}

#[sqlx::test(migrations = "../../migrations")]
async fn ledger_lists_each_active_account_with_running_balance(pool: PgPool) {
    let s = setup(&pool).await;
    let (_, sale, rent) = scenario(&s).await;

    let (status, body) = get(&s, &format!("/reports/general-ledger?{WINDOW}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["from"], "2026-02-01");
    assert_eq!(body["to"], "2026-03-31");
    assert_eq!(body["branch_id"], Value::Null);
    assert_eq!(body["account_from"], Value::Null);
    assert_eq!(body["account_to"], Value::Null);
    // Every account with lines in the window or an opening balance, by code.
    assert_eq!(
        codes(&body),
        ["1100", "1200", "2100", "3100", "4100", "5100"]
    );

    // 1100: opening 50000.00, one credit of 300.00.
    let cash = account(&body, "1100");
    assert_eq!(
        cash["account"],
        json!({
            "id": cash["account"]["id"],
            "code": "1100",
            "name_ar": "الصندوق",
            "kind": "asset",
            "normal_side": "debit",
        })
    );
    assert_eq!(cash["opening_balance"], "50000.00");
    assert_eq!(
        cash["rows"],
        json!([{
            "entry_id": rent,
            "date": "2026-03-05",
            "memo": "إيجار",
            "debit": "0.00",
            "credit": "300.00",
            "running_balance": "49700.00",
        }])
    );
    assert_eq!(cash["total_debit"], "0.00");
    assert_eq!(cash["total_credit"], "300.00");
    assert_eq!(cash["closing_balance"], "49700.00");

    // 1200: opening 0.00, one debit of 1150.00.
    let receivables = account(&body, "1200");
    assert_eq!(receivables["opening_balance"], "0.00");
    assert_eq!(
        receivables["rows"],
        json!([{
            "entry_id": sale,
            "date": "2026-02-10",
            "memo": "فاتورة بيع آجلة",
            "debit": "1150.00",
            "credit": "0.00",
            "running_balance": "1150.00",
        }])
    );
    assert_eq!(receivables["total_debit"], "1150.00");
    assert_eq!(receivables["total_credit"], "0.00");
    assert_eq!(receivables["closing_balance"], "1150.00");

    // 3100: listed only because of its opening balance (credit-normal).
    let capital = account(&body, "3100");
    assert_eq!(capital["account"]["normal_side"], "credit");
    assert_eq!(capital["opening_balance"], "50000.00");
    assert_eq!(capital["rows"], json!([]));
    assert_eq!(capital["total_debit"], "0.00");
    assert_eq!(capital["total_credit"], "0.00");
    assert_eq!(capital["closing_balance"], "50000.00");

    // Credit-normal accounts move up with credits.
    let sales = account(&body, "4100");
    assert_eq!(sales["opening_balance"], "0.00");
    assert_eq!(sales["rows"][0]["running_balance"], "1000.00");
    assert_eq!(sales["closing_balance"], "1000.00");
    let vat = account(&body, "2100");
    assert_eq!(vat["closing_balance"], "150.00");
    let rent_account = account(&body, "5100");
    assert_eq!(rent_account["total_debit"], "300.00");
    assert_eq!(rent_account["closing_balance"], "300.00");

    // A window before everything lists only what is dated inside it.
    let (_, early) = get(&s, "/reports/general-ledger?from=2026-01-01&to=2026-01-31").await;
    assert_eq!(codes(&early), ["1100", "3100"]);
    assert_eq!(account(&early, "1100")["opening_balance"], "0.00");
    assert_eq!(account(&early, "1100")["closing_balance"], "50000.00");

    // A window after everything lists every account with a balance carried
    // forward, without rows.
    let (_, late) = get(&s, "/reports/general-ledger?from=2026-04-01&to=2026-04-30").await;
    assert_eq!(
        codes(&late),
        ["1100", "1200", "2100", "3100", "4100", "5100"]
    );
    for a in late["accounts"].as_array().unwrap() {
        assert_eq!(a["rows"], json!([]));
        assert_eq!(a["opening_balance"], a["closing_balance"]);
    }
    assert_eq!(account(&late, "1100")["closing_balance"], "49700.00");
}

#[sqlx::test(migrations = "../../migrations")]
async fn ledger_account_range_narrows(pool: PgPool) {
    let s = setup(&pool).await;
    scenario(&s).await;

    let (status, body) = get(
        &s,
        &format!("/reports/general-ledger?{WINDOW}&account_from=4100&account_to=5100"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(codes(&body), ["4100", "5100"]);
    assert_eq!(body["account_from"], "4100");
    assert_eq!(body["account_to"], "5100");

    // The bounds are inclusive and either one may be given alone.
    let (_, only_from) = get(
        &s,
        &format!("/reports/general-ledger?{WINDOW}&account_from=3100"),
    )
    .await;
    assert_eq!(codes(&only_from), ["3100", "4100", "5100"]);
    assert_eq!(only_from["account_to"], Value::Null);
    let (_, only_to) = get(
        &s,
        &format!("/reports/general-ledger?{WINDOW}&account_to=1200"),
    )
    .await;
    assert_eq!(codes(&only_to), ["1100", "1200"]);
    // One account: from == to.
    let (_, one) = get(
        &s,
        &format!("/reports/general-ledger?{WINDOW}&account_from=1100&account_to=1100"),
    )
    .await;
    assert_eq!(codes(&one), ["1100"]);
    // The range does not change the opening balance of an account in it.
    assert_eq!(account(&one, "1100")["opening_balance"], "50000.00");
    // Bounds need not be existing accounts; surrounding spaces are trimmed.
    let (_, between) = get(
        &s,
        &format!("/reports/general-ledger?{WINDOW}&account_from=%201150%20&account_to=3000"),
    )
    .await;
    assert_eq!(codes(&between), ["1200", "2100"]);
    assert_eq!(between["account_from"], "1150");
}

#[sqlx::test(migrations = "../../migrations")]
async fn ledger_branch_filter(pool: PgPool) {
    let s = setup(&pool).await;
    scenario(&s).await;
    let branch2 = second_branch(&pool).await;
    // Branch 2: before the window (opening) and inside it.
    journal(
        &s,
        "2026-01-15",
        Some(branch2),
        "فرع جدة: رأس مال",
        json!([
            { "account": "1100", "debit": "700.00" },
            { "account": "3100", "credit": "700.00" },
        ]),
    )
    .await;
    journal(
        &s,
        "2026-02-20",
        Some(branch2),
        "فرع جدة: إيجار",
        json!([
            { "account": "5100", "debit": "20.00" },
            { "account": "1100", "credit": "20.00" },
        ]),
    )
    .await;

    // Branch 1 only: unchanged by branch 2.
    let (status, body) = get(&s, &format!("/reports/general-ledger?{WINDOW}&branch_id=1")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["branch_id"], 1);
    assert_eq!(account(&body, "1100")["opening_balance"], "50000.00");
    assert_eq!(account(&body, "1100")["closing_balance"], "49700.00");
    assert_eq!(account(&body, "1100")["rows"].as_array().unwrap().len(), 1);

    // Branch 2 only.
    let (status, body) = get(
        &s,
        &format!("/reports/general-ledger?{WINDOW}&branch_id={branch2}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["branch_id"], branch2);
    assert_eq!(codes(&body), ["1100", "3100", "5100"]);
    let cash = account(&body, "1100");
    assert_eq!(cash["opening_balance"], "700.00");
    assert_eq!(cash["rows"].as_array().unwrap().len(), 1);
    assert_eq!(cash["rows"][0]["memo"], "فرع جدة: إيجار");
    assert_eq!(cash["closing_balance"], "680.00");
    assert_eq!(account(&body, "3100")["closing_balance"], "700.00");

    // All branches together.
    let (_, all) = get(&s, &format!("/reports/general-ledger?{WINDOW}")).await;
    assert_eq!(account(&all, "1100")["opening_balance"], "50700.00");
    assert_eq!(account(&all, "1100")["closing_balance"], "50380.00");
    assert_eq!(account(&all, "1100")["rows"].as_array().unwrap().len(), 2);
}

#[sqlx::test(migrations = "../../migrations")]
async fn ledger_reversed_entry_nets_to_zero(pool: PgPool) {
    let s = setup(&pool).await;
    let (_, sale, _) = scenario(&s).await;
    let reversal = post_ok(
        &s,
        &format!("/journal/{sale}/reverse"),
        json!({ "date": "2026-03-10", "memo": "عكس الفاتورة" }),
    )
    .await;

    // Both the sale and its reversal are in the window, in order, and the
    // accounts end at zero.
    let (status, body) = get(&s, &format!("/reports/general-ledger?{WINDOW}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for (code, first, second) in [
        ("1200", "1150.00", "0.00"),
        ("4100", "1000.00", "0.00"),
        ("2100", "150.00", "0.00"),
    ] {
        let a = account(&body, code);
        assert_eq!(a["rows"].as_array().unwrap().len(), 2, "{code}");
        assert_eq!(a["rows"][0]["entry_id"], sale);
        assert_eq!(a["rows"][0]["running_balance"], first);
        assert_eq!(a["rows"][1]["entry_id"], reversal);
        assert_eq!(a["rows"][1]["running_balance"], second);
        assert_eq!(a["total_debit"], a["total_credit"]);
        assert_eq!(a["closing_balance"], "0.00");
    }

    // Seen from after both, those accounts have nothing: not listed.
    let (_, after) = get(&s, "/reports/general-ledger?from=2026-03-11&to=2026-03-31").await;
    assert_eq!(codes(&after), ["1100", "3100", "5100"]);
}

/// Inserts `entries` balanced two-line entries (1100/4100, 1.00 each) dated
/// 2026-02-10 directly (the API would take minutes).
async fn fill(pool: &PgPool, entries: i64) {
    sqlx::query(
        "WITH e AS (
             INSERT INTO journal_entries (entry_date, branch_id, created_by)
             SELECT '2026-02-10', 1, (SELECT id FROM users LIMIT 1)
             FROM generate_series(1, $1) RETURNING id)
         INSERT INTO journal_lines
             (entry_id, line_no, account_id, debit_halalas, credit_halalas)
         SELECT e.id, 1, (SELECT id FROM accounts WHERE code = '1100'), 100, 0 FROM e
         UNION ALL
         SELECT e.id, 2, (SELECT id FROM accounts WHERE code = '4100'), 0, 100 FROM e",
    )
    .bind(entries)
    .execute(pool)
    .await
    .unwrap();
}

/// The cap counts the lines of all accounts together: 10,000 entries are
/// exactly 20,000 lines and fine, one more entry tips it over.
#[sqlx::test(migrations = "../../migrations")]
async fn ledger_too_many_rows_422(pool: PgPool) {
    let s = setup(&pool).await;
    fill(&pool, 10_000).await;

    let uri = format!("/reports/general-ledger?{WINDOW}");
    let (status, body) = get(&s, &uri).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(codes(&body), ["1100", "4100"]);
    assert_eq!(
        account(&body, "1100")["rows"].as_array().unwrap().len(),
        10_000
    );
    assert_eq!(account(&body, "1100")["closing_balance"], "10000.00");
    assert_eq!(account(&body, "4100")["closing_balance"], "10000.00");

    fill(&pool, 1).await;
    let (status, body) = get(&s, &uri).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "too_many_rows");
    assert!(!body["message_ar"].as_str().unwrap().is_empty());
    // A narrower window or account range still works.
    let (status, _) = get(&s, "/reports/general-ledger?from=2026-02-11&to=2026-03-31").await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = get(&s, &format!("{uri}&account_from=1100&account_to=1100")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        account(&body, "1100")["rows"].as_array().unwrap().len(),
        10_001
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn ledger_missing_or_bad_dates_422(pool: PgPool) {
    let s = setup(&pool).await;
    scenario(&s).await;

    let cases = [
        ("/reports/general-ledger", "invalid_date"),
        ("/reports/general-ledger?from=2026-02-01", "invalid_date"),
        ("/reports/general-ledger?to=2026-03-31", "invalid_date"),
        (
            "/reports/general-ledger?from=&to=2026-03-31",
            "invalid_date",
        ),
        (
            "/reports/general-ledger?from=2026-02-30&to=2026-03-31",
            "invalid_date",
        ),
        (
            "/reports/general-ledger?from=2026-2-01&to=2026-03-31",
            "invalid_date",
        ),
        (
            "/reports/general-ledger?from=2026-02-01&to=yesterday",
            "invalid_date",
        ),
        (
            "/reports/general-ledger?from=2026-03-31&to=2026-02-01",
            "invalid_range",
        ),
        // Malformed query string: a repeated parameter.
        (
            "/reports/general-ledger?from=2026-02-01&from=2026-02-02&to=2026-03-31",
            "invalid_body",
        ),
    ];
    for (uri, code) in cases {
        let (status, body) = get(&s, uri).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{uri}: {body}");
        assert_eq!(body["code"], code, "{uri}: {body}");
        assert!(!body["message_ar"].as_str().unwrap().is_empty());
    }

    // A one-day window is a valid range.
    let (status, body) = get(&s, "/reports/general-ledger?from=2026-02-10&to=2026-02-10").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(codes(&body), ["1100", "1200", "2100", "3100", "4100"]);
}

#[sqlx::test(migrations = "../../migrations")]
async fn ledger_bad_account_range_422(pool: PgPool) {
    let s = setup(&pool).await;
    scenario(&s).await;

    let cases = [
        ("account_from=", "invalid_code"),
        ("account_to=", "invalid_code"),
        ("account_from=%20%20", "invalid_code"),
        ("account_from=%00", "invalid_code"),
        ("account_to=12%000", "invalid_code"),
        (
            "account_from=123456789012345678901234567890123",
            "invalid_code",
        ),
        ("account_from=5100&account_to=4100", "invalid_range"),
        // Bytewise (COLLATE "C"), like the trial balance: "10" < "9".
        ("account_from=9&account_to=10", "invalid_range"),
    ];
    for (params, code) in cases {
        let uri = format!("/reports/general-ledger?{WINDOW}&{params}");
        let (status, body) = get(&s, &uri).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{uri}: {body}");
        assert_eq!(body["code"], code, "{uri}: {body}");
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn ledger_unknown_branch_422(pool: PgPool) {
    let s = setup(&pool).await;
    scenario(&s).await;
    for branch in ["999", "abc", "-1", "99999999999999999999"] {
        let uri = format!("/reports/general-ledger?{WINDOW}&branch_id={branch}");
        let (status, body) = get(&s, &uri).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{uri}: {body}");
        assert_eq!(body["code"], "unknown_branch", "{uri}: {body}");
    }
    // A closed branch stays readable.
    let branch2 = second_branch(&pool).await;
    sqlx::query("UPDATE branches SET is_active = false WHERE id = $1")
        .bind(branch2)
        .execute(&pool)
        .await
        .unwrap();
    let (status, body) = get(
        &s,
        &format!("/reports/general-ledger?{WINDOW}&branch_id={branch2}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accounts"], json!([]));
}

#[sqlx::test(migrations = "../../migrations")]
async fn ledger_without_permission_403_audited_even_with_bad_query(pool: PgPool) {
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
        "/reports/general-ledger",
        "/reports/general-ledger?from=2026-02-01&to=2026-03-31",
        "/reports/general-ledger?from=garbage&to=2026-03-31&account_from=%20&branch_id=zzz",
        "/reports/general-ledger?from=2026-02-01&from=2026-02-02",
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
        Request::get("/reports/general-ledger?from=2026-02-01&to=2026-03-31")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrations = "../../migrations")]
async fn ledger_empty_books_200_empty_accounts(pool: PgPool) {
    let s = setup(&pool).await;
    let (status, body) = get(&s, &format!("/reports/general-ledger?{WINDOW}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "from": "2026-02-01",
            "to": "2026-03-31",
            "branch_id": null,
            "account_from": null,
            "account_to": null,
            "accounts": [],
        })
    );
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

const HUGE: i64 = 9_000_000_000_000_000_000;

/// Totals beyond `i64` halalas are a 422 `amount_overflow`, never a wrap or a
/// panic: a running balance inside the window and an opening balance alike.
#[sqlx::test(migrations = "../../migrations")]
async fn ledger_overflow_is_a_422_not_a_panic(pool: PgPool) {
    let s = setup(&pool).await;
    insert_raw_entry(&pool, "2026-02-10", "1200", "4100", HUGE).await;
    insert_raw_entry(&pool, "2026-02-11", "1200", "4100", HUGE).await;

    // (a) The running balance passes i64::MAX on the second line.
    let (status, body) = get(&s, &format!("/reports/general-ledger?{WINDOW}")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "amount_overflow");

    // (b) The same lines as an opening balance (net debit of 1.8e19).
    let (status, body) = get(&s, "/reports/general-ledger?from=2026-03-01&to=2026-03-31").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "amount_overflow");

    // An opening balance of 9e18 plus the second line overflows too.
    let (status, body) = get(&s, "/reports/general-ledger?from=2026-02-11&to=2026-02-11").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "amount_overflow");
    // Either entry alone fits (9e18 halalas on both sides).
    let (status, body) = get(&s, "/reports/general-ledger?from=2026-02-10&to=2026-02-10").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        account(&body, "1200")["closing_balance"],
        "90000000000000000.00"
    );
    assert_eq!(
        account(&body, "4100")["closing_balance"],
        "90000000000000000.00"
    );
}

/// Opening balances are the net of the earlier lines, computed by the
/// database: gross debits and credits that each overflow `i64` but net out are
/// fine, and an account that nets to zero is not listed.
#[sqlx::test(migrations = "../../migrations")]
async fn ledger_opening_uses_the_net_not_the_gross_sums(pool: PgPool) {
    let s = setup(&pool).await;
    for _ in 0..2 {
        // 1200 (debit-normal) and 4100 (credit-normal): gross debits and credits of 1.8e19 each.
        insert_raw_entry(&pool, "2026-01-05", "1200", "4100", HUGE).await;
        insert_raw_entry(&pool, "2026-01-06", "4100", "1200", HUGE).await;
        // 1100 and 3100 net to exactly zero.
        insert_raw_entry(&pool, "2026-01-07", "1100", "3100", HUGE).await;
        insert_raw_entry(&pool, "2026-01-08", "3100", "1100", HUGE).await;
    }
    insert_raw_entry(&pool, "2026-01-10", "1200", "4100", 12_345).await;
    insert_raw_entry(&pool, "2026-02-10", "1200", "4100", 500).await;

    let (status, body) = get(&s, &format!("/reports/general-ledger?{WINDOW}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // 1100 and 3100 have no net opening balance and no lines: not listed.
    assert_eq!(codes(&body), ["1200", "4100"]);
    for code in ["1200", "4100"] {
        let a = account(&body, code);
        assert_eq!(a["opening_balance"], "123.45", "{code}");
        assert_eq!(a["rows"].as_array().unwrap().len(), 1, "{code}");
        assert_eq!(a["rows"][0]["running_balance"], "128.45", "{code}");
        assert_eq!(a["closing_balance"], "128.45", "{code}");
    }
    assert_eq!(account(&body, "1200")["total_debit"], "5.00");
    assert_eq!(account(&body, "4100")["total_credit"], "5.00");
}
