//! Neutral report document model and its validation.

use crate::error::ExportError;

/// Output language; decides text direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Ar,
    En,
}

impl Lang {
    /// Whether the language is written right to left.
    pub fn is_rtl(self) -> bool {
        matches!(self, Lang::Ar)
    }
}

/// Largest allowed row indent level (deeper rows must be clamped by the caller).
pub const MAX_INDENT: u8 = 8;

/// A whole report: title, metadata lines and tabular sections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportDoc {
    pub title: String,
    pub meta: Vec<(String, String)>,
    pub sections: Vec<Section>,
}

/// A titled table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub heading: Option<String>,
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
}

/// Column definition. `weight` is the relative width (must be > 0).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub header: String,
    pub kind: ColumnKind,
    pub weight: u16,
}

/// What a column holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnKind {
    Text,
    Code,
    Date,
    Money,
}

/// One table row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub cells: Vec<Cell>,
    pub style: RowStyle,
    pub indent: u8,
}

/// Visual role of a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowStyle {
    Normal,
    Group,
    Total,
}

/// One cell value. `Date` is `YYYY-MM-DD`, `Money` is halalas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cell {
    Empty,
    Text(String),
    Code(String),
    Date(String),
    Money(i64),
}

impl ReportDoc {
    /// Validate the document shape.
    ///
    /// Returns [`ExportError::Invalid`] naming the offending section, column,
    /// row or cell (all indices zero-based).
    pub fn check(&self) -> Result<(), ExportError> {
        for (si, section) in self.sections.iter().enumerate() {
            if section.columns.is_empty() {
                return Err(invalid(format!("section {si} has no columns")));
            }
            for (ci, column) in section.columns.iter().enumerate() {
                if column.weight == 0 {
                    return Err(invalid(format!("section {si} column {ci} has zero weight")));
                }
            }
            for (ri, row) in section.rows.iter().enumerate() {
                if row.cells.len() != section.columns.len() {
                    return Err(invalid(format!(
                        "section {si} row {ri} has {} cells but the section has {} columns",
                        row.cells.len(),
                        section.columns.len()
                    )));
                }
                if row.indent > MAX_INDENT {
                    return Err(invalid(format!(
                        "section {si} row {ri} indent {} exceeds {MAX_INDENT}",
                        row.indent
                    )));
                }
                for (ci, (cell, column)) in row.cells.iter().zip(&section.columns).enumerate() {
                    if !cell_fits(cell, column.kind) {
                        return Err(invalid(format!(
                            "section {si} row {ri} cell {ci} does not fit a {:?} column",
                            column.kind
                        )));
                    }
                    if let Cell::Date(date) = cell
                        && !is_valid_date(date)
                    {
                        return Err(invalid(format!(
                            "section {si} row {ri} cell {ci} is not a valid YYYY-MM-DD date"
                        )));
                    }
                }
            }
        }
        Ok(())
    }
}

fn invalid(msg: String) -> ExportError {
    ExportError::Invalid(msg)
}

/// `Empty` fits anywhere; every other cell only fits its own column kind
/// (`Text` and `Code` are interchangeable).
fn cell_fits(cell: &Cell, kind: ColumnKind) -> bool {
    matches!(
        (cell, kind),
        (Cell::Empty, _)
            | (
                Cell::Text(_) | Cell::Code(_),
                ColumnKind::Text | ColumnKind::Code
            )
            | (Cell::Date(_), ColumnKind::Date)
            | (Cell::Money(_), ColumnKind::Money)
    )
}

/// Strict `YYYY-MM-DD`: 4-2-2 ASCII digits, year 0001 or later, a real
/// Gregorian calendar day.
fn is_valid_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let digits = |range: std::ops::Range<usize>| -> Option<u32> {
        b[range].iter().try_fold(0u32, |acc, &c| {
            c.is_ascii_digit().then(|| acc * 10 + u32::from(c - b'0'))
        })
    };
    let (Some(year), Some(month), Some(day)) = (digits(0..4), digits(5..7), digits(8..10)) else {
        return false;
    };
    if year == 0 || !(1..=12).contains(&month) {
        return false;
    }
    (1..=days_in_month(year, month)).contains(&day)
}

