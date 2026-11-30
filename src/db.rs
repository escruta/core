use crate::config::AppConfig;
use sqlx::migrate::Migrator;
use sqlx::mysql::{MySqlConnectOptions, MySqlPoolOptions};
use sqlx::MySqlPool;
use std::str::FromStr;
use std::time::Duration;

pub static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

pub async fn create_pool(config: &AppConfig) -> anyhow::Result<MySqlPool> {
    let url = config.mysql_connection_url()?;
    let options = MySqlConnectOptions::from_str(&url)?;

    let pool = MySqlPoolOptions::new()
        .max_connections(config.db_pool_size)
        .min_connections(config.db_pool_size.min(5))
        .acquire_timeout(Duration::from_secs(5))
        .max_lifetime(Duration::from_secs(1800))
        .test_before_acquire(true)
        .connect_with(options)
        .await?;

    Ok(pool)
}

/// Runs SQLx migrations, gracefully adopting databases that were previously
/// initialized by Flyway (`V1__initial_schema.sql`) so existing deployments
/// upgrade cleanly without failing on existing tables.
pub async fn run_migrations(pool: &MySqlPool) -> anyhow::Result<()> {
    let users_exists: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = DATABASE() AND table_name = 'users'",
    )
    .fetch_one(pool)
    .await?;

    if users_exists.0 > 0 {
        let sqlx_table_exists: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = DATABASE() AND table_name = '_sqlx_migrations'",
        )
        .fetch_one(pool)
        .await?;

        let needs_baseline = if sqlx_table_exists.0 == 0 {
            true
        } else {
            let count: (i64,) =
                sqlx::query_as("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = 1")
                    .fetch_one(pool)
                    .await?;
            count.0 == 0
        };

        if needs_baseline
            && let Some(first) = MIGRATOR.iter().find(|m| m.version == 1) {
                sqlx::query(
                    r#"
                    CREATE TABLE IF NOT EXISTS _sqlx_migrations (
                        version BIGINT PRIMARY KEY,
                        description TEXT NOT NULL,
                        installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
                        success BOOLEAN NOT NULL,
                        checksum BLOB NOT NULL,
                        execution_time BIGINT NOT NULL
                    )
                    "#,
                )
                .execute(pool)
                .await?;

                sqlx::query(
                    r#"
                    INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
                    VALUES (?, ?, TRUE, ?, 0)
                    "#,
                )
                .bind(first.version)
                .bind(first.description.as_ref())
                .bind(first.checksum.as_ref())
                .execute(pool)
                .await?;

                tracing::info!("Baselined existing Flyway schema into _sqlx_migrations (version 1)");
            }
    }

    MIGRATOR.run(pool).await?;
    Ok(())
}
