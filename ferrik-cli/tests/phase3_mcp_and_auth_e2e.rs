//! Gate 3 end-to-end tests: `ferrik generate agent_auth`, `ferrik agent:create-key` / `revoke-key`,
//! native MCP server (`stdio` + `/mcp`), and auto-generated `tests/agent_auth_test.rs`.

use ferrik_cli::cli::{
    AgentAuthGenArgs, AgentCreateKeyArgs, AgentRevokeKeyArgs, Cli, Commands, DatabaseDriver,
    DbArgs, DbCommand, GenerateArgs, GenerateCommand, ModelGenArgs, NewArgs, ProjectPathArgs,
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
            path: Some(dir.path().to_path_buf()),
        }),
    })
    .expect("ferrik new failed");

    let app_dir = dir.path().join("secure_app");

    // 2. Scaffold a resource so MCP exposes resources & tools
    ferrik_cli::execute(Cli {
        json: false,
        command: Commands::Generate(GenerateArgs {
            kind: GenerateCommand::Scaffold(ModelGenArgs {
                name: "Post".to_string(),
                fields: vec!["title:string".into(), "body:text".into()],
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

    let shared_target = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../target/e2e-generated");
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

    // 5. Create and revoke an Agent API key via CLI
    ferrik_cli::execute(Cli {
        json: true,
        command: Commands::AgentCreateKey(AgentCreateKeyArgs {
            name: "ci-bot".to_string(),
            scopes: "agent:read,posts:write".to_string(),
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
    assert!(tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "create_post"));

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
