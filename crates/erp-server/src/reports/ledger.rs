//! The general ledger: the statement of every active account in one report.

use std::collections::BTreeMap;

use axum::{
    extract::{Query, State, rejection::QueryRejection},
    response::Response,
};
use erp_core::Money;
use serde::Deserialize;
use serde_json::json;

use super::{
    MAX_STATEMENT_ROWS, READ_PERMISSION, Report, StatementLine, ensure_branch_exists, fetch_limit,
    on_normal_side, parse_branch_id, parse_export, parse_halalas, query_rejected, read_tx,
    required_date, respond, side_name, statement_rows,
};
use crate::{
    accounts::parse_kind, auth::AuthUser, error::ApiError, journal::parse_code, state::AppState,
};

#[derive(Deserialize)]
pub struct LedgerQuery {
    /// `YYYY-MM-DD`, first day of the window (inclusive).
    from: Option<String>,
    /// `YYYY-MM-DD`, last day of the window (inclusive).
    to: Option<String>,
    branch_id: Option<String>,
    /// Lowest account code listed (inclusive).
    account_from: Option<String>,
    /// Highest account code listed (inclusive).
    account_to: Option<String>,
    /// `json` (default), `pdf` or `xlsx`.
    format: Option<String>,
    /// `ar` (default) or `en`; only used for files.
    lang: Option<String>,
}

/// An optional account-code bound: absent is no bound, an empty or invalid
/// one is `invalid_code`.
fn parse_bound(raw: Option<&str>) -> Result<Option<String>, ApiError> {
    raw.map(|raw| {
        let code = parse_code(raw)?;
        if code.is_empty() {
            return Err(ApiError::Unprocessable("invalid_code"));
        }
        Ok(code)
    })
    .transpose()
}

/// One account of the ledger while it is being assembled.
struct LedgerAccount {
    id: i64,
    name_ar: String,
    kind: String,
    /// Net (debit minus credit) of all lines dated before the window.
    opening_net: Money,
    /// The lines inside the window.
    lines: Vec<StatementLine>,
}

/// One line of the window with the account it belongs to.
#[derive(sqlx::FromRow)]
struct WindowLine {
    account_id: i64,
    code: String,
    name_ar: String,
    kind: String,
    entry_id: i64,
    date: String,
    memo: String,
    debit: i64,
    credit: i64,
}

