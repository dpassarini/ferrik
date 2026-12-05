//! Multi-database SeaORM connection helpers with automatic SQLite directory provisioning.

use sea_orm::{ConnectOptions, ConnectionTrait, Database, DatabaseConnection};
use std::path::Path;

use crate::config::DatabaseConfig;
use crate::error::AppError;

fn is_sqlite_url(database_url: &str) -> bool {
    database_url.starts_with("sqlite:")
}

fn is_sqlite_memory_url(database_url: &str) -> bool {
    database_url == "sqlite::memory:"
        || database_url.starts_with("sqlite::memory:?")
        || database_url == "sqlite://:memory:"
        || database_url.starts_with("sqlite://:memory:?")
}

/// Connects to the database specified by [`DatabaseConfig`].
///
/// For SQLite file URLs (e.g. `sqlite://storage/development.sqlite3?mode=rwc`),
/// this automatically creates the parent directory if it does not exist.
/// For SQLite connections, `PRAGMA foreign_keys = ON` is enabled automatically.
pub async fn connect_with_config(config: &DatabaseConfig) -> Result<DatabaseConnection, AppError> {
    ensure_sqlite_parent_dir(&config.url)?;

    let mut opts = ConnectOptions::new(config.url.clone());
    if is_sqlite_memory_url(&config.url) {
        opts.max_connections(1).min_connections(1);
    } else {
        opts.max_connections(config.max_connections)
            .min_connections(config.min_connections);
    }
    opts.sqlx_logging(false);

    let conn = Database::connect(opts).await?;
    if is_sqlite_url(&config.url) {
        conn.execute_unprepared("PRAGMA foreign_keys = ON").await?;
    }
    Ok(conn)
}

/// Connects to a database using a raw connection URL.
pub async fn connect(database_url: &str) -> Result<DatabaseConnection, AppError> {
    let config = DatabaseConfig {
        url: database_url.to_string(),
        ..DatabaseConfig::default()
    };
    connect_with_config(&config).await
}

/// Connects to an isolated in-memory SQLite database (used by `ferrik::testing::TestApp`).
#[cfg(feature = "db-sqlite")]
pub async fn connect_in_memory() -> Result<DatabaseConnection, AppError> {
    let mut opts = ConnectOptions::new("sqlite::memory:".to_string());
    opts.max_connections(1).min_connections(1).sqlx_logging(false);
    let conn = Database::connect(opts).await?;
    conn.execute_unprepared("PRAGMA foreign_keys = ON").await?;
    Ok(conn)
}

/// Ensures the parent directory exists when using a file-backed SQLite connection URL.
pub fn ensure_sqlite_parent_dir(database_url: &str) -> Result<(), AppError> {
    let Some(rest) = database_url.strip_prefix("sqlite://") else {
        return Ok(());
    };
    let path_part = rest.split('?').next().unwrap_or("");
    if path_part.is_empty() || path_part == ":memory:" {
        return Ok(());
    }
    if let Some(parent) = Path::new(path_part).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| {
                AppError::Config(format!(
                    "Failed to create SQLite directory {}: {}",
                    parent.display(),
                    e
                ))
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn connects_in_memory_sqlite() {
        let conn = connect_in_memory().await.unwrap();
        conn.ping().await.unwrap();
    }

    #[tokio::test]
    async fn auto_creates_sqlite_parent_directory() {
        let dir = tempdir().unwrap();
        let db_file = dir.path().join("nested/storage/dev.sqlite3");
        let url = format!("sqlite://{}?mode=rwc", db_file.display());
        let conn = connect(&url).await.unwrap();
        conn.ping().await.unwrap();
        assert!(db_file.exists());
    }

    #[test]
    fn ignores_non_sqlite_and_memory_urls() {
        ensure_sqlite_parent_dir("postgres://localhost/ferrik").unwrap();
        ensure_sqlite_parent_dir("sqlite::memory:").unwrap();
        ensure_sqlite_parent_dir("sqlite://:memory:").unwrap();
    }
}
