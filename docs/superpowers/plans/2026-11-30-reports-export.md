# Reports Export (PDF / Excel) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every Phase 1 report (trial balance, account statement, general ledger, income statement, balance sheet) can be downloaded as an Arabic/English PDF or Excel file, with permission and audit.

**Architecture:** A new DB-free, JSON-free crate `erp-export` turns a neutral `ReportDoc` (title, meta lines, sections of typed table rows) into PDF bytes (krilla + own bidi/shaping layer) or XLSX bytes (rust_xlsxwriter). The server keeps its JSON reports unchanged, converts each report's JSON `Value` into a `ReportDoc` (`reports/export.rs`), renders on the blocking pool under a concurrency limit, audits, and answers with the file. Selected by `?format=json|pdf|xlsx&lang=ar|en` on the existing endpoints.

**Tech Stack:** Rust 2024; `krilla 0.8.2` (`default-features = false`), `rustybuzz 0.20.1`, `unicode-bidi 0.3.18`, `rust_xlsxwriter 0.105.0` (all MIT/Apache-2.0); dev-only `lopdf 0.47.0`, `calamine 0.39.0`, `zip 9.9.0`. Font: IBM Plex Sans Arabic Regular + Bold (SIL OFL 1.1), embedded with `include_bytes!`.

**Spec:** `docs/REQUIREMENTS.md` (§5 التقارير: PDF / Excel, §6 الصلاحيات والتدقيق), `docs/ARCHITECTURE.md`. Follows `docs/superpowers/plans/2026-11-30-phase1-reports.md`.

## Global Constraints

- `unsafe_code = "forbid"`; `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` clean; versions exactly as above.
- Money stays `i64` halalas inside `ReportDoc` (`Cell::Money(i64)`); never `f64` except the single Excel number cell rule in Task 4.
- Western digits, `,` thousands separator, `.` decimals: `1,234.50`, negative `-1,234.50`. Dates `YYYY-MM-DD`.
- Every number, date and code is laid out left-to-right on its own (no bidi analysis), so `-1,234.50` is never shown as `1,234.50-` on an RTL page.
- Text from the database (names, memos) is sanitized before layout (PDF and Excel alike): explicit bidi embeddings/overrides/isolates (U+202A–U+202E, U+2066–U+2069) removed; control characters and U+2028/U+2029/U+0085 become spaces; whitespace runs collapse to one space; ends trimmed.
- The library output has no timestamps: the same `(ReportDoc, Lang)` gives identical PDF bytes.
- Rendering is CPU-bound: the server runs it with `run_limited` (blocking pool + semaphore), never on the async executor.
- `pdf`/`xlsx` need `reports.read` **and** `reports.export`; `json` needs only `reports.read`. Check order in every report handler: `reports.read` → parse query (`invalid_body`) → parse `format`/`lang` (`invalid_format`, `invalid_lang`) → `reports.export` if not JSON (403 audited) → the report's own validation. A successful export writes one `report.export` audit row **before** the file is returned; JSON and failed requests write none.
- New 422 codes: `invalid_format`, `invalid_lang` (Arabic messages in `error.rs`, added to its code-list test). No other new codes.
- The JSON responses of the five reports do not change (their existing tests pass untouched).

## Review Focus

- A memo containing U+202E (RLO) or other bidi controls must not reorder digits or amounts in PDF or Excel; a memo with `\n`, `\t`, `\r` shows as one line.
- Negative amounts and amounts next to Arabic text in an RTL page/sheet keep their sign on the left of the digits and their decimals aligned.
- Money at the limits: `i64::MIN`/`i64::MAX` print exactly in PDF; in Excel an amount beyond 2^53 halalas is written as text, never rounded as a number.
- Empty books / empty window → valid PDF and valid XLSX (a "no data" row), never a 500.
- Long text: a 500-character memo (the journal maximum) and a 200-character unbroken token wrap without panic or infinite loop; a row never needs more than one page.
- A code such as `0100` (leading zero) and a memo such as `=1+1` stay text in Excel.
- Export without `reports.export` is a 403 audited and reads nothing; a failed export leaves no audit row.

---

## File Structure

