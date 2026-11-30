# Phase 1 Server Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A multi-user HTTP server (Rust) that connects `erp-core` to PostgreSQL and exposes login, permissions, audit log, chart of accounts, journal entries (post/reverse), vouchers, account statement and trial balance.

**Architecture:** New crate `crates/erp-server` (axum + sqlx). Every posting is validated by `erp-core` first, then written in one DB transaction; the database triggers in `migrations/0001` stay as the second line of defence. Every state-changing request writes an append-only audit row in the same transaction.

**Tech Stack:** Rust 2024 edition, axum, tokio, sqlx (postgres, migrate), serde, argon2, tracing. PostgreSQL 14+. Dependency versions: latest stable at implementation time, pinned by `Cargo.lock`.

**Spec:** `docs/REQUIREMENTS.md`, `docs/ARCHITECTURE.md`

## Global Constraints

- Money is `i64` halalas, never floats; JSON carries money as a string `"123.45"` parsed by `Money::parse` (max 2 decimals).
- `unsafe_code = "forbid"` (workspace lint); `cargo clippy -- -D warnings` clean.
- Posted entries are never updated or deleted; correction is a reversal entry only.
- Every entry belongs to one branch (`branch_id`, default branch code `01`) and carries `source_type` / `source_id`.
- Every state-changing operation is recorded in the audit log with the acting user.
- UI strings and error messages returned to clients are Arabic with an English `code` field.
- Base currency is SAR; multi-currency is Phase 4 and out of scope here.
- ZATCA is out of scope (reviewed from the official source before that module).

## Review Focus

- Unbalanced or single-line entry sent over HTTP → `422` with code `unbalanced` / `too_few_lines`, nothing written.
- Two users posting a reversal of the same entry at once → exactly one succeeds, the other gets `409 already_reversed`.
- Posting to a group (non-postable) or unknown account → `422`, nothing written.
- Request without a token, with an expired token, or from a role lacking the permission → `401` / `403`, and the denied attempt is audited.
- Amount like `"10.999"`, `"-5"`, `""`, or one overflowing `i64` → `422 invalid_amount`.

---

## File Structure

- `crates/erp-server/Cargo.toml`, `src/main.rs` — startup, config from env (`DATABASE_URL`, `BIND_ADDR`).
- `src/app.rs` — `fn router(state: AppState) -> Router`.
- `src/state.rs` — `AppState { pool: PgPool }`.
- `src/error.rs` — `ApiError` → JSON `{code, message_ar}` + status.
- `src/auth.rs` — password hashing, session tokens, `AuthUser` extractor, permission check.
- `src/audit.rs` — `audit(tx, user, action, target)`.
- `src/accounts.rs`, `src/journal.rs`, `src/vouchers.rs`, `src/reports.rs` — route handlers per area.
- `migrations/0002_users_audit.sql` — users, roles, permissions, sessions, audit log.
- `crates/erp-server/tests/` — integration tests; each uses `#[sqlx::test(migrations = "../../migrations")]` (needs `DATABASE_URL`).

---

### Task 1: Server skeleton and health check

**Files:**
- Modify: `Cargo.toml` (add member `crates/erp-server`)
- Create: `crates/erp-server/Cargo.toml`, `src/main.rs`, `src/app.rs`, `src/state.rs`, `src/error.rs`
- Test: `crates/erp-server/tests/health.rs`

**Interfaces:**
- Produces: `pub fn router(state: AppState) -> Router`; `pub struct AppState { pub pool: PgPool }`; `pub enum ApiError` with `IntoResponse` producing `{"code": "...", "message_ar": "..."}`; lib target `erp_server` so tests can call `router`.

- [ ] **Step 1: Write failing test `health_returns_ok_and_db_ok`** — `GET /health` returns `200` and body `{"status":"ok","db":true}`.
- [ ] **Step 2: Run `cargo test -p erp-server health`** — Expected: FAIL (crate missing).
- [ ] **Step 3: Implement the crate** with `router`, `/health` running `SELECT 1`, `ApiError` variants: `Unauthorized`, `Forbidden`, `NotFound`, `Conflict(&'static str)`, `Unprocessable(&'static str)`, `Internal`.
- [ ] **Step 4: Run `cargo test -p erp-server health`** — Expected: PASS.
- [ ] **Step 5: Commit** `feat(server): axum skeleton with health check`.

