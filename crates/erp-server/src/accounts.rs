//! Chart of accounts endpoints. Every new account is first validated by
//! [`erp_core::Chart::add`] against the stored chart, so the API and the
//! accounting core enforce the same rules.

use axum::{Json, extract::State, http::StatusCode};
use erp_core::{Account, AccountKind, Chart, ChartError};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgExecutor, PgPool};

use crate::{audit::audit, auth::AuthUser, error::ApiError, json::ApiJson, state::AppState};

/// Postgres SQLSTATE for `unique_violation`.
const UNIQUE_VIOLATION: &str = "23505";

/// Length limits, in characters. Keep in step with the Arabic messages for
/// `invalid_code` / `invalid_name` in `error.rs`.
pub(crate) const CODE_MAX_CHARS: usize = 32;
const NAME_MAX_CHARS: usize = 200;

/// True when `s` has no control characters (NUL, newlines, ...) and is at
/// most `max_chars` characters long. Ordinary Unicode, Arabic included, passes.
/// Postgres rejects NUL in text and jsonb, so this keeps bad input from
/// reaching the database as a 500.
pub(crate) fn text_ok(s: &str, max_chars: usize) -> bool {
    s.chars().count() <= max_chars && !s.chars().any(char::is_control)
}

fn kind_str(kind: AccountKind) -> &'static str {
    match kind {
        AccountKind::Asset => "asset",
        AccountKind::Liability => "liability",
        AccountKind::Equity => "equity",
        AccountKind::Revenue => "revenue",
        AccountKind::Expense => "expense",
    }
}

pub(crate) fn parse_kind(s: &str) -> Option<AccountKind> {
    match s {
        "asset" => Some(AccountKind::Asset),
        "liability" => Some(AccountKind::Liability),
        "equity" => Some(AccountKind::Equity),
        "revenue" => Some(AccountKind::Revenue),
        "expense" => Some(AccountKind::Expense),
        _ => None,
    }
}

/// Maps a rule violation from the core to an HTTP error with a specific code.
fn chart_error(err: ChartError) -> ApiError {
    match err {
        ChartError::EmptyCode => ApiError::Unprocessable("empty_code"),
        ChartError::DuplicateCode(_) => ApiError::Conflict("duplicate_code"),
        ChartError::ParentNotFound(_) => ApiError::Unprocessable("unknown_parent"),
        ChartError::ParentIsPostable(_) => ApiError::Unprocessable("parent_not_group"),
        ChartError::KindMismatch { .. } => ApiError::Unprocessable("kind_mismatch"),
    }
}

/// Maps an INSERT failure: a unique violation on `code` that slipped past the
/// pre-check (a concurrent creation) is the same `duplicate_code` conflict.
fn insert_error(err: sqlx::Error) -> ApiError {
    if let sqlx::Error::Database(db) = &err
        && db.code().as_deref() == Some(UNIQUE_VIOLATION)
    {
        return ApiError::Conflict("duplicate_code");
    }
    err.into()
}

/// An account as stored and as returned by the API.
#[derive(Serialize, sqlx::FromRow)]
pub struct AccountOut {
    pub id: i64,
    pub code: String,
    pub name_ar: String,
    pub name_en: Option<String>,
    pub kind: String,
    pub parent_code: Option<String>,
    pub postable: bool,
    pub active: bool,
}

/// All accounts with their parent's code, in the same byte order as the
/// core's chart (`COLLATE "C"`), independent of the database locale.
const SELECT_ACCOUNTS: &str = "SELECT a.id, a.code, a.name_ar, a.name_en, a.kind,
            p.code AS parent_code, a.is_postable AS postable, a.is_active AS active
     FROM accounts a LEFT JOIN accounts p ON p.id = a.parent_id
     ORDER BY a.code COLLATE \"C\"";

fn corrupt(reason: &str, code: &str) -> ApiError {
    tracing::error!(
        account = code,
        reason,
        "stored chart of accounts is inconsistent"
    );
    ApiError::Internal
}

