//! Arabic-aware text engine: sanitizing, bidi, shaping and wrapping.
//!
//! Renderer-independent: produces glyph runs (in em) laid out in visual
//! order, which the PDF renderer draws and the wrapper measures. Measuring
//! and drawing share the same shaping routine so wrap widths are truthful.

use std::ops::Range;
use std::sync::OnceLock;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use rustybuzz::{Direction, Face, Script, ShapePlan, UnicodeBuffer, script};
use unicode_bidi::{BidiInfo, Level};

static REGULAR_TTF: &[u8] = include_bytes!("../assets/fonts/IBMPlexSansArabic-Regular.ttf");
static BOLD_TTF: &[u8] = include_bytes!("../assets/fonts/IBMPlexSansArabic-Bold.ttf");

/// Font weight of the embedded IBM Plex Sans Arabic family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Weight {
    Regular,
    Bold,
}

/// Raw TTF bytes of the embedded font for `w`.
pub(crate) fn font_bytes(w: Weight) -> &'static [u8] {
    match w {
        Weight::Regular => REGULAR_TTF,
        Weight::Bold => BOLD_TTF,
    }
}

fn face(w: Weight) -> &'static Face<'static> {
    static REGULAR: OnceLock<Face<'static>> = OnceLock::new();
    static BOLD: OnceLock<Face<'static>> = OnceLock::new();
    let cell = match w {
        Weight::Regular => &REGULAR,
        Weight::Bold => &BOLD,
    };
    cell.get_or_init(|| {
        Face::from_slice(font_bytes(w), 0).expect("embedded font is a valid TrueType face")
    })
}

/// Make untrusted text safe and predictable for layout:
/// bidi embeddings/overrides/isolates (U+202A–U+202E, U+2066–U+2069) are
/// removed; control characters, U+2028/U+2029/U+0085 and any other Unicode
/// whitespace become a space; runs of spaces collapse to one; the result is
/// trimmed. Joiners (ZWNJ/ZWJ) and LRM/RLM are kept.
pub(crate) fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for c in text.chars() {
        if matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}') {
            continue;
        }
        let blank = c.is_control()
            || c.is_whitespace()
            || matches!(c, '\u{2028}' | '\u{2029}' | '\u{0085}');
        if blank {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(c);
    }
    out
}

/// One shaped glyph. Metrics are in em; `range` is the byte range of the
/// source text inside its [`Run::text`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Glyph {
    pub id: u32,
    pub advance: f32,
    pub x_offset: f32,
    pub y_offset: f32,
    pub range: Range<usize>,
}

/// A directional run of text with its glyphs (glyphs in visual order).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Run {
    pub text: String,
    pub rtl: bool,
    pub glyphs: Vec<Glyph>,
}

/// A laid-out line: `runs` in visual order left→right, `width` in points at
/// font `size` (points).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Line {
    pub runs: Vec<Run>,
    pub width: f32,
    pub size: f32,
}

impl Line {
    fn empty(size: f32) -> Self {
        Line {
            runs: Vec::new(),
            width: 0.0,
            size,
        }
    }

    fn from_runs(runs: Vec<Run>, size: f32) -> Self {
        let width = runs
            .iter()
            .flat_map(|r| &r.glyphs)
            .map(|g| g.advance * size)
            .sum();
        Line { runs, width, size }
    }

    /// Scale the font down so the line is at most `max_width` wide, but not
    /// below `min_size`. Glyph metrics are in em, so only the size and the
    /// width change.
    pub(crate) fn shrink_to(&mut self, max_width: f32, min_size: f32) {
        if self.width <= max_width || self.width <= 0.0 {
            return;
        }
        let size = (self.size * max_width.max(0.0) / self.width).max(min_size);
        if size < self.size {
            self.width *= size / self.size;
            self.size = size;
        }
    }
}

/// The shaping plan for `weight`, `dir` and `script` (`UNKNOWN`: the buffer
/// guessed no script), built once per thread. Building a plan is far more
/// expensive than shaping a short run, and every run of a report would
/// otherwise build its own. The plan is the one [`rustybuzz::shape`] builds
/// for such a buffer (no language, no features), so the glyphs are the same.
fn shape_plan(weight: Weight, dir: Direction, script: Script) -> Rc<ShapePlan> {
    thread_local! {
        static PLANS: RefCell<HashMap<(bool, bool, Script), Rc<ShapePlan>>> =
            RefCell::new(HashMap::new());
    }
    let key = (
        weight == Weight::Bold,
        dir == Direction::RightToLeft,
        script,
    );
    PLANS.with(|plans| {
        Rc::clone(plans.borrow_mut().entry(key).or_insert_with(|| {
            let script = (script != script::UNKNOWN).then_some(script);
            Rc::new(ShapePlan::new(face(weight), dir, script, None, &[]))
        }))
    })
}

