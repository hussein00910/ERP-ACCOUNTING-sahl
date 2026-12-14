//! Sales and purchase invoices, their returns, and the perpetual stock they
//! move.
//!
//! Posting an invoice is one transaction: it checks the lines, moves the
//! stock of `stock` items (weighted average cost per item and warehouse),
//! takes the next gap-free number of its kind, posts the journal entry
//! through [`crate::journal::post_entry`] and stores the invoice. A posted
//! invoice is never edited, and its entry cannot be reversed by hand; a
//! return is a new invoice pointing at the original one.
//!
//! The entries, with "money" being the cash account for a cash invoice and
//! the party's own account for a credit one:
//!
//! - sale: Dr money (total); Cr sales (net), Cr output VAT; for stock lines
//!   Dr cost of goods sold, Cr inventory (average cost).
//! - sale return: the opposite, with the stock coming back at the cost the
//!   original sale took out.
//! - purchase: Dr inventory (stock lines) or purchases (services), Dr input
//!   VAT; Cr money.
//! - purchase return: the opposite. The stock leaves at the returned price;
//!   if that does not match what is left in stock, the difference goes to
//!   cost of goods sold.
//!
//! VAT is computed per line, rounded half up to the halala, which is how
//! each line's VAT amount is shown on the invoice.

use std::collections::HashMap;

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
    accounts::{load_chart_from, text_ok},
    audit::audit,
    auth::AuthUser,
    error::ApiError,
    journal::{
        PURCHASE_INVOICE_SOURCE_TYPE, PURCHASE_RETURN_SOURCE_TYPE, SALES_INVOICE_SOURCE_TYPE,
        SALES_RETURN_SOURCE_TYPE, clean_memo, journal_error, parse_amount, parse_date,
        parse_posting_date, post_entry,
    },
    json::ApiJson,
    masters::{format_qty, parse_qty},
    state::AppState,
};

/// Most lines on one invoice.
const MAX_LINES: usize = 500;
/// Longest supplier invoice reference, in characters.
const REF_MAX_CHARS: usize = 64;
/// Most invoices one list returns.
const LIST_LIMIT: i64 = 1000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Sale,
    SaleReturn,
    Purchase,
    PurchaseReturn,
}

impl Kind {
    fn parse(s: &str) -> Result<Self, ApiError> {
        Ok(match s {
            "sale" => Self::Sale,
            "sale_return" => Self::SaleReturn,
            "purchase" => Self::Purchase,
            "purchase_return" => Self::PurchaseReturn,
            _ => return Err(ApiError::Unprocessable("invalid_kind")),
        })
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Sale => "sale",
            Self::SaleReturn => "sale_return",
            Self::Purchase => "purchase",
            Self::PurchaseReturn => "purchase_return",
        }
    }

    fn is_return(self) -> bool {
        matches!(self, Self::SaleReturn | Self::PurchaseReturn)
    }

    fn is_sales_side(self) -> bool {
        matches!(self, Self::Sale | Self::SaleReturn)
    }

    /// The kind of invoice a return of this kind points at.
    fn original(self) -> Self {
        match self {
            Self::SaleReturn => Self::Sale,
            Self::PurchaseReturn => Self::Purchase,
            other => other,
        }
    }

    /// Does this invoice bring stock in?
    fn stock_in(self) -> bool {
        matches!(self, Self::Purchase | Self::SaleReturn)
    }

    fn party_kind(self) -> &'static str {
        if self.is_sales_side() {
            "customer"
        } else {
            "supplier"
        }
    }

    fn permission(self) -> &'static str {
        if self.is_sales_side() {
            "sales.post"
        } else {
            "purchases.post"
        }
    }

    fn source_type(self) -> &'static str {
        match self {
            Self::Sale => SALES_INVOICE_SOURCE_TYPE,
            Self::SaleReturn => SALES_RETURN_SOURCE_TYPE,
            Self::Purchase => PURCHASE_INVOICE_SOURCE_TYPE,
            Self::PurchaseReturn => PURCHASE_RETURN_SOURCE_TYPE,
        }
    }

    fn title_ar(self) -> &'static str {
        match self {
            Self::Sale => "فاتورة مبيعات",
            Self::SaleReturn => "مرتجع مبيعات",
            Self::Purchase => "فاتورة مشتريات",
            Self::PurchaseReturn => "مرتجع مشتريات",
        }
    }
}

// ------------------------------------------------------------- arithmetic

/// `a * b / d` rounded half up, for non-negative inputs. `None` on overflow.
pub(crate) fn mul_div_round(a: i64, b: i64, d: i64) -> Option<i64> {
    if a < 0 || b < 0 || d <= 0 {
        return None;
    }
    let p = i128::from(a) * i128::from(b);
    let q = (p + i128::from(d) / 2) / i128::from(d);
    i64::try_from(q).ok()
}

/// Line amount before discount: quantity (milli-units) × unit price.
pub(crate) fn gross(qty_milli: i64, price: i64) -> Result<i64, ApiError> {
    mul_div_round(qty_milli, price, 1000).ok_or(ApiError::Unprocessable("amount_overflow"))
}

/// VAT of a net amount at `rate_bp` basis points, rounded half up.
pub(crate) fn vat_of(net: i64, rate_bp: i32) -> Result<i64, ApiError> {
    mul_div_round(net, i64::from(rate_bp), 10_000).ok_or(ApiError::Unprocessable("amount_overflow"))
}