pub(crate) async fn load_chart_from<'e>(executor: impl PgExecutor<'e>) -> Result<Chart, ApiError> {
    let rows: Vec<AccountOut> = sqlx::query_as(SELECT_ACCOUNTS).fetch_all(executor).await?;

    let mut pending = Vec::with_capacity(rows.len());
    for row in rows {
        let kind = parse_kind(&row.kind).ok_or_else(|| corrupt("unknown kind", &row.code))?;
        pending.push(Account {
            code: row.code,
            name_ar: row.name_ar,
            kind,
            parent: row.parent_code,
            postable: row.postable,
        });
    }

    // `Chart::add` needs a parent before its children, so add in passes
    // rather than relying on id order.
    let mut chart = Chart::new();
    while !pending.is_empty() {
        let mut deferred = Vec::new();
        let before = pending.len();
        for account in pending {
            let parent_loaded = account
                .parent
                .as_deref()
                .is_none_or(|p| chart.get(p).is_some());
            if parent_loaded {
                let code = account.code.clone();
                chart
                    .add(account)
                    .map_err(|err| corrupt(&err.to_string(), &code))?;
            } else {
                deferred.push(account);
            }
        }
        if deferred.len() == before {
            return Err(corrupt(
                "parent cycle or dangling parent",
                &deferred[0].code,
            ));
        }
        pending = deferred;
    }
    Ok(chart)
}

/// Loads the whole chart of accounts into an [`erp_core::Chart`] (parents are
/// added before their children whatever the row ids are).
pub async fn load_chart(pool: &PgPool) -> Result<Chart, ApiError> {
    load_chart_from(pool).await
}

