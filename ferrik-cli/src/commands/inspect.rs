//! Implementation of `ferrik inspect [--json]`.

use anyhow::{Context, Result};
use serde::Serialize;
use std::path::Path;

use crate::cli::ProjectPathArgs;
use crate::commands::serve::validate_project_root;
use crate::generators::metadata::{
    load_manifest, load_schema, FerrikManifest, FerrikSchema,
};

#[derive(Debug, Serialize)]
pub struct InspectReport {
    pub status: &'static str,
    pub command: &'static str,
    pub manifest: FerrikManifest,
    pub schema: FerrikSchema,
}

/// Builds an [`InspectReport`] from `.ferrik/manifest.json` and `.ferrik/schema.json`.
pub fn inspect_project(root: &Path) -> Result<InspectReport> {
    validate_project_root(root)?;
    let manifest = load_manifest(root)?;
    let schema = load_schema(root)?;
    Ok(InspectReport {
        status: "ok",
        command: "inspect",
        manifest,
        schema,
    })
}

pub fn run(args: ProjectPathArgs, json_output: bool) -> Result<()> {
    let root = match args.project_dir {
        Some(dir) => dir,
        None => std::env::current_dir().context("Failed to determine current directory")?,
    };
    let report = inspect_project(&root)?;

    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "Ferrik App: {} v{} (protocol {})",
            report.manifest.app_name,
            report.manifest.version,
            report.manifest.ferrik_protocol
        );
        println!("Database Driver: {}", report.schema.database_driver);
        println!("\nModels ({}):", report.manifest.models.len());
        for m in &report.manifest.models {
            println!("  - {} (table: {}) [{}]", m.name, m.table, m.fields.join(", "));
        }
        println!("\nRoutes ({}):", report.manifest.routes.len());
        for r in &report.manifest.routes {
            println!(
                "  - {:<6} {:<32} -> {} [{}]",
                r.method,
                r.path,
                r.controller,
                r.formats.join(",")
            );
        }
        println!("\nMCP Tools ({}):", report.manifest.mcp_tools.len());
        for t in &report.manifest.mcp_tools {
            println!("  - {} ({} {}): {}", t.name, t.method, t.path, t.description);
        }
    }

    Ok(())
}
