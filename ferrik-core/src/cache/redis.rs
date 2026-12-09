//! Async Redis cache adapter (`RedisAdapter`), inspired by Rails
//! `ActiveSupport::Cache::RedisCacheStore`.
//!
//! Speaks the standard Redis RESP2 protocol over `tokio::net::TcpStream` with
//! `redis://[user:pass@]host[:port][/db]` URL parsing, `AUTH`/`SELECT`, connection
//! reuse with automatic reconnect, and native `MGET`.

use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio::time::timeout;
use url::Url;

use crate::cache::CacheAdapter;
use crate::config::RedisConfig;
use crate::error::AppError;

#[derive(Debug, Clone)]
struct RedisEndpoint {
    addr: String,
    username: Option<String>,
    password: Option<String>,
    db: Option<u32>,
}

impl RedisEndpoint {
    fn parse(raw_url: &str) -> Result<Self, AppError> {
        let trimmed = raw_url.trim();
        let normalized = if trimmed.contains("://") {
            trimmed.to_string()
        } else {
            format!("redis://{}", trimmed)
        };

        let parsed = Url::parse(&normalized)
            .map_err(|e| AppError::Config(format!("Invalid Redis URL '{}': {}", raw_url, e)))?;

        if parsed.scheme() != "redis" {
            return Err(AppError::Config(format!(
                "Unsupported Redis URL scheme '{}': expected 'redis://'",
                parsed.scheme()
            )));
        }

        let host = parsed
            .host_str()
            .ok_or_else(|| AppError::Config(format!("Redis URL '{}' is missing a host", raw_url)))?;
        let port = parsed.port().unwrap_or(6379);
        let addr = format!("{}:{}", host, port);

        let username = if parsed.username().is_empty() {
            None
        } else {
            Some(parsed.username().to_string())
        };
        let password = parsed.password().map(str::to_string);

        let db_str = parsed.path().trim_matches('/');
        let db = if db_str.is_empty() {
            None
        } else {
            let num = db_str.parse::<u32>().map_err(|_| {
                AppError::Config(format!(
                    "Invalid Redis database index '{}' in URL '{}'",
                    db_str, raw_url
                ))
            })?;
            Some(num)
        };

        Ok(Self {
            addr,
            username,
            password,
            db,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RespValue {
    SimpleString(String),
    Integer(i64),
    Bulk(Option<Vec<u8>>),
    Array(Option<Vec<RespValue>>),
}

/// Async Redis [`CacheAdapter`] over RESP2.
#[derive(Clone)]
pub struct RedisAdapter {
    endpoint: RedisEndpoint,
    io_timeout: Duration,
    conn: Arc<Mutex<Option<BufReader<TcpStream>>>>,
}

impl std::fmt::Debug for RedisAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedisAdapter")
            .field("addr", &self.endpoint.addr)
            .field("db", &self.endpoint.db)
            .field("io_timeout", &self.io_timeout)
            .finish()
    }
}

impl RedisAdapter {
    /// Creates a new [`RedisAdapter`] from [`RedisConfig`].
    pub fn new(config: RedisConfig) -> Result<Self, AppError> {
        let endpoint = RedisEndpoint::parse(&config.url)?;
        Ok(Self {
            endpoint,
            io_timeout: Duration::from_millis(config.timeout_ms.max(100)),
            conn: Arc::new(Mutex::new(None)),
        })
    }

    async fn connect(&self) -> Result<BufReader<TcpStream>, AppError> {
        let stream = timeout(self.io_timeout, TcpStream::connect(&self.endpoint.addr))
            .await
            .map_err(|_| {
                AppError::Internal(format!(
                    "Redis connect to '{}' timed out",
                    self.endpoint.addr
                ))
            })?
            .map_err(|e| {
                AppError::Internal(format!(
                    "Redis connect to '{}' failed: {}",
                    self.endpoint.addr, e
                ))
            })?;
        let _ = stream.set_nodelay(true);
        let mut reader = BufReader::new(stream);

        if let Some(password) = &self.endpoint.password {
            let mut auth_args: Vec<&[u8]> = vec![b"AUTH"];
            if let Some(user) = &self.endpoint.username {
                auth_args.push(user.as_bytes());
            }
            auth_args.push(password.as_bytes());
            exec_resp_cmd(&mut reader, &auth_args, self.io_timeout).await?;
        }

        if let Some(db) = self.endpoint.db {
            let db_str = db.to_string();
            exec_resp_cmd(&mut reader, &[b"SELECT", db_str.as_bytes()], self.io_timeout).await?;
        }

        Ok(reader)
    }

    async fn command(&self, args: &[&[u8]]) -> Result<RespValue, AppError> {
        let mut guard = self.conn.lock().await;
        if guard.is_none() {
            *guard = Some(self.connect().await?);
        }

        let res = exec_resp_cmd(guard.as_mut().unwrap(), args, self.io_timeout).await;
        if res.is_err() {
            // Reconnect once on broken pipe / stale connection
            *guard = Some(self.connect().await?);
            return exec_resp_cmd(guard.as_mut().unwrap(), args, self.io_timeout).await;
        }
        res
    }
}

#[async_trait]
impl CacheAdapter for RedisAdapter {
    fn adapter_type(&self) -> &'static str {
        "redis"
    }

    async fn get_raw(&self, key: &str) -> Result<Option<Vec<u8>>, AppError> {
        match self.command(&[b"GET", key.as_bytes()]).await? {
            RespValue::Bulk(val) => Ok(val),
            other => Err(AppError::Internal(format!(
                "Unexpected Redis GET reply: {:?}",
                other
            ))),
        }
    }

    async fn set_raw(
        &self,
        key: &str,
        value: &[u8],
        ttl: Option<Duration>,
    ) -> Result<(), AppError> {
        let reply = if let Some(dur) = ttl {
            let ms = dur.as_millis().max(1).to_string();
            self.command(&[b"SET", key.as_bytes(), value, b"PX", ms.as_bytes()])
                .await?
        } else {
            self.command(&[b"SET", key.as_bytes(), value]).await?
        };
        match reply {
            RespValue::SimpleString(s) if s == "OK" => Ok(()),
            other => Err(AppError::Internal(format!(
                "Unexpected Redis SET reply: {:?}",
                other
            ))),
        }
    }

    async fn delete_raw(&self, key: &str) -> Result<bool, AppError> {
        match self.command(&[b"DEL", key.as_bytes()]).await? {
            RespValue::Integer(n) => Ok(n > 0),
            other => Err(AppError::Internal(format!(
                "Unexpected Redis DEL reply: {:?}",
                other
            ))),
        }
    }

    async fn exists_raw(&self, key: &str) -> Result<bool, AppError> {
        match self.command(&[b"EXISTS", key.as_bytes()]).await? {
            RespValue::Integer(n) => Ok(n > 0),
            other => Err(AppError::Internal(format!(
                "Unexpected Redis EXISTS reply: {:?}",
                other
            ))),
        }
    }

    async fn increment_raw(
        &self,
        key: &str,
        amount: i64,
        ttl: Option<Duration>,
    ) -> Result<i64, AppError> {
        let amt = amount.to_string();
        let next = match self
            .command(&[b"INCRBY", key.as_bytes(), amt.as_bytes()])
            .await?
        {
            RespValue::Integer(n) => n,
            other => {
                return Err(AppError::Internal(format!(
                    "Unexpected Redis INCRBY reply: {:?}",
                    other
                )));
            }
        };
        if let Some(dur) = ttl {
            let ms = dur.as_millis().max(1).to_string();
            let _ = self
                .command(&[b"PEXPIRE", key.as_bytes(), ms.as_bytes()])
                .await?;
        }
        Ok(next)
    }

    async fn decrement_raw(
        &self,
        key: &str,
        amount: i64,
        ttl: Option<Duration>,
    ) -> Result<i64, AppError> {
        let amt = amount.to_string();
        let next = match self
            .command(&[b"DECRBY", key.as_bytes(), amt.as_bytes()])
            .await?
        {
            RespValue::Integer(n) => n,
            other => {
                return Err(AppError::Internal(format!(
                    "Unexpected Redis DECRBY reply: {:?}",
                    other
                )));
            }
        };
        if let Some(dur) = ttl {
            let ms = dur.as_millis().max(1).to_string();
            let _ = self
                .command(&[b"PEXPIRE", key.as_bytes(), ms.as_bytes()])
                .await?;
        }
        Ok(next)
    }

    async fn clear(&self) -> Result<(), AppError> {
        match self.command(&[b"FLUSHDB"]).await? {
            RespValue::SimpleString(s) if s == "OK" => Ok(()),
            other => Err(AppError::Internal(format!(
                "Unexpected Redis FLUSHDB reply: {:?}",
                other
            ))),
        }
    }

    async fn read_multi_raw(&self, keys: &[String]) -> Result<HashMap<String, Vec<u8>>, AppError> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let mut args: Vec<&[u8]> = Vec::with_capacity(keys.len() + 1);
        args.push(b"MGET");
        for k in keys {
            args.push(k.as_bytes());
        }

        match self.command(&args).await? {
            RespValue::Array(Some(items)) => {
                let mut out = HashMap::with_capacity(items.len());
                for (key, item) in keys.iter().zip(items) {
                    if let RespValue::Bulk(Some(bytes)) = item {
                        out.insert(key.clone(), bytes);
                    }
                }
                Ok(out)
            }
            RespValue::Array(None) => Ok(HashMap::new()),
            other => Err(AppError::Internal(format!(
                "Unexpected Redis MGET reply: {:?}",
                other
            ))),
        }
    }
}

