//! Web security primitives for Ferrik: Zero-JS Security Headers (`Content-Security-Policy`,
//! `X-Frame-Options`, `X-Content-Type-Options`, `Referrer-Policy`) and native CSRF protection.

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt;
use rand::RngCore;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::auth::{
    constant_time_eq, extract_raw_api_key, hash_agent_key, hmac_sha256, SESSION_COOKIE_NAME,
};
use crate::config::ephemeral_dev_secret;
use crate::error::AppError;
use crate::response::{Format, ResponseFormat};

/// Strict default Content-Security-Policy tailored for Ferrik's Zero-JS HTML architecture.
pub const DEFAULT_ZERO_JS_CSP: &str = "default-src 'self'; script-src 'none'; object-src 'none'; style-src 'self'; img-src 'self' data:; form-action 'self'; base-uri 'self'; frame-ancestors 'none'";

/// Cookie name storing the per-client random CSRF nonce.
pub const CSRF_COOKIE_NAME: &str = "ferrik_csrf";

/// Hidden HTML form input name carrying the HMAC-signed CSRF token.
pub const CSRF_FIELD_NAME: &str = "_csrf_token";

/// HTTP request header alternative for supplying the HMAC-signed CSRF token.
pub const CSRF_HEADER_NAME: &str = "x-csrf-token";

/// Max form body buffered during CSRF inspection (2 MiB).
const MAX_CSRF_FORM_BYTES: usize = 2 * 1024 * 1024;

/// Max multipart form body buffered during CSRF inspection (20 MiB).
const MAX_CSRF_MULTIPART_BYTES: usize = 20 * 1024 * 1024;

/// Request extension holding the current request's HMAC-signed CSRF token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsrfToken(pub String);

/// Shared configuration state for [`csrf_middleware`].
#[derive(Debug, Clone)]
pub struct CsrfConfig {
    secret_key: Arc<String>,
    secure_cookie: bool,
}

impl Default for CsrfConfig {
    fn default() -> Self {
        Self::new(ephemeral_dev_secret())
    }
}

impl CsrfConfig {
    /// Creates a new [`CsrfConfig`] signing tokens with `secret_key`.
    pub fn new(secret_key: impl Into<String>) -> Self {
        Self {
            secret_key: Arc::new(secret_key.into()),
            secure_cookie: false,
        }
    }

    /// Marks the `ferrik_csrf` cookie with `; Secure` (recommended in `production` over HTTPS).
    pub fn with_secure_cookie(mut self, secure: bool) -> Self {
        self.secure_cookie = secure;
        self
    }
}

/// Extracts a named cookie value from an HTTP [`HeaderMap`].
pub fn extract_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    for val in headers.get_all(header::COOKIE) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        for pair in raw.split(';') {
            if let Some((k, v)) = pair.trim().split_once('=') {
                if k.trim() == name {
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
            }
        }
    }
    None
}

/// Generates a random 128-bit (32-char hex) CSRF cookie nonce.
pub fn generate_csrf_nonce() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Produces an HMAC-SHA256 signed CSRF form token (`<nonce>.<sig_hex>`) bound to `nonce`.
pub fn sign_csrf_token(nonce: &str, secret_key: &str) -> String {
    let msg = format!("ferrik-csrf:{}", nonce);
    let mac = hmac_sha256(secret_key.as_bytes(), msg.as_bytes());
    format!("{}.{}", nonce, hex::encode(mac))
}

/// Verifies in constant time that `submitted_token` matches `cookie_nonce` and was signed with `secret_key`.
pub fn verify_csrf_token(submitted_token: &str, cookie_nonce: &str, secret_key: &str) -> bool {
    if cookie_nonce.is_empty() || secret_key.is_empty() {
        return false;
    }
    let Some((tok_nonce, tok_sig)) = submitted_token.trim().split_once('.') else {
        return false;
    };
    if tok_sig.len() != 64 {
        return false;
    }
    if !constant_time_eq(tok_nonce.as_bytes(), cookie_nonce.as_bytes()) {
        return false;
    }
    let msg = format!("ferrik-csrf:{}", cookie_nonce);
    let expected_sig = hex::encode(hmac_sha256(secret_key.as_bytes(), msg.as_bytes()));
    constant_time_eq(tok_sig.as_bytes(), expected_sig.as_bytes())
}