/// `GET /reports/general-ledger?from=&to=&branch_id=&account_from=&account_to=`:
/// for every account that has lines dated within `from..=to` or a non-zero
/// opening balance (the net of all earlier lines), in account-code order, the
/// same figures as the account statement: opening balance, the lines with
/// their running balance, totals and the closing balance, on the account's
/// normal side. `account_from`/`account_to` limit the accounts to an
/// inclusive code range (compared bytewise like the trial balance, either
/// bound may be given alone).
///
/// More than [`MAX_STATEMENT_ROWS`] lines in the window, over all accounts
/// together, is a 422 `too_many_rows` (a file is never built for it).
pub async fn general_ledger(
    user: AuthUser,
    State(state): State<AppState>,
    query: Result<Query<LedgerQuery>, QueryRejection>,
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
    let account_from = parse_bound(query.account_from.as_deref())?;
    let account_to = parse_bound(query.account_to.as_deref())?;
    // Byte order is the order of `COLLATE "C"`.
    if let (Some(low), Some(high)) = (&account_from, &account_to)
        && low > high
    {
        return Err(ApiError::Unprocessable("invalid_range"));
    }
    let branch = parse_branch_id(query.branch_id.as_deref())?;

    let mut tx = read_tx(&state.pool).await?;
    ensure_branch_exists(&mut tx, branch).await?;

    // The opening balance of an account is the net of its earlier lines,
    // summed by the database (so gross sums beyond `i64` that net to a value
    // that fits are fine). A zero net is not an opening balance.
    let openings: Vec<(i64, String, String, String, String)> = sqlx::query_as(
        "SELECT a.id, a.code, a.name_ar, a.kind,
                SUM(l.debit_halalas - l.credit_halalas)::text
         FROM journal_lines l
         JOIN journal_entries e ON e.id = l.entry_id
         JOIN accounts a ON a.id = l.account_id
         WHERE e.entry_date < $1::date
           AND ($2::bigint IS NULL OR e.branch_id = $2)
           AND ($3::text IS NULL OR a.code COLLATE \"C\" >= $3::text)
           AND ($4::text IS NULL OR a.code COLLATE \"C\" <= $4::text)
         GROUP BY a.id, a.code, a.name_ar, a.kind
         HAVING SUM(l.debit_halalas - l.credit_halalas) <> 0",
    )
    .bind(from.to_string())
    .bind(branch)
    .bind(&account_from)
    .bind(&account_to)
    .fetch_all(&mut *tx)
    .await?;

    // Reads one more than the cap, so a huge window is never loaded whole.
    let window: Vec<WindowLine> = sqlx::query_as(
        "SELECT a.id AS account_id, a.code, a.name_ar, a.kind,
                    e.id AS entry_id, to_char(e.entry_date, 'YYYY-MM-DD') AS date,
                    COALESCE(NULLIF(btrim(l.memo), ''), e.memo) AS memo,
                    l.debit_halalas AS debit, l.credit_halalas AS credit
             FROM journal_lines l
             JOIN journal_entries e ON e.id = l.entry_id
             JOIN accounts a ON a.id = l.account_id
             WHERE e.entry_date BETWEEN $1::date AND $2::date
               AND ($3::bigint IS NULL OR e.branch_id = $3)
               AND ($4::text IS NULL OR a.code COLLATE \"C\" >= $4::text)
               AND ($5::text IS NULL OR a.code COLLATE \"C\" <= $5::text)
             ORDER BY a.code COLLATE \"C\", e.entry_date, e.id, l.line_no
             LIMIT $6",
    )
    .bind(from.to_string())
    .bind(to.to_string())
    .bind(branch)
    .bind(&account_from)
    .bind(&account_to)
    .bind(fetch_limit()?)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    if window.len() > MAX_STATEMENT_ROWS {
        return Err(ApiError::Unprocessable("too_many_rows"));
    }

    // Group by account code; byte order of the keys is the report's order.
    let mut accounts: BTreeMap<String, LedgerAccount> = BTreeMap::new();
    for (id, code, name_ar, kind, net) in openings {
        accounts.insert(
            code,
            LedgerAccount {
                id,
                name_ar,
                kind,
                opening_net: parse_halalas(&net)?,
                lines: Vec::new(),
            },
        );
    }
    for line in window {
        accounts
            .entry(line.code)
            .or_insert_with(|| LedgerAccount {
                id: line.account_id,
                name_ar: line.name_ar,
                kind: line.kind,
                opening_net: Money::ZERO,
                lines: Vec::new(),
            })
            .lines
            .push((line.entry_id, line.date, line.memo, line.debit, line.credit));
    }

    let mut out = Vec::with_capacity(accounts.len());
    for (code, account) in accounts {
        let normal_side = parse_kind(&account.kind)
            .map(|k| k.normal_side())
            .ok_or_else(|| {
                tracing::error!(account = %code, kind = account.kind, "stored account has an unknown kind");
                ApiError::Internal
            })?;
        let opening = on_normal_side(normal_side, account.opening_net)?;
        let body = statement_rows(normal_side, opening, account.lines)?;
        out.push(json!({
            "account": {
                "id": account.id,
                "code": code,
                "name_ar": account.name_ar,
                "kind": account.kind,
                "normal_side": side_name(normal_side),
            },
            "opening_balance": opening.to_string(),
            "rows": body.rows,
            "total_debit": body.total_debit.to_string(),
            "total_credit": body.total_credit.to_string(),
            "closing_balance": body.closing.to_string(),
        }));
    }

    let value = json!({
        "from": from.to_string(),
        "to": to.to_string(),
        "branch_id": branch,
        "account_from": account_from,
        "account_to": account_to,
        "accounts": out,
    });
    respond(&state, &user, export, Report::GeneralLedger, value).await
}
