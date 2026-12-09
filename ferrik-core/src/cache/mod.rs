//! Rails `ActiveSupport::Cache`-inspired caching engine for Ferrik.
//!
//! Provides:
//! - A pluggable [`CacheAdapter`] trait with three built-in adapters:
//!   - [`MemoryStore`] (`memory_store`): thread-safe in-process LRU/TTL store.
//!   - [`MemcachedAdapter`] (`memcached`): async Memcached ASCII protocol client with multi-server sharding.
//!   - [`RedisAdapter`] (`redis`): async Redis RESP2 protocol client with `AUTH`/`SELECT`/`MGET` support.
//! - A Rails-inspired [`CacheStore`] facade with `read`, `write`, `fetch`, `fetch_with_options`,
//!   `delete`, `exist`, `increment`, `decrement`, `read_multi`, `write_multi`, and `clear`.
//! - Configuration via `config/cache.toml` (`CacheConfig`) and [`HasCache`] for `AppState`.

pub mod memcached;
pub mod memory_store;
pub mod redis;

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use crate::config::{CacheAdapterConfig, CacheConfig, MemoryStoreConfig};
use crate::error::AppError;

pub use memcached::MemcachedAdapter;
pub use memory_store::MemoryStore;
pub use redis::RedisAdapter;

/// Options controlling `CacheStore::fetch_with_options` (modeled after Rails `Rails.cache.fetch`).
#[derive(Debug, Clone, Default)]
pub struct CacheOptions {
    /// Entry time-to-live (overrides the store's `default_ttl` when `Some`).
    pub expires_in: Option<Duration>,
    /// When `true`, bypasses any cached entry and always recomputes + overwrites the value.
    pub force: bool,
}

impl CacheOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn expires_in(mut self, ttl: Duration) -> Self {
        self.expires_in = Some(ttl);
        self
    }

    pub fn force(mut self, force: bool) -> Self {
        self.force = force;
        self
    }
}

/// Low-level pluggable cache backend trait (inspired by Rails `ActiveSupport::Cache::Store`).
#[async_trait]
pub trait CacheAdapter: Send + Sync {
    /// Adapter type identifier (`"memory_store"`, `"memcached"`, `"redis"`, or custom).
    fn adapter_type(&self) -> &'static str;

    /// Reads raw bytes for `key`, returning `Ok(None)` on cache miss or expiration.
    async fn get_raw(&self, key: &str) -> Result<Option<Vec<u8>>, AppError>;

    /// Stores raw bytes under `key` with an optional TTL.
    async fn set_raw(&self, key: &str, value: &[u8], ttl: Option<Duration>)
        -> Result<(), AppError>;

    /// Deletes `key`, returning `true` if a value existed and was removed.
    async fn delete_raw(&self, key: &str) -> Result<bool, AppError>;

    /// Returns `true` if a non-expired entry exists for `key`.
    async fn exists_raw(&self, key: &str) -> Result<bool, AppError> {
        Ok(self.get_raw(key).await?.is_some())
    }

    /// Atomically increments an integer counter stored at `key` by `amount` (initializing to
    /// `amount` if missing) and returns the new value.
    async fn increment_raw(
        &self,
        key: &str,
        amount: i64,
        ttl: Option<Duration>,
    ) -> Result<i64, AppError>;

    /// Atomically decrements an integer counter stored at `key` by `amount` and returns the new value.
    async fn decrement_raw(
        &self,
        key: &str,
        amount: i64,
        ttl: Option<Duration>,
    ) -> Result<i64, AppError>;

    /// Clears all entries managed by this cache backend.
    async fn clear(&self) -> Result<(), AppError>;

    /// Batch-reads multiple keys. Backends like Redis (`MGET`) and Memcached (`get k1 k2`)
    /// override this with native pipelined/multi-key commands.
    async fn read_multi_raw(&self, keys: &[String]) -> Result<HashMap<String, Vec<u8>>, AppError> {
        let mut out = HashMap::with_capacity(keys.len());
        for key in keys {
            if let Some(val) = self.get_raw(key).await? {
                out.insert(key.clone(), val);
            }
        }
        Ok(out)
    }
}

/// Trait implemented by an application's `AppState` to expose the [`CacheStore`].
pub trait HasCache: Clone + Send + Sync + 'static {
    fn cache(&self) -> &CacheStore;
}

/// High-level Rails-inspired cache facade wrapping one or more named [`CacheAdapter`] instances.
///
/// Serializes typed Rust values as JSON so the same API works seamlessly across `memory_store`,
/// `memcached`, and `redis`.
#[derive(Clone)]
pub struct CacheStore {
    default_store: String,
    namespace: Option<String>,
    default_ttl: Option<Duration>,
    adapters: Arc<HashMap<String, Arc<dyn CacheAdapter>>>,
}

