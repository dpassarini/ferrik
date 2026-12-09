# Caching (`ActiveSupport::Cache`-inspired)

Ferrik provides a Rails-inspired caching layer (`ferrik::cache`) with typed JSON serialization, automatic key namespacing, default TTLs, and three built-in adapters:

| Adapter | Config `adapter` | Description |
| :--- | :--- | :--- |
| **MemoryStore** (`MemoryStore`) | `"memory_store"` | Thread-safe in-process cache with per-entry TTL and LRU eviction when `max_entries` is reached. Ideal for development, tests, and single-instance apps. |
| **Memcached** (`MemcachedAdapter`) | `"memcached"` | Pure async Tokio client speaking the Memcached ASCII protocol with multi-server key sharding and native multi-key `get`. |
| **Redis** (`RedisAdapter`) | `"redis"` | Pure async Tokio client speaking Redis RESP2 with `redis://[user:pass@]host[:port][/db]`, `AUTH`/`SELECT`, `PX` TTLs, and native `MGET`. |

Custom adapters can be registered via `CacheStore::with_adapter("custom", Arc::new(MyAdapter))`.

## Configuration (`config/cache.toml`)

Every new Ferrik application includes `config/cache.toml`:

```toml
default_store = "memory_store"
namespace = "my_app"
default_ttl_secs = 300

[stores.memory_store]
adapter = "memory_store"
max_entries = 10000

[stores.redis]
adapter = "redis"
url = "redis://127.0.0.1:6379/0"
timeout_ms = 2000

[stores.memcached]
adapter = "memcached"
servers = ["127.0.0.1:11211"]
timeout_ms = 2000
```

Environment overrides:
- `FERRIK_CACHE_STORE` — active store name (`memory_store`, `redis`, `memcached`)
- `FERRIK_CACHE_NAMESPACE` — overrides key namespace
- `FERRIK_CACHE_TTL_SECS` — overrides default TTL in seconds
- `FERRIK_REDIS_URL` / `REDIS_URL` — overrides Redis URL
- `FERRIK_MEMCACHED_SERVERS` / `MEMCACHED_SERVERS` — comma-separated list of `host:port` servers

## Usage in Controllers

`AppState` exposes `state.cache` (implementing `HasCache`):

```rust
use axum::extract::State;
use ferrik::prelude::*;
use std::time::Duration;

pub async fn show(State(state): State<AppState>) -> Result<impl IntoResponse, AppError> {
    // Rails.cache.fetch("home/stats", expires_in: 60.seconds) { ... }
    let stats: serde_json::Value = state
        .cache
        .fetch("home/stats", Some(Duration::from_secs(60)), || async {
            Ok(serde_json::json!({ "online": 42 }))
        })
        .await?;

    // Atomic counter
    let views = state.cache.increment("home/views", 1, None).await?;

    Ok(axum::Json(serde_json::json!({ "stats": stats, "views": views })))
}
```

### API Summary

- `cache.read::<T>(key)` — reads and deserializes a cached value (`Option<T>`)
- `cache.write(key, &value, expires_in)` — writes a value with optional TTL
- `cache.fetch(key, expires_in, || async { ... })` — read-through cache
- `cache.fetch_with_options(key, CacheOptions::new().force(true).expires_in(...), || async { ... })` — force-refresh entry
- `cache.delete(key)` / `cache.exist(key)` / `cache.clear()`
- `cache.increment(key, amount, expires_in)` / `cache.decrement(key, amount, expires_in)`
- `cache.read_multi::<T>(&["k1", "k2"])` / `cache.write_multi(&[("k1", &v1)], expires_in)`
- `cache.store("redis")?` — target a specific named store configured in `config/cache.toml`