- `Cargo.toml` — add `crates/erp-export` to `members`.
- `crates/erp-export/` (new): `Cargo.toml`; `assets/fonts/{IBMPlexSansArabic-Regular.ttf, IBMPlexSansArabic-Bold.ttf, OFL.txt}`; `src/lib.rs` (exports), `doc.rs` (model + `check`), `format.rs` (`format_money`, date check), `error.rs`, `text.rs` (sanitize, bidi, shaping, wrap), `pdf.rs`, `xlsx.rs`.
- `migrations/0005_reports_export_permission.sql` (new).
- `crates/erp-server/`: `Cargo.toml` (+`erp-export`, dev `calamine`), `src/reports/export.rs` (new), `src/reports/mod.rs`, `ledger.rs`, `financial.rs` (handlers return `Response`, accept `format`/`lang`), `src/auth.rs` (`run_limited` becomes `pub(crate)`), `src/error.rs` (two messages), `tests/export.rs` (new), `tests/common/mod.rs` (+`send_raw`, `seed_standard_chart`, `post_standard_entries`).
- Docs: `README.md`, `docs/ARCHITECTURE.md`, `docs/REQUIREMENTS.md`.

## Shared server test scenario (Tasks 5–6)

Same as the reports plan: chart `1000` group asset → `1100` الصندوق, `1200` العملاء; `2000` group liability → `2100` ضريبة القيمة المضافة; `3000` group equity → `3100` رأس المال; `4000` group revenue → `4100` المبيعات; `5000` group expense → `5100` الإيجار. Entries: 2026-01-01 Dr 1100 / Cr 3100 `50000.00`; 2026-02-10 Dr 1200 `1150.00` / Cr 4100 `1000.00` / Cr 2100 `150.00`; 2026-03-05 Dr 5100 / Cr 1100 `300.00`. Users: `huda` (accountant: reads and exports), and a `reader` role user created in the test with only `reports.read`.

---

### Task 1: `erp-export` crate — document model, validation, money formatting

**Files:**
- Create: `crates/erp-export/Cargo.toml` (package `erp-export`, workspace version/edition/publish/lints, no dependencies), `src/lib.rs`, `src/doc.rs`, `src/format.rs`, `src/error.rs`
- Modify: root `Cargo.toml` (`members`)
- Test: unit tests in `doc.rs` and `format.rs`

**Interfaces:**
- Produces (all `pub`, re-exported from `lib.rs`):
  - `enum Lang { Ar, En }` with `fn is_rtl(self) -> bool`.
  - `struct ReportDoc { title: String, meta: Vec<(String, String)>, sections: Vec<Section> }`
  - `struct Section { heading: Option<String>, columns: Vec<Column>, rows: Vec<Row> }`
  - `struct Column { header: String, kind: ColumnKind, weight: u16 }`; `enum ColumnKind { Text, Code, Date, Money }`
  - `struct Row { cells: Vec<Cell>, style: RowStyle, indent: u8 }`; `enum RowStyle { Normal, Group, Total }`
  - `enum Cell { Empty, Text(String), Code(String), Date(String), Money(i64) }` (`Date` is `YYYY-MM-DD`, `Money` is halalas)
  - `enum ExportError { Invalid(String), Render(String) }` implementing `Display` and `std::error::Error`
  - `impl ReportDoc { fn check(&self) -> Result<(), ExportError> }` — `Invalid` when: a section has no column; a column `weight` is 0; a row's cell count differs from its section's column count; a cell does not fit its column (`Money` only in `Money` columns, `Date` only in `Date` columns, `Text`/`Code` only in `Text`/`Code` columns, `Empty` anywhere); a `Date` is not a real calendar date `YYYY-MM-DD` (leap years honoured); `indent > 8`.
  - `fn format_money(halalas: i64) -> String`.

- [ ] **Step 1: Write the failing tests.** `format_money`: `0→"0.00"`, `5→"0.05"`, `100→"1.00"`, `123456→"1,234.56"`, `-1→"-0.01"`, `-123456→"-1,234.56"`, `i64::MAX→"92,233,720,368,547,758.07"`, `i64::MIN→"-92,233,720,368,547,758.08"`. `check`: a valid two-section doc passes; each rejection above has its own test (cell-count mismatch, `Money` in a `Text` column, `Text` in a `Money` column, `"2026-02-30"`, `"2026-13-01"`, `"2026-1-1"`, `"2025-02-29"` rejected and `"2024-02-29"` accepted, zero columns, weight 0, indent 9).
- [ ] **Step 2:** `cargo test -p erp-export` — fails to compile / fails.
- [ ] **Step 3:** Implement the types, `check` and `format_money` (use `unsigned_abs`, no float, no overflow on `i64::MIN`). Add the crate to the workspace.
- [ ] **Step 4:** `cargo test -p erp-export`, `cargo fmt --check`, `cargo clippy -p erp-export --all-targets -- -D warnings` — pass.
- [ ] **Step 5: Commit** `feat(export): report document model and money formatting`.