/// Shape one directional run with rustybuzz. Glyph byte ranges are
/// relative to `text`; a character the font lacks yields glyph 0.
fn shape(text: &str, weight: Weight, rtl: bool) -> Run {
    #[cfg(test)]
    tests::SHAPED_BYTES.with(|n| n.set(n.get() + text.len()));
    let face = face(weight);
    let upem = (face.units_per_em() as f32).max(1.0);
    let dir = if rtl {
        Direction::RightToLeft
    } else {
        Direction::LeftToRight
    };
    let mut buf = UnicodeBuffer::new();
    buf.push_str(text);
    buf.set_direction(dir);
    buf.guess_segment_properties();
    buf.set_direction(dir);
    let plan = shape_plan(weight, dir, buf.script());
    let out = rustybuzz::shape_with_plan(face, &plan, buf);
    let infos = out.glyph_infos();
    let positions = out.glyph_positions();

    // Cluster starts plus the end of the text: each glyph covers from its
    // cluster start to the next distinct cluster start.
    let mut bounds: Vec<usize> = infos.iter().map(|i| i.cluster as usize).collect();
    bounds.push(text.len());
    bounds.sort_unstable();
    bounds.dedup();

    let glyphs = infos
        .iter()
        .zip(positions)
        .map(|(info, pos)| {
            let start = info.cluster as usize;
            let end = match bounds.binary_search(&start) {
                Ok(i) => bounds.get(i + 1).copied().unwrap_or(text.len()),
                Err(_) => text.len(),
            };
            Glyph {
                id: info.glyph_id,
                advance: pos.x_advance as f32 / upem,
                x_offset: pos.x_offset as f32 / upem,
                y_offset: pos.y_offset as f32 / upem,
                range: start..end,
            }
        })
        .collect();
    Run {
        text: text.to_string(),
        rtl,
        glyphs,
    }
}

/// Byte ranges of number tokens in `s`: when `signed`, an optional leading
/// `-`/`+` (not right after an ASCII letter or digit), then ASCII digits,
/// and more digit groups joined by one of `, . / : -` (e.g. `2026-11-30`,
/// `-1,234.50`, `12:30`, `05/01/2026`). Ascending and non-overlapping.
fn number_tokens(s: &str, signed: bool) -> Vec<Range<usize>> {
    let allow_sign = signed;
    let b = s.as_bytes();
    let digits_end = |mut j: usize| {
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        j
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let mut j = i;
        let signed = allow_sign
            && matches!(b[j], b'-' | b'+')
            && b.get(j + 1).is_some_and(u8::is_ascii_digit)
            && (j == 0 || !b[j - 1].is_ascii_alphanumeric());
        if signed {
            j += 1;
        }
        if !b[j].is_ascii_digit() {
            i += 1;
            continue;
        }
        j = digits_end(j);
        while j + 1 < b.len()
            && matches!(b[j], b',' | b'.' | b'/' | b':' | b'-')
            && b[j + 1].is_ascii_digit()
        {
            j = digits_end(j + 1);
        }
        out.push(i..j);
        i = j;
    }
    out
}

/// A copy of `text` for bidi analysis where every token is one `0`, so the
/// algorithm sees each number as a single unit that behaves like a number
/// towards its neighbours. Also returns, for every byte offset of the copy
/// (and its end), the matching offset in `text`.
fn bidi_copy(text: &str, tokens: &[Range<usize>]) -> (String, Vec<usize>) {
    let mut copy = String::with_capacity(text.len());
    let mut orig_of = Vec::with_capacity(text.len() + 1);
    let mut pos = 0;
    for t in tokens {
        copy.push_str(&text[pos..t.start]);
        orig_of.extend(pos..t.start);
        copy.push('0');
        orig_of.push(t.start);
        pos = t.end;
    }
    copy.push_str(&text[pos..]);
    orig_of.extend(pos..text.len());
    orig_of.push(text.len());
    (copy, orig_of)
}

/// Shape `range` of `text` as one visual run. Number tokens are always
/// shaped left to right; inside an RTL run the pieces go in reverse order.
fn push_runs(
    runs: &mut Vec<Run>,
    text: &str,
    range: Range<usize>,
    rtl: bool,
    tokens: &[Range<usize>],
    weight: Weight,
) {
    if !rtl {
        runs.push(shape(&text[range], weight, false));
        return;
    }
    let mut pieces: Vec<(Range<usize>, bool)> = Vec::new();
    let mut pos = range.start;
    for t in tokens
        .iter()
        .filter(|t| t.start >= range.start && t.end <= range.end)
    {
        pieces.push((pos..t.start, true));
        pieces.push((t.clone(), false));
        pos = t.end;
    }
    pieces.push((pos..range.end, true));
    for (r, piece_rtl) in pieces.into_iter().rev() {
        if !r.is_empty() {
            runs.push(shape(&text[r], weight, piece_rtl));
        }
    }
}

