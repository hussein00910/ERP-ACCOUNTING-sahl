//! Phase 2 master data: posting settings, customers and suppliers
//! ("parties"), warehouses and items.
//!
//! Reading is open to any signed-in user (screens need the lists to pick
//! from). Changing customers, suppliers, warehouses and items needs
//! `masters.write`; changing the posting settings needs `settings.manage`.

use axum::{
    Json,
    extract::{Path, Query, State, rejection::PathRejection},
    http::StatusCode,
};
use erp_core::Money;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};

use crate::{
    accounts::{CODE_MAX_CHARS, text_ok},
    audit::audit,
    auth::AuthUser,
    error::ApiError,
    journal::parse_amount,
    json::ApiJson,
    state::AppState,
};

/// Postgres SQLSTATE for `unique_violation`.
const UNIQUE_VIOLATION: &str = "23505";
const NAME_MAX_CHARS: usize = 200;
const SHORT_TEXT_MAX_CHARS: usize = 300;

// ---------------------------------------------------------------- helpers

/// A required name: trimmed, non-empty, at most 200 characters.
fn name(raw: &str) -> Result<String, ApiError> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(ApiError::Unprocessable("empty_name"));
    }
    if !text_ok(s, NAME_MAX_CHARS) {
        return Err(ApiError::Unprocessable("invalid_name"));
    }
    Ok(s.to_string())
}

/// An optional text: trimmed, blank becomes `None`.
fn opt_text(
    raw: Option<String>,
    max: usize,
    code: &'static str,
) -> Result<Option<String>, ApiError> {
    let s = raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if s.as_deref().is_some_and(|s| !text_ok(s, max)) {
        return Err(ApiError::Unprocessable(code));
    }
    Ok(s)
}

fn code(raw: &str) -> Result<String, ApiError> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(ApiError::Unprocessable("empty_code"));
    }
    if !text_ok(s, CODE_MAX_CHARS) || s.chars().any(char::is_whitespace) {
        return Err(ApiError::Unprocessable("invalid_code"));
    }
    Ok(s.to_string())
}

/// KSA VAT registration number: 15 digits, the first and the last being 3.
pub(crate) fn vat_number(raw: Option<String>) -> Result<Option<String>, ApiError> {
    let s = raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if let Some(v) = &s {
        let ok = v.len() == 15
            && v.bytes().all(|b| b.is_ascii_digit())
            && v.starts_with('3')
            && v.ends_with('3');
        if !ok {
            return Err(ApiError::Unprocessable("invalid_vat_number"));
        }
    }
    Ok(s)
}

/// Parses a quantity such as "12", "1.5" or "0.250" into thousandths of
/// the unit. Negative, more than 3 decimals or out of range is `invalid_quantity`.
pub(crate) fn parse_qty(raw: &str) -> Result<i64, ApiError> {
    let bad = ApiError::Unprocessable("invalid_quantity");
    let s = raw.trim();
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    if int.is_empty()
        || frac.len() > 3
        || !int.bytes().all(|b| b.is_ascii_digit())
        || !frac.bytes().all(|b| b.is_ascii_digit())
        || int.len() > 12
    {
        return Err(bad);
    }
    let whole: i64 = int
        .parse()
        .map_err(|_| ApiError::Unprocessable("invalid_quantity"))?;
    let frac_milli: i64 = format!("{frac:0<3}").parse().unwrap_or(0);
    whole
        .checked_mul(1000)
        .and_then(|w| w.checked_add(frac_milli))
        .ok_or(bad)
}

/// Thousandths of a unit as a decimal string with 3 places, e.g. "1.500".
pub(crate) fn format_qty(milli: i64) -> String {
    let sign = if milli < 0 { "-" } else { "" };
    let m = milli.unsigned_abs();
    format!("{sign}{}.{:03}", m / 1000, m % 1000)
}

fn unique_error(err: sqlx::Error, code: &'static str) -> ApiError {
    if let sqlx::Error::Database(db) = &err
        && db.code().as_deref() == Some(UNIQUE_VIOLATION)
    {
        return ApiError::Conflict(code);
    }
    err.into()
}

