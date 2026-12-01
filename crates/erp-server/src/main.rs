use std::env;

use erp_server::backup::{
    config::backup_from_env,
    schedule::{run_scheduler, startup_sweep},
};
use erp_server::{AppState, auth::bootstrap_admin, router_with};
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

    // Before anything is started: a wrong backup setting stops the server
    // (the message names the variable, never its value).
    let (backup, schedule) = backup_from_env(&database_url, |name| {
        env::var_os(name).map(|value| value.to_string_lossy().into_owned())
    })
    .map_err(|err| format!("backup configuration: {err}"))?;

    let pool = PgPoolOptions::new().connect(&database_url).await?;
    sqlx::migrate!("../../migrations").run(&pool).await?;
    bootstrap_admin(&pool, env::var("ADMIN_PASSWORD").ok())
        .await
        .map_err(|err| format!("creating the first admin user failed: {err}"))?;

    // Bound before the sweep: a second server on the same address must not
    // fail the first one's running backup.
    let listener = tokio::net::TcpListener::bind(&bind_addr).await?;
    startup_sweep(&pool, &backup).await;
    if !backup.is_configured() {
        tracing::warn!("backups are not configured (ERP_BACKUP_DIR and ERP_BACKUP_RECIPIENT)");
    } else {
        if !backup.offsite_configured() {
            tracing::warn!(
                "backups have no off-machine copy (ERP_BACKUP_OFFSITE): losing this machine loses them"
            );
        }
        tokio::spawn(run_scheduler(pool.clone(), backup.clone(), schedule));
        tracing::info!(
            offsite = backup.offsite_configured(),
            "daily backups scheduled"
        );
    }
    tracing::info!(%bind_addr, "erp-server listening");
    axum::serve(listener, router_with(AppState { pool }, backup)).await?;
    Ok(())
}
