//! Built-in Model Context Protocol (MCP) server for Ferrik applications.
//!
//! Exposes `.ai` GET endpoints as MCP Resources (`ferrik://<resource>`) and mutation
//! controller actions as MCP Tools using `schemars`-generated JSON Schemas.
//! Supports both local `stdio` transport (`ferrik mcp serve`) and remote `/mcp` HTTP/SSE.

use axum::body::Body;
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use http_body_util::BodyExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::Arc;
use tower::ServiceExt;

use crate::auth::{extract_raw_api_key, resolve_agent_credential, AgentKeyStore, AgentPrincipal};
use crate::config::ephemeral_dev_secret;
use crate::discovery::AgentManifest;

/// MCP protocol version advertised during `initialize`.
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// JSON-RPC 2.0 request envelope.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
}

/// JSON-RPC 2.0 response envelope.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

impl JsonRpcResponse {
    pub fn ok(id: Option<Value>, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Option<Value>, code: i32, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id: Some(id.unwrap_or(Value::Null)),
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
            }),
        }
    }
}

/// MCP Resource descriptor auto-mapped from a `.ai` `GET` route.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpResource {
    pub uri: String,
    pub name: String,
    pub description: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    #[serde(skip_serializing)]
    pub route_path: String,
}

/// MCP Tool descriptor auto-mapped from a mutation `ActionAffordance`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpTool {
    pub name: String,
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
    #[serde(skip_serializing)]
    pub method: String,
    #[serde(skip_serializing)]
    pub route_path: String,
}

type ToolHandler = Arc<dyn Fn(Value) -> Result<Value, String> + Send + Sync>;
type ResourceHandler = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// Native MCP server built from a Ferrik [`AgentManifest`].
#[derive(Clone)]
pub struct McpServer {
    pub server_name: String,
    pub server_version: String,
    pub resources: Vec<McpResource>,
    pub tools: Vec<McpTool>,
    tool_handlers: HashMap<String, ToolHandler>,
    resource_handlers: HashMap<String, ResourceHandler>,
    key_store: Option<Arc<dyn AgentKeyStore>>,
    secret_key: String,
    allowed_origins: Vec<String>,
    require_auth: bool,
}

impl McpServer {
    /// Builds an [`McpServer`] automatically mapping `.ai` GET endpoints to MCP Resources
    /// (`ferrik://<name>`) and manifest actions to MCP Tools.
    ///
    /// By default, HTTP `/mcp` authentication is **enabled** (`require_auth = true`).
    /// Call [`McpServer::with_auth_required`]`(false)` to explicitly opt into anonymous HTTP access.
    pub fn from_manifest(manifest: &AgentManifest) -> Self {
        let resources = manifest
            .endpoints
            .iter()
            .filter(|e| e.method.eq_ignore_ascii_case("GET"))
            .map(|e| McpResource {
                uri: format!("ferrik://{}", e.name),
                name: e.name.clone(),
                description: e.description.clone(),
                mime_type: if e.path.ends_with(".json") {
                    "application/json".to_string()
                } else {
                    "text/markdown".to_string()
                },
                route_path: e.path.clone(),
            })
            .collect();

        let tools = manifest
            .actions
            .iter()
            .map(|a| McpTool {
                name: a.name.clone(),
                description: a.description.clone(),
                input_schema: enrich_tool_schema_with_path_params(
                    a.input_schema.clone(),
                    &a.path,
                ),
                method: a.method.clone(),
                route_path: a.path.clone(),
            })
            .collect();

        Self {
            server_name: manifest.app_name.clone(),
            server_version: manifest.version.clone(),
            resources,
            tools,
            tool_handlers: HashMap::new(),
            resource_handlers: HashMap::new(),
            key_store: None,
            secret_key: ephemeral_dev_secret().to_string(),
            allowed_origins: Vec::new(),
            require_auth: true,
        }
    }

    /// Configures an [`AgentKeyStore`] and enforces Agent API key / access token authentication on `/mcp`.
    pub fn with_key_store(mut self, store: Arc<dyn AgentKeyStore>) -> Self {
        self.key_store = Some(store);
        self.require_auth = true;
        self
    }

    /// Configures the HMAC secret key used to verify ephemeral `ferrik_at_...` OAuth2 access tokens.
    pub fn with_secret_key(mut self, secret: impl Into<String>) -> Self {
        self.secret_key = secret.into();
        self
    }

