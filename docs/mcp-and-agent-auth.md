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
- `POST /mcp`: Streamable HTTP JSON-RPC 2.0 endpoint accepting MCP requests.

## Agent-Native Authentication (`ferrik generate agent_auth`)

Scaffold scoped Agent API Key authentication in one command:

```bash
ferrik generate agent_auth
ferrik db migrate
```

This generates:
- `src/models/agent_key.rs` & migration for the `agent_keys` table (`id`, `name`, `key_hash`, `scopes`, `last_used_at`, `revoked_at`)
- `src/auth.rs`: SeaORM-backed `AgentKeyStore` and `HasAgentKeyStore for AppState`
- `src/controllers/agent_auth_controller.rs`:
  - `POST /ai/auth/token`: Optional OAuth2 Client Credentials handshake
  - `GET /ai/auth/me`: Scope-protected endpoint (`agent:read`)
- `tests/agent_auth_test.rs`: Automated tests verifying `200`, `401`, and `403` enforcement

### Managing Agent API Keys

Keys use the `ferrik_ak_` prefix and are stored hashed (SHA-256) in `agent_keys`:

```bash
# Create a scoped Agent API key (raw key is shown once)
ferrik agent:create-key --name ci-agent --scopes "agent:read,posts:write" --json

# Revoke an active key by ID
ferrik agent:revoke-key 1 --json
```

Agents authenticate using either header:
- `Authorization: Bearer ferrik_ak_...`
- `X-Agent-Key: ferrik_ak_...`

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
