//! Implementation of `ferrik mcp serve` (local MCP server over `stdio`).

use anyhow::{Context, Result};
use ferrik_core::discovery::{AgentEndpoint, AgentManifest};
use ferrik_core::mcp::McpServer;
use ferrik_core::response::ActionAffordance;
use std::io;
use std::path::Path;

use crate::cli::{McpArgs, McpCommand};
use crate::commands::serve::validate_project_root;
use crate::generators::metadata::load_manifest;

/// Builds an [`McpServer`] from `.ferrik/manifest.json` in `root`.
pub fn build_mcp_server_from_project(root: &Path) -> Result<McpServer> {
    validate_project_root(root)?;
    let file_manifest = load_manifest(root)?;

    let mut manifest = AgentManifest::new(&file_manifest.app_name, &file_manifest.version);
    manifest.endpoints.clear();

    for route in &file_manifest.routes {
        if route.method.eq_ignore_ascii_case("GET") && route.formats.iter().any(|f| f == "ai") {
            let name = route
                .path
                .trim_start_matches('/')
                .replace(['/', ':'], "_")
                .trim_matches('_')
                .to_string();
            let resource_name = if name.is_empty() {
                "home".to_string()
            } else {
                name
            };
            let ai_path = if route.path == "/" || route.path == "/ai" {
                "/ai".to_string()
            } else {
                format!("{}.ai", route.path)
            };
            manifest.endpoints.push(AgentEndpoint::new(
                resource_name,
                "GET",
                ai_path,
                format!("AI Markdown resource for {}", route.controller),
            ));
        }
    }

    for tool in &file_manifest.mcp_tools {
        let mut affordance = ActionAffordance::new(
            &tool.name,
            &tool.method,
            &tool.path,
            &tool.description,
        );
        if let Some(schema) = &tool.input_schema {
            affordance.input_schema = Some(schema.clone());
        }
        manifest.actions.push(affordance);
    }

    Ok(McpServer::from_manifest(&manifest))
}

/// Runs `ferrik mcp serve` over `stdin`/`stdout`.
pub fn run(args: McpArgs) -> Result<()> {
    match args.action {
        McpCommand::Serve(p) => {
            let root = match p.project_dir {
                Some(dir) => dir,
                None => std::env::current_dir().context("Failed to determine current directory")?,
            };
            let server = build_mcp_server_from_project(&root)?;
            let stdin = io::stdin();
            let stdout = io::stdout();
            server.serve_io(stdin.lock(), stdout.lock())?;
            Ok(())
        }
    }
}
