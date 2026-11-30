# Phase 1 Reports Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Finish the Phase 1 accounting reports on the server: general ledger (الأستاذ العام), income statement (الأرباح والخسائر) and balance sheet (الميزانية العمومية).

**Architecture:** Pure arithmetic that follows the chart hierarchy (group roll-up) lives in `erp-core` (zero deps, unit-tested). The server reads per-account net balances from PostgreSQL inside one `REPEATABLE READ READ ONLY` snapshot (the existing `read_tx`), rolls them up with core, and returns JSON. All three endpoints require `reports.read`, write nothing, and use checked arithmetic (`amount_overflow`).

**Tech Stack:** unchanged (Rust 2024, axum, sqlx runtime queries, PostgreSQL 14+). No new dependencies, no new migration, no new error codes.

**Spec:** `docs/REQUIREMENTS.md` (§1 المحاسبة العامة), `docs/ARCHITECTURE.md`. Follows the conventions of `docs/superpowers/plans/2026-11-30-phase1-server.md`.

## Global Constraints

- Money is `i64` halalas, never floats; JSON money is a string `"123.45"` via `Money`'s `Display`.
- `unsafe_code = "forbid"`; `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` clean.
- Every report needs `reports.read`, checked by `AuthUser::authorize` **before** the query string is parsed (denial audited, as in the existing reports).
- Reports read one consistent snapshot (`read_tx`) and never write.
- Amounts are shown on the account's normal side: debit-normal (asset, expense) = debit − credit; credit-normal (liability, equity, revenue) = credit − debit. A negative amount means the account sits on its abnormal side. Reversed entries stay in the books and net to zero with their originals.
- Report filters are not limited by the posting date window; `branch_id` must exist (closed branches stay readable); unknown branch → `422 unknown_branch`.
- Errors reuse existing codes: `invalid_date`, `invalid_range`, `invalid_code`, `unknown_branch`, `too_many_rows`, `amount_overflow`, `invalid_body`. Do not add codes.
- There is no period-closing yet, so revenue and expense accounts are never zeroed: the balance sheet shows cumulative net income up to `as_of` as its own line.

## Review Focus

- Books where revenue/expense are not closed: the balance sheet must still satisfy `assets = liabilities + equity + net_income` (`balanced: true`).
- A reversed entry (original + reversal) leaves every report as if neither existed (amounts net to zero, `balanced` still true).
- Group roll-up: a parent's amount is exactly the sum of its children at every depth, and a child on its abnormal side (negative) reduces its parent.
- Totals beyond `i64` halalas → `422 amount_overflow`, never a wrap or panic; a window with more lines than `MAX_STATEMENT_ROWS` → `422 too_many_rows`.
- Empty books (no entries) → `200` with empty/zero sections and `balanced: true`; user without `reports.read` → `403` audited even when the query string is malformed.

---

## File Structure

- `crates/erp-core/src/report.rs` (new) — `RolledAccount`, `rollup`; exported from `lib.rs`.
- `crates/erp-server/src/reports.rs` → `crates/erp-server/src/reports/mod.rs` (moved, behavior unchanged): shared helpers, trial balance, account statement.
- `crates/erp-server/src/reports/ledger.rs` (new) — general ledger.
- `crates/erp-server/src/reports/financial.rs` (new) — income statement and balance sheet.
- `crates/erp-server/src/app.rs` — three new routes.
- Tests: `crates/erp-server/tests/ledger.rs`, `tests/financial.rs` (new); existing `tests/reports.rs` must keep passing untouched.

## Shared test scenario (use in Tasks 2-4)

Chart: `1000` group asset → `1100` Cash, `1200` Receivables; `2000` group liability → `2100` VAT payable; `3000` group equity → `3100` Capital; `4000` group revenue → `4100` Sales; `5000` group expense → `5100` Rent. Branch `01`.
Entries: 2026-01-01 capital: Dr 1100 / Cr 3100 `50000.00`. 2026-02-10 credit sale: Dr 1200 `1150.00` / Cr 4100 `1000.00` / Cr 2100 `150.00`. 2026-03-05 rent: Dr 5100 / Cr 1100 `300.00`.

---

### Task 1: Core roll-up and reports module split

