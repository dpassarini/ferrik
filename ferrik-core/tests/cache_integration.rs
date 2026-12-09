//! Integration tests for `ferrik_core::cache`:
//! - `CacheConfig` TOML loading for `memory_store`, `memcached`, and `redis`
//! - Rails `ActiveSupport::Cache`-style `CacheStore` API (`read`, `write`, `fetch`,
//!   `fetch_with_options`, `read_multi`, `write_multi`, `increment`, `decrement`, `clear`)

use ferrik_core::cache::{CacheOptions, CacheStore};
use ferrik_core::config::{CacheAdapterConfig, CacheConfig};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tempfile::tempdir;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct UserProfile {
    id: i64,
    name: String,
    roles: Vec<String>,
}

#[test]
fn loads_cache_toml_with_memory_memcached_and_redis_stores() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("cache.toml");
    std::fs::write(
        &path,
        r#"
default_store = "memory_store"
namespace = "shop_prod"
default_ttl_secs = 120

[stores.memory_store]
adapter = "memory_store"
max_entries = 5000

[stores.memcached]
adapter = "memcached"
servers = ["127.0.0.1:11211", "127.0.0.1:11212"]
timeout_ms = 1500

[stores.redis]
adapter = "redis"
url = "redis://127.0.0.1:6379/2"
timeout_ms = 1500
"#,
    )
    .unwrap();

    let cfg = CacheConfig::load_from_path(&path).unwrap();
    assert_eq!(cfg.default_store, "memory_store");
    assert_eq!(cfg.namespace.as_deref(), Some("shop_prod"));
    assert_eq!(cfg.default_ttl_secs, Some(120));
    assert!(matches!(
        cfg.stores.get("memory_store"),
        Some(CacheAdapterConfig::MemoryStore(_))
    ));
    assert!(matches!(
        cfg.stores.get("memcached"),
        Some(CacheAdapterConfig::Memcached(_))
    ));
    assert!(matches!(
        cfg.stores.get("redis"),
        Some(CacheAdapterConfig::Redis(_))
    ));

    let cache = CacheStore::from_config(&cfg).unwrap();
    assert_eq!(cache.default_store_name(), "memory_store");
    assert_eq!(cache.active_adapter().adapter_type(), "memory_store");
    assert_eq!(
        cache.store("memcached").unwrap().active_adapter().adapter_type(),
        "memcached"
    );
    assert_eq!(
        cache.store("redis").unwrap().active_adapter().adapter_type(),
        "redis"
    );
    assert_eq!(cache.normalize_key("users/1").unwrap(), "shop_prod:users/1");
}

#[tokio::test]
async fn cache_store_rails_style_fetch_multi_counters_and_validation() {
    let cache = CacheStore::memory()
        .with_namespace("blog")
        .with_default_ttl(Duration::from_secs(60));

    let calls = Arc::new(AtomicUsize::new(0));
    let profile = UserProfile {
        id: 42,
        name: "Ada".to_string(),
        roles: vec!["admin".to_string()],
    };

    // 1. fetch computes on miss and caches on hit
    let c1 = calls.clone();
    let p1 = profile.clone();
    let v1: UserProfile = cache
        .fetch("users/42", None, move || {
            let p = p1;
            async move {
                c1.fetch_add(1, Ordering::SeqCst);
                Ok(p)
            }
        })
        .await
        .unwrap();
    assert_eq!(v1, profile);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Second fetch hits cache (closure does not execute)
    let c2 = calls.clone();
    let v2: UserProfile = cache
        .fetch("users/42", None, move || async move {
            c2.fetch_add(1, Ordering::SeqCst);
            Ok(UserProfile {
                id: 99,
                name: "Stale".to_string(),
                roles: vec![],
            })
        })
        .await
        .unwrap();
    assert_eq!(v2, profile);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // 2. fetch_with_options(force: true) bypasses cache and overwrites
    let updated = UserProfile {
        id: 42,
        name: "Ada Lovelace".to_string(),
        roles: vec!["admin".to_string(), "editor".to_string()],
    };
    let u_clone = updated.clone();
    let v3: UserProfile = cache
        .fetch_with_options("users/42", CacheOptions::new().force(true), move || async move {
            Ok(u_clone)
        })
        .await
        .unwrap();
    assert_eq!(v3, updated);
    assert_eq!(
        cache.read::<UserProfile>("users/42").await.unwrap(),
        Some(updated)
    );

    // 3. write_multi & read_multi
    let a = "alpha".to_string();
    let b = "beta".to_string();
    cache
        .write_multi(&[("k/a", &a), ("k/b", &b)], Some(Duration::from_secs(30)))
        .await
        .unwrap();
    let hits = cache
        .read_multi::<String>(&["k/a", "k/b", "k/missing"])
        .await
        .unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits["k/a"], "alpha");
    assert_eq!(hits["k/b"], "beta");

    // 4. increment, decrement, exist, delete
    assert_eq!(cache.increment("stats/visits", 1, None).await.unwrap(), 1);
    assert_eq!(cache.increment("stats/visits", 9, None).await.unwrap(), 10);
    assert_eq!(cache.decrement("stats/visits", 4, None).await.unwrap(), 6);
    assert!(cache.exist("stats/visits").await.unwrap());
    assert!(cache.delete("stats/visits").await.unwrap());
    assert!(!cache.exist("stats/visits").await.unwrap());

    // 5. Rejects invalid keys with whitespace
    assert!(cache.read::<String>("bad key").await.is_err());

    // 6. clear wipes all keys
    cache.clear().await.unwrap();
    assert!(!cache.exist("users/42").await.unwrap());
}

#[tokio::test]
async fn cache_store_builders_errors_and_adapter_validation() {
    use ferrik_core::cache::{MemcachedAdapter, MemoryStore, RedisAdapter};
    use ferrik_core::config::{MemcachedConfig, MemoryStoreConfig, RedisConfig};

    let mem = MemoryStore::new(MemoryStoreConfig::default());
    assert!(mem.is_empty());
    let cache = CacheStore::default()
        .with_adapter("secondary", Arc::new(mem.clone()))
        .with_namespace("");
    assert_eq!(cache.store_names(), vec!["memory_store", "secondary"]);
    assert!(cache.store("unknown").is_err());
    assert!(format!("{:?}", cache).contains("CacheStore"));
    assert!(cache.read_multi::<String>(&[]).await.unwrap().is_empty());

    // Invalid counter value on MemoryStore
    cache
        .write("not_a_number", &"hello", None)
        .await
        .unwrap();
    assert!(cache.increment("not_a_number", 1, None).await.is_err());

    // Adapter config validation
    assert!(MemcachedAdapter::new(MemcachedConfig {
        servers: vec![],
        timeout_ms: 500,
    })
    .is_err());
    assert!(RedisAdapter::new(RedisConfig {
        url: "http://127.0.0.1:6379".to_string(),
        timeout_ms: 500,
    })
    .is_err());
    assert!(RedisAdapter::new(RedisConfig {
        url: "redis://127.0.0.1:6379/notadb".to_string(),
        timeout_ms: 500,
    })
    .is_err());
}
