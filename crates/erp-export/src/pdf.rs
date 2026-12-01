//! PDF renderer: A4 portrait, Arabic (RTL) or English (LTR).
//!
//! Two passes: every block is laid out and measured once ([`prepare`]), the
//! blocks are paginated ([`paginate`]), then each page is drawn with krilla.
//! Text cells wrap in the paragraph direction of the language; money is one
//! left-to-right run, and dates and codes are laid out with a left-to-right
//! base direction, so digits never change order while Arabic letters in a
//! code still read right to left. Every column is at least as wide as its
//! widest money, date or code cell. Output is deterministic: no dates or producer in the metadata.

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
use crate::text::{Line, Weight, layout_code, layout_line, layout_ltr, wrap};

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
/// Smallest font size a money, code or date cell is shrunk to when the page
/// is too narrow for every column's widest cell (a last resort: the widest
/// values the reports can hold fit at the table size).
const MIN_LTR_SIZE: f32 = 5.0;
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

/// Most characters of text one PDF lays out: the title, the metadata, the
/// headings and column headers and every text, code and date cell (amounts,
/// at most 26 characters each, are not counted). Layout work grows with the
/// text, so this bounds the time and memory one render takes: a 20,000-row
/// ledger with 120-character memos is about 2.7 million characters, the same
/// rows with 500-character memos (minutes of layout) are refused at once.
pub const MAX_PDF_TEXT_CHARS: usize = 5_000_000;

/// Render `doc` as an A4 PDF in `lang`.
///
/// Returns [`ExportError::Invalid`] if the document fails
/// [`ReportDoc::check`], [`ExportError::TooLarge`] if it has more than
/// [`MAX_PDF_TEXT_CHARS`] characters of text (checked before any layout),
/// [`ExportError::Render`] if PDF serialization fails.
pub fn render_pdf(doc: &ReportDoc, lang: Lang) -> Result<Vec<u8>, ExportError> {
    doc.check()?;
    check_text_budget(doc, MAX_PDF_TEXT_CHARS)?;
    let prepared = prepare(doc, lang);
    let pages = paginate(&prepared);
    draw(&prepared, &pages, &doc.title, lang)
}

