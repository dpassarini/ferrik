//! Async Memcached cache adapter (`MemcachedAdapter`), inspired by Rails
//! `ActiveSupport::Cache::MemCacheStore`.
//!
//! Speaks the standard Memcached ASCII protocol over `tokio::net::TcpStream` with
//! deterministic multi-server key sharding, connection reuse, and native multi-key `get`.

use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio::time::timeout;

use crate::cache::CacheAdapter;
use crate::config::MemcachedConfig;
use crate::error::AppError;

const THIRTY_DAYS_SECS: u64 = 60 * 60 * 24 * 30;

struct MemcachedConn {
    addr: String,
    stream: Mutex<Option<BufReader<TcpStream>>>,
}

/// Async Memcached [`CacheAdapter`] supporting single or multi-node clusters.
#[derive(Clone)]
pub struct MemcachedAdapter {
    nodes: Arc<Vec<MemcachedConn>>,
    io_timeout: Duration,
}

impl std::fmt::Debug for MemcachedAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let addrs: Vec<&str> = self.nodes.iter().map(|n| n.addr.as_str()).collect();
        f.debug_struct("MemcachedAdapter")
            .field("servers", &addrs)
            .field("io_timeout", &self.io_timeout)
            .finish()
    }
}

impl MemcachedAdapter {
    /// Creates a new [`MemcachedAdapter`] from [`MemcachedConfig`].
    pub fn new(config: MemcachedConfig) -> Result<Self, AppError> {
        let servers: Vec<String> = config
            .servers
            .into_iter()
            .map(|s| s.trim().trim_start_matches("memcached://").to_string())
            .filter(|s| !s.is_empty())
            .collect();

        if servers.is_empty() {
            return Err(AppError::Config(
                "Memcached adapter requires at least one server address (e.g. '127.0.0.1:11211')"
                    .to_string(),
            ));
        }

        let nodes = servers
            .into_iter()
            .map(|addr| MemcachedConn {
                addr,
                stream: Mutex::new(None),
            })
            .collect();

        Ok(Self {
            nodes: Arc::new(nodes),
            io_timeout: Duration::from_millis(config.timeout_ms.max(100)),
        })
    }

    fn shard_index(&self, key: &str) -> usize {
        if self.nodes.len() == 1 {
            return 0;
        }
        (fnv1a_64(key.as_bytes()) as usize) % self.nodes.len()
    }

    async fn connect(&self, addr: &str) -> Result<BufReader<TcpStream>, AppError> {
        let stream = timeout(self.io_timeout, TcpStream::connect(addr))
            .await
            .map_err(|_| AppError::Internal(format!("Memcached connect to '{}' timed out", addr)))?
            .map_err(|e| {
                AppError::Internal(format!("Memcached connect to '{}' failed: {}", addr, e))
            })?;
        let _ = stream.set_nodelay(true);
        Ok(BufReader::new(stream))
    }

    async fn get_from_node(
        &self,
        node: &MemcachedConn,
        keys: &[String],
    ) -> Result<HashMap<String, Vec<u8>>, AppError> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let mut guard = node.stream.lock().await;
        if guard.is_none() {
            *guard = Some(self.connect(&node.addr).await?);
        }

