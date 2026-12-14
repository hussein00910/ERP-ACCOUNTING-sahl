//! Journal posting and reversal.
//!
//! Every entry, whatever produced it, goes through one path: [`post_entry`]
//! (reversals through the same private [`insert_entry`]). It validates the
//! entry with [`erp_core::JournalEntry::validate`] against the chart loaded in
//! the same transaction, so the deferred balance/line-count triggers in the
//! database can never be the first line of defence: a commit error from them
//! is a bug and surfaces as a logged 500.
//!
//! Posted entries are never changed; a correction is a reversal entry, and the
//! `UNIQUE (reverses_entry_id)` constraint guarantees at most one per entry
//! even under concurrent requests.

use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, State, rejection::PathRejection},
    http::StatusCode,
};
use erp_core::{BranchId, Date, JournalEntry, JournalError, JournalLine, Money};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};

use crate::{
    accounts::{CODE_MAX_CHARS, load_chart_from, text_ok},
    audit::audit,
    auth::AuthUser,
    error::ApiError,
    json::ApiJson,
    state::AppState,
};

/// Postgres SQLSTATE for `unique_violation`.
const UNIQUE_VIOLATION: &str = "23505";
/// Name Postgres gave the inline `UNIQUE` on `journal_entries.reverses_entry_id`.
const REVERSAL_UNIQUE_CONSTRAINT: &str = "journal_entries_reverses_entry_id_key";

/// Longest entry or line memo, in characters. Keep in step with the Arabic
/// message for `invalid_memo` in `error.rs`.
const MEMO_MAX_CHARS: usize = 500;
/// Most lines accepted in one posted entry. Keep in step with the Arabic
/// message for `too_many_lines` in `error.rs`.
const MAX_LINES: usize = 500;
/// Branch used when a request names none (seeded by the first migration).
const DEFAULT_BRANCH_CODE: &str = "01";
/// `source_type` of entries created by `POST /journal`.
const MANUAL_SOURCE_TYPE: &str = "manual";
/// `source_type` of receipt vouchers; their `source_id` is the voucher number.
pub(crate) const RECEIPT_VOUCHER_SOURCE_TYPE: &str = "receipt_voucher";
/// `source_type` of payment vouchers; their `source_id` is the voucher number.
pub(crate) const PAYMENT_VOUCHER_SOURCE_TYPE: &str = "payment_voucher";
/// `source_type` of reversal entries; their `source_id` is the original entry.
/// Only the reversal handler may write it, through [`insert_entry`].
const REVERSAL_SOURCE_TYPE: &str = "journal_reversal";
/// The `source_type` values [`post_entry`] accepts: the kinds of document that
/// post through it today. A new kind of document adds its own value here.
/// `journal_reversal` is deliberately absent.
const POSTABLE_SOURCE_TYPES: [&str; 8] = [
    MANUAL_SOURCE_TYPE,
    RECEIPT_VOUCHER_SOURCE_TYPE,
    PAYMENT_VOUCHER_SOURCE_TYPE,
    SALES_INVOICE_SOURCE_TYPE,
    SALES_RETURN_SOURCE_TYPE,
    PURCHASE_INVOICE_SOURCE_TYPE,
    PURCHASE_RETURN_SOURCE_TYPE,
    STOCK_ADJUSTMENT_SOURCE_TYPE,
];
/// `source_type` of the invoice documents; their `source_id` is the
/// invoice number of that kind. Their entries move stock along with money,
/// so they cannot be reversed by hand: a return document undoes them.
pub(crate) const SALES_INVOICE_SOURCE_TYPE: &str = "sales_invoice";
pub(crate) const SALES_RETURN_SOURCE_TYPE: &str = "sales_return";
pub(crate) const PURCHASE_INVOICE_SOURCE_TYPE: &str = "purchase_invoice";
pub(crate) const PURCHASE_RETURN_SOURCE_TYPE: &str = "purchase_return";
/// `source_type` of stock adjustments and stocktakes; `source_id` is the
/// adjustment number. Like invoices, they move stock with their entry.
pub(crate) const STOCK_ADJUSTMENT_SOURCE_TYPE: &str = "stock_adjustment";
const DOCUMENT_SOURCE_TYPES: [&str; 5] = [
    SALES_INVOICE_SOURCE_TYPE,
    SALES_RETURN_SOURCE_TYPE,
    PURCHASE_INVOICE_SOURCE_TYPE,
    PURCHASE_RETURN_SOURCE_TYPE,
    STOCK_ADJUSTMENT_SOURCE_TYPE,
];

