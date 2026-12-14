//! Inventory documents that are not invoices: stock adjustments and
//! stocktakes (which post to the ledger), transfers between warehouses
//! (which do not), and the item movement report over every stock move.
//!
//! Costs follow the perpetual weighted average that invoices keep in
//! `stock_balances`:
//!
//! - stock leaving (an adjustment down, a stocktake shortage, a transfer
//!   out) takes its share of the warehouse value at the average cost, and
//!   all of what is left when the quantity reaches zero;
//! - stock coming in through an adjustment or a stocktake surplus is valued
//!   at the unit cost given on the line, else at the current average cost;
//!   with nothing in stock and no unit cost there is nothing to value it
//!   at, so the line is refused (`cost_required`);
//! - a transfer in adds exactly the value the transfer out took.
//!
//! An adjustment or stocktake posts one entry for the net value: a gain is
//! Dr inventory, Cr the `stock_adjustment` account; a loss the opposite.
//! When gains and losses cancel out no entry is posted. Like invoices, the
//! entry cannot be reversed by hand.

use std::collections::HashSet;

use axum::{
    Json,
    extract::{Path, Query, State, rejection::PathRejection},
    http::StatusCode,
};
use erp_core::{BranchId, JournalEntry, JournalLine, Money};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Transaction};

use crate::{
    accounts::load_chart_from,
    audit::audit,
    auth::AuthUser,
    error::ApiError,
    invoices::{Lines, add, lock_stock, money, mul_div_round, posting_code, set_stock},
    journal::{
        STOCK_ADJUSTMENT_SOURCE_TYPE, clean_memo, journal_error, parse_amount, parse_date,
        parse_posting_date, post_entry,
    },
    json::ApiJson,
    masters::{format_qty, parse_qty},
    quotations::next_document_number,
    state::AppState,
};

const MAX_LINES: usize = 500;
const LIST_LIMIT: i64 = 1000;
/// Most rows the item movement report returns.
const MOVEMENT_LIMIT: i64 = 5000;
const PERMISSION: &str = "inventory.post";

/// A signed quantity such as "-2.5" or "+3" in thousandths.
fn parse_signed_qty(raw: &str) -> Result<i64, ApiError> {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix('-') {
        Ok(-parse_qty(rest)?)
    } else {
        parse_qty(s.strip_prefix('+').unwrap_or(s))
    }
}

fn overflow() -> ApiError {
    ApiError::Unprocessable("amount_overflow")
}

/// The value `qty` units take out of a stock of `q` units worth `v`.
fn value_out(q: i64, v: i64, qty: i64) -> Result<i64, ApiError> {
    if qty >= q {
        Ok(v)
    } else {
        mul_div_round(v, qty, q).ok_or_else(overflow)
    }
}

/// An active warehouse and its branch.
async fn warehouse(tx: &mut Transaction<'_, Postgres>, id: i64) -> Result<(i64, i64), ApiError> {
    sqlx::query_as("SELECT id, branch_id FROM warehouses WHERE id = $1 AND is_active")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(ApiError::Unprocessable("unknown_warehouse"))
}

/// An active stock item (services are not counted).
async fn stock_item(tx: &mut Transaction<'_, Postgres>, id: i64) -> Result<(), ApiError> {
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM items WHERE id = $1 AND kind = 'stock' AND is_active)",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    if ok {
        Ok(())
    } else {
        Err(ApiError::Unprocessable("unknown_item"))
    }
}