/// Lay out one line of (sanitized) text with the Unicode bidi algorithm at
/// the given paragraph direction, shaping each directional run. Number
/// tokens (dates, amounts, times) are kept whole and shown left to right
/// with their sign first, wherever they stand in the paragraph.
pub(crate) fn layout_line(text: &str, weight: Weight, size: f32, rtl_paragraph: bool) -> Line {
    layout_bidi(text, weight, size, rtl_paragraph, true)
}

/// Lay out a code or a date: bidi with a left-to-right base, number tokens
/// kept whole, but a hyphen is never taken as a sign (in `ص-001` it
/// separates the parts, so the code reads `001-ص` visually, as plain bidi
/// gives).
pub(crate) fn layout_code(text: &str, weight: Weight, size: f32) -> Line {
    layout_bidi(text, weight, size, false, false)
}

fn layout_bidi(text: &str, weight: Weight, size: f32, rtl_paragraph: bool, signed: bool) -> Line {
    let text = sanitize(text);
    if text.is_empty() {
        return Line::empty(size);
    }
    let level = if rtl_paragraph {
        Level::rtl()
    } else {
        Level::ltr()
    };
    let tokens = number_tokens(&text, signed);
    let (copy, orig_of) = bidi_copy(&text, &tokens);
    let info = BidiInfo::new(&copy, Some(level));
    let mut runs = Vec::new();
    for para in &info.paragraphs {
        let (levels, visual) = info.visual_runs(para, para.range.clone());
        for range in visual {
            if range.is_empty() {
                continue;
            }
            let rtl = levels[range.start].is_rtl();
            let orig = orig_of[range.start]..orig_of[range.end];
            push_runs(&mut runs, &text, orig, rtl, &tokens, weight);
        }
    }
    Line::from_runs(runs, size)
}

/// Lay out text as one left-to-right run without bidi analysis — for
/// formatted amounts, whose character order (sign first) must never change.
pub(crate) fn layout_ltr(text: &str, weight: Weight, size: f32) -> Line {
    let text = sanitize(text);
    if text.is_empty() {
        return Line::empty(size);
    }
    Line::from_runs(vec![shape(&text, weight, false)], size)
}

/// Characters a line break must never precede: combining marks of the
/// common scripts (Latin, Arabic incl. harakat and Quranic marks), joiners,
/// variation selectors and emoji skin-tone modifiers.
fn is_combining(c: char) -> bool {
    matches!(c,
        '\u{0300}'..='\u{036F}'
        | '\u{0483}'..='\u{0489}'
        | '\u{0591}'..='\u{05BD}'
        | '\u{0610}'..='\u{061A}'
        | '\u{064B}'..='\u{065F}'
        | '\u{0670}'
        | '\u{06D6}'..='\u{06ED}'
        | '\u{08D3}'..='\u{08FF}'
        | '\u{1AB0}'..='\u{1AFF}'
        | '\u{1DC0}'..='\u{1DFF}'
        | '\u{200C}'..='\u{200D}'
        | '\u{20D0}'..='\u{20FF}'
        | '\u{FE00}'..='\u{FE0F}'
        | '\u{FE20}'..='\u{FE2F}'
        | '\u{1F3FB}'..='\u{1F3FF}'
        | '\u{E0100}'..='\u{E01EF}')
}

/// Byte offsets inside `s` where a break is allowed (never 0, never before a
/// combining mark), ascending.
fn break_points(s: &str) -> impl Iterator<Item = usize> + '_ {
    s.char_indices()
        .skip(1)
        .filter(|&(_, c)| !is_combining(c))
        .map(|(i, _)| i)
}

/// Remove the last character cluster (a base plus its trailing marks).
fn pop_cluster(s: &mut String) {
    while let Some(c) = s.pop() {
        if !is_combining(c) {
            break;
        }
    }
}

/// Width in points of `text` laid out on its own (as [`layout_line`]).
fn measure(text: &str, weight: Weight, size: f32, rtl_paragraph: bool) -> f32 {
    layout_line(text, weight, size, rtl_paragraph).width
}

/// Width in points of one space at `size`.
fn space_width(weight: Weight, size: f32) -> f32 {
    shape(" ", weight, false)
        .glyphs
        .iter()
        .map(|g| g.advance * size)
        .sum()
}

