use std::env;

use erp_server::{AppState, auth::bootstrap_admin, router};
use sqlx::postgres::PgPoolOptions;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let database_url = env::var("DATABASE_URL")?;
    let bind_addr = env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".to_string());

    let pool = PgPoolOptions::new().connect(&database_url).await?;
    sqlx::migrate!("../../migrations").run(&pool).await?;
    bootstrap_admin(&pool, env::var("ADMIN_PASSWORD").ok())
        .await
        .map_err(|err| format!("creating the first admin user failed: {err:?}"))?;

    let listener = tokio::net::TcpListener::bind(&bind_addr).await?;
    tracing::info!(%bind_addr, "erp-server listening");
    axum::serve(listener, router(AppState { pool })).await?;
    Ok(())
}
