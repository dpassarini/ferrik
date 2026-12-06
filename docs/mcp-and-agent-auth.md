# Native MCP Server & Agent Authentication

Ferrik includes a built-in **Model Context Protocol (MCP)** server and first-class scoped **Agent API Key** authentication.

## Native MCP Server

Ferrik automatically maps your application's `.ai` `GET` endpoints to **MCP Resources** (`ferrik://<resource>`) and mutation controller actions (`create`, `update`, `destroy`) to **MCP Tools** (`<resource>_create`, `<resource>_update`, `<resource>_destroy`) with `schemars`-generated JSON Schemas.

### Local Transport (`stdio`)
Run the MCP server locally over standard input/output from inside any Ferrik project:

```bash
ferrik mcp serve
```

Supported JSON-RPC 2.0 methods:
- `initialize`
- `ping`
- `resources/list`
- `resources/read`
- `tools/list`
- `tools/call`

### Remote Transport (`/mcp` HTTP + SSE)
Every Ferrik application mounts `/mcp` automatically in `src/routes.rs`:
- `GET /mcp`: Server-Sent Events (`text/event-stream`) advertising server metadata and the MCP endpoint.
- `POST /mcp`: Streamable HTTP JSON-RPC 2.0 endpoint accepting MCP requests and proxying `resources/read` and `tools/call` directly into your application router.

#### Security Defaults on `/mcp`
- **Authenticated by Default (`mcp_allow_anonymous = false`):** HTTP `/mcp` requires a valid Agent API key (`ferrik_ak_...`) or short-lived OAuth2 access token (`ferrik_at_...`) out of the box. Run `ferrik generate agent_auth` and `ferrik db migrate` to enable database-backed key verification, or explicitly set `mcp_allow_anonymous = true` in `config/app.toml` for local anonymous experimentation.
- **`Origin` & DNS-Rebinding Protection:** Browser-initiated requests to `/mcp` must originate from a matching loopback host (`127.0.0.1`, `localhost`, `[::1]`) or an origin explicitly listed in `mcp_allowed_origins` in `config/app.toml`. Untrusted cross-origin or DNS-rebound browser requests are rejected with `403 Forbidden`.
- **Strict Path Parameter Validation:** Path parameters (such as `{id}` in `update_<resource>` and `delete_<resource>`) are automatically injected into MCP tool JSON Schemas and validated against relative path traversal (`..`, `/`, `?`, `#`, `%`) before route dispatch.

## Agent-Native Authentication (`ferrik generate agent_auth`)

Scaffold scoped Agent API Key authentication in one command:

```bash
ferrik generate agent_auth
ferrik db migrate
```

This generates:
- `src/models/agent_key.rs` & migration for the `agent_keys` table (`id`, `name`, `key_prefix`, `key_hash`, `scopes`, `expires_at`, `last_used_at`, `revoked_at`)
- `src/auth.rs`: SeaORM-backed `AgentKeyStore` (with debounced `last_used_at` updates and instant revocation checks) and `HasAgentKeyStore for AppState`
- `src/controllers/agent_auth_controller.rs`:
  - `POST /ai/auth/token`: OAuth2 Client Credentials handshake issuing short-lived HMAC-SHA256 signed access tokens (`ferrik_at_...`, signed with `FERRIK_SECRET_KEY`) with optional scope narrowing
  - `GET /ai/auth/me`: Scope-protected endpoint (`agent:read`)
- `tests/agent_auth_test.rs`: Automated tests verifying `200`, `401`, `403`, ephemeral OAuth2 tokens, and revocation enforcement

### Managing Agent API Keys

Keys use the `ferrik_ak_` prefix and are stored hashed (SHA-256) alongside a non-secret `key_prefix` in `agent_keys` (`key_hash` is omitted from serialization):

```bash
# Create a scoped Agent API key (optional --expires-in-days TTL; raw key is shown once)
ferrik agent:create-key --name ci-agent --scopes "agent:read,posts:write" --expires-in-days 90 --json

# Revoke an active key by ID (immediately invalidates both the key and any active ferrik_at_... tokens)
ferrik agent:revoke-key 1 --json
```

Agents authenticate using either header with a `ferrik_ak_...` key or an ephemeral `ferrik_at_...` access token:
- `Authorization: Bearer <ferrik_ak_... | ferrik_at_...>`
- `X-Agent-Key: <ferrik_ak_... | ferrik_at_...>`

### Unified `AuthActor` Extractor

Controllers extract the authenticated identity and enforce scopes with a single type:

```rust
use ferrik::prelude::*;

pub async fn protected_action(
    actor: AuthActor,
    Format(format): Format,
) -> Result<ActionResponse<AuthActor>, FormattedError> {
    actor
        .require_scope("posts:write")
        .map_err(|e| e.with_format(format))?;

    Ok(ActionResponse::new(format, actor)
        .with_title("Authorized")
        .with_canonical_url("/ai/auth/me"))
}
```