/// Cut `word`, which is wider than `max_width`, into pieces between
/// characters (never before a combining mark): every piece but the last is
/// the longest that fits `max_width` (or one cluster, so a cut always makes
/// progress); the last piece is whatever remains. Each piece comes with its
/// laid-out line.
///
/// The word is shaped once to estimate piece widths from its glyph
/// advances; each estimate is then checked by laying out the piece itself
/// (joining forms change at a cut) and moved one break point at a time until
/// it is exact, so the work stays proportional to the word's length.
fn split_word(
    word: &str,
    weight: Weight,
    size: f32,
    max_width: f32,
    rtl_paragraph: bool,
) -> Vec<(&str, Line)> {
    let breaks: Vec<usize> = break_points(word).chain([word.len()]).collect();
    // (byte offset where a glyph's cluster starts, its advance in points)
    let mut glyphs: Vec<(usize, f32)> = shape(word, weight, false)
        .glyphs
        .iter()
        .map(|g| (g.range.start, g.advance * size))
        .collect();
    glyphs.sort_by_key(|&(start, _)| start);
    let layout = |from: usize, to: usize| layout_line(&word[from..to], weight, size, rtl_paragraph);

    let mut pieces = Vec::new();
    let mut from = 0; // byte offset where the current piece starts
    let mut next = 0; // index of the first break point after `from`
    let mut glyph = 0; // first glyph at or after `from`
    while from < word.len() {
        // Estimate: the last break point whose glyph advances still fit.
        let mut width = 0.0;
        let mut g = glyph;
        let mut i = next;
        for (k, &bp) in breaks.iter().enumerate().skip(next) {
            while g < glyphs.len() && glyphs[g].0 < bp {
                width += glyphs[g].1;
                g += 1;
            }
            if width > max_width {
                break;
            }
            i = k;
        }
        // Check it, and move it until it is the last break point that fits.
        let mut line = layout(from, breaks[i]);
        if line.width <= max_width {
            while i + 1 < breaks.len() {
                let longer = layout(from, breaks[i + 1]);
                if longer.width > max_width {
                    break;
                }
                i += 1;
                line = longer;
            }
        } else {
            while i > next {
                i -= 1;
                line = layout(from, breaks[i]);
                if line.width <= max_width {
                    break;
                }
            }
        }
        pieces.push((&word[from..breaks[i]], line));
        from = breaks[i];
        next = i + 1;
        while glyph < glyphs.len() && glyphs[glyph].0 < from {
            glyph += 1;
        }
    }
    pieces
}

/// One wrapped line: its text (logical order) and, when the wrapper already
/// laid it out to measure it, that layout.
struct Wrapped {
    text: String,
    line: Option<Line>,
}

/// The lines of [`wrap`].
///
/// Every word is laid out once and line widths are sums of word widths and
/// spaces (a space breaks Arabic joining, so a word's glyphs do not depend
/// on its neighbours); only a word wider than a line is cut, see
/// [`split_word`]. The work is proportional to the length of the text.
fn wrap_parts(
    text: &str,
    weight: Weight,
    size: f32,
    max_width: f32,
    rtl_paragraph: bool,
    max_lines: usize,
) -> Vec<Wrapped> {
    let clean = sanitize(text);
    if clean.is_empty() {
        return vec![Wrapped {
            text: String::new(),
            line: None,
        }];
    }
    let max_lines = max_lines.max(1);
    let space = space_width(weight, size);

    let mut lines: Vec<Wrapped> = Vec::new();
    let mut cur = String::new();
    let mut cur_w = 0.0;
    // The layout of `cur` while it is exactly the last piece of a split word.
    let mut cur_line: Option<Line> = None;
    for word in clean.split(' ') {
        if lines.len() > max_lines {
            break;
        }
        let word_w = measure(word, weight, size, rtl_paragraph);
        if !cur.is_empty() && cur_w + space + word_w <= max_width {
            cur.push(' ');
            cur.push_str(word);
            cur_w += space + word_w;
            cur_line = None;
            continue;
        }
        if !cur.is_empty() {
            lines.push(Wrapped {
                text: std::mem::take(&mut cur),
                line: cur_line.take(),
            });
        }
        if word_w <= max_width {
            cur.push_str(word);
            cur_w = word_w;
            continue;
        }
        // The word alone is too wide: split it between characters.
        let mut pieces = split_word(word, weight, size, max_width, rtl_paragraph);
        if let Some((last, last_line)) = pieces.pop() {
            lines.extend(pieces.into_iter().map(|(piece, line)| Wrapped {
                text: piece.to_string(),
                line: Some(line),
            }));
            cur.push_str(last);
            cur_w = last_line.width;
            cur_line = Some(last_line);
        }
    }
    if !cur.is_empty() {
        lines.push(Wrapped {
            text: cur,
            line: cur_line,
        });
    }

    if lines.len() > max_lines {
        lines.truncate(max_lines);
        let mut base = lines.pop().map(|w| w.text).unwrap_or_default();
        loop {
            let trimmed_len = base.trim_end().len();
            base.truncate(trimmed_len);
            let candidate = format!("{base}…");
            let line = layout_line(&candidate, weight, size, rtl_paragraph);
            if base.is_empty() || line.width <= max_width {
                lines.push(Wrapped {
                    text: candidate,
                    line: Some(line),
                });
                break;
            }
            pop_cluster(&mut base);
        }
    }
    lines
}

