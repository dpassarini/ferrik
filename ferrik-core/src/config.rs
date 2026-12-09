//! Configuration loaders for Ferrik applications (`config/app.toml`, `config/database.toml`, and `.env`).

use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

use crate::error::AppError;

static EPHEMERAL_DEV_SECRET: LazyLock<String> = LazyLock::new(generate_secret_key);

/// Generates a new cryptographically random 256-bit (64-char hex) application secret key.
pub fn generate_secret_key() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Returns the per-process ephemeral secret key used in development/test when no explicit
/// `FERRIK_SECRET_KEY` is configured.
pub fn ephemeral_dev_secret() -> &'static str {
    EPHEMERAL_DEV_SECRET.as_str()
}

fn default_secret_key() -> String {
    ephemeral_dev_secret().to_string()
}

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
    /// When `false` (the default), HTTP `/mcp` requires a valid Agent API key or access token.
    #[serde(default)]
    pub mcp_allow_anonymous: bool,
    /// Explicit additional `Origin` values permitted to call `/mcp` from browser contexts.
    #[serde(default)]
    pub mcp_allowed_origins: Vec<String>,
    /// Secret key used to sign ephemeral OAuth2 access tokens (`FERRIK_SECRET_KEY`).
    #[serde(default = "default_secret_key", skip_serializing)]
    pub secret_key: String,
    /// Maximum allowed HTTP request body size in bytes (defaults to 1 MiB).
    #[serde(default = "default_max_body_bytes")]
    pub max_body_bytes: usize,
    /// Per-request timeout in seconds (defaults to 30s; `0` disables timeout).
    #[serde(default = "default_request_timeout_secs")]
    pub request_timeout_secs: u64,
    /// Per-client request rate limit per minute (defaults to `120`; `0` disables rate limiting).
    #[serde(default = "default_rate_limit_per_minute")]
    pub rate_limit_per_minute: u32,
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

fn default_max_body_bytes() -> usize {
    1_048_576
}

fn default_request_timeout_secs() -> u64 {
    30
}

fn default_rate_limit_per_minute() -> u32 {
    120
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
            mcp_allow_anonymous: false,
            mcp_allowed_origins: Vec::new(),
            secret_key: default_secret_key(),
            max_body_bytes: default_max_body_bytes(),
            request_timeout_secs: default_request_timeout_secs(),
            rate_limit_per_minute: default_rate_limit_per_minute(),
        }
    }
}

impl AppConfig {
    /// Loads application configuration from `config/app.toml` (if present) and applies
    /// environment variable overrides (`FERRIK_ENV`, `FERRIK_HOST`, `FERRIK_PORT`, `PORT`,
    /// `FERRIK_SECRET_KEY`, `FERRIK_MCP_ALLOW_ANONYMOUS`).
    pub fn load() -> Result<Self, AppError> {
        let _ = dotenvy::dotenv();
        Self::load_from_path(Path::new("config/app.toml"))
    }

