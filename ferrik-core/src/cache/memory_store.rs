//! Thread-safe in-process memory cache adapter (`MemoryStore`), inspired by Rails
//! `ActiveSupport::Cache::MemoryStore`.
//!
//! Supports per-entry TTL expiration, bounded capacity with least-recently-used eviction,
//! and atomic integer `increment`/`decrement`.

use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use crate::cache::CacheAdapter;
use crate::config::MemoryStoreConfig;
use crate::error::AppError;

#[derive(Debug, Clone)]
struct MemoryEntry {
    value: Vec<u8>,
    expires_at: Option<Instant>,
    last_accessed: u64,
}

impl MemoryEntry {
    fn is_expired(&self, now: Instant) -> bool {
        self.expires_at.is_some_and(|exp| now >= exp)
    }
}

#[derive(Debug, Default)]
struct MemoryState {
    entries: HashMap<String, MemoryEntry>,
    access_seq: u64,
}

impl MemoryState {
    fn next_seq(&mut self) -> u64 {
        self.access_seq = self.access_seq.wrapping_add(1);
        self.access_seq
    }

    fn purge_expired(&mut self, now: Instant) {
        self.entries.retain(|_, e| !e.is_expired(now));
    }

    fn evict_if_needed(&mut self, max_entries: usize, now: Instant) {
        if max_entries == 0 || self.entries.len() < max_entries {
            return;
        }
        self.purge_expired(now);
        while self.entries.len() >= max_entries {
            let oldest_key = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_accessed)
                .map(|(k, _)| k.clone());
            match oldest_key {
                Some(k) => {
                    self.entries.remove(&k);
                }
                None => break,
            }
        }
    }
}

/// Thread-safe in-memory [`CacheAdapter`].
#[derive(Debug, Clone)]
pub struct MemoryStore {
    max_entries: usize,
    state: Arc<RwLock<MemoryState>>,
}

impl MemoryStore {
    /// Creates a new [`MemoryStore`] from [`MemoryStoreConfig`].
    pub fn new(config: MemoryStoreConfig) -> Self {
        Self {
            max_entries: config.max_entries,
            state: Arc::new(RwLock::new(MemoryState::default())),
        }
    }

    /// Returns the current number of non-expired entries in memory.
    pub fn len(&self) -> usize {
        let now = Instant::now();
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        guard
            .entries
            .values()
            .filter(|e| !e.is_expired(now))
            .count()
    }

    /// Returns `true` if there are no non-expired entries in memory.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[async_trait]
impl CacheAdapter for MemoryStore {
    fn adapter_type(&self) -> &'static str {
        "memory_store"
    }

    async fn get_raw(&self, key: &str) -> Result<Option<Vec<u8>>, AppError> {
        let now = Instant::now();
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        let expired = guard
            .entries
            .get(key)
            .is_some_and(|entry| entry.is_expired(now));
        if expired {
            guard.entries.remove(key);
            return Ok(None);
        }
        let seq = guard.next_seq();
        if let Some(entry) = guard.entries.get_mut(key) {
            entry.last_accessed = seq;
            return Ok(Some(entry.value.clone()));
        }
        Ok(None)
    }

    async fn set_raw(
        &self,
        key: &str,
        value: &[u8],
        ttl: Option<Duration>,
    ) -> Result<(), AppError> {
        let now = Instant::now();
        let expires_at = ttl.map(|d| now + d);
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        if !guard.entries.contains_key(key) {
            guard.evict_if_needed(self.max_entries, now);
        }
        let seq = guard.next_seq();
        guard.entries.insert(
            key.to_string(),
            MemoryEntry {
                value: value.to_vec(),
                expires_at,
                last_accessed: seq,
            },
        );
        Ok(())
    }

    async fn delete_raw(&self, key: &str) -> Result<bool, AppError> {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        Ok(guard.entries.remove(key).is_some())
    }

    async fn exists_raw(&self, key: &str) -> Result<bool, AppError> {
        let now = Instant::now();
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        Ok(guard.entries.get(key).is_some_and(|e| !e.is_expired(now)))
    }

    async fn increment_raw(
        &self,
        key: &str,
        amount: i64,
        ttl: Option<Duration>,
    ) -> Result<i64, AppError> {
        let now = Instant::now();
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        let current = match guard.entries.get(key) {
            Some(entry) if !entry.is_expired(now) => {
                let s = std::str::from_utf8(&entry.value).map_err(|_| {
                    AppError::BadRequest(format!(
                        "Cached value for '{}' is not a valid integer counter",
                        key
                    ))
                })?;
                s.trim().parse::<i64>().map_err(|_| {
                    AppError::BadRequest(format!(
                        "Cached value for '{}' is not a valid integer counter",
                        key
                    ))
                })?
            }
            _ => {
                guard.evict_if_needed(self.max_entries, now);
                0
            }
        };

        let next = current.saturating_add(amount);
        let seq = guard.next_seq();
        let expires_at = ttl
            .map(|d| now + d)
            .or_else(|| guard.entries.get(key).and_then(|e| e.expires_at));
        guard.entries.insert(
            key.to_string(),
            MemoryEntry {
                value: next.to_string().into_bytes(),
                expires_at,
                last_accessed: seq,
            },
        );
        Ok(next)
    }

    async fn decrement_raw(
        &self,
        key: &str,
        amount: i64,
        ttl: Option<Duration>,
    ) -> Result<i64, AppError> {
        self.increment_raw(key, -amount, ttl).await
    }

    async fn clear(&self) -> Result<(), AppError> {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        guard.entries.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn memory_store_ttl_eviction_and_counters() {
        let store = MemoryStore::new(MemoryStoreConfig { max_entries: 2 });

        store.set_raw("a", b"1", None).await.unwrap();
        store.set_raw("b", b"2", None).await.unwrap();
        // Touch "a" so "b" is the LRU entry
        assert_eq!(store.get_raw("a").await.unwrap().as_deref(), Some(&b"1"[..]));
        // Inserting "c" should evict "b"
        store.set_raw("c", b"3", None).await.unwrap();
        assert!(store.exists_raw("a").await.unwrap());
        assert!(!store.exists_raw("b").await.unwrap());
        assert!(store.exists_raw("c").await.unwrap());

        // TTL expiration
        store
            .set_raw("short", b"bye", Some(Duration::from_millis(25)))
            .await
            .unwrap();
        assert!(store.exists_raw("short").await.unwrap());
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(store.get_raw("short").await.unwrap(), None);

        // Counters
        store.clear().await.unwrap();
        assert_eq!(store.increment_raw("hits", 1, None).await.unwrap(), 1);
        assert_eq!(store.increment_raw("hits", 4, None).await.unwrap(), 5);
        assert_eq!(store.decrement_raw("hits", 2, None).await.unwrap(), 3);
    }
}