/// Greedy word wrap on measured width. Each line is laid out on its own with
/// [`layout_line`]. A word wider than `max_width` is split between characters
/// (never before a combining mark). If more than `max_lines` lines are needed,
/// the last kept line ends with `…` and still fits. Empty or blank text gives
/// exactly one empty line.
pub(crate) fn wrap(
    text: &str,
    weight: Weight,
    size: f32,
    max_width: f32,
    rtl_paragraph: bool,
    max_lines: usize,
) -> Vec<Line> {
    wrap_parts(text, weight, size, max_width, rtl_paragraph, max_lines)
        .into_iter()
        .map(|w| {
            w.line
                .unwrap_or_else(|| layout_line(&w.text, weight, size, rtl_paragraph))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f32 = 0.01;

    thread_local! {
        /// Bytes of text shaped on this thread (tests measure layout work).
        pub(super) static SHAPED_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// The text of each line of [`wrap`].
    fn wrap_texts(
        text: &str,
        weight: Weight,
        size: f32,
        max_width: f32,
        rtl: bool,
        max_lines: usize,
    ) -> Vec<String> {
        wrap_parts(text, weight, size, max_width, rtl, max_lines)
            .into_iter()
            .map(|w| w.text)
            .collect()
    }

    /// Bytes of text shaped while `f` runs.
    fn shaped_bytes(f: impl FnOnce()) -> usize {
        let before = SHAPED_BYTES.with(std::cell::Cell::get);
        f();
        SHAPED_BYTES.with(std::cell::Cell::get) - before
    }

    #[test]
    fn a_line_is_as_wide_as_its_words_and_spaces() {
        // What wrap relies on to add up widths instead of laying out every
        // candidate line: exact for Arabic text with numbers and marks.
        let exact = [
            arabic_memo(),
            "دفعة INV-2026-0042 بمبلغ -1,234.50 (نقدًا) بتاريخ 2026-03-05 لا لأ".into(),
            "مُحَاسَبَةٌ \u{1F600} 漢字 test ﻻ ـــ ، ؛ ؟ 12:30 05/01/2026".into(),
        ];
        // Kerning across a direction change (Latin punctuation in an Arabic
        // paragraph) makes the sum differ by a fraction of a point per word.
        let close = "Total — الأصول: Trial balance, AV Te «quoted» \"Paid\" (Ref) T, Y. F. «T»";
        let gap = |text: &str, weight: Weight, rtl: bool| {
            let words: Vec<&str> = text.split(' ').collect();
            let sum: f32 = words
                .iter()
                .map(|w| measure(w, weight, 9.0, rtl))
                .sum::<f32>()
                + space_width(weight, 9.0) * (words.len() - 1) as f32;
            (sum - measure(text, weight, 9.0, rtl)).abs()
        };
        for weight in [Weight::Regular, Weight::Bold] {
            for rtl in [true, false] {
                for text in &exact {
                    assert!(
                        gap(text, weight, rtl) < EPS,
                        "{weight:?} rtl={rtl}: {text:?}"
                    );
                }
                let words = close.split(' ').count() as f32;
                assert!(
                    gap(close, weight, rtl) < 0.3 * words,
                    "{weight:?} rtl={rtl}"
                );
            }
        }
    }

    #[test]
    fn wrapped_mixed_punctuation_stays_inside_the_cell_padding() {
        let text =
            "Total — الأصول: Trial balance, AV Te «quoted» \"Paid\" (Ref) T, Y. F. «T» ".repeat(6);
        for width in [40.0, 90.0, 200.0] {
            for rtl in [true, false] {
                for line in wrap(&text, Weight::Bold, 9.0, width, rtl, usize::MAX) {
                    // Less than the 3pt cell padding of the PDF tables.
                    assert!(line.width <= width + 1.0, "{} > {width}", line.width);
                }
            }
        }
    }

    #[test]
    fn wrapping_shapes_each_byte_a_bounded_number_of_times() {
        let spaced: String = "دفعة من العميل محمد عن فاتورة رقم 1234 بتاريخ 2026-03-05 "
            .repeat(9)
            .chars()
            .take(500)
            .collect();
        let cases = [
            ("ق".repeat(500), true),
            ("x".repeat(500), false),
            ("ب".repeat(250) + &"x".repeat(250), true),
            ("مُحَاسَبَةٌ".repeat(40), true),
            (arabic_memo(), true),
            (spaced.clone(), true),
            (spaced, false),
        ];
        for (text, rtl) in cases {
            for width in [30.0, 60.0, 180.0] {
                let n = shaped_bytes(|| {
                    wrap(&text, Weight::Regular, 9.0, width, rtl, usize::MAX);
                });
                // About 4x for an unbroken word (shaped once whole, each
                // piece checked and kept), 2x for words; it was over 40x.
                assert!(
                    n <= 6 * text.len(),
                    "{width}pt: {n} bytes shaped for {} bytes of {:?}…",
                    text.len(),
                    text.chars().take(12).collect::<String>()
                );
            }
        }
    }

    // ---- sanitize ----

    #[test]
    fn sanitize_removes_bidi_overrides() {
        assert_eq!(sanitize("a\u{202E}123\u{202C}b"), "a123b");
    }

    #[test]
    fn sanitize_controls_become_spaces() {
        assert_eq!(sanitize("x\r\ny\tz"), "x y z");
    }

    #[test]
    fn sanitize_collapses_and_trims() {
        assert_eq!(sanitize("  a   b "), "a b");
    }

    #[test]
    fn sanitize_removes_isolates_and_embeddings() {
        assert_eq!(sanitize("a\u{2066}b\u{2069}c\u{202A}d"), "abcd");
        assert_eq!(sanitize("\u{2067}\u{2068}\u{202B}\u{202D}x"), "x");
    }

    #[test]
    fn sanitize_line_separators_become_spaces() {
        assert_eq!(sanitize("a\u{2028}b\u{2029}c\u{0085}d"), "a b c d");
    }

    #[test]
    fn sanitize_keeps_joiners_and_marks() {
        let s = "a\u{200C}b\u{200D}c\u{200E}d\u{200F}e";
        assert_eq!(sanitize(s), s);
    }

    // ---- fonts ----

    #[test]
    fn fonts_are_embedded_and_distinct() {
        let r = font_bytes(Weight::Regular);
        let b = font_bytes(Weight::Bold);
        assert!(r.len() > 10_000 && b.len() > 10_000);
        assert_ne!(r, b);
    }

    // ---- layout_line ----

    #[test]
    fn rtl_paragraph_with_latin_and_number() {
        let line = layout_line("ميزان Trial 123", Weight::Regular, 10.0, true);
        assert_eq!(line.runs.len(), 2, "{:?}", line.runs);
        assert!(!line.runs[0].rtl);
        assert_eq!(line.runs[0].text, "Trial 123");
        assert!(line.runs[1].rtl);
        assert_eq!(line.runs[1].text.trim(), "ميزان");
        assert!(line.width > 0.0);
    }

    #[test]
    fn ltr_paragraph_with_arabic_tail() {
        let line = layout_line("Total — الأصول", Weight::Regular, 10.0, false);
        assert!(line.runs.len() >= 2);
        let first = &line.runs[0];
        assert!(!first.rtl);
        assert!(first.text.starts_with("Total"));
        assert!(line.runs.last().unwrap().rtl);
    }

    #[test]
    fn lam_alef_ligature_is_one_glyph() {
        let line = layout_line("لا", Weight::Regular, 10.0, true);
        let glyphs: usize = line.runs.iter().map(|r| r.glyphs.len()).sum();
        assert_eq!(glyphs, 1);
        assert_ne!(line.runs[0].glyphs[0].id, 0);
    }

    #[test]
    fn glyph_ranges_cover_run_text() {
        let line = layout_line("ميزان Trial 123 لا", Weight::Regular, 10.0, true);
        for run in &line.runs {
            for g in &run.glyphs {
                assert!(g.range.start < g.range.end && g.range.end <= run.text.len());
                assert!(run.text.is_char_boundary(g.range.start));
                assert!(run.text.is_char_boundary(g.range.end));
            }
        }
    }

    #[test]
    fn width_is_sum_of_advances_times_size() {
        let line = layout_line("Total — الأصول", Weight::Bold, 12.0, false);
        let sum: f32 = line
            .runs
            .iter()
            .flat_map(|r| &r.glyphs)
            .map(|g| g.advance * 12.0)
            .sum();
        assert!((line.width - sum).abs() < EPS);
    }

    #[test]
    fn layout_line_sanitizes() {
        let a = layout_line("  a\u{202E}b  ", Weight::Regular, 10.0, false);
        assert_eq!(a.runs.len(), 1);
        assert_eq!(a.runs[0].text, "ab");
    }

    #[test]
    fn empty_layout_has_no_runs() {
        let l = layout_line("   ", Weight::Regular, 10.0, true);
        assert!(l.runs.is_empty());
        assert_eq!(l.width, 0.0);
    }

    // ---- number tokens inside RTL/LTR text ----

    /// The run (visual order) whose text contains `needle`, if any.
    fn run_with<'a>(line: &'a Line, needle: &str) -> Option<&'a Run> {
        line.runs.iter().find(|r| r.text.contains(needle))
    }

    fn assert_ltr_token(text: &str, token: &str) {
        let line = layout_line(text, Weight::Regular, 9.0, true);
        let run = run_with(&line, token).unwrap_or_else(|| {
            panic!(
                "{text:?}: no run contains {token:?}: {:?}",
                line.runs
                    .iter()
                    .map(|r| (&r.text, r.rtl))
                    .collect::<Vec<_>>()
            )
        });
        assert!(!run.rtl, "{text:?}: token run is RTL: {:?}", run.text);
    }

    #[test]
    fn number_token_boundaries() {
        let toks = |s: &str| -> Vec<String> {
            number_tokens(s, true)
                .into_iter()
                .map(|r| s[r].to_string())
                .collect()
        };
        assert_eq!(toks("2026-11-30"), ["2026-11-30"]);
        assert_eq!(toks("رصيد -1,234.50."), ["-1,234.50"]);
        assert_eq!(toks("INV-2026-0042"), ["2026-0042"]);
        assert_eq!(toks("a 1- 2"), ["1", "2"]);
        assert_eq!(toks("3-4"), ["3-4"]);
        assert_eq!(toks("- 5 +x"), ["5"]);
        assert!(toks("لا أرقام").is_empty());
    }

    #[test]
    fn date_after_arabic_label_stays_one_ltr_run() {
        assert_ltr_token("حتى تاريخ: 2026-11-30", "2026-11-30");
        assert_ltr_token("فاتورة 2026-01-05", "2026-01-05");
    }

    #[test]
    fn negative_amount_after_arabic_keeps_sign_first() {
        let line = layout_line("مبلغ -1,234.50", Weight::Regular, 9.0, true);
        let run = run_with(&line, "-1,234.50").expect("token run");
        assert!(!run.rtl);
        let at = run.text.find("-1,234.50").unwrap();
        assert!(
            run.text[..at].trim().is_empty(),
            "sign must lead: {:?}",
            run.text
        );
        // The LTR glyphs follow the text order, so the sign glyph comes first.
        let first = run
            .glyphs
            .iter()
            .find(|g| !run.text[g.range.clone()].trim().is_empty());
        assert_eq!(run.text[first.unwrap().range.clone()].trim(), "-");
    }

    #[test]
    fn other_number_shapes_are_tokens() {
        for (text, tok) in [
            ("الساعة 12:30 مساءً", "12:30"),
            ("بتاريخ 05/01/2026 تم", "05/01/2026"),
            ("الرصيد +1,000.00 ريال", "+1,000.00"),
        ] {
            assert_ltr_token(text, tok);
        }
    }

    #[test]
    fn override_cannot_reverse_digits() {
        assert_ltr_token("مبلغ \u{202E}1234\u{202C}", "1234");
    }

    #[test]
    fn number_between_arabic_words_in_ltr_paragraph_keeps_rtl_order() {
        // "حساب 5 ميزان" in an LTR paragraph is one RTL phrase: visually
        // ميزان on the left, then 5, then حساب on the right.
        let line = layout_line("حساب 5 ميزان", Weight::Regular, 9.0, false);
        let texts: Vec<&str> = line.runs.iter().map(|r| r.text.trim()).collect();
        assert_eq!(texts, ["ميزان", "5", "حساب"], "{:?}", line.runs);
    }

    #[test]
    fn token_runs_carry_no_extra_characters() {
        let text = "حتى تاريخ: 2026-11-30 مبلغ -1,234.50";
        let line = layout_line(text, Weight::Regular, 9.0, true);
        let mut chars: Vec<char> = line.runs.iter().flat_map(|r| r.text.chars()).collect();
        let mut expect: Vec<char> = sanitize(text).chars().collect();
        chars.sort_unstable();
        expect.sort_unstable();
        assert_eq!(chars, expect);
        for run in &line.runs {
            for g in &run.glyphs {
                assert!(g.range.end <= run.text.len());
                assert!(run.text.is_char_boundary(g.range.start));
                assert!(run.text.is_char_boundary(g.range.end));
            }
        }
    }

    #[test]
    fn wrap_never_splits_a_fitting_token() {
        let tokens = ["2026-11-30", "-1,234.50", "05/01/2026", "12:30"];
        let mut memo = String::new();
        for i in 0..40 {
            memo.push_str(&format!("قيد رقم {} بمبلغ ", tokens[i % tokens.len()]));
        }
        let lines = wrap(&memo, Weight::Regular, 9.0, 90.0, true, usize::MAX);
        assert!(lines.len() > 5);
        let mut found = 0;
        for line in &lines {
            for run in &line.runs {
                for t in tokens {
                    found += run.text.matches(t).count();
                }
            }
        }
        assert_eq!(found, 40, "a token was split across runs or lines");
    }

    // ---- layout_ltr ----

    #[test]
    fn ltr_number_is_single_run_unchanged() {
        let line = layout_ltr("-1,234.50", Weight::Regular, 10.0);
        assert_eq!(line.runs.len(), 1);
        assert!(!line.runs[0].rtl);
        assert_eq!(line.runs[0].text, "-1,234.50");
        assert!(line.width > 0.0);
    }

    // ---- width ----

    #[test]
    fn widths_grow_with_text_and_weight() {
        let a = layout_line("a", Weight::Regular, 10.0, false).width;
        let aa = layout_line("aa", Weight::Regular, 10.0, false).width;
        assert!(aa > a);
        let r = layout_line("Total", Weight::Regular, 10.0, false).width;
        let b = layout_line("Total", Weight::Bold, 10.0, false).width;
        assert!(b > r);
    }

    // ---- wrap ----

    fn arabic_memo() -> String {
        let words = [
            "القيد",
            "المحاسبي",
            "رقم",
            "تسوية",
            "الحسابات",
            "مع",
            "العميل",
        ];
        let mut s = String::new();
        let mut i = 0;
        while s.chars().count() < 500 {
            if !s.is_empty() {
                s.push(' ');
            }
            s.push_str(words[i % words.len()]);
            i += 1;
        }
        s
    }

    #[test]
    fn wrap_arabic_memo_fits_and_preserves_text() {
        let memo = arabic_memo();
        let texts = wrap_texts(&memo, Weight::Regular, 10.0, 120.0, true, usize::MAX);
        assert!(texts.len() > 1);
        assert_eq!(texts.join(" "), sanitize(&memo));
        let lines = wrap(&memo, Weight::Regular, 10.0, 120.0, true, usize::MAX);
        assert_eq!(lines.len(), texts.len());
        for (line, t) in lines.iter().zip(&texts) {
            assert!(line.width <= 120.0 + EPS, "{} > 120 for {t:?}", line.width);
            let direct = layout_line(t, Weight::Regular, 10.0, true).width;
            assert!((line.width - direct).abs() < EPS);
        }
    }

    #[test]
    fn wrap_splits_overlong_word() {
        let long = "x".repeat(200);
        let lines = wrap(&long, Weight::Regular, 10.0, 50.0, false, usize::MAX);
        assert!(lines.len() > 1);
        for l in &lines {
            assert!(l.width <= 50.0 + EPS);
        }
        let texts = wrap_texts(&long, Weight::Regular, 10.0, 50.0, false, usize::MAX);
        assert_eq!(texts.concat(), long);
    }

    #[test]
    fn wrap_never_breaks_before_combining_mark() {
        // Fully vocalised word: every letter carries a haraka.
        let word = "مُحَاسَبَةٌ".repeat(10);
        let texts = wrap_texts(&word, Weight::Regular, 10.0, 30.0, true, usize::MAX);
        assert!(texts.len() > 1);
        for t in &texts[1..] {
            let first = t.chars().next().unwrap();
            assert!(!is_combining(first), "line starts with mark: {t:?}");
        }
        assert_eq!(texts.concat(), word);
    }

    #[test]
    fn wrap_truncates_with_ellipsis() {
        let memo = arabic_memo();
        let lines = wrap(&memo, Weight::Regular, 10.0, 120.0, true, 2);
        assert_eq!(lines.len(), 2);
        let texts = wrap_texts(&memo, Weight::Regular, 10.0, 120.0, true, 2);
        assert!(texts[1].ends_with('…'), "{:?}", texts[1]);
        for l in &lines {
            assert!(l.width <= 120.0 + EPS);
        }
    }

    #[test]
    fn wrap_empty_gives_one_empty_line() {
        for t in ["", "   "] {
            let lines = wrap(t, Weight::Regular, 10.0, 100.0, true, 3);
            assert_eq!(lines.len(), 1);
            assert!(lines[0].runs.is_empty());
            assert_eq!(lines[0].width, 0.0);
        }
    }

    #[test]
    fn wrap_handles_emoji_and_cjk() {
        let t = "مرحبا \u{1F600} 漢字 test \u{1F600}\u{1F600}\u{1F600}";
        let lines = wrap(t, Weight::Regular, 10.0, 40.0, true, usize::MAX);
        assert!(!lines.is_empty());
        let l = layout_line(t, Weight::Bold, 10.0, false);
        assert!(l.width > 0.0);
    }
}
