//! Built-in testing framework (`ferrik::testing`) for Ferrik applications.
//!
//! Spawns an isolated application instance backed by an in-memory SQLite database
//! and exposes a fluent triple-interface client (`HTML`, `JSON`, `.ai`, and MCP).

use axum::body::Body;
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use sea_orm::DatabaseConnection;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use std::future::Future;
use tower::ServiceExt;

use crate::db;

/// Isolated test harness wrapping an Axum [`Router`] and an in-memory SQLite database.
pub struct TestApp {
    router: Router,
    db: DatabaseConnection,
}

impl TestApp {
    /// Creates a `TestApp` from an existing router and database connection.
    pub fn from_router(router: Router, db: DatabaseConnection) -> Self {
        Self { router, db }
    }

    /// Spawns a new `TestApp` with an isolated in-memory SQLite database.
    ///
    /// The `builder` closure receives the freshly created [`DatabaseConnection`],
    /// runs any pending migrations, and returns the application [`Router`].
    #[cfg(feature = "db-sqlite")]
    pub async fn spawn_with<F, Fut>(builder: F) -> Self
    where
        F: FnOnce(DatabaseConnection) -> Fut,
        Fut: Future<Output = Router>,
    {
        let db = db::connect_in_memory()
            .await
            .expect("Failed to connect to in-memory SQLite database for TestApp");
        let router = builder(db.clone()).await;
        Self { router, db }
    }

    /// Returns a reference to the test database connection.
    pub fn db(&self) -> &DatabaseConnection {
        &self.db
    }

    /// Sends a `GET` request expecting HTML (`Accept: text/html`).
    pub async fn get_html(&self, path: &str) -> TestResponse {
        self.send(
            Method::GET,
            path,
            &[(header::ACCEPT.as_str(), "text/html")],
            Body::empty(),
        )
        .await
    }

    /// Sends a `POST` request with URL-encoded form data.
    pub async fn post_form(&self, path: &str, fields: &[(&str, &str)]) -> TestResponse {
        let encoded = encode_form(fields);
        self.send(
            Method::POST,
            path,
            &[
                (header::CONTENT_TYPE.as_str(), "application/x-www-form-urlencoded"),
                (header::ACCEPT.as_str(), "text/html"),
            ],
            Body::from(encoded),
        )
        .await
    }

    /// Sends a `GET` request expecting JSON (`Accept: application/json`).
    pub async fn get_json(&self, path: &str) -> TestResponse {
        self.send(
            Method::GET,
            path,
            &[(header::ACCEPT.as_str(), "application/json")],
            Body::empty(),
        )
        .await
    }

    /// Sends a `POST` request with a JSON payload.
    pub async fn post_json<T: Serialize>(&self, path: &str, body: &T) -> TestResponse {
        let payload = serde_json::to_vec(body).expect("Failed to serialize JSON request body");
        self.send(
            Method::POST,
            path,
            &[
                (header::CONTENT_TYPE.as_str(), "application/json"),
                (header::ACCEPT.as_str(), "application/json"),
            ],
            Body::from(payload),
        )
        .await
    }

    /// Sends a `PUT` request with a JSON payload.
    pub async fn put_json<T: Serialize>(&self, path: &str, body: &T) -> TestResponse {
        let payload = serde_json::to_vec(body).expect("Failed to serialize JSON request body");
        self.send(
            Method::PUT,
            path,
            &[
                (header::CONTENT_TYPE.as_str(), "application/json"),
                (header::ACCEPT.as_str(), "application/json"),
            ],
            Body::from(payload),
        )
        .await
    }

    /// Sends a `POST` request with `multipart/form-data` text fields and files.
    pub async fn post_multipart(
        &self,
        path: &str,
        fields: &[(&str, &str)],
        files: &[(&str, &str, &str, &[u8])],
    ) -> TestResponse {
        let (boundary, payload) = encode_multipart(fields, files);
        let content_type = format!("multipart/form-data; boundary={}", boundary);
        self.send(
            Method::POST,
            path,
            &[
                (header::CONTENT_TYPE.as_str(), content_type.as_str()),
                (header::ACCEPT.as_str(), "application/json"),
            ],
            Body::from(payload),
        )
        .await
    }