// ------------------------------------------------------ posting settings

/// The setting keys, the account kind each needs and whether it must be a
/// group (customers and suppliers get sub-accounts under it) or a postable
/// account.
const SETTINGS: [(&str, &str, bool); 11] = [
    ("customers_group", "asset", true),
    ("suppliers_group", "liability", true),
    ("cash", "asset", false),
    ("sales", "revenue", false),
    ("sales_returns", "revenue", false),
    ("vat_output", "liability", false),
    ("vat_input", "asset", false),
    ("inventory", "asset", false),
    ("cogs", "expense", false),
    ("purchases", "expense", false),
    ("stock_adjustment", "expense", false),
];

#[derive(Serialize, sqlx::FromRow)]
pub struct SettingOut {
    pub key: String,
    pub account_code: Option<String>,
}

/// `GET /settings/posting`: every key with its account code, or null.
pub async fn get_settings(
    _user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<SettingOut>>, ApiError> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT p.key, a.code FROM posting_accounts p JOIN accounts a ON a.id = p.account_id",
    )
    .fetch_all(&state.pool)
    .await?;
    let out = SETTINGS
        .iter()
        .map(|(key, _, _)| SettingOut {
            key: (*key).to_string(),
            account_code: rows.iter().find(|(k, _)| k == key).map(|(_, c)| c.clone()),
        })
        .collect();
    Ok(Json(out))
}

/// `PUT /settings/posting`: `{ "sales": "4100", ... }`. Only the keys sent
/// change. Requires `settings.manage`.
pub async fn put_settings(
    user: AuthUser,
    State(state): State<AppState>,
    body: Result<ApiJson<std::collections::BTreeMap<String, String>>, ApiError>,
) -> Result<Json<Vec<SettingOut>>, ApiError> {
    user.authorize(&state.pool, "settings.manage").await?;
    let ApiJson(req) = body?;
    if req.is_empty() {
        return Err(ApiError::Unprocessable("invalid_body"));
    }
    let mut tx = state.pool.begin().await?;
    for (key, account_code) in &req {
        let Some((_, kind, group)) = SETTINGS.iter().find(|(k, _, _)| k == key) else {
            return Err(ApiError::Unprocessable("unknown_setting"));
        };
        let account: Option<(i64, String, bool)> =
            sqlx::query_as("SELECT id, kind, is_postable FROM accounts WHERE code = $1")
                .bind(account_code.trim())
                .fetch_optional(&mut *tx)
                .await?;
        let Some((account_id, account_kind, postable)) = account else {
            return Err(ApiError::Unprocessable("unknown_account"));
        };
        if account_kind != *kind {
            return Err(ApiError::Unprocessable("setting_kind_mismatch"));
        }
        if *group && postable {
            return Err(ApiError::Unprocessable("setting_needs_group"));
        }
        if !*group && !postable {
            return Err(ApiError::Unprocessable("not_postable"));
        }
        sqlx::query(
            "INSERT INTO posting_accounts (key, account_id) VALUES ($1, $2)
             ON CONFLICT (key) DO UPDATE SET account_id = EXCLUDED.account_id",
        )
        .bind(key)
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    }
    audit(
        &mut tx,
        Some(user.id),
        "settings.posting",
        "settings",
        None,
        json!(req),
    )
    .await?;
    tx.commit().await?;
    get_settings(user, State(state)).await
}

/// The account configured for `key`, or `setting_missing` when there is none.
pub(crate) async fn posting_account(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
) -> Result<i64, ApiError> {
    sqlx::query_scalar("SELECT account_id FROM posting_accounts WHERE key = $1")
        .bind(key)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(ApiError::Unprocessable("setting_missing"))
}

// ---------------------------------------------- customers and suppliers

#[derive(Serialize, sqlx::FromRow)]
pub struct PartyOut {
    pub id: i64,
    pub kind: String,
    pub name_ar: String,
    pub name_en: Option<String>,
    pub vat_number: Option<String>,
    pub phone: Option<String>,
    pub address: Option<String>,
    /// Structured national address, needed on standard (B2B) tax invoices.
    pub street: Option<String>,
    pub building_no: Option<String>,
    pub district: Option<String>,
    pub city: Option<String>,
    pub postal_code: Option<String>,
    pub account_code: String,
    pub active: bool,
}

