//! PDF renderer: A4 portrait, Arabic (RTL) or English (LTR).
//!
//! Two passes: every block is laid out and measured once ([`prepare`]), the
//! blocks are paginated ([`paginate`]), then each page is drawn with krilla.
//! Text cells wrap in the paragraph direction of the language; money, dates
//! and codes are laid out left to right so their character order never
//! changes. Output is deterministic: no dates or producer in the metadata.

use krilla::Document;
use krilla::color::luma;
use krilla::geom::{PathBuilder, Point, Rect};
use krilla::metadata::Metadata;
use krilla::page::PageSettings;
use krilla::paint::{Fill, Stroke};
use krilla::surface::Surface;
use krilla::text::{Font, GlyphId, KrillaGlyph};

use crate::doc::{Cell, ColumnKind, Lang, ReportDoc, RowStyle, Section};
use crate::error::ExportError;
use crate::format::format_money;
use crate::text::{Line, Weight, layout_line, layout_ltr, wrap};

// ---- page geometry (points) ----

const PAGE_W: f32 = 595.28;
const PAGE_H: f32 = 841.89;
const MARGIN: f32 = 36.0;
const CONTENT_W: f32 = PAGE_W - 2.0 * MARGIN;
/// Space kept free above the bottom margin for the footer.
const FOOTER_RESERVE: f32 = 18.0;
const BODY_H: f32 = PAGE_H - 2.0 * MARGIN - FOOTER_RESERVE;

// ---- typography ----

const LINE_FACTOR: f32 = 1.35;
const TITLE_SIZE: f32 = 16.0;
const TITLE_MAX_LINES: usize = 3;
const TITLE_GAP_AFTER: f32 = 6.0;
const META_SIZE: f32 = 10.0;
const HEADING_SIZE: f32 = 12.0;
const HEADING_MAX_LINES: usize = 3;
const HEADING_GAP_BEFORE: f32 = 10.0;
const HEADING_GAP_AFTER: f32 = 4.0;
const TABLE_SIZE: f32 = 9.0;
const CELL_MAX_LINES: usize = 40;
const HEADER_MAX_LINES: usize = 3;
const CELL_PAD: f32 = 3.0;
const INDENT_STEP: f32 = 10.0;
/// Narrowest width text is wrapped to, however thin the column.
const MIN_TEXT_W: f32 = 12.0;
const FOOTER_SIZE: f32 = 8.0;
const HEADER_GRAY: u8 = 235; // 0.92
const HEADER_RULE_W: f32 = 0.5;
const TOTAL_RULE_W: f32 = 0.75;