    /// Sends a `POST` request with a raw binary body and custom headers (e.g. `X-Filename`).
    pub async fn post_bytes(
        &self,
        path: &str,
        content_type: &str,
        extra_headers: &[(&str, &str)],
        bytes: Vec<u8>,
    ) -> TestResponse {
        let mut headers = vec![
            (header::CONTENT_TYPE.as_str(), content_type),
            (header::ACCEPT.as_str(), "application/json"),
        ];
        headers.extend_from_slice(extra_headers);
        self.send(Method::POST, path, &headers, Body::from(bytes))
            .await
    }

    /// Sends a `PUT` request with a raw binary body and custom headers (e.g. direct uploads).
    pub async fn put_bytes(
        &self,
        path: &str,
        content_type: &str,
        extra_headers: &[(&str, &str)],
        bytes: Vec<u8>,
    ) -> TestResponse {
        let mut headers = vec![(header::CONTENT_TYPE.as_str(), content_type)];
        headers.extend_from_slice(extra_headers);
        self.send(Method::PUT, path, &headers, Body::from(bytes))
            .await
    }

    /// Sends a `DELETE` request.
    pub async fn delete(&self, path: &str) -> TestResponse {
        self.send(
            Method::DELETE,
            path,
            &[(header::ACCEPT.as_str(), "application/json")],
            Body::empty(),
        )
        .await
    }

    /// Sends a `GET` request expecting AI-Native Markdown (`Accept: text/markdown`).
    pub async fn get_ai(&self, path: &str) -> TestResponse {
        self.send(
            Method::GET,
            path,
            &[
                (header::ACCEPT.as_str(), "text/markdown"),
                ("x-agent-mode", "true"),
            ],
            Body::empty(),
        )
        .await
    }

    /// Returns a scoped AI agent test client for authenticated agent and MCP calls.
    pub fn as_agent<'a>(&'a self, scopes: &[&str]) -> AgentTestClient<'a> {
        AgentTestClient {
            app: self,
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
            api_key: None,
        }
    }

    /// Returns an authenticated human browser test client carrying a signed `ferrik_session`
    /// cookie and synchronized `ferrik_csrf` cookie + `_csrf_token`.
    pub fn as_human<'a>(&'a self, user_id: impl Into<String>) -> HumanTestClient<'a> {
        HumanTestClient {
            app: self,
            user_id: user_id.into(),
            email: None,
            secret_key: crate::config::ephemeral_dev_secret().to_string(),
            include_csrf: true,
        }
    }

    /// Sends a custom [`axum::http::Request`] directly through the test router.
    pub async fn request(&self, request: Request<Body>) -> TestResponse {
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("Router service error during test");

        let status = response.status();
        let resp_headers = response.headers().clone();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("Failed to read test response body")
            .to_bytes();
        let raw_body = bytes.to_vec();
        let body_text = String::from_utf8_lossy(&raw_body).to_string();

        TestResponse {
            status,
            headers: resp_headers,
            body: body_text,
            raw_body,
        }
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        headers: &[(&str, &str)],
        body: Body,
    ) -> TestResponse {
        let mut builder = Request::builder().method(method).uri(path);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let request = builder.body(body).expect("Failed to build test HTTP request");
        self.request(request).await
    }
}

/// Fluent test client scoped to an AI agent identity.
pub struct AgentTestClient<'a> {
    app: &'a TestApp,
    scopes: Vec<String>,
    api_key: Option<String>,
}

impl<'a> AgentTestClient<'a> {
    /// Returns the scopes configured on this test client (for assertion/test setup).
    pub fn scopes(&self) -> &[String] {
        &self.scopes
    }

    /// Attaches a bearer Agent API Key (`ferrik_ak_...`) to requests made by this client.
    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// Sends an AI-mode `GET` request with agent headers.
    pub async fn get_ai(&self, path: &str) -> TestResponse {
        let mut headers = vec![
            (header::ACCEPT.as_str(), "text/markdown"),
            ("x-agent-mode", "true"),
        ];
        let auth_val;
        if let Some(key) = &self.api_key {
            auth_val = format!("Bearer {}", key);
            headers.push((header::AUTHORIZATION.as_str(), auth_val.as_str()));
        }
        self.app
            .send(Method::GET, path, &headers, Body::empty())
            .await
    }