### Task 2: Users, roles, login, audit log

**Files:**
- Create: `migrations/0002_users_audit.sql`, `src/auth.rs`, `src/audit.rs`
- Test: `crates/erp-server/tests/auth.rs`

**Interfaces:**
- Consumes: Task 1 `router`, `ApiError`.
- Produces: tables `users(id, username UNIQUE, password_hash, role_id, active)`, `roles(id, name)`, `role_permissions(role_id, permission)`, `sessions(token_hash, user_id, expires_at)`, `audit_log(id, at, user_id, action, target_type, target_id, details jsonb)` with UPDATE/DELETE/TRUNCATE forbidden by trigger (same pattern as `forbid_journal_mutation`); extractor `AuthUser { id: i64, permissions: HashSet<String> }` with `fn require(&self, perm: &str) -> Result<(), ApiError>`; `pub async fn audit(tx: &mut Transaction<'_, Postgres>, user: i64, action: &str, target_type: &str, target_id: Option<i64>, details: serde_json::Value) -> Result<(), ApiError>`; `POST /auth/login {username,password}` → `{token}`; seeded role `admin` (all permissions: `accounts.write`, `journal.post`, `journal.reverse`, `reports.read`, `users.manage`) and role `accountant`; first admin created from env `ADMIN_PASSWORD` at startup if no users exist.

- [ ] **Step 1: Write failing tests** `login_ok_returns_token`, `login_wrong_password_401_and_audited`, `protected_route_without_token_401`, `audit_log_rejects_update_and_delete` (direct SQL, expects error text containing "not allowed").
- [ ] **Step 2: Run `cargo test -p erp-server --test auth`** — Expected: FAIL.
- [ ] **Step 3: Implement** migration, Argon2id hashing (`argon2` crate defaults), random 32-byte token stored only as SHA-256 hash, 12-hour expiry.
- [ ] **Step 4: Run tests** — Expected: PASS.
- [ ] **Step 5: Commit** `feat(server): users, roles, login and append-only audit log`.

### Task 3: Chart of accounts API

**Files:**
- Create: `src/accounts.rs`
- Test: `crates/erp-server/tests/accounts.rs`

**Interfaces:**
- Consumes: `AuthUser::require("accounts.write")`, `audit`, `erp_core::{Chart, Account, AccountKind}`.
- Produces: `GET /accounts` → list ordered by code; `POST /accounts {code,name_ar,name_en,kind,parent_code}` → `201`; helper `pub async fn load_chart(pool: &PgPool) -> Result<erp_core::Chart, ApiError>` used by Task 4.

- [ ] **Step 1: Write failing tests** `create_group_then_leaf`, `leaf_kind_must_match_parent_422`, `duplicate_code_409`, `viewer_without_permission_403_and_audited`.
- [ ] **Step 2: Run `cargo test -p erp-server --test accounts`** — Expected: FAIL.
- [ ] **Step 3: Implement handlers**; validate by building the candidate through `erp_core::Chart::add` before the insert so core and DB agree on rules.
- [ ] **Step 4: Run tests** — Expected: PASS.
- [ ] **Step 5: Commit** `feat(server): chart of accounts endpoints`.

### Task 4: Journal posting and reversal

**Files:**
- Create: `src/journal.rs`
- Test: `crates/erp-server/tests/journal.rs`

**Interfaces:**
- Consumes: `load_chart`, `erp_core::{JournalEntry, JournalLine, Date, BranchId, JournalError}`, `audit`.
- Produces: `POST /journal {date, branch_id?, memo, lines:[{account, debit?, credit?, memo?}]}` → `201 {id}`; `POST /journal/{id}/reverse {date, memo}` → `201 {id}`; `pub async fn post_entry(tx, user, entry: &JournalEntry, source_type: &str, source_id: Option<i64>) -> Result<i64, ApiError>` reused by Task 5; mapping `JournalError` → `422` codes `too_few_lines`, `invalid_line`, `unknown_account`, `not_postable`, `unbalanced`; `AlreadyReversed` / `CannotReverseReversal` → `409`.