    /// Configures additional allowed `Origin` header values for browser-initiated `/mcp` calls.
    pub fn with_allowed_origins(mut self, origins: Vec<String>) -> Self {
        self.allowed_origins = origins;
        self
    }

    /// Controls whether HTTP `/mcp` requires a valid Agent API key or access token.
    pub fn with_auth_required(mut self, required: bool) -> Self {
        self.require_auth = required;
        self
    }

    /// Registers a custom synchronous handler for an MCP tool call.
    pub fn with_tool_handler<F>(mut self, tool_name: impl Into<String>, handler: F) -> Self
    where
        F: Fn(Value) -> Result<Value, String> + Send + Sync + 'static,
    {
        self.tool_handlers
            .insert(tool_name.into(), Arc::new(handler));
        self
    }

    /// Registers a custom synchronous handler for an MCP resource URI (`ferrik://...`).
    pub fn with_resource_handler<F>(mut self, uri: impl Into<String>, handler: F) -> Self
    where
        F: Fn(&str) -> Result<String, String> + Send + Sync + 'static,
    {
        self.resource_handlers.insert(uri.into(), Arc::new(handler));
        self
    }

    /// Handles a single JSON-RPC 2.0 MCP request.
    pub fn handle_request(&self, req: JsonRpcRequest) -> JsonRpcResponse {
        match req.method.as_str() {
            "initialize" => JsonRpcResponse::ok(
                req.id,
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {
                        "resources": { "listChanged": false },
                        "tools": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": self.server_name,
                        "version": self.server_version
                    }
                }),
            ),
            "ping" => JsonRpcResponse::ok(req.id, json!({})),
            "resources/list" => JsonRpcResponse::ok(
                req.id,
                json!({ "resources": self.resources }),
            ),
            "resources/read" => self.handle_resource_read(req.id, &req.params),
            "tools/list" => JsonRpcResponse::ok(req.id, json!({ "tools": self.tools })),
            "tools/call" => self.handle_tool_call(req.id, &req.params),
            other => JsonRpcResponse::err(req.id, -32601, format!("Method not found: {}", other)),
        }
    }

    fn handle_resource_read(&self, id: Option<Value>, params: &Value) -> JsonRpcResponse {
        let Some(uri) = params.get("uri").and_then(|v| v.as_str()) else {
            return JsonRpcResponse::err(id, -32602, "Missing required parameter 'uri'");
        };
        let Some(resource) = self.resources.iter().find(|r| r.uri == uri) else {
            return JsonRpcResponse::err(id, -32002, format!("Resource not found: {}", uri));
        };

        if let Some(handler) = self.resource_handlers.get(uri) {
            return match handler(uri) {
                Ok(text) => JsonRpcResponse::ok(
                    id,
                    json!({
                        "contents": [{
                            "uri": resource.uri,
                            "mimeType": resource.mime_type,
                            "text": text
                        }]
                    }),
                ),
                Err(err) => JsonRpcResponse::err(id, -32000, err),
            };
        }

        JsonRpcResponse::err(
            id,
            -32002,
            format!(
                "No handler or HTTP router registered for MCP resource '{}'",
                resource.uri
            ),
        )
    }

    fn handle_tool_call(&self, id: Option<Value>, params: &Value) -> JsonRpcResponse {
        let Some(name) = params.get("name").and_then(|v| v.as_str()) else {
            return JsonRpcResponse::err(id, -32602, "Missing required parameter 'name'");
        };
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));

        let Some(tool) = self.tools.iter().find(|t| t.name == name) else {
            return JsonRpcResponse::err(id, -32602, format!("Unknown MCP tool: {}", name));
        };

        if let Some(handler) = self.tool_handlers.get(name) {
            return match handler(arguments) {
                Ok(val) => JsonRpcResponse::ok(
                    id,
                    json!({
                        "content": [{
                            "type": "text",
                            "text": serde_json::to_string_pretty(&val).unwrap_or_default()
                        }],
                        "isError": false
                    }),
                ),
                Err(err) => JsonRpcResponse::ok(
                    id,
                    json!({
                        "content": [{ "type": "text", "text": err }],
                        "isError": true
                    }),
                ),
            };
        }

        JsonRpcResponse::err(
            id,
            -32601,
            format!(
                "No handler or HTTP router registered for MCP tool '{}'",
                tool.name
            ),
        )
    }

    async fn authenticate(&self, headers: &HeaderMap) -> Result<Option<AgentPrincipal>, JsonRpcError> {
        if !self.require_auth && self.key_store.is_none() {
            return Ok(None);
        }
        let Some(store) = &self.key_store else {
            return Err(JsonRpcError {
                code: -32001,
                message: "Unauthorized: AgentKeyStore is not configured on MCP server (run `ferrik generate agent_auth` or set `mcp_allow_anonymous = true` in config/app.toml)".to_string(),
            });
        };
        let Some(raw_credential) = extract_raw_api_key(headers) else {
            return Err(JsonRpcError {
                code: -32001,
                message: "Unauthorized: valid Agent API key or access token required".to_string(),
            });
        };
        match resolve_agent_credential(&raw_credential, store.as_ref(), &self.secret_key).await {
            Ok(Some(principal)) => Ok(Some(principal)),
            Ok(None) => Err(JsonRpcError {
                code: -32001,
                message: "Unauthorized: invalid, expired, or revoked Agent credentials".to_string(),
            }),
            Err(err) => Err(JsonRpcError {
                code: -32001,
                message: format!("Unauthorized: {}", err.public_message()),
            }),
        }
    }

    /// Handles a JSON-RPC 2.0 MCP request asynchronously, enforcing auth/scopes when configured
    /// and optionally proxying `tools/call` and `resources/read` to `app_router`.
    pub async fn handle_http_request(
        &self,
        req: JsonRpcRequest,
        headers: &HeaderMap,
        app_router: Option<Router>,
    ) -> JsonRpcResponse {
        let principal = match self.authenticate(headers).await {
            Ok(p) => p,
            Err(err) => return JsonRpcResponse::err(req.id, err.code, err.message),
        };

        match req.method.as_str() {
            "tools/call" => {
                let Some(name) = req.params.get("name").and_then(|v| v.as_str()) else {
                    return JsonRpcResponse::err(req.id, -32602, "Missing required parameter 'name'");
                };
                let Some(tool) = self.tools.iter().find(|t| t.name == name) else {
                    return JsonRpcResponse::err(
                        req.id,
                        -32602,
                        format!("Unknown MCP tool: {}", name),
                    );
                };
                if let Some(agent) = &principal {
                    let resource_scope = route_resource_scope(&tool.route_path, "write");
                    let allowed = agent.has_scope(&tool.name)
                        || resource_scope
                            .as_deref()
                            .is_some_and(|s| agent.has_scope(s));
                    if !allowed {
                        return JsonRpcResponse::err(
                            req.id,
                            -32001,
                            format!(
                                "Forbidden: agent '{}' lacks scope for tool '{}'",
                                agent.name, tool.name
                            ),
                        );
                    }
                }
                if self.tool_handlers.contains_key(name) {
                    return self.handle_tool_call(req.id, &req.params);
                }
                let Some(router) = app_router else {
                    return self.handle_tool_call(req.id, &req.params);
                };
                let arguments = req
                    .params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                proxy_tool_call(req.id, tool, arguments, headers, router).await
            }
            "resources/read" => {
                let Some(uri) = req.params.get("uri").and_then(|v| v.as_str()) else {
                    return JsonRpcResponse::err(req.id, -32602, "Missing required parameter 'uri'");
                };
                let Some(resource) = self.resources.iter().find(|r| r.uri == uri) else {
                    return JsonRpcResponse::err(
                        req.id,
                        -32002,
                        format!("Resource not found: {}", uri),
                    );
                };
                if let Some(agent) = &principal {
                    let resource_scope = route_resource_scope(&resource.route_path, "read");
                    let allowed = agent.has_scope(&resource.name)
                        || resource_scope
                            .as_deref()
                            .is_some_and(|s| agent.has_scope(s));
                    if !allowed {
                        return JsonRpcResponse::err(
                            req.id,
                            -32001,
                            format!(
                                "Forbidden: agent '{}' lacks scope for resource '{}'",
                                agent.name, resource.uri
                            ),
                        );
                    }
                }
                if self.resource_handlers.contains_key(uri) {
                    return self.handle_resource_read(req.id, &req.params);
                }
                let Some(router) = app_router else {
                    return self.handle_resource_read(req.id, &req.params);
                };
                proxy_resource_read(req.id, resource, headers, router).await
            }
            _ => self.handle_request(req),
        }
    }

    /// Processes a single JSON-RPC line and returns the serialized JSON response line.
    pub fn handle_json_line(&self, line: &str) -> Option<String> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        let resp = match serde_json::from_str::<JsonRpcRequest>(trimmed) {
            Ok(req) => {
                // Notifications have no `id` and expect no reply per JSON-RPC 2.0
                if req.id.is_none() && req.method.starts_with("notifications/") {
                    return None;
                }
                self.handle_request(req)
            }
            Err(err) => JsonRpcResponse::err(None, -32700, format!("Parse error: {}", err)),
        };
        serde_json::to_string(&resp).ok()
    }

    /// Serves JSON-RPC 2.0 MCP requests over any buffered reader/writer (e.g. `stdin`/`stdout`).
    pub fn serve_io<R: BufRead, W: Write>(&self, reader: R, mut writer: W) -> std::io::Result<()> {
        for line in reader.lines() {
            let line = line?;
            if let Some(out) = self.handle_json_line(&line) {
                writeln!(writer, "{}", out)?;
                writer.flush()?;
            }
        }
        Ok(())
    }
}

