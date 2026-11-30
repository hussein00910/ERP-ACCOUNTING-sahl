//! Financial statements built from the chart hierarchy: the income statement
//! and the balance sheet.

use std::collections::BTreeMap;

use axum::{
    extract::{Query, State, rejection::QueryRejection},
    response::Response,
};
use erp_core::{AccountKind, Date, Money, RolledAccount, rollup};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};

use super::{
    OVERFLOW, READ_PERMISSION, Report, ensure_branch_exists, exact_total, on_normal_side,
    parse_branch_id, parse_export, parse_halalas, query_rejected, read_tx, required_date, respond,
};
use crate::{
    accounts::{load_chart_from, parse_kind},
    auth::AuthUser,
    error::ApiError,
    journal::parse_date,
    state::AppState,
};

/// One account's net (debit minus credit) over the lines that were read.
#[derive(sqlx::FromRow)]
struct NetRow {
    code: String,
    kind: String,
    /// `SUM(debit - credit)` as the database's integral `NUMERIC` text.
    net: String,
}

/// The balance of every account of the given `kinds` that has journal lines
/// dated within `from..=to` (either bound may be left open) and, if given,
/// belonging to `branch`, keyed by account code and measured on the
/// account's normal side: debit minus credit for assets and expenses, credit
/// minus debit for liabilities, equity and revenue. An account whose lines
/// net to zero is listed with zero; one without lines is absent.
///
/// The sums are made by the database (so gross amounts beyond `i64` that net
/// out are fine) and everything that does not fit `i64` halalas, including
/// the negation of a credit-normal balance (`i64::MIN` has no negative), is a
/// 422 `amount_overflow`.
///
/// Meant to run on the same snapshot transaction as the chart it is rolled up
/// with.
pub(super) async fn natural_balances(
    tx: &mut Transaction<'_, Postgres>,
    kinds: &[&str],
    from: Option<Date>,
    to: Option<Date>,
    branch: Option<i64>,
) -> Result<BTreeMap<String, Money>, ApiError> {
    let rows: Vec<NetRow> = sqlx::query_as(
        "SELECT a.code, a.kind, SUM(l.debit_halalas - l.credit_halalas)::text AS net
         FROM journal_lines l
         JOIN journal_entries e ON e.id = l.entry_id
         JOIN accounts a ON a.id = l.account_id
         WHERE a.kind = ANY($1)
           AND ($2::date IS NULL OR e.entry_date >= $2::date)
           AND ($3::date IS NULL OR e.entry_date <= $3::date)
           AND ($4::bigint IS NULL OR e.branch_id = $4)
         GROUP BY a.id, a.code, a.kind",
    )
    .bind(kinds)
    .bind(from.map(|d| d.to_string()))
    .bind(to.map(|d| d.to_string()))
    .bind(branch)
    .fetch_all(&mut **tx)
    .await?;

    let mut balances = BTreeMap::new();
    for row in rows {
        let side = parse_kind(&row.kind)
            .map(AccountKind::normal_side)
            .ok_or_else(|| {
                tracing::error!(account = %row.code, kind = row.kind, "stored account has an unknown kind");
                ApiError::Internal
            })?;
        let balance = on_normal_side(side, parse_halalas(&row.net)?)?;
        balances.insert(row.code, balance);
    }
    Ok(balances)
}

#[derive(Deserialize)]
pub struct IncomeStatementQuery {
    /// `YYYY-MM-DD`, first day of the period (inclusive).
    from: Option<String>,
    /// `YYYY-MM-DD`, last day of the period (inclusive).
    to: Option<String>,
    branch_id: Option<String>,
    /// `json` (default), `pdf` or `xlsx`.
    format: Option<String>,
    /// `ar` (default) or `en`; only used for files.
    lang: Option<String>,
}

