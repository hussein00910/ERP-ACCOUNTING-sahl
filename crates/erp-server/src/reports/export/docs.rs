//! Per-report converters: each turns the JSON a report handler built into a
//! [`ReportDoc`], plus the strict readers they share. The JSON is built by
//! the handlers a few lines earlier, so a missing or mistyped field is a
//! server bug: it is logged and answered with a 500, never turned into an
//! empty cell.

use erp_core::Money;
use erp_export::{Cell, Column, ColumnKind, Lang, MAX_INDENT, ReportDoc, Row, RowStyle, Section};
use serde_json::Value;

use crate::error::ApiError;

/// The Arabic or the English text.
pub(super) fn pick(lang: Lang, ar: &str, en: &str) -> String {
    match lang {
        Lang::Ar => ar,
        Lang::En => en,
    }
    .to_string()
}

pub(super) fn column(header: String, kind: ColumnKind, weight: u16) -> Column {
    Column {
        header,
        kind,
        weight,
    }
}

pub(super) fn row(cells: Vec<Cell>, style: RowStyle) -> Row {
    Row {
        cells,
        style,
        indent: 0,
    }
}

/// Trial balance: code, account name, debit, credit; one row per account and
/// a total row (a "no data" row first when no account has lines).
pub(super) fn trial_balance_doc(
    value: &Value,
    lang: Lang,
    branch: String,
) -> Result<ReportDoc, ApiError> {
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

/// The table of one account's statement: an opening row, one row per line
/// with its running balance, then the totals and the closing balance. `value`
/// holds `opening_balance`, `rows`, `total_debit`, `total_credit` and
/// `closing_balance` (an account statement, or one entry of the ledger).
fn statement_section(
    value: &Value,
    lang: Lang,
    heading: Option<String>,
) -> Result<Section, ApiError> {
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
    Ok(Section {
        heading,
        columns: statement_columns(lang),
        rows,
    })
}

fn statement_columns(lang: Lang) -> Vec<Column> {
    vec![
        column(pick(lang, "التاريخ", "Date"), ColumnKind::Date, 2),
        column(pick(lang, "القيد", "Entry"), ColumnKind::Code, 1),
        column(pick(lang, "البيان", "Memo"), ColumnKind::Text, 5),
        column(pick(lang, "مدين", "Debit"), ColumnKind::Money, 2),
        column(pick(lang, "دائن", "Credit"), ColumnKind::Money, 2),
        column(pick(lang, "الرصيد", "Balance"), ColumnKind::Money, 2),
    ]
}

/// `"{code} — {name}"` of the `account` object of a statement.
fn account_label(value: &Value) -> Result<String, ApiError> {
    let account = field(value, "account")?;
    Ok(format!(
        "{} — {}",
        str_field(account, "code")?,
        str_field(account, "name_ar")?
    ))
}

/// Account statement: one table, without a heading.
pub(super) fn statement_doc(
    value: &Value,
    lang: Lang,
    branch: String,
) -> Result<ReportDoc, ApiError> {
    Ok(ReportDoc {
        title: pick(lang, "كشف حساب", "Account Statement"),
        meta: vec![
            (pick(lang, "الحساب", "Account"), account_label(value)?),
            (
                pick(lang, "من", "From"),
                str_field(value, "from")?.to_string(),
            ),
            (pick(lang, "إلى", "To"), str_field(value, "to")?.to_string()),
            (pick(lang, "الفرع", "Branch"), branch),
        ],
        sections: vec![statement_section(value, lang, None)?],
    })
}

/// General ledger: the statement table of every account under a
/// `code — name` heading, or one headless table with a "no data" row when no
/// account has anything in the window. The account bounds are listed only
/// when given.
pub(super) fn ledger_doc(value: &Value, lang: Lang, branch: String) -> Result<ReportDoc, ApiError> {
    let mut meta = vec![
        (
            pick(lang, "من", "From"),
            str_field(value, "from")?.to_string(),
        ),
        (pick(lang, "إلى", "To"), str_field(value, "to")?.to_string()),
        (pick(lang, "الفرع", "Branch"), branch),
    ];
    if let Some(low) = opt_str(value, "account_from")? {
        meta.push((pick(lang, "من حساب", "From account"), low.to_string()));
    }
    if let Some(high) = opt_str(value, "account_to")? {
        meta.push((pick(lang, "إلى حساب", "To account"), high.to_string()));
    }

    let mut sections = Vec::new();
    for entry in array_field(value, "accounts")? {
        sections.push(statement_section(entry, lang, Some(account_label(entry)?))?);
    }
    if sections.is_empty() {
        sections.push(Section {
            heading: None,
            columns: statement_columns(lang),
            rows: vec![row(
                vec![
                    Cell::Empty,
                    Cell::Empty,
                    Cell::Text(pick(lang, "لا توجد بيانات", "No data")),
                    Cell::Empty,
                    Cell::Empty,
                    Cell::Empty,
                ],
                RowStyle::Normal,
            )],
        });
    }

    Ok(ReportDoc {
        title: pick(lang, "الأستاذ العام", "General Ledger"),
        meta,
        sections,
    })
}

fn amount_columns(lang: Lang) -> Vec<Column> {
    vec![
        column(pick(lang, "الرمز", "Code"), ColumnKind::Code, 1),
        column(pick(lang, "اسم الحساب", "Account"), ColumnKind::Text, 5),
        column(pick(lang, "المبلغ", "Amount"), ColumnKind::Money, 2),
    ]
}

/// A table of the chart hierarchy: `section` is the report's
/// `{ "rows": [{code, name_ar, depth, postable, amount}], "total" }`. Group
/// accounts are bold, every row is indented by its depth (at most
/// [`MAX_INDENT`]: a chart can nest deeper than a page can show) and a total
/// row closes the table.
fn hierarchy_section(
    section: &Value,
    lang: Lang,
    heading: String,
    total_label: String,
) -> Result<Section, ApiError> {
    let mut rows = Vec::new();
    for account in array_field(section, "rows")? {
        let depth = i64_field(account, "depth")?;
        let indent =
            u8::try_from(depth.min(i64::from(MAX_INDENT))).map_err(|_| malformed("depth"))?;
        let style = if bool_field(account, "postable")? {
            RowStyle::Normal
        } else {
            RowStyle::Group
        };
        rows.push(Row {
            cells: vec![
                Cell::Code(str_field(account, "code")?.to_string()),
                Cell::Text(str_field(account, "name_ar")?.to_string()),
                Cell::Money(money_field(account, "amount")?),
            ],
            style,
            indent,
        });
    }
    rows.push(total_row(total_label, money_field(section, "total")?));
    Ok(Section {
        heading: Some(heading),
        columns: amount_columns(lang),
        rows,
    })
}

/// A bold row with a label and one amount, under the columns of
/// [`amount_columns`].
fn total_row(label: String, amount: i64) -> Row {
    row(
        vec![Cell::Empty, Cell::Text(label), Cell::Money(amount)],
        RowStyle::Total,
    )
}

/// A table of total rows only (`(label, amount)` each).
fn totals_section(lang: Lang, heading: String, totals: Vec<(String, i64)>) -> Section {
    Section {
        heading: Some(heading),
        columns: amount_columns(lang),
        rows: totals
            .into_iter()
            .map(|(label, amount)| total_row(label, amount))
            .collect(),
    }
}

/// Income statement: the revenue and expense hierarchies with their totals,
/// then the net income.
pub(super) fn income_statement_doc(
    value: &Value,
    lang: Lang,
    branch: String,
) -> Result<ReportDoc, ApiError> {
    Ok(ReportDoc {
        title: pick(lang, "قائمة الدخل", "Income Statement"),
        meta: vec![
            (
                pick(lang, "من", "From"),
                str_field(value, "from")?.to_string(),
            ),
            (pick(lang, "إلى", "To"), str_field(value, "to")?.to_string()),
            (pick(lang, "الفرع", "Branch"), branch),
        ],
        sections: vec![
            hierarchy_section(
                field(value, "revenue")?,
                lang,
                pick(lang, "الإيرادات", "Revenue"),
                pick(lang, "إجمالي الإيرادات", "Total revenue"),
            )?,
            hierarchy_section(
                field(value, "expenses")?,
                lang,
                pick(lang, "المصروفات", "Expenses"),
                pick(lang, "إجمالي المصروفات", "Total expenses"),
            )?,
            totals_section(
                lang,
                pick(lang, "النتيجة", "Result"),
                vec![(
                    pick(lang, "صافي الدخل", "Net income"),
                    money_field(value, "net_income")?,
                )],
            ),
        ],
    })
}

/// Balance sheet: assets, liabilities and equity with their totals, then the
/// cumulative net income and the total liabilities and equity.
pub(super) fn balance_sheet_doc(
    value: &Value,
    lang: Lang,
    branch: String,
) -> Result<ReportDoc, ApiError> {
    let as_of = match opt_str(value, "as_of")? {
        Some(date) => date.to_string(),
        None => pick(lang, "كل التواريخ", "All dates"),
    };
    let status = if bool_field(value, "balanced")? {
        pick(lang, "متوازنة", "Balanced")
    } else {
        pick(lang, "غير متوازنة", "Not balanced")
    };

    Ok(ReportDoc {
        title: pick(lang, "الميزانية العمومية", "Balance Sheet"),
        meta: vec![
            (pick(lang, "كما في", "As of"), as_of),
            (pick(lang, "الفرع", "Branch"), branch),
            (pick(lang, "الحالة", "Status"), status),
        ],
        sections: vec![
            hierarchy_section(
                field(value, "assets")?,
                lang,
                pick(lang, "الأصول", "Assets"),
                pick(lang, "إجمالي الأصول", "Total assets"),
            )?,
            hierarchy_section(
                field(value, "liabilities")?,
                lang,
                pick(lang, "الخصوم", "Liabilities"),
                pick(lang, "إجمالي الخصوم", "Total liabilities"),
            )?,
            hierarchy_section(
                field(value, "equity")?,
                lang,
                pick(lang, "حقوق الملكية", "Equity"),
                pick(lang, "إجمالي حقوق الملكية", "Total equity"),
            )?,
            totals_section(
                lang,
                pick(lang, "الإجمالي", "Totals"),
                vec![
                    (
                        pick(lang, "صافي الدخل التراكمي", "Cumulative net income"),
                        money_field(value, "net_income")?,
                    ),
                    (
                        pick(
                            lang,
                            "إجمالي الخصوم وحقوق الملكية",
                            "Total liabilities and equity",
                        ),
                        money_field(value, "total_liabilities_and_equity")?,
                    ),
                ],
            ),
        ],
    })
}

// Strict readers of the report JSON. The JSON is built by the handlers a few
// lines earlier, so a missing or mistyped field is a server bug: it is logged
// and answered with a 500, never turned into an empty cell.

pub(super) fn malformed(key: &str) -> ApiError {
    tracing::error!(
        field = key,
        "report JSON is missing a field or has the wrong type"
    );
    ApiError::Internal
}

pub(super) fn field<'a>(value: &'a Value, key: &str) -> Result<&'a Value, ApiError> {
    value.get(key).ok_or_else(|| malformed(key))
}

