//! The business that issues the invoices, and the ZATCA phase-1 QR code.
//!
//! The profile is one row (`company`). Reading it is open to any signed-in
//! user (the printed invoice needs it); changing it needs `settings.manage`.
//!
//! The QR code follows ZATCA's E-Invoicing Detailed Technical Guideline: a
//! TLV sequence (tag: 1 byte, length: 1 byte counting UTF-8 bytes, value)
//! of tags 1 to 5 (seller name, VAT number, timestamp, total with VAT, VAT
//! total), encoded in Base64.

use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    accounts::text_ok, audit::audit, auth::AuthUser, error::ApiError, json::ApiJson,
    masters::vat_number, state::AppState,
};

const NAME_MAX_CHARS: usize = 200;
const FIELD_MAX_CHARS: usize = 100;
/// A TLV length is one byte, so no QR value may pass 255 UTF-8 bytes.
const TLV_MAX_BYTES: usize = 255;

#[derive(Serialize, Deserialize, sqlx::FromRow, Default, Clone)]
pub struct Company {
    pub name_ar: String,
    pub name_en: Option<String>,
    pub vat_number: Option<String>,
    pub cr_number: Option<String>,
    pub street: Option<String>,
    pub building_no: Option<String>,
    pub district: Option<String>,
    pub city: Option<String>,
    pub postal_code: Option<String>,
    pub phone: Option<String>,
}

macro_rules! select_company {
    () => {
        "SELECT name_ar, name_en, vat_number, cr_number, street, building_no, district,
                city, postal_code, phone FROM company WHERE id = 1"
    };
}

pub(crate) async fn load(pool: &sqlx::PgPool) -> Result<Company, ApiError> {
    Ok(sqlx::query_as(select_company!())
        .fetch_optional(pool)
        .await?
        .unwrap_or_default())
}

/// `GET /settings/company`.
pub async fn get(
    _user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Company>, ApiError> {
    load(&state.pool).await.map(Json)
}

fn field(raw: Option<String>) -> Result<Option<String>, ApiError> {
    let s = raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if s.as_deref().is_some_and(|s| !text_ok(s, FIELD_MAX_CHARS)) {
        return Err(ApiError::Unprocessable("invalid_company_field"));
    }
    Ok(s)
}

/// `PUT /settings/company`: the whole profile. Requires `settings.manage`.
pub async fn put(
    user: AuthUser,
    State(state): State<AppState>,
    body: Result<ApiJson<Company>, ApiError>,
) -> Result<Json<Company>, ApiError> {
    user.authorize(&state.pool, "settings.manage").await?;
    let ApiJson(req) = body?;
    let name_ar = req.name_ar.trim().to_string();
    if name_ar.is_empty() {
        return Err(ApiError::Unprocessable("empty_company_name"));
    }
    if !text_ok(&name_ar, NAME_MAX_CHARS) || name_ar.len() > TLV_MAX_BYTES {
        return Err(ApiError::Unprocessable("invalid_company_name"));
    }
    let name_en = field(req.name_en)?;
    let company = Company {
        name_ar,
        name_en,
        vat_number: vat_number(req.vat_number)?,
        cr_number: field(req.cr_number)?,
        street: field(req.street)?,
        building_no: field(req.building_no)?,
        district: field(req.district)?,
        city: field(req.city)?,
        postal_code: field(req.postal_code)?,
        phone: field(req.phone)?,
    };
    let mut tx = state.pool.begin().await?;
    sqlx::query(
        "INSERT INTO company (id, name_ar, name_en, vat_number, cr_number, street, building_no,
                              district, city, postal_code, phone, updated_at)
         VALUES (1, $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, now())
         ON CONFLICT (id) DO UPDATE SET
            name_ar = EXCLUDED.name_ar, name_en = EXCLUDED.name_en,
            vat_number = EXCLUDED.vat_number, cr_number = EXCLUDED.cr_number,
            street = EXCLUDED.street, building_no = EXCLUDED.building_no,
            district = EXCLUDED.district, city = EXCLUDED.city,
            postal_code = EXCLUDED.postal_code, phone = EXCLUDED.phone, updated_at = now()",
    )
    .bind(&company.name_ar)
    .bind(&company.name_en)
    .bind(&company.vat_number)
    .bind(&company.cr_number)
    .bind(&company.street)
    .bind(&company.building_no)
    .bind(&company.district)
    .bind(&company.city)
    .bind(&company.postal_code)
    .bind(&company.phone)
    .execute(&mut *tx)
    .await?;
    audit(
        &mut tx,
        Some(user.id),
        "settings.company",
        "settings",
        None,
        json!(company),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(company))
}

// ------------------------------------------------------------------ QR

/// The ZATCA phase-1 QR payload: Base64 of the TLV of tags 1 to 5. `None`
/// when a value does not fit a one-byte length.
pub fn zatca_qr(
    seller: &str,
    vat_number: &str,
    timestamp: &str,
    total: &str,
    vat_total: &str,
) -> Option<String> {
    let mut tlv = Vec::new();
    for (tag, value) in [seller, vat_number, timestamp, total, vat_total]
        .iter()
        .enumerate()
    {
        let len = u8::try_from(value.len()).ok()?;
        tlv.push(u8::try_from(tag + 1).ok()?);
        tlv.push(len);
        tlv.extend_from_slice(value.as_bytes());
    }
    Some(base64(&tlv))
}

/// Standard Base64 (RFC 4648) with padding.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (i, shift) in [18u32, 12, 6, 0].iter().enumerate() {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[((n >> shift) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    /// The worked example of ZATCA's Detailed Technical Guideline.
    #[test]
    fn qr_matches_the_zatca_example() {
        assert_eq!(
            zatca_qr(
                "Bobs Records",
                "310122393500003",
                "2022-04-25T15:30:00Z",
                "1000.00",
                "150.00"
            )
            .unwrap(),
            "AQxCb2JzIFJlY29yZHMCDzMxMDEyMjM5MzUwMDAwMwMUMjAyMi0wNC0yNVQxNTozMDowMFoEBzEwMDAuMDAFBjE1MC4wMA=="
        );
    }

    #[test]
    fn qr_counts_utf8_bytes_and_refuses_long_values() {
        let qr = zatca_qr(
            "مؤسسة",
            "300000000000003",
            "2026-12-11T09:00:00Z",
            "1.15",
            "0.15",
        )
        .unwrap();
        // "مؤسسة" is 5 Arabic letters, 10 UTF-8 bytes: tag 1, length 10.
        assert!(qr.starts_with("AQrZ"));
        assert!(zatca_qr(&"أ".repeat(128), "3", "t", "1", "0").is_none());
        assert!(zatca_qr(&"أ".repeat(127), "3", "t", "1", "0").is_some());
    }
}
