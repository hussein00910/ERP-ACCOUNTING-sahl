//! PDF and Excel export of the reports.
//!
//! Every report handler takes optional `format` (`json`, the default, `pdf`
//! or `xlsx`) and `lang` (`ar`, the default, or `en`) query parameters and
//! checks them in this order: `reports.read`, the query string
//! (`invalid_body`), `format`/`lang` (`invalid_format`, `invalid_lang`),
//! `reports.export` when a file is asked for (a 403 audited before anything
//! is read), then the report's own parameters. The handler then builds its
//! JSON exactly as before and hands it to [`respond`]: JSON goes back as is,
//! a file is built from that same JSON (read strictly: a missing or mistyped
//! field is a 500, never an empty cell), rendered on the blocking pool and
//! audited as `report.export` before it is returned. JSON requests and
//! failed requests write no audit row.

use axum::{
    Json,
    http::header,
    response::{IntoResponse, Response},
};
use erp_core::Money;
use erp_export::{Cell, Column, ColumnKind, ExportError, Lang, ReportDoc, Row, RowStyle, Section};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::Semaphore;

use crate::{
    audit::audit_committed,
    auth::{AuthUser, run_limited},
    error::ApiError,
    state::AppState,
};

/// Permission needed, on top of `reports.read`, to download a report file.
const EXPORT_PERMISSION: &str = "reports.export";

/// Most report files rendered at once: rendering is CPU-bound, so a burst of
/// exports queues instead of starving the rest of the server.
static EXPORT_PERMITS: Semaphore = Semaphore::const_new(2);

const XLSX_CONTENT_TYPE: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";

/// What the client asked to receive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Format {
    Json,
    Pdf,
    Xlsx,
}

/// The `format` and `lang` query parameters of a report request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ExportRequest {
    pub(super) format: Format,
    pub(super) lang: Lang,
}

impl ExportRequest {
    /// A file needs `reports.export`; a denial is audited like every other
    /// permission check. JSON needs nothing more than `reports.read`.
    pub(super) async fn authorize(&self, pool: &PgPool, user: &AuthUser) -> Result<(), ApiError> {
        if self.format == Format::Json {
            Ok(())
        } else {
            user.authorize(pool, EXPORT_PERMISSION).await
        }
    }
}

/// Parses `format` and `lang` (absent: `json`, `ar`). Values are exact and
/// lower case: anything else is `invalid_format` / `invalid_lang`.
pub(super) fn parse_export(
    format: Option<&str>,
    lang: Option<&str>,
) -> Result<ExportRequest, ApiError> {
    let format = match format {
        None | Some("json") => Format::Json,
        Some("pdf") => Format::Pdf,
        Some("xlsx") => Format::Xlsx,
        Some(_) => return Err(ApiError::Unprocessable("invalid_format")),
    };
    let lang = match lang {
        None | Some("ar") => Lang::Ar,
        Some("en") => Lang::En,
        Some(_) => return Err(ApiError::Unprocessable("invalid_lang")),
    };
    Ok(ExportRequest { format, lang })
}

/// The reports that can be exported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Report {
    TrialBalance,
    AccountStatement,
}

impl Report {
    /// Name of the report in audit rows and file names.
    pub(super) fn slug(self) -> &'static str {
        match self {
            Self::TrialBalance => "trial-balance",
            Self::AccountStatement => "account-statement",
        }
    }

    /// The document of the report, built from its JSON.
    fn document(self, value: &Value, lang: Lang, branch: String) -> Result<ReportDoc, ApiError> {
        match self {
            Self::TrialBalance => trial_balance_doc(value, lang, branch),
            Self::AccountStatement => statement_doc(value, lang, branch),
        }
    }

    /// The parameters the report echoes in its JSON, as recorded in the audit
    /// row (an absent optional parameter is `null`).
    fn filters(self, value: &Value) -> Result<Value, ApiError> {
        Ok(match self {
            Self::TrialBalance => json!({
                "as_of": opt_str(value, "as_of")?,
                "branch_id": opt_i64(value, "branch_id")?,
            }),
            Self::AccountStatement => json!({
                "account": str_field(field(value, "account")?, "code")?,
                "from": str_field(value, "from")?,
                "to": str_field(value, "to")?,
                "branch_id": opt_i64(value, "branch_id")?,
            }),
        })
    }

    /// The file name without extension, before [`sanitize_stem`]: the slug
    /// and the report's date (`as_of`, else `to`, else `all`); the statement
    /// also names its account and window.
    fn file_stem(self, value: &Value) -> Result<String, ApiError> {
        match self {
            Self::AccountStatement => Ok(format!(
                "{}-{}-{}_{}",
                self.slug(),
                str_field(field(value, "account")?, "code")?,
                str_field(value, "from")?,
                str_field(value, "to")?,
            )),
            Self::TrialBalance => {
                let date = match value.get("as_of").and_then(Value::as_str) {
                    Some(as_of) => as_of,
                    None => value.get("to").and_then(Value::as_str).unwrap_or("all"),
                };
                Ok(format!("{}-{date}", self.slug()))
            }
        }
    }
}

