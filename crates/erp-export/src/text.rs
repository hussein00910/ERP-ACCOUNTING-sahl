//! Arabic-aware text engine: sanitizing, bidi, shaping and wrapping.
//!
//! Renderer-independent: produces glyph runs (in em) laid out in visual
//! order, which the PDF renderer draws and the wrapper measures. Measuring
//! and drawing share the same shaping routine so wrap widths are truthful.

use std::ops::Range;
use std::sync::OnceLock;

use rustybuzz::{Direction, Face, UnicodeBuffer};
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

/// Shape one directional run with rustybuzz. Glyph byte ranges are
/// relative to `text`; a character the font lacks yields glyph 0.
fn shape(text: &str, weight: Weight, rtl: bool) -> Run {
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
    let out = rustybuzz::shape(face, &[], buf);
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

/// Byte ranges of number tokens in `s`: an optional leading `-`/`+` (not
/// right after an ASCII letter or digit), ASCII digits, and more digit
/// groups joined by one of `, . / : -` (e.g. `2026-11-30`, `-1,234.50`,
/// `12:30`, `05/01/2026`). Ascending and non-overlapping.
fn number_tokens(s: &str) -> Vec<Range<usize>> {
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
        let signed = matches!(b[j], b'-' | b'+')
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
    let text = sanitize(text);
    if text.is_empty() {
        return Line::empty(size);
    }
    let level = if rtl_paragraph {
        Level::rtl()
    } else {
        Level::ltr()
    };
    let tokens = number_tokens(&text);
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

/// The text of each wrapped line (logical order). See [`wrap`].
fn wrap_texts(
    text: &str,
    weight: Weight,
    size: f32,
    max_width: f32,
    rtl_paragraph: bool,
    max_lines: usize,
) -> Vec<String> {
    let clean = sanitize(text);
    if clean.is_empty() {
        return vec![String::new()];
    }
    let max_lines = max_lines.max(1);
    let fits = |s: &str| layout_line(s, weight, size, rtl_paragraph).width <= max_width;

    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    for word in clean.split(' ') {
        if lines.len() > max_lines {
            break;
        }
        let candidate = if cur.is_empty() {
            word.to_string()
        } else {
            format!("{cur} {word}")
        };
        if fits(&candidate) {
            cur = candidate;
            continue;
        }
        if !cur.is_empty() {
            lines.push(std::mem::take(&mut cur));
        }
        // The word alone may still be too wide: split it between characters.
        let mut rest = word;
        while !fits(rest) && lines.len() <= max_lines {
            let mut cut = None;
            for bp in break_points(rest) {
                if fits(&rest[..bp]) {
                    cut = Some(bp);
                } else {
                    // Always make progress, even if one cluster overflows.
                    cut.get_or_insert(bp);
                    break;
                }
            }
            let Some(cut) = cut else { break };
            lines.push(rest[..cut].to_string());
            rest = &rest[cut..];
        }
        cur = rest.to_string();
    }
    if !cur.is_empty() {
        lines.push(cur);
    }

    if lines.len() > max_lines {
        lines.truncate(max_lines);
        let mut base = lines.pop().unwrap_or_default();
        loop {
            let trimmed_len = base.trim_end().len();
            base.truncate(trimmed_len);
            let candidate = format!("{base}…");
            if base.is_empty() || fits(&candidate) {
                lines.push(candidate);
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
    wrap_texts(text, weight, size, max_width, rtl_paragraph, max_lines)
        .iter()
        .map(|t| layout_line(t, weight, size, rtl_paragraph))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f32 = 0.01;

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
            number_tokens(s)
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