/// Axum middleware that attaches hardened HTTP security headers to all responses,
/// including a strict Zero-JS `Content-Security-Policy` on HTML responses.
pub async fn security_headers_middleware(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let is_html = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/html"));

    let headers = resp.headers_mut();
    headers
        .entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert_with(|| HeaderValue::from_static("nosniff"));
    headers
        .entry(header::X_FRAME_OPTIONS)
        .or_insert_with(|| HeaderValue::from_static("DENY"));
    headers
        .entry(header::REFERRER_POLICY)
        .or_insert_with(|| HeaderValue::from_static("strict-origin-when-cross-origin"));

    if is_html {
        headers
            .entry(header::CONTENT_SECURITY_POLICY)
            .or_insert_with(|| HeaderValue::from_static(DEFAULT_ZERO_JS_CSP));
    }

    resp
}

/// Axum middleware enforcing defense-in-depth CSRF protection:
/// 1. Injects `ferrik_csrf` cookie + hidden `_csrf_token` inputs on HTML `GET`/`HEAD` responses.
/// 2. Validates `Sec-Fetch-Site` and `Origin` against cross-site state-changing requests.
/// 3. Validates HMAC-signed `_csrf_token` (form field or `X-CSRF-Token` header) whenever
///    browser session/CSRF cookies are present.
/// 4. Exempts non-cookie API/Agent calls carrying `Authorization: Bearer` or `X-Agent-Key`.
pub async fn csrf_middleware(
    State(cfg): State<CsrfConfig>,
    mut req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let is_safe = matches!(
        method,
        Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE
    );

    if is_safe {
        let existing_nonce = extract_cookie(req.headers(), CSRF_COOKIE_NAME)
            .filter(|n| n.len() == 32 && n.chars().all(|c| c.is_ascii_hexdigit()));
        let (nonce, needs_set_cookie) = match existing_nonce {
            Some(n) => (n, false),
            None => (generate_csrf_nonce(), true),
        };
        let signed_token = sign_csrf_token(&nonce, &cfg.secret_key);
        req.extensions_mut().insert(CsrfToken(signed_token.clone()));

        let resp = next.run(req).await;
        let is_html = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/html"));

        if !is_html || method == Method::HEAD {
            return resp;
        }

        let (mut parts, body) = resp.into_parts();
        let Ok(collected) = body.collect().await else {
            return Response::from_parts(parts, Body::empty());
        };
        let bytes = collected.to_bytes();
        let html = String::from_utf8_lossy(&bytes);
        let rewritten = inject_csrf_hidden_inputs(&html, &signed_token);
        parts.headers.remove(header::CONTENT_LENGTH);

        if needs_set_cookie {
            let mut cookie_str = format!(
                "{}={}; Path=/; HttpOnly; SameSite=Lax",
                CSRF_COOKIE_NAME, nonce
            );
            if cfg.secure_cookie {
                cookie_str.push_str("; Secure");
            }
            if let Ok(hv) = HeaderValue::from_str(&cookie_str) {
                parts.headers.append(header::SET_COOKIE, hv);
            }
        }

        return Response::from_parts(parts, Body::from(rewritten));
    }

    // Explicit non-cookie API/Agent credentials are immune to browser ambient-cookie CSRF
    if extract_raw_api_key(req.headers()).is_some() {
        return next.run(req).await;
    }

    let format = Format::negotiate(req.uri().path(), req.headers());

    // Layer 1: Fetch Metadata (`Sec-Fetch-Site`) & `Origin` verification
    if let Err(reason) = validate_same_origin_headers(req.headers()) {
        return AppError::Forbidden(reason).into_format_response(format);
    }

    // Layer 2: Synchronizer / Double-Submit HMAC CSRF token check when cookies are present
    let csrf_cookie = extract_cookie(req.headers(), CSRF_COOKIE_NAME);
    let has_session_cookie = extract_cookie(req.headers(), SESSION_COOKIE_NAME).is_some();
    let header_token = req
        .headers()
        .get(CSRF_HEADER_NAME)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let content_type_raw = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .unwrap_or_default();
    let content_type_lower = content_type_raw.to_ascii_lowercase();
    let is_urlencoded = content_type_lower.contains("application/x-www-form-urlencoded");
    let is_multipart = content_type_lower.starts_with("multipart/form-data");

    let mut form_token: Option<String> = None;
    if header_token.is_none() && is_urlencoded {
        let (parts, body) = req.into_parts();
        let Ok(collected) = http_body_util::Limited::new(body, MAX_CSRF_FORM_BYTES)
            .collect()
            .await
        else {
            return AppError::BadRequest("Form payload exceeds maximum allowed size".to_string())
                .into_format_response(format);
        };
        let bytes = collected.to_bytes();
        form_token = extract_urlencoded_field(&bytes, CSRF_FIELD_NAME);
        req = Request::from_parts(parts, Body::from(bytes));
    } else if header_token.is_none() && is_multipart {
        let (parts, body) = req.into_parts();
        let Ok(collected) = http_body_util::Limited::new(body, MAX_CSRF_MULTIPART_BYTES)
            .collect()
            .await
        else {
            return AppError::BadRequest(
                "Multipart upload exceeds maximum allowed CSRF buffer size".to_string(),
            )
            .into_format_response(format);
        };
        let bytes = collected.to_bytes();
        if let Some(boundary) = extract_multipart_boundary(&content_type_raw) {
            form_token = extract_multipart_field(&bytes, &boundary, CSRF_FIELD_NAME);
        }
        req = Request::from_parts(parts, Body::from(bytes));
    }

    let submitted_token = header_token.or(form_token);
    let must_verify_cookie_token = has_session_cookie || csrf_cookie.is_some();

    if must_verify_cookie_token {
        let Some(nonce) = csrf_cookie else {
            return AppError::Forbidden(
                "CSRF check failed: missing ferrik_csrf cookie".to_string(),
            )
            .into_format_response(format);
        };
        let Some(token) = submitted_token else {
            return AppError::Forbidden(
                "CSRF check failed: missing _csrf_token or X-CSRF-Token".to_string(),
            )
            .into_format_response(format);
        };
        if !verify_csrf_token(&token, &nonce, &cfg.secret_key) {
            return AppError::Forbidden("CSRF check failed: invalid CSRF token".to_string())
                .into_format_response(format);
        }
    } else if let Some(token) = submitted_token {
        // Even without cookies, reject a forged/tampered token if one was explicitly supplied
        let valid_standalone = token
            .split_once('.')
            .is_some_and(|(n, _)| verify_csrf_token(&token, n, &cfg.secret_key));
        if !valid_standalone {
            return AppError::Forbidden("CSRF check failed: invalid CSRF token".to_string())
                .into_format_response(format);
        }
    }

    next.run(req).await
}