    /// Loads application configuration from a specific TOML path and applies env overrides.
    pub fn load_from_path(path: &Path) -> Result<Self, AppError> {
        let raw_content = if path.exists() {
            Some(
                std::fs::read_to_string(path).map_err(|e| {
                    AppError::Config(format!("Failed to read {}: {}", path.display(), e))
                })?,
            )
        } else {
            None
        };
        let has_toml_secret = raw_content
            .as_deref()
            .is_some_and(|c| c.lines().any(|l| l.trim_start().starts_with("secret_key")));

        let mut cfg = if let Some(content) = raw_content {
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
        if let Ok(anon) = std::env::var("FERRIK_MCP_ALLOW_ANONYMOUS") {
            match anon.trim().to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" => cfg.mcp_allow_anonymous = true,
                "false" | "0" | "no" => cfg.mcp_allow_anonymous = false,
                _ => {}
            }
        }
        if let Ok(max_bytes) = std::env::var("FERRIK_MAX_BODY_BYTES") {
            if let Ok(parsed) = max_bytes.trim().parse::<usize>() {
                cfg.max_body_bytes = parsed;
            }
        }
        if let Ok(timeout_secs) = std::env::var("FERRIK_REQUEST_TIMEOUT_SECS") {
            if let Ok(parsed) = timeout_secs.trim().parse::<u64>() {
                cfg.request_timeout_secs = parsed;
            }
        }
        if let Ok(rpm) = std::env::var("FERRIK_RATE_LIMIT_PER_MINUTE") {
            if let Ok(parsed) = rpm.trim().parse::<u32>() {
                cfg.rate_limit_per_minute = parsed;
            }
        }

        let has_env_secret = match std::env::var("FERRIK_SECRET_KEY") {
            Ok(secret) if !secret.trim().is_empty() => {
                cfg.secret_key = secret.trim().to_string();
                true
            }
            _ => false,
        };

        if cfg.environment.eq_ignore_ascii_case("production") {
            if !(has_env_secret || has_toml_secret) {
                return Err(AppError::Config(
                    "FERRIK_SECRET_KEY must be explicitly set in production mode".to_string(),
                ));
            }
            if cfg.secret_key.len() < 32 {
                return Err(AppError::Config(
                    "FERRIK_SECRET_KEY must be at least 32 characters in production mode"
                        .to_string(),
                ));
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

/// Default maximum upload size per file (10 MiB).
pub const DEFAULT_MAX_FILE_SIZE_BYTES: usize = 10 * 1024 * 1024;

/// Top-level storage settings loaded from `config/storage.toml` and environment overrides.
///
/// Inspired by Rails ActiveStorage's `config/storage.yml`, supporting multiple named services
/// (e.g. `local`, `s3`, `minio`, `r2`) with one active `default_service`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageConfig {
    /// Name of the default service key in `services` (defaults to `"local"`).
    #[serde(default = "default_storage_service_name")]
    pub default_service: String,
    /// Maximum allowed file size in bytes for uploads (defaults to 10 MiB).
    #[serde(default = "default_max_file_size_bytes")]
    pub max_file_size_bytes: usize,
    /// Named storage adapter configurations.
    #[serde(default = "default_storage_services")]
    pub services: BTreeMap<String, StorageAdapterConfig>,
}

/// Configuration for a single named storage adapter.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "adapter", rename_all = "snake_case")]
pub enum StorageAdapterConfig {
    /// Local filesystem adapter (Rails `Disk` service equivalent).
    Local(LocalStorageConfig),
    /// Amazon S3 and S3-compatible object storage (MinIO, Cloudflare R2, Spaces).
    S3(S3StorageConfig),
}

/// Configuration for [`crate::storage::LocalStorageAdapter`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocalStorageConfig {
    /// Directory where blobs are stored (defaults to `"storage/blobs"`).
    #[serde(default = "default_local_storage_root")]
    pub root: String,
    /// Optional base URL prefix for signed local download/upload URLs (e.g. `"https://example.com"`).
    /// When empty, relative URLs (`/storage/disk/<token>`) are generated.
    #[serde(default)]
    pub public_base_url: Option<String>,
}

impl Default for LocalStorageConfig {
    fn default() -> Self {
        Self {
            root: default_local_storage_root(),
            public_base_url: None,
        }
    }
}

/// Configuration for [`crate::storage::S3StorageAdapter`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct S3StorageConfig {
    /// Target S3 bucket name.
    pub bucket: String,
    /// AWS region (defaults to `"us-east-1"`).
    #[serde(default = "default_s3_region")]
    pub region: String,
    /// Custom S3 endpoint URL for MinIO, Cloudflare R2, DigitalOcean Spaces, or LocalStack.
    #[serde(default)]
    pub endpoint: Option<String>,
    /// Use path-style URLs (`endpoint/bucket/key`) instead of virtual-hosted style.
    /// Automatically enabled when a custom `endpoint` is set unless explicitly `false`.
    #[serde(default)]
    pub force_path_style: bool,
    /// Access key ID (overridden by `FERRIK_S3_ACCESS_KEY_ID` or `AWS_ACCESS_KEY_ID`).
    #[serde(default, skip_serializing)]
    pub access_key_id: String,
    /// Secret access key (overridden by `FERRIK_S3_SECRET_ACCESS_KEY` or `AWS_SECRET_ACCESS_KEY`).
    #[serde(default, skip_serializing)]
    pub secret_access_key: String,
    /// Optional temporary session token (overridden by `FERRIK_S3_SESSION_TOKEN` or `AWS_SESSION_TOKEN`).
    #[serde(default, skip_serializing)]
    pub session_token: Option<String>,
    /// Optional key prefix applied to all objects stored by this adapter.
    #[serde(default)]
    pub prefix: Option<String>,
}

fn default_storage_service_name() -> String {
    "local".to_string()
}

fn default_max_file_size_bytes() -> usize {
    DEFAULT_MAX_FILE_SIZE_BYTES
}

fn default_local_storage_root() -> String {
    "storage/blobs".to_string()
}

fn default_s3_region() -> String {
    "us-east-1".to_string()
}

fn default_storage_services() -> BTreeMap<String, StorageAdapterConfig> {
    let mut map = BTreeMap::new();
    map.insert(
        "local".to_string(),
        StorageAdapterConfig::Local(LocalStorageConfig::default()),
    );
    map
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            default_service: default_storage_service_name(),
            max_file_size_bytes: default_max_file_size_bytes(),
            services: default_storage_services(),
        }
    }
}

impl StorageConfig {
    /// Loads storage configuration from `config/storage.toml` (if present) and applies
    /// environment variable overrides.
    pub fn load() -> Result<Self, AppError> {
        let _ = dotenvy::dotenv();
        Self::load_from_path(Path::new("config/storage.toml"))
    }

