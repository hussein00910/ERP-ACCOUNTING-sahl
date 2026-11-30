use axum::http::StatusCode;
use erp_server::{AppState, router};
use serde_json::{Value, json};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};

mod common;
use common::{count_audit, create_user, json_request, login_token, send};

struct Setup {
    app: axum::Router,
    /// Token of `huda`, an accountant (journal.post).
    token: String,
    user_id: i64,
}

/// Cash and bank are leaves under assets; customers and suppliers are the
/// usual counter accounts; the last group cannot be posted to.
async fn seed_chart(pool: &PgPool) {
    for (code, name, kind, parent, postable) in [
        ("1000", "الأصول", "asset", None, false),
        ("1100", "الصندوق", "asset", Some("1000"), true),
        ("1110", "البنك", "asset", Some("1000"), true),
        ("1200", "العملاء", "asset", Some("1000"), true),
        ("2000", "الخصوم", "liability", None, false),
        ("2100", "الموردون", "liability", Some("2000"), true),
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

/// Receipt of 500.00: cash 1100 against customers 1200.
fn voucher_body() -> Value {
    json!({
        "date": "2026-11-30",
        "memo": "سند قبض من العميل",
        "cash_account": "1100",
        "counter_account": "1200",
        "amount": "500.00",
    })
}

async fn post_voucher(s: &Setup, kind: &str, body: &Value) -> (StatusCode, Value) {
    send(
        &s.app,
        json_request("POST", &format!("/vouchers/{kind}"), Some(&s.token), body),
    )
    .await
}

async fn entry_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM journal_entries")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Asserts a 422 with the given code and that nothing was written, nor any
/// voucher number consumed.
async fn assert_rejected(pool: &PgPool, (status, body): (StatusCode, Value), code: &str) {
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], code, "{body}");
    assert!(!body["message_ar"].as_str().unwrap().is_empty());
    assert_eq!(entry_count(pool).await, 0);
    assert_eq!(count_audit(pool, "journal.post").await, 0);
    assert_eq!(last_nos(pool).await, (0, 0));
}