pub(super) fn str_field<'a>(value: &'a Value, key: &str) -> Result<&'a str, ApiError> {
    field(value, key)?.as_str().ok_or_else(|| malformed(key))
}

pub(super) fn i64_field(value: &Value, key: &str) -> Result<i64, ApiError> {
    field(value, key)?.as_i64().ok_or_else(|| malformed(key))
}

pub(super) fn bool_field(value: &Value, key: &str) -> Result<bool, ApiError> {
    field(value, key)?.as_bool().ok_or_else(|| malformed(key))
}

pub(super) fn array_field<'a>(value: &'a Value, key: &str) -> Result<&'a Vec<Value>, ApiError> {
    field(value, key)?.as_array().ok_or_else(|| malformed(key))
}

/// A field that must be present and is either `null` or a string.
pub(super) fn opt_str<'a>(value: &'a Value, key: &str) -> Result<Option<&'a str>, ApiError> {
    match field(value, key)? {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s)),
        _ => Err(malformed(key)),
    }
}

/// A field that must be present and is either `null` or an integer.
pub(super) fn opt_i64(value: &Value, key: &str) -> Result<Option<i64>, ApiError> {
    match field(value, key)? {
        Value::Null => Ok(None),
        other => other.as_i64().map(Some).ok_or_else(|| malformed(key)),
    }
}