fn encode_resp_command(args: &[&[u8]]) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(format!("*{}\r\n", args.len()).as_bytes());
    for arg in args {
        buf.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
        buf.extend_from_slice(arg);
        buf.extend_from_slice(b"\r\n");
    }
    buf
}

async fn exec_resp_cmd(
    conn: &mut BufReader<TcpStream>,
    args: &[&[u8]],
    io_timeout: Duration,
) -> Result<RespValue, AppError> {
    let payload = encode_resp_command(args);
    timeout(io_timeout, conn.get_mut().write_all(&payload))
        .await
        .map_err(|_| AppError::Internal("Redis write timed out".to_string()))?
        .map_err(|e| AppError::Internal(format!("Redis write error: {}", e)))?;
    read_resp_value(conn, io_timeout).await
}

async fn read_resp_line(
    conn: &mut BufReader<TcpStream>,
    io_timeout: Duration,
) -> Result<String, AppError> {
    let mut line = String::new();
    let n = timeout(io_timeout, conn.read_line(&mut line))
        .await
        .map_err(|_| AppError::Internal("Redis read timed out".to_string()))?
        .map_err(|e| AppError::Internal(format!("Redis read error: {}", e)))?;
    if n == 0 {
        return Err(AppError::Internal(
            "Redis connection closed unexpectedly".to_string(),
        ));
    }
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

fn read_resp_value<'a>(
    conn: &'a mut BufReader<TcpStream>,
    io_timeout: Duration,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<RespValue, AppError>> + Send + 'a>> {
    Box::pin(async move {
        let line = read_resp_line(conn, io_timeout).await?;
        let Some((prefix, rest)) = line.split_at_checked(1) else {
            return Err(AppError::Internal("Empty Redis RESP reply".to_string()));
        };

        match prefix {
            "+" => Ok(RespValue::SimpleString(rest.to_string())),
            "-" => Err(AppError::Internal(format!("Redis error: {}", rest))),
            ":" => {
                let n = rest.parse::<i64>().map_err(|_| {
                    AppError::Internal(format!("Invalid Redis integer reply: {}", rest))
                })?;
                Ok(RespValue::Integer(n))
            }
            "$" => {
                let len = rest.parse::<isize>().map_err(|_| {
                    AppError::Internal(format!("Invalid Redis bulk length: {}", rest))
                })?;
                if len < 0 {
                    return Ok(RespValue::Bulk(None));
                }
                let mut buf = vec![0u8; len as usize];
                timeout(io_timeout, conn.read_exact(&mut buf))
                    .await
                    .map_err(|_| AppError::Internal("Redis read bulk body timed out".to_string()))?
                    .map_err(|e| AppError::Internal(format!("Redis read error: {}", e)))?;
                let mut crlf = [0u8; 2];
                timeout(io_timeout, conn.read_exact(&mut crlf))
                    .await
                    .map_err(|_| AppError::Internal("Redis read CRLF timed out".to_string()))?
                    .map_err(|e| AppError::Internal(format!("Redis read error: {}", e)))?;
                Ok(RespValue::Bulk(Some(buf)))
            }
            "*" => {
                let count = rest.parse::<isize>().map_err(|_| {
                    AppError::Internal(format!("Invalid Redis array length: {}", rest))
                })?;
                if count < 0 {
                    return Ok(RespValue::Array(None));
                }
                let mut items = Vec::with_capacity(count as usize);
                for _ in 0..count {
                    items.push(read_resp_value(conn, io_timeout).await?);
                }
                Ok(RespValue::Array(Some(items)))
            }
            other => Err(AppError::Internal(format!(
                "Unknown Redis RESP prefix '{}'",
                other
            ))),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    async fn read_mock_resp_array(reader: &mut BufReader<TcpStream>) -> Option<Vec<Vec<u8>>> {
        let mut line = String::new();
        if reader.read_line(&mut line).await.ok()? == 0 {
            return None;
        }
        let count: usize = line.trim().strip_prefix('*')?.parse().ok()?;
        let mut args = Vec::with_capacity(count);
        for _ in 0..count {
            let mut len_line = String::new();
            reader.read_line(&mut len_line).await.ok()?;
            let len: usize = len_line.trim().strip_prefix('$')?.parse().ok()?;
            let mut buf = vec![0u8; len];
            reader.read_exact(&mut buf).await.ok()?;
            let mut crlf = [0u8; 2];
            reader.read_exact(&mut crlf).await.ok()?;
            args.push(buf);
        }
        Some(args)
    }

    async fn spawn_mock_redis() -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let store: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));

        let handle = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let store = store.clone();
                tokio::spawn(async move {
                    let mut reader = BufReader::new(stream);
                    while let Some(args) = read_mock_resp_array(&mut reader).await {
                        if args.is_empty() {
                            continue;
                        }
                        let cmd = String::from_utf8_lossy(&args[0]).to_ascii_uppercase();
                        match cmd.as_str() {
                            "AUTH" | "SELECT" => {
                                let _ = reader.get_mut().write_all(b"+OK\r\n").await;
                            }
                            "SET" if args.len() >= 3 => {
                                let key = String::from_utf8_lossy(&args[1]).to_string();
                                store.lock().await.insert(key, args[2].clone());
                                let _ = reader.get_mut().write_all(b"+OK\r\n").await;
                            }
                            "GET" if args.len() >= 2 => {
                                let key = String::from_utf8_lossy(&args[1]).to_string();
                                if let Some(val) = store.lock().await.get(&key).cloned() {
                                    let hdr = format!("${}\r\n", val.len());
                                    let _ = reader.get_mut().write_all(hdr.as_bytes()).await;
                                    let _ = reader.get_mut().write_all(&val).await;
                                    let _ = reader.get_mut().write_all(b"\r\n").await;
                                } else {
                                    let _ = reader.get_mut().write_all(b"$-1\r\n").await;
                                }
                            }
                            "MGET" => {
                                let guard = store.lock().await;
                                let count = args.len() - 1;
                                let _ = reader
                                    .get_mut()
                                    .write_all(format!("*{}\r\n", count).as_bytes())
                                    .await;
                                for arg in &args[1..] {
                                    let key = String::from_utf8_lossy(arg);
                                    if let Some(val) = guard.get(key.as_ref()) {
                                        let hdr = format!("${}\r\n", val.len());
                                        let _ = reader.get_mut().write_all(hdr.as_bytes()).await;
                                        let _ = reader.get_mut().write_all(val).await;
                                        let _ = reader.get_mut().write_all(b"\r\n").await;
                                    } else {
                                        let _ = reader.get_mut().write_all(b"$-1\r\n").await;
                                    }
                                }
                            }
                            "EXISTS" if args.len() >= 2 => {
                                let key = String::from_utf8_lossy(&args[1]).to_string();
                                let present = i32::from(store.lock().await.contains_key(&key));
                                let _ = reader
                                    .get_mut()
                                    .write_all(format!(":{}\r\n", present).as_bytes())
                                    .await;
                            }
                            "DEL" if args.len() >= 2 => {
                                let key = String::from_utf8_lossy(&args[1]).to_string();
                                let removed = i32::from(store.lock().await.remove(&key).is_some());
                                let _ = reader
                                    .get_mut()
                                    .write_all(format!(":{}\r\n", removed).as_bytes())
                                    .await;
                            }
                            "INCRBY" | "DECRBY" if args.len() >= 3 => {
                                let key = String::from_utf8_lossy(&args[1]).to_string();
                                let delta: i64 =
                                    String::from_utf8_lossy(&args[2]).parse().unwrap_or(0);
                                let signed = if cmd == "DECRBY" { -delta } else { delta };
                                let mut guard = store.lock().await;
                                let cur: i64 = guard
                                    .get(&key)
                                    .and_then(|v| std::str::from_utf8(v).ok())
                                    .and_then(|s| s.parse().ok())
                                    .unwrap_or(0);
                                let next = cur + signed;
                                guard.insert(key, next.to_string().into_bytes());
                                let _ = reader
                                    .get_mut()
                                    .write_all(format!(":{}\r\n", next).as_bytes())
                                    .await;
                            }
                            "PEXPIRE" => {
                                let _ = reader.get_mut().write_all(b":1\r\n").await;
                            }
                            "FLUSHDB" => {
                                store.lock().await.clear();
                                let _ = reader.get_mut().write_all(b"+OK\r\n").await;
                            }
                            _ => {
                                let _ = reader.get_mut().write_all(b"-ERR unknown\r\n").await;
                            }
                        }
                    }
                });
            }
        });
        (addr, handle)
    }

    #[test]
    fn parses_redis_urls_with_auth_and_db() {
        let ep = RedisEndpoint::parse("redis://user:secret@127.0.0.1:6380/2").unwrap();
        assert_eq!(ep.addr, "127.0.0.1:6380");
        assert_eq!(ep.username.as_deref(), Some("user"));
        assert_eq!(ep.password.as_deref(), Some("secret"));
        assert_eq!(ep.db, Some(2));

        let simple = RedisEndpoint::parse("redis://localhost").unwrap();
        assert_eq!(simple.addr, "localhost:6379");
        assert_eq!(simple.db, None);
    }

    #[tokio::test]
    async fn redis_adapter_roundtrip_against_mock_server() {
        let (addr, server) = spawn_mock_redis().await;
        let adapter = RedisAdapter::new(RedisConfig {
            url: format!("redis://:pass@{}/1", addr),
            timeout_ms: 2000,
        })
        .unwrap();

        assert!(!adapter.exists_raw("k1").await.unwrap());
        adapter
            .set_raw("k1", b"hello-redis", Some(Duration::from_secs(30)))
            .await
            .unwrap();
        adapter.set_raw("k2", b"second", None).await.unwrap();
        assert!(adapter.exists_raw("k1").await.unwrap());
        assert_eq!(
            adapter.get_raw("k1").await.unwrap().as_deref(),
            Some(&b"hello-redis"[..])
        );

        let multi = adapter
            .read_multi_raw(&["k1".into(), "k2".into(), "missing".into()])
            .await
            .unwrap();
        assert_eq!(multi.len(), 2);
        assert_eq!(multi["k2"], b"second");

        assert_eq!(adapter.increment_raw("views", 10, Some(Duration::from_secs(60))).await.unwrap(), 10);
        assert_eq!(adapter.decrement_raw("views", 3, None).await.unwrap(), 7);

        assert!(adapter.delete_raw("k1").await.unwrap());
        assert!(!adapter.delete_raw("k1").await.unwrap());

        adapter.clear().await.unwrap();
        assert_eq!(adapter.get_raw("k2").await.unwrap(), None);

        server.abort();
    }
}