**Files:**
- Create: `crates/erp-core/src/report.rs`
- Modify: `crates/erp-core/src/lib.rs`
- Move: `crates/erp-server/src/reports.rs` → `crates/erp-server/src/reports/mod.rs`
- Test: unit tests in `report.rs`; existing `crates/erp-server/tests/reports.rs`

**Interfaces:**
- Produces (core): `pub struct RolledAccount { pub code: String, pub name_ar: String, pub kind: AccountKind, pub depth: usize, pub postable: bool, pub amount: Money }` and `pub fn rollup(chart: &Chart, own: &BTreeMap<String, Money>) -> Option<Vec<RolledAccount>>`. `own` maps account code → that account's own normal-side amount (absent = zero). Result lists every account of the chart depth-first (roots = no parent, siblings in code order), `depth` 0 for roots, each `amount` = own amount + all descendants' amounts. `None` on `i64` overflow.
- Produces (server): in `reports/mod.rs`, `pub(super)` visibility for `READ_PERMISSION`, `OVERFLOW`, `read_tx`, `parse_halalas`, `parse_branch_id`, `ensure_branch_exists`, `query_rejected`, `required_date`; and a shared `pub(super) fn statement_rows(normal_side: Side, opening: Money, lines: Vec<(i64, String, String, i64, i64)>) -> Result<StatementBody, ApiError>` where `StatementBody { rows: Vec<Value>, total_debit: Money, total_credit: Money, closing: Money }`, extracted from `account_statement` (same running-balance arithmetic), used by it now and by Task 2.

- [ ] **Step 1: Write failing core tests** in `report.rs`: `rollup_sums_children_into_parents` (1000→1100 `10.00`, 1200 `5.50` ⇒ 1000 = `15.50`, depth 0/1/1, DFS order), `rollup_three_levels`, `rollup_negative_child_reduces_parent` (`-2.00` child), `rollup_missing_own_is_zero`, `rollup_overflow_is_none` (two children of `i64::MAX` halalas), `rollup_multiple_roots_in_code_order`.
- [ ] **Step 2: Run `cargo test -p erp-core report`** — Expected: FAIL (module missing).
- [ ] **Step 3: Implement `rollup`** (one pass over the chart to build children lists, then iterative or recursive DFS with checked adds; `Chart::iter` is code-ordered). Export `report::{RolledAccount, rollup}` from `lib.rs`.
- [ ] **Step 4: Run `cargo test -p erp-core`** — Expected: PASS.
- [ ] **Step 5: Split the server module** with `git mv`, make the helpers `pub(super)`, extract `statement_rows`, refactor `account_statement` to call it. Run `cargo test -p erp-server --test reports` — Expected: all 18 existing tests PASS unchanged.
- [ ] **Step 6: Commit** `refactor(reports): core roll-up and reports module split`.

### Task 2: General ledger

**Files:**
- Create: `crates/erp-server/src/reports/ledger.rs`
- Modify: `crates/erp-server/src/reports/mod.rs` (`mod ledger; pub use ledger::general_ledger;`), `crates/erp-server/src/app.rs`
- Test: `crates/erp-server/tests/ledger.rs`

**Interfaces:**
- Consumes: Task 1 helpers and `statement_rows`; `parse_code`; `parse_kind`.
- Produces: `pub async fn general_ledger(user: AuthUser, State(state): State<AppState>, query: Result<Query<LedgerQuery>, QueryRejection>) -> Result<Json<Value>, ApiError>` for `GET /reports/general-ledger?from=&to=&branch_id=&account_from=&account_to=` (`from`, `to` required; the rest optional; `account_from`/`account_to` are an inclusive account-code range compared like the trial balance, `COLLATE "C"`; either bound may be given alone; both parsed by `parse_code`, empty → `invalid_code`; `account_from > account_to` → `invalid_range`).
  Response: `{from, to, branch_id, account_from, account_to, accounts: [{account: {id, code, name_ar, kind, normal_side}, opening_balance, rows, total_debit, total_credit, closing_balance}]}` ordered by code, `rows` shaped exactly like the account statement. An account is listed iff it has lines in `from..=to` or a non-zero opening balance (net of all earlier lines). Total lines across all accounts above `MAX_STATEMENT_ROWS` → `422 too_many_rows` (query reads at most cap + 1).