    /// Sends a JSON `GET` request authenticated with this agent's bearer token.
    pub async fn get_json(&self, path: &str) -> TestResponse {
        let mut headers = vec![(header::ACCEPT.as_str(), "application/json")];
        let auth_val;
        if let Some(key) = &self.api_key {
            auth_val = format!("Bearer {}", key);
            headers.push((header::AUTHORIZATION.as_str(), auth_val.as_str()));
        }
        self.app
            .send(Method::GET, path, &headers, Body::empty())
            .await
    }

    /// Sends a JSON `POST` request authenticated with this agent's bearer token.
    pub async fn post_json<T: Serialize>(&self, path: &str, body: &T) -> TestResponse {
        let payload = serde_json::to_vec(body).expect("Failed to serialize JSON request body");
        let mut headers = vec![
            (header::CONTENT_TYPE.as_str(), "application/json"),
            (header::ACCEPT.as_str(), "application/json"),
        ];
        let auth_val;
        if let Some(key) = &self.api_key {
            auth_val = format!("Bearer {}", key);
            headers.push((header::AUTHORIZATION.as_str(), auth_val.as_str()));
        }
        self.app
            .send(Method::POST, path, &headers, Body::from(payload))
            .await
    }

    /// Sends a JSON `PUT` request authenticated with this agent's bearer token.
    pub async fn put_json<T: Serialize>(&self, path: &str, body: &T) -> TestResponse {
        let payload = serde_json::to_vec(body).expect("Failed to serialize JSON request body");
        let mut headers = vec![
            (header::CONTENT_TYPE.as_str(), "application/json"),
            (header::ACCEPT.as_str(), "application/json"),
        ];
        let auth_val;
        if let Some(key) = &self.api_key {
            auth_val = format!("Bearer {}", key);
            headers.push((header::AUTHORIZATION.as_str(), auth_val.as_str()));
        }
        self.app
            .send(Method::PUT, path, &headers, Body::from(payload))
            .await
    }

    /// Sends a `DELETE` request authenticated with this agent's bearer token.
    pub async fn delete(&self, path: &str) -> TestResponse {
        let mut headers = vec![(header::ACCEPT.as_str(), "application/json")];
        let auth_val;
        if let Some(key) = &self.api_key {
            auth_val = format!("Bearer {}", key);
            headers.push((header::AUTHORIZATION.as_str(), auth_val.as_str()));
        }
        self.app
            .send(Method::DELETE, path, &headers, Body::empty())
            .await
    }

    /// Invokes an MCP tool via JSON-RPC `POST /mcp`.
    pub async fn call_mcp_tool(&self, tool_name: &str, arguments: Value) -> TestResponse {
        let rpc = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": arguments
            }
        });
        let payload = serde_json::to_vec(&rpc).expect("Failed to serialize MCP payload");
        let mut headers = vec![
            (header::CONTENT_TYPE.as_str(), "application/json"),
            (header::ACCEPT.as_str(), "application/json"),
        ];
        let auth_val;
        if let Some(key) = &self.api_key {
            auth_val = format!("Bearer {}", key);
            headers.push((header::AUTHORIZATION.as_str(), auth_val.as_str()));
        }
        self.app
            .send(Method::POST, "/mcp", &headers, Body::from(payload))
            .await
    }
}

/// Fluent test client representing an authenticated human browser session (`AuthActor::Human`).
pub struct HumanTestClient<'a> {
    app: &'a TestApp,
    user_id: String,
    email: Option<String>,
    secret_key: String,
    include_csrf: bool,
}

impl<'a> HumanTestClient<'a> {
    /// Sets an email address on the signed [`crate::auth::UserSession`].
    pub fn with_email(mut self, email: impl Into<String>) -> Self {
        self.email = Some(email.into());
        self
    }

    /// Overrides the signing secret key (defaults to [`crate::config::ephemeral_dev_secret`]).
    pub fn with_secret_key(mut self, secret_key: impl Into<String>) -> Self {
        self.secret_key = secret_key.into();
        self
    }