/// A JSON money string (`"1234.50"`) in halalas.
pub(super) fn money_field(value: &Value, key: &str) -> Result<i64, ApiError> {
    Money::parse(str_field(value, key)?)
        .map(Money::halalas)
        .map_err(|_| malformed(key))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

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

    fn hierarchy_rows() -> Value {
        json!({
            "rows": [
                { "code": "4000", "name_ar": "الإيرادات", "depth": 0, "postable": false, "amount": "1000.00" },
                { "code": "4100", "name_ar": "المبيعات", "depth": 1, "postable": true, "amount": "1000.00" },
            ],
            "total": "1000.00",
        })
    }

    fn income_statement_json() -> Value {
        json!({
            "from": "2026-01-01",
            "to": "2026-03-31",
            "branch_id": null,
            "revenue": hierarchy_rows(),
            "expenses": {
                "rows": [
                    { "code": "5100", "name_ar": "الإيجار", "depth": 0, "postable": true, "amount": "300.00" },
                ],
                "total": "300.00",
            },
            "net_income": "700.00",
        })
    }

    #[test]
    fn income_statement_document_has_sections_totals_and_net_income() {
        let doc = income_statement_doc(&income_statement_json(), Lang::En, "All".into()).unwrap();
        assert_eq!(doc.title, "Income Statement");
        assert_eq!(doc.meta[0], ("From".into(), "2026-01-01".into()));
        assert_eq!(doc.meta[1], ("To".into(), "2026-03-31".into()));
        assert_eq!(doc.meta[2], ("Branch".into(), "All".into()));
        let headings: Vec<_> = doc
            .sections
            .iter()
            .map(|s| s.heading.clone().unwrap())
            .collect();
        assert_eq!(headings, ["Revenue", "Expenses", "Result"]);

        let revenue = &doc.sections[0];
        let widths: Vec<_> = revenue.columns.iter().map(|c| c.weight).collect();
        assert_eq!(widths, [1, 5, 2]);
        assert_eq!(revenue.columns[2].header, "Amount");
        // The group account is bold and at depth 0, its child indented.
        assert_eq!(revenue.rows[0].style, RowStyle::Group);
        assert_eq!(revenue.rows[0].indent, 0);
        assert_eq!(revenue.rows[1].style, RowStyle::Normal);
        assert_eq!(revenue.rows[1].indent, 1);
        assert_eq!(revenue.rows[1].cells[2], Cell::Money(100_000));
        let total = &revenue.rows[2];
        assert_eq!(total.style, RowStyle::Total);
        assert_eq!(total.cells[1], Cell::Text("Total revenue".into()));
        assert_eq!(total.cells[2], Cell::Money(100_000));
        assert_eq!(
            doc.sections[1].rows[1].cells[1],
            Cell::Text("Total expenses".into())
        );

        let result = &doc.sections[2];
        assert_eq!(result.rows.len(), 1);
        assert_eq!(result.rows[0].style, RowStyle::Total);
        assert_eq!(result.rows[0].cells[1], Cell::Text("Net income".into()));
        assert_eq!(result.rows[0].cells[2], Cell::Money(70_000));
        assert!(doc.check().is_ok());

        let ar = income_statement_doc(&income_statement_json(), Lang::Ar, "x".into()).unwrap();
        assert_eq!(ar.title, "قائمة الدخل");
        assert_eq!(
            ar.sections[2].rows[0].cells[1],
            Cell::Text("صافي الدخل".into())
        );
    }

    #[test]
    fn deep_charts_are_clamped_to_the_largest_indent() {
        let mut value = income_statement_json();
        value["revenue"]["rows"][1]["depth"] = json!(40);
        let doc = income_statement_doc(&value, Lang::En, String::new()).unwrap();
        assert_eq!(doc.sections[0].rows[1].indent, MAX_INDENT);
        assert!(doc.check().is_ok());

        let mut negative = income_statement_json();
        negative["revenue"]["rows"][1]["depth"] = json!(-1);
        assert!(matches!(
            income_statement_doc(&negative, Lang::En, String::new()),
            Err(ApiError::Internal)
        ));
    }

    #[test]
    fn income_statement_rejects_missing_or_mistyped_fields() {
        let mut no_net = income_statement_json();
        no_net.as_object_mut().unwrap().remove("net_income");
        let mut no_postable = income_statement_json();
        no_postable["revenue"]["rows"][0]
            .as_object_mut()
            .unwrap()
            .remove("postable");
        let mut numeric_total = income_statement_json();
        numeric_total["expenses"]["total"] = json!(300);
        let mut no_to = income_statement_json();
        no_to.as_object_mut().unwrap().remove("to");
        let mut bad_amount = income_statement_json();
        bad_amount["revenue"]["rows"][0]["amount"] = json!("1e3");
        for value in [no_net, no_postable, numeric_total, no_to, bad_amount] {
            assert!(matches!(
                income_statement_doc(&value, Lang::Ar, String::new()),
                Err(ApiError::Internal)
            ));
        }
    }

    fn balance_sheet_json() -> Value {
        json!({
            "as_of": "2026-03-31",
            "branch_id": null,
            "assets": hierarchy_rows(),
            "liabilities": { "rows": [], "total": "0.00" },
            "equity": { "rows": [], "total": "0.00" },
            "net_income": "700.00",
            "total_liabilities_and_equity": "1000.00",
            "balanced": true,
        })
    }

    #[test]
    fn balance_sheet_document_has_three_sections_and_the_totals() {
        let doc = balance_sheet_doc(&balance_sheet_json(), Lang::En, "All".into()).unwrap();
        assert_eq!(doc.title, "Balance Sheet");
        assert_eq!(doc.meta[0], ("As of".into(), "2026-03-31".into()));
        assert_eq!(doc.meta[1], ("Branch".into(), "All".into()));
        assert_eq!(doc.meta[2], ("Status".into(), "Balanced".into()));
        let headings: Vec<_> = doc
            .sections
            .iter()
            .map(|s| s.heading.clone().unwrap())
            .collect();
        assert_eq!(headings, ["Assets", "Liabilities", "Equity", "Totals"]);
        // An empty section is just its total row.
        assert_eq!(doc.sections[1].rows.len(), 1);
        assert_eq!(
            doc.sections[1].rows[0].cells[1],
            Cell::Text("Total liabilities".into())
        );
        let totals = &doc.sections[3];
        assert_eq!(totals.rows.len(), 2);
        assert!(totals.rows.iter().all(|r| r.style == RowStyle::Total));
        assert_eq!(
            totals.rows[0].cells[1],
            Cell::Text("Cumulative net income".into())
        );
        assert_eq!(totals.rows[0].cells[2], Cell::Money(70_000));
        assert_eq!(
            totals.rows[1].cells[1],
            Cell::Text("Total liabilities and equity".into())
        );
        assert_eq!(totals.rows[1].cells[2], Cell::Money(100_000));
        assert!(doc.check().is_ok());
    }

    #[test]
    fn balance_sheet_status_and_date_texts() {
        let mut value = balance_sheet_json();
        value["as_of"] = Value::Null;
        value["balanced"] = json!(false);
        let en = balance_sheet_doc(&value, Lang::En, String::new()).unwrap();
        assert_eq!(en.meta[0].1, "All dates");
        assert_eq!(en.meta[2].1, "Not balanced");
        let ar = balance_sheet_doc(&value, Lang::Ar, String::new()).unwrap();
        assert_eq!(ar.meta[0], ("كما في".into(), "كل التواريخ".into()));
        assert_eq!(ar.meta[2], ("الحالة".into(), "غير متوازنة".into()));
        value["balanced"] = json!(true);
        let ar = balance_sheet_doc(&value, Lang::Ar, String::new()).unwrap();
        assert_eq!(ar.meta[2].1, "متوازنة");

        let mut no_as_of = balance_sheet_json();
        no_as_of.as_object_mut().unwrap().remove("as_of");
        let mut no_total = balance_sheet_json();
        no_total
            .as_object_mut()
            .unwrap()
            .remove("total_liabilities_and_equity");
        let mut bad_balanced = balance_sheet_json();
        bad_balanced["balanced"] = Value::Null;
        for value in [no_as_of, no_total, bad_balanced] {
            assert!(matches!(
                balance_sheet_doc(&value, Lang::Ar, String::new()),
                Err(ApiError::Internal)
            ));
        }
    }

    fn ledger_account(code: &str, name: &str) -> Value {
        json!({
            "account": { "id": 1, "code": code, "name_ar": name, "kind": "asset", "normal_side": "debit" },
            "opening_balance": "5.00",
            "rows": [{ "entry_id": 7, "date": "2026-01-05", "memo": "x", "debit": "1.00", "credit": "0.00", "running_balance": "6.00" }],
            "total_debit": "1.00",
            "total_credit": "0.00",
            "closing_balance": "6.00",
        })
    }

    #[test]
    fn ledger_document_has_a_section_per_account() {
        let value = json!({
            "from": "2026-01-01",
            "to": "2026-01-31",
            "branch_id": null,
            "account_from": "1100",
            "account_to": null,
            "accounts": [ledger_account("1100", "الصندوق"), ledger_account("1200", "العملاء")],
        });
        let doc = ledger_doc(&value, Lang::En, "All".into()).unwrap();
        assert_eq!(doc.title, "General Ledger");
        // Only the bound that was given is listed.
        let labels: Vec<_> = doc.meta.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(labels, ["From", "To", "Branch", "From account"]);
        assert_eq!(doc.meta[3].1, "1100");
        assert_eq!(doc.sections.len(), 2);
        assert_eq!(doc.sections[0].heading.as_deref(), Some("1100 — الصندوق"));
        assert_eq!(doc.sections[1].heading.as_deref(), Some("1200 — العملاء"));
        // Opening, one line, totals: the statement layout.
        assert_eq!(doc.sections[0].rows.len(), 3);
        assert_eq!(doc.sections[0].rows[0].style, RowStyle::Group);
        assert_eq!(doc.sections[0].rows[0].cells[5], Cell::Money(500));
        assert_eq!(doc.sections[0].rows[2].style, RowStyle::Total);
        assert_eq!(doc.sections[0].rows[2].cells[5], Cell::Money(600));
        assert_eq!(doc.sections[0].columns.len(), 6);
        assert!(doc.check().is_ok());
    }

    #[test]
    fn ledger_without_accounts_has_one_no_data_section() {
        let value = json!({
            "from": "2026-01-01",
            "to": "2026-01-31",
            "branch_id": null,
            "account_from": "1100",
            "account_to": "1200",
            "accounts": [],
        });
        let doc = ledger_doc(&value, Lang::Ar, "x".into()).unwrap();
        let labels: Vec<_> = doc.meta.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(labels, ["من", "إلى", "الفرع", "من حساب", "إلى حساب"]);
        assert_eq!(doc.sections.len(), 1);
        assert_eq!(doc.sections[0].heading, None);
        assert_eq!(doc.sections[0].rows.len(), 1);
        assert_eq!(
            doc.sections[0].rows[0].cells[2],
            Cell::Text("لا توجد بيانات".into())
        );
        assert!(doc.check().is_ok());
    }

    #[test]
    fn ledger_rejects_missing_or_mistyped_fields() {
        let base = json!({
            "from": "2026-01-01",
            "to": "2026-01-31",
            "branch_id": null,
            "account_from": null,
            "account_to": null,
            "accounts": [ledger_account("1100", "الصندوق")],
        });
        assert!(ledger_doc(&base, Lang::Ar, String::new()).is_ok());
        let mut no_bound = base.clone();
        no_bound.as_object_mut().unwrap().remove("account_to");
        let mut bound_number = base.clone();
        bound_number["account_from"] = json!(1100);
        let mut no_accounts = base.clone();
        no_accounts.as_object_mut().unwrap().remove("accounts");
        let mut no_closing = base.clone();
        no_closing["accounts"][0]
            .as_object_mut()
            .unwrap()
            .remove("closing_balance");
        let mut no_account = base.clone();
        no_account["accounts"][0]
            .as_object_mut()
            .unwrap()
            .remove("account");
        for value in [no_bound, bound_number, no_accounts, no_closing, no_account] {
            assert!(matches!(
                ledger_doc(&value, Lang::Ar, String::new()),
                Err(ApiError::Internal)
            ));
        }
    }
}
