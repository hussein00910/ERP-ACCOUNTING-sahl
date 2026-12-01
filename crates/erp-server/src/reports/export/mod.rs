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
//! audited as `report.export` before it is returned. A PDF with more text
//! than [`erp_export::MAX_PDF_TEXT_CHARS`] is refused before layout as
//! `too_many_rows`. JSON requests and failed requests write no audit row.

use axum::{
    Json,
    http::header,
    response::{IntoResponse, Response},
};
use erp_export::{ExportError, Lang, ReportDoc};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::Semaphore;

use crate::{
    audit::audit_committed,
    auth::{AuthUser, run_limited},
    error::ApiError,
    state::AppState,
};

mod docs;

use docs::{
    balance_sheet_doc, field, income_statement_doc, ledger_doc, opt_i64, opt_str, pick,
    statement_doc, str_field, trial_balance_doc,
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
    GeneralLedger,
    IncomeStatement,
    BalanceSheet,
}

impl Report {
    /// Name of the report in audit rows and file names.
    pub(super) fn slug(self) -> &'static str {
        match self {
            Self::TrialBalance => "trial-balance",
            Self::AccountStatement => "account-statement",
            Self::GeneralLedger => "general-ledger",
            Self::IncomeStatement => "income-statement",
            Self::BalanceSheet => "balance-sheet",
        }
    }

    /// The document of the report, built from its JSON.
    fn document(self, value: &Value, lang: Lang, branch: String) -> Result<ReportDoc, ApiError> {
        match self {
            Self::TrialBalance => trial_balance_doc(value, lang, branch),
            Self::AccountStatement => statement_doc(value, lang, branch),
            Self::GeneralLedger => ledger_doc(value, lang, branch),
            Self::IncomeStatement => income_statement_doc(value, lang, branch),
            Self::BalanceSheet => balance_sheet_doc(value, lang, branch),
        }
    }

    /// The parameters the report echoes in its JSON, as recorded in the audit
    /// row (an absent optional parameter is `null`).
    fn filters(self, value: &Value) -> Result<Value, ApiError> {
        Ok(match self {
            Self::TrialBalance | Self::BalanceSheet => json!({
                "as_of": opt_str(value, "as_of")?,
                "branch_id": opt_i64(value, "branch_id")?,
            }),
            Self::AccountStatement => json!({
                "account": str_field(field(value, "account")?, "code")?,
                "from": str_field(value, "from")?,
                "to": str_field(value, "to")?,
                "branch_id": opt_i64(value, "branch_id")?,
            }),
            Self::GeneralLedger => json!({
                "from": str_field(value, "from")?,
                "to": str_field(value, "to")?,
                "branch_id": opt_i64(value, "branch_id")?,
                "account_from": opt_str(value, "account_from")?,
                "account_to": opt_str(value, "account_to")?,
            }),
            Self::IncomeStatement => json!({
                "from": str_field(value, "from")?,
                "to": str_field(value, "to")?,
                "branch_id": opt_i64(value, "branch_id")?,
            }),
        })
    }

    /// The file name without extension, before [`sanitize_stem`]: the slug
    /// and the report's dates (`as_of`, or `all` when it is absent, for the
    /// reports as of a date; `<from>_<to>` for the reports over a window).
    /// The statement also names its account. Read with the same strict
    /// readers as the converters.
    fn file_stem(self, value: &Value) -> Result<String, ApiError> {
        let slug = self.slug();
        let window = || -> Result<String, ApiError> {
            Ok(format!(
                "{}_{}",
                str_field(value, "from")?,
                str_field(value, "to")?
            ))
        };
        Ok(match self {
            Self::AccountStatement => format!(
                "{slug}-{}-{}",
                str_field(field(value, "account")?, "code")?,
                window()?,
            ),
            Self::TrialBalance | Self::BalanceSheet => {
                format!("{slug}-{}", opt_str(value, "as_of")?.unwrap_or("all"))
            }
            Self::GeneralLedger | Self::IncomeStatement => format!("{slug}-{}", window()?),
        })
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
        .map_err(|err| render_failure(&err, report))?;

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

/// The answer to a failed render: a report with more text than a PDF may
/// lay out is the client's `too_many_rows` (narrow the dates or the
/// accounts), anything else a logged 500.
fn render_failure(err: &ExportError, report: Report) -> ApiError {
    match err {
        ExportError::TooLarge(_) => ApiError::Unprocessable("too_many_rows"),
        ExportError::Invalid(_) | ExportError::Render(_) => {
            tracing::error!(error = %err, report = report.slug(), "report rendering failed");
            ApiError::Internal
        }
    }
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
    // Read after the report's snapshot transaction has ended: a branch is
    // never deleted (it is only deactivated, and reports ignore `is_active`),
    // so the branch the report was built for is still here. A missing row
    // would be a server bug, answered with a 500.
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

#[cfg(test)]
mod tests {
    use serde_json::json;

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
        assert_eq!(Report::GeneralLedger.slug(), "general-ledger");
        assert_eq!(Report::IncomeStatement.slug(), "income-statement");
        assert_eq!(Report::BalanceSheet.slug(), "balance-sheet");
    }

    #[test]
    fn a_document_too_large_to_render_is_too_many_rows() {
        assert!(matches!(
            render_failure(&ExportError::TooLarge("x".into()), Report::GeneralLedger),
            ApiError::Unprocessable("too_many_rows")
        ));
        for err in [
            ExportError::Invalid("x".into()),
            ExportError::Render("x".into()),
        ] {
            assert!(matches!(
                render_failure(&err, Report::TrialBalance),
                ApiError::Internal
            ));
        }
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

    #[test]
    fn filters_need_their_json_fields() {
        assert!(matches!(
            Report::AccountStatement.filters(&json!({ "from": "2026-01-01" })),
            Err(ApiError::Internal)
        ));
    }

    #[test]
    fn filters_echo_the_report_parameters() {
        let ledger = json!({
            "from": "2026-01-01", "to": "2026-03-31", "branch_id": 2,
            "account_from": "1100", "account_to": null, "accounts": [],
        });
        assert_eq!(
            Report::GeneralLedger.filters(&ledger).unwrap(),
            json!({
                "from": "2026-01-01", "to": "2026-03-31", "branch_id": 2,
                "account_from": "1100", "account_to": null,
            })
        );
        let income = json!({ "from": "2026-01-01", "to": "2026-03-31", "branch_id": null });
        assert_eq!(
            Report::IncomeStatement.filters(&income).unwrap(),
            json!({ "from": "2026-01-01", "to": "2026-03-31", "branch_id": null })
        );
        let sheet = json!({ "as_of": null, "branch_id": 1 });
        assert_eq!(
            Report::BalanceSheet.filters(&sheet).unwrap(),
            json!({ "as_of": null, "branch_id": 1 })
        );
        // A key the report echoes must be there.
        assert!(matches!(
            Report::GeneralLedger.filters(&income),
            Err(ApiError::Internal)
        ));
        assert!(matches!(
            Report::IncomeStatement.filters(&json!({ "from": "2026-01-01" })),
            Err(ApiError::Internal)
        ));
    }

    #[test]
    fn file_stems_follow_the_report_date() {
        let stem = |report: Report, value: Value| report.file_stem(&value).unwrap();
        assert_eq!(
            stem(Report::TrialBalance, json!({ "as_of": null })),
            "trial-balance-all"
        );
        assert_eq!(
            stem(Report::TrialBalance, json!({ "as_of": "2026-03-31" })),
            "trial-balance-2026-03-31"
        );
        assert_eq!(
            stem(Report::BalanceSheet, json!({ "as_of": null })),
            "balance-sheet-all"
        );
        assert_eq!(
            stem(Report::BalanceSheet, json!({ "as_of": "2026-03-31" })),
            "balance-sheet-2026-03-31"
        );
        assert_eq!(
            stem(
                Report::IncomeStatement,
                json!({ "from": "2026-01-01", "to": "2026-03-31" })
            ),
            "income-statement-2026-01-01_2026-03-31"
        );
        assert_eq!(
            stem(
                Report::GeneralLedger,
                json!({ "from": "2026-01-01", "to": "2026-03-31" })
            ),
            "general-ledger-2026-01-01_2026-03-31"
        );
        assert_eq!(
            stem(
                Report::AccountStatement,
                json!({ "account": { "code": "1100" }, "from": "2026-01-01", "to": "2026-03-31" })
            ),
            "account-statement-1100-2026-01-01_2026-03-31"
        );
    }

    #[test]
    fn file_stem_reads_its_date_strictly() {
        // A missing key or the wrong type is a server bug, not a default.
        for (report, value) in [
            (Report::TrialBalance, json!({})),
            (Report::TrialBalance, json!({ "as_of": 20260331 })),
            (Report::BalanceSheet, json!({ "to": "2026-03-31" })),
            (Report::BalanceSheet, json!({ "as_of": true })),
            (Report::IncomeStatement, json!({ "as_of": "2026-03-31" })),
            (
                Report::IncomeStatement,
                json!({ "from": "2026-01-01", "to": null }),
            ),
            (Report::IncomeStatement, json!({ "to": "2026-03-31" })),
            (Report::GeneralLedger, json!({})),
            (Report::GeneralLedger, json!({ "to": "2026-03-31" })),
            (
                Report::GeneralLedger,
                json!({ "from": 20260101, "to": "2026-03-31" }),
            ),
            (
                Report::AccountStatement,
                json!({ "from": "2026-01-01", "to": "2026-03-31" }),
            ),
        ] {
            assert!(
                matches!(report.file_stem(&value), Err(ApiError::Internal)),
                "{report:?} {value}"
            );
        }
    }
}