/// The rows of one kind out of a roll-up, and their total: the sum of the
/// root accounts, each of which already includes its descendants. The sum is
/// exact (like the roll-up's), so only a total beyond `i64` is an overflow,
/// whatever order the roots come in.
fn section(rolled: &[RolledAccount], kind: AccountKind) -> Result<(Vec<Value>, Money), ApiError> {
    let mut rows = Vec::new();
    let mut total: i128 = 0;
    for account in rolled.iter().filter(|a| a.kind == kind) {
        if account.depth == 0 {
            total += i128::from(account.amount.halalas());
        }
        rows.push(json!({
            "code": account.code,
            "name_ar": account.name_ar,
            "depth": account.depth,
            "postable": account.postable,
            "amount": account.amount.to_string(),
        }));
    }
    Ok((rows, exact_total(total)?))
}

/// `GET /reports/income-statement?from=&to=&branch_id=`: revenue and expenses
/// of the entries dated within `from..=to` (both required, inclusive),
/// rolled up the chart hierarchy. Every revenue and every expense account is
/// listed, depth-first in code order, at zero if it has no lines; a group's
/// amount includes its descendants and each section's `total` is the sum of
/// its top-level accounts. Amounts are on the account's normal side, so a
/// reversed sale leaves negative revenue in a period that only holds the
/// reversal. `net_income` is revenue minus expenses, negative for a loss.
///
/// Reversed entries stay in the books: an entry and its reversal both count.
/// The chart and the sums are read on one snapshot, so they always agree. Any
/// amount that does not fit `i64` halalas is a 422 `amount_overflow`.
pub async fn income_statement(
    user: AuthUser,
    State(state): State<AppState>,
    query: Result<Query<IncomeStatementQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    user.authorize(&state.pool, READ_PERMISSION).await?;
    let Query(query) = query.map_err(|r| query_rejected(&r))?;
    let export = parse_export(query.format.as_deref(), query.lang.as_deref())?;
    export.authorize(&state.pool, &user).await?;

    let from = required_date(query.from.as_deref())?;
    let to = required_date(query.to.as_deref())?;
    if from > to {
        return Err(ApiError::Unprocessable("invalid_range"));
    }
    let branch = parse_branch_id(query.branch_id.as_deref())?;

    let mut tx = read_tx(&state.pool).await?;
    ensure_branch_exists(&mut tx, branch).await?;
    let chart = load_chart_from(&mut *tx).await?;
    let balances = natural_balances(
        &mut tx,
        &["revenue", "expense"],
        Some(from),
        Some(to),
        branch,
    )
    .await?;
    tx.commit().await?;

    // Kinds never mix inside a subtree, so the roll-up of the whole chart
    // restricted to one kind is that kind's own hierarchy.
    let rolled = rollup(&chart, &balances).ok_or(OVERFLOW)?;
    let (revenue_rows, revenue_total) = section(&rolled, AccountKind::Revenue)?;
    let (expense_rows, expense_total) = section(&rolled, AccountKind::Expense)?;
    let net_income = revenue_total.checked_sub(expense_total).ok_or(OVERFLOW)?;

    let value = json!({
        "from": from.to_string(),
        "to": to.to_string(),
        "branch_id": branch,
        "revenue": { "rows": revenue_rows, "total": revenue_total.to_string() },
        "expenses": { "rows": expense_rows, "total": expense_total.to_string() },
        "net_income": net_income.to_string(),
    });
    respond(&state, &user, export, Report::IncomeStatement, value).await
}

#[derive(Deserialize)]
pub struct BalanceSheetQuery {
    /// `YYYY-MM-DD`: only entries dated on or before it count (inclusive).
    as_of: Option<String>,
    branch_id: Option<String>,
    /// `json` (default), `pdf` or `xlsx`.
    format: Option<String>,
    /// `ar` (default) or `en`; only used for files.
    lang: Option<String>,
}