/// Answers a report request: the JSON as is, or the report rendered as a
/// PDF or Excel file. A file is audited (`report.export`) before it is
/// returned; if rendering or auditing fails nothing is returned.
pub(super) async fn respond(
    state: &AppState,
    user: &AuthUser,
    request: ExportRequest,
    report: Report,
    value: Value,
) -> Result<Response, ApiError> {
    type Render = fn(&ReportDoc, Lang) -> Result<Vec<u8>, ExportError>;
    let (format_name, content_type, render): (&str, &str, Render) = match request.format {
        Format::Json => return Ok(Json(value).into_response()),
        Format::Pdf => ("pdf", "application/pdf", erp_export::render_pdf),
        Format::Xlsx => ("xlsx", XLSX_CONTENT_TYPE, erp_export::render_xlsx),
    };
    let lang = request.lang;

    let branch = branch_label(&state.pool, &value, lang).await?;
    let doc = report.document(&value, lang, branch)?;
    let filename = format!(
        "{}.{format_name}",
        sanitize_stem(&report.file_stem(&value)?)
    );
    let filters = report.filters(&value)?;

    let bytes = run_limited(&EXPORT_PERMITS, move || render(&doc, lang))
        .await?
        .map_err(|err| {
            tracing::error!(error = %err, report = report.slug(), "report rendering failed");
            ApiError::Internal
        })?;

    audit_committed(
        &state.pool,
        Some(user.id),
        "report.export",
        "report",
        None,
        json!({
            "report": report.slug(),
            "format": format_name,
            "lang": lang_name(lang),
            "filters": filters,
        }),
    )
    .await?;

    Ok((
        [
            (header::CONTENT_TYPE, content_type.to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{filename}\""),
            ),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        bytes,
    )
        .into_response())
}

fn lang_name(lang: Lang) -> &'static str {
    match lang {
        Lang::Ar => "ar",
        Lang::En => "en",
    }
}

/// Every character outside `[A-Za-z0-9_-]` becomes `_`, so the name is safe
/// in a quoted `Content-Disposition` value and on any file system.
fn sanitize_stem(stem: &str) -> String {
    stem.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The branch line of the report header: all branches when the report is
/// not limited to one, else `"{code} — {name}"` (the English name for `En`
/// when the branch has one).
async fn branch_label(pool: &PgPool, value: &Value, lang: Lang) -> Result<String, ApiError> {
    let Some(id) = opt_i64(value, "branch_id")? else {
        return Ok(pick(lang, "جميع الفروع", "All branches"));
    };
    let row: Option<(String, String, Option<String>)> =
        sqlx::query_as("SELECT code, name_ar, name_en FROM branches WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    let (code, name_ar, name_en) = row.ok_or_else(|| {
        tracing::error!(
            branch_id = id,
            "the branch of an exported report does not exist"
        );
        ApiError::Internal
    })?;
    let name = match lang {
        Lang::En => name_en.filter(|n| !n.trim().is_empty()).unwrap_or(name_ar),
        Lang::Ar => name_ar,
    };
    Ok(format!("{code} — {name}"))
}

/// The Arabic or the English text.
fn pick(lang: Lang, ar: &str, en: &str) -> String {
    match lang {
        Lang::Ar => ar,
        Lang::En => en,
    }
    .to_string()
}

