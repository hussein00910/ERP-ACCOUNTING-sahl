//! Per-report converters: each turns the JSON a report handler built into a
//! [`ReportDoc`], plus the strict readers they share. The JSON is built by
//! the handlers a few lines earlier, so a missing or mistyped field is a
//! server bug: it is logged and answered with a 500, never turned into an
//! empty cell.

use erp_core::Money;
use erp_export::{Cell, Column, ColumnKind, Lang, ReportDoc, Row, RowStyle, Section};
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

/// Account statement: an opening row, one row per line with its running
/// balance, then the totals and the closing balance.
pub(super) fn statement_doc(
    value: &Value,
    lang: Lang,
    branch: String,
) -> Result<ReportDoc, ApiError> {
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
}