/// Maps a rule violation from the core to an HTTP error with a specific code.
pub(crate) fn journal_error(err: JournalError) -> ApiError {
    match err {
        JournalError::TooFewLines => ApiError::Unprocessable("too_few_lines"),
        JournalError::InvalidLine { .. } => ApiError::Unprocessable("invalid_line"),
        JournalError::UnknownAccount(_) => ApiError::Unprocessable("unknown_account"),
        JournalError::NotPostable(_) => ApiError::Unprocessable("not_postable"),
        JournalError::Unbalanced { .. } => ApiError::Unprocessable("unbalanced"),
        JournalError::Overflow => ApiError::Unprocessable("amount_overflow"),
        JournalError::UnknownEntry(_) => ApiError::NotFound,
        JournalError::AlreadyReversed(_) => ApiError::Conflict("already_reversed"),
        JournalError::CannotReverseReversal(_) => ApiError::Conflict("cannot_reverse_reversal"),
    }
}

/// Maps an INSERT failure on `journal_entries`: a unique violation on
/// `reverses_entry_id` means a concurrent reversal of the same entry won the
/// race. Any other failure (another unique violation included) is logged and
/// becomes a 500.
fn insert_error(err: sqlx::Error) -> ApiError {
    if let sqlx::Error::Database(db) = &err
        && db.code().as_deref() == Some(UNIQUE_VIOLATION)
        && db.constraint() == Some(REVERSAL_UNIQUE_CONSTRAINT)
    {
        return ApiError::Conflict("already_reversed");
    }
    err.into()
}

/// Parses a strict `YYYY-MM-DD` calendar date. Year 0 is rejected because
/// PostgreSQL has none.
pub(crate) fn parse_date(s: &str) -> Result<Date, ApiError> {
    let invalid = ApiError::Unprocessable("invalid_date");
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return Err(invalid);
    }
    let number = |range: std::ops::Range<usize>| -> Option<u32> {
        b[range].iter().try_fold(0u32, |acc, &c| {
            c.is_ascii_digit().then(|| acc * 10 + u32::from(c - b'0'))
        })
    };
    let (Some(year), Some(month), Some(day)) = (number(0..4), number(5..7), number(8..10)) else {
        return Err(invalid);
    };
    // year <= 9999, month and day <= 99: the conversions cannot fail.
    let (Ok(year), Ok(month), Ok(day)) =
        (i32::try_from(year), u8::try_from(month), u8::try_from(day))
    else {
        return Err(invalid);
    };
    if year < 1 {
        return Err(invalid);
    }
    Date::new(year, month, day).map_err(|_| invalid)
}

/// Posting dates must fall in this window (inclusive years): it keeps typos
/// such as `0026-11-30` out of the books. Reports are not limited by it.
const POSTING_YEARS: std::ops::RangeInclusive<i32> = 2000..=2100;

/// Like [`parse_date`], for a date an entry is posted with: a valid date
/// outside 2000-01-01..=2100-12-31 is `date_out_of_range`.
pub(crate) fn parse_posting_date(s: &str) -> Result<Date, ApiError> {
    let date = parse_date(s)?;
    if POSTING_YEARS.contains(&date.year()) {
        Ok(date)
    } else {
        Err(ApiError::Unprocessable("date_out_of_range"))
    }
}

/// Parses an optional amount string. Absent means zero; anything
/// `Money::parse` rejects (empty, malformed, more than 2 decimals, out of
/// range) or a negative amount is `invalid_amount`.
pub(crate) fn parse_amount(s: Option<&str>) -> Result<Money, ApiError> {
    let Some(s) = s else {
        return Ok(Money::ZERO);
    };
    let amount = Money::parse(s).map_err(|_| ApiError::Unprocessable("invalid_amount"))?;
    if amount.is_negative() {
        return Err(ApiError::Unprocessable("invalid_amount"));
    }
    Ok(amount)
}

fn memo_ok(memo: &str) -> bool {
    text_ok(memo, MEMO_MAX_CHARS)
}