fn column(header: String, kind: ColumnKind, weight: u16) -> Column {
    Column {
        header,
        kind,
        weight,
    }
}

fn row(cells: Vec<Cell>, style: RowStyle) -> Row {
    Row {
        cells,
        style,
        indent: 0,
    }
}

/// Trial balance: code, account name, debit, credit; one row per account and
/// a total row (a "no data" row first when no account has lines).
fn trial_balance_doc(value: &Value, lang: Lang, branch: String) -> Result<ReportDoc, ApiError> {
    let as_of = match opt_str(value, "as_of")? {
        Some(date) => date.to_string(),
        None => pick(lang, "كل التواريخ", "All dates"),
    };
    let status = if bool_field(value, "balanced")? {
        pick(lang, "متوازن", "Balanced")
    } else {
        pick(lang, "غير متوازن", "Not balanced")
    };

    let mut rows = Vec::new();
    for account in array_field(value, "rows")? {
        rows.push(row(
            vec![
                Cell::Code(str_field(account, "code")?.to_string()),
                Cell::Text(str_field(account, "name_ar")?.to_string()),
                Cell::Money(money_field(account, "debit")?),
                Cell::Money(money_field(account, "credit")?),
            ],
            RowStyle::Normal,
        ));
    }
    if rows.is_empty() {
        rows.push(row(
            vec![
                Cell::Empty,
                Cell::Text(pick(lang, "لا توجد بيانات", "No data")),
                Cell::Empty,
                Cell::Empty,
            ],
            RowStyle::Normal,
        ));
    }
    rows.push(row(
        vec![
            Cell::Empty,
            Cell::Text(pick(lang, "الإجمالي", "Total")),
            Cell::Money(money_field(value, "total_debit")?),
            Cell::Money(money_field(value, "total_credit")?),
        ],
        RowStyle::Total,
    ));

    Ok(ReportDoc {
        title: pick(lang, "ميزان المراجعة", "Trial Balance"),
        meta: vec![
            (pick(lang, "حتى تاريخ", "As of"), as_of),
            (pick(lang, "الفرع", "Branch"), branch),
            (pick(lang, "الحالة", "Status"), status),
        ],
        sections: vec![Section {
            heading: None,
            columns: vec![
                column(pick(lang, "الرمز", "Code"), ColumnKind::Code, 1),
                column(pick(lang, "اسم الحساب", "Account"), ColumnKind::Text, 4),
                column(pick(lang, "مدين", "Debit"), ColumnKind::Money, 2),
                column(pick(lang, "دائن", "Credit"), ColumnKind::Money, 2),
            ],
            rows,
        }],
    })
}

/// Account statement: an opening row, one row per line with its running
/// balance, then the totals and the closing balance.
fn statement_doc(value: &Value, lang: Lang, branch: String) -> Result<ReportDoc, ApiError> {
    let account = field(value, "account")?;
    let account_label = format!(
        "{} — {}",
        str_field(account, "code")?,
        str_field(account, "name_ar")?
    );

    let mut rows = vec![row(
        vec![
            Cell::Empty,
            Cell::Empty,
            Cell::Text(pick(lang, "رصيد افتتاحي", "Opening balance")),
            Cell::Empty,
            Cell::Empty,
            Cell::Money(money_field(value, "opening_balance")?),
        ],
        RowStyle::Group,
    )];
    for line in array_field(value, "rows")? {
        rows.push(row(
            vec![
                Cell::Date(str_field(line, "date")?.to_string()),
                Cell::Code(i64_field(line, "entry_id")?.to_string()),
                Cell::Text(str_field(line, "memo")?.to_string()),
                Cell::Money(money_field(line, "debit")?),
                Cell::Money(money_field(line, "credit")?),
                Cell::Money(money_field(line, "running_balance")?),
            ],
            RowStyle::Normal,
        ));
    }
    rows.push(row(
        vec![
            Cell::Empty,
            Cell::Empty,
            Cell::Text(pick(
                lang,
                "الإجمالي والرصيد الختامي",
                "Totals and closing balance",
            )),
            Cell::Money(money_field(value, "total_debit")?),
            Cell::Money(money_field(value, "total_credit")?),
            Cell::Money(money_field(value, "closing_balance")?),
        ],
        RowStyle::Total,
    ));

    Ok(ReportDoc {
        title: pick(lang, "كشف حساب", "Account Statement"),
        meta: vec![
            (pick(lang, "الحساب", "Account"), account_label),
            (
                pick(lang, "من", "From"),
                str_field(value, "from")?.to_string(),
            ),
            (pick(lang, "إلى", "To"), str_field(value, "to")?.to_string()),
            (pick(lang, "الفرع", "Branch"), branch),
        ],
        sections: vec![Section {
            heading: None,
            columns: vec![
                column(pick(lang, "التاريخ", "Date"), ColumnKind::Date, 2),
                column(pick(lang, "القيد", "Entry"), ColumnKind::Code, 1),
                column(pick(lang, "البيان", "Memo"), ColumnKind::Text, 5),
                column(pick(lang, "مدين", "Debit"), ColumnKind::Money, 2),
                column(pick(lang, "دائن", "Credit"), ColumnKind::Money, 2),
                column(pick(lang, "الرصيد", "Balance"), ColumnKind::Money, 2),
            ],
            rows,
        }],
    })
}

