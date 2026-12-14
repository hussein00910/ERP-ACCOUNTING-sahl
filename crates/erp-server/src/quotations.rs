//! Quotations (عروض الأسعار): price offers to a customer.
//!
//! A quotation posts nothing and moves no stock. It is priced exactly like
//! a sales invoice (per line, VAT rounded half up to the halala) so the
//! customer sees the amounts the invoice will carry. While it is `open` it
//! can be cancelled, or converted once into a sales invoice with the same
//! items, quantities, prices and discounts; the invoice is posted in the
//! same transaction that marks the quotation `converted`, so a quotation is
//! never invoiced twice.

use axum::{
    Json,
    extract::{Path, Query, State, rejection::PathRejection},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Transaction};

use crate::{
    audit::audit,
    auth::AuthUser,
    error::ApiError,
    invoices::{self, InvoiceIn, InvoiceOut, Kind, LineIn, add, gross, money, rate, vat_of},
    journal::{clean_memo, parse_amount, parse_date, parse_posting_date},
    json::ApiJson,
    masters::{format_qty, parse_qty},
    state::AppState,
};

/// Most lines on one quotation, as on an invoice.
const MAX_LINES: usize = 500;
/// Most quotations one list returns.
const LIST_LIMIT: i64 = 1000;
const PERMISSION: &str = "sales.post";