- [ ] **Step 1: Write failing tests** using the shared scenario: `ledger_lists_each_active_account_with_running_balance` (window 2026-02-01..2026-03-31: 1100 opening `50000.00`, one row credit `300.00`, running `49700.00`, closing `49700.00`; 1200 opening `0.00`, one row debit `1150.00`; 3100 listed with no rows, opening and closing `50000.00`; accounts in code order), `ledger_account_range_narrows` (`account_from=4100&account_to=5100` ⇒ only 4100 and 5100), `ledger_branch_filter`, `ledger_reversed_entry_nets_to_zero`, `ledger_too_many_rows_422` (lower the cap through a `pub(crate)` constant only if the existing statement test shows the pattern; otherwise insert `MAX_STATEMENT_ROWS + 1` lines by SQL in bulk), `ledger_missing_or_bad_dates_422` (`invalid_date`; `from > to` ⇒ `invalid_range`), `ledger_unknown_branch_422`, `ledger_without_permission_403_audited_even_with_bad_query`, `ledger_empty_books_200_empty_accounts`.
- [ ] **Step 2: Run `cargo test -p erp-server --test ledger`** — Expected: FAIL (route missing).
- [ ] **Step 3: Implement** with two queries inside one `read_tx`: (a) opening net per account for entries before `from`, grouped by account, (b) the window lines joined to accounts and ordered by `a.code COLLATE "C", e.entry_date, e.id, l.line_no` with `LIMIT cap + 1`. Group in Rust, call `statement_rows` per account, add the route in `app.rs`.
- [ ] **Step 4: Run `cargo test -p erp-server --test ledger` and `--test reports`** — Expected: PASS.
- [ ] **Step 5: Commit** `feat(server): general ledger report`.

### Task 3: Income statement

**Files:**
- Create: `crates/erp-server/src/reports/financial.rs`
- Modify: `crates/erp-server/src/reports/mod.rs` (`mod financial; pub use financial::{income_statement, balance_sheet};` — export only `income_statement` in this task), `crates/erp-server/src/app.rs`
- Test: `crates/erp-server/tests/financial.rs`

**Interfaces:**
- Consumes: Task 1 helpers, `rollup`, `load_chart_from` (called on the snapshot transaction so the chart and the sums agree).
- Produces: `pub(super) async fn natural_balances(tx: &mut Transaction<'_, Postgres>, kinds: &[&str], from: Option<Date>, to: Option<Date>, branch: Option<i64>) -> Result<BTreeMap<String, Money>, ApiError>` (account code → normal-side net of its lines in the date range, only accounts of the given kinds that have lines; sums by PostgreSQL, parsed with `parse_halalas`), reused by Task 4; and `pub async fn income_statement(...)` for `GET /reports/income-statement?from=&to=&branch_id=` (`from`, `to` required, `from > to` ⇒ `invalid_range`).
  Response: `{from, to, branch_id, revenue: {rows, total}, expenses: {rows, total}, net_income}` where `rows` is the roll-up of that kind's accounts only (`{code, name_ar, depth, postable, amount}`, depth-first, every account of the kind listed even at zero) and `net_income = revenue.total − expenses.total` (checked).

- [ ] **Step 1: Write failing tests** with the shared scenario: `income_statement_q1` (2026-01-01..2026-03-31: revenue total `1000.00`, expenses total `300.00`, net `700.00`; row 4000 depth 0 amount `1000.00`, row 4100 depth 1 amount `1000.00`), `income_statement_february_only` (net `1000.00`, expenses `0.00`, rent row present with `0.00`), `income_statement_loss_is_negative` (expenses exceed revenue ⇒ net_income `-…`), `income_statement_rollup_three_levels`, `income_statement_reversal_nets_to_zero`, `income_statement_branch_filter`, `income_statement_overflow_422` (two revenue lines of `i64::MAX`/2+1 halalas on separate entries), `income_statement_bad_params_422` (`invalid_date`, `invalid_range`, `unknown_branch`), `income_statement_without_permission_403_audited`, `income_statement_empty_books_200`.
- [ ] **Step 2: Run `cargo test -p erp-server --test financial`** — Expected: FAIL.
- [ ] **Step 3: Implement** `natural_balances` (SQL `SUM(debit) - SUM(credit)` per account for the given kinds and range; negate in Rust for credit-normal kinds via checked ops) and the handler; add the route.
- [ ] **Step 4: Run `cargo test -p erp-server --test financial`** — Expected: PASS.
- [ ] **Step 5: Commit** `feat(server): income statement report`.

