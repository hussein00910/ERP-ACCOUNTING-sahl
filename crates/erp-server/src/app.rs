use axum::{
    Json, Router,
    extract::State,
    routing::{get, post},
};
use serde_json::{Value, json};

use crate::{accounts, auth, error::ApiError, journal, reports, state::AppState, vouchers};

/// Builds the application router.
pub fn router(state: AppState) -> Router {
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
        .with_state(state)
}

async fn health(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(&state.pool)
        .await?;
    Ok(Json(json!({ "status": "ok", "db": true })))
}