---

### Task 2: Text engine — sanitize, bidi, shaping, wrapping

**Files:**
- Modify: `crates/erp-export/Cargo.toml` (`rustybuzz = "0.20.1"`, `unicode-bidi = "0.3.18"`), `src/lib.rs` (private `mod text;`)
- Create: `crates/erp-export/src/text.rs`, `assets/fonts/IBMPlexSansArabic-Regular.ttf`, `IBMPlexSansArabic-Bold.ttf`, `OFL.txt`
- Test: unit tests in `text.rs`

Fonts: download `https://raw.githubusercontent.com/google/fonts/main/ofl/ibmplexsansarabic/IBMPlexSansArabic-Regular.ttf` and `…-Bold.ttf`; licence text from `https://raw.githubusercontent.com/IBM/plex/master/LICENSE.txt` saved as `OFL.txt`.

**Interfaces:** (all `pub(crate)`; no krilla types here)
- `enum Weight { Regular, Bold }`; `fn font_bytes(w: Weight) -> &'static [u8]` (`include_bytes!`).
- `fn sanitize(text: &str) -> String` (rules in Global Constraints).
- `struct Glyph { id: u32, advance: f32, x_offset: f32, y_offset: f32, range: Range<usize> }` — metrics in em (already divided by units-per-em), `range` is the byte range inside its `Run::text`.
- `struct Run { text: String, rtl: bool, glyphs: Vec<Glyph> }`; `struct Line { runs: Vec<Run>, width: f32 }` — `runs` in visual order left→right, `width` in points.
- `fn layout_line(text: &str, weight: Weight, size: f32, rtl_paragraph: bool) -> Line` — sanitizes, runs the Unicode bidi algorithm with the given paragraph level, shapes each directional run with rustybuzz in its direction (script from `guess_segment_properties`, direction forced from the run level). A glyph the font lacks stays as glyph 0 (no panic).
- `fn layout_ltr(text: &str, weight: Weight, size: f32) -> Line` — one left-to-right run, no bidi analysis (numbers, dates, codes).
- `fn wrap(text: &str, weight: Weight, size: f32, max_width: f32, rtl_paragraph: bool, max_lines: usize) -> Vec<Line>` — greedy wrap at spaces on measured width, each line laid out on its own with `layout_line`; a word wider than `max_width` is split between characters (never before a combining mark); more than `max_lines` lines → the last kept line ends with `…` and still fits; empty or all-blank text → exactly one empty line (`width 0`).

- [ ] **Step 1: Write the failing tests.** `sanitize`: `"a\u{202E}123\u{202C}b"→"a123b"`; `"x\r\ny\tz"→"x y z"`; `"  a   b "→"a b"`; U+2066/2069/202A removed; ZWNJ/ZWJ and LRM/RLM kept. `layout_line("ميزان Trial 123", Regular, 10.0, true)`: two runs, `runs[0]` is `rtl == false` with text `"Trial 123"`, `runs[1]` is `rtl == true` with trimmed text `"ميزان"`. `layout_line("Total — الأصول", …, false)`: first run LTR starting `"Total"`, last run RTL. `layout_line("لا", …)` has exactly one glyph (lam-alef ligature = shaping engaged). `layout_ltr("-1,234.50", …)`: one run, `rtl == false`, text unchanged, width > 0. Width: `"aa"` wider than `"a"`; `Bold` wider than `Regular` for `"Total"`. `wrap`: a 500-char Arabic memo in 120pt gives every line `width <= 120.0 + 0.01` and the lines' texts joined by one space equal the sanitized input; 200 × `'x'` in 50pt terminates with every line within width; `max_lines = 2` on a long text gives 2 lines, the last ending `…`; `""` and `"   "` give one empty line; text with `U+1F600` and a CJK char does not panic.
- [ ] **Step 2:** Run; fail.
- [ ] **Step 3:** Implement `text.rs` (rustybuzz `Face::from_slice` on the `'static` bytes; cluster→byte range as in the prototype: sort/dedup clusters plus `run.len()`).
- [ ] **Step 4:** Tests, fmt, clippy pass.
- [ ] **Step 5: Commit** `feat(export): Arabic-aware text layout (bidi, shaping, wrapping)`.

