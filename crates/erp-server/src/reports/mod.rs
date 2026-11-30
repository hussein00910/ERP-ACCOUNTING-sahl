//! Read-only reports: trial balance, account statement, general ledger, income statement
//! and balance sheet. Later reports follow the same rules.
//!
//! Every report requires `reports.read`, checked with [`AuthUser::authorize`] before
//! any query parameter is looked at (so a missing permission is a 403 even
//! for a malformed query, and the denial is audited). Reads write nothing.
//!
//! Money is summed by PostgreSQL (`SUM` of `BIGINT` is `NUMERIC`, so it cannot
//! overflow there) and read back as text; everything that must fit `i64`
//! halalas is then parsed and added with checked arithmetic, and a total that
//! does not fit is a 422 `amount_overflow`, never a wrap or a panic.
//!
//! Reversed entries stay in the books: the original and its reversal are
//! both reported, and they net to zero together.
//!
//! The trial balance and the account statement can also be downloaded as a
//! PDF or Excel file (`format`, `lang`); see [`export`] for the rules.

use axum::{
    extract::{Query, State, rejection::QueryRejection},
    response::Response,
};
use erp_core::{Date, Money, Side};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};

use crate::{
    accounts::parse_kind,
    auth::AuthUser,
    error::ApiError,
    journal::{parse_code, parse_date},
    state::AppState,
};

mod export;
mod financial;
mod ledger;

use export::{Report, parse_export};

pub use financial::{balance_sheet, income_statement};
pub use ledger::general_ledger;

/// Permission needed by every report.
const READ_PERMISSION: &str = "reports.read";

const OVERFLOW: ApiError = ApiError::Unprocessable("amount_overflow");

/// Most lines one account statement returns, and also the most lines the
/// general ledger returns over all its accounts together. A window with more
/// is a 422 `too_many_rows` (narrow the dates or the accounts); the query
/// reads at most one more than this, so a huge window is never loaded whole.
/// Keep in step with the Arabic message for `too_many_rows` in `error.rs`.
pub(crate) const MAX_STATEMENT_ROWS: usize = 20_000;

/// The `LIMIT` of a statement query: one more than the cap, so that a window
/// over it is noticed without being loaded whole.
fn fetch_limit() -> Result<i64, ApiError> {
    i64::try_from(MAX_STATEMENT_ROWS + 1).map_err(|_| ApiError::Internal)
}

/// One journal line of a statement: `(entry id, date, memo, debit, credit)`.
type StatementLine = (i64, String, String, i64, i64);

/// Starts a transaction that sees one consistent snapshot, so the opening
/// balance and the lines of a statement always agree.
async fn read_tx(pool: &PgPool) -> Result<Transaction<'static, Postgres>, ApiError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

/// Parses a halala amount PostgreSQL produced as text (an integral
/// `NUMERIC`). Anything outside `i64` is an overflow.
fn parse_halalas(text: &str) -> Result<Money, ApiError> {
    text.parse::<i64>()
        .map(Money::from_halalas)
        .map_err(|_| OVERFLOW)
}

/// Narrows an exact (`i128`) total to `i64` halalas. A total that is beyond
/// `i64` is a 422 `amount_overflow`; the sums that make it up may be anything,
/// so the answer does not depend on the order they were added in.
fn exact_total(sum: i128) -> Result<Money, ApiError> {
    i64::try_from(sum)
        .map(Money::from_halalas)
        .map_err(|_| OVERFLOW)
}

/// A net (debit minus credit) balance measured on the account's normal side:
/// as is for a debit-normal account, negated for a credit-normal one (`i64::MIN`
/// has no negative, which is an overflow).
fn on_normal_side(side: Side, net: Money) -> Result<Money, ApiError> {
    match side {
        Side::Debit => Ok(net),
        Side::Credit => net.checked_neg().ok_or(OVERFLOW),
    }
}

/// The `normal_side` value of the JSON reports.
fn side_name(side: Side) -> &'static str {
    match side {
        Side::Debit => "debit",
        Side::Credit => "credit",
    }
}