/// The share of `whole` for `part` of `of` units; the last share (when
/// `done + part == of`) takes exactly what is left, so the shares always
/// add up to `whole`.
fn share(whole: i64, taken: i64, part: i64, done: i64, of: i64) -> Result<i64, ApiError> {
    if done + part == of {
        return Ok(whole - taken);
    }
    mul_div_round(whole, part, of).ok_or(ApiError::Unprocessable("amount_overflow"))
}

pub(crate) fn add(a: i64, b: i64) -> Result<i64, ApiError> {
    a.checked_add(b)
        .ok_or(ApiError::Unprocessable("amount_overflow"))
}

// --------------------------------------------------------------- requests

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineIn {
    /// Required on invoices; on returns the item comes from the original line.
    pub(crate) item_id: Option<i64>,
    /// Quantity, up to 3 decimals, e.g. `"2.5"`.
    pub(crate) qty: String,
    /// Unit price before VAT. Sales default to the item's sale price;
    /// purchases must give it. Ignored on returns.
    pub(crate) price: Option<String>,
    /// Discount amount on the line, before VAT.
    pub(crate) discount: Option<String>,
    /// On returns: the line number on the original invoice.
    pub(crate) original_line: Option<i32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvoiceIn {
    /// `sale`, `sale_return`, `purchase` or `purchase_return`.
    pub(crate) kind: String,
    /// `YYYY-MM-DD`.
    pub(crate) date: String,
    /// `cash` or `credit`.
    pub(crate) payment: String,
    /// Customer or supplier; required for credit. Returns take the original's.
    pub(crate) party_id: Option<i64>,
    /// Defaults to warehouse `01`. Returns take the original's.
    pub(crate) warehouse_id: Option<i64>,
    /// Required on returns: the invoice being returned.
    pub(crate) original_id: Option<i64>,
    /// The supplier's own invoice number.
    pub(crate) party_ref: Option<String>,
    pub(crate) memo: Option<String>,
    pub(crate) lines: Vec<LineIn>,
}

/// One line, checked and priced, ready to store.
struct Line {
    item_id: i64,
    stock: bool,
    qty: i64,
    price: i64,
    discount: i64,
    net: i64,
    rate_bp: i32,
    vat: i64,
    /// Stock value moved by the line.
    cost: i64,
    original_line_no: Option<i32>,
}

#[derive(sqlx::FromRow)]
struct ItemInfo {
    kind: String,
    sale_price_halalas: i64,
    vat_rate_bp: i32,
    is_active: bool,
}

#[derive(sqlx::FromRow)]
struct OriginalLine {
    item_id: i64,
    qty_milli: i64,
    price_halalas: i64,
    discount_halalas: i64,
    net_halalas: i64,
    vat_rate_bp: i32,
    vat_halalas: i64,
    cost_halalas: i64,
    stock: bool,
}

/// Quantity and amounts already returned against one original line.
#[derive(Default, Clone, Copy)]
struct Returned {
    qty: i64,
    net: i64,
    vat: i64,
    cost: i64,
    discount: i64,
}

/// Takes the next number of `kind`; the row stays locked until commit.
async fn next_number(tx: &mut Transaction<'_, Postgres>, kind: Kind) -> Result<i64, ApiError> {
    sqlx::query_scalar(
        "UPDATE invoice_sequences SET last_no = last_no + 1 WHERE kind = $1 RETURNING last_no",
    )
    .bind(kind.as_str())
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(|| {
        tracing::error!(kind = kind.as_str(), "invoice sequence row is missing");
        ApiError::Internal
    })
}

/// The account code configured for a posting key.
pub(crate) async fn posting_code(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
) -> Result<String, ApiError> {
    sqlx::query_scalar(
        "SELECT a.code FROM posting_accounts p JOIN accounts a ON a.id = p.account_id
         WHERE p.key = $1",
    )
    .bind(key)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(ApiError::Unprocessable("setting_missing"))
}

/// The stock row of an item in a warehouse, created empty if missing and
/// locked until commit.
pub(crate) async fn lock_stock(
    tx: &mut Transaction<'_, Postgres>,
    item: i64,
    warehouse: i64,
) -> Result<(i64, i64), ApiError> {
    sqlx::query(
        "INSERT INTO stock_balances (item_id, warehouse_id) VALUES ($1, $2)
         ON CONFLICT DO NOTHING",
    )
    .bind(item)
    .bind(warehouse)
    .execute(&mut **tx)
    .await?;
    Ok(sqlx::query_as(
        "SELECT qty_milli, value_halalas FROM stock_balances
         WHERE item_id = $1 AND warehouse_id = $2 FOR UPDATE",
    )
    .bind(item)
    .bind(warehouse)
    .fetch_one(&mut **tx)
    .await?)
}

pub(crate) async fn set_stock(
    tx: &mut Transaction<'_, Postgres>,
    item: i64,
    warehouse: i64,
    qty: i64,
    value: i64,
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE stock_balances SET qty_milli = $3, value_halalas = $4
         WHERE item_id = $1 AND warehouse_id = $2",
    )
    .bind(item)
    .bind(warehouse)
    .bind(qty)
    .bind(value)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Collects journal lines, merging amounts on the same account and side and
/// leaving out zero amounts.
#[derive(Default)]
pub(crate) struct Lines(pub(crate) Vec<(String, i64, i64)>);

impl Lines {
    pub(crate) fn debit(&mut self, account: &str, amount: i64) {
        self.push(account, amount, 0);
    }
    pub(crate) fn credit(&mut self, account: &str, amount: i64) {
        self.push(account, 0, amount);
    }
    fn push(&mut self, account: &str, debit: i64, credit: i64) {
        if debit == 0 && credit == 0 {
            return;
        }
        let side_debit = debit > 0;
        if let Some(row) = self
            .0
            .iter_mut()
            .find(|(a, d, _)| a == account && (*d > 0) == side_debit)
        {
            row.1 += debit;
            row.2 += credit;
        } else {
            self.0.push((account.to_string(), debit, credit));
        }
    }
}

/// `POST /invoices`: posts a sales or purchase invoice or a return.
/// Requires `sales.post` or `purchases.post`.
pub async fn create(
    user: AuthUser,
    State(state): State<AppState>,
    body: Result<ApiJson<InvoiceIn>, ApiError>,
) -> Result<(StatusCode, Json<InvoiceOut>), ApiError> {
    // The kind decides the permission, so read the body first; nothing is
    // written before the check.
    let ApiJson(req) = match body {
        Ok(b) => b,
        Err(e) => {
            // Still deny an unauthorized caller before reporting a bad body.
            if !user.permissions.contains("sales.post")
                && !user.permissions.contains("purchases.post")
            {
                user.authorize(&state.pool, "sales.post").await?;
            }
            return Err(e);
        }
    };
    let kind = Kind::parse(&req.kind)?;
    user.authorize(&state.pool, kind.permission()).await?;

    let mut tx = state.pool.begin().await?;
    let id = post_invoice(&mut tx, user.id, kind, req).await?;
    tx.commit().await?;
    if matches!(kind, Kind::Sale | Kind::SaleReturn) {
        crate::zatca::after_posting(state.pool.clone(), id);
    }

    let out = load(&state, id).await?.ok_or(ApiError::Internal)?;
    Ok((StatusCode::CREATED, Json(out)))
}

/// Posts one invoice inside `tx` (the caller commits) and returns its id.
/// The caller has checked the permission for `kind`.
pub(crate) async fn post_invoice(
    tx: &mut Transaction<'_, Postgres>,
    user_id: i64,
    kind: Kind,
    req: InvoiceIn,
) -> Result<i64, ApiError> {
    let date = parse_posting_date(&req.date)?;
    let payment = match req.payment.as_str() {
        "cash" | "credit" => req.payment.clone(),
        _ => return Err(ApiError::Unprocessable("invalid_payment")),
    };
    let memo = clean_memo(req.memo)?.unwrap_or_default();
    let party_ref = req
        .party_ref
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if party_ref
        .as_deref()
        .is_some_and(|s| !text_ok(s, REF_MAX_CHARS))
    {
        return Err(ApiError::Unprocessable("invalid_ref"));
    }
    if req.lines.is_empty() {
        return Err(ApiError::Unprocessable("too_few_lines"));
    }
    if req.lines.len() > MAX_LINES {
        return Err(ApiError::Unprocessable("too_many_lines"));
    }

    // Header: party and warehouse, or the original invoice's for a return.
    let (party_id, warehouse_id, original_id) = if kind.is_return() {
        let id = req
            .original_id
            .ok_or(ApiError::Unprocessable("unknown_invoice"))?;
        // Locked so two returns of one invoice queue, and cannot both return
        // the same quantity.
        let row: Option<(String, Option<i64>, i64)> = sqlx::query_as(
            "SELECT kind, party_id, warehouse_id FROM invoices WHERE id = $1 FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
        let (orig_kind, party, warehouse) =
            row.ok_or(ApiError::Unprocessable("unknown_invoice"))?;
        if orig_kind != kind.original().as_str() {
            return Err(ApiError::Unprocessable("invalid_original"));
        }
        (party, warehouse, Some(id))
    } else {
        if req.original_id.is_some() {
            return Err(ApiError::Unprocessable("invalid_original"));
        }
        let party = match req.party_id {
            Some(id) => {
                let ok: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM parties WHERE id = $1 AND kind = $2 AND is_active)",
                )
                .bind(id)
                .bind(kind.party_kind())
                .fetch_one(&mut **tx)
                .await?;
                if !ok {
                    return Err(ApiError::Unprocessable("unknown_party"));
                }
                Some(id)
            }
            None => None,
        };
        let warehouse: Option<i64> = match req.warehouse_id {
            Some(id) => {
                sqlx::query_scalar("SELECT id FROM warehouses WHERE id = $1 AND is_active")
                    .bind(id)
                    .fetch_optional(&mut **tx)
                    .await?
            }
            None => {
                sqlx::query_scalar("SELECT id FROM warehouses WHERE code = '01' AND is_active")
                    .fetch_optional(&mut **tx)
                    .await?
            }
        };
        (
            party,
            warehouse.ok_or(ApiError::Unprocessable("unknown_warehouse"))?,
            None,
        )
    };
    if payment == "credit" && party_id.is_none() {
        return Err(ApiError::Unprocessable("party_required"));
    }
    let branch: i64 = sqlx::query_scalar("SELECT branch_id FROM warehouses WHERE id = $1")
        .bind(warehouse_id)
        .fetch_one(&mut **tx)
        .await?;

    // Lines.
    let mut lines = Vec::with_capacity(req.lines.len());
    let mut returned: HashMap<i32, Returned> = HashMap::new();
    for l in req.lines {
        let qty = parse_qty(&l.qty)?;
        if qty == 0 {
            return Err(ApiError::Unprocessable("invalid_quantity"));
        }
        if let Some(original) = original_id {
            let no = l
                .original_line
                .ok_or(ApiError::Unprocessable("invalid_line"))?;
            let orig: OriginalLine = sqlx::query_as(
                "SELECT l.item_id, l.qty_milli, l.price_halalas, l.discount_halalas, l.net_halalas,
                        l.vat_rate_bp, l.vat_halalas, l.cost_halalas, i.kind = 'stock' AS stock
                 FROM invoice_lines l JOIN items i ON i.id = l.item_id
                 WHERE l.invoice_id = $1 AND l.line_no = $2",
            )
            .bind(original)
            .bind(no)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(ApiError::Unprocessable("invalid_line"))?;
            if l.item_id.is_some_and(|id| id != orig.item_id) {
                return Err(ApiError::Unprocessable("invalid_line"));
            }
            let done = match returned.get(&no) {
                Some(r) => *r,
                None => {
                    let r: (i64, i64, i64, i64, i64) = sqlx::query_as(
                        "SELECT COALESCE(SUM(l.qty_milli), 0)::BIGINT, COALESCE(SUM(l.net_halalas), 0)::BIGINT,
                                COALESCE(SUM(l.vat_halalas), 0)::BIGINT, COALESCE(SUM(l.cost_halalas), 0)::BIGINT,
                                COALESCE(SUM(l.discount_halalas), 0)::BIGINT
                         FROM invoice_lines l JOIN invoices i ON i.id = l.invoice_id
                         WHERE i.original_id = $1 AND l.original_line_no = $2",
                    )
                    .bind(original)
                    .bind(no)
                    .fetch_one(&mut **tx)
                    .await?;
                    Returned {
                        qty: r.0,
                        net: r.1,
                        vat: r.2,
                        cost: r.3,
                        discount: r.4,
                    }
                }
            };
            if add(done.qty, qty)? > orig.qty_milli {
                return Err(ApiError::Unprocessable("return_exceeds"));
            }
            let part = |whole: i64, taken: i64| share(whole, taken, qty, done.qty, orig.qty_milli);
            let line = Line {
                item_id: orig.item_id,
                stock: orig.stock,
                qty,
                price: orig.price_halalas,
                discount: part(orig.discount_halalas, done.discount)?,
                net: part(orig.net_halalas, done.net)?,
                rate_bp: orig.vat_rate_bp,
                vat: part(orig.vat_halalas, done.vat)?,
                // On a sale return: the cost the sale took out. On a purchase
                // return it is set when the stock moves.
                cost: if orig.stock {
                    part(orig.cost_halalas, done.cost)?
                } else {
                    0
                },
                original_line_no: Some(no),
            };
            returned.insert(
                no,
                Returned {
                    qty: done.qty + qty,
                    net: done.net + line.net,
                    vat: done.vat + line.vat,
                    cost: done.cost + line.cost,
                    discount: done.discount + line.discount,
                },
            );
            lines.push(line);
        } else {
            if l.original_line.is_some() {
                return Err(ApiError::Unprocessable("invalid_line"));
            }
            let item_id = l.item_id.ok_or(ApiError::Unprocessable("unknown_item"))?;
            let item: ItemInfo = sqlx::query_as(
                "SELECT kind, sale_price_halalas, vat_rate_bp, is_active FROM items WHERE id = $1",
            )
            .bind(item_id)
            .fetch_optional(&mut **tx)
            .await?
            .filter(|i: &ItemInfo| i.is_active)
            .ok_or(ApiError::Unprocessable("unknown_item"))?;
            let price = match (&l.price, kind) {
                (Some(p), _) => parse_amount(Some(p))?.halalas(),
                (None, Kind::Sale) => item.sale_price_halalas,
                (None, _) => return Err(ApiError::Unprocessable("invalid_amount")),
            };
            let discount = parse_amount(l.discount.as_deref())?.halalas();
            let gross = gross(qty, price)?;
            if discount > gross {
                return Err(ApiError::Unprocessable("invalid_discount"));
            }
            let net = gross - discount;
            lines.push(Line {
                item_id,
                stock: item.kind == "stock",
                qty,
                price,
                discount,
                net,
                rate_bp: item.vat_rate_bp,
                vat: vat_of(net, item.vat_rate_bp)?,
                cost: if kind == Kind::Purchase && item.kind == "stock" {
                    net
                } else {
                    0
                },
                original_line_no: None,
            });
        }
    }

    // Stock. Out-going lines take the average cost (sales) or the returned
    // price (purchase returns); in-coming lines add their cost.
    let mut variance: i64 = 0;
    for line in lines.iter_mut().filter(|l| l.stock) {
        let (q, v) = lock_stock(tx, line.item_id, warehouse_id).await?;
        if kind.stock_in() {
            set_stock(
                tx,
                line.item_id,
                warehouse_id,
                add(q, line.qty)?,
                add(v, line.cost)?,
            )
            .await?;
            continue;
        }
        if line.qty > q {
            return Err(ApiError::Unprocessable("insufficient_stock"));
        }
        let left = q - line.qty;
        let new_value = match kind {
            Kind::Sale => {
                if left == 0 {
                    0
                } else {
                    v - mul_div_round(v, line.qty, q)
                        .ok_or(ApiError::Unprocessable("amount_overflow"))?
                }
            }
            // Purchase return: the stock leaves at the returned net price;
            // whatever that leaves unmatched is a cost difference.
            _ => {
                if left == 0 {
                    0
                } else {
                    (v - line.net).max(0)
                }
            }
        };
        let moved = v - new_value;
        if kind == Kind::PurchaseReturn {
            variance += moved - line.net;
        }
        line.cost = moved;
        set_stock(tx, line.item_id, warehouse_id, left, new_value).await?;
    }

    // Totals.
    let (mut net, mut vat, mut stock_net, mut service_net, mut cost) =
        (0i64, 0i64, 0i64, 0i64, 0i64);
    for l in &lines {
        net = add(net, l.net)?;
        vat = add(vat, l.vat)?;
        cost = add(cost, l.cost)?;
        if l.stock {
            stock_net = add(stock_net, l.net)?;
        } else {
            service_net = add(service_net, l.net)?;
        }
    }
    let total = add(net, vat)?;
    if total == 0 {
        return Err(ApiError::Unprocessable("zero_amount"));
    }

    // The entry.
    let money = if payment == "cash" {
        posting_code(tx, "cash").await?
    } else {
        sqlx::query_scalar(
            "SELECT a.code FROM parties p JOIN accounts a ON a.id = p.account_id WHERE p.id = $1",
        )
        .bind(party_id)
        .fetch_one(&mut **tx)
        .await?
    };
    let mut j = Lines::default();
    match kind {
        Kind::Sale | Kind::SaleReturn => {
            let revenue = posting_code(
                tx,
                if kind == Kind::Sale {
                    "sales"
                } else {
                    "sales_returns"
                },
            )
            .await?;
            let vat_account = if vat > 0 {
                posting_code(tx, "vat_output").await?
            } else {
                String::new()
            };
            let (cogs, inventory) = if cost > 0 {
                (
                    posting_code(tx, "cogs").await?,
                    posting_code(tx, "inventory").await?,
                )
            } else {
                (String::new(), String::new())
            };
            if kind == Kind::Sale {
                j.debit(&money, total);
                j.credit(&revenue, net);
                j.credit(&vat_account, vat);
                j.debit(&cogs, cost);
                j.credit(&inventory, cost);
            } else {
                j.debit(&revenue, net);
                j.debit(&vat_account, vat);
                j.credit(&money, total);
                j.debit(&inventory, cost);
                j.credit(&cogs, cost);
            }
        }
        Kind::Purchase | Kind::PurchaseReturn => {
            let inventory = if stock_net > 0 || cost > 0 {
                posting_code(tx, "inventory").await?
            } else {
                String::new()
            };
            let purchases = if service_net > 0 {
                posting_code(tx, "purchases").await?
            } else {
                String::new()
            };
            let vat_account = if vat > 0 {
                posting_code(tx, "vat_input").await?
            } else {
                String::new()
            };
            if kind == Kind::Purchase {
                j.debit(&inventory, stock_net);
                j.debit(&purchases, service_net);
                j.debit(&vat_account, vat);
                j.credit(&money, total);
            } else {
                j.debit(&money, total);
                j.credit(&vat_account, vat);
                j.credit(&inventory, cost);
                j.credit(&purchases, service_net);
                if variance != 0 {
                    let cogs = posting_code(tx, "cogs").await?;
                    if variance > 0 {
                        j.debit(&cogs, variance);
                    } else {
                        j.credit(&cogs, -variance);
                    }
                }
            }
        }
    }

    let branch_id = BranchId(u64::try_from(branch).map_err(|_| ApiError::Internal)?);
    let number_hint = kind.title_ar();
    let mut entry = JournalEntry {
        date,
        branch: branch_id,
        memo: String::new(),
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
    // Check the entry before taking a number, so a failing request never
    // queues on the sequence lock.
    let chart = load_chart_from(&mut **tx).await?;
    entry.validate(&chart).map_err(journal_error)?;

    let number = next_number(tx, kind).await?;
    entry.memo = if memo.is_empty() {
        format!("{number_hint} رقم {number}")
    } else {
        format!("{number_hint} رقم {number}: {memo}")
    };
    let entry_id = post_entry(tx, user_id, &entry, kind.source_type(), Some(number)).await?;

    let id: i64 = sqlx::query_scalar(
        "INSERT INTO invoices (kind, number, invoice_date, payment, party_id, warehouse_id,
                               branch_id, original_id, party_ref, memo, net_halalas, vat_halalas,
                               total_halalas, entry_id, created_by)
         VALUES ($1, $2, $3::date, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
         RETURNING id",
    )
    .bind(kind.as_str())
    .bind(number)
    .bind(date.to_string())
    .bind(&payment)
    .bind(party_id)
    .bind(warehouse_id)
    .bind(branch)
    .bind(original_id)
    .bind(&party_ref)
    .bind(&memo)
    .bind(net)
    .bind(vat)
    .bind(total)
    .bind(entry_id)
    .bind(user_id)
    .fetch_one(&mut **tx)
    .await?;

    for (i, l) in lines.iter().enumerate() {
        let line_no = i32::try_from(i + 1).map_err(|_| ApiError::Internal)?;
        sqlx::query(
            "INSERT INTO invoice_lines (invoice_id, line_no, item_id, qty_milli, price_halalas,
                                        discount_halalas, net_halalas, vat_rate_bp, vat_halalas,
                                        cost_halalas, original_line_no)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(id)
        .bind(line_no)
        .bind(l.item_id)
        .bind(l.qty)
        .bind(l.price)
        .bind(l.discount)
        .bind(l.net)
        .bind(l.rate_bp)
        .bind(l.vat)
        .bind(l.cost)
        .bind(l.original_line_no)
        .execute(&mut **tx)
        .await?;
        if l.stock {
            let sign = if kind.stock_in() { 1 } else { -1 };
            sqlx::query(
                "INSERT INTO stock_moves (item_id, warehouse_id, move_date, qty_milli,
                                          value_halalas, invoice_id)
                 VALUES ($1, $2, $3::date, $4, $5, $6)",
            )
            .bind(l.item_id)
            .bind(warehouse_id)
            .bind(date.to_string())
            .bind(sign * l.qty)
            .bind(sign * l.cost)
            .bind(id)
            .execute(&mut **tx)
            .await?;
        }
    }

    audit(
        tx,
        Some(user_id),
        "invoice.post",
        "invoice",
        Some(id),
        json!({ "kind": kind.as_str(), "number": number, "total": Money::from_halalas(total).to_string() }),
    )
    .await?;
    Ok(id)
}

