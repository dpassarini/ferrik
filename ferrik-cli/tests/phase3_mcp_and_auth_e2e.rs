//! Gate 3 end-to-end tests: `ferrik generate agent_auth`, `ferrik agent:create-key` / `revoke-key`,
//! native MCP server (`stdio` + `/mcp`), and auto-generated `tests/agent_auth_test.rs`.

use ferrik_cli::cli::{
    AgentAuthGenArgs, AgentCreateKeyArgs, AgentRevokeKeyArgs, Cli, Commands, DatabaseDriver,
    DbArgs, DbCommand, GenerateArgs, GenerateCommand, NewArgs, ProjectPathArgs, ScaffoldGenArgs,
    TestArgs,
};
use ferrik_cli::commands::mcp::build_mcp_server_from_project;
use serde_json::Value;
use std::io::Cursor;
use tempfile::tempdir;

#[test]
fn agent_auth_keys_and_mcp_server_end_to_end() {
    let dir = tempdir().unwrap();

    // 1. Create fresh Ferrik app
    ferrik_cli::execute(Cli {
        json: false,
        command: Commands::New(NewArgs {
            app_name: "secure_app".to_string(),
            db: DatabaseDriver::Sqlite,
            ferrik_path: None,
            css: ferrik_cli::cli::CssFramework::Tailwind,
            skip_tailwind: false,
            path: Some(dir.path().to_path_buf()),
        }),
    })
    .expect("ferrik new failed");

    let app_dir = dir.path().join("secure_app");

    // 2. Scaffold a resource so MCP exposes resources & tools
    ferrik_cli::execute(Cli {
        json: false,
        command: Commands::Generate(GenerateArgs {
            kind: GenerateCommand::Scaffold(ScaffoldGenArgs {
                name: "Post".to_string(),
                fields: vec!["title:string".into(), "body:text".into()],
                protected: false,
                skip_tests: false,
                force: false,
                project_dir: Some(app_dir.clone()),
            }),
        }),
    })
    .expect("scaffold failed");

    // 3. Generate agent_auth
    ferrik_cli::execute(Cli {
        json: true,
        command: Commands::Generate(GenerateArgs {
            kind: GenerateCommand::AgentAuth(AgentAuthGenArgs {
                skip_tests: false,
                force: false,
                project_dir: Some(app_dir.clone()),
            }),
        }),
    })
    .expect("generate agent_auth failed");

    // Re-running generate agent_auth without --force should be rejected
    assert!(ferrik_cli::execute(Cli {
        json: true,
        command: Commands::Generate(GenerateArgs {
            kind: GenerateCommand::AgentAuth(AgentAuthGenArgs {
                skip_tests: false,
                force: false,
                project_dir: Some(app_dir.clone()),
            }),
        }),
    })
    .is_err());

    let shared_target =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/e2e-generated");
    std::env::set_var("CARGO_TARGET_DIR", &shared_target);

    // 4. Apply migrations (creates posts + agent_keys tables)
    ferrik_cli::execute(Cli {
        json: true,
        command: Commands::Db(DbArgs {
            action: DbCommand::Migrate(ProjectPathArgs {
                project_dir: Some(app_dir.clone()),
            }),
        }),
    })
    .expect("db migrate failed");

    // 5. Create and revoke an Agent API key via CLI (including --expires-in-days validation)
    assert!(ferrik_cli::execute(Cli {
        json: true,
        command: Commands::AgentCreateKey(AgentCreateKeyArgs {
            name: "invalid-zero-ttl".to_string(),
            scopes: "agent:read".to_string(),
            expires_in_days: Some(0),
            project_dir: Some(app_dir.clone()),
        }),
    })
    .is_err());

    ferrik_cli::execute(Cli {
        json: true,
        command: Commands::AgentCreateKey(AgentCreateKeyArgs {
            name: "ci-bot".to_string(),
            scopes: "agent:read,posts:write".to_string(),
            expires_in_days: Some(30),
            project_dir: Some(app_dir.clone()),
        }),
    })
    .expect("agent:create-key failed");

    ferrik_cli::execute(Cli {
        json: true,
        command: Commands::AgentRevokeKey(AgentRevokeKeyArgs {
            id: 1,
            project_dir: Some(app_dir.clone()),
        }),
    })
    .expect("agent:revoke-key failed");

    // Revoking an already-revoked key should return an error
    assert!(ferrik_cli::execute(Cli {
        json: false,
        command: Commands::AgentRevokeKey(AgentRevokeKeyArgs {
            id: 1,
            project_dir: Some(app_dir.clone()),
        }),
    })
    .is_err());

    // 6. Verify MCP stdio server built from `.ferrik/manifest.json`
    let mcp = build_mcp_server_from_project(&app_dir).expect("mcp server build failed");
    let rpc_input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"resources/list\",\"params\":{}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}\n"
    );
    let mut rpc_out = Vec::new();
    mcp.serve_io(Cursor::new(rpc_input), &mut rpc_out).unwrap();
    let lines: Vec<String> = String::from_utf8(rpc_out)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(lines.len(), 2);

    let resources: Value = serde_json::from_str(&lines[0]).unwrap();
    assert!(resources["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["uri"] == "ferrik://posts"));

    let tools: Value = serde_json::from_str(&lines[1]).unwrap();
    let tool_arr = tools["result"]["tools"].as_array().unwrap();
    assert!(tool_arr.iter().any(|t| t["name"] == "create_post"));
    let delete_tool = tool_arr
        .iter()
        .find(|t| t["name"] == "delete_post")
        .unwrap();
    assert!(delete_tool["inputSchema"]["properties"].get("id").is_some());

    // 7. Add live HTTP MCP `tools/call` + scope + traversal + Origin test against scaffolded Post controller
    std::fs::write(
        app_dir.join("tests/mcp_scaffold_security_test.rs"),
        r#"use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use ferrik::config::AppConfig;
use ferrik::prelude::{agent_key_prefix, generate_agent_key};
use ferrik::testing::TestApp;
use migration::{Migrator, MigratorTrait};
use sea_orm::{ActiveModelTrait, Set};
use serde_json::{json, Value};

#[tokio::test]
async fn mcp_http_proxies_authenticated_crud_and_enforces_scopes_traversal_and_origin() {
    let app = TestApp::spawn_with(|db| async move {
        Migrator::up(&db, None).await.expect("migrations failed");
        secure_app::build_router(db, AppConfig::default())
    })
    .await;

    let (writer_key, writer_hash) = generate_agent_key();
    let (reader_key, reader_hash) = generate_agent_key();

    secure_app::models::agent_key::ActiveModel {
        name: Set("mcp-writer".into()),
        key_prefix: Set(agent_key_prefix(&writer_key)),
        key_hash: Set(writer_hash),
        scopes: Set("posts:read,posts:write".into()),
        ..Default::default()
    }
    .insert(app.db())
    .await
    .unwrap();

    secure_app::models::agent_key::ActiveModel {
        name: Set("mcp-reader".into()),
        key_prefix: Set(agent_key_prefix(&reader_key)),
        key_hash: Set(reader_hash),
        scopes: Set("posts:read".into()),
        ..Default::default()
    }
    .insert(app.db())
    .await
    .unwrap();

    // 1. Read-only agent cannot call `create_post` -> JSON-RPC -32001 Forbidden
    let forbidden: Value = app
        .as_agent(&["posts:read"])
        .with_api_key(&reader_key)
        .call_mcp_tool("create_post", json!({ "title": "Nope", "body": "Denied" }))
        .await
        .assert_ok()
        .json();
    assert_eq!(forbidden["error"]["code"], -32001);

    // 2. Writer agent creates a Post via live `/mcp` `tools/call`
    let created: Value = app
        .as_agent(&["posts:write"])
        .with_api_key(&writer_key)
        .call_mcp_tool(
            "create_post",
            json!({ "title": "MCP Created", "body": "Real controller write" }),
        )
        .await
        .assert_ok()
        .json();
    assert_eq!(created["result"]["isError"], false);

    let posts: Value = app.get_json("/posts.json").await.assert_ok().json();
    assert_eq!(posts.as_array().unwrap().len(), 1);
    let post_id = posts[0]["id"].as_i64().unwrap();
    assert_eq!(posts[0]["title"], "MCP Created");

    // 3. Writer agent updates Post via `update_post` (substituting `{id}` path param)
    let updated: Value = app
        .as_agent(&["posts:write"])
        .with_api_key(&writer_key)
        .call_mcp_tool(
            "update_post",
            json!({ "id": post_id, "title": "MCP Updated", "body": "Edited body" }),
        )
        .await
        .assert_ok()
        .json();
    assert_eq!(updated["result"]["isError"], false);

    let after_update: Value = app.get_json("/posts.json").await.assert_ok().json();
    assert_eq!(after_update[0]["title"], "MCP Updated");

    // 4. Path traversal attempt in `id` is blocked with -32602 Invalid params
    let traversal: Value = app
        .as_agent(&["posts:write"])
        .with_api_key(&writer_key)
        .call_mcp_tool("delete_post", json!({ "id": "../ai/auth/me" }))
        .await
        .assert_ok()
        .json();
    assert_eq!(traversal["error"]["code"], -32602);

    // 5. Untrusted browser Origin header is rejected with HTTP 403 Forbidden
    let cross_origin_req = Request::builder()
        .method(Method::POST)
        .uri("/mcp")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, "https://attacker.example")
        .header(header::AUTHORIZATION, format!("Bearer {}", writer_key))
        .body(Body::from(
            serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "id": 99,
                "method": "tools/list",
                "params": {}
            }))
            .unwrap(),
        ))
        .unwrap();
    app.request(cross_origin_req)
        .await
        .assert_status(StatusCode::FORBIDDEN);

    // 6. Writer agent deletes Post via `delete_post`
    let deleted: Value = app
        .as_agent(&["posts:write"])
        .with_api_key(&writer_key)
        .call_mcp_tool("delete_post", json!({ "id": post_id }))
        .await
        .assert_ok()
        .json();
    assert_eq!(deleted["result"]["isError"], false);

    let after_delete: Value = app.get_json("/posts.json").await.assert_ok().json();
    assert!(after_delete.as_array().unwrap().is_empty());
}
"#,
    )
    .unwrap();

    // 7. Run ferrik check & ferrik test inside the generated app (runs agent_auth_test.rs!)
    ferrik_cli::execute(Cli {
        json: true,
        command: Commands::Check(ProjectPathArgs {
            project_dir: Some(app_dir.clone()),
        }),
    })
    .expect("ferrik check failed");

    ferrik_cli::execute(Cli {
        json: true,
        command: Commands::Test(TestArgs {
            coverage: false,
            project_dir: Some(app_dir.clone()),
        }),
    })
    .expect("ferrik test failed");
}