fn route_resource_scope(route_path: &str, action: &str) -> Option<String> {
    let trimmed = route_path.trim_start_matches('/');
    let seg = trimmed.split('/').next()?;
    let seg = seg
        .strip_suffix(".ai")
        .or_else(|| seg.strip_suffix(".json"))
        .or_else(|| seg.strip_suffix(".html"))
        .unwrap_or(seg);
    if seg.is_empty() || seg == "ai" {
        return None;
    }
    Some(format!("{}:{}", seg, action))
}

fn extract_path_param_names(route_path: &str) -> Vec<String> {
    let mut params = Vec::new();
    let mut rest = route_path;
    while let Some(open) = rest.find('{') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            break;
        };
        let name = &after_open[..close];
        if !name.is_empty() && !params.iter().any(|p| p == name) {
            params.push(name.to_string());
        }
        rest = &after_open[close + 1..];
    }
    params
}

fn enrich_tool_schema_with_path_params(base_schema: Option<Value>, route_path: &str) -> Value {
    let path_params = extract_path_param_names(route_path);
    let mut schema = base_schema.unwrap_or_else(|| {
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
    });

    if path_params.is_empty() {
        return schema;
    }

    if let Some(obj) = schema.as_object_mut() {
        let props = obj
            .entry("properties")
            .or_insert_with(|| json!({}));
        if let Some(props_map) = props.as_object_mut() {
            for param in &path_params {
                props_map.entry(param.clone()).or_insert_with(|| {
                    json!({
                        "type": ["integer", "string"],
                        "description": format!("Path parameter '{}'", param)
                    })
                });
            }
        }

        let required = obj
            .entry("required")
            .or_insert_with(|| json!([]));
        if let Some(req_arr) = required.as_array_mut() {
            for param in &path_params {
                if !req_arr.iter().any(|v| v.as_str() == Some(param.as_str())) {
                    req_arr.push(Value::String(param.clone()));
                }
            }
        }
    }

    schema
}