---

### Task 3: PDF renderer

**Files:**
- Modify: `crates/erp-export/Cargo.toml` (`krilla = { version = "0.8.2", default-features = false }`; dev `lopdf = "0.47.0"`), `src/lib.rs`
- Create: `crates/erp-export/src/pdf.rs`
- Test: unit tests in `pdf.rs`

**Interfaces:**
- Produces: `pub fn render_pdf(doc: &ReportDoc, lang: Lang) -> Result<Vec<u8>, ExportError>` (calls `doc.check()` first).
- Internal (tested): `fn column_layout(section: &Section, lang: Lang, available: f32) -> Vec<(f32, f32)>` → `(x, width)` per column, widths proportional to `weight`, summing to `available`; for `Ar` the first column is the rightmost (x decreasing with index), for `En` leftmost. `fn plan(doc: &ReportDoc, lang: Lang) -> Result<Vec<Vec<Block>>, ExportError>` with `enum Block { Title, Meta(usize), Heading(usize), TableHeader(usize), Row(usize, usize) }` (page → blocks; section/row indices).

Layout rules: A4 portrait 595.28 × 841.89 pt, margins 36 pt. Title bold 16 pt; meta lines 10 pt `label: value` (one line each, paragraph direction from `lang`); section heading bold 12 pt; table text 9 pt, line height 1.35 × size, 3 pt row padding; table header row bold on light gray (`0.92`) with a bottom rule; `Group` rows bold; `Total` rows bold with a 0.75 pt top rule; `indent` shifts text by 10 pt per level towards the end edge of the page direction. `Text` cells use `wrap(..., max_lines = 40)` with paragraph direction from `lang`; `Money`, `Date`, `Code` cells use `layout_ltr`. Alignment: `Text`/`Code`/`Date` to the start edge (right for `Ar`, left for `En`), `Money` right-aligned in both languages. Rows are never split; the table header repeats on every page that continues a section; a heading is never the last block of a page (heading + header + first row stay together; an empty section prints heading and header only); a document without sections is title + meta. Footer on every page, centered, 8 pt: `Ar` `صفحة {n} من {total}`, `En` `Page {n} of {total}` (two passes: plan first, then draw). PDF metadata: title only, no dates. Glyphs are passed to `Surface::draw_glyphs` (convert `text::Glyph` to `KrillaGlyph::new(GlyphId::new(id), advance, x_offset, y_offset, 0.0, range, None)`), one call per run, fill black.

- [ ] **Step 1: Write the failing tests.** (a) `column_layout`: `Ar` x strictly decreasing, `En` strictly increasing, widths sum to `available` and are proportional to weights. (b) `plan` of one section with 200 rows → more than one page; every row index appears exactly once, in order; every page after the first starts with `TableHeader(0)` (after no other block); no page ends with `Heading`. (c) 30 small sections → no page ends with `Heading` or with a lone `TableHeader`. (d) a doc with no sections → one page `[Title, Meta…]`. (e) `render_pdf` output starts `%PDF-`, loads with `lopdf::Document::load_mem`, and its page count equals `plan(..).len()`; also for an empty-rows section and for a doc with a 500-char memo cell and a 3,000-row table. (f) `render_pdf` twice → identical bytes. (g) an invalid doc → `ExportError::Invalid`.
- [ ] **Step 2:** Run; fail.
- [ ] **Step 3:** Implement `pdf.rs`.
- [ ] **Step 4:** Tests, fmt, clippy pass. Then visually check once: write a sample doc (Arabic title, mixed Arabic/Latin memo, negative and large amounts, `Total` row, both `Lang`s) with a throwaway `#[test] #[ignore]` or example, run `pdftoppm -r 110 -png`, and look at the PNGs with the Read tool: joined letters, numbers LTR with sign on the left, decimals aligned, columns mirrored in `Ar`. Report what was seen; remove the throwaway.
- [ ] **Step 5: Commit** `feat(export): PDF renderer`.

---

### Task 4: XLSX renderer