/// Parses the optional `branch_id` filter. A value that is not an integer
/// cannot name a branch.
fn parse_branch_id(raw: Option<&str>) -> Result<Option<i64>, ApiError> {
    raw.map(|s| {
        s.parse::<i64>()
            .map_err(|_| ApiError::Unprocessable("unknown_branch"))
    })
    .transpose()
}

/// Checks that a branch exists. Unlike posting, reading ignores `is_active`:
/// reports on a closed branch must keep working.
async fn ensure_branch_exists(
    tx: &mut Transaction<'_, Postgres>,
    branch: Option<i64>,
) -> Result<(), ApiError> {
    let Some(id) = branch else {
        return Ok(());
    };
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM branches WHERE id = $1)")
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    if exists {
        Ok(())
    } else {
        Err(ApiError::Unprocessable("unknown_branch"))
    }
}

/// A malformed query string (not a bad value: those have specific codes).
fn query_rejected(rejection: &QueryRejection) -> ApiError {
    tracing::debug!(error = %rejection, "rejected query string");
    ApiError::Unprocessable("invalid_body")
}

#[derive(Deserialize)]
pub struct TrialBalanceQuery {
    branch_id: Option<String>,
    /// `YYYY-MM-DD`: only entries dated on or before it count.
    as_of: Option<String>,
    /// `json` (default), `pdf` or `xlsx`.
    format: Option<String>,
    /// `ar` (default) or `en`; only used for files.
    lang: Option<String>,
}

/// `GET /reports/trial-balance?branch_id=&as_of=`: the net balance of every
/// account that has journal lines, on its debit or credit side, sorted by
/// account code. Accounts without any line are omitted (an account whose
/// lines net to zero is listed with 0.00 on both sides).
pub async fn trial_balance(
    user: AuthUser,
    State(state): State<AppState>,
    // Extracted as a Result so the permission check runs first.
    query: Result<Query<TrialBalanceQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    user.authorize(&state.pool, READ_PERMISSION).await?;
    let Query(query) = query.map_err(|r| query_rejected(&r))?;
    let export = parse_export(query.format.as_deref(), query.lang.as_deref())?;
    export.authorize(&state.pool, &user).await?;
    let as_of: Option<Date> = query.as_of.as_deref().map(parse_date).transpose()?;
    let branch = parse_branch_id(query.branch_id.as_deref())?;

    let mut tx = read_tx(&state.pool).await?;
    ensure_branch_exists(&mut tx, branch).await?;
    let rows: Vec<(i64, String, String, String, String)> = sqlx::query_as(
        "SELECT a.id, a.code, a.name_ar,
                GREATEST(SUM(l.debit_halalas) - SUM(l.credit_halalas), 0)::text,
                GREATEST(SUM(l.credit_halalas) - SUM(l.debit_halalas), 0)::text
         FROM journal_lines l
         JOIN journal_entries e ON e.id = l.entry_id
         JOIN accounts a ON a.id = l.account_id
         WHERE ($1::bigint IS NULL OR e.branch_id = $1)
           AND ($2::date IS NULL OR e.entry_date <= $2::date)
         GROUP BY a.id, a.code, a.name_ar
         ORDER BY a.code COLLATE \"C\"",
    )
    .bind(branch)
    .bind(as_of.map(|d| d.to_string()))
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;

    let mut total_debit = Money::ZERO;
    let mut total_credit = Money::ZERO;
    let mut out = Vec::with_capacity(rows.len());
    for (account_id, code, name_ar, debit, credit) in rows {
        let debit = parse_halalas(&debit)?;
        let credit = parse_halalas(&credit)?;
        total_debit = total_debit.checked_add(debit).ok_or(OVERFLOW)?;
        total_credit = total_credit.checked_add(credit).ok_or(OVERFLOW)?;
        out.push(json!({
            "account_id": account_id,
            "code": code,
            "name_ar": name_ar,
            "debit": debit.to_string(),
            "credit": credit.to_string(),
        }));
    }
    let value = json!({
        "as_of": as_of.map(|d| d.to_string()),
        "branch_id": branch,
        "rows": out,
        "total_debit": total_debit.to_string(),
        "total_credit": total_credit.to_string(),
        "balanced": total_debit == total_credit,
    });
    export::respond(&state, &user, export, Report::TrialBalance, value).await
}