fn sanitize_and_encode_path_segment(param_name: &str, raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err(format!(
            "Invalid path parameter '{}': value cannot be empty",
            param_name
        ));
    }
    if raw == "." || raw == ".." || raw.contains("..") {
        return Err(format!(
            "Invalid path parameter '{}': relative path traversal is not allowed",
            param_name
        ));
    }
    if raw
        .chars()
        .any(|c| matches!(c, '/' | '\\' | '?' | '#' | '%') || c.is_whitespace() || c.is_ascii_control())
    {
        return Err(format!(
            "Invalid path parameter '{}': contains forbidden URI delimiter or control characters",
            param_name
        ));
    }

    let mut encoded = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(b));
        } else {
            encoded.push_str(&format!("%{:02X}", b));
        }
    }
    Ok(encoded)
}

fn substitute_path_params(route_path: &str, arguments: &mut Value) -> Result<String, String> {
    let mut resolved = route_path.to_string();
    let mut start = 0;
    while let Some(open) = resolved[start..].find('{') {
        let abs_open = start + open;
        let Some(close) = resolved[abs_open..].find('}') else {
            break;
        };
        let abs_close = abs_open + close;
        let param_name = resolved[abs_open + 1..abs_close].to_string();
        let val = arguments
            .as_object_mut()
            .and_then(|map| map.remove(&param_name))
            .ok_or_else(|| format!("Missing required path parameter '{}'", param_name))?;
        let raw_str = match val {
            Value::String(s) => s,
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Null => {
                return Err(format!(
                    "Invalid path parameter '{}': value cannot be null",
                    param_name
                ))
            }
            _ => {
                return Err(format!(
                    "Invalid path parameter '{}': must be a scalar string or integer",
                    param_name
                ))
            }
        };
        let safe_seg = sanitize_and_encode_path_segment(&param_name, &raw_str)?;
        resolved.replace_range(abs_open..=abs_close, &safe_seg);
        start = abs_open + safe_seg.len();
    }
    Ok(resolved)
}