**Files:**
- Modify: `crates/erp-export/Cargo.toml` (`rust_xlsxwriter = "0.105.0"`; dev `calamine = "0.39.0"`, `zip = "9.9.0"`), `src/lib.rs`
- Create: `crates/erp-export/src/xlsx.rs`
- Test: unit tests in `xlsx.rs`

**Interfaces:** `pub fn render_xlsx(doc: &ReportDoc, lang: Lang) -> Result<Vec<u8>, ExportError>` (calls `doc.check()` first; `workbook.save_to_buffer()`).

Rules: one worksheet named from the title (remove `[ ] : * ? / \`, trim leading/trailing `'`, at most 31 characters, empty → `Report`). Top to bottom: title (bold 14), one row per meta pair (label in column 0, value in column 1), blank row, then per section: heading (bold), column headers (bold, gray fill, bottom border), data rows, blank row. `Ar`: `set_right_to_left(true)` and text formats with `set_reading_direction(2)`; `En`: left-to-right. `Money(h)`: if `h.unsigned_abs() <= 2^53` a number `h as f64 / 100.0` with format `#,##0.00`, else a string `format_money(h)` (right aligned). `Date` → real Excel date (`ExcelDateTime::from_ymd`) with format `yyyy-mm-dd`. `Code` and `Text` → `write_string` (never a number, never a formula), `Text` sanitized with the same `text::sanitize`. `Group`/`Total` rows bold; `indent` → `Format::set_indent`. Column widths: per column index the maximum character count over all cells and headers of all sections, clamped to 10..=60, plus 2. Print setup: A4, fit to one page wide. Document property title.

- [ ] **Step 1: Write the failing tests** (read back with `calamine`; use `zip` to read `xl/worksheets/sheet1.xml`): title/meta/header/data cells at the expected positions; `Money(123456)` reads as float `1234.56`; `Money(1 << 53)` is a number, `Money((1 << 53) + 1)` and `Money(i64::MIN)` are strings `"90,071,992,547,409.93"`/`"-92,233,720,368,547,758.08"`; `Code("0100")` stays the string `"0100"`; `Text("=1+1")` stays a string; `Text("a\u{202E}123")` reads `"a123"`; a `Date` cell reads as a date equal to `2026-03-05`; sheet-name sanitization for `"a/b:c*?[d]"` and for a 40-character title; `Ar` sheet XML contains `rightToLeft="1"`, `En` does not; empty-rows section and a doc without sections produce a loadable workbook; invalid doc → `ExportError::Invalid`.
- [ ] **Step 2:** Run; fail.
- [ ] **Step 3:** Implement `xlsx.rs`.
- [ ] **Step 4:** Tests, fmt, clippy pass.
- [ ] **Step 5: Commit** `feat(export): XLSX renderer`.

---

### Task 5: Server plumbing + trial balance + account statement

**Files:**
- Create: `migrations/0005_reports_export_permission.sql`, `crates/erp-server/src/reports/export.rs`, `crates/erp-server/tests/export.rs`
- Modify: `crates/erp-server/Cargo.toml` (`erp-export` path dep; dev `calamine = "0.39.0"`), `src/reports/mod.rs`, `src/auth.rs` (`run_limited` → `pub(crate)`), `src/error.rs`, `tests/common/mod.rs`; fix any existing test that asserts the exact permission list of `admin`/`accountant` (they gain `reports.export`).

**Interfaces:**
- Migration: `INSERT INTO role_permissions (role_id, permission) SELECT id, 'reports.export' FROM roles WHERE name IN ('admin', 'accountant');`
- `export.rs` (`pub(super)`): `const EXPORT_PERMISSION: &str = "reports.export"`; `enum Format { Json, Pdf, Xlsx }`; `struct ExportRequest { format: Format, lang: erp_export::Lang }`; `fn parse_export(format: Option<&str>, lang: Option<&str>) -> Result<ExportRequest, ApiError>` (absent → `Json`/`Ar`; anything but `json|pdf|xlsx` → `Unprocessable("invalid_format")`; anything but `ar|en` → `Unprocessable("invalid_lang")`); `enum Report { TrialBalance, AccountStatement, GeneralLedger, IncomeStatement, BalanceSheet }` with `fn slug(self) -> &'static str` (`trial-balance`, `account-statement`, `general-ledger`, `income-statement`, `balance-sheet`); `async fn respond(state: &AppState, user: &AuthUser, request: ExportRequest, report: Report, value: Value) -> Result<Response, ApiError>`.
- `respond`: `Json` → `Json(value).into_response()`. Otherwise: resolve the branch label from `value["branch_id"]` (`None` → `جميع الفروع` / `All branches`; else `"{code} — {name}"`, `name_en` for `En` when present, else `name_ar`), build the `ReportDoc` with the report's converter (reads the JSON strictly: a missing or mistyped field is `tracing::error!` + `ApiError::Internal`, never an empty cell; money via `erp_core::Money::parse`), render with `erp_export::render_pdf`/`render_xlsx` inside `run_limited(&EXPORT_PERMITS, …)` (`static EXPORT_PERMITS: Semaphore = Semaphore::const_new(2)`), write the audit row with `audit_committed(&state.pool, Some(user.id), "report.export", "report", None, json!({"report": slug, "format": "pdf"|"xlsx", "lang": "ar"|"en", "filters": <the echoed parameters>}))`, then answer `200` with `Content-Type` `application/pdf` or `application/vnd.openxmlformats-officedocument.spreadsheetml.sheet`, `Content-Disposition: attachment; filename="<stem>.<ext>"`, `Cache-Control: no-store`. File stem: `slug` plus `-` and the report's date part (`as_of`, else `to`, else `all`); account statement `account-statement-<code>-<from>_<to>`; every character outside `[A-Za-z0-9_-]` becomes `_`.
- Handlers `trial_balance` and `account_statement` return `Result<Response, ApiError>`; their `Query` structs gain `format: Option<String>` and `lang: Option<String>`; they follow the check order in Global Constraints. The JSON they build is unchanged.
- Converters (titles `Ar`/`En` in the table): trial balance `ميزان المراجعة`/`Trial Balance`; statement `كشف حساب`/`Account Statement`. Trial balance: meta `حتى تاريخ`/`As of` (`كل التواريخ`/`All dates` when absent), `الفرع`/`Branch`, `الحالة`/`Status` (`متوازن`/`Balanced`, `غير متوازن`/`Not balanced`); columns Code (w1), account name Text (w4), debit `مدين`/`Debit` Money (w2), credit `دائن`/`Credit` Money (w2); one row per account, then a `Total` row `الإجمالي`/`Total`; no accounts → one row `لا توجد بيانات`/`No data`. Statement: meta account `code — name`, from, to, branch; columns Date (w2), entry `القيد`/`Entry` Code (w1), memo `البيان`/`Memo` Text (w5), debit, credit, balance `الرصيد`/`Balance` Money (w2); rows: an opening row (`Group`, memo `رصيد افتتاحي`/`Opening balance`, balance cell), one row per line, then a `Total` row (memo `الإجمالي والرصيد الختامي`/`Totals and closing balance`, debit/credit totals, closing balance).
- `error.rs`: `invalid_format` → `صيغة التصدير غير مدعومة (json أو pdf أو xlsx)`; `invalid_lang` → `اللغة غير مدعومة (ar أو en)`; add both to the code-list test.
- `tests/common/mod.rs`: `async fn send_raw(app, request) -> (StatusCode, HeaderMap, Bytes)`; `async fn seed_standard_chart(pool)`; `async fn post_standard_entries(app, token)` (the shared scenario).

- [ ] **Step 1: Write the failing tests** in `tests/export.rs` (trial balance and statement; sqlx tests like the other files): `format=json` equals the no-format body; `format=pdf` → 200, `content-type: application/pdf`, body starts `%PDF-`, `content-disposition` `attachment; filename="trial-balance-all.pdf"`, `cache-control: no-store`; `format=xlsx` → xlsx content type, opens with `calamine`, and each account's debit/credit equals the JSON string (compare in halalas) and the `Total` row equals `total_debit`/`total_credit`; `lang=en` title cell `Trial Balance`, `lang=ar` `ميزان المراجعة`; statement xlsx rows equal the JSON rows (dates, memos, running balance); `format=docx` → 422 `invalid_format`, `lang=fr` → 422 `invalid_lang`; no `reports.read` → 403 even with `format=bad`; `reader` (only `reports.read`) asking `pdf` → 403 with audit details `{"permission":"reports.export"}` and `format=json` → 200; a successful export writes exactly one `report.export` audit row with the expected `details` and `user_id`, a JSON request and a `422 unknown_branch` export write none; empty books → valid PDF and XLSX; statement with a memo containing U+202E → 200 and the xlsx cell has no U+202E; the file-stem sanitizer maps an account code with spaces/quotes/Arabic letters to `_`.
- [ ] **Step 2:** Run (`DATABASE_URL=postgres://postgres@127.0.0.1:5544/postgres cargo test -p erp-server --test export`); fail.
- [ ] **Step 3:** Implement the migration, `export.rs`, handler changes, error messages, helpers.
- [ ] **Step 4:** Whole workspace: `cargo test --workspace` (throwaway DB from `bash /home/claude/pg-test-start.sh`), fmt, clippy — all pass, the existing report tests untouched.
- [ ] **Step 5: Commit** `feat(server): PDF/Excel export for trial balance and account statement`.

---

### Task 6: General ledger, income statement, balance sheet + docs

**Files:**
- Modify: `crates/erp-server/src/reports/{ledger.rs,financial.rs,export.rs}`, `tests/export.rs`, `README.md`, `docs/ARCHITECTURE.md`, `docs/REQUIREMENTS.md`

**Interfaces:** the three handlers get the same `format`/`lang` handling and `Result<Response, ApiError>` as Task 5; converters in `export.rs`:
- General ledger — `الأستاذ العام`/`General Ledger`; meta from, to, branch, `من حساب`/`From account`, `إلى حساب`/`To account` (only when given); one `Section` per account (heading `code — name`), columns and rows exactly as the statement converter (reuse it); no accounts → one section without heading with the `No data` row.
- Income statement — `قائمة الدخل`/`Income Statement`; meta from, to, branch; sections `الإيرادات`/`Revenue` and `المصروفات`/`Expenses` with columns Code (w1), account `Text` (w5), amount `المبلغ`/`Amount` Money (w2); rows from `rows` (`Group` style when not `postable`, `indent = depth`), then a `Total` row (`إجمالي الإيرادات`/`Total revenue`, `إجمالي المصروفات`/`Total expenses`); a third section `النتيجة`/`Result` with one `Total` row `صافي الدخل`/`Net income`.
- Balance sheet — `الميزانية العمومية`/`Balance Sheet`; meta `كما في`/`As of` (`كل التواريخ`/`All dates`), branch, status (`متوازنة`/`Balanced`, `غير متوازنة`/`Not balanced`); sections `الأصول`/`Assets`, `الخصوم`/`Liabilities`, `حقوق الملكية`/`Equity` (same columns/rows/totals as above), and a last section `الإجمالي`/`Totals` with rows `صافي الدخل التراكمي`/`Cumulative net income` and `إجمالي الخصوم وحقوق الملكية`/`Total liabilities and equity` (`Total` style).
- Audit `filters` for each report are the echoed query parameters (`from`, `to`, `as_of`, `branch_id`, `account_from`, `account_to`, statement `account`).

- [ ] **Step 1: Write the failing tests** (extend `tests/export.rs`): for each of the three reports, xlsx and pdf return 200 with the right content type; xlsx figures equal the JSON figures exactly (every row amount, every section total, net income, `total_liabilities_and_equity`, and the `balanced` status text); ledger xlsx has one block per account and honours `account_from`/`account_to`; income statement for a window with no entries lists every revenue/expense account at `0.00`; balance sheet on empty books → valid files with status `Balanced`; `lang=en` headings are English, `lang=ar` Arabic; permission/format/audit behaviour per Global Constraints for each of the three (one test each for `403 reports.export` and for the audit row); a ledger window over `MAX_STATEMENT_ROWS` export → `422 too_many_rows` with no audit row (reuse the bulk-SQL setup of `tests/ledger.rs`).
- [ ] **Step 2:** Run; fail.
- [ ] **Step 3:** Implement the converters and handler changes. Update `README.md` (parameters `format`, `lang`; permission `reports.export`; new codes; font licence note), `docs/ARCHITECTURE.md` (crate `erp-export`, text engine, no-timestamp rule, blocking-pool rendering), `docs/REQUIREMENTS.md` (status: export done; remaining backup, Tauri client).
- [ ] **Step 4:** `cargo test --workspace`, fmt, clippy — all pass.
- [ ] **Step 5: Commit** `feat(server): PDF/Excel export for ledger, income statement and balance sheet; docs`.