macro_rules! select_parties {
    () => {
        "SELECT p.id, p.kind, p.name_ar, p.name_en, p.vat_number, p.phone,
        p.address, p.street, p.building_no, p.district, p.city, p.postal_code,
        a.code AS account_code, p.is_active AS active
     FROM parties p JOIN accounts a ON a.id = p.account_id"
    };
}

#[derive(Deserialize)]
pub struct PartyQuery {
    kind: Option<String>,
}

fn party_kind(s: &str) -> Result<&'static str, ApiError> {
    match s {
        "customer" => Ok("customer"),
        "supplier" => Ok("supplier"),
        _ => Err(ApiError::Unprocessable("invalid_party_kind")),
    }
}

/// `GET /parties?kind=customer|supplier`: ordered by account code.
pub async fn list_parties(
    _user: AuthUser,
    State(state): State<AppState>,
    query: Result<Query<PartyQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Vec<PartyOut>>, ApiError> {
    let Query(q) = query.map_err(|_| ApiError::Unprocessable("invalid_body"))?;
    let kind = q.kind.as_deref().map(party_kind).transpose()?;
    let rows = sqlx::query_as(concat!(
        select_parties!(),
        " WHERE $1::text IS NULL OR p.kind = $1 ORDER BY a.code COLLATE \"C\""
    ))
    .bind(kind)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(rows))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewParty {
    kind: String,
    name_ar: String,
    name_en: Option<String>,
    vat_number: Option<String>,
    phone: Option<String>,
    address: Option<String>,
    street: Option<String>,
    building_no: Option<String>,
    district: Option<String>,
    city: Option<String>,
    postal_code: Option<String>,
}

/// A fixed count of ASCII digits (the national address building number
/// and postal code), or nothing.
fn digits(raw: Option<String>, n: usize, code: &'static str) -> Result<Option<String>, ApiError> {
    let s = raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if s.as_deref()
        .is_some_and(|s| s.len() != n || !s.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(ApiError::Unprocessable(code));
    }
    Ok(s)
}

/// `POST /parties`: creates the customer or supplier and its own postable
/// account under the configured group, coded group code + a 4-digit serial.
pub async fn create_party(
    user: AuthUser,
    State(state): State<AppState>,
    body: Result<ApiJson<NewParty>, ApiError>,
) -> Result<(StatusCode, Json<PartyOut>), ApiError> {
    user.authorize(&state.pool, "masters.write").await?;
    let ApiJson(req) = body?;
    let kind = party_kind(&req.kind)?;
    let name_ar = name(&req.name_ar)?;
    let name_en = opt_text(req.name_en, NAME_MAX_CHARS, "invalid_name")?;
    let vat = vat_number(req.vat_number)?;
    let phone = opt_text(req.phone, 40, "invalid_phone")?;
    let address = opt_text(req.address, SHORT_TEXT_MAX_CHARS, "invalid_address")?;
    let street = opt_text(req.street, NAME_MAX_CHARS, "invalid_address")?;
    let building_no = digits(req.building_no, 4, "invalid_building_no")?;
    let district = opt_text(req.district, NAME_MAX_CHARS, "invalid_address")?;
    let city = opt_text(req.city, NAME_MAX_CHARS, "invalid_address")?;
    let postal_code = digits(req.postal_code, 5, "invalid_postal_code")?;

    let mut tx = state.pool.begin().await?;
    // One party at a time, so two cannot take the same serial.
    sqlx::query("LOCK TABLE parties IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    let group_key = if kind == "customer" {
        "customers_group"
    } else {
        "suppliers_group"
    };
    let group_id = posting_account(&mut tx, group_key)
        .await
        .map_err(|e| match e {
            ApiError::Unprocessable("setting_missing") => {
                ApiError::Unprocessable("group_not_configured")
            }
            other => other,
        })?;
    let (group_code, group_kind): (String, String) =
        sqlx::query_as("SELECT code, kind FROM accounts WHERE id = $1")
            .bind(group_id)
            .fetch_one(&mut *tx)
            .await?;
    // The next free serial under the group (codes made here are always
    // the group code followed by exactly four digits).
    let taken: Vec<String> = sqlx::query_scalar(
        "SELECT code FROM accounts WHERE parent_id = $1 AND starts_with(code, $2)",
    )
    .bind(group_id)
    .bind(&group_code)
    .fetch_all(&mut *tx)
    .await?;
    let next = taken
        .iter()
        .filter_map(|c| c.strip_prefix(group_code.as_str()))
        .filter(|rest| rest.len() == 4)
        .filter_map(|rest| rest.parse::<u32>().ok())
        .max()
        .unwrap_or(0)
        + 1;
    let mut serial = next;
    let account_code = loop {
        if serial > 9999 {
            return Err(ApiError::Unprocessable("group_full"));
        }
        let candidate = format!("{group_code}{serial:04}");
        let used: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM accounts WHERE code = $1)")
                .bind(&candidate)
                .fetch_one(&mut *tx)
                .await?;
        if !used {
            break candidate;
        }
        serial += 1;
    };
    if !text_ok(&account_code, CODE_MAX_CHARS) {
        return Err(ApiError::Unprocessable("group_full"));
    }
    let account_id: i64 = sqlx::query_scalar(
        "INSERT INTO accounts (code, name_ar, name_en, kind, parent_id, is_postable)
         VALUES ($1, $2, $3, $4, $5, TRUE) RETURNING id",
    )
    .bind(&account_code)
    .bind(&name_ar)
    .bind(&name_en)
    .bind(&group_kind)
    .bind(group_id)
    .fetch_one(&mut *tx)
    .await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO parties (kind, name_ar, name_en, vat_number, phone, address, account_id,
                              street, building_no, district, city, postal_code)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) RETURNING id",
    )
    .bind(kind)
    .bind(&name_ar)
    .bind(&name_en)
    .bind(&vat)
    .bind(&phone)
    .bind(&address)
    .bind(account_id)
    .bind(&street)
    .bind(&building_no)
    .bind(&district)
    .bind(&city)
    .bind(&postal_code)
    .fetch_one(&mut *tx)
    .await?;
    audit(
        &mut tx,
        Some(user.id),
        "party.create",
        "party",
        Some(id),
        json!({ "kind": kind, "name_ar": name_ar, "account_code": account_code }),
    )
    .await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(PartyOut {
            id,
            kind: kind.to_string(),
            name_ar,
            name_en,
            vat_number: vat,
            phone,
            address,
            street,
            building_no,
            district,
            city,
            postal_code,
            account_code,
            active: true,
        }),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartyChange {
    name_ar: Option<String>,
    name_en: Option<String>,
    vat_number: Option<String>,
    phone: Option<String>,
    address: Option<String>,
    street: Option<String>,
    building_no: Option<String>,
    district: Option<String>,
    city: Option<String>,
    postal_code: Option<String>,
    active: Option<bool>,
}