/// Trims a memo; blank becomes `None`. Control characters or more than
/// [`MEMO_MAX_CHARS`] characters are `invalid_memo`.
pub(crate) fn clean_memo(memo: Option<String>) -> Result<Option<String>, ApiError> {
    let memo = memo.map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
    if memo.as_deref().is_some_and(|m| !memo_ok(m)) {
        return Err(ApiError::Unprocessable("invalid_memo"));
    }
    Ok(memo)
}

/// Inserts a validated entry with its lines and audit row. The audit action
/// is `journal.reverse` when `reverses` is set, `journal.post` otherwise.
async fn insert_entry(
    tx: &mut Transaction<'_, Postgres>,
    user: i64,
    entry: &JournalEntry,
    source_type: &str,
    source_id: Option<i64>,
    reverses: Option<i64>,
) -> Result<i64, ApiError> {
    if !memo_ok(&entry.memo)
        || entry
            .lines
            .iter()
            .any(|l| l.memo.as_deref().is_some_and(|m| !memo_ok(m)))
    {
        return Err(ApiError::Unprocessable("invalid_memo"));
    }

    // The accounting core decides first, against the chart as this
    // transaction sees it.
    let chart = load_chart_from(&mut **tx).await?;
    entry.validate(&chart).map_err(journal_error)?;

    let branch =
        i64::try_from(entry.branch.0).map_err(|_| ApiError::Unprocessable("unknown_branch"))?;
    let branch_exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM branches WHERE id = $1)")
            .bind(branch)
            .fetch_one(&mut **tx)
            .await?;
    if !branch_exists {
        return Err(ApiError::Unprocessable("unknown_branch"));
    }

    // Resolve account codes to ids. Every code is in the chart just loaded in
    // this transaction and accounts are never deleted, so a miss is a bug.
    let codes: Vec<String> = entry.lines.iter().map(|l| l.account.clone()).collect();
    let ids: HashMap<String, i64> =
        sqlx::query_as::<_, (String, i64)>("SELECT code, id FROM accounts WHERE code = ANY($1)")
            .bind(&codes)
            .fetch_all(&mut **tx)
            .await?
            .into_iter()
            .collect();
    let mut account_ids = Vec::with_capacity(codes.len());
    for code in &codes {
        let Some(&id) = ids.get(code) else {
            tracing::error!(account = %code, "validated account has no row");
            return Err(ApiError::Internal);
        };
        account_ids.push(id);
    }

    let id: i64 = sqlx::query_scalar(
        "INSERT INTO journal_entries
             (entry_date, branch_id, memo, source_type, source_id, reverses_entry_id, created_by)
         VALUES ($1::date, $2, $3, $4, $5, $6, $7)
         RETURNING id",
    )
    .bind(entry.date.to_string())
    .bind(branch)
    .bind(&entry.memo)
    .bind(source_type)
    .bind(source_id)
    .bind(reverses)
    .bind(user)
    .fetch_one(&mut **tx)
    .await
    .map_err(insert_error)?;

    let line_count = i32::try_from(entry.lines.len()).map_err(|_| ApiError::Internal)?;
    let line_nos: Vec<i32> = (1..=line_count).collect();
    let debits: Vec<i64> = entry.lines.iter().map(|l| l.debit.halalas()).collect();
    let credits: Vec<i64> = entry.lines.iter().map(|l| l.credit.halalas()).collect();
    let memos: Vec<Option<String>> = entry.lines.iter().map(|l| l.memo.clone()).collect();
    sqlx::query(
        "INSERT INTO journal_lines
             (entry_id, line_no, account_id, debit_halalas, credit_halalas, memo)
         SELECT $1, line_no, account_id, debit, credit, memo
         FROM UNNEST($2::int[], $3::bigint[], $4::bigint[], $5::bigint[], $6::text[])
              AS l (line_no, account_id, debit, credit, memo)",
    )
    .bind(id)
    .bind(&line_nos)
    .bind(&account_ids)
    .bind(&debits)
    .bind(&credits)
    .bind(&memos)
    .execute(&mut **tx)
    .await?;

    // Validated above, so the total cannot overflow.
    let total = entry
        .lines
        .iter()
        .try_fold(Money::ZERO, |sum, l| sum.checked_add(l.debit))
        .ok_or(ApiError::Internal)?;
    let action = if reverses.is_some() {
        "journal.reverse"
    } else {
        "journal.post"
    };
    audit(
        tx,
        Some(user),
        action,
        "journal_entry",
        Some(id),
        json!({
            "date": entry.date.to_string(),
            "branch_id": branch,
            "source_type": source_type,
            "source_id": source_id,
            "reverses_entry_id": reverses,
            "lines": entry.lines.len(),
            "total": total.to_string(),
        }),
    )
    .await?;
    Ok(id)
}

