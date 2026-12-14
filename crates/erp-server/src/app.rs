use axum::{
    Extension, Json, Router,
    extract::State,
    routing::{get, patch, post},
};
use serde_json::{Value, json};

use crate::{
    accounts, auth,
    backup::{self, BackupHandle},
    company,
    error::ApiError,
    invoices, journal, masters, quotations, reports,
    state::AppState,
    stock_docs, users, vouchers, zatca,
};

/// Builds the application router with backups not configured.
pub fn router(state: AppState) -> Router {
    router_with(state, BackupHandle::unconfigured())
}

/// Builds the application router; `backup` says whether and how the server
/// makes backups.
pub fn router_with(state: AppState, backup: BackupHandle) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/auth/login", post(auth::login))
        .route("/auth/me", get(auth::me))
        .route("/accounts", get(accounts::list).post(accounts::create))
        .route("/journal", post(journal::post))
        .route("/journal/{id}/reverse", post(journal::reverse))
        .route("/reports/trial-balance", get(reports::trial_balance))
        .route(
            "/reports/account-statement",
            get(reports::account_statement),
        )
        .route("/reports/general-ledger", get(reports::general_ledger))
        .route("/reports/income-statement", get(reports::income_statement))
        .route("/reports/balance-sheet", get(reports::balance_sheet))
        .route("/vouchers/receipt", post(vouchers::receipt))
        .route("/vouchers/payment", post(vouchers::payment))
        .route("/users", get(users::list).post(users::create))
        .route("/users/{id}", patch(users::update))
        .route("/roles", get(users::roles))
        .route("/audit", get(users::audit_log))
        .route(
            "/settings/posting",
            get(masters::get_settings).put(masters::put_settings),
        )
        .route("/settings/company", get(company::get).put(company::put))
        .route(
            "/parties",
            get(masters::list_parties).post(masters::create_party),
        )
        .route("/parties/{id}", patch(masters::update_party))
        .route(
            "/warehouses",
            get(masters::list_warehouses).post(masters::create_warehouse),
        )
        .route(
            "/items",
            get(masters::list_items).post(masters::create_item),
        )
        .route("/items/{id}", patch(masters::update_item))
        .route("/invoices", get(invoices::list).post(invoices::create))
        .route("/invoices/{id}", get(invoices::get))
        .route("/invoices/{id}/zatca", post(zatca::send_invoice))
        .route("/zatca", get(zatca::status))
        .route("/zatca/onboard", post(zatca::onboard))
        .route("/zatca/retry", post(zatca::retry))
        .route(
            "/quotations",
            get(quotations::list).post(quotations::create),
        )
        .route("/quotations/{id}", get(quotations::get))
        .route("/quotations/{id}/cancel", post(quotations::cancel))
        .route("/quotations/{id}/convert", post(quotations::convert))
        .route("/stock", get(invoices::stock))
        .route(
            "/stock/adjustments",
            get(stock_docs::list_adjustments).post(stock_docs::create_adjustment),
        )
        .route("/stock/adjustments/{id}", get(stock_docs::get_adjustment))
        .route(
            "/stock/transfers",
            get(stock_docs::list_transfers).post(stock_docs::create_transfer),
        )
        .route("/stock/transfers/{id}", get(stock_docs::get_transfer))
        .route("/reports/item-movement", get(stock_docs::item_movement))
        .route("/reports/vat", get(invoices::vat_report))
        .route("/backups", get(backup::api::list).post(backup::api::run))
        .layer(Extension(backup))
        .with_state(state)
}

async fn health(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(&state.pool)
        .await?;
    Ok(Json(json!({ "status": "ok", "db": true })))
}