/// `PATCH /parties/{id}`: changes the sent fields. An empty string clears
/// an optional field. The party's account is renamed with it.
pub async fn update_party(
    user: AuthUser,
    State(state): State<AppState>,
    path: Result<Path<i64>, PathRejection>,
    body: Result<ApiJson<PartyChange>, ApiError>,
) -> Result<Json<PartyOut>, ApiError> {
    user.authorize(&state.pool, "masters.write").await?;
    let Path(id) = path.map_err(|_| ApiError::NotFound)?;
    let ApiJson(req) = body?;
    let mut tx = state.pool.begin().await?;
    let current: Option<PartyOut> = sqlx::query_as(concat!(
        select_parties!(),
        " WHERE p.id = $1 FOR UPDATE OF p"
    ))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(mut p) = current else {
        return Err(ApiError::NotFound);
    };
    let mut changed = serde_json::Map::new();
    if let Some(n) = req.name_ar {
        p.name_ar = name(&n)?;
        changed.insert("name_ar".into(), json!(p.name_ar));
    }
    if req.name_en.is_some() {
        p.name_en = opt_text(req.name_en, NAME_MAX_CHARS, "invalid_name")?;
        changed.insert("name_en".into(), json!(p.name_en));
    }
    if req.vat_number.is_some() {
        p.vat_number = vat_number(req.vat_number)?;
        changed.insert("vat_number".into(), json!(p.vat_number));
    }
    if req.phone.is_some() {
        p.phone = opt_text(req.phone, 40, "invalid_phone")?;
        changed.insert("phone".into(), json!(p.phone));
    }
    if req.address.is_some() {
        p.address = opt_text(req.address, SHORT_TEXT_MAX_CHARS, "invalid_address")?;
        changed.insert("address".into(), json!(p.address));
    }
    if req.street.is_some() {
        p.street = opt_text(req.street, NAME_MAX_CHARS, "invalid_address")?;
        changed.insert("street".into(), json!(p.street));
    }
    if req.building_no.is_some() {
        p.building_no = digits(req.building_no, 4, "invalid_building_no")?;
        changed.insert("building_no".into(), json!(p.building_no));
    }
    if req.district.is_some() {
        p.district = opt_text(req.district, NAME_MAX_CHARS, "invalid_address")?;
        changed.insert("district".into(), json!(p.district));
    }
    if req.city.is_some() {
        p.city = opt_text(req.city, NAME_MAX_CHARS, "invalid_address")?;
        changed.insert("city".into(), json!(p.city));
    }
    if req.postal_code.is_some() {
        p.postal_code = digits(req.postal_code, 5, "invalid_postal_code")?;
        changed.insert("postal_code".into(), json!(p.postal_code));
    }
    if let Some(a) = req.active {
        p.active = a;
        changed.insert("active".into(), json!(a));
    }
    if changed.is_empty() {
        return Err(ApiError::Unprocessable("invalid_body"));
    }
    sqlx::query(
        "UPDATE parties SET name_ar = $2, name_en = $3, vat_number = $4, phone = $5,
                address = $6, is_active = $7, street = $8, building_no = $9, district = $10,
                city = $11, postal_code = $12 WHERE id = $1",
    )
    .bind(id)
    .bind(&p.name_ar)
    .bind(&p.name_en)
    .bind(&p.vat_number)
    .bind(&p.phone)
    .bind(&p.address)
    .bind(p.active)
    .bind(&p.street)
    .bind(&p.building_no)
    .bind(&p.district)
    .bind(&p.city)
    .bind(&p.postal_code)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE accounts SET name_ar = $2, name_en = $3
         WHERE id = (SELECT account_id FROM parties WHERE id = $1)",
    )
    .bind(id)
    .bind(&p.name_ar)
    .bind(&p.name_en)
    .execute(&mut *tx)
    .await?;
    audit(
        &mut tx,
        Some(user.id),
        "party.update",
        "party",
        Some(id),
        Value::Object(changed),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(p))
}