/// (receipt, payment) last allocated numbers.
async fn last_nos(pool: &PgPool) -> (i64, i64) {
    let rows: Vec<(String, i64)> =
        sqlx::query_as("SELECT kind, last_no FROM voucher_sequences ORDER BY kind")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(
        rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
        ["payment", "receipt"]
    );
    (rows[1].1, rows[0].1)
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

/// (source_type, source_id, created_by, memo, branch code) of an entry.
async fn entry_row(pool: &PgPool, id: i64) -> (String, Option<i64>, Option<i64>, String, String) {
    sqlx::query_as(
        "SELECT e.source_type, e.source_id, e.created_by, e.memo, b.code
         FROM journal_entries e JOIN branches b ON b.id = e.branch_id
         WHERE e.id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn receipt_posts_cash_debit(pool: PgPool) {
    let s = setup(&pool).await;
    let (status, body) = post_voucher(&s, "receipt", &voucher_body()).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["voucher_no"], 1);
    let id = body["id"].as_i64().unwrap();

    assert_eq!(
        lines_of(&pool, id).await,
        vec![
            (1, "1100".to_string(), 50_000, 0),
            (2, "1200".to_string(), 0, 50_000),
        ]
    );
    assert_eq!(
        entry_row(&pool, id).await,
        (
            "receipt_voucher".to_string(),
            Some(1),
            Some(s.user_id),
            "سند قبض من العميل".to_string(),
            "01".to_string(),
        )
    );
    assert_eq!(last_nos(&pool).await, (1, 0));

    let audited: Vec<(Option<i64>, String, Option<i64>, Value)> = sqlx::query_as(
        "SELECT user_id, target_type, target_id, details FROM audit_log
         WHERE action = 'journal.post'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(audited.len(), 1);
    assert_eq!(
        (audited[0].0, audited[0].1.as_str(), audited[0].2),
        (Some(s.user_id), "journal_entry", Some(id))
    );
    assert_eq!(audited[0].3["source_type"], "receipt_voucher");
    assert_eq!(audited[0].3["source_id"], 1);
    assert_eq!(audited[0].3["total"], "500.00");
}

#[sqlx::test(migrations = "../../migrations")]
async fn payment_posts_cash_credit(pool: PgPool) {
    let s = setup(&pool).await;
    let mut body = voucher_body();
    body["counter_account"] = json!("2100");
    body["amount"] = json!("1234.56");
    body["memo"] = json!("سند صرف للمورد");
    let (status, created) = post_voucher(&s, "payment", &body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["voucher_no"], 1);
    let id = created["id"].as_i64().unwrap();

    assert_eq!(
        lines_of(&pool, id).await,
        vec![
            (1, "2100".to_string(), 123_456, 0),
            (2, "1100".to_string(), 0, 123_456),
        ]
    );
    assert_eq!(
        entry_row(&pool, id).await,
        (
            "payment_voucher".to_string(),
            Some(1),
            Some(s.user_id),
            "سند صرف للمورد".to_string(),
            "01".to_string(),
        )
    );
    assert_eq!(last_nos(&pool).await, (0, 1));
    assert_eq!(count_audit(&pool, "journal.post").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn trial_balance_nets_after_receipt_and_payment(pool: PgPool) {
    let s = setup(&pool).await;
    // Receive 500.00 from customers, then pay 200.00 to a supplier, both in cash.
    let (status, body) = post_voucher(&s, "receipt", &voucher_body()).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let mut pay = voucher_body();
    pay["counter_account"] = json!("2100");
    pay["amount"] = json!("200");
    let (status, body) = post_voucher(&s, "payment", &pay).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let tb: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT code, debit_balance_halalas::bigint, credit_balance_halalas::bigint
         FROM trial_balance ORDER BY code",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        tb,
        vec![
            ("1100".to_string(), 30_000, 0), // cash: +500 - 200
            ("1200".to_string(), 0, 50_000),
            ("2100".to_string(), 20_000, 0),
        ]
    );
    let debit: i64 = tb.iter().map(|r| r.1).sum();
    let credit: i64 = tb.iter().map(|r| r.2).sum();
    assert_eq!(debit, credit);
}

#[sqlx::test(migrations = "../../migrations")]
async fn zero_amount_422(pool: PgPool) {
    let s = setup(&pool).await;
    for zero in ["0", "0.00", "0.0", "-0.00"] {
        let mut body = voucher_body();
        body["amount"] = json!(zero);
        for kind in ["receipt", "payment"] {
            assert_rejected(&pool, post_voucher(&s, kind, &body).await, "zero_amount").await;
        }
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn bad_amounts_422(pool: PgPool) {
    let s = setup(&pool).await;
    for bad in [
        "-5",
        "-0.01",
        "10.999",
        "",
        "abc",
        "1e3",
        "+5",
        "99999999999999999999",
    ] {
        let mut body = voucher_body();
        body["amount"] = json!(bad);
        assert_rejected(
            &pool,
            post_voucher(&s, "receipt", &body).await,
            "invalid_amount",
        )
        .await;
    }
    // A JSON number instead of a string, or a missing amount, is a bad body.
    let mut body = voucher_body();
    body["amount"] = json!(10);
    assert_rejected(
        &pool,
        post_voucher(&s, "receipt", &body).await,
        "invalid_body",
    )
    .await;
    body.as_object_mut().unwrap().remove("amount");
    assert_rejected(
        &pool,
        post_voucher(&s, "receipt", &body).await,
        "invalid_body",
    )
    .await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn same_account_422(pool: PgPool) {
    let s = setup(&pool).await;
    let mut body = voucher_body();
    body["counter_account"] = json!("1100");
    for kind in ["receipt", "payment"] {
        assert_rejected(&pool, post_voucher(&s, kind, &body).await, "same_account").await;
    }
    // Surrounding whitespace does not make them different accounts.
    body["counter_account"] = json!(" 1100 ");
    assert_rejected(
        &pool,
        post_voucher(&s, "receipt", &body).await,
        "same_account",
    )
    .await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn typo_field_is_invalid_body(pool: PgPool) {
    let s = setup(&pool).await;
    let mut body = voucher_body();
    body.as_object_mut().unwrap().remove("amount");
    body["ammount"] = json!("500.00");
    assert_rejected(
        &pool,
        post_voucher(&s, "receipt", &body).await,
        "invalid_body",
    )
    .await;
    // An extra unknown field next to a complete body is rejected too.
    let mut body = voucher_body();
    body["note"] = json!("x");
    assert_rejected(
        &pool,
        post_voucher(&s, "payment", &body).await,
        "invalid_body",
    )
    .await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn invalid_date_422(pool: PgPool) {
    let s = setup(&pool).await;
    for bad in ["2026-02-30", "2026-1-5", "", "abc", "2026/11/30"] {
        let mut body = voucher_body();
        body["date"] = json!(bad);
        assert_rejected(
            &pool,
            post_voucher(&s, "receipt", &body).await,
            "invalid_date",
        )
        .await;
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn text_hygiene_422(pool: PgPool) {
    let s = setup(&pool).await;

    let mut body = voucher_body();
    body["memo"] = json!("a\u{0}b");
    assert_rejected(
        &pool,
        post_voucher(&s, "receipt", &body).await,
        "invalid_memo",
    )
    .await;
    body["memo"] = json!("م".repeat(501));
    assert_rejected(
        &pool,
        post_voucher(&s, "receipt", &body).await,
        "invalid_memo",
    )
    .await;

    for field in ["cash_account", "counter_account"] {
        let mut body = voucher_body();
        body[field] = json!("12\u{0}00");
        assert_rejected(
            &pool,
            post_voucher(&s, "receipt", &body).await,
            "invalid_code",
        )
        .await;
        body[field] = json!("9".repeat(33));
        assert_rejected(
            &pool,
            post_voucher(&s, "payment", &body).await,
            "invalid_code",
        )
        .await;
    }

    // Surrounding whitespace is trimmed; a missing memo is allowed.
    let mut body = voucher_body();
    body["cash_account"] = json!(" 1100 ");
    body["memo"] = json!(format!(" {} ", "م".repeat(500)));
    let (status, created) = post_voucher(&s, "receipt", &body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let mut body = voucher_body();
    body.as_object_mut().unwrap().remove("memo");
    let (status, created) = post_voucher(&s, "receipt", &body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["voucher_no"], 2);
    let (.., memo, _) = entry_row(&pool, created["id"].as_i64().unwrap()).await;
    assert_eq!(memo, "");
}

#[sqlx::test(migrations = "../../migrations")]
async fn unknown_and_group_accounts_422(pool: PgPool) {
    let s = setup(&pool).await;
    for field in ["cash_account", "counter_account"] {
        let mut body = voucher_body();
        body[field] = json!("9999");
        assert_rejected(
            &pool,
            post_voucher(&s, "receipt", &body).await,
            "unknown_account",
        )
        .await;
        let mut body = voucher_body();
        body[field] = json!("1000");
        assert_rejected(
            &pool,
            post_voucher(&s, "payment", &body).await,
            "not_postable",
        )
        .await;
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn unknown_or_inactive_branch_422(pool: PgPool) {
    let s = setup(&pool).await;
    for bad in [999_999, -1] {
        let mut body = voucher_body();
        body["branch_id"] = json!(bad);
        assert_rejected(
            &pool,
            post_voucher(&s, "receipt", &body).await,
            "unknown_branch",
        )
        .await;
    }
    let inactive: i64 = sqlx::query_scalar(
        "INSERT INTO branches (code, name_ar, is_active) VALUES ('09', 'فرع مغلق', false)
         RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let mut body = voucher_body();
    body["branch_id"] = json!(inactive);
    assert_rejected(
        &pool,
        post_voucher(&s, "payment", &body).await,
        "unknown_branch",
    )
    .await;

    // An active explicit branch is honoured.
    let active: i64 = sqlx::query_scalar(
        "INSERT INTO branches (code, name_ar) VALUES ('02', 'فرع جدة') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    body["branch_id"] = json!(active);
    let (status, created) = post_voucher(&s, "payment", &body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let (.., branch) = entry_row(&pool, created["id"].as_i64().unwrap()).await;
    assert_eq!(branch, "02");
}

#[sqlx::test(migrations = "../../migrations")]
async fn numbers_are_per_kind_and_failures_consume_none(pool: PgPool) {
    let s = setup(&pool).await;

    let (status, body) = post_voucher(&s, "receipt", &voucher_body()).await;
    assert_eq!(
        (status, &body["voucher_no"]),
        (StatusCode::CREATED, &json!(1))
    );

    // A voucher that fails (unknown account) must not use up number 2.
    let mut bad = voucher_body();
    bad["counter_account"] = json!("9999");
    let (status, body) = post_voucher(&s, "receipt", &bad).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(last_nos(&pool).await, (1, 0));

    let (status, body) = post_voucher(&s, "receipt", &voucher_body()).await;
    assert_eq!(
        (status, &body["voucher_no"]),
        (StatusCode::CREATED, &json!(2))
    );

    // Payments count independently of receipts.
    let (status, body) = post_voucher(&s, "payment", &voucher_body()).await;
    assert_eq!(
        (status, &body["voucher_no"]),
        (StatusCode::CREATED, &json!(1))
    );
    let (status, body) = post_voucher(&s, "payment", &voucher_body()).await;
    assert_eq!(
        (status, &body["voucher_no"]),
        (StatusCode::CREATED, &json!(2))
    );
    let (status, body) = post_voucher(&s, "receipt", &voucher_body()).await;
    assert_eq!(
        (status, &body["voucher_no"]),
        (StatusCode::CREATED, &json!(3))
    );

    assert_eq!(last_nos(&pool).await, (3, 2));
    assert_eq!(entry_count(&pool).await, 5);
    assert_eq!(count_audit(&pool, "journal.post").await, 5);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_rolled_back_voucher_releases_its_number(pool: PgPool) {
    let s = setup(&pool).await;
    // A number taken inside a transaction that rolls back is handed out again.
    let mut tx = pool.begin().await.unwrap();
    let n: i64 = sqlx::query_scalar(
        "UPDATE voucher_sequences SET last_no = last_no + 1 WHERE kind = 'receipt'
         RETURNING last_no",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(n, 1);
    tx.rollback().await.unwrap();
    assert_eq!(last_nos(&pool).await, (0, 0));

    let (status, body) = post_voucher(&s, "receipt", &voucher_body()).await;
    assert_eq!(
        (status, &body["voucher_no"]),
        (StatusCode::CREATED, &json!(1))
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn voucher_numbers_cannot_repeat(pool: PgPool) {
    let s = setup(&pool).await;
    let (status, body) = post_voucher(&s, "receipt", &voucher_body()).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // The backstop index: a second entry with the same (voucher type, number)
    // is refused by the database even if the sequence were bypassed.
    let dup = sqlx::query(
        "INSERT INTO journal_entries (entry_date, branch_id, source_type, source_id, created_by)
         VALUES ('2026-11-30', 1, 'receipt_voucher', 1, $1)",
    )
    .bind(s.user_id)
    .execute(&pool)
    .await
    .unwrap_err();
    assert_eq!(
        dup.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("23505")
    );
    // Other source types may share source ids freely. (Unbalanced rows are
    // fine here: the transaction is never committed.)
    let mut tx = pool.begin().await.unwrap();
    for _ in 0..2 {
        sqlx::query(
            "INSERT INTO journal_entries (entry_date, branch_id, source_type, source_id, created_by)
             VALUES ('2026-11-30', 1, 'manual', 1, $1)",
        )
        .bind(s.user_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn voucher_entry_can_be_reversed(pool: PgPool) {
    let s = setup(&pool).await;
    let (_, body) = post_voucher(&s, "receipt", &voucher_body()).await;
    let id = body["id"].as_i64().unwrap();
    let (status, reversed) = send(
        &s.app,
        json_request(
            "POST",
            &format!("/journal/{id}/reverse"),
            Some(&s.token),
            &json!({ "date": "2026-12-01" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{reversed}");
    // The reversal is not a voucher: it consumed no voucher number.
    assert_eq!(last_nos(&pool).await, (1, 0));
    let net: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM trial_balance WHERE debit_balance_halalas <> 0
            OR credit_balance_halalas <> 0",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(net, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn voucher_numbers_increase_without_gaps_under_concurrency(
    pool_opts: PgPoolOptions,
    conn_opts: PgConnectOptions,
) {
    let pool = pool_opts
        .max_connections(10)
        .connect_with(conn_opts)
        .await
        .unwrap();
    let s = setup(&pool).await;

    const N: usize = 20;
    let mut tasks = Vec::new();
    for i in 0..N {
        let app = s.app.clone();
        let token = s.token.clone();
        let mut body = voucher_body();
        body["amount"] = json!(format!("{}.00", i + 1));
        tasks.push(tokio::spawn(async move {
            send(
                &app,
                json_request("POST", "/vouchers/receipt", Some(&token), &body),
            )
            .await
        }));
    }
    let mut numbers = Vec::new();
    for task in tasks {
        let (status, body) = task.await.unwrap();
        assert_eq!(status, StatusCode::CREATED, "{body}");
        numbers.push(body["voucher_no"].as_i64().unwrap());
    }
    numbers.sort_unstable();
    let expected: Vec<i64> = (1..=N as i64).collect();
    assert_eq!(numbers, expected, "numbers must be exactly 1..={N}");

    // The stored source ids agree with what the clients were told.
    let stored: Vec<i64> = sqlx::query_scalar(
        "SELECT source_id FROM journal_entries WHERE source_type = 'receipt_voucher'
         ORDER BY source_id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(stored, expected);
    assert_eq!(last_nos(&pool).await, (N as i64, 0));
    assert_eq!(count_audit(&pool, "journal.post").await, N as i64);
}

#[sqlx::test(migrations = "../../migrations")]
async fn forbidden_without_permission_403_audited(pool: PgPool) {
    let s = setup(&pool).await;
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

    // Authorization runs before body parsing, so a malformed body is a 403 too.
    for kind in ["receipt", "payment"] {
        for body in [voucher_body(), json!({ "nonsense": true })] {
            let (status, response) = send(
                &s.app,
                json_request("POST", &format!("/vouchers/{kind}"), Some(&token), &body),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{response}");
            assert_eq!(response["code"], "forbidden");
        }
    }
    let denied: Vec<(Option<i64>, Value)> = sqlx::query_as(
        "SELECT user_id, details FROM audit_log WHERE action = 'auth.forbidden' ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        denied,
        vec![(Some(viewer), json!({ "permission": "journal.post" })); 4]
    );
    assert_eq!(entry_count(&pool).await, 0);
    assert_eq!(last_nos(&pool).await, (0, 0));
}

#[sqlx::test(migrations = "../../migrations")]
async fn unauthenticated_401(pool: PgPool) {
    let s = setup(&pool).await;
    for kind in ["receipt", "payment"] {
        let (status, body) = send(
            &s.app,
            json_request("POST", &format!("/vouchers/{kind}"), None, &voucher_body()),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    }
    assert_eq!(entry_count(&pool).await, 0);
    assert_eq!(last_nos(&pool).await, (0, 0));
}

#[sqlx::test(migrations = "../../migrations")]
async fn voucher_dates_are_limited_to_2000_through_2100(pool: PgPool) {
    let s = setup(&pool).await;
    for kind in ["receipt", "payment"] {
        for bad in ["0026-11-30", "2101-01-01"] {
            let mut body = voucher_body();
            body["date"] = json!(bad);
            assert_rejected(
                &pool,
                post_voucher(&s, kind, &body).await,
                "date_out_of_range",
            )
            .await;
        }
    }
    for (n, good) in ["2000-01-01", "2100-12-31"].into_iter().enumerate() {
        let mut body = voucher_body();
        body["date"] = json!(good);
        let (status, response) = post_voucher(&s, "receipt", &body).await;
        assert_eq!(status, StatusCode::CREATED, "{good}: {response}");
        assert_eq!(response["voucher_no"], n as i64 + 1);
    }
}