/// One unit of page content. Indices are section / row indices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Block {
    Title,
    Meta(usize),
    Heading(usize),
    TableHeader(usize),
    Row(usize, usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Align {
    Start,
    Right,
}

/// A measured table row (also used for the header row).
struct PRow {
    cells: Vec<Vec<Line>>,
    weight: Weight,
    indent: f32,
    total: bool,
    height: f32,
}

struct PSection {
    heading: Vec<Line>,
    heading_h: f32,
    /// `(x, width)` per column, relative to the left content edge.
    cols: Vec<(f32, f32)>,
    align: Vec<Align>,
    /// Which columns take the row indent (`Text` columns).
    indented: Vec<bool>,
    header: PRow,
    rows: Vec<PRow>,
}

/// The whole document laid out and measured, ready to paginate and draw.
struct Prepared {
    rtl: bool,
    title: Vec<Line>,
    title_h: f32,
    meta: Vec<Line>,
    sections: Vec<PSection>,
}

/// Render `doc` as an A4 PDF in `lang`.
///
/// Returns [`ExportError::Invalid`] if the document fails
/// [`ReportDoc::check`], [`ExportError::Render`] if PDF serialization fails.
pub fn render_pdf(doc: &ReportDoc, lang: Lang) -> Result<Vec<u8>, ExportError> {
    doc.check()?;
    let prepared = prepare(doc, lang);
    let pages = paginate(&prepared);
    draw(&prepared, &pages, &doc.title, lang)
}

// ---------------------------------------------------------------------------
// Layout and pagination
// ---------------------------------------------------------------------------

/// `(x, width)` per column relative to the start of the content area, widths
/// proportional to `weight` and summing to `available`. In `Ar` the first
/// column is the rightmost; in `En` the leftmost.
fn column_layout(section: &Section, lang: Lang, available: f32) -> Vec<(f32, f32)> {
    let total: f32 = section.columns.iter().map(|c| f32::from(c.weight)).sum();
    let mut cursor = 0.0;
    section
        .columns
        .iter()
        .map(|c| {
            let w = available * f32::from(c.weight) / total.max(1.0);
            let x = if lang.is_rtl() {
                available - cursor - w
            } else {
                cursor
            };
            cursor += w;
            (x, w)
        })
        .collect()
}

/// Page → blocks for `doc` in `lang` (validates the document first).
/// [`render_pdf`] runs the same steps but keeps the prepared layout to draw.
#[cfg(test)]
fn plan(doc: &ReportDoc, lang: Lang) -> Result<Vec<Vec<Block>>, ExportError> {
    doc.check()?;
    Ok(paginate(&prepare(doc, lang)))
}

fn line_h(size: f32) -> f32 {
    size * LINE_FACTOR
}

fn lines_h(n: usize, size: f32) -> f32 {
    n as f32 * line_h(size)
}

fn prepare(doc: &ReportDoc, lang: Lang) -> Prepared {
    let rtl = lang.is_rtl();
    let title = wrap(
        &doc.title,
        Weight::Bold,
        TITLE_SIZE,
        CONTENT_W,
        rtl,
        TITLE_MAX_LINES,
    );
    let title_h = lines_h(title.len(), TITLE_SIZE) + TITLE_GAP_AFTER;
    let meta = doc
        .meta
        .iter()
        .map(|(label, value)| {
            let text = format!("{label}: {value}");
            wrap(&text, Weight::Regular, META_SIZE, CONTENT_W, rtl, 1)
                .into_iter()
                .next()
                .unwrap_or_else(|| layout_line("", Weight::Regular, META_SIZE, rtl))
        })
        .collect();
    let sections = doc
        .sections
        .iter()
        .map(|s| prepare_section(s, lang))
        .collect();
    Prepared {
        rtl,
        title,
        title_h,
        meta,
        sections,
    }
}

fn prepare_section(section: &Section, lang: Lang) -> PSection {
    let rtl = lang.is_rtl();
    let heading = match &section.heading {
        Some(h) => wrap(
            h,
            Weight::Bold,
            HEADING_SIZE,
            CONTENT_W,
            rtl,
            HEADING_MAX_LINES,
        ),
        None => Vec::new(),
    };
    let heading_h = HEADING_GAP_BEFORE + lines_h(heading.len(), HEADING_SIZE) + HEADING_GAP_AFTER;
    let cols = column_layout(section, lang, CONTENT_W);
    let align = section
        .columns
        .iter()
        .map(|c| match c.kind {
            ColumnKind::Money => Align::Right,
            _ => Align::Start,
        })
        .collect();
    let indented: Vec<bool> = section
        .columns
        .iter()
        .map(|c| c.kind == ColumnKind::Text)
        .collect();

    let header_cells = section
        .columns
        .iter()
        .zip(&cols)
        .map(|(c, &(_, w))| {
            let max_w = text_width(w, 0.0);
            wrap(
                &c.header,
                Weight::Bold,
                TABLE_SIZE,
                max_w,
                rtl,
                HEADER_MAX_LINES,
            )
        })
        .collect();
    let header = measured_row(header_cells, Weight::Bold, 0.0, false);

    let rows = section
        .rows
        .iter()
        .map(|r| {
            let weight = match r.style {
                RowStyle::Normal => Weight::Regular,
                RowStyle::Group | RowStyle::Total => Weight::Bold,
            };
            let indent = f32::from(r.indent) * INDENT_STEP;
            let cells = r
                .cells
                .iter()
                .zip(&cols)
                .zip(&indented)
                .map(|((cell, &(_, w)), &ind)| {
                    let max_w = text_width(w, if ind { indent } else { 0.0 });
                    layout_cell(cell, weight, max_w, rtl)
                })
                .collect();
            measured_row(cells, weight, indent, r.style == RowStyle::Total)
        })
        .collect();

    PSection {
        heading,
        heading_h,
        cols,
        align,
        indented,
        header,
        rows,
    }
}

/// Width available to text in a column of width `w` after padding and indent.
fn text_width(w: f32, indent: f32) -> f32 {
    (w - 2.0 * CELL_PAD - indent).max(MIN_TEXT_W)
}

fn layout_cell(cell: &Cell, weight: Weight, max_w: f32, rtl: bool) -> Vec<Line> {
    match cell {
        Cell::Empty => Vec::new(),
        Cell::Text(t) => wrap(t, weight, TABLE_SIZE, max_w, rtl, CELL_MAX_LINES),
        Cell::Code(t) | Cell::Date(t) => vec![layout_ltr(t, weight, TABLE_SIZE)],
        Cell::Money(v) => vec![layout_ltr(&format_money(*v), weight, TABLE_SIZE)],
    }
}

fn measured_row(cells: Vec<Vec<Line>>, weight: Weight, indent: f32, total: bool) -> PRow {
    let lines = cells.iter().map(Vec::len).max().unwrap_or(0).max(1);
    PRow {
        cells,
        weight,
        indent,
        total,
        height: lines_h(lines, TABLE_SIZE) + 2.0 * CELL_PAD,
    }
}

fn block_height(p: &Prepared, b: Block) -> f32 {
    match b {
        Block::Title => p.title_h,
        Block::Meta(_) => line_h(META_SIZE),
        Block::Heading(s) => p.sections[s].heading_h,
        Block::TableHeader(s) => p.sections[s].header.height,
        Block::Row(s, r) => p.sections[s].rows[r].height,
    }
}

/// Fills pages top to bottom, tracking the height used on the current page.
struct Pager<'a> {
    p: &'a Prepared,
    pages: Vec<Vec<Block>>,
    used: f32,
}