fn validate_same_origin_headers(headers: &HeaderMap) -> Result<(), String> {
    if let Some(fetch_site) = headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
    {
        let fs = fetch_site.trim().to_ascii_lowercase();
        if fs != "same-origin" && fs != "none" {
            return Err(format!(
                "CSRF check failed: Sec-Fetch-Site '{}' is not allowed",
                fetch_site.trim()
            ));
        }
    }

    if let Some(origin_val) = headers.get(header::ORIGIN) {
        let origin = origin_val
            .to_str()
            .map_err(|_| "CSRF check failed: malformed Origin header".to_string())?
            .trim()
            .trim_end_matches('/');

        let Some(rest) = origin
            .strip_prefix("http://")
            .or_else(|| origin.strip_prefix("https://"))
        else {
            return Err(format!("CSRF check failed: untrusted Origin '{}'", origin));
        };
        let authority = rest.split('/').next().unwrap_or("");
        if authority.is_empty() {
            return Err(format!("CSRF check failed: untrusted Origin '{}'", origin));
        }

        if let Some(host_val) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
            if !host_val.trim().eq_ignore_ascii_case(authority) {
                return Err(format!(
                    "CSRF check failed: Origin '{}' does not match Host '{}'",
                    origin,
                    host_val.trim()
                ));
            }
        } else {
            let host_only = authority.split(':').next().unwrap_or(authority);
            if !(host_only.eq_ignore_ascii_case("localhost")
                || host_only == "127.0.0.1"
                || authority.starts_with("[::1]"))
            {
                return Err(format!("CSRF check failed: cross-origin '{}'", origin));
            }
        }
    }

    Ok(())
}