    /// Omits the CSRF token when sending state-changing requests (useful for testing `403` CSRF rejection).
    pub fn without_csrf(mut self) -> Self {
        self.include_csrf = false;
        self
    }

    fn session_cookie_pair(&self) -> String {
        let session = crate::auth::UserSession {
            user_id: self.user_id.clone(),
            email: self.email.clone(),
        };
        let val = crate::auth::issue_session_cookie_value(
            &session,
            &self.secret_key,
            crate::auth::DEFAULT_SESSION_TTL_SECS,
        )
        .expect("Failed to sign test session cookie");
        format!("{}={}", crate::auth::SESSION_COOKIE_NAME, val)
    }

    fn cookies_and_csrf(&self) -> (String, Option<String>) {
        let session_pair = self.session_cookie_pair();
        if !self.include_csrf {
            return (session_pair, None);
        }
        let nonce = crate::security::generate_csrf_nonce();
        let token = crate::security::sign_csrf_token(&nonce, &self.secret_key);
        let cookies = format!(
            "{}; {}={}",
            session_pair,
            crate::security::CSRF_COOKIE_NAME,
            nonce
        );
        (cookies, Some(token))
    }

    pub async fn get_html(&self, path: &str) -> TestResponse {
        let cookie = self.session_cookie_pair();
        self.app
            .send(
                Method::GET,
                path,
                &[
                    (header::ACCEPT.as_str(), "text/html"),
                    (header::COOKIE.as_str(), cookie.as_str()),
                ],
                Body::empty(),
            )
            .await
    }

    pub async fn get_json(&self, path: &str) -> TestResponse {
        let cookie = self.session_cookie_pair();
        self.app
            .send(
                Method::GET,
                path,
                &[
                    (header::ACCEPT.as_str(), "application/json"),
                    (header::COOKIE.as_str(), cookie.as_str()),
                ],
                Body::empty(),
            )
            .await
    }

    pub async fn post_form(&self, path: &str, fields: &[(&str, &str)]) -> TestResponse {
        let (cookies, csrf_tok) = self.cookies_and_csrf();
        let mut all_fields: Vec<(&str, &str)> = fields.to_vec();
        if let Some(ref tok) = csrf_tok {
            all_fields.push((crate::security::CSRF_FIELD_NAME, tok.as_str()));
        }
        let encoded = encode_form(&all_fields);
        self.app
            .send(
                Method::POST,
                path,
                &[
                    (
                        header::CONTENT_TYPE.as_str(),
                        "application/x-www-form-urlencoded",
                    ),
                    (header::ACCEPT.as_str(), "text/html"),
                    (header::COOKIE.as_str(), cookies.as_str()),
                ],
                Body::from(encoded),
            )
            .await
    }

    pub async fn post_multipart(
        &self,
        path: &str,
        fields: &[(&str, &str)],
        files: &[(&str, &str, &str, &[u8])],
    ) -> TestResponse {
        let (cookies, csrf_tok) = self.cookies_and_csrf();
        let mut all_fields: Vec<(&str, &str)> = fields.to_vec();
        if let Some(ref tok) = csrf_tok {
            all_fields.push((crate::security::CSRF_FIELD_NAME, tok.as_str()));
        }
        let (boundary, payload) = encode_multipart(&all_fields, files);
        let content_type = format!("multipart/form-data; boundary={}", boundary);
        self.app
            .send(
                Method::POST,
                path,
                &[
                    (header::CONTENT_TYPE.as_str(), content_type.as_str()),
                    (header::ACCEPT.as_str(), "text/html"),
                    (header::COOKIE.as_str(), cookies.as_str()),
                ],
                Body::from(payload),
            )
            .await
    }

    pub async fn post_json<T: Serialize>(&self, path: &str, body: &T) -> TestResponse {
        let payload = serde_json::to_vec(body).expect("Failed to serialize JSON request body");
        let (cookies, csrf_tok) = self.cookies_and_csrf();
        let mut headers = vec![
            (header::CONTENT_TYPE.as_str(), "application/json"),
            (header::ACCEPT.as_str(), "application/json"),
            (header::COOKIE.as_str(), cookies.as_str()),
        ];
        if let Some(ref tok) = csrf_tok {
            headers.push((crate::security::CSRF_HEADER_NAME, tok.as_str()));
        }
        self.app
            .send(Method::POST, path, &headers, Body::from(payload))
            .await
    }