// ------------------------------------------------------------ warehouses

#[derive(Serialize, sqlx::FromRow)]
pub struct WarehouseOut {
    pub id: i64,
    pub code: String,
    pub name_ar: String,
    pub name_en: Option<String>,
    pub branch_id: i64,
    pub active: bool,
}

/// `GET /warehouses`: ordered by code.
pub async fn list_warehouses(
    _user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<WarehouseOut>>, ApiError> {
    let rows = sqlx::query_as(
        "SELECT id, code, name_ar, name_en, branch_id, is_active AS active
         FROM warehouses ORDER BY code COLLATE \"C\"",
    )
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(rows))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewWarehouse {
    code: String,
    name_ar: String,
    name_en: Option<String>,
    /// Defaults to the main branch `01`.
    branch_id: Option<i64>,
}

/// `POST /warehouses`.
pub async fn create_warehouse(
    user: AuthUser,
    State(state): State<AppState>,
    body: Result<ApiJson<NewWarehouse>, ApiError>,
) -> Result<(StatusCode, Json<WarehouseOut>), ApiError> {
    user.authorize(&state.pool, "masters.write").await?;
    let ApiJson(req) = body?;
    let code = code(&req.code)?;
    let name_ar = name(&req.name_ar)?;
    let name_en = opt_text(req.name_en, NAME_MAX_CHARS, "invalid_name")?;
    let mut tx = state.pool.begin().await?;
    let branch_id: i64 = match req.branch_id {
        Some(b) => {
            sqlx::query_scalar("SELECT id FROM branches WHERE id = $1 AND is_active")
                .bind(b)
                .fetch_optional(&mut *tx)
                .await?
        }
        None => {
            sqlx::query_scalar("SELECT id FROM branches WHERE code = '01' AND is_active")
                .fetch_optional(&mut *tx)
                .await?
        }
    }
    .ok_or(ApiError::Unprocessable("unknown_branch"))?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO warehouses (code, name_ar, name_en, branch_id) VALUES ($1, $2, $3, $4) RETURNING id",
    )
    .bind(&code)
    .bind(&name_ar)
    .bind(&name_en)
    .bind(branch_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| unique_error(e, "duplicate_warehouse"))?;
    audit(
        &mut tx,
        Some(user.id),
        "warehouse.create",
        "warehouse",
        Some(id),
        json!({ "code": code }),
    )
    .await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(WarehouseOut {
            id,
            code,
            name_ar,
            name_en,
            branch_id,
            active: true,
        }),
    ))
}