fn extract_urlencoded_field(bytes: &[u8], target_key: &str) -> Option<String> {
    let raw = std::str::from_utf8(bytes).ok()?;
    for pair in raw.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        if k == target_key {
            let decoded = percent_decode_plus(v);
            if !decoded.is_empty() {
                return Some(decoded);
            }
        }
    }
    None
}

fn percent_decode_plus(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                    if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                        out.push(val);
                        i += 3;
                        continue;
                    }
                }
                out.push(bytes[i]);
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn extract_multipart_boundary(content_type: &str) -> Option<String> {
    for param in content_type.split(';').skip(1) {
        let trimmed = param.trim();
        if let Some((k, v)) = trimmed.split_once('=') {
            if k.trim().eq_ignore_ascii_case("boundary") {
                let b = v.trim().trim_matches('"');
                if !b.is_empty() {
                    return Some(b.to_string());
                }
            }
        }
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn extract_multipart_field(body: &[u8], boundary: &str, field_name: &str) -> Option<String> {
    let delimiter = format!("--{}", boundary).into_bytes();
    let target_name = format!("name=\"{}\"", field_name);
    let mut pos = 0;

    while let Some(rel) = find_subslice(&body[pos..], &delimiter) {
        let after_delim = pos + rel + delimiter.len();
        if body.get(after_delim..after_delim + 2) == Some(b"--") {
            break;
        }
        // Skip optional CRLF or LF after boundary
        let part_start = if body.get(after_delim..after_delim + 2) == Some(b"\r\n") {
            after_delim + 2
        } else if body.get(after_delim) == Some(&b'\n') {
            after_delim + 1
        } else {
            after_delim
        };

        let next_delim_rel = find_subslice(&body[part_start..], &delimiter)?;
        let part_end = part_start + next_delim_rel;
        let part = &body[part_start..part_end];

        // Split headers and body on \r\n\r\n or \n\n
        let (headers_bytes, value_bytes) = if let Some(sep) = find_subslice(part, b"\r\n\r\n") {
            (&part[..sep], &part[sep + 4..])
        } else if let Some(sep) = find_subslice(part, b"\n\n") {
            (&part[..sep], &part[sep + 2..])
        } else {
            pos = part_end;
            continue;
        };

        let headers_str = String::from_utf8_lossy(headers_bytes);
        let is_matching_field = headers_str
            .lines()
            .any(|line| {
                line.to_ascii_lowercase().starts_with("content-disposition:")
                    && line.contains(&target_name)
                    && !line.to_ascii_lowercase().contains("filename=")
            });

        if is_matching_field {
            let trimmed_bytes = value_bytes
                .strip_suffix(b"\r\n")
                .or_else(|| value_bytes.strip_suffix(b"\n"))
                .unwrap_or(value_bytes);
            let value = String::from_utf8_lossy(trimmed_bytes).trim().to_string();
            if !value.is_empty() {
                return Some(value);
            }
        }

        pos = part_end;
    }

    None
}

/// Injects `<input type="hidden" name="_csrf_token" value="...">` immediately inside
/// `<form ... method="post" ...>` tags that do not already include `_csrf_token`.
pub fn inject_csrf_hidden_inputs(html: &str, csrf_token: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len() + 128);
    let mut cursor = 0;

    while let Some(rel_form) = lower[cursor..].find("<form") {
        let form_start = cursor + rel_form;
        let after_kw = form_start + 5;
        let is_tag_boundary = html
            .as_bytes()
            .get(after_kw)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>');
        if !is_tag_boundary {
            out.push_str(&html[cursor..after_kw]);
            cursor = after_kw;
            continue;
        }

        let Some(rel_gt) = html[form_start..].find('>') else {
            break;
        };
        let tag_end = form_start + rel_gt + 1;
        let open_tag_lower = &lower[form_start..tag_end];
        let is_post_form = open_tag_lower.contains("method=\"post\"")
            || open_tag_lower.contains("method='post'")
            || open_tag_lower.contains("method=post");

        let form_close_pos = lower[tag_end..]
            .find("</form>")
            .map(|p| tag_end + p)
            .unwrap_or(html.len());
        let already_has_token = lower[tag_end..form_close_pos].contains("name=\"_csrf_token\"");

        out.push_str(&html[cursor..tag_end]);
        if is_post_form && !already_has_token {
            out.push_str(&format!(
                "<input type=\"hidden\" name=\"{}\" value=\"{}\">",
                CSRF_FIELD_NAME, csrf_token
            ));
        }
        cursor = tag_end;
    }

    out.push_str(&html[cursor..]);
    out
}

/// Shared configuration for [`request_timeout_middleware`].
#[derive(Debug, Clone, Copy)]
pub struct TimeoutConfig {
    duration: Option<Duration>,
}

impl TimeoutConfig {
    /// Creates a [`TimeoutConfig`] with `secs` seconds (`0` disables the timeout).
    pub fn from_secs(secs: u64) -> Self {
        Self {
            duration: if secs == 0 {
                None
            } else {
                Some(Duration::from_secs(secs))
            },
        }
    }
}

/// Axum middleware that aborts requests exceeding [`TimeoutConfig`] with `408 Request Timeout`.
pub async fn request_timeout_middleware(
    State(cfg): State<TimeoutConfig>,
    req: Request,
    next: Next,
) -> Response {
    let Some(limit) = cfg.duration else {
        return next.run(req).await;
    };
    let format = Format::negotiate(req.uri().path(), req.headers());
    match tokio::time::timeout(limit, next.run(req)).await {
        Ok(resp) => resp,
        Err(_) => render_status_error(
            StatusCode::REQUEST_TIMEOUT,
            "Request timed out",
            format,
            None,
        ),
    }
}

/// Max distinct client keys tracked simultaneously in [`RateLimiter`] before stale eviction.
const MAX_RATE_LIMIT_BUCKETS: usize = 4096;

#[derive(Debug, Clone)]
struct TokenBucket {
    tokens: f64,
    last_refill: Instant,
}

/// Lightweight, bounded in-memory token-bucket rate limiter protecting endpoints
/// (with automatic 6x stricter weighting on `POST /ai/auth/token`).
#[derive(Debug, Clone)]
pub struct RateLimiter {
    requests_per_minute: u32,
    buckets: Arc<Mutex<HashMap<String, TokenBucket>>>,
}

impl RateLimiter {
    /// Creates a new [`RateLimiter`] allowing `requests_per_minute` per client (`0` disables limiting).
    pub fn new(requests_per_minute: u32) -> Self {
        Self {
            requests_per_minute,
            buckets: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Attempts to consume `cost` tokens for `client_key`. Returns `true` if allowed.
    pub fn check_and_consume(&self, client_key: &str, cost: f64) -> bool {
        if self.requests_per_minute == 0 {
            return true;
        }
        let capacity = f64::from(self.requests_per_minute);
        let effective_cost = cost.min(capacity).max(1.0);
        let refill_per_sec = capacity / 60.0;
        let now = Instant::now();

        let Ok(mut map) = self.buckets.lock() else {
            return true;
        };

        if map.len() >= MAX_RATE_LIMIT_BUCKETS && !map.contains_key(client_key) {
            map.retain(|_, b| now.duration_since(b.last_refill) < Duration::from_secs(120));
            if map.len() >= MAX_RATE_LIMIT_BUCKETS {
                map.clear();
            }
        }

        let bucket = map.entry(client_key.to_string()).or_insert(TokenBucket {
            tokens: capacity,
            last_refill: now,
        });

        let elapsed = now.duration_since(bucket.last_refill).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * refill_per_sec).min(capacity);
        bucket.last_refill = now;

        if bucket.tokens >= effective_cost {
            bucket.tokens -= effective_cost;
            true
        } else {
            false
        }
    }
}

fn extract_rate_limit_key(headers: &HeaderMap) -> String {
    if let Some(raw_cred) = extract_raw_api_key(headers) {
        let digest = hash_agent_key(&raw_cred);
        return format!("key:{}", &digest[..16]);
    }
    if let Some(xff) = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
    {
        if let Some(first_ip) = xff.split(',').next().map(str::trim).filter(|s| !s.is_empty()) {
            return format!("ip:{}", first_ip);
        }
    }
    if let Some(real_ip) = headers
        .get("x-real-ip")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return format!("ip:{}", real_ip);
    }
    "ip:local".to_string()
}

/// Axum middleware enforcing per-client token-bucket rate limits (`429 Too Many Requests`).
pub async fn rate_limit_middleware(
    State(limiter): State<RateLimiter>,
    req: Request,
    next: Next,
) -> Response {
    if limiter.requests_per_minute == 0 {
        return next.run(req).await;
    }
    let path = req.uri().path();
    // Apply 6x stricter cost to credential-exchange handshakes (`/ai/auth/token`)
    let cost = if path == "/ai/auth/token" { 6.0 } else { 1.0 };
    let key = extract_rate_limit_key(req.headers());

    if !limiter.check_and_consume(&key, cost) {
        let format = Format::negotiate(path, req.headers());
        return render_status_error(
            StatusCode::TOO_MANY_REQUESTS,
            "Rate limit exceeded; please retry shortly",
            format,
            Some(("retry-after", "1")),
        );
    }

    next.run(req).await
}

fn render_status_error(
    status: StatusCode,
    message: &str,
    format: ResponseFormat,
    extra_header: Option<(&'static str, &'static str)>,
) -> Response {
    let mut resp = match format {
        ResponseFormat::Json => {
            let body = serde_json::json!({
                "status": "error",
                "code": status.as_u16(),
                "message": message,
            })
            .to_string();
            (
                status,
                [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
                body,
            )
                .into_response()
        }
        ResponseFormat::Ai => {
            let md = format!(
                "---\nstatus: error\ncode: {}\nmessage: {:?}\n---\n\n# Error {}\n\n{}\n",
                status.as_u16(),
                message,
                status.as_u16(),
                message
            );
            (
                status,
                [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
                md,
            )
                .into_response()
        }
        ResponseFormat::Html => {
            let html = format!(
                "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Error {code}</title></head><body><main><h1>Error {code}</h1><p>{msg}</p></main></body></html>",
                code = status.as_u16(),
                msg = message
            );
            (
                status,
                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                html,
            )
                .into_response()
        }
    };
    if let Some((k, v)) = extra_header {
        resp.headers_mut()
            .insert(k, HeaderValue::from_static(v));
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::ActionInput;
    use crate::testing::TestApp;
    use axum::http::StatusCode;
    use axum::middleware;
    use axum::response::Html;
    use axum::routing::get;
    use axum::{Json, Router};
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Deserialize, Serialize)]
    struct NoteForm {
        title: String,
    }

    async fn form_page() -> Html<&'static str> {
        Html(
            "<!DOCTYPE html><html><body>\
             <form method=\"post\" action=\"/notes\"><input name=\"title\"></form>\
             <form method=\"get\" action=\"/search\"><input name=\"q\"></form>\
             </body></html>",
        )
    }

    async fn create_note(ActionInput(input): ActionInput<NoteForm>) -> Json<NoteForm> {
        Json(input)
    }

    #[test]
    fn signs_verifies_and_injects_csrf_tokens() {
        let secret = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let nonce = generate_csrf_nonce();
        assert_eq!(nonce.len(), 32);

        let token = sign_csrf_token(&nonce, secret);
        assert!(verify_csrf_token(&token, &nonce, secret));
        assert!(!verify_csrf_token(&token, "different_nonce", secret));
        assert!(!verify_csrf_token(&token, &nonce, "wrong_secret"));
        assert!(!verify_csrf_token("malformed", &nonce, secret));

        let html = "<form method=\"post\" action=\"/a\"><button>Go</button></form><form method=\"get\" action=\"/b\"></form>";
        let injected = inject_csrf_hidden_inputs(html, &token);
        assert_eq!(injected.matches("name=\"_csrf_token\"").count(), 1);
        // Second pass is idempotent
        let injected_twice = inject_csrf_hidden_inputs(&injected, &token);
        assert_eq!(injected_twice.matches("name=\"_csrf_token\"").count(), 1);
    }

    #[tokio::test]
    async fn enforces_security_headers_and_csrf_layers() {
        let secret = crate::config::ephemeral_dev_secret().to_string();
        let csrf_cfg = CsrfConfig::new(secret.clone()).with_secure_cookie(true);

        let app = TestApp::spawn_with(move |_db| async move {
            Router::new()
                .route("/notes", get(form_page).post(create_note))
                .layer(middleware::from_fn_with_state(csrf_cfg, csrf_middleware))
                .layer(middleware::from_fn(security_headers_middleware))
        })
        .await;

        // 1. GET HTML sets CSP, nosniff, DENY, Set-Cookie: ferrik_csrf, and hidden _csrf_token
        let page = app.get_html("/notes").await;
        page.assert_ok()
            .assert_header_contains("content-security-policy", "script-src 'none'")
            .assert_header_contains("x-content-type-options", "nosniff")
            .assert_header_contains("x-frame-options", "DENY")
            .assert_header_contains("referrer-policy", "strict-origin-when-cross-origin")
            .assert_header_contains("set-cookie", "ferrik_csrf=")
            .assert_header_contains("set-cookie", "Secure")
            .assert_contains("name=\"_csrf_token\"");

        // 2. Cross-site Fetch Metadata blocked with 403
        let cross_site = Request::builder()
            .method(Method::POST)
            .uri("/notes")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("sec-fetch-site", "cross-site")
            .body(Body::from("title=hacked"))
            .unwrap();
        app.request(cross_site)
            .await
            .assert_status(StatusCode::FORBIDDEN);

        // 3. Cross-origin Origin header blocked with 403
        let cross_origin = Request::builder()
            .method(Method::POST)
            .uri("/notes")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::ORIGIN, "https://evil.example")
            .header(header::HOST, "127.0.0.1:3000")
            .body(Body::from("title=hacked"))
            .unwrap();
        app.request(cross_origin)
            .await
            .assert_status(StatusCode::FORBIDDEN);

        // 4. Authenticated human session WITHOUT CSRF token -> 403
        app.as_human("alice")
            .without_csrf()
            .post_form("/notes", &[("title", "No CSRF")])
            .await
            .assert_status(StatusCode::FORBIDDEN);

        // 5. Authenticated human session WITH valid CSRF token -> 200 OK & body intact
        let created: NoteForm = app
            .as_human("alice")
            .post_form("/notes", &[("title", "Valid CSRF!")])
            .await
            .assert_ok()
            .json();
        assert_eq!(created.title, "Valid CSRF!");

        // 6. Forged standalone _csrf_token -> 403
        app.post_form("/notes", &[("title", "Forged"), ("_csrf_token", "bad.token")])
            .await
            .assert_status(StatusCode::FORBIDDEN);

        // 7. Explicit Agent Bearer token bypasses browser CSRF checks
        let agent_created: NoteForm = app
            .as_agent(&["notes:write"])
            .with_api_key("ferrik_ak_dummy")
            .post_json("/notes", &NoteForm { title: "Agent".into() })
            .await
            .assert_ok()
            .json();
        assert_eq!(agent_created.title, "Agent");
    }

    #[tokio::test]
    async fn enforces_rate_limiting_timeouts_and_body_limits() {
        use axum::extract::DefaultBodyLimit;
        use axum::routing::post;

        async fn fast_ok() -> &'static str {
            "ok"
        }

        async fn slow_endpoint() -> &'static str {
            tokio::time::sleep(Duration::from_millis(1200)).await;
            "done"
        }

        async fn echo_bytes(bytes: axum::body::Bytes) -> String {
            format!("len={}", bytes.len())
        }

        let limiter = RateLimiter::new(6);
        let timeout_cfg = TimeoutConfig::from_secs(1);

        let app = TestApp::spawn_with(move |_db| async move {
            Router::new()
                .route("/ping", get(fast_ok))
                .route("/ai/auth/token", post(fast_ok))
                .route("/slow", get(slow_endpoint))
                .route("/upload", post(echo_bytes))
                .layer(DefaultBodyLimit::max(64))
                .layer(middleware::from_fn_with_state(
                    timeout_cfg,
                    request_timeout_middleware,
                ))
                .layer(middleware::from_fn_with_state(limiter, rate_limit_middleware))
        })
        .await;

        // 1. Body size limit: <= 64 bytes succeeds, > 64 bytes fails with 413 Payload Too Large
        let small = Request::builder()
            .method(Method::POST)
            .uri("/upload")
            .header("x-forwarded-for", "10.0.0.1")
            .body(Body::from("hello"))
            .unwrap();
        app.request(small).await.assert_ok().assert_contains("len=5");

        let huge = Request::builder()
            .method(Method::POST)
            .uri("/upload")
            .header("x-forwarded-for", "10.0.0.1")
            .body(Body::from("x".repeat(256)))
            .unwrap();
        app.request(huge)
            .await
            .assert_status(StatusCode::PAYLOAD_TOO_LARGE);

        // 2. `/ai/auth/token` carries 6x cost, so 1st request exhausts a 6-RPM bucket for IP 10.0.0.2
        let auth_1 = Request::builder()
            .method(Method::POST)
            .uri("/ai/auth/token")
            .header("x-forwarded-for", "10.0.0.2")
            .header(header::ACCEPT, "application/json")
            .body(Body::empty())
            .unwrap();
        app.request(auth_1).await.assert_ok();

        let auth_2 = Request::builder()
            .method(Method::POST)
            .uri("/ai/auth/token")
            .header("x-forwarded-for", "10.0.0.2")
            .header(header::ACCEPT, "application/json")
            .body(Body::empty())
            .unwrap();
        app.request(auth_2)
            .await
            .assert_status(StatusCode::TOO_MANY_REQUESTS)
            .assert_header_contains("retry-after", "1");

        // Different client IP (`x-real-ip`) has an independent rate-limit bucket
        let other_ip = Request::builder()
            .method(Method::GET)
            .uri("/ping")
            .header("x-real-ip", "10.0.0.3")
            .body(Body::empty())
            .unwrap();
        app.request(other_ip).await.assert_ok();

        // 3. Slow handler exceeding 1s timeout returns 408 Request Timeout (in AI format when requested)
        let slow_req = Request::builder()
            .method(Method::GET)
            .uri("/slow")
            .header("x-real-ip", "10.0.0.4")
            .header(header::ACCEPT, "text/markdown")
            .body(Body::empty())
            .unwrap();
        app.request(slow_req)
            .await
            .assert_status(StatusCode::REQUEST_TIMEOUT)
            .assert_contains("code: 408");
    }
}