        let cmd = format!("get {}\r\n", keys.join(" "));
        let result = self.exec_get(guard.as_mut().unwrap(), &cmd).await;
        if result.is_err() {
            // Reconnect once on broken connection
            *guard = Some(self.connect(&node.addr).await?);
            return self.exec_get(guard.as_mut().unwrap(), &cmd).await;
        }
        result
    }

    async fn exec_get(
        &self,
        conn: &mut BufReader<TcpStream>,
        cmd: &str,
    ) -> Result<HashMap<String, Vec<u8>>, AppError> {
        timeout(self.io_timeout, conn.get_mut().write_all(cmd.as_bytes()))
            .await
            .map_err(|_| AppError::Internal("Memcached write timed out".to_string()))?
            .map_err(|e| AppError::Internal(format!("Memcached write error: {}", e)))?;

        let mut out = HashMap::new();
        loop {
            let line = read_line_with_timeout(conn, self.io_timeout).await?;
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed == "END" {
                break;
            }
            if let Some(rest) = trimmed.strip_prefix("VALUE ") {
                let parts: Vec<&str> = rest.split_whitespace().collect();
                if parts.len() < 3 {
                    return Err(AppError::Internal(format!(
                        "Malformed Memcached VALUE header: {}",
                        trimmed
                    )));
                }
                let key = parts[0].to_string();
                let byte_len: usize = parts[2].parse().map_err(|_| {
                    AppError::Internal(format!("Invalid Memcached byte length in '{}'", trimmed))
                })?;

                let mut buf = vec![0u8; byte_len];
                timeout(self.io_timeout, conn.read_exact(&mut buf))
                    .await
                    .map_err(|_| AppError::Internal("Memcached read body timed out".to_string()))?
                    .map_err(|e| AppError::Internal(format!("Memcached read error: {}", e)))?;

                // Consume trailing \r\n
                let mut crlf = [0u8; 2];
                timeout(self.io_timeout, conn.read_exact(&mut crlf))
                    .await
                    .map_err(|_| AppError::Internal("Memcached read CRLF timed out".to_string()))?
                    .map_err(|e| AppError::Internal(format!("Memcached read error: {}", e)))?;

                out.insert(key, buf);
            } else if trimmed.starts_with("ERROR")
                || trimmed.starts_with("CLIENT_ERROR")
                || trimmed.starts_with("SERVER_ERROR")
            {
                return Err(AppError::Internal(format!("Memcached error: {}", trimmed)));
            }
        }
        Ok(out)
    }

    async fn send_command(
        &self,
        node: &MemcachedConn,
        payload: &[u8],
    ) -> Result<String, AppError> {
        let mut guard = node.stream.lock().await;
        if guard.is_none() {
            *guard = Some(self.connect(&node.addr).await?);
        }

        let res = self
            .exec_single_line(guard.as_mut().unwrap(), payload)
            .await;
        if res.is_err() {
            *guard = Some(self.connect(&node.addr).await?);
            return self
                .exec_single_line(guard.as_mut().unwrap(), payload)
                .await;
        }
        res
    }

    async fn exec_single_line(
        &self,
        conn: &mut BufReader<TcpStream>,
        payload: &[u8],
    ) -> Result<String, AppError> {
        timeout(self.io_timeout, conn.get_mut().write_all(payload))
            .await
            .map_err(|_| AppError::Internal("Memcached write timed out".to_string()))?
            .map_err(|e| AppError::Internal(format!("Memcached write error: {}", e)))?;
        let line = read_line_with_timeout(conn, self.io_timeout).await?;
        Ok(line.trim_end_matches(['\r', '\n']).to_string())
    }
}