// ------------------------------------------------------------ adjustments

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdjustLineIn {
    item_id: i64,
    /// On an adjustment: the signed change, e.g. `"-2"` or `"5.5"`.
    qty: Option<String>,
    /// On a stocktake: the quantity counted.
    counted: Option<String>,
    /// Unit cost for stock coming in; defaults to the average cost.
    unit_cost: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdjustmentIn {
    /// `adjust` or `count`.
    kind: String,
    date: String,
    warehouse_id: i64,
    memo: Option<String>,
    lines: Vec<AdjustLineIn>,
}

struct AdjLine {
    item_id: i64,
    book: i64,
    counted: Option<i64>,
    qty: i64,
    value: i64,
}

/// `POST /stock/adjustments`: posts a stock adjustment or a stocktake.
/// Requires `inventory.post`.
pub async fn create_adjustment(
    user: AuthUser,
    State(state): State<AppState>,
    body: Result<ApiJson<AdjustmentIn>, ApiError>,
) -> Result<(StatusCode, Json<AdjustmentOut>), ApiError> {
    user.authorize(&state.pool, PERMISSION).await?;
    let ApiJson(req) = body?;
    let count = match req.kind.as_str() {
        "adjust" => false,
        "count" => true,
        _ => return Err(ApiError::Unprocessable("invalid_kind")),
    };
    let date = parse_posting_date(&req.date)?;
    let memo = clean_memo(req.memo)?.unwrap_or_default();
    if req.lines.is_empty() {
        return Err(ApiError::Unprocessable("too_few_lines"));
    }
    if req.lines.len() > MAX_LINES {
        return Err(ApiError::Unprocessable("too_many_lines"));
    }

    let mut tx = state.pool.begin().await?;
    let (warehouse_id, branch) = warehouse(&mut tx, req.warehouse_id).await?;
    // Lock rows in item order so two documents on the same items queue
    // instead of deadlocking.
    let mut sorted: Vec<&AdjustLineIn> = req.lines.iter().collect();
    sorted.sort_by_key(|l| l.item_id);
    let mut seen = HashSet::new();
    for l in &sorted {
        if !seen.insert(l.item_id) {
            return Err(ApiError::Unprocessable("duplicate_line"));
        }
        stock_item(&mut tx, l.item_id).await?;
        lock_stock(&mut tx, l.item_id, warehouse_id).await?;
    }

    let mut lines = Vec::with_capacity(req.lines.len());
    for l in &req.lines {
        let (q, v) = lock_stock(&mut tx, l.item_id, warehouse_id).await?;
        let (counted, change) = if count {
            if l.qty.is_some() {
                return Err(ApiError::Unprocessable("invalid_line"));
            }
            let c = parse_qty(
                l.counted
                    .as_deref()
                    .ok_or(ApiError::Unprocessable("invalid_quantity"))?,
            )?;
            (Some(c), c - q)
        } else {
            if l.counted.is_some() {
                return Err(ApiError::Unprocessable("invalid_line"));
            }
            let c = parse_signed_qty(
                l.qty
                    .as_deref()
                    .ok_or(ApiError::Unprocessable("invalid_quantity"))?,
            )?;
            if c == 0 {
                return Err(ApiError::Unprocessable("invalid_quantity"));
            }
            (None, c)
        };
        let unit_cost = l
            .unit_cost
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| parse_amount(Some(s)).map(|m| m.halalas()))
            .transpose()?;
        let value = if change > 0 {
            match unit_cost {
                Some(c) => mul_div_round(change, c, 1000).ok_or_else(overflow)?,
                None if q > 0 => mul_div_round(v, change, q).ok_or_else(overflow)?,
                None => return Err(ApiError::Unprocessable("cost_required")),
            }
        } else if change < 0 {
            if -change > q {
                return Err(ApiError::Unprocessable("insufficient_stock"));
            }
            -value_out(q, v, -change)?
        } else {
            0
        };
        if change != 0 {
            set_stock(
                &mut tx,
                l.item_id,
                warehouse_id,
                add(q, change)?,
                add(v, value)?,
            )
            .await?;
        }
        lines.push(AdjLine {
            item_id: l.item_id,
            book: q,
            counted,
            qty: change,
            value,
        });
    }
    if !count && lines.iter().all(|l| l.qty == 0) {
        return Err(ApiError::Unprocessable("invalid_quantity"));
    }
    let mut total: i64 = 0;
    for l in &lines {
        total = add(total, l.value)?;
    }

    let number = next_document_number(&mut tx, "stock_adjustment").await?;
    let entry_id = if total != 0 {
        let inventory = posting_code(&mut tx, "inventory").await?;
        let adjust = posting_code(&mut tx, "stock_adjustment").await?;
        let mut j = Lines::default();
        if total > 0 {
            j.debit(&inventory, total);
            j.credit(&adjust, total);
        } else {
            j.debit(&adjust, -total);
            j.credit(&inventory, -total);
        }
        let title = if count {
            "جرد مخزون"
        } else {
            "تسوية مخزون"
        };
        let entry = JournalEntry {
            date,
            branch: BranchId(u64::try_from(branch).map_err(|_| ApiError::Internal)?),
            memo: if memo.is_empty() {
                format!("{title} رقم {number}")
            } else {
                format!("{title} رقم {number}: {memo}")
            },
            lines: j
                .0
                .iter()
                .map(|(account, d, c)| JournalLine {
                    account: account.clone(),
                    debit: Money::from_halalas(*d),
                    credit: Money::from_halalas(*c),
                    memo: None,
                })
                .collect(),
        };
        let chart = load_chart_from(&mut *tx).await?;
        entry.validate(&chart).map_err(journal_error)?;
        Some(
            post_entry(
                &mut tx,
                user.id,
                &entry,
                STOCK_ADJUSTMENT_SOURCE_TYPE,
                Some(number),
            )
            .await?,
        )
    } else {
        None
    };

    let id: i64 = sqlx::query_scalar(
        "INSERT INTO stock_adjustments (number, kind, adjust_date, warehouse_id, memo,
                                        value_halalas, entry_id, created_by)
         VALUES ($1, $2, $3::date, $4, $5, $6, $7, $8) RETURNING id",
    )
    .bind(number)
    .bind(&req.kind)
    .bind(date.to_string())
    .bind(warehouse_id)
    .bind(&memo)
    .bind(total)
    .bind(entry_id)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;
    for (i, l) in lines.iter().enumerate() {
        sqlx::query(
            "INSERT INTO stock_adjustment_lines (adjustment_id, line_no, item_id, book_milli,
                                                 counted_milli, qty_milli, value_halalas)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(id)
        .bind(i32::try_from(i + 1).map_err(|_| ApiError::Internal)?)
        .bind(l.item_id)
        .bind(l.book)
        .bind(l.counted)
        .bind(l.qty)
        .bind(l.value)
        .execute(&mut *tx)
        .await?;
        if l.qty != 0 {
            sqlx::query(
                "INSERT INTO stock_moves (item_id, warehouse_id, move_date, qty_milli,
                                          value_halalas, adjustment_id)
                 VALUES ($1, $2, $3::date, $4, $5, $6)",
            )
            .bind(l.item_id)
            .bind(warehouse_id)
            .bind(date.to_string())
            .bind(l.qty)
            .bind(l.value)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
    }
    audit(
        &mut tx,
        Some(user.id),
        "stock_adjustment.post",
        "stock_adjustment",
        Some(id),
        json!({ "kind": req.kind, "number": number, "value": money(total) }),
    )
    .await?;
    tx.commit().await?;
    let out = load_adjustment(&state, id)
        .await?
        .ok_or(ApiError::Internal)?;
    Ok((StatusCode::CREATED, Json(out)))
}

