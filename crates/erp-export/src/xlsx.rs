//! XLSX renderer: one worksheet, Arabic (RTL) or English (LTR).
//!
//! Layout, top to bottom: title, one row per meta pair (label in column 0,
//! value in column 1), a blank row, then per section its heading, a header
//! row, the data rows and a blank row. Money stays exact: Excel keeps only 15
//! significant digits, so an amount of at most 15 digits of halalas
//! (`|halalas| <= 999_999_999_999_999`) is written as a real number of
//! riyals, anything larger as its exact text, right aligned.
//! `Code` and `Text` cells are always strings, never numbers or formulas.

use rust_xlsxwriter::{
    Color, DocProperties, ExcelDateTime, Format, FormatAlign, FormatBorder, Workbook, Worksheet,
    XlsxError,
};

use crate::doc::{Cell, ColumnKind, Lang, ReportDoc, RowStyle};
use crate::error::ExportError;
use crate::format::format_money;
use crate::text::sanitize;

/// Largest amount (in halalas) Excel stores exactly: it keeps 15 significant
/// digits, so 15 digits of halalas (every `f64` below 2^53 is exact too).
const MAX_EXCEL_EXACT_HALALAS: u64 = 999_999_999_999_999;
/// Excel's sheet name limit, in UTF-16 code units.
const MAX_SHEET_NAME_UNITS: usize = 31;
/// Sheet name used when the title leaves nothing usable.
const FALLBACK_SHEET_NAME: &str = "Report";
/// Column width bounds (in characters) before the padding is added.
const MIN_COL_CHARS: usize = 10;
const MAX_COL_CHARS: usize = 60;
const COL_PADDING: f64 = 2.0;
const TITLE_SIZE: f64 = 14.0;
/// Header fill, the same light gray the PDF uses (0.92).
const HEADER_FILL: u32 = 0x00EB_EBEB;
/// Excel `paperSize` of A4.
const PAPER_A4: u8 = 9;
/// Excel `readingOrder` value for right to left.
const READING_ORDER_RTL: u8 = 2;
/// Excel `readingOrder` value for left to right.
const READING_ORDER_LTR: u8 = 1;
const NUM_FORMAT_MONEY: &str = "#,##0.00";
const NUM_FORMAT_DATE: &str = "yyyy-mm-dd";

/// Render a report as an `.xlsx` workbook with a single worksheet.
///
/// # Errors
///
/// Returns [`ExportError::Invalid`] if the document fails
/// [`ReportDoc::check`], [`ExportError::Render`] if the workbook cannot be
/// written (for example more rows than Excel allows).
pub fn render_xlsx(doc: &ReportDoc, lang: Lang) -> Result<Vec<u8>, ExportError> {
    doc.check()?;
    build(doc, lang).map_err(|e| ExportError::Render(e.to_string()))
}

fn build(doc: &ReportDoc, lang: Lang) -> Result<Vec<u8>, XlsxError> {
    let styles = Styles { lang };
    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    sheet.set_name(sheet_name(&doc.title))?;
    sheet.set_right_to_left(lang.is_rtl());
    sheet.set_paper_size(PAPER_A4);
    sheet.set_print_fit_to_pages(1, 0);

    let mut next_row: u32 = 0;

    // Title.
    let title = sanitize(&doc.title);
    if !title.is_empty() {
        sheet.write_string_with_format(next_row, 0, title, &styles.title())?;
    }
    next_row += 1;

    // Meta lines.
    let plain = styles.base();
    for (label, value) in &doc.meta {
        write_text(sheet, next_row, 0, label, &plain)?;
        write_text(sheet, next_row, 1, value, &plain)?;
        next_row += 1;
    }
    next_row += 1;

    // Sections.
    for section in &doc.sections {
        if let Some(heading) = &section.heading {
            write_text(sheet, next_row, 0, heading, &styles.bold())?;
            next_row += 1;
        }

        let header = styles.header();
        for (ci, column) in section.columns.iter().enumerate() {
            write_text(sheet, next_row, col_index(ci)?, &column.header, &header)?;
        }
        next_row += 1;

        for row in &section.rows {
            let bold = row.style != RowStyle::Normal;
            for (ci, (cell, column)) in row.cells.iter().zip(&section.columns).enumerate() {
                let indent = if column.kind == ColumnKind::Text {
                    row.indent
                } else {
                    0
                };
                write_cell(sheet, next_row, col_index(ci)?, cell, &styles, bold, indent)?;
            }
            next_row += 1;
        }
        next_row += 1;
    }

    for (ci, width) in column_widths(doc).into_iter().enumerate() {
        sheet.set_column_width(col_index(ci)?, width)?;
    }

    let title = sanitize(&doc.title);
    if !title.is_empty() {
        workbook.set_properties(&DocProperties::new().set_title(title));
    }
    workbook.save_to_buffer()
}