/// The lines of one account as statement rows, with their totals.
struct StatementBody {
    /// JSON rows `{entry_id, date, memo, debit, credit, running_balance}`.
    rows: Vec<Value>,
    total_debit: Money,
    total_credit: Money,
    /// `opening` plus the effect of every line.
    closing: Money,
}

/// Turns the [`StatementLine`]s of one account into statement rows. The running balance starts at `opening` (already on the
/// account's `normal_side`) and each line moves it towards that side (debit
/// minus credit for a debit-normal account, credit minus debit otherwise). A
/// sum that does not fit `i64` halalas is a 422 `amount_overflow`.
fn statement_rows(
    normal_side: Side,
    opening: Money,
    lines: Vec<StatementLine>,
) -> Result<StatementBody, ApiError> {
    // The signed effect of a line on the balance: positive when it moves the
    // account towards its normal side. Both amounts are non-negative, so the
    // difference always fits.
    let effect = |debit: Money, credit: Money| -> Result<Money, ApiError> {
        match normal_side {
            Side::Debit => debit.checked_sub(credit),
            Side::Credit => credit.checked_sub(debit),
        }
        .ok_or(OVERFLOW)
    };

    let mut balance = opening;
    let mut total_debit = Money::ZERO;
    let mut total_credit = Money::ZERO;
    let mut rows = Vec::with_capacity(lines.len());
    for (entry_id, date, memo, debit, credit) in lines {
        let (debit, credit) = (Money::from_halalas(debit), Money::from_halalas(credit));
        balance = balance
            .checked_add(effect(debit, credit)?)
            .ok_or(OVERFLOW)?;
        total_debit = total_debit.checked_add(debit).ok_or(OVERFLOW)?;
        total_credit = total_credit.checked_add(credit).ok_or(OVERFLOW)?;
        rows.push(json!({
            "entry_id": entry_id,
            "date": date,
            "memo": memo,
            "debit": debit.to_string(),
            "credit": credit.to_string(),
            "running_balance": balance.to_string(),
        }));
    }
    Ok(StatementBody {
        rows,
        total_debit,
        total_credit,
        closing: balance,
    })
}

#[derive(Deserialize)]
pub struct StatementQuery {
    /// Account code.
    account: Option<String>,
    /// `YYYY-MM-DD`, first day of the window (inclusive).
    from: Option<String>,
    /// `YYYY-MM-DD`, last day of the window (inclusive).
    to: Option<String>,
    branch_id: Option<String>,
    /// `json` (default), `pdf` or `xlsx`.
    format: Option<String>,
    /// `ar` (default) or `en`; only used for files.
    lang: Option<String>,
}

/// A required date parameter: absent or malformed is `invalid_date`.
fn required_date(raw: Option<&str>) -> Result<Date, ApiError> {
    parse_date(raw.ok_or(ApiError::Unprocessable("invalid_date"))?)
}