#[async_trait]
impl CacheAdapter for MemcachedAdapter {
    fn adapter_type(&self) -> &'static str {
        "memcached"
    }

    async fn get_raw(&self, key: &str) -> Result<Option<Vec<u8>>, AppError> {
        let node = &self.nodes[self.shard_index(key)];
        let mut map = self.get_from_node(node, &[key.to_string()]).await?;
        Ok(map.remove(key))
    }

    async fn set_raw(
        &self,
        key: &str,
        value: &[u8],
        ttl: Option<Duration>,
    ) -> Result<(), AppError> {
        let node = &self.nodes[self.shard_index(key)];
        let exptime = encode_exptime(ttl);
        let header = format!("set {} 0 {} {}\r\n", key, exptime, value.len());
        let mut payload = Vec::with_capacity(header.len() + value.len() + 2);
        payload.extend_from_slice(header.as_bytes());
        payload.extend_from_slice(value);
        payload.extend_from_slice(b"\r\n");

        let reply = self.send_command(node, &payload).await?;
        if reply == "STORED" {
            Ok(())
        } else {
            Err(AppError::Internal(format!(
                "Memcached SET '{}' failed: {}",
                key, reply
            )))
        }
    }

    async fn delete_raw(&self, key: &str) -> Result<bool, AppError> {
        let node = &self.nodes[self.shard_index(key)];
        let cmd = format!("delete {}\r\n", key);
        let reply = self.send_command(node, cmd.as_bytes()).await?;
        match reply.as_str() {
            "DELETED" => Ok(true),
            "NOT_FOUND" => Ok(false),
            other => Err(AppError::Internal(format!(
                "Memcached DELETE '{}' failed: {}",
                key, other
            ))),
        }
    }

    async fn increment_raw(
        &self,
        key: &str,
        amount: i64,
        ttl: Option<Duration>,
    ) -> Result<i64, AppError> {
        if amount < 0 {
            return self.decrement_raw(key, -amount, ttl).await;
        }
        let node = &self.nodes[self.shard_index(key)];
        let cmd = format!("incr {} {}\r\n", key, amount);
        let reply = self.send_command(node, cmd.as_bytes()).await?;
        if reply == "NOT_FOUND" {
            let initial = amount.to_string();
            self.set_raw(key, initial.as_bytes(), ttl).await?;
            return Ok(amount);
        }
        reply.parse::<i64>().map_err(|_| {
            AppError::Internal(format!(
                "Memcached INCR '{}' unexpected reply: {}",
                key, reply
            ))
        })
    }

    async fn decrement_raw(
        &self,
        key: &str,
        amount: i64,
        ttl: Option<Duration>,
    ) -> Result<i64, AppError> {
        if amount < 0 {
            return self.increment_raw(key, -amount, ttl).await;
        }
        let node = &self.nodes[self.shard_index(key)];
        let cmd = format!("decr {} {}\r\n", key, amount);
        let reply = self.send_command(node, cmd.as_bytes()).await?;
        if reply == "NOT_FOUND" {
            self.set_raw(key, b"0", ttl).await?;
            return Ok(0);
        }
        reply.parse::<i64>().map_err(|_| {
            AppError::Internal(format!(
                "Memcached DECR '{}' unexpected reply: {}",
                key, reply
            ))
        })
    }

    async fn clear(&self) -> Result<(), AppError> {
        for node in self.nodes.iter() {
            let reply = self.send_command(node, b"flush_all\r\n").await?;
            if reply != "OK" {
                return Err(AppError::Internal(format!(
                    "Memcached flush_all on '{}' failed: {}",
                    node.addr, reply
                )));
            }
        }
        Ok(())
    }

    async fn read_multi_raw(&self, keys: &[String]) -> Result<HashMap<String, Vec<u8>>, AppError> {
        let mut by_shard: HashMap<usize, Vec<String>> = HashMap::new();
        for key in keys {
            by_shard
                .entry(self.shard_index(key))
                .or_default()
                .push(key.clone());
        }

        let mut merged = HashMap::with_capacity(keys.len());
        for (idx, shard_keys) in by_shard {
            let partial = self.get_from_node(&self.nodes[idx], &shard_keys).await?;
            merged.extend(partial);
        }
        Ok(merged)
    }
}

fn encode_exptime(ttl: Option<Duration>) -> u64 {
    let Some(dur) = ttl else {
        return 0;
    };
    let secs = dur.as_secs().max(1);
    if secs <= THIRTY_DAYS_SECS {
        secs
    } else {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() + secs)
            .unwrap_or(secs)
    }
}