fn parse_origin_authority(origin: &str) -> Option<(&str, &str)> {
    let rest = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))?;
    let authority = rest.split('/').next()?;
    if authority.is_empty() {
        return None;
    }
    let host_only = if let Some(bracketed) = authority.strip_prefix('[') {
        let end = bracketed.find(']')?;
        &authority[..=end + 1]
    } else {
        authority.split(':').next().unwrap_or(authority)
    };
    Some((authority, host_only))
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "[::1]"
}

/// Validates `Origin` and `Sec-Fetch-Site` headers on HTTP `/mcp` requests to prevent
/// cross-origin browser CSRF and localhost DNS rebinding attacks.
pub fn validate_mcp_origin(headers: &HeaderMap, allowed_origins: &[String]) -> Result<(), String> {
    if let Some(origin_val) = headers.get(header::ORIGIN) {
        let origin = origin_val
            .to_str()
            .map_err(|_| "Forbidden: malformed Origin header".to_string())?
            .trim()
            .trim_end_matches('/');

        if allowed_origins
            .iter()
            .any(|allowed| allowed.trim_end_matches('/').eq_ignore_ascii_case(origin))
        {
            return Ok(());
        }

        let Some((origin_authority, origin_host)) = parse_origin_authority(origin) else {
            return Err(format!("Forbidden: untrusted Origin '{}'", origin));
        };

        if !is_loopback_host(origin_host) {
            return Err(format!(
                "Forbidden: Origin '{}' is not in mcp_allowed_origins",
                origin
            ));
        }

        if let Some(host_val) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
            if !host_val.trim().eq_ignore_ascii_case(origin_authority) {
                return Err(format!(
                    "Forbidden: Origin '{}' does not match Host '{}'",
                    origin,
                    host_val.trim()
                ));
            }
        }
        return Ok(());
    }

    if let Some(fetch_site) = headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
    {
        if fetch_site.trim().eq_ignore_ascii_case("cross-site") {
            return Err("Forbidden: cross-site browser request to /mcp rejected".to_string());
        }
    }

    Ok(())
}

async fn proxy_tool_call(
    id: Option<Value>,
    tool: &McpTool,
    mut arguments: Value,
    incoming_headers: &HeaderMap,
    router: Router,
) -> JsonRpcResponse {
    let path = match substitute_path_params(&tool.route_path, &mut arguments) {
        Ok(p) => p,
        Err(err) => return JsonRpcResponse::err(id, -32602, err),
    };
    let method = match Method::from_bytes(tool.method.as_bytes()) {
        Ok(m) => m,
        Err(_) => {
            return JsonRpcResponse::err(
                id,
                -32603,
                format!("Invalid HTTP method '{}'", tool.method),
            )
        }
    };

    let mut builder = Request::builder()
        .method(method.clone())
        .uri(&path)
        .header(header::ACCEPT, "application/json");
    if let Some(auth) = incoming_headers.get(header::AUTHORIZATION) {
        builder = builder.header(header::AUTHORIZATION, auth);
    }
    if let Some(key) = incoming_headers.get("x-agent-key") {
        builder = builder.header("x-agent-key", key);
    }

    let body = if matches!(method, Method::POST | Method::PUT | Method::PATCH) {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        let bytes = serde_json::to_vec(&arguments).unwrap_or_default();
        Body::from(bytes)
    } else {
        Body::empty()
    };

    let req = match builder.body(body) {
        Ok(r) => r,
        Err(err) => {
            return JsonRpcResponse::err(id, -32603, format!("Failed to build request: {}", err))
        }
    };

    let resp = match router.oneshot(req).await {
        Ok(r) => r,
        Err(err) => {
            return JsonRpcResponse::err(id, -32603, format!("Failed to dispatch tool: {}", err))
        }
    };
    let status = resp.status();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .map(|c| c.to_bytes())
        .unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes).to_string();

    JsonRpcResponse::ok(
        id,
        json!({
            "content": [{
                "type": "text",
                "text": text
            }],
            "isError": !status.is_success()
        }),
    )
}