    /// Loads storage configuration from a specific TOML path and applies env overrides.
    pub fn load_from_path(path: &Path) -> Result<Self, AppError> {
        let mut cfg = if path.exists() {
            let content = std::fs::read_to_string(path).map_err(|e| {
                AppError::Config(format!("Failed to read {}: {}", path.display(), e))
            })?;
            toml::from_str::<StorageConfig>(&content)
                .map_err(|e| AppError::Config(format!("Invalid {}: {}", path.display(), e)))?
        } else {
            StorageConfig::default()
        };

        if cfg.services.is_empty() {
            cfg.services = default_storage_services();
        }

        if let Ok(service) = std::env::var("FERRIK_STORAGE_SERVICE") {
            let trimmed = service.trim();
            if !trimmed.is_empty() {
                cfg.default_service = trimmed.to_string();
            }
        }
        if let Ok(max_bytes) = std::env::var("FERRIK_STORAGE_MAX_FILE_BYTES") {
            if let Ok(parsed) = max_bytes.trim().parse::<usize>() {
                cfg.max_file_size_bytes = parsed;
            }
        }

        let env_local_root = std::env::var("FERRIK_STORAGE_ROOT")
            .ok()
            .filter(|v| !v.trim().is_empty());
        let env_s3_access = std::env::var("FERRIK_S3_ACCESS_KEY_ID")
            .or_else(|_| std::env::var("AWS_ACCESS_KEY_ID"))
            .ok()
            .filter(|v| !v.trim().is_empty());
        let env_s3_secret = std::env::var("FERRIK_S3_SECRET_ACCESS_KEY")
            .or_else(|_| std::env::var("AWS_SECRET_ACCESS_KEY"))
            .ok()
            .filter(|v| !v.trim().is_empty());
        let env_s3_token = std::env::var("FERRIK_S3_SESSION_TOKEN")
            .or_else(|_| std::env::var("AWS_SESSION_TOKEN"))
            .ok()
            .filter(|v| !v.trim().is_empty());
        let env_s3_region = std::env::var("FERRIK_S3_REGION")
            .or_else(|_| std::env::var("AWS_REGION"))
            .ok()
            .filter(|v| !v.trim().is_empty());
        let env_s3_bucket = std::env::var("FERRIK_S3_BUCKET")
            .ok()
            .filter(|v| !v.trim().is_empty());
        let env_s3_endpoint = std::env::var("FERRIK_S3_ENDPOINT")
            .ok()
            .filter(|v| !v.trim().is_empty());

        for adapter in cfg.services.values_mut() {
            match adapter {
                StorageAdapterConfig::Local(local) => {
                    if let Some(root) = &env_local_root {
                        local.root = root.clone();
                    }
                }
                StorageAdapterConfig::S3(s3) => {
                    if s3.access_key_id.is_empty() {
                        if let Some(k) = &env_s3_access {
                            s3.access_key_id = k.clone();
                        }
                    }
                    if s3.secret_access_key.is_empty() {
                        if let Some(s) = &env_s3_secret {
                            s3.secret_access_key = s.clone();
                        }
                    }
                    if s3.session_token.is_none() {
                        if let Some(t) = &env_s3_token {
                            s3.session_token = Some(t.clone());
                        }
                    }
                    if let Some(r) = &env_s3_region {
                        if s3.region.is_empty() {
                            s3.region = r.clone();
                        }
                    }
                    if s3.bucket.is_empty() {
                        if let Some(b) = &env_s3_bucket {
                            s3.bucket = b.clone();
                        }
                    }
                    if s3.endpoint.is_none() {
                        if let Some(ep) = &env_s3_endpoint {
                            s3.endpoint = Some(ep.clone());
                        }
                    }
                }
            }
        }

        if !cfg.services.contains_key(&cfg.default_service) {
            return Err(AppError::Config(format!(
                "Default storage service '{}' is not defined in config/storage.toml",
                cfg.default_service
            )));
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

    #[test]
    fn enforces_explicit_strong_secret_key_in_production() {
        let dir = tempdir().unwrap();
        std::env::remove_var("FERRIK_SECRET_KEY");

        let missing_secret = dir.path().join("prod_missing.toml");
        std::fs::write(&missing_secret, "name = \"prod_app\"\nenvironment = \"production\"\n")
            .unwrap();
        assert!(AppConfig::load_from_path(&missing_secret).is_err());

        let short_secret = dir.path().join("prod_short.toml");
        std::fs::write(
            &short_secret,
            "name = \"prod_app\"\nenvironment = \"production\"\nsecret_key = \"too-short\"\n",
        )
        .unwrap();
        assert!(AppConfig::load_from_path(&short_secret).is_err());

        let strong = generate_secret_key();
        assert_eq!(strong.len(), 64);
        let valid_prod = dir.path().join("prod_valid.toml");
        std::fs::write(
            &valid_prod,
            format!(
                "name = \"prod_app\"\nenvironment = \"production\"\nsecret_key = \"{}\"\n",
                strong
            ),
        )
        .unwrap();
        let loaded = AppConfig::load_from_path(&valid_prod).unwrap();
        assert_eq!(loaded.secret_key, strong);
    }
}
