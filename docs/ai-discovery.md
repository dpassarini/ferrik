# Global AI Discovery Protocol

Ferrik applications advertise their machine-readable capabilities automatically to both browsers and autonomous AI agents.

## 1. Agent Manifest (`GET /.well-known/ferrik-agent.json`)

Every Ferrik application serves a JSON manifest at `/.well-known/ferrik-agent.json` conforming to `"ferrik_protocol": "1.0"`:

```json
{
  "app_name": "hello_ferrik",
  "version": "0.1.0",
  "ferrik_protocol": "1.0",
  "ai_entrypoint": "/ai",
  "auth_schemes": ["none"],
  "endpoints": [
    {
      "name": "home",
      "path": "/ai",
      "method": "GET",
      "description": "Application overview and AI entry point"
    },
    {
      "name": "posts_index",
      "path": "/posts.ai",
      "method": "GET",
      "description": "List all posts"
    }
  ],
  "actions": [
    {
      "name": "create_post",
      "method": "POST",
      "path": "/posts",
      "description": "Create a new post",
      "input_schema": { "...": "schemars JSON Schema" }
    }
  ]
}
```

## 2. Passive HTTP & HTML Discovery Signals

### HTTP `Link` Header
Every HTML route rendered via `ActionResponse<T>` automatically emits an HTTP `Link` header advertising both the agent manifest and the `.ai` Markdown alternate for the current page:

```http
Link: </.well-known/ferrik-agent.json>; rel="agent-manifest", </posts.ai>; rel="alternate"; type="text/markdown"
```

### HTML `<head>` Tags
The base layout (`templates/layouts/application.html`) includes matching semantic discovery tags:

```html
<link rel="agent-manifest" href="/.well-known/ferrik-agent.json">
<link rel="alternate" type="text/markdown" href="/ai">
```

## 3. AI Entrypoint (`GET /ai`) and `.ai` Representation

Agents can request AI-Native Markdown via:
- Explicit URL suffix/prefix: `/posts.ai`, `/ai/posts`, or `/ai`
- HTTP header: `Accept: text/markdown` or `X-Agent-Mode: true`

Every `.ai` response renders three deterministic sections:

1. **YAML Frontmatter:** Canonical URL, page title, status, `data_trust: untrusted`, and optional pagination/flash metadata.
2. **Structured Data (`<!-- ferrik:data:start trust="untrusted" -->` ... `<!-- ferrik:data:end -->`):** Compact Markdown tables or lists representing the typed response payload `T` (typically 80–95% fewer tokens than HTML). All user/database scalar values are sanitized (newlines, control characters, pipes `|`, backticks `` ` ``, angle brackets `<`/`>`, and leading `#`/`---` markers are escaped) so untrusted database records cannot break out of tables, close the data boundary comment, or forge system action instructions (*Indirect Prompt Injection* defense).
3. **Available Actions (Affordances):** Explicit next actions (`create_post`, `update_post`, `delete_post`) with HTTP method, path, and `schemars`-generated JSON Schema for inputs.