fn col_index(ci: usize) -> Result<u16, XlsxError> {
    u16::try_from(ci).map_err(|_| XlsxError::RowColumnLimitError)
}

/// Write a sanitized string; text that sanitizes to nothing leaves the cell
/// empty.
fn write_text(
    sheet: &mut Worksheet,
    row: u32,
    col: u16,
    text: &str,
    format: &Format,
) -> Result<(), XlsxError> {
    let text = sanitize(text);
    if !text.is_empty() {
        sheet.write_string_with_format(row, col, text, format)?;
    }
    Ok(())
}

fn write_cell(
    sheet: &mut Worksheet,
    row: u32,
    col: u16,
    cell: &Cell,
    styles: &Styles,
    bold: bool,
    indent: u8,
) -> Result<(), XlsxError> {
    match cell {
        Cell::Empty => {}
        // Always `write_string*`: the generic `write` would turn `=...` into
        // a formula and digit-only codes into numbers.
        Cell::Text(text) | Cell::Code(text) => {
            write_text(sheet, row, col, text, &styles.text(bold, indent))?;
        }
        Cell::Date(date) => match excel_date(date) {
            Some(dt) => {
                sheet.write_datetime_with_format(row, col, &dt, &styles.date(bold))?;
            }
            // Excel has no dates before 1900-01-01; keep the exact text.
            None => write_text(sheet, row, col, date, &styles.text(bold, 0))?,
        },
        Cell::Money(halalas) => {
            if halalas.unsigned_abs() <= MAX_EXCEL_EXACT_HALALAS {
                // The only f64 in the crate: at most 15 digits, so Excel keeps all of them.
                let riyals = *halalas as f64 / 100.0;
                sheet.write_number_with_format(row, col, riyals, &styles.money(bold))?;
            } else {
                let text = format_money(*halalas);
                sheet.write_string_with_format(row, col, text, &styles.money_text(bold))?;
            }
        }
    }
    Ok(())
}

/// `YYYY-MM-DD` (already validated by [`ReportDoc::check`]) as an Excel date;
/// `None` when Excel cannot represent it (before 1900).
fn excel_date(date: &str) -> Option<ExcelDateTime> {
    let year = date.get(0..4)?.parse::<u16>().ok()?;
    let month = date.get(5..7)?.parse::<u8>().ok()?;
    let day = date.get(8..10)?.parse::<u8>().ok()?;
    ExcelDateTime::from_ymd(year, month, day).ok()
}

/// Cell formats. Arabic text reads right to left; English stays at the
/// default left-to-right.
struct Styles {
    lang: Lang,
}

impl Styles {
    fn base(&self) -> Format {
        let format = Format::new();
        if self.lang.is_rtl() {
            format.set_reading_direction(READING_ORDER_RTL)
        } else {
            format
        }
    }

    fn title(&self) -> Format {
        self.base().set_bold().set_font_size(TITLE_SIZE)
    }

    fn bold(&self) -> Format {
        self.base().set_bold()
    }

    fn header(&self) -> Format {
        self.bold()
            .set_background_color(Color::RGB(HEADER_FILL))
            .set_border_bottom(FormatBorder::Thin)
    }

    fn weighted(&self, bold: bool) -> Format {
        if bold { self.bold() } else { self.base() }
    }