// ----------------------------------------------------------------- items

#[derive(Serialize)]
pub struct ItemOut {
    pub id: i64,
    pub code: String,
    pub barcode: Option<String>,
    pub name_ar: String,
    pub name_en: Option<String>,
    pub unit_ar: String,
    pub unit_en: Option<String>,
    pub kind: String,
    /// Decimal string, e.g. "12.50".
    pub sale_price: String,
    /// Percent as a decimal string, e.g. "15.00".
    pub vat_rate: String,
    /// Quantity with 3 decimals, e.g. "5.000".
    pub min_qty: String,
    pub active: bool,
}

#[derive(sqlx::FromRow)]
struct ItemRow {
    id: i64,
    code: String,
    barcode: Option<String>,
    name_ar: String,
    name_en: Option<String>,
    unit_ar: String,
    unit_en: Option<String>,
    kind: String,
    sale_price_halalas: i64,
    vat_rate_bp: i32,
    min_qty_milli: i64,
    is_active: bool,
}

impl From<ItemRow> for ItemOut {
    fn from(r: ItemRow) -> Self {
        Self {
            id: r.id,
            code: r.code,
            barcode: r.barcode,
            name_ar: r.name_ar,
            name_en: r.name_en,
            unit_ar: r.unit_ar,
            unit_en: r.unit_en,
            kind: r.kind,
            sale_price: Money::from_halalas(r.sale_price_halalas).to_string(),
            vat_rate: Money::from_halalas(i64::from(r.vat_rate_bp)).to_string(),
            min_qty: format_qty(r.min_qty_milli),
            active: r.is_active,
        }
    }
}

macro_rules! select_items {
    () => {
        "SELECT id, code, barcode, name_ar, name_en, unit_ar, unit_en, kind,
        sale_price_halalas, vat_rate_bp, min_qty_milli, is_active FROM items"
    };
}