async fn read_line_with_timeout(
    conn: &mut BufReader<TcpStream>,
    io_timeout: Duration,
) -> Result<String, AppError> {
    let mut line = String::new();
    let n = timeout(io_timeout, conn.read_line(&mut line))
        .await
        .map_err(|_| AppError::Internal("Memcached read timed out".to_string()))?
        .map_err(|e| AppError::Internal(format!("Memcached read error: {}", e)))?;
    if n == 0 {
        return Err(AppError::Internal(
            "Memcached connection closed unexpectedly".to_string(),
        ));
    }
    Ok(line)
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    async fn spawn_mock_memcached() -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let store: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));

        let handle = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let store = store.clone();
                tokio::spawn(async move {
                    let mut reader = BufReader::new(stream);
                    loop {
                        let mut line = String::new();
                        match reader.read_line(&mut line).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                        let trimmed = line.trim_end_matches(['\r', '\n']);
                        let parts: Vec<&str> = trimmed.split_whitespace().collect();
                        if parts.is_empty() {
                            continue;
                        }
                        match parts[0] {
                            "set" if parts.len() >= 5 => {
                                let key = parts[1].to_string();
                                let len: usize = parts[4].parse().unwrap_or(0);
                                let mut buf = vec![0u8; len];
                                if reader.read_exact(&mut buf).await.is_err() {
                                    break;
                                }
                                let mut crlf = [0u8; 2];
                                let _ = reader.read_exact(&mut crlf).await;
                                store.lock().await.insert(key, buf);
                                let _ = reader.get_mut().write_all(b"STORED\r\n").await;
                            }
                            "get" => {
                                let guard = store.lock().await;
                                for &k in &parts[1..] {
                                    if let Some(val) = guard.get(k) {
                                        let hdr = format!("VALUE {} 0 {}\r\n", k, val.len());
                                        let _ = reader.get_mut().write_all(hdr.as_bytes()).await;
                                        let _ = reader.get_mut().write_all(val).await;
                                        let _ = reader.get_mut().write_all(b"\r\n").await;
                                    }
                                }
                                let _ = reader.get_mut().write_all(b"END\r\n").await;
                            }
                            "delete" if parts.len() >= 2 => {
                                let removed = store.lock().await.remove(parts[1]).is_some();
                                let resp = if removed { b"DELETED\r\n".as_slice() } else { b"NOT_FOUND\r\n".as_slice() };
                                let _ = reader.get_mut().write_all(resp).await;
                            }
                            "incr" if parts.len() >= 3 => {
                                let delta: u64 = parts[2].parse().unwrap_or(1);
                                let mut guard = store.lock().await;
                                if let Some(val) = guard.get_mut(parts[1]) {
                                    let cur: u64 = std::str::from_utf8(val).unwrap().parse().unwrap_or(0);
                                    let next = cur + delta;
                                    *val = next.to_string().into_bytes();
                                    let _ = reader.get_mut().write_all(format!("{}\r\n", next).as_bytes()).await;
                                } else {
                                    let _ = reader.get_mut().write_all(b"NOT_FOUND\r\n").await;
                                }
                            }
                            "decr" if parts.len() >= 3 => {
                                let delta: u64 = parts[2].parse().unwrap_or(1);
                                let mut guard = store.lock().await;
                                if let Some(val) = guard.get_mut(parts[1]) {
                                    let cur: u64 = std::str::from_utf8(val).unwrap().parse().unwrap_or(0);
                                    let next = cur.saturating_sub(delta);
                                    *val = next.to_string().into_bytes();
                                    let _ = reader.get_mut().write_all(format!("{}\r\n", next).as_bytes()).await;
                                } else {
                                    let _ = reader.get_mut().write_all(b"NOT_FOUND\r\n").await;
                                }
                            }
                            "flush_all" => {
                                store.lock().await.clear();
                                let _ = reader.get_mut().write_all(b"OK\r\n").await;
                            }
                            _ => {
                                let _ = reader.get_mut().write_all(b"ERROR\r\n").await;
                            }
                        }
                    }
                });
            }
        });
        (addr, handle)
    }

    #[tokio::test]
    async fn memcached_adapter_roundtrip_against_mock_server() {
        let (addr, server) = spawn_mock_memcached().await;
        let adapter = MemcachedAdapter::new(MemcachedConfig {
            servers: vec![addr],
            timeout_ms: 2000,
        })
        .unwrap();

        assert_eq!(adapter.get_raw("missing").await.unwrap(), None);

        adapter
            .set_raw("k1", b"val1", Some(Duration::from_secs(60)))
            .await
            .unwrap();
        adapter.set_raw("k2", b"val2", None).await.unwrap();
        assert_eq!(adapter.get_raw("k1").await.unwrap().as_deref(), Some(&b"val1"[..]));

        let multi = adapter
            .read_multi_raw(&["k1".into(), "k2".into(), "k3".into()])
            .await
            .unwrap();
        assert_eq!(multi.len(), 2);
        assert_eq!(multi["k2"], b"val2");

        assert_eq!(adapter.increment_raw("cnt", 5, None).await.unwrap(), 5);
        assert_eq!(adapter.increment_raw("cnt", 3, None).await.unwrap(), 8);
        assert_eq!(adapter.decrement_raw("cnt", 2, None).await.unwrap(), 6);

        assert!(adapter.delete_raw("k1").await.unwrap());
        assert!(!adapter.delete_raw("k1").await.unwrap());

        adapter.clear().await.unwrap();
        assert_eq!(adapter.get_raw("k2").await.unwrap(), None);

        server.abort();
    }
}