// Strict readers of the report JSON. The JSON is built by the handlers a few
// lines earlier, so a missing or mistyped field is a server bug: it is logged
// and answered with a 500, never turned into an empty cell.

fn malformed(key: &str) -> ApiError {
    tracing::error!(
        field = key,
        "report JSON is missing a field or has the wrong type"
    );
    ApiError::Internal
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a Value, ApiError> {
    value.get(key).ok_or_else(|| malformed(key))
}

fn str_field<'a>(value: &'a Value, key: &str) -> Result<&'a str, ApiError> {
    field(value, key)?.as_str().ok_or_else(|| malformed(key))
}

fn i64_field(value: &Value, key: &str) -> Result<i64, ApiError> {
    field(value, key)?.as_i64().ok_or_else(|| malformed(key))
}

fn bool_field(value: &Value, key: &str) -> Result<bool, ApiError> {
    field(value, key)?.as_bool().ok_or_else(|| malformed(key))
}

fn array_field<'a>(value: &'a Value, key: &str) -> Result<&'a Vec<Value>, ApiError> {
    field(value, key)?.as_array().ok_or_else(|| malformed(key))
}

/// A field that must be present and is either `null` or a string.
fn opt_str<'a>(value: &'a Value, key: &str) -> Result<Option<&'a str>, ApiError> {
    match field(value, key)? {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s)),
        _ => Err(malformed(key)),
    }
}

/// A field that must be present and is either `null` or an integer.
fn opt_i64(value: &Value, key: &str) -> Result<Option<i64>, ApiError> {
    match field(value, key)? {
        Value::Null => Ok(None),
        other => other.as_i64().map(Some).ok_or_else(|| malformed(key)),
    }
}