impl Pager<'_> {
    /// Start a new page if `h` more points do not fit on a non-empty page.
    fn ensure(&mut self, h: f32) {
        let has_content = self.pages.last().is_some_and(|pg| !pg.is_empty());
        if has_content && self.used + h > BODY_H {
            self.pages.push(Vec::new());
            self.used = 0.0;
        }
    }

    fn put(&mut self, b: Block) {
        self.used += block_height(self.p, b);
        if let Some(page) = self.pages.last_mut() {
            page.push(b);
        }
    }
}

/// Split the blocks into pages. Rows are never split; a heading always
/// stays with its table header and first row; a section continued on a new
/// page starts with its table header again.
fn paginate(p: &Prepared) -> Vec<Vec<Block>> {
    let mut pg = Pager {
        p,
        pages: vec![Vec::new()],
        used: 0.0,
    };
    pg.put(Block::Title);
    for i in 0..p.meta.len() {
        pg.ensure(line_h(META_SIZE));
        pg.put(Block::Meta(i));
    }
    for (si, s) in p.sections.iter().enumerate() {
        let first = s.rows.first().map_or(0.0, |r| r.height);
        pg.ensure(s.heading_h + s.header.height + first);
        pg.put(Block::Heading(si));
        pg.put(Block::TableHeader(si));
        for (ri, r) in s.rows.iter().enumerate() {
            if ri > 0 && pg.used + r.height > BODY_H {
                pg.pages.push(Vec::new());
                pg.used = 0.0;
                pg.put(Block::TableHeader(si));
            }
            pg.put(Block::Row(si, ri));
        }
    }
    pg.pages
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

/// Baseline offset of a text line inside its line box.
fn baseline(size: f32) -> f32 {
    // Centre the em box in the line box; the font's ascent is ~0.8 em.
    (line_h(size) - size) / 2.0 + 0.8 * size
}

/// One embedded font per weight, shared across all pages.
struct Fonts {
    regular: Font,
    bold: Font,
}

impl Fonts {
    fn new() -> Result<Self, ExportError> {
        let load = |w: Weight| {
            Font::new(crate::text::font_bytes(w).into(), 0)
                .ok_or_else(|| ExportError::Render("embedded font could not be loaded".into()))
        };
        Ok(Fonts {
            regular: load(Weight::Regular)?,
            bold: load(Weight::Bold)?,
        })
    }

    fn get(&self, w: Weight) -> Font {
        match w {
            Weight::Regular => self.regular.clone(),
            Weight::Bold => self.bold.clone(),
        }
    }
}

fn black_fill() -> Fill {
    Fill {
        paint: luma::Color::black().into(),
        ..Default::default()
    }
}

/// Draw `line` with its left edge at `x` and baseline at `y`, runs in visual
/// order left → right, one `draw_glyphs` call per run.
fn draw_line(
    surface: &mut Surface,
    fonts: &Fonts,
    line: &Line,
    weight: Weight,
    size: f32,
    x: f32,
    y: f32,
) {
    let font = fonts.get(weight);
    let mut cx = x;
    for run in &line.runs {
        let glyphs: Vec<KrillaGlyph> = run
            .glyphs
            .iter()
            .map(|g| {
                KrillaGlyph::new(
                    GlyphId::new(g.id),
                    g.advance,
                    g.x_offset,
                    g.y_offset,
                    0.0,
                    g.range.clone(),
                    None,
                )
            })
            .collect();
        surface.draw_glyphs(
            Point::from_xy(cx, y),
            &glyphs,
            font.clone(),
            &run.text,
            size,
            false,
        );
        cx += run.glyphs.iter().map(|g| g.advance * size).sum::<f32>();
    }
}

/// Draw full-width paragraph lines starting at `top`, aligned to the start
/// edge of the page direction.
fn draw_paragraph(
    surface: &mut Surface,
    fonts: &Fonts,
    lines: &[Line],
    weight: Weight,
    size: f32,
    rtl: bool,
    top: f32,
) {
    for (k, line) in lines.iter().enumerate() {
        let x = if rtl {
            MARGIN + CONTENT_W - line.width
        } else {
            MARGIN
        };
        draw_line(
            surface,
            fonts,
            line,
            weight,
            size,
            x,
            top + lines_h(k, size) + baseline(size),
        );
    }
}

fn fill_rect(surface: &mut Surface, x: f32, y: f32, w: f32, h: f32, gray: u8) {
    let Some(rect) = Rect::from_xywh(x, y, w, h) else {
        return;
    };
    let mut pb = PathBuilder::new();
    pb.push_rect(rect);
    if let Some(path) = pb.finish() {
        surface.set_stroke(None);
        surface.set_fill(Some(Fill {
            paint: luma::Color::new(gray).into(),
            ..Default::default()
        }));
        surface.draw_path(&path);
        surface.set_fill(Some(black_fill()));
    }
}

fn hrule(surface: &mut Surface, y: f32, width: f32) {
    let mut pb = PathBuilder::new();
    pb.move_to(MARGIN, y);
    pb.line_to(MARGIN + CONTENT_W, y);
    if let Some(path) = pb.finish() {
        surface.set_fill(None);
        surface.set_stroke(Some(Stroke {
            width,
            ..Default::default()
        }));
        surface.draw_path(&path);
        surface.set_stroke(None);
        surface.set_fill(Some(black_fill()));
    }
}

fn draw_row(surface: &mut Surface, fonts: &Fonts, s: &PSection, row: &PRow, rtl: bool, top: f32) {
    for (ci, lines) in row.cells.iter().enumerate() {
        let (cx, cw) = s.cols[ci];
        let left = MARGIN + cx;
        let right = left + cw;
        let indent = if s.indented[ci] { row.indent } else { 0.0 };
        for (k, line) in lines.iter().enumerate() {
            let x = match (s.align[ci], rtl) {
                (Align::Right, _) | (Align::Start, true) => right - CELL_PAD - indent - line.width,
                (Align::Start, false) => left + CELL_PAD + indent,
            };
            let y = top + CELL_PAD + lines_h(k, TABLE_SIZE) + baseline(TABLE_SIZE);
            draw_line(surface, fonts, line, row.weight, TABLE_SIZE, x, y);
        }
    }
}

fn footer_text(lang: Lang, n: usize, total: usize) -> String {
    match lang {
        Lang::Ar => format!("صفحة {n} من {total}"),
        Lang::En => format!("Page {n} of {total}"),
    }
}

fn draw(
    p: &Prepared,
    pages: &[Vec<Block>],
    title: &str,
    lang: Lang,
) -> Result<Vec<u8>, ExportError> {
    let fonts = Fonts::new()?;
    let settings = PageSettings::from_wh(PAGE_W, PAGE_H)
        .ok_or_else(|| ExportError::Render("invalid page size".into()))?;
    let mut document = Document::new();
    // Title only: no creation date or producer, so output is reproducible.
    document.set_metadata(Metadata::new().title(title.to_string()));

    let total = pages.len();
    for (pi, blocks) in pages.iter().enumerate() {
        let mut page = document.start_page_with(settings.clone());
        let mut surface = page.surface();
        surface.set_fill(Some(black_fill()));
        let mut y = MARGIN;
        for &b in blocks {
            draw_block(&mut surface, &fonts, p, b, y);
            y += block_height(p, b);
        }
        let footer = layout_line(
            &footer_text(lang, pi + 1, total),
            Weight::Regular,
            FOOTER_SIZE,
            p.rtl,
        );
        let fy = PAGE_H - MARGIN - line_h(FOOTER_SIZE) + baseline(FOOTER_SIZE);
        let fx = MARGIN + (CONTENT_W - footer.width) / 2.0;
        draw_line(
            &mut surface,
            &fonts,
            &footer,
            Weight::Regular,
            FOOTER_SIZE,
            fx,
            fy,
        );
        surface.finish();
        page.finish();
    }
    document
        .finish()
        .map_err(|e| ExportError::Render(format!("PDF serialization failed: {e:?}")))
}

fn draw_block(surface: &mut Surface, fonts: &Fonts, p: &Prepared, b: Block, top: f32) {
    match b {
        Block::Title => draw_paragraph(
            surface,
            fonts,
            &p.title,
            Weight::Bold,
            TITLE_SIZE,
            p.rtl,
            top,
        ),
        Block::Meta(i) => draw_paragraph(
            surface,
            fonts,
            std::slice::from_ref(&p.meta[i]),
            Weight::Regular,
            META_SIZE,
            p.rtl,
            top,
        ),
        Block::Heading(s) => draw_paragraph(
            surface,
            fonts,
            &p.sections[s].heading,
            Weight::Bold,
            HEADING_SIZE,
            p.rtl,
            top + HEADING_GAP_BEFORE,
        ),
        Block::TableHeader(s) => {
            let sec = &p.sections[s];
            fill_rect(
                surface,
                MARGIN,
                top,
                CONTENT_W,
                sec.header.height,
                HEADER_GRAY,
            );
            draw_row(surface, fonts, sec, &sec.header, p.rtl, top);
            hrule(surface, top + sec.header.height, HEADER_RULE_W);
        }
        Block::Row(s, r) => {
            let sec = &p.sections[s];
            let row = &sec.rows[r];
            if row.total {
                hrule(surface, top, TOTAL_RULE_W);
            }
            draw_row(surface, fonts, sec, row, p.rtl, top);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::{Cell, Column, ColumnKind, Row, RowStyle};
    use crate::text::{Weight, layout_line};

    fn col(header: &str, kind: ColumnKind, weight: u16) -> Column {
        Column {
            header: header.into(),
            kind,
            weight,
        }
    }

    fn columns() -> Vec<Column> {
        vec![
            col("Code", ColumnKind::Code, 1),
            col("Account", ColumnKind::Text, 3),
            col("Date", ColumnKind::Date, 1),
            col("Amount", ColumnKind::Money, 2),
        ]
    }

    fn row(i: usize) -> Row {
        Row {
            cells: vec![
                Cell::Code(format!("{}", 1000 + i)),
                Cell::Text(format!("حساب رقم {i} Account")),
                Cell::Date("2026-11-30".into()),
                Cell::Money(i as i64 * 12_345 - 50_000),
            ],
            style: RowStyle::Normal,
            indent: (i % 3) as u8,
        }
    }

    fn section(heading: &str, rows: usize) -> Section {
        Section {
            heading: Some(heading.into()),
            columns: columns(),
            rows: (0..rows).map(row).collect(),
        }
    }

    fn doc(sections: Vec<Section>) -> ReportDoc {
        ReportDoc {
            title: "ميزان المراجعة".into(),
            meta: vec![
                ("الفترة".into(), "2026-01-01 — 2026-11-30".into()),
                ("الشركة".into(), "شركة سهل".into()),
            ],
            sections,
        }
    }

    // ---- column_layout ----

    #[test]
    fn column_layout_directions_and_sums() {
        let s = section("x", 0);
        let available = 500.0;
        let total_weight: f32 = s.columns.iter().map(|c| f32::from(c.weight)).sum();
        for lang in [Lang::Ar, Lang::En] {
            let cols = column_layout(&s, lang, available);
            assert_eq!(cols.len(), s.columns.len());
            let sum: f32 = cols.iter().map(|&(_, w)| w).sum();
            assert!((sum - available).abs() < 0.01, "{lang:?} sum {sum}");
            for (c, &(_, w)) in s.columns.iter().zip(&cols) {
                let expect = available * f32::from(c.weight) / total_weight;
                assert!((w - expect).abs() < 0.01, "{lang:?} width {w} vs {expect}");
            }
            for pair in cols.windows(2) {
                match lang {
                    Lang::Ar => assert!(pair[1].0 < pair[0].0, "Ar x must decrease: {cols:?}"),
                    Lang::En => assert!(pair[1].0 > pair[0].0, "En x must increase: {cols:?}"),
                }
            }
            // Columns tile [0, available] without gaps.
            let min_x = cols.iter().map(|c| c.0).fold(f32::MAX, f32::min);
            let max_r = cols.iter().map(|c| c.0 + c.1).fold(f32::MIN, f32::max);
            assert!(min_x.abs() < 0.01 && (max_r - available).abs() < 0.01);
        }
        // Ar: first column is the rightmost one.
        let ar = column_layout(&s, Lang::Ar, available);
        assert!((ar[0].0 + ar[0].1 - available).abs() < 0.01);
        let en = column_layout(&s, Lang::En, available);
        assert!(en[0].0.abs() < 0.01);
    }

    // ---- plan ----

    fn assert_no_page_ends_badly(pages: &[Vec<Block>]) {
        for (i, p) in pages.iter().enumerate() {
            assert!(!p.is_empty(), "page {i} is empty");
            let last = *p.last().unwrap();
            assert!(
                !matches!(last, Block::Heading(_)),
                "page {i} ends with a heading"
            );
            assert!(
                !matches!(last, Block::TableHeader(_)),
                "page {i} ends with a lone table header"
            );
        }
    }

    #[test]
    fn plan_paginates_long_table() {
        let d = doc(vec![section("القيود", 200)]);
        for lang in [Lang::Ar, Lang::En] {
            let pages = plan(&d, lang).unwrap();
            assert!(pages.len() > 1, "{lang:?}: 200 rows must span pages");
            let rows: Vec<usize> = pages
                .iter()
                .flatten()
                .filter_map(|b| match b {
                    Block::Row(0, r) => Some(*r),
                    _ => None,
                })
                .collect();
            assert_eq!(rows, (0..200).collect::<Vec<_>>());
            for p in &pages[1..] {
                assert_eq!(p[0], Block::TableHeader(0), "continuation page: {p:?}");
            }
            assert_eq!(pages[0][0], Block::Title);
            assert_no_page_ends_badly(&pages);
        }
    }

    #[test]
    fn plan_many_small_sections() {
        let sections = (0..30).map(|i| section(&format!("قسم {i}"), 3)).collect();
        let d = doc(sections);
        let pages = plan(&d, Lang::Ar).unwrap();
        assert!(pages.len() > 1);
        assert_no_page_ends_badly(&pages);
        // Each section's heading is directly followed by its header and first row.
        for p in &pages {
            for (i, b) in p.iter().enumerate() {
                if let Block::Heading(s) = *b {
                    assert_eq!(p.get(i + 1), Some(&Block::TableHeader(s)));
                    assert_eq!(p.get(i + 2), Some(&Block::Row(s, 0)));
                }
            }
        }
        let headings = pages
            .iter()
            .flatten()
            .filter(|b| matches!(b, Block::Heading(_)))
            .count();
        assert_eq!(headings, 30);
    }

    #[test]
    fn plan_without_sections_is_title_and_meta() {
        let d = doc(vec![]);
        let pages = plan(&d, Lang::En).unwrap();
        assert_eq!(
            pages,
            vec![vec![Block::Title, Block::Meta(0), Block::Meta(1)]]
        );
    }

    #[test]
    fn plan_empty_section_prints_heading_and_header() {
        let d = doc(vec![section("فارغ", 0)]);
        let pages = plan(&d, Lang::Ar).unwrap();
        assert_eq!(
            pages,
            vec![vec![
                Block::Title,
                Block::Meta(0),
                Block::Meta(1),
                Block::Heading(0),
                Block::TableHeader(0)
            ]]
        );
    }

    // ---- render ----

    fn page_count(pdf: &[u8]) -> usize {
        assert!(pdf.starts_with(b"%PDF-"));
        lopdf::Document::load_mem(pdf)
            .expect("valid PDF")
            .get_pages()
            .len()
    }

    fn assert_renders(d: &ReportDoc) {
        for lang in [Lang::Ar, Lang::En] {
            let pdf = render_pdf(d, lang).unwrap();
            assert_eq!(page_count(&pdf), plan(d, lang).unwrap().len(), "{lang:?}");
        }
    }

    #[test]
    fn render_simple_doc() {
        assert_renders(&doc(vec![section("القيود", 20)]));
    }

    #[test]
    fn render_doc_without_sections_and_with_empty_section() {
        assert_renders(&doc(vec![]));
        assert_renders(&doc(vec![section("فارغ", 0)]));
    }

    #[test]
    fn render_long_memo_and_big_table() {
        let memo: String = "قيد تسوية للفترة Adjusting entry 2026 "
            .chars()
            .cycle()
            .take(500)
            .collect();
        let mut s = section("مذكرة", 1);
        s.rows[0].cells[1] = Cell::Text(memo);
        let d = doc(vec![s, section("كبير", 3000)]);
        assert_renders(&d);
    }

    #[test]
    fn render_is_deterministic() {
        let d = doc(vec![section("القيود", 60)]);
        for lang in [Lang::Ar, Lang::En] {
            let a = render_pdf(&d, lang).unwrap();
            // Anything time-based would differ across a second boundary.
            std::thread::sleep(std::time::Duration::from_millis(1100));
            let b = render_pdf(&d, lang).unwrap();
            assert!(a == b, "{lang:?}: two renders differ");
        }
    }

    #[test]
    fn render_rejects_invalid_doc() {
        let mut s = section("x", 1);
        s.rows[0].cells.pop();
        let d = doc(vec![s]);
        assert!(matches!(
            render_pdf(&d, Lang::Ar),
            Err(ExportError::Invalid(_))
        ));
        assert!(matches!(plan(&d, Lang::Ar), Err(ExportError::Invalid(_))));
    }

    #[test]
    fn render_neutralises_bidi_override_in_memo() {
        let mut s = section("x", 1);
        s.rows[0].cells[1] = Cell::Text("مبلغ \u{202E}1234\u{202C}".into());
        s.rows[0].cells[3] = Cell::Money(-123_456);
        assert_renders(&doc(vec![s]));
    }

    #[test]
    fn override_digits_stay_logical_ltr() {
        let line = layout_line("مبلغ \u{202E}1234\u{202C}", Weight::Regular, 9.0, true);
        assert!(
            line.runs.iter().any(|r| !r.rtl && r.text.contains("1234")),
            "{:?}",
            line.runs
                .iter()
                .map(|r| (&r.text, r.rtl))
                .collect::<Vec<_>>()
        );
    }

    // ---- review focus: extremes ----

    #[test]
    fn render_money_extremes() {
        let mut s = section("x", 2);
        s.rows[0].cells[3] = Cell::Money(i64::MIN);
        s.rows[1].cells[3] = Cell::Money(i64::MAX);
        assert_renders(&doc(vec![s]));
    }

    fn narrow_text_section(text: String) -> Section {
        Section {
            heading: Some("ضيق".into()),
            columns: vec![
                col("Memo", ColumnKind::Text, 1),
                col("Amount", ColumnKind::Money, 20),
            ],
            rows: vec![Row {
                cells: vec![Cell::Text(text), Cell::Money(1)],
                style: RowStyle::Normal,
                indent: 8,
            }],
        }
    }

    #[test]
    fn render_long_unbroken_token_in_narrow_column() {
        let token: String = "ب".repeat(100) + &"x".repeat(100);
        assert_renders(&doc(vec![narrow_text_section(token)]));
    }

    #[test]
    fn row_at_line_cap_renders_after_a_header() {
        let words = vec!["كلمة"; 2000].join(" ");
        let mut s = narrow_text_section(words);
        s.rows.insert(0, s.rows[0].clone());
        let d = doc(vec![section("قبل", 40), s]);
        assert_renders(&d);
        for lang in [Lang::Ar, Lang::En] {
            let pages = plan(&d, lang).unwrap();
            for p in &pages {
                for (i, b) in p.iter().enumerate() {
                    if let Block::Row(1, _) = b {
                        assert!(i > 0, "row starts a page without a header: {p:?}");
                        assert!(matches!(p[i - 1], Block::TableHeader(1) | Block::Row(1, _)));
                    }
                }
            }
        }
    }

    #[test]
    fn render_arabic_meta_date() {
        let mut d = doc(vec![section("x", 1)]);
        d.meta.push(("حتى تاريخ".into(), "2026-11-30".into()));
        let pdf = render_pdf(&d, Lang::Ar).unwrap();
        assert_eq!(page_count(&pdf), plan(&d, Lang::Ar).unwrap().len());
    }
}