- [ ] **Step 1: Write failing tests** (sale 1000.00 + 15% VAT = 1150.00 scenario from core): `post_balanced_entry_201`, `unbalanced_422_nothing_written`, `single_line_422`, `group_account_422`, `bad_amount_strings_422` (`"10.999"`, `"-5"`, `""`, `"99999999999999999999"`), `reverse_twice_409`, `reverse_a_reversal_409`, `concurrent_reverse_exactly_one_wins` (two tasks via `tokio::join!`), `branch_defaults_to_01`.
- [ ] **Step 2: Run `cargo test -p erp-server --test journal`** — Expected: FAIL.
- [ ] **Step 3: Implement** — one transaction: insert entry + lines, `audit`, commit; reversal relies on the `reverses_entry_id UNIQUE` constraint, mapping the unique violation to `409 already_reversed`.
- [ ] **Step 4: Run tests** — Expected: PASS.
- [ ] **Step 5: Commit** `feat(server): post and reverse journal entries`.

### Task 5: Receipt and payment vouchers

**Files:**
- Create: `src/vouchers.rs`
- Test: `crates/erp-server/tests/vouchers.rs`

**Interfaces:**
- Consumes: `post_entry`.
- Produces: `POST /vouchers/receipt {date, branch_id?, cash_account, counter_account, amount, memo}` → debit cash, credit counter; `POST /vouchers/payment {...}` → debit counter, credit cash; both use `source_type = "receipt_voucher"` / `"payment_voucher"`, `source_id` = per-type sequence number returned as `voucher_no`.

- [ ] **Step 1: Write failing tests** `receipt_posts_cash_debit`, `payment_posts_cash_credit`, `zero_amount_422`, `voucher_numbers_increase_without_gaps_under_concurrency`.
- [ ] **Step 2: Run `cargo test -p erp-server --test vouchers`** — Expected: FAIL.
- [ ] **Step 3: Implement** with a `voucher_sequences(kind PRIMARY KEY, last_no)` table (add to a new migration `0003_vouchers.sql`), incremented with `UPDATE ... RETURNING` inside the posting transaction.
- [ ] **Step 4: Run tests** — Expected: PASS.
- [ ] **Step 5: Commit** `feat(server): receipt and payment vouchers`.

### Task 6: Account statement and trial balance

**Files:**
- Create: `src/reports.rs`
- Test: `crates/erp-server/tests/reports.rs`

**Interfaces:**
- Consumes: views `trial_balance`, `trial_balance_by_branch`; `AuthUser::require("reports.read")`.
- Produces: `GET /reports/trial-balance?branch_id=` → rows `{code,name_ar,debit,credit}` plus `total_debit`, `total_credit`, `balanced: bool`; `GET /reports/account-statement?account=&from=&to=&branch_id=` → opening balance, rows `{date, entry_id, memo, debit, credit, running_balance}`, closing balance (running balance follows the account's normal side).

- [ ] **Step 1: Write failing tests** `trial_balance_totals_equal`, `trial_balance_limited_to_branch`, `statement_running_balance_asset_vs_revenue`, `statement_opening_balance_before_from_date`, `reversed_entry_nets_to_zero_in_statement`.
- [ ] **Step 2: Run `cargo test -p erp-server --test reports`** — Expected: FAIL.
- [ ] **Step 3: Implement** with SQL window function for the running balance; money formatted via `Money`'s `Display`.
- [ ] **Step 4: Run tests** — Expected: PASS.
- [ ] **Step 5: Commit** `feat(server): trial balance and account statement`.

### Task 7: Final checks

- [ ] **Step 1:** `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test` — Expected: all green.
- [ ] **Step 2:** Update `docs/ARCHITECTURE.md` roadmap (server done) and `README.md` (how to run with `DATABASE_URL`).
- [ ] **Step 3:** Commit and push.

---

## Self-Review

- Spec coverage: users/permissions/audit (Task 2), chart (3), journal + reversal (4), vouchers (5), statement + trial balance (6). Not in this plan, by design: general ledger across all accounts, balance sheet and P&L (next plan), PDF/Excel export, backup, the Tauri client.
- Types: `post_entry` (Task 4) is the only posting path used by Task 5; `load_chart` (Task 3) is used by Task 4.