### Task 4: Balance sheet

**Files:**
- Modify: `crates/erp-server/src/reports/financial.rs`, `crates/erp-server/src/reports/mod.rs`, `crates/erp-server/src/app.rs`
- Test: `crates/erp-server/tests/financial.rs`

**Interfaces:**
- Consumes: `natural_balances`, `rollup`, `load_chart_from` from Task 3 / Task 1.
- Produces: `pub async fn balance_sheet(...)` for `GET /reports/balance-sheet?as_of=&branch_id=` (`as_of` optional like the trial balance; absent = all dates).
  Response: `{as_of, branch_id, assets: {rows, total}, liabilities: {rows, total}, equity: {rows, total}, net_income, total_liabilities_and_equity, balanced}` where `net_income` = cumulative revenue − expenses of all entries up to `as_of` (no `from`), `total_liabilities_and_equity = liabilities.total + equity.total + net_income` (checked), `balanced = assets.total == total_liabilities_and_equity`. `rows` shaped as in Task 3.

- [ ] **Step 1: Write failing tests** with the shared scenario: `balance_sheet_end_of_march` (as_of 2026-03-31: assets `50850.00` with 1100 `49700.00` and 1200 `1150.00`; liabilities `150.00`; equity `50000.00`; net_income `700.00`; total_liabilities_and_equity `50850.00`; `balanced: true`), `balance_sheet_end_of_february_before_rent` (net_income `1000.00`, assets `51150.00`, balanced), `balance_sheet_all_dates_when_as_of_absent`, `balance_sheet_loss_year_still_balanced` (net_income negative), `balance_sheet_reversal_nets_to_zero`, `balance_sheet_branch_filter` (entries in a second branch excluded, still balanced per branch), `balance_sheet_overflow_422`, `balance_sheet_bad_params_422` (`invalid_date`, `unknown_branch`), `balance_sheet_without_permission_403_audited`, `balance_sheet_empty_books_200_balanced`.
- [ ] **Step 2: Run `cargo test -p erp-server --test financial balance_sheet`** — Expected: FAIL.
- [ ] **Step 3: Implement** the handler on one snapshot: balances of asset/liability/equity kinds to `as_of`, revenue and expense balances to `as_of` for `net_income`; add the route.
- [ ] **Step 4: Run `cargo test -p erp-server --test financial`** — Expected: PASS.
- [ ] **Step 5: Commit** `feat(server): balance sheet report`.

### Task 5: Final checks and docs

- [ ] **Step 1:** `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test` (needs Postgres, `DATABASE_URL`) — Expected: all green.
- [ ] **Step 2:** Update `README.md` (endpoint list: three new reports, parameters, `too_many_rows` applies to the ledger) and `docs/ARCHITECTURE.md` (roll-up in core; no period-closing yet, so the balance sheet carries cumulative net income) and the Phase 1 status in `docs/REQUIREMENTS.md` if it lists one.
- [ ] **Step 3:** Commit `docs: phase 1 reports`.

---

## Self-Review

- Spec coverage: REQUIREMENTS §1 الأستاذ العام (Task 2), ميزان المراجعة (done), الميزانية العمومية (Task 4), الأرباح والخسائر (Task 3). Not in this plan, by design: PDF/Excel export, backup, year-end closing entries, comparative periods, the Tauri client.
- Types: `rollup`/`RolledAccount` (Task 1) feed Tasks 3-4; `natural_balances` (Task 3) feeds Task 4; `statement_rows` (Task 1) feeds Task 2; `normal_side` comes from `AccountKind::normal_side` everywhere.
- Review Focus: unclosed books balanced (Task 4 tests), reversals (Tasks 2-4), roll-up (Tasks 1, 3), overflow / row cap (Tasks 2-4), empty books and 403 (Tasks 2-4).