impl std::fmt::Debug for CacheStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CacheStore")
            .field("default_store", &self.default_store)
            .field("namespace", &self.namespace)
            .field("default_ttl", &self.default_ttl)
            .field("stores", &self.adapters.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Default for CacheStore {
    fn default() -> Self {
        Self::memory()
    }
}

impl CacheStore {
    /// Builds a [`CacheStore`] from a [`CacheConfig`] loaded from `config/cache.toml`.
    pub fn from_config(config: &CacheConfig) -> Result<Self, AppError> {
        let mut adapters: HashMap<String, Arc<dyn CacheAdapter>> = HashMap::new();

        for (name, store_cfg) in &config.stores {
            let adapter: Arc<dyn CacheAdapter> = match store_cfg {
                CacheAdapterConfig::MemoryStore(mem) => Arc::new(MemoryStore::new(mem.clone())),
                CacheAdapterConfig::Memcached(mc) => Arc::new(MemcachedAdapter::new(mc.clone())?),
                CacheAdapterConfig::Redis(redis) => Arc::new(RedisAdapter::new(redis.clone())?),
            };
            adapters.insert(name.clone(), adapter);
        }

        if !adapters.contains_key(&config.default_store) {
            return Err(AppError::Config(format!(
                "Default cache store '{}' not found in configured stores",
                config.default_store
            )));
        }

        Ok(Self {
            default_store: config.default_store.clone(),
            namespace: config
                .namespace
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            default_ttl: config.default_ttl_secs.map(Duration::from_secs),
            adapters: Arc::new(adapters),
        })
    }

    /// Creates an in-memory [`CacheStore`] with default settings (`max_entries = 10_000`).
    pub fn memory() -> Self {
        Self::from_adapter("memory_store", Arc::new(MemoryStore::new(MemoryStoreConfig::default())))
    }

    /// Creates a [`CacheStore`] backed by a single [`CacheAdapter`].
    pub fn from_adapter(name: impl Into<String>, adapter: Arc<dyn CacheAdapter>) -> Self {
        let name = name.into();
        let mut adapters = HashMap::new();
        adapters.insert(name.clone(), adapter);
        Self {
            default_store: name,
            namespace: None,
            default_ttl: None,
            adapters: Arc::new(adapters),
        }
    }

    /// Registers an additional named [`CacheAdapter`] (e.g. a secondary store or custom backend).
    pub fn with_adapter(mut self, name: impl Into<String>, adapter: Arc<dyn CacheAdapter>) -> Self {
        let mut map = (*self.adapters).clone();
        map.insert(name.into(), adapter);
        self.adapters = Arc::new(map);
        self
    }

    /// Sets an optional key namespace prefix (e.g. `"my_app:prod"`).
    pub fn with_namespace(mut self, namespace: impl Into<String>) -> Self {
        let ns = namespace.into();
        let trimmed = ns.trim();
        self.namespace = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
        self
    }

    /// Sets a default TTL applied when callers pass `None` for `expires_in`.
    pub fn with_default_ttl(mut self, ttl: Duration) -> Self {
        self.default_ttl = Some(ttl);
        self
    }

    /// Returns a view of this [`CacheStore`] pointing at a different named store
    /// (preserving `namespace` and `default_ttl`).
    pub fn store(&self, name: &str) -> Result<Self, AppError> {
        if !self.adapters.contains_key(name) {
            return Err(AppError::Config(format!(
                "Unknown cache store '{}'",
                name
            )));
        }
        Ok(Self {
            default_store: name.to_string(),
            namespace: self.namespace.clone(),
            default_ttl: self.default_ttl,
            adapters: self.adapters.clone(),
        })
    }

    /// Returns the name of the active default store.
    pub fn default_store_name(&self) -> &str {
        &self.default_store
    }

    /// Returns the active [`CacheAdapter`].
    pub fn active_adapter(&self) -> Arc<dyn CacheAdapter> {
        self.adapters
            .get(&self.default_store)
            .cloned()
            .expect("default_store is guaranteed to exist in adapters")
    }

    /// Returns the names of all registered cache stores.
    pub fn store_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.adapters.keys().cloned().collect();
        names.sort();
        names
    }

    /// Formats a user key with the configured namespace and validates it.
    pub fn normalize_key(&self, key: &str) -> Result<String, AppError> {
        validate_cache_key(key)?;
        let full = match &self.namespace {
            Some(ns) => format!("{}:{}", ns, key),
            None => key.to_string(),
        };
        Ok(full)
    }

    fn effective_ttl(&self, ttl: Option<Duration>) -> Option<Duration> {
        ttl.or(self.default_ttl)
    }

    /// Reads and deserializes a cached value (`Rails.cache.read(key)`).
    pub async fn read<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, AppError> {
        let full_key = self.normalize_key(key)?;
        let Some(raw) = self.active_adapter().get_raw(&full_key).await? else {
            return Ok(None);
        };
        let value = serde_json::from_slice::<T>(&raw).map_err(|e| {
            AppError::Internal(format!(
                "Failed to deserialize cached value for '{}': {}",
                key, e
            ))
        })?;
        Ok(Some(value))
    }

    /// Serializes and writes a value to the cache (`Rails.cache.write(key, value, expires_in: ...)`).
    pub async fn write<T: Serialize>(
        &self,
        key: &str,
        value: &T,
        expires_in: Option<Duration>,
    ) -> Result<(), AppError> {
        let full_key = self.normalize_key(key)?;
        let bytes = serde_json::to_vec(value).map_err(|e| {
            AppError::Internal(format!(
                "Failed to serialize cache value for '{}': {}",
                key, e
            ))
        })?;
        self.active_adapter()
            .set_raw(&full_key, &bytes, self.effective_ttl(expires_in))
            .await
    }

    /// Reads `key` from cache, or computes, caches, and returns the value on cache miss
    /// (`Rails.cache.fetch(key, expires_in: ...) { ... }`).
    pub async fn fetch<T, F, Fut>(
        &self,
        key: &str,
        expires_in: Option<Duration>,
        compute: F,
    ) -> Result<T, AppError>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
    {
        let opts = CacheOptions {
            expires_in,
            force: false,
        };
        self.fetch_with_options(key, opts, compute).await
    }

    /// Like [`CacheStore::fetch`], with explicit [`CacheOptions`] (e.g. `force: true`).
    pub async fn fetch_with_options<T, F, Fut>(
        &self,
        key: &str,
        options: CacheOptions,
        compute: F,
    ) -> Result<T, AppError>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
    {
        if !options.force {
            if let Some(cached) = self.read::<T>(key).await? {
                return Ok(cached);
            }
        }
        let value = compute().await?;
        self.write(key, &value, options.expires_in).await?;
        Ok(value)
    }

    /// Deletes a single entry (`Rails.cache.delete(key)`).
    pub async fn delete(&self, key: &str) -> Result<bool, AppError> {
        let full_key = self.normalize_key(key)?;
        self.active_adapter().delete_raw(&full_key).await
    }

    /// Returns `true` if `key` exists in cache (`Rails.cache.exist?(key)`).
    pub async fn exist(&self, key: &str) -> Result<bool, AppError> {
        let full_key = self.normalize_key(key)?;
        self.active_adapter().exists_raw(&full_key).await
    }

    /// Atomically increments a counter (`Rails.cache.increment(key, amount, expires_in: ...)`).
    pub async fn increment(
        &self,
        key: &str,
        amount: i64,
        expires_in: Option<Duration>,
    ) -> Result<i64, AppError> {
        let full_key = self.normalize_key(key)?;
        self.active_adapter()
            .increment_raw(&full_key, amount, self.effective_ttl(expires_in))
            .await
    }

    /// Atomically decrements a counter (`Rails.cache.decrement(key, amount, expires_in: ...)`).
    pub async fn decrement(
        &self,
        key: &str,
        amount: i64,
        expires_in: Option<Duration>,
    ) -> Result<i64, AppError> {
        let full_key = self.normalize_key(key)?;
        self.active_adapter()
            .decrement_raw(&full_key, amount, self.effective_ttl(expires_in))
            .await
    }

    /// Batch-reads multiple keys (`Rails.cache.read_multi(*keys)`), returning a map of
    /// original caller keys to deserialized values for all hits.
    pub async fn read_multi<T: DeserializeOwned>(
        &self,
        keys: &[&str],
    ) -> Result<HashMap<String, T>, AppError> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let mut full_keys = Vec::with_capacity(keys.len());
        let mut reverse = HashMap::with_capacity(keys.len());
        for &k in keys {
            let fk = self.normalize_key(k)?;
            reverse.insert(fk.clone(), k.to_string());
            full_keys.push(fk);
        }

        let raw_map = self.active_adapter().read_multi_raw(&full_keys).await?;
        let mut out = HashMap::with_capacity(raw_map.len());
        for (fk, raw) in raw_map {
            if let Some(orig_key) = reverse.get(&fk) {
                let value = serde_json::from_slice::<T>(&raw).map_err(|e| {
                    AppError::Internal(format!(
                        "Failed to deserialize cached value for '{}': {}",
                        orig_key, e
                    ))
                })?;
                out.insert(orig_key.clone(), value);
            }
        }
        Ok(out)
    }

    /// Batch-writes multiple key/value pairs (`Rails.cache.write_multi(hash, expires_in: ...)`).
    pub async fn write_multi<T: Serialize>(
        &self,
        entries: &[(&str, &T)],
        expires_in: Option<Duration>,
    ) -> Result<(), AppError> {
        for (k, v) in entries {
            self.write(k, v, expires_in).await?;
        }
        Ok(())
    }

    /// Clears all entries in the active cache store (`Rails.cache.clear`).
    pub async fn clear(&self) -> Result<(), AppError> {
        self.active_adapter().clear().await
    }
}

/// Validates a cache key so it is safe across MemoryStore, Memcached (no spaces/control chars,
/// max 250 bytes), and Redis.
pub fn validate_cache_key(key: &str) -> Result<(), AppError> {
    if key.is_empty() || key.len() > 250 {
        return Err(AppError::BadRequest(
            "Cache key must be between 1 and 250 bytes".to_string(),
        ));
    }
    if key.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control()) {
        return Err(AppError::BadRequest(format!(
            "Invalid cache key '{}': whitespace and control characters are not allowed",
            key
        )));
    }
    Ok(())
}