    pub async fn put_json<T: Serialize>(&self, path: &str, body: &T) -> TestResponse {
        let payload = serde_json::to_vec(body).expect("Failed to serialize JSON request body");
        let (cookies, csrf_tok) = self.cookies_and_csrf();
        let mut headers = vec![
            (header::CONTENT_TYPE.as_str(), "application/json"),
            (header::ACCEPT.as_str(), "application/json"),
            (header::COOKIE.as_str(), cookies.as_str()),
        ];
        if let Some(ref tok) = csrf_tok {
            headers.push((crate::security::CSRF_HEADER_NAME, tok.as_str()));
        }
        self.app
            .send(Method::PUT, path, &headers, Body::from(payload))
            .await
    }

    pub async fn delete(&self, path: &str) -> TestResponse {
        let (cookies, csrf_tok) = self.cookies_and_csrf();
        let mut headers = vec![
            (header::ACCEPT.as_str(), "application/json"),
            (header::COOKIE.as_str(), cookies.as_str()),
        ];
        if let Some(ref tok) = csrf_tok {
            headers.push((crate::security::CSRF_HEADER_NAME, tok.as_str()));
        }
        self.app
            .send(Method::DELETE, path, &headers, Body::empty())
            .await
    }
}

/// Captured HTTP response with fluent assertion helpers.
#[derive(Debug, Clone)]
pub struct TestResponse {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
    raw_body: Vec<u8>,
}

impl TestResponse {
    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    pub fn text(&self) -> &str {
        &self.body
    }

    pub fn bytes(&self) -> &[u8] {
        &self.raw_body
    }

    pub fn json<T: DeserializeOwned>(&self) -> T {
        serde_json::from_str(&self.body).unwrap_or_else(|e| {
            panic!(
                "Failed to parse JSON response ({}): {}\nBody: {}",
                self.status, e, self.body
            )
        })
    }

    pub fn assert_status(&self, expected: StatusCode) -> &Self {
        assert_eq!(
            self.status, expected,
            "Expected HTTP {}, got {}.\nBody:\n{}",
            expected, self.status, self.body
        );
        self
    }

    pub fn assert_ok(&self) -> &Self {
        self.assert_status(StatusCode::OK)
    }

    pub fn assert_contains(&self, needle: &str) -> &Self {
        assert!(
            self.body.contains(needle),
            "Expected response body to contain {:?}, but it did not.\nBody:\n{}",
            needle,
            self.body
        );
        self
    }

    pub fn assert_header_contains(&self, name: &str, needle: &str) -> &Self {
        let actual = self
            .headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            actual.contains(needle),
            "Expected header '{}' to contain {:?}, got {:?}",
            name,
            needle,
            actual
        );
        self
    }

    /// Asserts that an `.ai` Markdown response exposes the given action affordance name.
    pub fn assert_has_action(&self, action_name: &str) -> &Self {
        let marker = format!("**{}**", action_name);
        assert!(
            self.body.contains("## Available Actions") && self.body.contains(&marker),
            "Expected AI response to include action {:?} under '## Available Actions'.\nBody:\n{}",
            action_name,
            self.body
        );
        self
    }
}