// ----------------------------------------------------------------- reading

#[derive(Serialize)]
pub struct LineOut {
    line_no: i32,
    item_id: i64,
    item_code: String,
    item_name_ar: String,
    item_name_en: Option<String>,
    unit_ar: String,
    qty: String,
    price: String,
    discount: String,
    net: String,
    vat_rate: String,
    vat: String,
    total: String,
    /// Quantity returned so far against this line (0 on returns).
    returned_qty: String,
    original_line: Option<i32>,
}

#[derive(Serialize)]
pub struct InvoiceOut {
    id: i64,
    kind: String,
    number: i64,
    date: String,
    payment: String,
    party_id: Option<i64>,
    party_name: Option<String>,
    party_vat_number: Option<String>,
    warehouse_id: i64,
    original_id: Option<i64>,
    original_number: Option<i64>,
    party_ref: Option<String>,
    memo: String,
    net: String,
    vat: String,
    total: String,
    entry_id: i64,
    created_by: String,
    created_at: String,
    /// Issue time for the tax invoice, as ZATCA's QR tag 3 wants it: the
    /// moment the invoice was posted (generated), in UTC. Not built from the
    /// invoice date, which the user may set to another day.
    issued_at: String,
    /// QR payload (Base64 TLV) on sales and sales returns: the phase-2 QR
    /// (tags 1-9, or ZATCA's own on a cleared invoice) once the invoice is
    /// signed for ZATCA, else the phase-1 QR (tags 1-5) once the company
    /// profile has a name and a VAT number.
    qr: Option<String>,
    /// The ZATCA phase-2 document, once the invoice is signed.
    zatca: Option<crate::zatca::DocOut>,
    lines: Vec<LineOut>,
}