    /// Text and code cells. A row indent only works with an explicit
    /// alignment, so the side the language starts on is set with it.
    fn text(&self, bold: bool, indent: u8) -> Format {
        let format = self.weighted(bold);
        if indent == 0 {
            return format;
        }
        let side = if self.lang.is_rtl() {
            FormatAlign::Right
        } else {
            FormatAlign::Left
        };
        format.set_align(side).set_indent(indent)
    }

    fn date(&self, bold: bool) -> Format {
        self.weighted(bold).set_num_format(NUM_FORMAT_DATE)
    }

    fn money(&self, bold: bool) -> Format {
        self.weighted(bold).set_num_format(NUM_FORMAT_MONEY)
    }

    /// Amounts too large for a number cell, shown as their exact text. Always
    /// left to right (also in `Ar`) so the sign and digit groups keep their
    /// order, and right aligned like the number cells.
    fn money_text(&self, bold: bool) -> Format {
        self.weighted(bold)
            .set_reading_direction(READING_ORDER_LTR)
            .set_align(FormatAlign::Right)
    }
}

/// Worksheet name from the report title: Excel's forbidden characters
/// (`[ ] : * ? / \`) are dropped, leading and trailing apostrophes and
/// blanks trimmed, the result cut to 31 UTF-16 units, and `Report` used when
/// nothing is left.
fn sheet_name(title: &str) -> String {
    let kept: String = sanitize(title)
        .chars()
        .filter(|c| !matches!(c, '[' | ']' | ':' | '*' | '?' | '/' | '\\'))
        .collect();
    let trim = |s: &str| -> String {
        s.trim_matches(|c: char| c == '\'' || c.is_whitespace())
            .to_owned()
    };

    let mut cut = String::new();
    let mut units = 0;
    for c in trim(&kept).chars() {
        units += c.len_utf16();
        if units > MAX_SHEET_NAME_UNITS {
            break;
        }
        cut.push(c);
    }
    // Cutting can leave an apostrophe or blank at the end.
    let name = trim(&cut);
    if name.is_empty() {
        FALLBACK_SHEET_NAME.to_owned()
    } else {
        name
    }
}

/// Per column index: the widest cell or header over all sections, clamped
/// to 10..=60 characters, plus padding.
fn column_widths(doc: &ReportDoc) -> Vec<f64> {
    let mut widest: Vec<usize> = Vec::new();
    for section in &doc.sections {
        if widest.len() < section.columns.len() {
            widest.resize(section.columns.len(), 0);
        }
        for (ci, column) in section.columns.iter().enumerate() {
            widest[ci] = widest[ci].max(sanitize(&column.header).chars().count());
        }
        for row in &section.rows {
            for (ci, cell) in row.cells.iter().enumerate() {
                widest[ci] = widest[ci].max(cell_chars(cell));
            }
        }
    }
    widest
        .into_iter()
        .map(|n| n.clamp(MIN_COL_CHARS, MAX_COL_CHARS) as f64 + COL_PADDING)
        .collect()
}