fn encode_form(fields: &[(&str, &str)]) -> String {
    fields
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn encode_multipart(
    fields: &[(&str, &str)],
    files: &[(&str, &str, &str, &[u8])],
) -> (String, Vec<u8>) {
    let boundary = "----FerrikTestBoundary7MA4YWxkTrZu0gW".to_string();
    let mut body = Vec::new();

    for (name, value) in fields {
        body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
        body.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{}\"\r\n\r\n", name).as_bytes(),
        );
        body.extend_from_slice(value.as_bytes());
        body.extend_from_slice(b"\r\n");
    }

    for (field_name, filename, content_type, data) in files {
        body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
        body.extend_from_slice(
            format!(
                "Content-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\n",
                field_name, filename
            )
            .as_bytes(),
        );
        body.extend_from_slice(format!("Content-Type: {}\r\n\r\n", content_type).as_bytes());
        body.extend_from_slice(data);
        body.extend_from_slice(b"\r\n");
    }

    body.extend_from_slice(format!("--{}--\r\n", boundary).as_bytes());
    (boundary, body)
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{:02X}", other)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::response::{ActionAffordance, ActionResponse, Format};
    use axum::routing::{delete, get, post};
    use axum::Json;
    use serde::Deserialize;

    #[derive(Debug, Serialize, Deserialize, PartialEq)]
    struct Item {
        name: String,
    }

    async fn demo_handler(Format(fmt): Format) -> ActionResponse<Item> {
        ActionResponse::new(
            fmt,
            Item {
                name: "widget".into(),
            },
        )
        .with_title("Demo")
        .with_canonical_url("/items")
        .with_html("<main><h1>Demo</h1></main>")
        .with_action(ActionAffordance::new(
            "create_item",
            "POST",
            "/items",
            "Create item",
        ))
    }

    async fn echo_json(Json(item): Json<Item>) -> Json<Item> {
        Json(item)
    }

    async fn delete_item() -> StatusCode {
        StatusCode::NO_CONTENT
    }

    async fn form_handler(body: String) -> String {
        body
    }

    #[tokio::test]
    async fn test_app_supports_html_json_ai_and_agent_clients() {
        struct StaticKeyStore(String);

        #[async_trait::async_trait]
        impl crate::auth::AgentKeyStore for StaticKeyStore {
            async fn resolve_by_hash(
                &self,
                key_hash: &str,
            ) -> Result<Option<crate::auth::AgentPrincipal>, crate::error::AppError> {
                if key_hash == self.0 {
                    Ok(Some(crate::auth::AgentPrincipal {
                        agent_id: 1,
                        name: "test-bot".into(),
                        scopes: vec!["items:read".into(), "items:write".into()],
                    }))
                } else {
                    Ok(None)
                }
            }
        }

        let expected_hash = crate::auth::hash_agent_key("ferrik_ak_test");
        let app = TestApp::spawn_with(move |_db| async move {
            let manifest = crate::discovery::AgentManifest::new("demo_app", "0.1.0")
                .with_action(ActionAffordance::new(
                    "create_item",
                    "POST",
                    "/items",
                    "Create an item",
                ));
            let mcp = crate::mcp::McpServer::from_manifest(&manifest)
                .with_key_store(std::sync::Arc::new(StaticKeyStore(expected_hash)));
            let router = Router::new()
                .route("/items", get(demo_handler).post(echo_json).put(echo_json))
                .route("/items/1", delete(delete_item))
                .route("/form", post(form_handler));
            crate::mcp::mount_mcp(router, mcp)
        })
        .await;

        app.db().ping().await.unwrap();

        app.get_html("/items")
            .await
            .assert_ok()
            .assert_contains("<h1>Demo</h1>")
            .assert_header_contains("link", "/.well-known/ferrik-agent.json");

        let item: Item = app.get_json("/items").await.assert_ok().json();
        assert_eq!(item.name, "widget");

        app.get_ai("/items")
            .await
            .assert_ok()
            .assert_contains("canonical_url: /items")
            .assert_has_action("create_item");

        let created: Item = app
            .post_json("/items", &Item { name: "new".into() })
            .await
            .assert_ok()
            .json();
        assert_eq!(created.name, "new");

        let updated: Item = app
            .put_json("/items", &Item { name: "upd".into() })
            .await
            .assert_ok()
            .json();
        assert_eq!(updated.name, "upd");

        app.delete("/items/1")
            .await
            .assert_status(StatusCode::NO_CONTENT);

        app.post_form("/form", &[("title", "hello world!")])
            .await
            .assert_ok()
            .assert_contains("title=hello+world%21");

        let agent = app.as_agent(&["items:read", "items:write"]).with_api_key("ferrik_ak_test");
        agent.get_ai("/items").await.assert_ok().assert_has_action("create_item");

        let mcp: Value = agent
            .call_mcp_tool("create_item", serde_json::json!({ "name": "bot" }))
            .await
            .assert_ok()
            .json();
        assert_eq!(mcp["result"]["isError"], false);
        assert!(mcp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("bot"));
    }
}