/// `GET /items`: ordered by code.
pub async fn list_items(
    _user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<ItemOut>>, ApiError> {
    let rows: Vec<ItemRow> =
        sqlx::query_as(concat!(select_items!(), " ORDER BY code COLLATE \"C\""))
            .fetch_all(&state.pool)
            .await?;
    Ok(Json(rows.into_iter().map(ItemOut::from).collect()))
}

/// A VAT rate in percent ("15", "15.00", "0") as basis points.
fn vat_rate(raw: &str) -> Result<i32, ApiError> {
    let bad = ApiError::Unprocessable("invalid_vat_rate");
    let bp = Money::parse(raw)
        .map_err(|_| ApiError::Unprocessable("invalid_vat_rate"))?
        .halalas();
    if !(0..=10_000).contains(&bp) {
        return Err(bad);
    }
    i32::try_from(bp).map_err(|_| bad)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemIn {
    code: Option<String>,
    barcode: Option<String>,
    name_ar: Option<String>,
    name_en: Option<String>,
    unit_ar: Option<String>,
    unit_en: Option<String>,
    kind: Option<String>,
    sale_price: Option<String>,
    vat_rate: Option<String>,
    min_qty: Option<String>,
    active: Option<bool>,
}

/// Validated item fields, starting from `base` (a new item's defaults or
/// the stored item) and applying what the request sent.
fn apply_item(base: ItemRow, req: ItemIn) -> Result<(ItemRow, Value), ApiError> {
    let mut r = base;
    let mut changed = serde_json::Map::new();
    if let Some(c) = req.code {
        r.code = code(&c)?;
        changed.insert("code".into(), json!(r.code));
    }
    if req.barcode.is_some() {
        r.barcode = opt_text(req.barcode, 64, "invalid_barcode")?;
        changed.insert("barcode".into(), json!(r.barcode));
    }
    if let Some(n) = req.name_ar {
        r.name_ar = name(&n)?;
        changed.insert("name_ar".into(), json!(r.name_ar));
    }
    if req.name_en.is_some() {
        r.name_en = opt_text(req.name_en, NAME_MAX_CHARS, "invalid_name")?;
        changed.insert("name_en".into(), json!(r.name_en));
    }
    if let Some(u) = req.unit_ar {
        let u = u.trim().to_string();
        if u.is_empty() || !text_ok(&u, 40) {
            return Err(ApiError::Unprocessable("invalid_unit"));
        }
        r.unit_ar = u;
        changed.insert("unit_ar".into(), json!(r.unit_ar));
    }
    if req.unit_en.is_some() {
        r.unit_en = opt_text(req.unit_en, 40, "invalid_unit")?;
        changed.insert("unit_en".into(), json!(r.unit_en));
    }
    if let Some(k) = req.kind {
        if k != "stock" && k != "service" {
            return Err(ApiError::Unprocessable("invalid_item_kind"));
        }
        r.kind = k;
        changed.insert("kind".into(), json!(r.kind));
    }
    if let Some(p) = req.sale_price {
        r.sale_price_halalas = parse_amount(Some(&p))?.halalas();
        changed.insert("sale_price".into(), json!(p.trim()));
    }
    if let Some(v) = req.vat_rate {
        r.vat_rate_bp = vat_rate(&v)?;
        changed.insert("vat_rate".into(), json!(v.trim()));
    }
    if let Some(q) = req.min_qty {
        r.min_qty_milli = parse_qty(&q)?;
        changed.insert("min_qty".into(), json!(format_qty(r.min_qty_milli)));
    }
    if let Some(a) = req.active {
        r.is_active = a;
        changed.insert("active".into(), json!(a));
    }
    Ok((r, Value::Object(changed)))
}

/// `POST /items`: `code`, `name_ar`, `unit_ar` and `kind` are required.
pub async fn create_item(
    user: AuthUser,
    State(state): State<AppState>,
    body: Result<ApiJson<ItemIn>, ApiError>,
) -> Result<(StatusCode, Json<ItemOut>), ApiError> {
    user.authorize(&state.pool, "masters.write").await?;
    let ApiJson(req) = body?;
    if req.code.is_none() || req.name_ar.is_none() || req.unit_ar.is_none() || req.kind.is_none() {
        return Err(ApiError::Unprocessable("invalid_body"));
    }
    let base = ItemRow {
        id: 0,
        code: String::new(),
        barcode: None,
        name_ar: String::new(),
        name_en: None,
        unit_ar: String::new(),
        unit_en: None,
        kind: String::new(),
        sale_price_halalas: 0,
        vat_rate_bp: 1500,
        min_qty_milli: 0,
        is_active: true,
    };
    let (mut r, details) = apply_item(base, req)?;
    let mut tx = state.pool.begin().await?;
    r.id = sqlx::query_scalar(
        "INSERT INTO items (code, barcode, name_ar, name_en, unit_ar, unit_en, kind,
                            sale_price_halalas, vat_rate_bp, min_qty_milli, is_active)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) RETURNING id",
    )
    .bind(&r.code)
    .bind(&r.barcode)
    .bind(&r.name_ar)
    .bind(&r.name_en)
    .bind(&r.unit_ar)
    .bind(&r.unit_en)
    .bind(&r.kind)
    .bind(r.sale_price_halalas)
    .bind(r.vat_rate_bp)
    .bind(r.min_qty_milli)
    .bind(r.is_active)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| unique_error(e, "duplicate_item"))?;
    audit(
        &mut tx,
        Some(user.id),
        "item.create",
        "item",
        Some(r.id),
        details,
    )
    .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(r.into())))
}

