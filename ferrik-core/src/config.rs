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

/// Default maximum number of entries held in [`crate::cache::MemoryStore`].
pub const DEFAULT_MEMORY_CACHE_MAX_ENTRIES: usize = 10_000;

/// Default network timeout (in milliseconds) for Redis and Memcached adapters.
pub const DEFAULT_CACHE_IO_TIMEOUT_MS: u64 = 2_000;

/// Top-level cache configuration loaded from `config/cache.toml` and environment overrides.
///
/// Inspired by Rails `ActiveSupport::Cache`, supporting named stores (`memory_store`,
/// `memcached`, `redis`) with one active `default_store`, optional key `namespace`,
/// and optional `default_ttl_secs`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CacheConfig {
    /// Name of the active store key in `stores` (defaults to `"memory_store"`).
    #[serde(default = "default_cache_store_name")]
    pub default_store: String,
    /// Optional key prefix applied to every cache key (e.g. `"my_app:production"`).
    #[serde(default)]
    pub namespace: Option<String>,
    /// Optional default TTL in seconds when callers pass `None` for `expires_in`.
    #[serde(default)]
    pub default_ttl_secs: Option<u64>,
    /// Named cache backend configurations.
    #[serde(default = "default_cache_stores")]
    pub stores: BTreeMap<String, CacheAdapterConfig>,
}

/// Configuration for a single named cache backend adapter.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "adapter", rename_all = "snake_case")]
pub enum CacheAdapterConfig {
    /// In-process thread-safe memory store (Rails `ActiveSupport::Cache::MemoryStore`).
    MemoryStore(MemoryStoreConfig),
    /// Memcached client over TCP ASCII protocol (Rails `ActiveSupport::Cache::MemCacheStore`).
    Memcached(MemcachedConfig),
    /// Redis client over TCP RESP2 protocol (Rails `ActiveSupport::Cache::RedisCacheStore`).
    Redis(RedisConfig),
}

/// Configuration for [`crate::cache::MemoryStore`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemoryStoreConfig {
    /// Maximum number of entries retained in memory before evicting oldest entries (`0` = unbounded).
    #[serde(default = "default_memory_cache_max_entries")]
    pub max_entries: usize,
}

impl Default for MemoryStoreConfig {
    fn default() -> Self {
        Self {
            max_entries: default_memory_cache_max_entries(),
        }
    }
}

/// Configuration for [`crate::cache::MemcachedAdapter`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemcachedConfig {
    /// One or more `host:port` Memcached server addresses (defaults to `["127.0.0.1:11211"]`).
    #[serde(default = "default_memcached_servers")]
    pub servers: Vec<String>,
    /// TCP connect & read/write timeout in milliseconds (defaults to `2000`).
    #[serde(default = "default_cache_io_timeout_ms")]
    pub timeout_ms: u64,
}

impl Default for MemcachedConfig {
    fn default() -> Self {
        Self {
            servers: default_memcached_servers(),
            timeout_ms: default_cache_io_timeout_ms(),
        }
    }
}

/// Configuration for [`crate::cache::RedisAdapter`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RedisConfig {
    /// Redis connection URL (`redis://[user:pass@]host[:port][/db]`, defaults to `"redis://127.0.0.1:6379/0"`).
    #[serde(default = "default_redis_url")]
    pub url: String,
    /// TCP connect & read/write timeout in milliseconds (defaults to `2000`).
    #[serde(default = "default_cache_io_timeout_ms")]
    pub timeout_ms: u64,
}

impl Default for RedisConfig {
    fn default() -> Self {
        Self {
            url: default_redis_url(),
            timeout_ms: default_cache_io_timeout_ms(),
        }
    }
}

fn default_cache_store_name() -> String {
    "memory_store".to_string()
}

fn default_memory_cache_max_entries() -> usize {
    DEFAULT_MEMORY_CACHE_MAX_ENTRIES
}

fn default_cache_io_timeout_ms() -> u64 {
    DEFAULT_CACHE_IO_TIMEOUT_MS
}

fn default_memcached_servers() -> Vec<String> {
    vec!["127.0.0.1:11211".to_string()]
}

fn default_redis_url() -> String {
    "redis://127.0.0.1:6379/0".to_string()
}

fn default_cache_stores() -> BTreeMap<String, CacheAdapterConfig> {
    let mut map = BTreeMap::new();
    map.insert(
        "memory_store".to_string(),
        CacheAdapterConfig::MemoryStore(MemoryStoreConfig::default()),
    );
    map
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            default_store: default_cache_store_name(),
            namespace: None,
            default_ttl_secs: None,
            stores: default_cache_stores(),
        }
    }
}