async fn proxy_resource_read(
    id: Option<Value>,
    resource: &McpResource,
    incoming_headers: &HeaderMap,
    router: Router,
) -> JsonRpcResponse {
    let mut builder = Request::builder()
        .method(Method::GET)
        .uri(&resource.route_path)
        .header(header::ACCEPT, &resource.mime_type);
    if let Some(auth) = incoming_headers.get(header::AUTHORIZATION) {
        builder = builder.header(header::AUTHORIZATION, auth);
    }
    if let Some(key) = incoming_headers.get("x-agent-key") {
        builder = builder.header("x-agent-key", key);
    }
    let req = match builder.body(Body::empty()) {
        Ok(r) => r,
        Err(err) => {
            return JsonRpcResponse::err(id, -32603, format!("Failed to build request: {}", err))
        }
    };
    let resp = match router.oneshot(req).await {
        Ok(r) => r,
        Err(err) => {
            return JsonRpcResponse::err(id, -32603, format!("Failed to read resource: {}", err))
        }
    };
    let status = resp.status();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .map(|c| c.to_bytes())
        .unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes).to_string();
    if !status.is_success() {
        return JsonRpcResponse::err(
            id,
            -32002,
            format!("Resource request failed with HTTP {}: {}", status.as_u16(), text),
        );
    }
    JsonRpcResponse::ok(
        id,
        json!({
            "contents": [{
                "uri": resource.uri,
                "mimeType": resource.mime_type,
                "text": text
            }]
        }),
    )
}

/// Mounts the `/mcp` HTTP/SSE endpoint on an Axum [`Router`] with live route proxying.
///
/// Tool calls and resource reads without custom handlers are proxied directly to `app_router`.
pub fn mount_mcp(app_router: Router, server: McpServer) -> Router {
    let post_server = server.clone();
    let sse_server = server;
    let proxy_router = app_router.clone();

    let mcp = Router::new().route(
        "/mcp",
        get(move |headers: HeaderMap| {
            let srv = sse_server.clone();
            async move {
                if let Err(msg) = validate_mcp_origin(&headers, &srv.allowed_origins) {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(JsonRpcResponse::err(None, -32001, msg)),
                    )
                        .into_response();
                }
                if let Err(err) = srv.authenticate(&headers).await {
                    return (
                        StatusCode::UNAUTHORIZED,
                        Json(JsonRpcResponse::err(None, err.code, err.message)),
                    )
                        .into_response();
                }
                let info = json!({
                    "endpoint": "/mcp",
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "server": srv.server_name,
                    "version": srv.server_version
                });
                let body = format!("event: endpoint\ndata: {}\n\n", info);
                (
                    [(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")],
                    body,
                )
                    .into_response()
            }
        })
        .post(move |headers: HeaderMap, Json(req): Json<JsonRpcRequest>| {
            let srv = post_server.clone();
            let router = proxy_router.clone();
            async move {
                if let Err(msg) = validate_mcp_origin(&headers, &srv.allowed_origins) {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(JsonRpcResponse::err(req.id, -32001, msg)),
                    )
                        .into_response();
                }
                Json(srv.handle_http_request(req, &headers, Some(router)).await).into_response()
            }
        }),
    );

    app_router.merge(mcp)
}