/// `PATCH /items/{id}`: changes the sent fields.
pub async fn update_item(
    user: AuthUser,
    State(state): State<AppState>,
    path: Result<Path<i64>, PathRejection>,
    body: Result<ApiJson<ItemIn>, ApiError>,
) -> Result<Json<ItemOut>, ApiError> {
    user.authorize(&state.pool, "masters.write").await?;
    let Path(id) = path.map_err(|_| ApiError::NotFound)?;
    let ApiJson(req) = body?;
    let mut tx = state.pool.begin().await?;
    let current: Option<ItemRow> =
        sqlx::query_as(concat!(select_items!(), " WHERE id = $1 FOR UPDATE"))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(current) = current else {
        return Err(ApiError::NotFound);
    };
    let (r, details) = apply_item(current, req)?;
    if details.as_object().is_some_and(serde_json::Map::is_empty) {
        return Err(ApiError::Unprocessable("invalid_body"));
    }
    sqlx::query(
        "UPDATE items SET code = $2, barcode = $3, name_ar = $4, name_en = $5, unit_ar = $6,
                unit_en = $7, kind = $8, sale_price_halalas = $9, vat_rate_bp = $10,
                min_qty_milli = $11, is_active = $12 WHERE id = $1",
    )
    .bind(id)
    .bind(&r.code)
    .bind(&r.barcode)
    .bind(&r.name_ar)
    .bind(&r.name_en)
    .bind(&r.unit_ar)
    .bind(&r.unit_en)
    .bind(&r.kind)
    .bind(r.sale_price_halalas)
    .bind(r.vat_rate_bp)
    .bind(r.min_qty_milli)
    .bind(r.is_active)
    .execute(&mut *tx)
    .await
    .map_err(|e| unique_error(e, "duplicate_item"))?;
    audit(
        &mut tx,
        Some(user.id),
        "item.update",
        "item",
        Some(id),
        details,
    )
    .await?;
    tx.commit().await?;
    Ok(Json(r.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantities() {
        assert_eq!(parse_qty("12").unwrap(), 12_000);
        assert_eq!(parse_qty("1.5").unwrap(), 1_500);
        assert_eq!(parse_qty("0.250").unwrap(), 250);
        assert!(parse_qty("-1").is_err());
        assert!(parse_qty("1.2345").is_err());
        assert!(parse_qty("").is_err());
        assert!(parse_qty("1e3").is_err());
        assert_eq!(format_qty(1_500), "1.500");
        assert_eq!(format_qty(-250), "-0.250");
    }

    #[test]
    fn vat_numbers() {
        assert_eq!(
            vat_number(Some(" 300000000000003 ".into()))
                .unwrap()
                .as_deref(),
            Some("300000000000003")
        );
        assert_eq!(vat_number(Some("".into())).unwrap(), None);
        assert!(vat_number(Some("100000000000003".into())).is_err());
        assert!(vat_number(Some("30000000000003".into())).is_err());
        assert!(vat_number(Some("30000000000000a3".into())).is_err());
    }

    #[test]
    fn vat_rates() {
        assert_eq!(vat_rate("15").unwrap(), 1500);
        assert_eq!(vat_rate("0").unwrap(), 0);
        assert!(vat_rate("101").is_err());
        assert!(vat_rate("-1").is_err());
    }
}
