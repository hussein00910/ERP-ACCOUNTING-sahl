//! Integration tests against the real PostgreSQL client tools and a real server.
//! They need `DATABASE_URL` (like the server tests) and `pg_dump`, `pg_restore`
//! and `psql` on `PATH`.

use erp_backup::{BackupError, PgConn, PgTools};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use std::str::FromStr;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(120);

fn base_url() -> String {
    std::env::var("DATABASE_URL").expect("DATABASE_URL must be set for the integration tests")
}

async fn current_database(pool: &PgPool) -> String {
    sqlx::query_scalar("SELECT current_database()")
        .fetch_one(pool)
        .await
        .unwrap()
}

fn conn_for(database: &str) -> PgConn {
    PgConn::from_url(&base_url())
        .unwrap()
        .with_database(database)
}

async fn pool_for(database: &str) -> PgPool {
    let options = PgConnectOptions::from_str(&base_url())
        .unwrap()
        .database(database);
    PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .unwrap()
}

async fn count(pool: &PgPool, table: &str) -> i64 {
    sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn user_relations(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public'",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Creates a blank database next to the test database; returns its name.
async fn create_blank(pool: &PgPool, source: &str) -> String {
    // Database names are limited to 63 bytes and the test database's name already
    // uses them all, so derive a shorter, still unique name from its tail.
    let tail = &source[source.len().saturating_sub(40)..];
    let name = format!("restore_{tail}");
    sqlx::query(AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"
    )))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(AssertSqlSafe(format!("CREATE DATABASE \"{name}\"")))
        .execute(pool)
        .await
        .unwrap();
    name
}

async fn drop_database(pool: &PgPool, name: &str) {
    sqlx::query(AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"
    )))
    .execute(pool)
    .await
    .unwrap();
}

#[sqlx::test(migrations = "../../migrations")]
async fn dump_reports_version_and_lists_entries(pool: PgPool) {
    let conn = conn_for(&current_database(&pool).await);
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("erp.dump");
    let tools = PgTools::default();

    let version = tools.dump(&conn, &out, TIMEOUT).await.unwrap();
    assert!(version.starts_with("pg_dump (PostgreSQL)"), "{version}");
    assert!(std::fs::metadata(&out).unwrap().len() > 0);
    assert!(tools.toc_entries(&out).await.unwrap() > 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn restore_into_a_blank_database_reproduces_the_data(pool: PgPool) {
    let source = current_database(&pool).await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("erp.dump");
    let tools = PgTools::default();
    tools.dump(&conn_for(&source), &out, TIMEOUT).await.unwrap();

    let target = create_blank(&pool, &source).await;
    let target_conn = conn_for(&target);
    tools.ensure_empty(&target_conn).await.unwrap();
    tools
        .restore_into_empty(&target_conn, &out, TIMEOUT)
        .await
        .unwrap();

    let target_pool = pool_for(&target).await;
    for table in ["roles", "role_permissions"] {
        let expected = count(&pool, table).await;
        assert!(expected > 0, "{table} should be seeded by the migrations");
        assert_eq!(count(&target_pool, table).await, expected, "{table}");
    }
    assert_eq!(
        user_relations(&target_pool).await,
        user_relations(&pool).await
    );
    target_pool.close().await;
    drop_database(&pool, &target).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn restore_into_a_non_empty_database_is_refused_and_changes_nothing(pool: PgPool) {
    let source = current_database(&pool).await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("erp.dump");
    let tools = PgTools::default();
    let conn = conn_for(&source);
    tools.dump(&conn, &out, TIMEOUT).await.unwrap();

    let roles = count(&pool, "roles").await;
    let permissions = count(&pool, "role_permissions").await;
    let relations = user_relations(&pool).await;

    assert!(matches!(
        tools.ensure_empty(&conn).await,
        Err(BackupError::TargetNotEmpty)
    ));
    assert!(matches!(
        tools.restore_into_empty(&conn, &out, TIMEOUT).await,
        Err(BackupError::TargetNotEmpty)
    ));

    assert_eq!(count(&pool, "roles").await, roles);
    assert_eq!(count(&pool, "role_permissions").await, permissions);
    assert_eq!(user_relations(&pool).await, relations);
}

/// A blank database that gets one extra statement; `ensure_empty` must refuse it.
async fn assert_refused_after(pool: &PgPool, label: &str, setup: &str) {
    let source = current_database(pool).await;
    let tail = &source[source.len().saturating_sub(30)..];
    let name = format!("blank_{}_{}", label, tail);
    sqlx::query(AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"
    )))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(AssertSqlSafe(format!("CREATE DATABASE \"{name}\"")))
        .execute(pool)
        .await
        .unwrap();
    let tools = PgTools::default();
    let conn = conn_for(&name);
    tools
        .ensure_empty(&conn)
        .await
        .unwrap_or_else(|e| panic!("a fresh database must pass ({label}): {e}"));

    let target = pool_for(&name).await;
    sqlx::raw_sql(AssertSqlSafe(setup.to_string()))
        .execute(&target)
        .await
        .unwrap();
    target.close().await;

    let dir = tempfile::tempdir().unwrap();
    let dump = dir.path().join("erp.dump");
    tools
        .dump(&conn_for(&source), &dump, TIMEOUT)
        .await
        .unwrap();
    let refused = matches!(
        tools.ensure_empty(&conn).await,
        Err(BackupError::TargetNotEmpty)
    );
    let restore_refused = matches!(
        tools.restore_into_empty(&conn, &dump, TIMEOUT).await,
        Err(BackupError::TargetNotEmpty)
    );
    drop_database(pool, &name).await;
    assert!(refused, "{label}: ensure_empty must refuse");
    assert!(restore_refused, "{label}: restore must be refused");
}

#[sqlx::test(migrations = "../../migrations")]
async fn databases_with_any_non_system_object_are_not_empty(pool: PgPool) {
    for (label, setup) in [
        (
            "func",
            "CREATE FUNCTION public.f() RETURNS int LANGUAGE sql AS 'SELECT 1'",
        ),
        ("enum", "CREATE TYPE public.mood AS ENUM ('a', 'b')"),
        (
            "domain",
            "CREATE DOMAIN public.posint AS int CHECK (VALUE > 0)",
        ),
        ("comp", "CREATE TYPE public.pair AS (a int, b int)"),
        ("schema", "CREATE SCHEMA extra"),
        ("seq", "CREATE SEQUENCE public.s"),
        // Extension-owned objects (functions, types) in a non-system schema.
        ("ext", "CREATE EXTENSION hstore"),
        (
            "extsch",
            "CREATE SCHEMA x; CREATE EXTENSION citext SCHEMA x",
        ),
    ] {
        assert_refused_after(&pool, label, setup).await;
    }
}