/// [`ExportError::TooLarge`] if `doc` has more than `limit` characters of
/// text to lay out (see [`MAX_PDF_TEXT_CHARS`]). Stops counting at the limit.
fn check_text_budget(doc: &ReportDoc, limit: usize) -> Result<(), ExportError> {
    let meta = doc.meta.iter().flat_map(|(l, v)| [l.as_str(), v.as_str()]);
    let sections = doc.sections.iter().flat_map(|s| {
        let headers = s.columns.iter().map(|c| c.header.as_str());
        let cells = s
            .rows
            .iter()
            .flat_map(|r| &r.cells)
            .filter_map(|c| match c {
                Cell::Text(t) | Cell::Code(t) | Cell::Date(t) => Some(t.as_str()),
                Cell::Empty | Cell::Money(_) => None,
            });
        s.heading.as_deref().into_iter().chain(headers).chain(cells)
    });
    let mut total = 0usize;
    for text in std::iter::once(doc.title.as_str())
        .chain(meta)
        .chain(sections)
    {
        total = total.saturating_add(text.chars().count());
        if total > limit {
            return Err(ExportError::TooLarge(format!(
                "more than {limit} characters of text to lay out"
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Layout and pagination
// ---------------------------------------------------------------------------

/// `(x, width)` per column relative to the start of the content area,
/// summing to `available`. Widths follow `weight`, except that no column is
/// narrower than its entry in `mins`: such a column gets its minimum and the
/// others share what is left by weight. If the minimums alone exceed
/// `available`, `Text` columns keep theirs and the other columns share the
/// rest in proportion to their minimums (their cells are then drawn
/// smaller). In `Ar` the first column is the rightmost; in `En` the leftmost.
fn column_layout(section: &Section, lang: Lang, available: f32, mins: &[f32]) -> Vec<(f32, f32)> {
    let weights: Vec<f32> = section
        .columns
        .iter()
        .map(|c| f32::from(c.weight))
        .collect();
    let min_of = |i: usize| mins.get(i).copied().unwrap_or(0.0).max(0.0);
    let n = weights.len();
    let mut widths: Vec<Option<f32>> = vec![None; n];

    if (0..n).map(min_of).sum::<f32>() > available {
        let is_text = |i: usize| section.columns[i].kind == ColumnKind::Text;
        let text_total: f32 = (0..n).filter(|&i| is_text(i)).map(min_of).sum();
        let other_total: f32 = (0..n).filter(|&i| !is_text(i)).map(min_of).sum();
        let scale = ((available - text_total) / other_total.max(f32::MIN_POSITIVE)).max(0.0);
        for (i, w) in widths.iter_mut().enumerate() {
            *w = Some(if is_text(i) {
                min_of(i)
            } else {
                min_of(i) * scale
            });
        }
    } else {
        // Fix every column whose share is below its minimum, then share the
        // rest again among the others, until no share is below its minimum.
        loop {
            let fixed: f32 = widths.iter().flatten().sum();
            let free_weight: f32 = (0..n)
                .filter(|&i| widths[i].is_none())
                .map(|i| weights[i])
                .sum();
            let free = (available - fixed).max(0.0);
            let mut changed = false;
            for i in 0..n {
                if widths[i].is_none() && free * weights[i] / free_weight.max(1.0) < min_of(i) {
                    widths[i] = Some(min_of(i));
                    changed = true;
                }
            }
            if !changed {
                for i in 0..n {
                    if widths[i].is_none() {
                        widths[i] = Some(free * weights[i] / free_weight.max(1.0));
                    }
                }
                break;
            }
        }
    }

    let mut cursor = 0.0;
    widths
        .into_iter()
        .map(|w| {
            let w = w.unwrap_or(0.0);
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
    let indented: Vec<bool> = section
        .columns
        .iter()
        .map(|c| c.kind == ColumnKind::Text)
        .collect();
    let row_weight = |style: RowStyle| match style {
        RowStyle::Normal => Weight::Regular,
        RowStyle::Group | RowStyle::Total => Weight::Bold,
    };
    let row_indent = |r: &crate::doc::Row| f32::from(r.indent) * INDENT_STEP;

    // Money, code and date cells are one line that is never wrapped: lay them
    // out first and make each column at least as wide as its widest such
    // cell. Wrapped columns need room for their narrowest text and indent.
    let deepest = section.rows.iter().map(row_indent).fold(0.0, f32::max);
    let mut mins: Vec<f32> = indented
        .iter()
        .map(|&ind| 2.0 * CELL_PAD + MIN_TEXT_W + if ind { deepest } else { 0.0 })
        .collect();
    let ltr: Vec<Vec<Option<Line>>> = section
        .rows
        .iter()
        .map(|r| {
            let weight = row_weight(r.style);
            let indent = row_indent(r);
            r.cells
                .iter()
                .enumerate()
                .map(|(ci, cell)| {
                    let line = layout_ltr_cell(cell, weight)?;
                    let ind = if indented[ci] { indent } else { 0.0 };
                    mins[ci] = mins[ci].max(line.width + 2.0 * CELL_PAD + ind);
                    Some(line)
                })
                .collect()
        })
        .collect();
    let cols = column_layout(section, lang, CONTENT_W, &mins);
    let align = section
        .columns
        .iter()
        .map(|c| match c.kind {
            ColumnKind::Money => Align::Right,
            _ => Align::Start,
        })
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
        .zip(ltr)
        .map(|(r, ltr_cells)| {
            let weight = row_weight(r.style);
            let indent = row_indent(r);
            let cells = r
                .cells
                .iter()
                .zip(ltr_cells)
                .zip(&cols)
                .zip(&indented)
                .map(|(((cell, ltr_line), &(_, w)), &ind)| {
                    let indent = if ind { indent } else { 0.0 };
                    match ltr_line {
                        Some(mut line) => {
                            // Only when the page is too narrow for every
                            // minimum: draw the cell smaller.
                            line.shrink_to(w - 2.0 * CELL_PAD - indent, MIN_LTR_SIZE);
                            vec![line]
                        }
                        None => layout_text_cell(cell, weight, text_width(w, indent), rtl),
                    }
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

/// The one line of a money, code or date cell at the table size; `None`
/// for the cells that wrap (text) or draw nothing (empty). Codes and dates
/// go through the bidi algorithm with a left-to-right base, so digits and
/// Latin keep their order and Arabic letters (codes like `1100-حسن`) read
/// right to left; an amount is one left-to-right run, sign first.
fn layout_ltr_cell(cell: &Cell, weight: Weight) -> Option<Line> {
    match cell {
        Cell::Empty | Cell::Text(_) => None,
        Cell::Code(t) | Cell::Date(t) => Some(layout_code(t, weight, TABLE_SIZE)),
        Cell::Money(v) => Some(layout_ltr(&format_money(*v), weight, TABLE_SIZE)),
    }
}

/// The wrapped lines of a text cell (none for any other cell).
fn layout_text_cell(cell: &Cell, weight: Weight, max_w: f32, rtl: bool) -> Vec<Line> {
    match cell {
        Cell::Text(t) => wrap(t, weight, TABLE_SIZE, max_w, rtl, CELL_MAX_LINES),
        _ => Vec::new(),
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
fn draw_line(surface: &mut Surface, fonts: &Fonts, line: &Line, weight: Weight, x: f32, y: f32) {
    let font = fonts.get(weight);
    let size = line.size;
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

/// Every line of `row` with its column index, its line index inside the
/// cell and the page x of its left edge.
fn row_lines<'a>(
    s: &'a PSection,
    row: &'a PRow,
    rtl: bool,
) -> impl Iterator<Item = (usize, usize, f32, &'a Line)> + 'a {
    row.cells.iter().enumerate().flat_map(move |(ci, lines)| {
        let (cx, cw) = s.cols[ci];
        let left = MARGIN + cx;
        let right = left + cw;
        let indent = if s.indented[ci] { row.indent } else { 0.0 };
        let align = s.align[ci];
        lines.iter().enumerate().map(move |(k, line)| {
            let x = match (align, rtl) {
                (Align::Right, _) | (Align::Start, true) => right - CELL_PAD - indent - line.width,
                (Align::Start, false) => left + CELL_PAD + indent,
            };
            (ci, k, x, line)
        })
    })
}

fn draw_row(surface: &mut Surface, fonts: &Fonts, s: &PSection, row: &PRow, rtl: bool, top: f32) {
    for (_, k, x, line) in row_lines(s, row, rtl) {
        let y = top + CELL_PAD + lines_h(k, TABLE_SIZE) + baseline(TABLE_SIZE);
        draw_line(surface, fonts, line, row.weight, x, y);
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
        draw_line(&mut surface, &fonts, &footer, Weight::Regular, fx, fy);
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
            let cols = column_layout(&s, lang, available, &[]);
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
        let ar = column_layout(&s, Lang::Ar, available, &[]);
        assert!((ar[0].0 + ar[0].1 - available).abs() < 0.01);
        let en = column_layout(&s, Lang::En, available, &[]);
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

    // ---- LTR cells fit their columns ----

    const EPS: f32 = 0.01;

    fn plain(cells: Vec<Cell>, style: RowStyle, indent: u8) -> Row {
        Row {
            cells,
            style,
            indent,
        }
    }

    /// Columns of the account statement / general ledger.
    fn statement_like(rows: Vec<Row>) -> Section {
        Section {
            heading: Some("1100 — الصندوق".into()),
            columns: vec![
                col("التاريخ", ColumnKind::Date, 2),
                col("القيد", ColumnKind::Code, 1),
                col("البيان", ColumnKind::Text, 5),
                col("مدين", ColumnKind::Money, 2),
                col("دائن", ColumnKind::Money, 2),
                col("الرصيد", ColumnKind::Money, 2),
            ],
            rows,
        }
    }

    fn statement_row(entry: &str, debit: i64, credit: i64, balance: i64, style: RowStyle) -> Row {
        plain(
            vec![
                Cell::Date("2026-03-05".into()),
                Cell::Code(entry.into()),
                Cell::Text("دفعة من العميل عن فاتورة INV-2026-0042".into()),
                Cell::Money(debit),
                Cell::Money(credit),
                Cell::Money(balance),
            ],
            style,
            0,
        )
    }

    /// Statement rows with the amounts and entry ids of the review findings.
    fn statement_extremes() -> Section {
        statement_like(vec![
            statement_row(
                "1234567",
                123_456_789_012,
                -99_999_999_999,
                i64::MIN,
                RowStyle::Normal,
            ),
            statement_row("7654321", 999_999_999_999, 0, i64::MAX, RowStyle::Normal),
            statement_row(
                "1",
                1_000_000_000_000,
                1_000_000_000_000,
                -5,
                RowStyle::Normal,
            ),
            statement_row("9999999", i64::MIN, i64::MIN, i64::MIN, RowStyle::Total),
        ])
    }

    /// The trial balance's columns (and the hierarchy tables' with `indent`).
    fn trial_balance_like(rows: Vec<Row>) -> Section {
        Section {
            heading: None,
            columns: vec![
                col("الرمز", ColumnKind::Code, 1),
                col("اسم الحساب", ColumnKind::Text, 4),
                col("مدين", ColumnKind::Money, 2),
                col("دائن", ColumnKind::Money, 2),
            ],
            rows,
        }
    }

    fn tb_row(code: &str, debit: i64, credit: i64, style: RowStyle, indent: u8) -> Row {
        plain(
            vec![
                Cell::Code(code.into()),
                Cell::Text("الصندوق الرئيسي".into()),
                Cell::Money(debit),
                Cell::Money(credit),
            ],
            style,
            indent,
        )
    }

    fn trial_balance_extremes() -> Section {
        trial_balance_like(vec![
            tb_row("1100-حسن", i64::MAX, -123_456, RowStyle::Normal, 0),
            tb_row("1-01-001-0001", 1_000_000_000_000, 0, RowStyle::Group, 8),
            tb_row(&"9".repeat(32), i64::MIN, i64::MIN, RowStyle::Normal, 3),
            tb_row(&"ح".repeat(32), i64::MAX, i64::MIN, RowStyle::Total, 8),
        ])
    }

    fn is_ltr_cell(cell: &Cell) -> bool {
        matches!(cell, Cell::Money(_) | Cell::Code(_) | Cell::Date(_))
    }

    /// Every line of a Money/Code/Date cell lies inside its column's padding
    /// box, so it can never overdraw a neighbour or the page margin, and a
    /// money cell draws its whole formatted value (sign included).
    fn assert_ltr_cells_fit(d: &ReportDoc, lang: Lang) {
        d.check().unwrap();
        let p = prepare(d, lang);
        for (si, (s, ps)) in d.sections.iter().zip(&p.sections).enumerate() {
            let sum: f32 = ps.cols.iter().map(|c| c.1).sum();
            assert!(
                (sum - CONTENT_W).abs() < EPS,
                "{lang:?} s{si}: widths {sum}"
            );
            for (ri, (row, prow)) in s.rows.iter().zip(&ps.rows).enumerate() {
                for (ci, _, x, line) in row_lines(ps, prow, p.rtl) {
                    let cell = &row.cells[ci];
                    if !is_ltr_cell(cell) {
                        continue;
                    }
                    let (cx, cw) = ps.cols[ci];
                    let indent = if ps.indented[ci] { prow.indent } else { 0.0 };
                    let (left, right) = (MARGIN + cx + CELL_PAD, MARGIN + cx + cw - CELL_PAD);
                    let (left, right) = if p.rtl {
                        (left, right - indent)
                    } else {
                        (left + indent, right)
                    };
                    assert!(
                        x >= left - EPS && x + line.width <= right + EPS,
                        "{lang:?} s{si} r{ri} c{ci} {cell:?}: line [{x}, {}] outside column [{left}, {right}]",
                        x + line.width
                    );
                    if let Cell::Money(v) = cell {
                        let drawn: String = line.runs.iter().map(|r| r.text.as_str()).collect();
                        assert_eq!(drawn, format_money(*v), "{lang:?} s{si} r{ri} c{ci}");
                    }
                }
            }
        }
    }

    #[test]
    fn statement_money_and_entry_cells_fit_their_columns() {
        let d = doc(vec![statement_extremes()]);
        for lang in [Lang::Ar, Lang::En] {
            assert_ltr_cells_fit(&d, lang);
        }
    }

    #[test]
    fn trial_balance_code_and_money_cells_fit_their_columns() {
        let d = doc(vec![trial_balance_extremes()]);
        for lang in [Lang::Ar, Lang::En] {
            assert_ltr_cells_fit(&d, lang);
        }
    }

    #[test]
    fn hierarchy_cells_fit_their_columns() {
        let s = Section {
            heading: Some("الأصول".into()),
            columns: vec![
                col("الرمز", ColumnKind::Code, 1),
                col("اسم الحساب", ColumnKind::Text, 5),
                col("المبلغ", ColumnKind::Money, 2),
            ],
            rows: vec![
                plain(
                    vec![
                        Cell::Code("1-01-001-0001".into()),
                        Cell::Text("حساب".into()),
                        Cell::Money(i64::MIN),
                    ],
                    RowStyle::Group,
                    8,
                ),
                plain(
                    vec![
                        Cell::Empty,
                        Cell::Text("إجمالي".into()),
                        Cell::Money(i64::MAX),
                    ],
                    RowStyle::Total,
                    0,
                ),
            ],
        };
        let d = doc(vec![s]);
        for lang in [Lang::Ar, Lang::En] {
            assert_ltr_cells_fit(&d, lang);
        }
    }

    /// The font size of every drawn Money/Code/Date line.
    fn ltr_sizes(d: &ReportDoc, lang: Lang) -> Vec<f32> {
        let p = prepare(d, lang);
        let mut out = Vec::new();
        for (s, ps) in d.sections.iter().zip(&p.sections) {
            for (row, prow) in s.rows.iter().zip(&ps.rows) {
                for (ci, _, _, line) in row_lines(ps, prow, p.rtl) {
                    if is_ltr_cell(&row.cells[ci]) {
                        out.push(line.size);
                    }
                }
            }
        }
        out
    }

    #[test]
    fn large_real_values_keep_the_table_size() {
        // Ten-billion-riyal amounts in every money column, 7-digit entry ids,
        // a 13-character code: columns widen, nothing shrinks.
        let big = 999_999_999_999; // 9,999,999,999.99
        let statement = statement_like(vec![
            statement_row("1234567", big, -big, -big, RowStyle::Normal),
            statement_row("9999999", big, big, big, RowStyle::Total),
        ]);
        let tb = trial_balance_like(vec![
            tb_row("1-01-001-0001", big, -big, RowStyle::Normal, 0),
            tb_row("1100-حسن", big, big, RowStyle::Total, 0),
        ]);
        let d = doc(vec![statement, tb]);
        for lang in [Lang::Ar, Lang::En] {
            assert_ltr_cells_fit(&d, lang);
            let sizes = ltr_sizes(&d, lang);
            assert!(
                sizes.iter().all(|&z| z == TABLE_SIZE),
                "{lang:?}: {sizes:?}"
            );
        }
    }

    #[test]
    fn report_extremes_fit_slightly_smaller() {
        // The widest values the converters can produce: i64 amounts in every
        // money column of a bold row, a 19-digit entry id, a 32-character
        // Arabic code. They fit, drawn at most a little smaller.
        let mut statement = statement_extremes();
        statement.rows.push(statement_row(
            &i64::MAX.to_string(),
            i64::MIN,
            i64::MIN,
            i64::MIN,
            RowStyle::Total,
        ));
        let d = doc(vec![statement, trial_balance_extremes()]);
        for lang in [Lang::Ar, Lang::En] {
            assert_ltr_cells_fit(&d, lang);
            let sizes = ltr_sizes(&d, lang);
            assert!(sizes.iter().all(|&z| z >= 8.0), "{lang:?}: {sizes:?}");
        }
    }

    #[test]
    fn too_many_wide_columns_shrink_the_cells_instead_of_overflowing() {
        let mut columns = vec![col("البيان", ColumnKind::Text, 3)];
        let mut cells = vec![Cell::Text("سطر".into())];
        for _ in 0..6 {
            columns.push(col("مبلغ", ColumnKind::Money, 1));
            cells.push(Cell::Money(i64::MIN));
        }
        let s = Section {
            heading: None,
            columns,
            rows: vec![plain(cells, RowStyle::Total, 0)],
        };
        let d = doc(vec![s]);
        for lang in [Lang::Ar, Lang::En] {
            assert_ltr_cells_fit(&d, lang);
            let sizes = ltr_sizes(&d, lang);
            assert!(
                sizes.iter().all(|z| (MIN_LTR_SIZE..TABLE_SIZE).contains(z)),
                "{lang:?}: {sizes:?}"
            );
            // The text column keeps the room it needs.
            let p = prepare(&d, lang);
            assert!(p.sections[0].cols[0].1 >= 2.0 * CELL_PAD + MIN_TEXT_W - EPS);
        }
    }

    #[test]
    fn column_minimums_take_width_from_the_other_columns() {
        let s = section("x", 0); // weights 1, 3, 1, 2
        // Column 0 needs 150 instead of its share of 500 / 7.
        let cols = column_layout(&s, Lang::En, 500.0, &[150.0, 0.0, 0.0, 0.0]);
        assert!((cols[0].1 - 150.0).abs() < EPS);
        let rest = 350.0;
        for (i, w) in [(1, 3.0), (2, 1.0), (3, 2.0)] {
            assert!((cols[i].1 - rest * w / 6.0).abs() < EPS, "{cols:?}");
        }
        // A minimum below the share changes nothing.
        let plain = column_layout(&s, Lang::En, 500.0, &[]);
        assert_eq!(column_layout(&s, Lang::En, 500.0, &[10.0; 4]), plain);
        // Fixing one column can push another below its minimum in turn.
        let cols = column_layout(&s, Lang::Ar, 500.0, &[300.0, 0.0, 60.0, 0.0]);
        assert!((cols[0].1 - 300.0).abs() < EPS && (cols[2].1 - 60.0).abs() < EPS);
        assert!((cols.iter().map(|c| c.1).sum::<f32>() - 500.0).abs() < EPS);
        // Minimums above the width: the text column keeps its own, the others
        // share the rest by their minimums.
        let cols = column_layout(&s, Lang::En, 500.0, &[400.0, 100.0, 200.0, 0.0]);
        assert!((cols[1].1 - 100.0).abs() < EPS);
        assert!((cols[0].1 - 400.0 * 400.0 / 600.0).abs() < EPS, "{cols:?}");
        assert!((cols[2].1 - 200.0 * 400.0 / 600.0).abs() < EPS);
        assert!((cols.iter().map(|c| c.1).sum::<f32>() - 500.0).abs() < EPS);
    }

    #[test]
    fn ordinary_tables_keep_their_proportional_columns() {
        // Nothing is too wide: the weights alone decide the widths.
        let d = doc(vec![section("القيود", 20)]);
        for lang in [Lang::Ar, Lang::En] {
            let p = prepare(&d, lang);
            assert_eq!(
                p.sections[0].cols,
                column_layout(&d.sections[0], lang, CONTENT_W, &[0.0; 4])
            );
            assert_ltr_cells_fit(&d, lang);
        }
    }

    // ---- work budget ----

    fn memo_statement(rows: usize, memo: &str) -> ReportDoc {
        let rows = (0..rows)
            .map(|i| {
                plain(
                    vec![
                        Cell::Date("2026-03-05".into()),
                        Cell::Code(i.to_string()),
                        Cell::Text(memo.into()),
                        Cell::Money(i as i64 * 100),
                        Cell::Money(0),
                        Cell::Money(i as i64 * 101),
                    ],
                    RowStyle::Normal,
                    0,
                )
            })
            .collect();
        doc(vec![statement_like(rows)])
    }

    #[test]
    fn a_huge_statement_is_refused_quickly() {
        // 20,000 rows (the server's row cap) of 500-character memos without
        // a space took minutes to lay out; it is refused before any layout.
        for memo in ["ق".repeat(500), "x".repeat(500), "كلمة ".repeat(100)] {
            let d = memo_statement(20_000, &memo);
            let started = std::time::Instant::now();
            let result = render_pdf(&d, Lang::Ar);
            let took = started.elapsed();
            assert!(
                matches!(result, Err(ExportError::TooLarge(_))),
                "{:?}",
                result.map(|pdf| pdf.len())
            );
            assert!(took < std::time::Duration::from_secs(2), "took {took:?}");
        }
    }

    #[test]
    fn an_ordinary_20000_row_ledger_is_within_the_budget() {
        let memo: String = "سداد فاتورة الكهرباء لشهر مارس Electricity bill INV-2026-0042 "
            .chars()
            .cycle()
            .take(120)
            .collect();
        let d = memo_statement(20_000, &memo);
        assert!(check_text_budget(&d, MAX_PDF_TEXT_CHARS).is_ok());
        // ... with room to spare.
        assert!(check_text_budget(&d, MAX_PDF_TEXT_CHARS / 3 * 2).is_ok());
    }

    #[test]
    fn the_budget_counts_every_text_the_pdf_lays_out() {
        let mut d = doc(vec![section("قسم", 2)]);
        d.sections[0].rows[0].cells[3] = Cell::Money(i64::MIN); // not counted
        let count = |d: &ReportDoc| {
            let mut n = 0;
            while check_text_budget(d, n).is_err() {
                n += 1;
            }
            n
        };
        let base = count(&d);
        // title + meta + heading + headers + code, text and date cells
        let expect = "ميزان المراجعة".chars().count()
            + d.meta
                .iter()
                .map(|(l, v)| l.chars().count() + v.chars().count())
                .sum::<usize>()
            + "قسم".chars().count()
            + d.sections[0]
                .columns
                .iter()
                .map(|c| c.header.chars().count())
                .sum::<usize>()
            + d.sections[0]
                .rows
                .iter()
                .flat_map(|r| &r.cells)
                .map(|c| match c {
                    Cell::Text(t) | Cell::Code(t) | Cell::Date(t) => t.chars().count(),
                    _ => 0,
                })
                .sum::<usize>();
        assert_eq!(base, expect);
        assert!(matches!(
            check_text_budget(&d, base - 1),
            Err(ExportError::TooLarge(_))
        ));
        d.sections[0].rows[1].cells[1] = Cell::Text("ab".into());
        assert!(count(&d) < base);
    }

    // ---- code and date cells ----

    #[test]
    fn arabic_letters_in_a_code_keep_their_reading_order() {
        for weight in [Weight::Regular, Weight::Bold] {
            let line = layout_ltr_cell(&Cell::Code("1100-حسن".into()), weight).unwrap();
            let runs: Vec<(&str, bool)> =
                line.runs.iter().map(|r| (r.text.as_str(), r.rtl)).collect();
            // Left to right: the digits and the hyphen, then the Arabic run.
            assert_eq!(runs, [("1100-", false), ("حسن", true)], "{weight:?}");
            // The Arabic run is shaped right to left: the same glyphs, in the
            // same visual order, as the word on its own in Arabic text.
            let word = layout_line("حسن", weight, TABLE_SIZE, true);
            let ids = |r: &crate::text::Run| r.glyphs.iter().map(|g| g.id).collect::<Vec<_>>();
            assert_eq!(ids(&line.runs[1]), ids(&word.runs[0]), "{weight:?}");
            let plain = layout_line("1100-حسن", weight, TABLE_SIZE, false);
            assert!((line.width - plain.width).abs() < EPS);
        }
    }

    #[test]
    fn codes_starting_with_arabic_get_no_minus_sign() {
        for (code, digits, arabic_part) in [("ص-001", "001", "ص-"), ("حسن-1100", "1100", "حسن-")]
        {
            let line = layout_ltr_cell(&Cell::Code(code.into()), Weight::Regular).unwrap();
            let runs: Vec<(&str, bool)> =
                line.runs.iter().map(|r| (r.text.as_str(), r.rtl)).collect();
            assert!(
                runs.iter().all(|(t, _)| !t.starts_with('-')),
                "{code}: {runs:?}"
            );
            // Plain bidi with an LTR base: the whole code is one RTL phrase.
            // Left to right: the digits, then the Arabic run whose logical
            // trailing hyphen is drawn on its left, between the two parts.
            assert_eq!(runs, [(digits, false), (arabic_part, true)], "{code}");
        }
        // Signed tokens are kept in text: a negative amount after Arabic.
        let text = layout_line("مبلغ -1,234.50", Weight::Regular, TABLE_SIZE, false);
        assert!(text.runs.iter().any(|r| r.text == "-1,234.50" && !r.rtl));
    }

    #[test]
    fn ascii_codes_and_dates_are_unchanged() {
        for code in [
            "1100",
            "1-01-001-0001",
            "A-100",
            "INV/2026/7",
            "9223372036854775807",
        ] {
            let cell = layout_ltr_cell(&Cell::Code(code.into()), Weight::Regular).unwrap();
            assert_eq!(
                cell,
                layout_ltr(code, Weight::Regular, TABLE_SIZE),
                "{code}"
            );
        }
        let date = layout_ltr_cell(&Cell::Date("2026-11-30".into()), Weight::Bold).unwrap();
        assert_eq!(date, layout_ltr("2026-11-30", Weight::Bold, TABLE_SIZE));
    }

    #[test]
    fn render_arabic_meta_date() {
        let mut d = doc(vec![section("x", 1)]);
        d.meta.push(("حتى تاريخ".into(), "2026-11-30".into()));
        let pdf = render_pdf(&d, Lang::Ar).unwrap();
        assert_eq!(page_count(&pdf), plan(&d, Lang::Ar).unwrap().len());
    }
}
