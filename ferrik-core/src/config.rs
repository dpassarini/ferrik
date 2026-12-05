//! Configuration loaders for Ferrik applications (`config/app.toml`, `config/database.toml`, and `.env`).

use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::error::AppError;

/// Top-level application settings from `config/app.toml` and environment overrides.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppConfig {
    pub name: String,
    #[serde(default = "default_env")]
    pub environment: String,
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_true")]
    pub ai_discovery: bool,
    #[serde(default = "default_true")]
    pub mcp_enabled: bool,
}

fn default_env() -> String {
    "development".to_string()
}

fn default_host() -> String {
    "127.0.0.1".to_string()
}

fn default_port() -> u16 {
    3000
}

fn default_true() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            name: "ferrik_app".to_string(),
            environment: default_env(),
            host: default_host(),
            port: default_port(),
            ai_discovery: true,
            mcp_enabled: true,
        }
    }
}

impl AppConfig {
    /// Loads application configuration from `config/app.toml` (if present) and applies
    /// environment variable overrides (`FERRIK_ENV`, `FERRIK_HOST`, `FERRIK_PORT`, `PORT`).
    pub fn load() -> Result<Self, AppError> {
        let _ = dotenvy::dotenv();
        Self::load_from_path(Path::new("config/app.toml"))
    }

    /// Loads application configuration from a specific TOML path and applies env overrides.
    pub fn load_from_path(path: &Path) -> Result<Self, AppError> {
        let mut cfg = if path.exists() {
            let content = std::fs::read_to_string(path)
                .map_err(|e| AppError::Config(format!("Failed to read {}: {}", path.display(), e)))?;
            toml::from_str::<AppConfig>(&content)
                .map_err(|e| AppError::Config(format!("Invalid {}: {}", path.display(), e)))?
        } else {
            AppConfig::default()
        };

        if let Ok(env) = std::env::var("FERRIK_ENV") {
            if !env.is_empty() {
                cfg.environment = env;
            }
        }
        if let Ok(host) = std::env::var("FERRIK_HOST") {
            if !host.is_empty() {
                cfg.host = host;
            }
        }
        if let Ok(port_str) = std::env::var("FERRIK_PORT").or_else(|_| std::env::var("PORT")) {
            if let Ok(port) = port_str.parse::<u16>() {
                cfg.port = port;
            }
        }

        Ok(cfg)
    }

    /// Returns the socket address string (`host:port`).
    pub fn bind_addr(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// Database connection settings from `config/database.toml` and `DATABASE_URL`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DatabaseConfig {
    #[serde(default = "default_database_url")]
    pub url: String,
    #[serde(default = "default_max_connections")]
    pub max_connections: u32,
    #[serde(default = "default_min_connections")]
    pub min_connections: u32,
}

fn default_database_url() -> String {
    "sqlite://storage/development.sqlite3?mode=rwc".to_string()
}

fn default_max_connections() -> u32 {
    10
}

fn default_min_connections() -> u32 {
    1
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            url: default_database_url(),
            max_connections: default_max_connections(),
            min_connections: default_min_connections(),
        }
    }
}

impl DatabaseConfig {
    /// Loads database configuration from `config/database.toml` and `DATABASE_URL`.
    pub fn load() -> Result<Self, AppError> {
        let _ = dotenvy::dotenv();
        Self::load_from_path(Path::new("config/database.toml"))
    }

    /// Loads database configuration from a specific TOML path and applies `DATABASE_URL`.
    pub fn load_from_path(path: &Path) -> Result<Self, AppError> {
        let mut cfg = if path.exists() {
            let content = std::fs::read_to_string(path)
                .map_err(|e| AppError::Config(format!("Failed to read {}: {}", path.display(), e)))?;
            toml::from_str::<DatabaseConfig>(&content)
                .map_err(|e| AppError::Config(format!("Invalid {}: {}", path.display(), e)))?
        } else {
            DatabaseConfig::default()
        };

        if let Ok(url) = std::env::var("DATABASE_URL") {
            if !url.is_empty() {
                cfg.url = url;
            }
        }

        Ok(cfg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn loads_defaults_when_files_missing() {
        let dir = tempdir().unwrap();
        let app = AppConfig::load_from_path(&dir.path().join("missing.toml")).unwrap();
        assert_eq!(app.name, "ferrik_app");
        assert_eq!(app.bind_addr(), "127.0.0.1:3000");

        let db = DatabaseConfig::load_from_path(&dir.path().join("missing_db.toml")).unwrap();
        assert_eq!(db.max_connections, 10);
        assert!(db.url.starts_with("sqlite://"));
    }

    #[test]
    fn loads_valid_toml_files() {
        let dir = tempdir().unwrap();
        let app_path = dir.path().join("app.toml");
        std::fs::write(
            &app_path,
            "name = \"demo\"\nenvironment = \"staging\"\nhost = \"0.0.0.0\"\nport = 4000\n",
        )
        .unwrap();
        let app = AppConfig::load_from_path(&app_path).unwrap();
        assert_eq!(app.name, "demo");
        assert_eq!(app.environment, "staging");
        assert_eq!(app.bind_addr(), "0.0.0.0:4000");

        let db_path = dir.path().join("database.toml");
        std::fs::write(
            &db_path,
            "url = \"sqlite://storage/custom.sqlite3?mode=rwc\"\nmax_connections = 25\nmin_connections = 2\n",
        )
        .unwrap();
        let db = DatabaseConfig::load_from_path(&db_path).unwrap();
        assert_eq!(db.max_connections, 25);
        assert_eq!(db.min_connections, 2);
    }

    #[test]
    fn returns_error_on_invalid_toml() {
        let dir = tempdir().unwrap();
        let bad_path = dir.path().join("bad.toml");
        std::fs::write(&bad_path, "not valid = [toml").unwrap();
        assert!(AppConfig::load_from_path(&bad_path).is_err());
        assert!(DatabaseConfig::load_from_path(&bad_path).is_err());
    }
}