/// `GET /accounts`: every account ordered by code. Any authenticated user.
pub async fn list(
    _user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<AccountOut>>, ApiError> {
    let accounts = sqlx::query_as(SELECT_ACCOUNTS)
        .fetch_all(&state.pool)
        .await?;
    Ok(Json(accounts))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateAccount {
    code: String,
    name_ar: String,
    name_en: Option<String>,
    kind: String,
    parent_code: Option<String>,
    /// Defaults to `true` (a leaf); pass `false` to create a group.
    postable: Option<bool>,
}

/// `POST /accounts`: creates an account. Requires `accounts.write`.
pub async fn create(
    user: AuthUser,
    State(state): State<AppState>,
    // Extracted as a Result so the permission check below runs first: a user
    // without permission gets the audited 403 even for a malformed body.
    body: Result<ApiJson<CreateAccount>, ApiError>,
) -> Result<(StatusCode, Json<AccountOut>), ApiError> {
    user.authorize(&state.pool, "accounts.write").await?;
    let ApiJson(req) = body?;

    let kind = parse_kind(&req.kind).ok_or(ApiError::Unprocessable("invalid_kind"))?;
    let code = req.code.trim().to_string();
    let name_ar = req.name_ar.trim().to_string();
    let name_en = req
        .name_en
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty());
    let parent_code = req.parent_code.map(|p| p.trim().to_string());

    if !text_ok(&code, CODE_MAX_CHARS)
        || parent_code
            .as_deref()
            .is_some_and(|p| !text_ok(p, CODE_MAX_CHARS))
    {
        return Err(ApiError::Unprocessable("invalid_code"));
    }
    if !text_ok(&name_ar, NAME_MAX_CHARS)
        || name_en
            .as_deref()
            .is_some_and(|n| !text_ok(n, NAME_MAX_CHARS))
    {
        return Err(ApiError::Unprocessable("invalid_name"));
    }
    if name_ar.is_empty() {
        return Err(ApiError::Unprocessable("empty_name"));
    }
    let postable = req.postable.unwrap_or(true);

    let mut tx = state.pool.begin().await?;

    // Validate with the accounting core against the stored chart first.
    let mut chart = load_chart_from(&mut *tx).await?;
    chart
        .add(Account {
            code: code.clone(),
            name_ar: name_ar.clone(),
            kind,
            parent: parent_code.clone(),
            postable,
        })
        .map_err(chart_error)?;

    let id: i64 = sqlx::query_scalar(
        "INSERT INTO accounts (code, name_ar, name_en, kind, parent_id, is_postable)
         VALUES ($1, $2, $3, $4, (SELECT id FROM accounts WHERE code = $5), $6)
         RETURNING id",
    )
    .bind(&code)
    .bind(&name_ar)
    .bind(&name_en)
    .bind(kind_str(kind))
    .bind(&parent_code)
    .bind(postable)
    .fetch_one(&mut *tx)
    .await
    .map_err(insert_error)?;

    audit(
        &mut tx,
        Some(user.id),
        "accounts.create",
        "account",
        Some(id),
        json!({
            "code": code,
            "kind": kind_str(kind),
            "parent_code": parent_code,
            "postable": postable,
        }),
    )
    .await?;
    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(AccountOut {
            id,
            code,
            name_ar,
            name_en,
            kind: kind_str(kind).to_string(),
            parent_code,
            postable,
            active: true,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_ok_rejects_control_chars_and_long_text() {
        assert!(text_ok("1100-أ", CODE_MAX_CHARS));
        assert!(text_ok("الصندوق الرئيسي", NAME_MAX_CHARS));
        assert!(text_ok(&"أ".repeat(CODE_MAX_CHARS), CODE_MAX_CHARS));
        assert!(!text_ok(&"أ".repeat(CODE_MAX_CHARS + 1), CODE_MAX_CHARS));
        assert!(!text_ok("a\0b", NAME_MAX_CHARS));
        assert!(!text_ok("a\nb", NAME_MAX_CHARS));
        assert!(!text_ok("a\u{7f}", NAME_MAX_CHARS));
    }

    #[test]
    fn kind_strings_round_trip() {
        for kind in [
            AccountKind::Asset,
            AccountKind::Liability,
            AccountKind::Equity,
            AccountKind::Revenue,
            AccountKind::Expense,
        ] {
            assert_eq!(parse_kind(kind_str(kind)), Some(kind));
        }
        assert_eq!(parse_kind("Asset"), None);
        assert_eq!(parse_kind(""), None);
    }

    #[test]
    fn core_errors_map_to_codes() {
        let cases = [
            (ChartError::EmptyCode, 422, "empty_code"),
            (ChartError::DuplicateCode("1".into()), 409, "duplicate_code"),
            (
                ChartError::ParentNotFound("1".into()),
                422,
                "unknown_parent",
            ),
            (
                ChartError::ParentIsPostable("1".into()),
                422,
                "parent_not_group",
            ),
            (
                ChartError::KindMismatch {
                    code: "1".into(),
                    parent: "2".into(),
                },
                422,
                "kind_mismatch",
            ),
        ];
        for (err, status, code) in cases {
            let mapped = chart_error(err);
            let expected = if status == 409 {
                ApiError::Conflict(code)
            } else {
                ApiError::Unprocessable(code)
            };
            assert_eq!(format!("{mapped:?}"), format!("{expected:?}"));
        }
    }

    /// The race where two requests pass the pre-check and both INSERT: the
    /// loser's unique violation (23505) must become the same 409.
    #[sqlx::test(migrations = "../../migrations")]
    async fn unique_violation_on_insert_maps_to_duplicate_code(pool: PgPool) {
        let insert = "INSERT INTO accounts (code, name_ar, kind) VALUES ('1000', 'الأصول', 'asset')";
        sqlx::query(insert).execute(&pool).await.unwrap();
        let err = sqlx::query(insert).execute(&pool).await.unwrap_err();
        assert!(matches!(
            insert_error(err),
            ApiError::Conflict("duplicate_code")
        ));
    }
}
