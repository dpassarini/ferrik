# Testing Framework & Coverage

Ferrik ships with an integrated testing harness (`ferrik::testing`) designed for fast, isolated full-stack testing across HTML, JSON, `.ai` Markdown, and MCP.

## `TestApp`

`TestApp::spawn_with` creates an isolated in-memory SQLite database per test, runs your migrations, and wraps your Axum router without binding a TCP port:

```rust
use ferrik::axum::http::StatusCode;
use ferrik::config::AppConfig;
use ferrik::testing::TestApp;
use migration::{Migrator, MigratorTrait};
use serde_json::Value;

async fn spawn_app() -> TestApp {
    TestApp::spawn_with(|db| async move {
        Migrator::up(&db, None).await.expect("migrations failed");
        my_app::build_router(db, AppConfig::default())
    })
    .await
}
```

## Fluent Triple-Interface Assertions

```rust
#[tokio::test]
async fn example_triple_interface_test() {
    let app = spawn_app().await;

    // HTML + AI Discovery Link header
    app.get_html("/posts")
        .await
        .assert_ok()
        .assert_header_contains("link", "/.well-known/ferrik-agent.json");

    // JSON API
    let created: Value = app
        .post_json("/posts.json", &serde_json::json!({ "title": "Hello", "body": "World" }))
        .await
        .assert_status(StatusCode::CREATED)
        .json();
    assert!(created["id"].as_i64().is_some());

    // HTML Form (PRG 303 redirect)
    app.post_form("/posts", &[("title", "Form Post"), ("body", "Zero JS")])
        .await
        .assert_status(StatusCode::SEE_OTHER);

    // AI-Native Markdown + Affordance assertion
    app.get_ai("/posts.ai")
        .await
        .assert_ok()
        .assert_has_action("create_post");

    // Authenticated Human Session (signed `ferrik_session` + synchronized CSRF token)
    app.as_human("user_1")
        .post_form("/posts", &[("title", "Human Post"), ("body", "With CSRF")])
        .await
        .assert_status(StatusCode::SEE_OTHER);

    // Scoped AI Agent + MCP tool invocation
    app.as_agent(&["posts:write"])
        .with_api_key("ferrik_ak_...")
        .call_mcp_tool("create_post", serde_json::json!({ "title": "From MCP", "body": "Body" }))
        .await
        .assert_ok();
}
```

## Auto-Generated Test Conventions

Every Ferrik generator creates integration tests automatically (pass `--skip-tests` to opt out):

| Command | Generated Test File | What It Tests |
| :--- | :--- | :--- |
| `ferrik new` | `tests/home_test.rs` | `/`, `/index.json`, `/ai`, `/.well-known/ferrik-agent.json` |
| `ferrik generate model` | `tests/models/<name>_test.rs` | SeaORM insert/query & `InputDTO` validation |
| `ferrik generate controller` | `tests/controllers/<name>_test.rs` | HTML, JSON, and `.ai` responses for each action |
| `ferrik generate scaffold` | `tests/scaffolds/<name>_test.rs` | Full CRUD across HTML, JSON, `.ai`, and `422` validation |
| `ferrik generate agent_auth` | `tests/agent_auth_test.rs` | `200`, `401` (missing/revoked), `403` (scope), and `/ai/auth/token` |

## Running Tests & Coverage

```bash
# Run the test suite
ferrik test

# Machine-readable JSON output for AI agents
ferrik test --json

# Collect line & region coverage via cargo-llvm-cov
ferrik test --coverage
```