/// A JSON money string (`"1234.50"`) in halalas.
fn money_field(value: &Value, key: &str) -> Result<i64, ApiError> {
    Money::parse(str_field(value, key)?)
        .map(Money::halalas)
        .map_err(|_| malformed(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_parameters_default_to_json_in_arabic() {
        assert_eq!(
            parse_export(None, None).unwrap(),
            ExportRequest {
                format: Format::Json,
                lang: Lang::Ar
            }
        );
        let pdf = parse_export(Some("pdf"), Some("en")).unwrap();
        assert_eq!((pdf.format, pdf.lang), (Format::Pdf, Lang::En));
        let xlsx = parse_export(Some("xlsx"), Some("ar")).unwrap();
        assert_eq!((xlsx.format, xlsx.lang), (Format::Xlsx, Lang::Ar));
        assert_eq!(
            parse_export(Some("json"), None).unwrap().format,
            Format::Json
        );
    }

    #[test]
    fn unknown_export_parameters_are_rejected() {
        for format in ["", "PDF", "docx", "pdf ", "csv"] {
            assert!(matches!(
                parse_export(Some(format), None),
                Err(ApiError::Unprocessable("invalid_format"))
            ));
        }
        for lang in ["", "EN", "fr", "ar-SA"] {
            assert!(matches!(
                parse_export(None, Some(lang)),
                Err(ApiError::Unprocessable("invalid_lang"))
            ));
        }
        // The format is checked first.
        assert!(matches!(
            parse_export(Some("x"), Some("y")),
            Err(ApiError::Unprocessable("invalid_format"))
        ));
    }

    #[test]
    fn slugs() {
        assert_eq!(Report::TrialBalance.slug(), "trial-balance");
        assert_eq!(Report::AccountStatement.slug(), "account-statement");
    }

    #[test]
    fn stem_keeps_only_safe_ascii() {
        assert_eq!(
            sanitize_stem("trial-balance-2026-03-31"),
            "trial-balance-2026-03-31"
        );
        assert_eq!(sanitize_stem("a_b-C9"), "a_b-C9");
        assert_eq!(sanitize_stem("ح 1\"x"), "__1_x");
        assert_eq!(sanitize_stem("a/b\\c.d;e\r\n"), "a_b_c_d_e__");
        assert_eq!(sanitize_stem("١٢"), "__");
    }

    fn trial_balance_json() -> Value {
        json!({
            "as_of": null,
            "branch_id": null,
            "rows": [
                { "account_id": 1, "code": "1100", "name_ar": "الصندوق", "debit": "10.50", "credit": "0.00" },
                { "account_id": 2, "code": "3100", "name_ar": "رأس المال", "debit": "0.00", "credit": "10.50" },
            ],
            "total_debit": "10.50",
            "total_credit": "10.50",
            "balanced": true,
        })
    }

    #[test]
    fn trial_balance_document_has_rows_and_total() {
        let doc = trial_balance_doc(&trial_balance_json(), Lang::En, "All".into()).unwrap();
        assert_eq!(doc.title, "Trial Balance");
        assert_eq!(doc.meta[0], ("As of".into(), "All dates".into()));
        assert_eq!(doc.meta[2], ("Status".into(), "Balanced".into()));
        let rows = &doc.sections[0].rows;
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].cells[2], Cell::Money(1050));
        assert_eq!(rows[2].style, RowStyle::Total);
        assert_eq!(rows[2].cells[3], Cell::Money(1050));
        assert!(doc.check().is_ok());
    }

    #[test]
    fn missing_or_mistyped_fields_are_internal_errors() {
        let mut no_credit = trial_balance_json();
        no_credit["rows"][0]
            .as_object_mut()
            .unwrap()
            .remove("credit");
        let mut numeric_money = trial_balance_json();
        numeric_money["total_debit"] = json!(10.5);
        let mut no_as_of = trial_balance_json();
        no_as_of.as_object_mut().unwrap().remove("as_of");
        let mut bad_balanced = trial_balance_json();
        bad_balanced["balanced"] = json!("yes");
        for value in [no_credit, numeric_money, no_as_of, bad_balanced] {
            assert!(matches!(
                trial_balance_doc(&value, Lang::Ar, String::new()),
                Err(ApiError::Internal)
            ));
        }
        assert!(matches!(
            Report::AccountStatement.filters(&json!({ "from": "2026-01-01" })),
            Err(ApiError::Internal)
        ));
    }

    #[test]
    fn statement_rows_reject_a_non_integer_entry_id() {
        let value = json!({
            "account": { "id": 1, "code": "1100", "name_ar": "الصندوق", "kind": "asset", "normal_side": "debit" },
            "from": "2026-01-01",
            "to": "2026-01-31",
            "branch_id": null,
            "opening_balance": "0.00",
            "rows": [{ "entry_id": "7", "date": "2026-01-05", "memo": "x", "debit": "1.00", "credit": "0.00", "running_balance": "1.00" }],
            "total_debit": "1.00",
            "total_credit": "0.00",
            "closing_balance": "1.00",
        });
        assert!(matches!(
            statement_doc(&value, Lang::Ar, String::new()),
            Err(ApiError::Internal)
        ));
        let mut ok = value.clone();
        ok["rows"][0]["entry_id"] = json!(7);
        let doc = statement_doc(&ok, Lang::Ar, String::new()).unwrap();
        assert_eq!(doc.meta[0].1, "1100 — الصندوق");
        assert_eq!(doc.sections[0].rows.len(), 3);
        assert!(doc.check().is_ok());
    }
}
