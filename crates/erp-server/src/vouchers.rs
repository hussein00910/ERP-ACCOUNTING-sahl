//! Receipt and payment vouchers: cash in and cash out against a counter
//! account, posted through [`crate::journal::post_entry`].
//!
//! A receipt debits the cash account and credits the counter account; a
//! payment does the opposite. Each kind has its own gap-free number, taken
//! from `voucher_sequences` inside the posting transaction: the row lock
//! serializes concurrent vouchers of one kind, and a request that fails or
//! rolls back leaves the counter untouched. The number is taken as late as
//! possible, after every check that can fail without it, so a rejected
//! request never holds the lock.

use axum::{Json, extract::State, http::StatusCode};
use erp_core::{JournalEntry, JournalLine, Money};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};

use crate::{
    accounts::load_chart_from,
    auth::AuthUser,
    error::ApiError,
    journal::{
        PAYMENT_VOUCHER_SOURCE_TYPE, RECEIPT_VOUCHER_SOURCE_TYPE, clean_memo, journal_error,
        parse_amount, parse_code, parse_posting_date, post_entry, resolve_branch,
    },
    json::ApiJson,
    state::AppState,
};

#[derive(Clone, Copy)]
enum Kind {
    Receipt,
    Payment,
}

impl Kind {
    /// Key in `voucher_sequences`.
    fn sequence(self) -> &'static str {
        match self {
            Self::Receipt => "receipt",
            Self::Payment => "payment",
        }
    }

    /// `journal_entries.source_type` of the posted entry.
    fn source_type(self) -> &'static str {
        match self {
            Self::Receipt => RECEIPT_VOUCHER_SOURCE_TYPE,
            Self::Payment => PAYMENT_VOUCHER_SOURCE_TYPE,
        }
    }
}

/// Body of both voucher endpoints. Unknown fields are rejected so that a
/// typo such as `"ammount"` cannot post a voucher.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoucherIn {
    /// `YYYY-MM-DD`.
    date: String,
    /// Defaults to the branch with code `01`.
    branch_id: Option<i64>,
    /// The cash or bank account the money moves through.
    cash_account: String,
    /// The other side: customer, supplier, income or expense account...
    counter_account: String,
    /// Positive amount as a decimal string, e.g. `"500.00"`.
    amount: String,
    memo: Option<String>,
}

/// Takes the next number of `kind`. The row stays locked until the
/// transaction ends.
async fn next_number(tx: &mut Transaction<'_, Postgres>, kind: Kind) -> Result<i64, ApiError> {
    let no: Option<i64> = sqlx::query_scalar(
        "UPDATE voucher_sequences SET last_no = last_no + 1 WHERE kind = $1 RETURNING last_no",
    )
    .bind(kind.sequence())
    .fetch_optional(&mut **tx)
    .await?;
    // Both rows are seeded by the migration and never deleted.
    no.ok_or_else(|| {
        tracing::error!(kind = kind.sequence(), "voucher sequence row is missing");
        ApiError::Internal
    })
}

async fn post_voucher(
    user: AuthUser,
    state: AppState,
    body: Result<ApiJson<VoucherIn>, ApiError>,
    kind: Kind,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    user.authorize(&state.pool, "journal.post").await?;
    let ApiJson(req) = body?;

    let date = parse_posting_date(&req.date)?;
    let amount = parse_amount(Some(&req.amount))?;
    if amount.is_zero() {
        return Err(ApiError::Unprocessable("zero_amount"));
    }
    let cash = parse_code(&req.cash_account)?;
    let counter = parse_code(&req.counter_account)?;
    if cash == counter {
        return Err(ApiError::Unprocessable("same_account"));
    }
    let memo = clean_memo(req.memo)?.unwrap_or_default();

    let mut tx = state.pool.begin().await?;
    let branch = resolve_branch(&mut tx, req.branch_id).await?;
    let (debit_account, credit_account) = match kind {
        Kind::Receipt => (cash, counter),
        Kind::Payment => (counter, cash),
    };
    let line = |account: String, debit: Money, credit: Money| JournalLine {
        account,
        debit,
        credit,
        memo: None,
    };
    let entry = JournalEntry {
        date,
        branch,
        memo,
        lines: vec![
            line(debit_account, amount, Money::ZERO),
            line(credit_account, Money::ZERO, amount),
        ],
    };

    // Reject unknown or group accounts before taking a number, so a request
    // that is going to fail never queues on the sequence lock.
    let chart = load_chart_from(&mut *tx).await?;
    entry.validate(&chart).map_err(journal_error)?;

    let voucher_no = next_number(&mut tx, kind).await?;
    let id = post_entry(
        &mut tx,
        user.id,
        &entry,
        kind.source_type(),
        Some(voucher_no),
    )
    .await?;
    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(json!({ "id": id, "voucher_no": voucher_no })),
    ))
}

/// `POST /vouchers/receipt`: debits the cash account, credits the counter
/// account. Requires `journal.post`.
pub async fn receipt(
    user: AuthUser,
    State(state): State<AppState>,
    // Extracted as a Result so the permission check runs first.
    body: Result<ApiJson<VoucherIn>, ApiError>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    post_voucher(user, state, body, Kind::Receipt).await
}

/// `POST /vouchers/payment`: debits the counter account, credits the cash
/// account. Requires `journal.post`.
pub async fn payment(
    user: AuthUser,
    State(state): State<AppState>,
    body: Result<ApiJson<VoucherIn>, ApiError>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    post_voucher(user, state, body, Kind::Payment).await
}