/// `GET /reports/account-statement?account=&from=&to=&branch_id=`: the
/// opening balance (all activity dated before `from`), every line of the
/// account dated within `from..=to` in (date, entry id, line number) order
/// with its running balance, and the closing balance. Balances follow the
/// account's normal side: debit-normal accounts (assets, expenses) add debits
/// and subtract credits, credit-normal ones (liabilities, equity, revenue) the
/// reverse. A negative balance means the account is on its abnormal side.
///
/// A window with more than [`MAX_STATEMENT_ROWS`] lines is a 422
/// `too_many_rows`.
///
/// A group (non-postable) account holds no lines of its own, so asking for its
/// statement is a 422 `not_postable` rather than a misleading empty one.
pub async fn account_statement(
    user: AuthUser,
    State(state): State<AppState>,
    query: Result<Query<StatementQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    user.authorize(&state.pool, READ_PERMISSION).await?;
    let Query(query) = query.map_err(|r| query_rejected(&r))?;
    let export = parse_export(query.format.as_deref(), query.lang.as_deref())?;
    export.authorize(&state.pool, &user).await?;

    let code = parse_code(
        query
            .account
            .as_deref()
            .ok_or(ApiError::Unprocessable("invalid_code"))?,
    )?;
    if code.is_empty() {
        return Err(ApiError::Unprocessable("invalid_code"));
    }
    let from = required_date(query.from.as_deref())?;
    let to = required_date(query.to.as_deref())?;
    if from > to {
        return Err(ApiError::Unprocessable("invalid_range"));
    }
    let branch = parse_branch_id(query.branch_id.as_deref())?;

    let mut tx = read_tx(&state.pool).await?;
    let account: Option<(i64, String, String, bool)> =
        sqlx::query_as("SELECT id, name_ar, kind, is_postable FROM accounts WHERE code = $1")
            .bind(&code)
            .fetch_optional(&mut *tx)
            .await?;
    let (account_id, name_ar, kind, postable) =
        account.ok_or(ApiError::Unprocessable("unknown_account"))?;
    if !postable {
        return Err(ApiError::Unprocessable("not_postable"));
    }
    let normal_side = parse_kind(&kind).map(|k| k.normal_side()).ok_or_else(|| {
        tracing::error!(account = %code, kind, "stored account has an unknown kind");
        ApiError::Internal
    })?;
    ensure_branch_exists(&mut tx, branch).await?;

    // The opening balance is the net (debit minus credit) of all earlier lines,
    // summed by the database, so gross sums that exceed `i64` but net to a
    // value that fits are no problem.
    let opening_net: String = sqlx::query_scalar(
        "SELECT COALESCE(SUM(l.debit_halalas - l.credit_halalas), 0)::text
         FROM journal_lines l JOIN journal_entries e ON e.id = l.entry_id
         WHERE l.account_id = $1
           AND e.entry_date < $2::date
           AND ($3::bigint IS NULL OR e.branch_id = $3)",
    )
    .bind(account_id)
    .bind(from.to_string())
    .bind(branch)
    .fetch_one(&mut *tx)
    .await?;
    let opening_net = parse_halalas(&opening_net)?;
    let opening = on_normal_side(normal_side, opening_net)?;

    let lines: Vec<StatementLine> = sqlx::query_as(
        "SELECT e.id, to_char(e.entry_date, 'YYYY-MM-DD'),
                COALESCE(NULLIF(btrim(l.memo), ''), e.memo),
                l.debit_halalas, l.credit_halalas
         FROM journal_lines l JOIN journal_entries e ON e.id = l.entry_id
         WHERE l.account_id = $1
           AND e.entry_date BETWEEN $2::date AND $3::date
           AND ($4::bigint IS NULL OR e.branch_id = $4)
         ORDER BY e.entry_date, e.id, l.line_no
         LIMIT $5",
    )
    .bind(account_id)
    .bind(from.to_string())
    .bind(to.to_string())
    .bind(branch)
    .bind(fetch_limit()?)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    if lines.len() > MAX_STATEMENT_ROWS {
        return Err(ApiError::Unprocessable("too_many_rows"));
    }

    let body = statement_rows(normal_side, opening, lines)?;

    let value = json!({
        "account": {
            "id": account_id,
            "code": code,
            "name_ar": name_ar,
            "kind": kind,
            "normal_side": side_name(normal_side),
        },
        "from": from.to_string(),
        "to": to.to_string(),
        "branch_id": branch,
        "opening_balance": opening.to_string(),
        "rows": body.rows,
        "total_debit": body.total_debit.to_string(),
        "total_credit": body.total_credit.to_string(),
        "closing_balance": body.closing.to_string(),
    });
    export::respond(&state, &user, export, Report::AccountStatement, value).await
}