#[derive(sqlx::FromRow)]
struct AdjLineDb {
    line_no: i32,
    item_id: i64,
    code: String,
    name_ar: String,
    name_en: Option<String>,
    unit_ar: String,
    book_milli: i64,
    counted_milli: Option<i64>,
    qty_milli: i64,
    value_halalas: i64,
}

#[derive(Serialize)]
pub struct AdjustLineOut {
    line_no: i32,
    item_id: i64,
    item_code: String,
    item_name_ar: String,
    item_name_en: Option<String>,
    unit_ar: String,
    book_qty: String,
    counted_qty: Option<String>,
    qty: String,
    value: String,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct AdjustmentOut {
    id: i64,
    number: i64,
    kind: String,
    date: String,
    warehouse_id: i64,
    warehouse_code: String,
    warehouse_name_ar: String,
    warehouse_name_en: Option<String>,
    memo: String,
    #[sqlx(skip)]
    value: String,
    #[serde(skip)]
    value_halalas: i64,
    entry_id: Option<i64>,
    created_by: String,
    created_at: String,
    #[sqlx(skip)]
    lines: Vec<AdjustLineOut>,
}

macro_rules! select_adjustment {
    () => {
        "SELECT a.id, a.number, a.kind, to_char(a.adjust_date, 'YYYY-MM-DD') AS date,
                a.warehouse_id, w.code AS warehouse_code, w.name_ar AS warehouse_name_ar,
                w.name_en AS warehouse_name_en, a.memo, a.value_halalas, a.entry_id,
                u.username AS created_by,
                to_char(a.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS created_at
         FROM stock_adjustments a
         JOIN warehouses w ON w.id = a.warehouse_id
         JOIN users u ON u.id = a.created_by"
    };
}

async fn load_adjustment(state: &AppState, id: i64) -> Result<Option<AdjustmentOut>, ApiError> {
    let row: Option<AdjustmentOut> =
        sqlx::query_as(concat!(select_adjustment!(), " WHERE a.id = $1"))
            .bind(id)
            .fetch_optional(&state.pool)
            .await?;
    let Some(mut a) = row else {
        return Ok(None);
    };
    a.value = money(a.value_halalas);
    let rows: Vec<AdjLineDb> = sqlx::query_as(
        "SELECT l.line_no, l.item_id, it.code, it.name_ar, it.name_en, it.unit_ar,
                    l.book_milli, l.counted_milli, l.qty_milli, l.value_halalas
             FROM stock_adjustment_lines l JOIN items it ON it.id = l.item_id
             WHERE l.adjustment_id = $1 ORDER BY l.line_no",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?;
    a.lines = rows
        .into_iter()
        .map(|r| AdjustLineOut {
            line_no: r.line_no,
            item_id: r.item_id,
            item_code: r.code,
            item_name_ar: r.name_ar,
            item_name_en: r.name_en,
            unit_ar: r.unit_ar,
            book_qty: format_qty(r.book_milli),
            counted_qty: r.counted_milli.map(format_qty),
            qty: format_qty(r.qty_milli),
            value: money(r.value_halalas),
        })
        .collect();
    Ok(Some(a))
}

/// `GET /stock/adjustments/{id}`.
pub async fn get_adjustment(
    _user: AuthUser,
    State(state): State<AppState>,
    path: Result<Path<i64>, PathRejection>,
) -> Result<Json<AdjustmentOut>, ApiError> {
    let Path(id) = path.map_err(|_| ApiError::NotFound)?;
    load_adjustment(&state, id)
        .await?
        .map(Json)
        .ok_or(ApiError::NotFound)
}

/// `GET /stock/adjustments`: newest first, without lines.
pub async fn list_adjustments(
    _user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<AdjustmentOut>>, ApiError> {
    let mut rows: Vec<AdjustmentOut> = sqlx::query_as(concat!(
        select_adjustment!(),
        " ORDER BY a.adjust_date DESC, a.id DESC LIMIT $1"
    ))
    .bind(LIST_LIMIT)
    .fetch_all(&state.pool)
    .await?;
    for r in &mut rows {
        r.value = money(r.value_halalas);
    }
    Ok(Json(rows))
}

// -------------------------------------------------------------- transfers

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferLineIn {
    item_id: i64,
    qty: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferIn {
    date: String,
    from_warehouse_id: i64,
    to_warehouse_id: i64,
    memo: Option<String>,
    lines: Vec<TransferLineIn>,
}

/// `POST /stock/transfers`: moves stock between two warehouses at its
/// average cost. Requires `inventory.post`.
pub async fn create_transfer(
    user: AuthUser,
    State(state): State<AppState>,
    body: Result<ApiJson<TransferIn>, ApiError>,
) -> Result<(StatusCode, Json<TransferOut>), ApiError> {
    user.authorize(&state.pool, PERMISSION).await?;
    let ApiJson(req) = body?;
    let date = parse_posting_date(&req.date)?;
    let memo = clean_memo(req.memo)?.unwrap_or_default();
    if req.from_warehouse_id == req.to_warehouse_id {
        return Err(ApiError::Unprocessable("same_warehouse"));
    }
    if req.lines.is_empty() {
        return Err(ApiError::Unprocessable("too_few_lines"));
    }
    if req.lines.len() > MAX_LINES {
        return Err(ApiError::Unprocessable("too_many_lines"));
    }

    let mut tx = state.pool.begin().await?;
    let (from, _) = warehouse(&mut tx, req.from_warehouse_id).await?;
    let (to, _) = warehouse(&mut tx, req.to_warehouse_id).await?;
    let mut parsed = Vec::with_capacity(req.lines.len());
    let mut seen = HashSet::new();
    for l in &req.lines {
        let qty = parse_qty(&l.qty)?;
        if qty == 0 {
            return Err(ApiError::Unprocessable("invalid_quantity"));
        }
        if !seen.insert(l.item_id) {
            return Err(ApiError::Unprocessable("duplicate_line"));
        }
        stock_item(&mut tx, l.item_id).await?;
        parsed.push((l.item_id, qty));
    }
    // Lock every row in (item, warehouse) order, so transfers in opposite
    // directions queue instead of deadlocking.
    let mut keys: Vec<(i64, i64)> = parsed
        .iter()
        .flat_map(|(item, _)| [(*item, from), (*item, to)])
        .collect();
    keys.sort_unstable();
    for (item, wh) in keys {
        lock_stock(&mut tx, item, wh).await?;
    }

    let mut lines = Vec::with_capacity(parsed.len());
    let mut total: i64 = 0;
    for (item, qty) in parsed {
        let (q, v) = lock_stock(&mut tx, item, from).await?;
        if qty > q {
            return Err(ApiError::Unprocessable("insufficient_stock"));
        }
        let value = value_out(q, v, qty)?;
        set_stock(&mut tx, item, from, q - qty, v - value).await?;
        let (q2, v2) = lock_stock(&mut tx, item, to).await?;
        set_stock(&mut tx, item, to, add(q2, qty)?, add(v2, value)?).await?;
        total = add(total, value)?;
        lines.push((item, qty, value));
    }

    let number = next_document_number(&mut tx, "stock_transfer").await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO stock_transfers (number, transfer_date, from_warehouse_id, to_warehouse_id,
                                      memo, value_halalas, created_by)
         VALUES ($1, $2::date, $3, $4, $5, $6, $7) RETURNING id",
    )
    .bind(number)
    .bind(date.to_string())
    .bind(from)
    .bind(to)
    .bind(&memo)
    .bind(total)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;
    for (i, (item, qty, value)) in lines.iter().enumerate() {
        sqlx::query(
            "INSERT INTO stock_transfer_lines (transfer_id, line_no, item_id, qty_milli, value_halalas)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(id)
        .bind(i32::try_from(i + 1).map_err(|_| ApiError::Internal)?)
        .bind(item)
        .bind(qty)
        .bind(value)
        .execute(&mut *tx)
        .await?;
        for (wh, sign) in [(from, -1i64), (to, 1)] {
            sqlx::query(
                "INSERT INTO stock_moves (item_id, warehouse_id, move_date, qty_milli,
                                          value_halalas, transfer_id)
                 VALUES ($1, $2, $3::date, $4, $5, $6)",
            )
            .bind(item)
            .bind(wh)
            .bind(date.to_string())
            .bind(sign * qty)
            .bind(sign * value)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
    }
    audit(
        &mut tx,
        Some(user.id),
        "stock_transfer.post",
        "stock_transfer",
        Some(id),
        json!({ "number": number, "value": money(total) }),
    )
    .await?;
    tx.commit().await?;
    let out = load_transfer(&state, id).await?.ok_or(ApiError::Internal)?;
    Ok((StatusCode::CREATED, Json(out)))
}

#[derive(sqlx::FromRow)]
struct TransferLineDb {
    line_no: i32,
    item_id: i64,
    code: String,
    name_ar: String,
    name_en: Option<String>,
    unit_ar: String,
    qty_milli: i64,
    value_halalas: i64,
}

#[derive(Serialize)]
pub struct TransferLineOut {
    line_no: i32,
    item_id: i64,
    item_code: String,
    item_name_ar: String,
    item_name_en: Option<String>,
    unit_ar: String,
    qty: String,
    value: String,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct TransferOut {
    id: i64,
    number: i64,
    date: String,
    from_warehouse_id: i64,
    from_warehouse_code: String,
    from_warehouse_name_ar: String,
    to_warehouse_id: i64,
    to_warehouse_code: String,
    to_warehouse_name_ar: String,
    memo: String,
    #[sqlx(skip)]
    value: String,
    #[serde(skip)]
    value_halalas: i64,
    created_by: String,
    created_at: String,
    #[sqlx(skip)]
    lines: Vec<TransferLineOut>,
}

macro_rules! select_transfer {
    () => {
        "SELECT t.id, t.number, to_char(t.transfer_date, 'YYYY-MM-DD') AS date,
                t.from_warehouse_id, f.code AS from_warehouse_code, f.name_ar AS from_warehouse_name_ar,
                t.to_warehouse_id, d.code AS to_warehouse_code, d.name_ar AS to_warehouse_name_ar,
                t.memo, t.value_halalas, u.username AS created_by,
                to_char(t.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS created_at
         FROM stock_transfers t
         JOIN warehouses f ON f.id = t.from_warehouse_id
         JOIN warehouses d ON d.id = t.to_warehouse_id
         JOIN users u ON u.id = t.created_by"
    };
}

async fn load_transfer(state: &AppState, id: i64) -> Result<Option<TransferOut>, ApiError> {
    let row: Option<TransferOut> = sqlx::query_as(concat!(select_transfer!(), " WHERE t.id = $1"))
        .bind(id)
        .fetch_optional(&state.pool)
        .await?;
    let Some(mut t) = row else {
        return Ok(None);
    };
    t.value = money(t.value_halalas);
    let rows: Vec<TransferLineDb> = sqlx::query_as(
        "SELECT l.line_no, l.item_id, it.code, it.name_ar, it.name_en, it.unit_ar,
                l.qty_milli, l.value_halalas
         FROM stock_transfer_lines l JOIN items it ON it.id = l.item_id
         WHERE l.transfer_id = $1 ORDER BY l.line_no",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?;
    t.lines = rows
        .into_iter()
        .map(|r| TransferLineOut {
            line_no: r.line_no,
            item_id: r.item_id,
            item_code: r.code,
            item_name_ar: r.name_ar,
            item_name_en: r.name_en,
            unit_ar: r.unit_ar,
            qty: format_qty(r.qty_milli),
            value: money(r.value_halalas),
        })
        .collect();
    Ok(Some(t))
}

/// `GET /stock/transfers/{id}`.
pub async fn get_transfer(
    _user: AuthUser,
    State(state): State<AppState>,
    path: Result<Path<i64>, PathRejection>,
) -> Result<Json<TransferOut>, ApiError> {
    let Path(id) = path.map_err(|_| ApiError::NotFound)?;
    load_transfer(&state, id)
        .await?
        .map(Json)
        .ok_or(ApiError::NotFound)
}

/// `GET /stock/transfers`: newest first, without lines.
pub async fn list_transfers(
    _user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<TransferOut>>, ApiError> {
    let mut rows: Vec<TransferOut> = sqlx::query_as(concat!(
        select_transfer!(),
        " ORDER BY t.transfer_date DESC, t.id DESC LIMIT $1"
    ))
    .bind(LIST_LIMIT)
    .fetch_all(&state.pool)
    .await?;
    for r in &mut rows {
        r.value = money(r.value_halalas);
    }
    Ok(Json(rows))
}

// ---------------------------------------------------------- item movement

#[derive(Deserialize)]
pub struct MovementQuery {
    item_id: i64,
    warehouse_id: Option<i64>,
    from: String,
    to: String,
}

#[derive(Serialize)]
pub struct MovementRow {
    date: String,
    /// `sale`, `sale_return`, `purchase`, `purchase_return`, `adjust`,
    /// `count`, `transfer_in` or `transfer_out`.
    doc_type: String,
    doc_id: i64,
    doc_number: i64,
    warehouse_code: String,
    /// Customer or supplier on invoices.
    party_name: Option<String>,
    qty_in: String,
    qty_out: String,
    /// Signed value moved.
    value: String,
    balance_qty: String,
    balance_value: String,
}

#[derive(Serialize)]
pub struct MovementReport {
    item_id: i64,
    item_code: String,
    item_name_ar: String,
    item_name_en: Option<String>,
    unit_ar: String,
    unit_en: Option<String>,
    warehouse_id: Option<i64>,
    from: String,
    to: String,
    opening_qty: String,
    opening_value: String,
    total_in: String,
    total_out: String,
    closing_qty: String,
    closing_value: String,
    rows: Vec<MovementRow>,
    /// More moves exist than the report lists.
    truncated: bool,
}

#[derive(sqlx::FromRow)]
struct ItemNames {
    code: String,
    name_ar: String,
    name_en: Option<String>,
    unit_ar: String,
    unit_en: Option<String>,
}

#[derive(sqlx::FromRow)]
struct MoveDb {
    date: String,
    doc_type: String,
    doc_id: i64,
    doc_number: i64,
    warehouse_code: String,
    party_name: Option<String>,
    qty_milli: i64,
    value_halalas: i64,
}

/// `GET /reports/item-movement?item_id=&warehouse_id=&from=&to=`: the
/// opening balance, every move in the period with its document and running
/// balance, and the closing balance, in one warehouse or all of them.
/// Requires `reports.read`.
pub async fn item_movement(
    user: AuthUser,
    State(state): State<AppState>,
    query: Result<Query<MovementQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<MovementReport>, ApiError> {
    user.authorize(&state.pool, "reports.read").await?;
    let Query(q) = query.map_err(|_| ApiError::Unprocessable("invalid_body"))?;
    let from = parse_date(&q.from)?;
    let to = parse_date(&q.to)?;
    if from > to {
        return Err(ApiError::Unprocessable("invalid_range"));
    }
    let item: Option<ItemNames> = sqlx::query_as(
        "SELECT code, name_ar, name_en, unit_ar, unit_en FROM items WHERE id = $1 AND kind = 'stock'",
    )
    .bind(q.item_id)
    .fetch_optional(&state.pool)
    .await?;
    let ItemNames {
        code,
        name_ar,
        name_en,
        unit_ar,
        unit_en,
    } = item.ok_or(ApiError::Unprocessable("unknown_item"))?;
    if let Some(wh) = q.warehouse_id {
        let ok: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM warehouses WHERE id = $1)")
            .bind(wh)
            .fetch_one(&state.pool)
            .await?;
        if !ok {
            return Err(ApiError::Unprocessable("unknown_warehouse"));
        }
    }
    let (open_qty, open_value): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(qty_milli), 0)::BIGINT, COALESCE(SUM(value_halalas), 0)::BIGINT
         FROM stock_moves
         WHERE item_id = $1 AND ($2::bigint IS NULL OR warehouse_id = $2) AND move_date < $3::date",
    )
    .bind(q.item_id)
    .bind(q.warehouse_id)
    .bind(from.to_string())
    .fetch_one(&state.pool)
    .await?;
    let moves: Vec<MoveDb> = sqlx::query_as(
        "SELECT to_char(m.move_date, 'YYYY-MM-DD') AS date,
                CASE WHEN m.invoice_id IS NOT NULL THEN i.kind
                     WHEN m.adjustment_id IS NOT NULL THEN a.kind
                     WHEN m.qty_milli > 0 THEN 'transfer_in'
                     ELSE 'transfer_out' END AS doc_type,
                COALESCE(m.invoice_id, m.adjustment_id, m.transfer_id, 0) AS doc_id,
                COALESCE(i.number, a.number, t.number, 0) AS doc_number,
                w.code AS warehouse_code, p.name_ar AS party_name,
                m.qty_milli, m.value_halalas
         FROM stock_moves m
         JOIN warehouses w ON w.id = m.warehouse_id
         LEFT JOIN invoices i ON i.id = m.invoice_id
         LEFT JOIN parties p ON p.id = i.party_id
         LEFT JOIN stock_adjustments a ON a.id = m.adjustment_id
         LEFT JOIN stock_transfers t ON t.id = m.transfer_id
         WHERE m.item_id = $1 AND ($2::bigint IS NULL OR m.warehouse_id = $2)
           AND m.move_date BETWEEN $3::date AND $4::date
         ORDER BY m.move_date, m.id
         LIMIT $5",
    )
    .bind(q.item_id)
    .bind(q.warehouse_id)
    .bind(from.to_string())
    .bind(to.to_string())
    .bind(MOVEMENT_LIMIT + 1)
    .fetch_all(&state.pool)
    .await?;
    let truncated = moves.len() as i64 > MOVEMENT_LIMIT;
    let (mut bq, mut bv) = (open_qty, open_value);
    let (mut tin, mut tout) = (0i64, 0i64);
    let mut rows = Vec::with_capacity(moves.len());
    for m in moves.into_iter().take(MOVEMENT_LIMIT as usize) {
        bq += m.qty_milli;
        bv += m.value_halalas;
        if m.qty_milli > 0 {
            tin += m.qty_milli;
        } else {
            tout -= m.qty_milli;
        }
        rows.push(MovementRow {
            date: m.date,
            doc_type: m.doc_type,
            doc_id: m.doc_id,
            doc_number: m.doc_number,
            warehouse_code: m.warehouse_code,
            party_name: m.party_name,
            qty_in: format_qty(m.qty_milli.max(0)),
            qty_out: format_qty((-m.qty_milli).max(0)),
            value: money(m.value_halalas),
            balance_qty: format_qty(bq),
            balance_value: money(bv),
        });
    }
    Ok(Json(MovementReport {
        item_id: q.item_id,
        item_code: code,
        item_name_ar: name_ar,
        item_name_en: name_en,
        unit_ar,
        unit_en,
        warehouse_id: q.warehouse_id,
        from: from.to_string(),
        to: to.to_string(),
        opening_qty: format_qty(open_qty),
        opening_value: money(open_value),
        total_in: format_qty(tin),
        total_out: format_qty(tout),
        closing_qty: format_qty(bq),
        closing_value: money(bv),
        rows,
        truncated,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_quantities() {
        assert_eq!(parse_signed_qty("-2.5").unwrap(), -2500);
        assert_eq!(parse_signed_qty("+3").unwrap(), 3000);
        assert_eq!(parse_signed_qty(" 1 ").unwrap(), 1000);
        assert!(parse_signed_qty("--1").is_err());
        assert!(parse_signed_qty("-").is_err());
    }

    #[test]
    fn value_out_takes_everything_at_zero() {
        assert_eq!(value_out(3000, 1000, 1000).unwrap(), 333);
        assert_eq!(value_out(3000, 1000, 3000).unwrap(), 1000);
    }
}