/// Takes the next gap-free number of a non-invoice document; the row stays
/// locked until commit.
pub(crate) async fn next_document_number(
    tx: &mut Transaction<'_, Postgres>,
    kind: &str,
) -> Result<i64, ApiError> {
    sqlx::query_scalar(
        "UPDATE document_sequences SET last_no = last_no + 1 WHERE kind = $1 RETURNING last_no",
    )
    .bind(kind)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(|| {
        tracing::error!(kind, "document sequence row is missing");
        ApiError::Internal
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuoteLineIn {
    item_id: i64,
    qty: String,
    /// Defaults to the item's sale price.
    price: Option<String>,
    discount: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuotationIn {
    date: String,
    /// Last day the offer holds; none means no limit.
    valid_until: Option<String>,
    /// The customer; a quotation without one is for a walk-in customer and
    /// can only become a cash invoice.
    party_id: Option<i64>,
    memo: Option<String>,
    lines: Vec<QuoteLineIn>,
}

struct Line {
    item_id: i64,
    qty: i64,
    price: i64,
    discount: i64,
    net: i64,
    rate_bp: i32,
    vat: i64,
}

/// `POST /quotations`: records a quotation. Requires `sales.post`.
pub async fn create(
    user: AuthUser,
    State(state): State<AppState>,
    body: Result<ApiJson<QuotationIn>, ApiError>,
) -> Result<(StatusCode, Json<QuotationOut>), ApiError> {
    user.authorize(&state.pool, PERMISSION).await?;
    let ApiJson(req) = body?;
    let date = parse_posting_date(&req.date)?;
    let valid_until = req
        .valid_until
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(parse_date)
        .transpose()?;
    if valid_until.is_some_and(|v| v < date) {
        return Err(ApiError::Unprocessable("invalid_valid_until"));
    }
    let memo = clean_memo(req.memo)?.unwrap_or_default();
    if req.lines.is_empty() {
        return Err(ApiError::Unprocessable("too_few_lines"));
    }
    if req.lines.len() > MAX_LINES {
        return Err(ApiError::Unprocessable("too_many_lines"));
    }

    let mut tx = state.pool.begin().await?;
    if let Some(id) = req.party_id {
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM parties WHERE id = $1 AND kind = 'customer' AND is_active)",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if !ok {
            return Err(ApiError::Unprocessable("unknown_party"));
        }
    }

    let mut lines = Vec::with_capacity(req.lines.len());
    for l in req.lines {
        let qty = parse_qty(&l.qty)?;
        if qty == 0 {
            return Err(ApiError::Unprocessable("invalid_quantity"));
        }
        let item: Option<(i64, i32, bool)> = sqlx::query_as(
            "SELECT sale_price_halalas, vat_rate_bp, is_active FROM items WHERE id = $1",
        )
        .bind(l.item_id)
        .fetch_optional(&mut *tx)
        .await?;
        let (sale_price, rate_bp, _) = item
            .filter(|i| i.2)
            .ok_or(ApiError::Unprocessable("unknown_item"))?;
        let price = match &l.price {
            Some(p) => parse_amount(Some(p))?.halalas(),
            None => sale_price,
        };
        let discount = parse_amount(l.discount.as_deref())?.halalas();
        let gross = gross(qty, price)?;
        if discount > gross {
            return Err(ApiError::Unprocessable("invalid_discount"));
        }
        let net = gross - discount;
        lines.push(Line {
            item_id: l.item_id,
            qty,
            price,
            discount,
            net,
            rate_bp,
            vat: vat_of(net, rate_bp)?,
        });
    }
    let (mut net, mut vat) = (0i64, 0i64);
    for l in &lines {
        net = add(net, l.net)?;
        vat = add(vat, l.vat)?;
    }
    let total = add(net, vat)?;
    if total == 0 {
        return Err(ApiError::Unprocessable("zero_amount"));
    }

    let number = next_document_number(&mut tx, "quotation").await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO quotations (number, quote_date, valid_until, party_id, memo, net_halalas,
                                 vat_halalas, total_halalas, created_by)
         VALUES ($1, $2::date, $3::date, $4, $5, $6, $7, $8, $9) RETURNING id",
    )
    .bind(number)
    .bind(date.to_string())
    .bind(valid_until.map(|d| d.to_string()))
    .bind(req.party_id)
    .bind(&memo)
    .bind(net)
    .bind(vat)
    .bind(total)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;
    for (i, l) in lines.iter().enumerate() {
        sqlx::query(
            "INSERT INTO quotation_lines (quotation_id, line_no, item_id, qty_milli, price_halalas,
                                          discount_halalas, net_halalas, vat_rate_bp, vat_halalas)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(id)
        .bind(i32::try_from(i + 1).map_err(|_| ApiError::Internal)?)
        .bind(l.item_id)
        .bind(l.qty)
        .bind(l.price)
        .bind(l.discount)
        .bind(l.net)
        .bind(l.rate_bp)
        .bind(l.vat)
        .execute(&mut *tx)
        .await?;
    }
    audit(
        &mut tx,
        Some(user.id),
        "quotation.create",
        "quotation",
        Some(id),
        json!({ "number": number, "total": money(total) }),
    )
    .await?;
    tx.commit().await?;
    let out = load(&state, id).await?.ok_or(ApiError::Internal)?;
    Ok((StatusCode::CREATED, Json(out)))
}

/// Locks an open quotation, or says why it cannot change any more.
async fn lock_open(
    tx: &mut Transaction<'_, Postgres>,
    id: i64,
) -> Result<(i64, Option<i64>, Option<String>), ApiError> {
    let row: Option<(i64, String, Option<i64>, Option<String>)> = sqlx::query_as(
        "SELECT number, status, party_id, to_char(valid_until, 'YYYY-MM-DD')
         FROM quotations WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    let (number, status, party, valid_until) = row.ok_or(ApiError::NotFound)?;
    if status != "open" {
        return Err(ApiError::Conflict("quotation_closed"));
    }
    Ok((number, party, valid_until))
}

/// `POST /quotations/{id}/cancel`. Requires `sales.post`.
pub async fn cancel(
    user: AuthUser,
    State(state): State<AppState>,
    path: Result<Path<i64>, PathRejection>,
) -> Result<Json<QuotationOut>, ApiError> {
    user.authorize(&state.pool, PERMISSION).await?;
    let Path(id) = path.map_err(|_| ApiError::NotFound)?;
    let mut tx = state.pool.begin().await?;
    let (number, _, _) = lock_open(&mut tx, id).await?;
    sqlx::query("UPDATE quotations SET status = 'cancelled' WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    audit(
        &mut tx,
        Some(user.id),
        "quotation.cancel",
        "quotation",
        Some(id),
        json!({ "number": number }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(load(&state, id).await?.ok_or(ApiError::Internal)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConvertIn {
    /// Invoice date, `YYYY-MM-DD`.
    date: String,
    /// `cash` or `credit`; credit needs the quotation to name a customer.
    payment: String,
    /// The warehouse the goods leave from; defaults to `01`.
    warehouse_id: Option<i64>,
    memo: Option<String>,
}

/// `POST /quotations/{id}/convert`: posts a sales invoice from an open
/// quotation and marks it converted. Requires `sales.post`.
pub async fn convert(
    user: AuthUser,
    State(state): State<AppState>,
    path: Result<Path<i64>, PathRejection>,
    body: Result<ApiJson<ConvertIn>, ApiError>,
) -> Result<(StatusCode, Json<InvoiceOut>), ApiError> {
    user.authorize(&state.pool, PERMISSION).await?;
    let Path(id) = path.map_err(|_| ApiError::NotFound)?;
    let ApiJson(req) = body?;
    let date = parse_posting_date(&req.date)?;

    let mut tx = state.pool.begin().await?;
    let (number, party, valid_until) = lock_open(&mut tx, id).await?;
    if valid_until.is_some_and(|v| v < date.to_string()) {
        return Err(ApiError::Conflict("quotation_expired"));
    }
    let rows: Vec<(i64, i64, i64, i64)> = sqlx::query_as(
        "SELECT item_id, qty_milli, price_halalas, discount_halalas
         FROM quotation_lines WHERE quotation_id = $1 ORDER BY line_no",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    let memo = clean_memo(req.memo)?;
    let memo = match memo {
        Some(m) => format!("عرض سعر رقم {number}: {m}"),
        None => format!("عرض سعر رقم {number}"),
    };
    let invoice = InvoiceIn {
        kind: "sale".into(),
        date: req.date,
        payment: req.payment,
        party_id: party,
        warehouse_id: req.warehouse_id,
        original_id: None,
        party_ref: None,
        memo: Some(memo),
        lines: rows
            .into_iter()
            .map(|(item, qty, price, discount)| LineIn {
                item_id: Some(item),
                qty: format_qty(qty),
                price: Some(money(price)),
                discount: (discount > 0).then(|| money(discount)),
                original_line: None,
            })
            .collect(),
    };
    let invoice_id = invoices::post_invoice(&mut tx, user.id, Kind::Sale, invoice).await?;
    sqlx::query("UPDATE quotations SET status = 'converted', invoice_id = $2 WHERE id = $1")
        .bind(id)
        .bind(invoice_id)
        .execute(&mut *tx)
        .await?;
    audit(
        &mut tx,
        Some(user.id),
        "quotation.convert",
        "quotation",
        Some(id),
        json!({ "number": number, "invoice_id": invoice_id }),
    )
    .await?;
    tx.commit().await?;
    crate::zatca::after_posting(state.pool.clone(), invoice_id);
    let out = invoices::load(&state, invoice_id)
        .await?
        .ok_or(ApiError::Internal)?;
    Ok((StatusCode::CREATED, Json(out)))
}

// ----------------------------------------------------------------- reading

#[derive(Serialize)]
pub struct QuoteLineOut {
    line_no: i32,
    item_id: i64,
    item_code: String,
    item_name_ar: String,
    item_name_en: Option<String>,
    unit_ar: String,
    unit_en: Option<String>,
    qty: String,
    price: String,
    discount: String,
    net: String,
    vat_rate: String,
    vat: String,
    total: String,
}

#[derive(Serialize)]
pub struct QuotationOut {
    id: i64,
    number: i64,
    date: String,
    valid_until: Option<String>,
    /// Open but past its last valid day (company time zone of the server).
    expired: bool,
    status: String,
    party_id: Option<i64>,
    party_name: Option<String>,
    party_name_en: Option<String>,
    party_vat_number: Option<String>,
    memo: String,
    net: String,
    vat: String,
    total: String,
    invoice_id: Option<i64>,
    invoice_number: Option<i64>,
    created_by: String,
    created_at: String,
    lines: Vec<QuoteLineOut>,
}

#[derive(sqlx::FromRow)]
struct HeaderRow {
    id: i64,
    number: i64,
    date: String,
    valid_until: Option<String>,
    expired: bool,
    status: String,
    party_id: Option<i64>,
    party_name: Option<String>,
    party_name_en: Option<String>,
    party_vat_number: Option<String>,
    memo: String,
    net_halalas: i64,
    vat_halalas: i64,
    total_halalas: i64,
    invoice_id: Option<i64>,
    invoice_number: Option<i64>,
    created_by: String,
    created_at: String,
}

macro_rules! select_header {
    () => {
        "SELECT q.id, q.number, to_char(q.quote_date, 'YYYY-MM-DD') AS date,
                to_char(q.valid_until, 'YYYY-MM-DD') AS valid_until,
                COALESCE(q.status = 'open' AND q.valid_until < CURRENT_DATE, FALSE) AS expired,
                q.status, q.party_id, p.name_ar AS party_name, p.name_en AS party_name_en,
                p.vat_number AS party_vat_number, q.memo,
                q.net_halalas, q.vat_halalas, q.total_halalas,
                q.invoice_id, i.number AS invoice_number, u.username AS created_by,
                to_char(q.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS created_at
         FROM quotations q
         LEFT JOIN parties p ON p.id = q.party_id
         LEFT JOIN invoices i ON i.id = q.invoice_id
         JOIN users u ON u.id = q.created_by"
    };
}

impl HeaderRow {
    fn into_out(self, lines: Vec<QuoteLineOut>) -> QuotationOut {
        QuotationOut {
            id: self.id,
            number: self.number,
            date: self.date,
            valid_until: self.valid_until,
            expired: self.expired,
            status: self.status,
            party_id: self.party_id,
            party_name: self.party_name,
            party_name_en: self.party_name_en,
            party_vat_number: self.party_vat_number,
            memo: self.memo,
            net: money(self.net_halalas),
            vat: money(self.vat_halalas),
            total: money(self.total_halalas),
            invoice_id: self.invoice_id,
            invoice_number: self.invoice_number,
            created_by: self.created_by,
            created_at: self.created_at,
            lines,
        }
    }
}

#[derive(sqlx::FromRow)]
struct LineRow {
    line_no: i32,
    item_id: i64,
    code: String,
    name_ar: String,
    name_en: Option<String>,
    unit_ar: String,
    unit_en: Option<String>,
    qty_milli: i64,
    price_halalas: i64,
    discount_halalas: i64,
    net_halalas: i64,
    vat_rate_bp: i32,
    vat_halalas: i64,
}

async fn load(state: &AppState, id: i64) -> Result<Option<QuotationOut>, ApiError> {
    let header: Option<HeaderRow> = sqlx::query_as(concat!(select_header!(), " WHERE q.id = $1"))
        .bind(id)
        .fetch_optional(&state.pool)
        .await?;
    let Some(h) = header else {
        return Ok(None);
    };
    let rows: Vec<LineRow> = sqlx::query_as(
        "SELECT l.line_no, l.item_id, it.code, it.name_ar, it.name_en, it.unit_ar, it.unit_en,
                l.qty_milli, l.price_halalas, l.discount_halalas, l.net_halalas, l.vat_rate_bp,
                l.vat_halalas
         FROM quotation_lines l JOIN items it ON it.id = l.item_id
         WHERE l.quotation_id = $1 ORDER BY l.line_no",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?;
    let lines = rows
        .into_iter()
        .map(|r| QuoteLineOut {
            line_no: r.line_no,
            item_id: r.item_id,
            item_code: r.code,
            item_name_ar: r.name_ar,
            item_name_en: r.name_en,
            unit_ar: r.unit_ar,
            unit_en: r.unit_en,
            qty: format_qty(r.qty_milli),
            price: money(r.price_halalas),
            discount: money(r.discount_halalas),
            net: money(r.net_halalas),
            vat_rate: rate(r.vat_rate_bp),
            vat: money(r.vat_halalas),
            total: money(r.net_halalas + r.vat_halalas),
        })
        .collect();
    Ok(Some(h.into_out(lines)))
}

/// `GET /quotations/{id}`: the quotation with its lines.
pub async fn get(
    _user: AuthUser,
    State(state): State<AppState>,
    path: Result<Path<i64>, PathRejection>,
) -> Result<Json<QuotationOut>, ApiError> {
    let Path(id) = path.map_err(|_| ApiError::NotFound)?;
    load(&state, id).await?.map(Json).ok_or(ApiError::NotFound)
}

#[derive(Deserialize)]
pub struct ListQuery {
    status: Option<String>,
    from: Option<String>,
    to: Option<String>,
}

/// `GET /quotations?status=&from=&to=`: newest first, at most 1000, without
/// lines.
pub async fn list(
    _user: AuthUser,
    State(state): State<AppState>,
    query: Result<Query<ListQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Vec<QuotationOut>>, ApiError> {
    let Query(q) = query.map_err(|_| ApiError::Unprocessable("invalid_body"))?;
    let status = q.status.as_deref().filter(|s| !s.is_empty());
    if status.is_some_and(|s| !matches!(s, "open" | "converted" | "cancelled")) {
        return Err(ApiError::Unprocessable("invalid_status"));
    }
    let date = |s: &Option<String>| {
        s.as_deref()
            .filter(|s| !s.is_empty())
            .map(parse_date)
            .transpose()
    };
    let (from, to) = (date(&q.from)?, date(&q.to)?);
    if let (Some(f), Some(t)) = (from, to)
        && f > t
    {
        return Err(ApiError::Unprocessable("invalid_range"));
    }
    let rows: Vec<HeaderRow> = sqlx::query_as(concat!(
        select_header!(),
        " WHERE ($1::text IS NULL OR q.status = $1)
            AND ($2::date IS NULL OR q.quote_date >= $2::date)
            AND ($3::date IS NULL OR q.quote_date <= $3::date)
          ORDER BY q.quote_date DESC, q.id DESC LIMIT $4"
    ))
    .bind(status)
    .bind(from.map(|d| d.to_string()))
    .bind(to.map(|d| d.to_string()))
    .bind(LIST_LIMIT)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(
        rows.into_iter().map(|h| h.into_out(Vec::new())).collect(),
    ))
}