/// Characters a cell shows.
fn cell_chars(cell: &Cell) -> usize {
    match cell {
        Cell::Empty => 0,
        Cell::Text(text) | Cell::Code(text) => sanitize(text).chars().count(),
        Cell::Date(date) => date.chars().count(),
        Cell::Money(halalas) => format_money(*halalas).chars().count(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::{Cell, Column, ColumnKind, Row, RowStyle, Section};
    use calamine::{Data, Reader, Xlsx, open_workbook_from_rs};
    use std::io::{Cursor, Read};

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

    fn sample() -> ReportDoc {
        ReportDoc {
            title: "Trial Balance".into(),
            meta: vec![
                ("Company".into(), "Acme".into()),
                ("Period".into(), "2026-01-01 .. 2026-03-31".into()),
            ],
            sections: vec![Section {
                heading: Some("Accounts".into()),
                columns: vec![
                    col("Code", ColumnKind::Code),
                    col("Name", ColumnKind::Text),
                    col("Date", ColumnKind::Date),
                    col("Balance", ColumnKind::Money),
                ],
                rows: vec![
                    row(vec![
                        Cell::Code("0100".into()),
                        Cell::Text("Cash".into()),
                        Cell::Date("2026-03-05".into()),
                        Cell::Money(123_456),
                    ]),
                    row(vec![
                        Cell::Code("0200".into()),
                        Cell::Text("Bank".into()),
                        Cell::Empty,
                        Cell::Money(-5),
                    ]),
                ],
            }],
        }
    }

    /// A one-column money document for amount edge cases.
    fn money_doc(amounts: &[i64]) -> ReportDoc {
        ReportDoc {
            title: "M".into(),
            meta: vec![],
            sections: vec![Section {
                heading: None,
                columns: vec![col("Amount", ColumnKind::Money)],
                rows: amounts.iter().map(|&a| row(vec![Cell::Money(a)])).collect(),
            }],
        }
    }

    /// A one-column text document.
    fn text_doc(cells: Vec<Cell>, kind: ColumnKind) -> ReportDoc {
        ReportDoc {
            title: "T".into(),
            meta: vec![],
            sections: vec![Section {
                heading: None,
                columns: vec![col("H", kind)],
                rows: cells.into_iter().map(|c| row(vec![c])).collect(),
            }],
        }
    }

    type Book = Xlsx<Cursor<Vec<u8>>>;

    fn open(bytes: Vec<u8>) -> Book {
        open_workbook_from_rs(Cursor::new(bytes)).expect("workbook loads")
    }

    /// Cell value of the first (only) sheet at absolute `(row, col)`.
    fn cell(bytes: &[u8], pos: (u32, u32)) -> Data {
        let mut book = open(bytes.to_vec());
        let name = book.sheet_names()[0].clone();
        let range = book.worksheet_range(&name).expect("sheet loads");
        range.get_value(pos).cloned().unwrap_or(Data::Empty)
    }

    fn zip_entry(bytes: &[u8], name: &str) -> String {
        let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).expect("zip");
        let mut file = zip.by_name(name).expect("entry exists");
        let mut out = String::new();
        file.read_to_string(&mut out).expect("utf-8 xml");
        out
    }

    fn sheet_xml(bytes: &[u8]) -> String {
        zip_entry(bytes, "xl/worksheets/sheet1.xml")
    }

    fn s(v: &str) -> Data {
        Data::String(v.into())
    }

    #[test]
    fn lays_out_title_meta_headers_and_rows() {
        let bytes = render_xlsx(&sample(), Lang::En).unwrap();
        // title
        assert_eq!(cell(&bytes, (0, 0)), s("Trial Balance"));
        // meta: label in column 0, value in column 1
        assert_eq!(cell(&bytes, (1, 0)), s("Company"));
        assert_eq!(cell(&bytes, (1, 1)), s("Acme"));
        assert_eq!(cell(&bytes, (2, 0)), s("Period"));
        assert_eq!(cell(&bytes, (2, 1)), s("2026-01-01 .. 2026-03-31"));
        // blank row, then section heading and column headers
        assert_eq!(cell(&bytes, (3, 0)), Data::Empty);
        assert_eq!(cell(&bytes, (4, 0)), s("Accounts"));
        assert_eq!(cell(&bytes, (5, 0)), s("Code"));
        assert_eq!(cell(&bytes, (5, 1)), s("Name"));
        assert_eq!(cell(&bytes, (5, 2)), s("Date"));
        assert_eq!(cell(&bytes, (5, 3)), s("Balance"));
        // data rows
        assert_eq!(cell(&bytes, (6, 0)), s("0100"));
        assert_eq!(cell(&bytes, (6, 1)), s("Cash"));
        assert_eq!(cell(&bytes, (7, 0)), s("0200"));
        assert_eq!(cell(&bytes, (7, 2)), Data::Empty);
        // blank row after the section
        assert_eq!(cell(&bytes, (8, 0)), Data::Empty);
    }

    #[test]
    fn second_section_starts_after_a_blank_row_and_headingless_sections_skip_the_heading() {
        let mut doc = sample();
        doc.sections.push(Section {
            heading: None,
            columns: vec![col("X", ColumnKind::Text)],
            rows: vec![row(vec![Cell::Text("v".into())])],
        });
        let bytes = render_xlsx(&doc, Lang::En).unwrap();
        assert_eq!(cell(&bytes, (8, 0)), Data::Empty);
        assert_eq!(cell(&bytes, (9, 0)), s("X"));
        assert_eq!(cell(&bytes, (10, 0)), s("v"));
    }

    #[test]
    fn money_is_a_number_in_riyals() {
        let bytes = render_xlsx(&sample(), Lang::En).unwrap();
        assert_eq!(cell(&bytes, (6, 3)), Data::Float(1234.56));
        assert_eq!(cell(&bytes, (7, 3)), Data::Float(-0.05));
    }

    #[test]
    fn money_number_format_has_thousands_separator_and_two_decimals() {
        let bytes = render_xlsx(&sample(), Lang::En).unwrap();
        assert!(zip_entry(&bytes, "xl/styles.xml").contains(r##"formatCode="#,##0.00""##));
    }

    #[test]
    fn money_up_to_15_digits_is_a_number() {
        let bytes = render_xlsx(
            &money_doc(&[999_999_999_999_999, -999_999_999_999_999]),
            Lang::En,
        )
        .unwrap();
        for (row, expected) in [(3, 999_999_999_999_999_i64), (4, -999_999_999_999_999)] {
            let Data::Float(f) = cell(&bytes, (row, 0)) else {
                panic!("expected a number cell in row {row}");
            };
            assert_eq!((f * 100.0).round() as i64, expected);
        }
    }

    #[test]
    fn money_beyond_15_digits_is_an_exact_string() {
        let amounts = [
            1_000_000_000_000_000,
            -1_000_000_000_000_000,
            1 << 53,
            -(1 << 53),
            (1 << 53) + 1,
            i64::MIN,
            i64::MAX,
            -(1 << 53) - 1,
        ];
        let bytes = render_xlsx(&money_doc(&amounts), Lang::En).unwrap();
        let expected = [
            "10,000,000,000,000.00",
            "-10,000,000,000,000.00",
            "90,071,992,547,409.92",
            "-90,071,992,547,409.92",
            "90,071,992,547,409.93",
            "-92,233,720,368,547,758.08",
            "92,233,720,368,547,758.07",
            "-90,071,992,547,409.93",
        ];
        for (i, text) in expected.iter().enumerate() {
            assert_eq!(cell(&bytes, (3 + i as u32, 0)), s(text), "amount {i}");
        }
    }

    #[test]
    fn money_strings_are_right_aligned() {
        let bytes = render_xlsx(&money_doc(&[i64::MAX]), Lang::En).unwrap();
        assert!(zip_entry(&bytes, "xl/styles.xml").contains(r#"horizontal="right""#));
    }

    #[test]
    fn money_strings_read_left_to_right_even_in_arabic_but_numbers_follow_the_language() {
        let bytes = render_xlsx(&money_doc(&[1, i64::MIN]), Lang::Ar).unwrap();
        let styles = zip_entry(&bytes, "xl/styles.xml");
        let formats: Vec<&str> = styles.split("<xf ").collect();
        // The string fallback: right aligned, explicit left-to-right.
        assert!(
            formats.iter().any(
                |xf| xf.contains(r#"horizontal="right""#) && xf.contains(r#"readingOrder="1""#)
            ),
            "{styles}"
        );
        // The number format keeps the Arabic reading order.
        assert!(
            formats
                .iter()
                .any(|xf| xf.contains(r#"numFmtId="164""#) && xf.contains(r#"readingOrder="2""#)),
            "{styles}"
        );
        assert!(
            !formats
                .iter()
                .any(|xf| xf.contains(r#"numFmtId="164""#) && xf.contains(r#"readingOrder="1""#))
        );
    }

    #[test]
    fn code_cells_stay_strings() {
        let doc = text_doc(
            vec![
                Cell::Code("0100".into()),
                Cell::Code("12345678901234567890".into()),
            ],
            ColumnKind::Code,
        );
        let bytes = render_xlsx(&doc, Lang::En).unwrap();
        assert_eq!(cell(&bytes, (3, 0)), s("0100"));
        assert_eq!(cell(&bytes, (4, 0)), s("12345678901234567890"));
    }

    #[test]
    fn text_cells_are_never_formulas() {
        let doc = text_doc(
            vec![
                Cell::Text("=1+1".into()),
                Cell::Text("+SUM(A1)".into()),
                Cell::Text("@x".into()),
            ],
            ColumnKind::Text,
        );
        let bytes = render_xlsx(&doc, Lang::En).unwrap();
        assert_eq!(cell(&bytes, (3, 0)), s("=1+1"));
        assert_eq!(cell(&bytes, (4, 0)), s("+SUM(A1)"));
        assert_eq!(cell(&bytes, (5, 0)), s("@x"));
        assert!(!sheet_xml(&bytes).contains("<f>"));
    }

    #[test]
    fn text_is_sanitized() {
        let doc = text_doc(
            vec![
                Cell::Text("a\u{202E}123".into()),
                Cell::Text("x\ny   z".into()),
            ],
            ColumnKind::Text,
        );
        let bytes = render_xlsx(&doc, Lang::En).unwrap();
        assert_eq!(cell(&bytes, (3, 0)), s("a123"));
        assert_eq!(cell(&bytes, (4, 0)), s("x y z"));
    }

    #[test]
    fn title_meta_headers_and_headings_are_sanitized_too() {
        let mut doc = sample();
        doc.title = "T\u{202E}itle".into();
        doc.meta = vec![("La\u{202E}bel".into(), "Va\nlue".into())];
        doc.sections[0].heading = Some("He\u{202E}ad".into());
        doc.sections[0].columns[1].header = "Na\u{202E}me".into();
        let bytes = render_xlsx(&doc, Lang::En).unwrap();
        assert_eq!(cell(&bytes, (0, 0)), s("Title"));
        assert_eq!(cell(&bytes, (1, 0)), s("Label"));
        assert_eq!(cell(&bytes, (1, 1)), s("Va lue"));
        assert_eq!(cell(&bytes, (3, 0)), s("Head"));
        assert_eq!(cell(&bytes, (4, 1)), s("Name"));
    }

    #[test]
    fn date_cells_are_real_excel_dates() {
        let bytes = render_xlsx(&sample(), Lang::En).unwrap();
        let Data::DateTime(dt) = cell(&bytes, (6, 2)) else {
            panic!("expected a date cell");
        };
        // Excel serial of 2026-03-05.
        assert_eq!(dt.as_f64(), 46086.0);
        assert!(zip_entry(&bytes, "xl/styles.xml").contains(r#"formatCode="yyyy-mm-dd""#));
    }

    #[test]
    fn dates_before_1900_fall_back_to_text() {
        let doc = text_doc(vec![Cell::Date("1850-06-01".into())], ColumnKind::Date);
        let bytes = render_xlsx(&doc, Lang::En).unwrap();
        assert_eq!(cell(&bytes, (3, 0)), s("1850-06-01"));
    }

    #[test]
    fn sheet_name_removes_forbidden_characters() {
        assert_eq!(sheet_name("a/b:c*?[d]"), "abcd");
        assert_eq!(sheet_name(r"a\b"), "ab");
    }

    #[test]
    fn sheet_name_trims_apostrophes_and_falls_back_to_report() {
        assert_eq!(sheet_name("'quoted'"), "quoted");
        assert_eq!(sheet_name("''"), "Report");
        assert_eq!(sheet_name(""), "Report");
        assert_eq!(sheet_name("[]:*?/\\"), "Report");
        assert_eq!(sheet_name("  \u{202E} "), "Report");
    }

    #[test]
    fn sheet_name_is_cut_to_31_characters_without_a_trailing_apostrophe() {
        let long = "x".repeat(40);
        assert_eq!(sheet_name(&long), "x".repeat(31));
        // The cut lands right after an apostrophe: it must not survive.
        let cut = format!("{}'{}", "y".repeat(30), "z".repeat(9));
        assert_eq!(sheet_name(&cut), "y".repeat(30));
        // Arabic is counted by character too.
        let ar = "ك".repeat(40);
        assert_eq!(sheet_name(&ar).chars().count(), 31);
    }

    #[test]
    fn sheet_name_never_splits_a_surrogate_pair() {
        // 15 astral chars = 30 UTF-16 units; one more would be 32 > 31.
        let name = sheet_name(&"😀".repeat(20));
        assert_eq!(name.chars().count(), 15);
    }

    #[test]
    fn workbook_sheet_is_named_from_the_title() {
        let mut doc = sample();
        doc.title = "a/b:c*?[d]".into();
        let bytes = render_xlsx(&doc, Lang::En).unwrap();
        assert_eq!(open(bytes).sheet_names(), vec!["abcd".to_string()]);

        doc.title = "t".repeat(40);
        let bytes = render_xlsx(&doc, Lang::En).unwrap();
        assert_eq!(open(bytes).sheet_names(), vec!["t".repeat(31)]);

        doc.title = String::new();
        let bytes = render_xlsx(&doc, Lang::En).unwrap();
        assert_eq!(open(bytes).sheet_names(), vec!["Report".to_string()]);
    }

    #[test]
    fn arabic_sheet_is_right_to_left_and_english_is_not() {
        let ar = render_xlsx(&sample(), Lang::Ar).unwrap();
        let en = render_xlsx(&sample(), Lang::En).unwrap();
        assert!(sheet_xml(&ar).contains(r#"rightToLeft="1""#));
        assert!(!sheet_xml(&en).contains("rightToLeft"));
    }

    #[test]
    fn arabic_text_formats_read_right_to_left() {
        let ar = render_xlsx(&sample(), Lang::Ar).unwrap();
        let en = render_xlsx(&sample(), Lang::En).unwrap();
        assert!(zip_entry(&ar, "xl/styles.xml").contains(r#"readingOrder="2""#));
        assert!(!zip_entry(&en, "xl/styles.xml").contains("readingOrder"));
    }

    #[test]
    fn arabic_text_round_trips() {
        let doc = text_doc(vec![Cell::Text("الصندوق".into())], ColumnKind::Text);
        let bytes = render_xlsx(&doc, Lang::Ar).unwrap();
        assert_eq!(cell(&bytes, (3, 0)), s("الصندوق"));
    }

    #[test]
    fn indent_is_applied_from_the_start_side_of_the_language() {
        let mut doc = text_doc(vec![Cell::Text("a".into())], ColumnKind::Text);
        doc.sections[0].rows[0].indent = 3;
        let ar = render_xlsx(&doc, Lang::Ar).unwrap();
        let en = render_xlsx(&doc, Lang::En).unwrap();
        assert!(zip_entry(&ar, "xl/styles.xml").contains(r#"horizontal="right" indent="3""#));
        assert!(zip_entry(&en, "xl/styles.xml").contains(r#"horizontal="left" indent="3""#));
    }

    #[test]
    fn indent_only_applies_to_text_columns() {
        let mut doc = text_doc(vec![Cell::Code("1".into())], ColumnKind::Code);
        doc.sections[0].rows[0].indent = 3;
        let bytes = render_xlsx(&doc, Lang::En).unwrap();
        assert!(!zip_entry(&bytes, "xl/styles.xml").contains("indent="));

        let plain = text_doc(vec![Cell::Text("a".into())], ColumnKind::Text);
        let bytes = render_xlsx(&plain, Lang::En).unwrap();
        assert!(!zip_entry(&bytes, "xl/styles.xml").contains("indent="));
    }

    #[test]
    fn group_and_total_rows_are_bold_and_normal_rows_are_not() {
        // The only money cell is the row's data cell, so a style (cell format)
        // that combines the money number format (the first custom numFmt,
        // id 164) with the bold font (id 2, after default and 14pt title)
        // exists exactly when the row was bold.
        let bold_money_formats = |style: RowStyle| {
            let mut doc = text_doc(vec![Cell::Money(1)], ColumnKind::Money);
            doc.sections[0].rows[0].style = style;
            let bytes = render_xlsx(&doc, Lang::En).unwrap();
            let styles = zip_entry(&bytes, "xl/styles.xml");
            styles
                .split("<xf ")
                .filter(|xf| xf.contains("numFmtId=\"164\"") && xf.contains("fontId=\"2\""))
                .count()
        };
        assert_eq!(bold_money_formats(RowStyle::Normal), 0);
        assert_eq!(bold_money_formats(RowStyle::Group), 1);
        assert_eq!(bold_money_formats(RowStyle::Total), 1);
    }

    #[test]
    fn column_widths_follow_content_and_are_clamped() {
        let doc = ReportDoc {
            title: "T".into(),
            meta: vec![],
            sections: vec![
                Section {
                    heading: None,
                    columns: vec![
                        col("a", ColumnKind::Text),
                        col("b", ColumnKind::Text),
                        col("c", ColumnKind::Money),
                    ],
                    rows: vec![row(vec![
                        Cell::Text("x".repeat(20)),
                        Cell::Text("y".repeat(200)),
                        Cell::Money(123_456),
                    ])],
                },
                Section {
                    heading: None,
                    columns: vec![col("a-longer-header-than-before", ColumnKind::Text)],
                    rows: vec![],
                },
            ],
        };
        // col 0: max(20, 27 header of 2nd section) = 27 -> 29; col 1: clamp 60 -> 62;
        // col 2: "1,234.56" = 8 -> clamp 10 -> 12.
        assert_eq!(column_widths(&doc), vec![29.0, 62.0, 12.0]);
    }

    #[test]
    fn column_widths_of_a_doc_without_sections_is_empty() {
        let doc = ReportDoc {
            title: "T".into(),
            meta: vec![],
            sections: vec![],
        };
        assert!(column_widths(&doc).is_empty());
    }

    #[test]
    fn print_setup_is_a4_one_page_wide() {
        let bytes = render_xlsx(&sample(), Lang::En).unwrap();
        let xml = sheet_xml(&bytes);
        assert!(xml.contains(r#"paperSize="9""#), "{xml}");
        assert!(xml.contains(r#"<pageSetUpPr fitToPage="1"/>"#), "{xml}");
        // Width 1 is the default and not written; height 0 means "as many as needed".
        assert!(xml.contains(r#"fitToHeight="0""#), "{xml}");
        assert!(!xml.contains(r#"fitToWidth="0""#), "{xml}");
    }

    #[test]
    fn document_title_property_is_set() {
        let bytes = render_xlsx(&sample(), Lang::En).unwrap();
        assert!(
            zip_entry(&bytes, "docProps/core.xml").contains("<dc:title>Trial Balance</dc:title>")
        );
    }

    #[test]
    fn section_without_rows_still_renders() {
        let doc = ReportDoc {
            title: "T".into(),
            meta: vec![],
            sections: vec![Section {
                heading: Some("H".into()),
                columns: vec![col("A", ColumnKind::Text)],
                rows: vec![],
            }],
        };
        let bytes = render_xlsx(&doc, Lang::Ar).unwrap();
        assert_eq!(cell(&bytes, (2, 0)), s("H"));
        assert_eq!(cell(&bytes, (3, 0)), s("A"));
        assert_eq!(open(bytes).sheet_names().len(), 1);
    }

    #[test]
    fn document_without_sections_renders() {
        let doc = ReportDoc {
            title: "Only a title".into(),
            meta: vec![("k".into(), "v".into())],
            sections: vec![],
        };
        for lang in [Lang::Ar, Lang::En] {
            let bytes = render_xlsx(&doc, lang).unwrap();
            assert_eq!(cell(&bytes, (0, 0)), s("Only a title"));
            assert_eq!(cell(&bytes, (1, 1)), s("v"));
        }
    }

    #[test]
    fn invalid_doc_is_rejected() {
        let mut doc = sample();
        doc.sections[0].rows[0].cells.pop();
        assert!(matches!(
            render_xlsx(&doc, Lang::En),
            Err(ExportError::Invalid(_))
        ));
    }

    #[test]
    fn output_is_a_zip_workbook() {
        let bytes = render_xlsx(&sample(), Lang::En).unwrap();
        assert_eq!(&bytes[..2], b"PK");
    }
}