/// `GET /reports/balance-sheet?as_of=&branch_id=`: assets, liabilities and
/// equity of the entries dated on or before `as_of` (optional, like the
/// trial balance's; absent means all dates and is echoed as `null`), rolled
/// up the chart hierarchy exactly like the income statement: every account of
/// those three kinds is listed, depth-first in code order, at zero if it has
/// no lines; a group's amount includes its descendants and each section's
/// `total` is the sum of its top-level accounts. Amounts are on the account's
/// normal side, so a liability that was overpaid is negative. No revenue or
/// expense account is listed.
///
/// There is no period closing yet, so revenue and expenses are never moved
/// into equity. Instead `net_income` is the revenue of every entry up to
/// `as_of` minus its expenses (the whole history, never a period: there is no
/// `from`; negative for a cumulative loss) and is shown as a line of its own
/// beside equity. `total_liabilities_and_equity` is liabilities plus equity
/// plus `net_income`, and `balanced` says it equals the assets. Every entry
/// balances and an entry has one date and one branch, so `balanced` is true
/// on any ledger the API can produce (empty books and loss years included);
/// it exists to make the report prove itself.
///
/// Reversed entries stay in the books: an entry and its reversal both count.
/// The chart and all balances are read on one snapshot, so they always
/// agree. Section totals and `total_liabilities_and_equity` are summed
/// exactly, so the rule is: any amount that is shown (a balance, a roll-up, a
/// section total, `net_income`, `total_liabilities_and_equity`) and whose
/// exact value does not fit `i64` halalas is a 422 `amount_overflow`; a
/// partial sum on the way never is.
pub async fn balance_sheet(
    user: AuthUser,
    State(state): State<AppState>,
    query: Result<Query<BalanceSheetQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    user.authorize(&state.pool, READ_PERMISSION).await?;
    let Query(query) = query.map_err(|r| query_rejected(&r))?;
    let export = parse_export(query.format.as_deref(), query.lang.as_deref())?;
    export.authorize(&state.pool, &user).await?;

    let as_of: Option<Date> = query.as_of.as_deref().map(parse_date).transpose()?;
    let branch = parse_branch_id(query.branch_id.as_deref())?;

    let mut tx = read_tx(&state.pool).await?;
    ensure_branch_exists(&mut tx, branch).await?;
    let chart = load_chart_from(&mut *tx).await?;
    // All five kinds in one scan: net income is cumulative (the same `as_of`
    // and branch, no `from`), and one roll-up of the whole chart serves every
    // section since a code has one kind.
    let balances = natural_balances(
        &mut tx,
        &["asset", "liability", "equity", "revenue", "expense"],
        None,
        as_of,
        branch,
    )
    .await?;
    tx.commit().await?;

    let rolled = rollup(&chart, &balances).ok_or(OVERFLOW)?;
    let (asset_rows, assets_total) = section(&rolled, AccountKind::Asset)?;
    let (liability_rows, liabilities_total) = section(&rolled, AccountKind::Liability)?;
    let (equity_rows, equity_total) = section(&rolled, AccountKind::Equity)?;
    // Only the totals of revenue and expenses are wanted, not their rows.
    let (_, revenue_total) = section(&rolled, AccountKind::Revenue)?;
    let (_, expense_total) = section(&rolled, AccountKind::Expense)?;
    let net_income = revenue_total.checked_sub(expense_total).ok_or(OVERFLOW)?;
    let total_liabilities_and_equity = exact_total(
        i128::from(liabilities_total.halalas())
            + i128::from(equity_total.halalas())
            + i128::from(net_income.halalas()),
    )?;

    let value = json!({
        "as_of": as_of.map(|d| d.to_string()),
        "branch_id": branch,
        "assets": { "rows": asset_rows, "total": assets_total.to_string() },
        "liabilities": { "rows": liability_rows, "total": liabilities_total.to_string() },
        "equity": { "rows": equity_rows, "total": equity_total.to_string() },
        "net_income": net_income.to_string(),
        "total_liabilities_and_equity": total_liabilities_and_equity.to_string(),
        "balanced": assets_total == total_liabilities_and_equity,
    });
    respond(&state, &user, export, Report::BalanceSheet, value).await
}