/// Mounts the `/mcp` HTTP/SSE endpoint on an Axum [`Router`] (standalone, without live route proxying).
///
/// - `POST /mcp`: Streamable HTTP JSON-RPC 2.0 endpoint
/// - `GET /mcp`: SSE endpoint advertising the MCP server info and endpoint
pub fn mcp_router<S>(server: McpServer) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let post_server = server.clone();
    let sse_server = server;

    Router::new().route(
        "/mcp",
        get(move |headers: HeaderMap| {
            let srv = sse_server.clone();
            async move {
                if let Err(msg) = validate_mcp_origin(&headers, &srv.allowed_origins) {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(JsonRpcResponse::err(None, -32001, msg)),
                    )
                        .into_response();
                }
                if let Err(err) = srv.authenticate(&headers).await {
                    return (
                        StatusCode::UNAUTHORIZED,
                        Json(JsonRpcResponse::err(None, err.code, err.message)),
                    )
                        .into_response();
                }
                let info = json!({
                    "endpoint": "/mcp",
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "server": srv.server_name,
                    "version": srv.server_version
                });
                let body = format!("event: endpoint\ndata: {}\n\n", info);
                (
                    [(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")],
                    body,
                )
                    .into_response()
            }
        })
        .post(move |headers: HeaderMap, Json(req): Json<JsonRpcRequest>| {
            let srv = post_server.clone();
            async move {
                if let Err(msg) = validate_mcp_origin(&headers, &srv.allowed_origins) {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(JsonRpcResponse::err(req.id, -32001, msg)),
                    )
                        .into_response();
                }
                Json(srv.handle_http_request(req, &headers, None).await).into_response()
            }
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::AgentEndpoint;
    use crate::response::ActionAffordance;
    use crate::testing::TestApp;
    use schemars::JsonSchema;
    use std::io::Cursor;

    #[derive(Serialize, JsonSchema)]
    struct CreatePostInput {
        title: String,
    }

    fn sample_server() -> McpServer {
        let manifest = AgentManifest::new("blog_app", "0.1.0")
            .with_endpoint(AgentEndpoint::new(
                "posts",
                "GET",
                "/posts.ai",
                "List all posts",
            ))
            .with_action(ActionAffordance::with_schema::<CreatePostInput>(
                "posts_create",
                "POST",
                "/posts",
                "Create a new post",
            ));
        McpServer::from_manifest(&manifest)
            .with_resource_handler("ferrik://posts", |_| Ok("# Posts\n\n- Hello".to_string()))
            .with_tool_handler("posts_create", |args| {
                Ok(json!({ "id": 1, "title": args["title"] }))
            })
    }

    #[test]
    fn handles_stdio_json_rpc_lifecycle() {
        let server = sample_server();
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"resources/list\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"resources/read\",\"params\":{\"uri\":\"ferrik://posts\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/list\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"tools/call\",\"params\":{\"name\":\"posts_create\",\"arguments\":{\"title\":\"AI\"}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"unknown/method\",\"params\":{}}\n",
            "not-json\n"
        );
        let mut output = Vec::new();
        server.serve_io(Cursor::new(input), &mut output).unwrap();
        let lines: Vec<String> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        assert_eq!(lines.len(), 7);

        let init: Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(init["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);

        let resources: Value = serde_json::from_str(&lines[1]).unwrap();
        assert!(resources["result"]["resources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["uri"] == "ferrik://posts"));

        let read: Value = serde_json::from_str(&lines[2]).unwrap();
        assert!(read["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("# Posts"));

        let tools: Value = serde_json::from_str(&lines[3]).unwrap();
        assert_eq!(tools["result"]["tools"][0]["name"], "posts_create");

        let call: Value = serde_json::from_str(&lines[4]).unwrap();
        assert_eq!(call["result"]["isError"], false);
        assert!(call["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("AI"));

        let unknown: Value = serde_json::from_str(&lines[5]).unwrap();
        assert_eq!(unknown["error"]["code"], -32601);

        let parse_err: Value = serde_json::from_str(&lines[6]).unwrap();
        assert_eq!(parse_err["error"]["code"], -32700);
    }

    #[tokio::test]
    async fn mounts_http_and_sse_mcp_endpoint() {
        // Default server requires auth and rejects anonymous HTTP /mcp calls
        let default_server = sample_server();
        let locked_app =
            TestApp::spawn_with(move |_db| async move { mcp_router(default_server) }).await;
        locked_app
            .get_html("/mcp")
            .await
            .assert_status(StatusCode::UNAUTHORIZED);
        let denied: Value = locked_app
            .as_agent(&["posts:write"])
            .call_mcp_tool("posts_create", json!({ "title": "Denied" }))
            .await
            .assert_ok()
            .json();
        assert_eq!(denied["error"]["code"], -32001);

        // Explicit anonymous opt-in allows local unauthenticated calls
        let server = sample_server().with_auth_required(false);
        let app = TestApp::spawn_with(move |_db| async move { mcp_router(server) }).await;

        app.get_html("/mcp")
            .await
            .assert_ok()
            .assert_header_contains("content-type", "text/event-stream")
            .assert_contains("event: endpoint");

        let resp: Value = app
            .as_agent(&["posts:write"])
            .call_mcp_tool("posts_create", json!({ "title": "Remote MCP" }))
            .await
            .assert_ok()
            .json();
        assert_eq!(resp["result"]["isError"], false);
        assert!(resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Remote MCP"));
    }

    #[test]
    fn enriches_path_params_in_tool_schemas_and_blocks_traversal() {
        let manifest = AgentManifest::new("sec_app", "0.1.0")
            .with_action(ActionAffordance::with_schema::<CreatePostInput>(
                "update_post",
                "PUT",
                "/posts/{id}",
                "Update post",
            ))
            .with_action(ActionAffordance::new(
                "delete_post",
                "DELETE",
                "/posts/{id}",
                "Delete post",
            ));
        let server = McpServer::from_manifest(&manifest);

        for tool_name in ["update_post", "delete_post"] {
            let tool = server.tools.iter().find(|t| t.name == tool_name).unwrap();
            assert!(tool.input_schema["properties"].get("id").is_some());
            assert!(tool.input_schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "id"));
        }

        // Valid path substitution removes `id` from body arguments
        let mut ok_args = json!({ "id": 42, "title": "Clean" });
        assert_eq!(
            substitute_path_params("/posts/{id}", &mut ok_args).unwrap(),
            "/posts/42"
        );
        assert!(ok_args.get("id").is_none());

        // Traversal, delimiters, control chars, empty, and null values must be rejected
        for bad in [
            json!({ "id": "../admin/1" }),
            json!({ "id": ".." }),
            json!({ "id": "." }),
            json!({ "id": "1/2" }),
            json!({ "id": "1\\2" }),
            json!({ "id": "1?admin=true" }),
            json!({ "id": "1#frag" }),
            json!({ "id": "1%2f2" }),
            json!({ "id": "1 2" }),
            json!({ "id": "" }),
            json!({ "id": null }),
            json!({ "id": ["array"] }),
        ] {
            let mut candidate = bad;
            assert!(
                substitute_path_params("/posts/{id}", &mut candidate).is_err(),
                "Expected traversal/delimiter rejection for {:?}",
                candidate
            );
        }
    }

    #[test]
    fn validates_mcp_origin_against_cross_origin_and_dns_rebinding() {
        let allowed = vec!["https://studio.ferrik.dev".to_string()];

        // Non-browser CLI client (no Origin, no Sec-Fetch-Site) -> allowed
        let empty = HeaderMap::new();
        assert!(validate_mcp_origin(&empty, &allowed).is_ok());

        // Loopback Origin matching Host -> allowed
        let mut local = HeaderMap::new();
        local.insert(header::ORIGIN, "http://127.0.0.1:3000".parse().unwrap());
        local.insert(header::HOST, "127.0.0.1:3000".parse().unwrap());
        assert!(validate_mcp_origin(&local, &allowed).is_ok());

        // Configured allowed origin -> allowed
        let mut whitelisted = HeaderMap::new();
        whitelisted.insert(header::ORIGIN, "https://studio.ferrik.dev".parse().unwrap());
        assert!(validate_mcp_origin(&whitelisted, &allowed).is_ok());

        // Cross-origin attacker -> rejected
        let mut attacker = HeaderMap::new();
        attacker.insert(header::ORIGIN, "https://evil.example".parse().unwrap());
        attacker.insert(header::HOST, "127.0.0.1:3000".parse().unwrap());
        assert!(validate_mcp_origin(&attacker, &allowed).is_err());

        // DNS rebinding (Origin == Host, but non-loopback and not in allowed_origins) -> rejected
        let mut rebind = HeaderMap::new();
        rebind.insert(header::ORIGIN, "http://rebind.evil.com:3000".parse().unwrap());
        rebind.insert(header::HOST, "rebind.evil.com:3000".parse().unwrap());
        assert!(validate_mcp_origin(&rebind, &allowed).is_err());

        // Sandboxed iframe `Origin: null` -> rejected
        let mut null_origin = HeaderMap::new();
        null_origin.insert(header::ORIGIN, "null".parse().unwrap());
        assert!(validate_mcp_origin(&null_origin, &allowed).is_err());

        // Cross-site Fetch Metadata without allowed Origin -> rejected
        let mut cross_site = HeaderMap::new();
        cross_site.insert("sec-fetch-site", "cross-site".parse().unwrap());
        assert!(validate_mcp_origin(&cross_site, &allowed).is_err());
    }
}
