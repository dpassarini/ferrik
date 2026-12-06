//! Web security primitives for Ferrik: Zero-JS Security Headers (`Content-Security-Policy`,
//! `X-Frame-Options`, `X-Content-Type-Options`, `Referrer-Policy`) and native CSRF protection.

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method};
use axum::middleware::Next;
use axum::response::Response;
use http_body_util::BodyExt;
use rand::RngCore;
use std::sync::Arc;

use crate::auth::{constant_time_eq, extract_raw_api_key, hmac_sha256, SESSION_COOKIE_NAME};
use crate::config::ephemeral_dev_secret;
use crate::error::AppError;
use crate::response::Format;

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

    let is_urlencoded = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            ct.to_ascii_lowercase()
                .contains("application/x-www-form-urlencoded")
        });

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
}