fn is_leap_year(year: u32) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if is_leap_year(year) => 29,
        _ => 28,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(header: &str, kind: ColumnKind) -> Column {
        Column {
            header: header.into(),
            kind,
            weight: 1,
        }
    }

    fn row(cells: Vec<Cell>) -> Row {
        Row {
            cells,
            style: RowStyle::Normal,
            indent: 0,
        }
    }

    /// One section: Code, Text, Date, Money columns with one row.
    fn section_with(cells: Vec<Cell>) -> Section {
        Section {
            heading: Some("Entries".into()),
            columns: vec![
                col("Code", ColumnKind::Code),
                col("Name", ColumnKind::Text),
                col("Date", ColumnKind::Date),
                col("Amount", ColumnKind::Money),
            ],
            rows: vec![row(cells)],
        }
    }

    fn valid_cells() -> Vec<Cell> {
        vec![
            Cell::Code("1100".into()),
            Cell::Text("Cash".into()),
            Cell::Date("2026-11-30".into()),
            Cell::Money(12_345),
        ]
    }

    fn doc(sections: Vec<Section>) -> ReportDoc {
        ReportDoc {
            title: "Report".into(),
            meta: vec![("Period".into(), "2026".into())],
            sections,
        }
    }

    fn single(cells: Vec<Cell>) -> ReportDoc {
        doc(vec![section_with(cells)])
    }

    fn assert_invalid(d: &ReportDoc) -> String {
        match d.check() {
            Err(ExportError::Invalid(msg)) => msg,
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn lang_direction() {
        assert!(Lang::Ar.is_rtl());
        assert!(!Lang::En.is_rtl());
    }

    #[test]
    fn valid_two_section_doc_passes() {
        let second = Section {
            heading: None,
            columns: vec![
                col("Name", ColumnKind::Text),
                col("Total", ColumnKind::Money),
            ],
            rows: vec![
                Row {
                    cells: vec![Cell::Text("Assets".into()), Cell::Empty],
                    style: RowStyle::Group,
                    indent: 0,
                },
                Row {
                    cells: vec![Cell::Text("Cash".into()), Cell::Money(-5)],
                    style: RowStyle::Normal,
                    indent: 8,
                },
                Row {
                    cells: vec![Cell::Empty, Cell::Money(0)],
                    style: RowStyle::Total,
                    indent: 0,
                },
            ],
        };
        let d = doc(vec![section_with(valid_cells()), second]);
        assert_eq!(d.check(), Ok(()));
    }

    #[test]
    fn empty_doc_and_empty_rows_are_valid() {
        assert_eq!(doc(vec![]).check(), Ok(()));
        let mut s = section_with(valid_cells());
        s.rows.clear();
        assert_eq!(doc(vec![s]).check(), Ok(()));
    }

    #[test]
    fn rejects_cell_count_mismatch() {
        let mut cells = valid_cells();
        cells.pop();
        let msg = assert_invalid(&single(cells));
        assert!(msg.contains("section 0") && msg.contains("row 0"), "{msg}");
    }

    #[test]
    fn rejects_money_in_text_column() {
        let mut cells = valid_cells();
        cells[1] = Cell::Money(1);
        let msg = assert_invalid(&single(cells));
        assert!(msg.contains("cell 1"), "{msg}");
    }

    #[test]
    fn rejects_text_in_money_column() {
        let mut cells = valid_cells();
        cells[3] = Cell::Text("12.00".into());
        let msg = assert_invalid(&single(cells));
        assert!(msg.contains("cell 3"), "{msg}");
    }

    #[test]
    fn rejects_date_in_text_column_and_text_in_date_column() {
        let mut cells = valid_cells();
        cells[1] = Cell::Date("2026-01-01".into());
        assert_invalid(&single(cells));
        let mut cells = valid_cells();
        cells[2] = Cell::Text("2026-01-01".into());
        assert_invalid(&single(cells));
    }

    #[test]
    fn text_and_code_cells_fit_text_and_code_columns() {
        let mut cells = valid_cells();
        cells[0] = Cell::Text("1100".into());
        cells[1] = Cell::Code("X".into());
        assert_eq!(single(cells).check(), Ok(()));
    }

    #[test]
    fn empty_fits_any_column() {
        let cells = vec![Cell::Empty, Cell::Empty, Cell::Empty, Cell::Empty];
        assert_eq!(single(cells).check(), Ok(()));
    }

    fn with_date(s: &str) -> ReportDoc {
        let mut cells = valid_cells();
        cells[2] = Cell::Date(s.into());
        single(cells)
    }

    #[test]
    fn rejects_impossible_calendar_dates() {
        for bad in [
            "2026-02-30",
            "2026-13-01",
            "2026-00-10",
            "2026-04-31",
            "2026-01-00",
            "2025-02-29",
            "1900-02-29",
            "0000-01-01",
        ] {
            assert_invalid(&with_date(bad));
        }
    }

    #[test]
    fn rejects_malformed_date_strings() {
        for bad in [
            "2026-1-1",
            "26-01-01",
            "2026/01/01",
            "20260101",
            "2026-01-011",
            "",
            "abcd-ef-gh",
            "2026-0a-01",
            "+026-01-01",
            "٢٠٢٦-٠١-٠١",
        ] {
            assert_invalid(&with_date(bad));
        }
    }

    #[test]
    fn honours_leap_years() {
        assert_eq!(with_date("2024-02-29").check(), Ok(()));
        assert_eq!(with_date("2000-02-29").check(), Ok(()));
        assert_eq!(with_date("2026-12-31").check(), Ok(()));
        assert_eq!(with_date("2026-04-30").check(), Ok(()));
    }

    #[test]
    fn rejects_section_without_columns() {
        let s = Section {
            heading: None,
            columns: vec![],
            rows: vec![],
        };
        let msg = assert_invalid(&doc(vec![section_with(valid_cells()), s]));
        assert!(msg.contains("section 1"), "{msg}");
    }

    #[test]
    fn rejects_zero_weight_column() {
        let mut s = section_with(valid_cells());
        s.columns[2].weight = 0;
        let msg = assert_invalid(&doc(vec![s]));
        assert!(msg.contains("column 2"), "{msg}");
    }

    #[test]
    fn indent_limit_is_eight() {
        let mut s = section_with(valid_cells());
        s.rows[0].indent = 8;
        assert_eq!(doc(vec![s.clone()]).check(), Ok(()));
        s.rows[0].indent = 9;
        let msg = assert_invalid(&doc(vec![s]));
        assert!(msg.contains("indent"), "{msg}");
    }
}