#[derive(sqlx::FromRow)]
struct HeaderRow {
    id: i64,
    kind: String,
    number: i64,
    date: String,
    payment: String,
    party_id: Option<i64>,
    party_name: Option<String>,
    party_vat_number: Option<String>,
    warehouse_id: i64,
    original_id: Option<i64>,
    original_number: Option<i64>,
    party_ref: Option<String>,
    memo: String,
    net_halalas: i64,
    vat_halalas: i64,
    total_halalas: i64,
    entry_id: i64,
    created_by: String,
    created_at: String,
    issued_at: String,
}

#[derive(sqlx::FromRow)]
struct LineRow {
    line_no: i32,
    item_id: i64,
    code: String,
    name_ar: String,
    name_en: Option<String>,
    unit_ar: String,
    qty_milli: i64,
    price_halalas: i64,
    discount_halalas: i64,
    net_halalas: i64,
    vat_rate_bp: i32,
    vat_halalas: i64,
    returned_milli: i64,
    original_line_no: Option<i32>,
}

macro_rules! select_header {
    () => {
        "SELECT i.id, i.kind, i.number, to_char(i.invoice_date, 'YYYY-MM-DD') AS date, i.payment,
                i.party_id, p.name_ar AS party_name, p.vat_number AS party_vat_number,
                i.warehouse_id, i.original_id, o.number AS original_number, i.party_ref, i.memo,
                i.net_halalas, i.vat_halalas, i.total_halalas, i.entry_id,
                u.username AS created_by,
                to_char(i.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS created_at,
                to_char(i.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS issued_at
         FROM invoices i
         LEFT JOIN parties p ON p.id = i.party_id
         LEFT JOIN invoices o ON o.id = i.original_id
         JOIN users u ON u.id = i.created_by"
    };
}

pub(crate) fn money(h: i64) -> String {
    Money::from_halalas(h).to_string()
}

pub(crate) fn rate(bp: i32) -> String {
    format!("{}.{:02}", bp / 100, bp % 100)
}

pub(crate) async fn load(state: &AppState, id: i64) -> Result<Option<InvoiceOut>, ApiError> {
    let header: Option<HeaderRow> = sqlx::query_as(concat!(select_header!(), " WHERE i.id = $1"))
        .bind(id)
        .fetch_optional(&state.pool)
        .await?;
    let Some(h) = header else {
        return Ok(None);
    };
    let qr = if matches!(h.kind.as_str(), "sale" | "sale_return") {
        let company = crate::company::load(&state.pool).await?;
        company.vat_number.as_deref().and_then(|vat| {
            if company.name_ar.is_empty() {
                return None;
            }
            crate::company::zatca_qr(
                &company.name_ar,
                vat,
                &h.issued_at,
                &money(h.total_halalas),
                &money(h.vat_halalas),
            )
        })
    } else {
        None
    };
    let zatca = crate::zatca::document(&state.pool, id).await?;
    let qr = zatca.as_ref().map(|d| d.qr.clone()).or(qr);
    let rows: Vec<LineRow> = sqlx::query_as(
        "SELECT l.line_no, l.item_id, it.code, it.name_ar, it.name_en, it.unit_ar, l.qty_milli,
                l.price_halalas, l.discount_halalas, l.net_halalas, l.vat_rate_bp, l.vat_halalas,
                COALESCE((SELECT SUM(r.qty_milli) FROM invoice_lines r
                          JOIN invoices ri ON ri.id = r.invoice_id
                          WHERE ri.original_id = l.invoice_id
                            AND r.original_line_no = l.line_no), 0)::BIGINT AS returned_milli,
                l.original_line_no
         FROM invoice_lines l JOIN items it ON it.id = l.item_id
         WHERE l.invoice_id = $1 ORDER BY l.line_no",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?;
    Ok(Some(InvoiceOut {
        id: h.id,
        kind: h.kind,
        number: h.number,
        date: h.date,
        payment: h.payment,
        party_id: h.party_id,
        party_name: h.party_name,
        party_vat_number: h.party_vat_number,
        warehouse_id: h.warehouse_id,
        original_id: h.original_id,
        original_number: h.original_number,
        party_ref: h.party_ref,
        memo: h.memo,
        net: money(h.net_halalas),
        vat: money(h.vat_halalas),
        total: money(h.total_halalas),
        entry_id: h.entry_id,
        created_by: h.created_by,
        created_at: h.created_at,
        issued_at: h.issued_at,
        qr,
        zatca,
        lines: rows
            .into_iter()
            .map(|r| LineOut {
                line_no: r.line_no,
                item_id: r.item_id,
                item_code: r.code,
                item_name_ar: r.name_ar,
                item_name_en: r.name_en,
                unit_ar: r.unit_ar,
                qty: format_qty(r.qty_milli),
                price: money(r.price_halalas),
                discount: money(r.discount_halalas),
                net: money(r.net_halalas),
                vat_rate: rate(r.vat_rate_bp),
                vat: money(r.vat_halalas),
                total: money(r.net_halalas + r.vat_halalas),
                returned_qty: format_qty(r.returned_milli),
                original_line: r.original_line_no,
            })
            .collect(),
    }))
}

/// `GET /invoices/{id}`: the invoice with its lines.
pub async fn get(
    _user: AuthUser,
    State(state): State<AppState>,
    path: Result<Path<i64>, PathRejection>,
) -> Result<Json<InvoiceOut>, ApiError> {
    let Path(id) = path.map_err(|_| ApiError::NotFound)?;
    load(&state, id).await?.map(Json).ok_or(ApiError::NotFound)
}

#[derive(Deserialize)]
pub struct ListQuery {
    kind: Option<String>,
    from: Option<String>,
    to: Option<String>,
    party_id: Option<i64>,
}

#[derive(Serialize)]
pub struct InvoiceSummary {
    id: i64,
    kind: String,
    number: i64,
    date: String,
    payment: String,
    party_name: Option<String>,
    original_number: Option<i64>,
    net: String,
    vat: String,
    total: String,
}

/// `GET /invoices?kind=&from=&to=&party_id=`: newest first, at most 1000.
pub async fn list(
    _user: AuthUser,
    State(state): State<AppState>,
    query: Result<Query<ListQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Vec<InvoiceSummary>>, ApiError> {
    let Query(q) = query.map_err(|_| ApiError::Unprocessable("invalid_body"))?;
    let kind = q
        .kind
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|k| Kind::parse(k).map(Kind::as_str))
        .transpose()?;
    let from = q
        .from
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(parse_date)
        .transpose()?;
    let to =
        q.to.as_deref()
            .filter(|s| !s.is_empty())
            .map(parse_date)
            .transpose()?;
    if let (Some(f), Some(t)) = (from, to)
        && f > t
    {
        return Err(ApiError::Unprocessable("invalid_range"));
    }
    let rows: Vec<HeaderRow> = sqlx::query_as(concat!(
        select_header!(),
        " WHERE ($1::text IS NULL OR i.kind = $1)
            AND ($2::date IS NULL OR i.invoice_date >= $2::date)
            AND ($3::date IS NULL OR i.invoice_date <= $3::date)
            AND ($4::bigint IS NULL OR i.party_id = $4)
          ORDER BY i.invoice_date DESC, i.id DESC LIMIT $5"
    ))
    .bind(kind)
    .bind(from.map(|d| d.to_string()))
    .bind(to.map(|d| d.to_string()))
    .bind(q.party_id)
    .bind(LIST_LIMIT)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(
        rows.into_iter()
            .map(|h| InvoiceSummary {
                id: h.id,
                kind: h.kind,
                number: h.number,
                date: h.date,
                payment: h.payment,
                party_name: h.party_name,
                original_number: h.original_number,
                net: money(h.net_halalas),
                vat: money(h.vat_halalas),
                total: money(h.total_halalas),
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
pub struct StockQuery {
    warehouse_id: Option<i64>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct StockRowDb {
    item_id: i64,
    code: String,
    name_ar: String,
    name_en: Option<String>,
    unit_ar: String,
    qty_milli: i64,
    value_halalas: i64,
    min_qty_milli: i64,
}

#[derive(Serialize)]
pub struct StockRow {
    item_id: i64,
    code: String,
    name_ar: String,
    name_en: Option<String>,
    unit_ar: String,
    qty: String,
    value: String,
    /// Average cost per unit.
    avg_cost: String,
    min_qty: String,
    /// At or below the shortage limit (only when a limit is set).
    short: bool,
}

/// `GET /stock?warehouse_id=`: every active stock item with its quantity,
/// value and average cost, in one warehouse or all of them.
pub async fn stock(
    _user: AuthUser,
    State(state): State<AppState>,
    query: Result<Query<StockQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Vec<StockRow>>, ApiError> {
    let Query(q) = query.map_err(|_| ApiError::Unprocessable("invalid_body"))?;
    let rows: Vec<StockRowDb> = sqlx::query_as(
        "SELECT i.id AS item_id, i.code, i.name_ar, i.name_en, i.unit_ar,
                COALESCE(SUM(b.qty_milli), 0)::BIGINT AS qty_milli,
                COALESCE(SUM(b.value_halalas), 0)::BIGINT AS value_halalas,
                i.min_qty_milli
         FROM items i
         LEFT JOIN stock_balances b ON b.item_id = i.id
              AND ($1::bigint IS NULL OR b.warehouse_id = $1)
         WHERE i.kind = 'stock' AND i.is_active
         GROUP BY i.id ORDER BY i.code COLLATE \"C\"",
    )
    .bind(q.warehouse_id)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| StockRow {
                avg_cost: if r.qty_milli > 0 {
                    money(mul_div_round(r.value_halalas, 1000, r.qty_milli).unwrap_or(0))
                } else {
                    money(0)
                },
                short: r.min_qty_milli > 0 && r.qty_milli <= r.min_qty_milli,
                item_id: r.item_id,
                code: r.code,
                name_ar: r.name_ar,
                name_en: r.name_en,
                unit_ar: r.unit_ar,
                qty: format_qty(r.qty_milli),
                value: money(r.value_halalas),
                min_qty: format_qty(r.min_qty_milli),
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
pub struct VatQuery {
    from: String,
    to: String,
}

#[derive(Serialize)]
pub struct VatRow {
    kind: String,
    vat_rate: String,
    net: String,
    vat: String,
}

#[derive(Serialize)]
pub struct VatReport {
    from: String,
    to: String,
    rows: Vec<VatRow>,
    /// Output VAT: sales minus sales returns.
    output_vat: String,
    /// Input VAT: purchases minus purchase returns.
    input_vat: String,
    /// Output minus input: positive is due to the authority.
    net_vat: String,
}

/// `GET /reports/vat?from=&to=`: net amounts and VAT by kind of invoice and
/// rate, and the VAT due for the period. Requires `reports.read`.
pub async fn vat_report(
    user: AuthUser,
    State(state): State<AppState>,
    query: Result<Query<VatQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<VatReport>, ApiError> {
    user.authorize(&state.pool, "reports.read").await?;
    let Query(q) = query.map_err(|_| ApiError::Unprocessable("invalid_date"))?;
    let from = parse_date(&q.from)?;
    let to = parse_date(&q.to)?;
    if from > to {
        return Err(ApiError::Unprocessable("invalid_range"));
    }
    let rows: Vec<(String, i32, i64, i64)> = sqlx::query_as(
        "SELECT i.kind, l.vat_rate_bp, SUM(l.net_halalas)::BIGINT, SUM(l.vat_halalas)::BIGINT
         FROM invoice_lines l JOIN invoices i ON i.id = l.invoice_id
         WHERE i.invoice_date BETWEEN $1::date AND $2::date
         GROUP BY i.kind, l.vat_rate_bp
         ORDER BY array_position(ARRAY['sale','sale_return','purchase','purchase_return'], i.kind),
                  l.vat_rate_bp DESC",
    )
    .bind(from.to_string())
    .bind(to.to_string())
    .fetch_all(&state.pool)
    .await?;
    let sum = |k: &str| -> i64 { rows.iter().filter(|r| r.0 == k).map(|r| r.3).sum::<i64>() };
    let output = sum("sale") - sum("sale_return");
    let input = sum("purchase") - sum("purchase_return");
    Ok(Json(VatReport {
        from: from.to_string(),
        to: to.to_string(),
        output_vat: money(output),
        input_vat: money(input),
        net_vat: money(output - input),
        rows: rows
            .into_iter()
            .map(|(kind, bp, net, vat)| VatRow {
                kind,
                vat_rate: rate(bp),
                net: money(net),
                vat: money(vat),
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_is_half_up() {
        assert_eq!(mul_div_round(1, 1, 2), Some(1));
        assert_eq!(mul_div_round(1, 1, 3), Some(0));
        assert_eq!(vat_of(1003, 1500).unwrap(), 150); // 150.45 -> 150
        assert_eq!(vat_of(1010, 1500).unwrap(), 152); // 151.5 -> 152
        assert_eq!(gross(1500, 1000).unwrap(), 1500); // 1.5 x 10.00
        assert_eq!(gross(333, 100).unwrap(), 33); // 0.333 x 1.00 = 0.333
        assert!(mul_div_round(i64::MAX, i64::MAX, 1).is_none());
    }

    #[test]
    fn shares_add_up_to_the_whole() {
        // 1000 halalas over 3 units returned one at a time.
        let a = share(1000, 0, 1, 0, 3).unwrap();
        let b = share(1000, a, 1, 1, 3).unwrap();
        let c = share(1000, a + b, 1, 2, 3).unwrap();
        assert_eq!((a, b, c), (333, 333, 334));
    }

    #[test]
    fn journal_lines_merge_by_account_and_side() {
        let mut j = Lines::default();
        j.debit("1100", 100);
        j.debit("1100", 50);
        j.credit("1100", 30);
        j.debit("", 0);
        assert_eq!(
            j.0,
            vec![("1100".to_string(), 150, 0), ("1100".to_string(), 0, 30)]
        );
    }
}