impl CacheConfig {
    /// Loads cache configuration from `config/cache.toml` (if present) and applies
    /// environment variable overrides (`FERRIK_CACHE_STORE`, `FERRIK_CACHE_NAMESPACE`,
    /// `FERRIK_CACHE_TTL_SECS`, `REDIS_URL`, `FERRIK_REDIS_URL`, `MEMCACHED_SERVERS`,
    /// `FERRIK_MEMCACHED_SERVERS`).
    pub fn load() -> Result<Self, AppError> {
        let _ = dotenvy::dotenv();
        Self::load_from_path(Path::new("config/cache.toml"))
    }

    /// Loads cache configuration from a specific TOML path and applies env overrides.
    pub fn load_from_path(path: &Path) -> Result<Self, AppError> {
        let mut cfg = if path.exists() {
            let content = std::fs::read_to_string(path).map_err(|e| {
                AppError::Config(format!("Failed to read {}: {}", path.display(), e))
            })?;
            toml::from_str::<CacheConfig>(&content)
                .map_err(|e| AppError::Config(format!("Invalid {}: {}", path.display(), e)))?
        } else {
            CacheConfig::default()
        };

        if cfg.stores.is_empty() {
            cfg.stores = default_cache_stores();
        }

        if let Ok(store) = std::env::var("FERRIK_CACHE_STORE") {
            let trimmed = store.trim();
            if !trimmed.is_empty() {
                cfg.default_store = trimmed.to_string();
            }
        }
        if let Ok(ns) = std::env::var("FERRIK_CACHE_NAMESPACE") {
            let trimmed = ns.trim();
            if !trimmed.is_empty() {
                cfg.namespace = Some(trimmed.to_string());
            }
        }
        if let Ok(ttl) = std::env::var("FERRIK_CACHE_TTL_SECS") {
            if let Ok(parsed) = ttl.trim().parse::<u64>() {
                cfg.default_ttl_secs = Some(parsed);
            }
        }

        let env_redis_url = std::env::var("FERRIK_REDIS_URL")
            .or_else(|_| std::env::var("REDIS_URL"))
            .ok()
            .filter(|v| !v.trim().is_empty());
        let env_memcached_servers = std::env::var("FERRIK_MEMCACHED_SERVERS")
            .or_else(|_| std::env::var("MEMCACHED_SERVERS"))
            .ok()
            .map(|raw| {
                raw.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty());

        for store in cfg.stores.values_mut() {
            match store {
                CacheAdapterConfig::MemoryStore(_) => {}
                CacheAdapterConfig::Redis(redis) => {
                    if let Some(url) = &env_redis_url {
                        redis.url = url.clone();
                    }
                }
                CacheAdapterConfig::Memcached(mc) => {
                    if let Some(servers) = &env_memcached_servers {
                        mc.servers = servers.clone();
                    }
                }
            }
        }

        if !cfg.stores.contains_key(&cfg.default_store) {
            return Err(AppError::Config(format!(
                "Default cache store '{}' is not defined in config/cache.toml",
                cfg.default_store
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

    #[test]
    fn loads_storage_and_cache_defaults_and_env_overrides() {
        let dir = tempdir().unwrap();

        // Defaults when files are missing
        let storage_def = StorageConfig::load_from_path(&dir.path().join("missing_storage.toml")).unwrap();
        assert_eq!(storage_def.default_service, "local");
        assert_eq!(storage_def.max_file_size_bytes, DEFAULT_MAX_FILE_SIZE_BYTES);

        let cache_def = CacheConfig::load_from_path(&dir.path().join("missing_cache.toml")).unwrap();
        assert_eq!(cache_def.default_store, "memory_store");
        assert!(cache_def.stores.contains_key("memory_store"));

        // Invalid TOML & missing default service/store
        let bad_toml = dir.path().join("bad_sc.toml");
        std::fs::write(&bad_toml, "broken = [").unwrap();
        assert!(StorageConfig::load_from_path(&bad_toml).is_err());
        assert!(CacheConfig::load_from_path(&bad_toml).is_err());

        let unknown_svc = dir.path().join("unknown_svc.toml");
        std::fs::write(&unknown_svc, "default_service = \"nonexistent\"\n").unwrap();
        assert!(StorageConfig::load_from_path(&unknown_svc).is_err());

        let unknown_store = dir.path().join("unknown_store.toml");
        std::fs::write(&unknown_store, "default_store = \"nonexistent\"\n").unwrap();
        assert!(CacheConfig::load_from_path(&unknown_store).is_err());

        // Env overrides for storage & cache (cleaned up before exit)
        let storage_toml = dir.path().join("storage_env.toml");
        std::fs::write(
            &storage_toml,
            "default_service = \"local\"\n\n[services.local]\nadapter = \"local\"\n\n[services.s3]\nadapter = \"s3\"\nbucket = \"\"\nregion = \"\"\n",
        )
        .unwrap();
        let cache_toml = dir.path().join("cache_env.toml");
        std::fs::write(
            &cache_toml,
            "default_store = \"memory_store\"\n\n[stores.memory_store]\nadapter = \"memory_store\"\n\n[stores.redis]\nadapter = \"redis\"\n\n[stores.memcached]\nadapter = \"memcached\"\n",
        )
        .unwrap();

        std::env::set_var("FERRIK_STORAGE_SERVICE", "s3");
        std::env::set_var("FERRIK_STORAGE_MAX_FILE_BYTES", "2048");
        std::env::set_var("FERRIK_STORAGE_ROOT", "custom/blobs");
        std::env::set_var("FERRIK_S3_ACCESS_KEY_ID", "ak");
        std::env::set_var("FERRIK_S3_SECRET_ACCESS_KEY", "sk");
        std::env::set_var("FERRIK_S3_SESSION_TOKEN", "st");
        std::env::set_var("FERRIK_S3_REGION", "eu-west-1");
        std::env::set_var("FERRIK_S3_BUCKET", "env-bucket");
        std::env::set_var("FERRIK_S3_ENDPOINT", "http://127.0.0.1:9000");

        std::env::set_var("FERRIK_CACHE_STORE", "redis");
        std::env::set_var("FERRIK_CACHE_NAMESPACE", "env_ns");
        std::env::set_var("FERRIK_CACHE_TTL_SECS", "90");
        std::env::set_var("FERRIK_REDIS_URL", "redis://127.0.0.1:6379/3");
        std::env::set_var("FERRIK_MEMCACHED_SERVERS", "127.0.0.1:11211,127.0.0.1:11212");

        let s_loaded = StorageConfig::load_from_path(&storage_toml).unwrap();
        let c_loaded = CacheConfig::load_from_path(&cache_toml).unwrap();

        for var in [
            "FERRIK_STORAGE_SERVICE",
            "FERRIK_STORAGE_MAX_FILE_BYTES",
            "FERRIK_STORAGE_ROOT",
            "FERRIK_S3_ACCESS_KEY_ID",
            "FERRIK_S3_SECRET_ACCESS_KEY",
            "FERRIK_S3_SESSION_TOKEN",
            "FERRIK_S3_REGION",
            "FERRIK_S3_BUCKET",
            "FERRIK_S3_ENDPOINT",
            "FERRIK_CACHE_STORE",
            "FERRIK_CACHE_NAMESPACE",
            "FERRIK_CACHE_TTL_SECS",
            "FERRIK_REDIS_URL",
            "FERRIK_MEMCACHED_SERVERS",
        ] {
            std::env::remove_var(var);
        }

        assert_eq!(s_loaded.default_service, "s3");
        assert_eq!(s_loaded.max_file_size_bytes, 2048);
        match s_loaded.services.get("s3").unwrap() {
            StorageAdapterConfig::S3(s3) => {
                assert_eq!(s3.bucket, "env-bucket");
                assert_eq!(s3.region, "eu-west-1");
                assert_eq!(s3.access_key_id, "ak");
                assert_eq!(s3.secret_access_key, "sk");
                assert_eq!(s3.session_token.as_deref(), Some("st"));
                assert_eq!(s3.endpoint.as_deref(), Some("http://127.0.0.1:9000"));
            }
            _ => panic!("expected s3"),
        }

        assert_eq!(c_loaded.default_store, "redis");
        assert_eq!(c_loaded.namespace.as_deref(), Some("env_ns"));
        assert_eq!(c_loaded.default_ttl_secs, Some(90));
        match c_loaded.stores.get("memcached").unwrap() {
            CacheAdapterConfig::Memcached(mc) => assert_eq!(mc.servers.len(), 2),
            _ => panic!("expected memcached"),
        }
    }
}