/// The single posting path. Checks that `source_type` is one of
/// [`POSTABLE_SOURCE_TYPES`] (otherwise 422 `invalid_source`; blank,
/// unknown and `journal_reversal` are all rejected) and that the entry's
/// branch exists and is active (otherwise 422 `unknown_branch`). Then it
/// validates `entry` against the chart inside `tx`, resolves account codes to
/// ids, inserts the entry (`created_by = user`) and its lines (`line_no` 1..n
/// in order) and writes the `journal.post` audit row. Returns the new entry id.
///
/// Does not check permissions and does not commit: the caller authorizes and
/// commits. A document whose `source_id` must be unique per `source_type`
/// (the vouchers) is the caller's job to number; a duplicate is a 500.
pub async fn post_entry(
    tx: &mut Transaction<'_, Postgres>,
    user: i64,
    entry: &JournalEntry,
    source_type: &str,
    source_id: Option<i64>,
) -> Result<i64, ApiError> {
    if !POSTABLE_SOURCE_TYPES.contains(&source_type) {
        return Err(ApiError::Unprocessable("invalid_source"));
    }
    // Only here, not in `insert_entry`: a reversal must still land in the
    // original entry's branch after that branch has been closed.
    let branch =
        i64::try_from(entry.branch.0).map_err(|_| ApiError::Unprocessable("unknown_branch"))?;
    let branch_active: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM branches WHERE id = $1 AND is_active)")
            .bind(branch)
            .fetch_one(&mut **tx)
            .await?;
    if !branch_active {
        return Err(ApiError::Unprocessable("unknown_branch"));
    }
    insert_entry(tx, user, entry, source_type, source_id, None).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineIn {
    account: String,
    /// Amount as a decimal string, e.g. `"1150.00"`.
    debit: Option<String>,
    credit: Option<String>,
    memo: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostJournal {
    /// `YYYY-MM-DD`.
    date: String,
    /// Defaults to the branch with code `01`.
    branch_id: Option<i64>,
    memo: Option<String>,
    lines: Vec<LineIn>,
}

/// Trims an account code from a request; control characters or more than
/// [`CODE_MAX_CHARS`] characters are `invalid_code`.
pub(crate) fn parse_code(code: &str) -> Result<String, ApiError> {
    let code = code.trim();
    if !text_ok(code, CODE_MAX_CHARS) {
        return Err(ApiError::Unprocessable("invalid_code"));
    }
    Ok(code.to_string())
}

fn parse_line(line: LineIn) -> Result<JournalLine, ApiError> {
    Ok(JournalLine {
        account: parse_code(&line.account)?,
        debit: parse_amount(line.debit.as_deref())?,
        credit: parse_amount(line.credit.as_deref())?,
        memo: clean_memo(line.memo)?,
    })
}

/// The requested active branch, or the active default branch `01`.
pub(crate) async fn resolve_branch(
    tx: &mut Transaction<'_, Postgres>,
    branch_id: Option<i64>,
) -> Result<BranchId, ApiError> {
    let id: Option<i64> = match branch_id {
        Some(id) => {
            sqlx::query_scalar("SELECT id FROM branches WHERE id = $1 AND is_active")
                .bind(id)
                .fetch_optional(&mut **tx)
                .await?
        }
        None => {
            sqlx::query_scalar("SELECT id FROM branches WHERE code = $1 AND is_active")
                .bind(DEFAULT_BRANCH_CODE)
                .fetch_optional(&mut **tx)
                .await?
        }
    };
    id.and_then(|id| u64::try_from(id).ok())
        .map(BranchId)
        .ok_or(ApiError::Unprocessable("unknown_branch"))
}

/// `POST /journal`: posts a manual entry. Requires `journal.post`.
pub async fn post(
    user: AuthUser,
    State(state): State<AppState>,
    // Extracted as a Result so the permission check runs first.
    body: Result<ApiJson<PostJournal>, ApiError>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    user.authorize(&state.pool, "journal.post").await?;
    let ApiJson(req) = body?;

    let date = parse_posting_date(&req.date)?;
    let memo = clean_memo(req.memo)?.unwrap_or_default();
    if req.lines.len() > MAX_LINES {
        return Err(ApiError::Unprocessable("too_many_lines"));
    }
    let lines = req
        .lines
        .into_iter()
        .map(parse_line)
        .collect::<Result<Vec<_>, _>>()?;

    let mut tx = state.pool.begin().await?;
    let branch = resolve_branch(&mut tx, req.branch_id).await?;
    let entry = JournalEntry {
        date,
        branch,
        memo,
        lines,
    };
    let id = post_entry(&mut tx, user.id, &entry, MANUAL_SOURCE_TYPE, None).await?;
    tx.commit().await?;

    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReverseJournal {
    /// `YYYY-MM-DD`: the date of the reversal entry.
    date: String,
    memo: Option<String>,
}

/// `POST /journal/{id}/reverse`: posts the reversal of entry `id`, every line
/// with debit and credit swapped, in the original's branch, dated `date`
/// (required; not before the original's date and within the posting window).
/// Requires `journal.reverse`.
pub async fn reverse(
    user: AuthUser,
    State(state): State<AppState>,
    path: Result<Path<i64>, PathRejection>,
    body: Result<ApiJson<ReverseJournal>, ApiError>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    user.authorize(&state.pool, "journal.reverse").await?;
    // A non-numeric id cannot name an entry.
    let Path(original) = path.map_err(|_| ApiError::NotFound)?;
    let ApiJson(req) = body?;
    let date = parse_posting_date(&req.date)?;
    let memo = clean_memo(req.memo)?.unwrap_or_default();

    let mut tx = state.pool.begin().await?;

    let (branch, reverses, original_date, source_type): (i64, Option<i64>, String, String) =
        sqlx::query_as(
            "SELECT branch_id, reverses_entry_id, to_char(entry_date, 'YYYY-MM-DD'), source_type
             FROM journal_entries WHERE id = $1",
        )
        .bind(original)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(ApiError::NotFound)?;
    if DOCUMENT_SOURCE_TYPES.contains(&source_type.as_str()) {
        return Err(ApiError::Conflict("document_entry"));
    }
    if reverses.is_some() {
        return Err(ApiError::Conflict("cannot_reverse_reversal"));
    }
    // Fast path for the sequential case. A concurrent reversal that has not
    // committed yet is invisible here; the UNIQUE constraint catches it.
    let already: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM journal_entries WHERE reverses_entry_id = $1)",
    )
    .bind(original)
    .fetch_one(&mut *tx)
    .await?;
    if already {
        return Err(ApiError::Conflict("already_reversed"));
    }
    // A reversal cannot be dated before the entry it cancels.
    if date < parse_date(&original_date).map_err(|_| ApiError::Internal)? {
        return Err(ApiError::Unprocessable("invalid_reversal_date"));
    }

    let rows: Vec<(String, i64, i64, Option<String>)> = sqlx::query_as(
        "SELECT a.code, l.debit_halalas, l.credit_halalas, l.memo
         FROM journal_lines l JOIN accounts a ON a.id = l.account_id
         WHERE l.entry_id = $1
         ORDER BY l.line_no",
    )
    .bind(original)
    .fetch_all(&mut *tx)
    .await?;
    let lines = rows
        .into_iter()
        .map(|(account, debit, credit, memo)| JournalLine {
            account,
            debit: Money::from_halalas(credit),
            credit: Money::from_halalas(debit),
            memo,
        })
        .collect();
    let entry = JournalEntry {
        date,
        branch: BranchId(u64::try_from(branch).map_err(|_| ApiError::Internal)?),
        memo,
        lines,
    };
    let id = insert_entry(
        &mut tx,
        user.id,
        &entry,
        REVERSAL_SOURCE_TYPE,
        Some(original),
        Some(original),
    )
    .await?;
    tx.commit().await?;

    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use erp_core::EntryId;

    fn code(err: ApiError) -> String {
        format!("{err:?}")
    }

    #[test]
    fn parses_strict_dates() {
        assert_eq!(
            parse_date("2026-11-30").unwrap(),
            Date::new(2026, 11, 30).unwrap()
        );
        assert_eq!(
            parse_date("2024-02-29").unwrap(),
            Date::new(2024, 2, 29).unwrap()
        );
        for bad in [
            "2026-02-30",
            "2026-13-01",
            "2026-00-10",
            "2026-1-05",
            "0000-01-01",
            "2026/11/30",
            "2026-11-3a",
            "+026-11-30",
            "",
            "٢٠٢٦-١١-٣٠",
            "2026-11-30 ",
        ] {
            assert!(parse_date(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn parses_amounts() {
        assert_eq!(parse_amount(None).unwrap(), Money::ZERO);
        assert_eq!(parse_amount(Some("1150.00")).unwrap().halalas(), 115_000);
        assert_eq!(parse_amount(Some("0")).unwrap(), Money::ZERO);
        for bad in ["10.999", "-5", "", "99999999999999999999", "abc", "-0.01"] {
            assert!(
                matches!(
                    parse_amount(Some(bad)),
                    Err(ApiError::Unprocessable("invalid_amount"))
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn cleans_memos() {
        assert_eq!(clean_memo(None).unwrap(), None);
        assert_eq!(clean_memo(Some("  ".into())).unwrap(), None);
        assert_eq!(
            clean_memo(Some(" بيان ".into())).unwrap().as_deref(),
            Some("بيان")
        );
        assert!(clean_memo(Some("a\0b".into())).is_err());
        assert!(clean_memo(Some("م".repeat(MEMO_MAX_CHARS + 1))).is_err());
        assert!(clean_memo(Some("م".repeat(MEMO_MAX_CHARS))).is_ok());
    }

    #[test]
    fn core_errors_map_to_codes() {
        let cases = [
            (
                JournalError::TooFewLines,
                "Unprocessable(\"too_few_lines\")",
            ),
            (
                JournalError::InvalidLine { index: 0 },
                "Unprocessable(\"invalid_line\")",
            ),
            (
                JournalError::UnknownAccount("9".into()),
                "Unprocessable(\"unknown_account\")",
            ),
            (
                JournalError::NotPostable("1".into()),
                "Unprocessable(\"not_postable\")",
            ),
            (
                JournalError::Unbalanced {
                    debit: Money::ZERO,
                    credit: Money::from_halalas(1),
                },
                "Unprocessable(\"unbalanced\")",
            ),
            (JournalError::Overflow, "Unprocessable(\"amount_overflow\")"),
            (JournalError::UnknownEntry(EntryId(1)), "NotFound"),
            (
                JournalError::AlreadyReversed(EntryId(1)),
                "Conflict(\"already_reversed\")",
            ),
            (
                JournalError::CannotReverseReversal(EntryId(1)),
                "Conflict(\"cannot_reverse_reversal\")",
            ),
        ];
        for (err, expected) in cases {
            assert_eq!(code(journal_error(err)), expected);
        }
    }

    /// Only the unique violation on `reverses_entry_id` is a 409; any other
    /// unique violation stays a 500.
    #[sqlx::test(migrations = "../../migrations")]
    async fn only_the_reversal_unique_violation_maps_to_409(pool: sqlx::PgPool) {
        let mut tx = pool.begin().await.unwrap();
        // Unbalanced rows are fine here: the transaction is never committed.
        let user: i64 = sqlx::query_scalar(
            "INSERT INTO users (username, password_hash, role_id)
             SELECT 'u', 'x', id FROM roles WHERE name = 'admin' RETURNING id",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let original: i64 = sqlx::query_scalar(
            "INSERT INTO journal_entries (entry_date, branch_id, created_by)
             VALUES ('2026-11-30', 1, $1) RETURNING id",
        )
        .bind(user)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let reversal = "INSERT INTO journal_entries
                            (entry_date, branch_id, reverses_entry_id, created_by)
                        VALUES ('2026-11-30', 1, $1, $2)";
        sqlx::query(reversal)
            .bind(original)
            .bind(user)
            .execute(&mut *tx)
            .await
            .unwrap();
        let err = sqlx::query(reversal)
            .bind(original)
            .bind(user)
            .execute(&mut *tx)
            .await
            .unwrap_err();
        assert!(matches!(
            insert_error(err),
            ApiError::Conflict("already_reversed")
        ));
        drop(tx);

        let mut tx = pool.begin().await.unwrap();
        let branch = "INSERT INTO branches (code, name_ar) VALUES ('01', 'مكرر')";
        let err = sqlx::query(branch).execute(&mut *tx).await.unwrap_err();
        assert!(matches!(insert_error(err), ApiError::Internal));
    }
}
