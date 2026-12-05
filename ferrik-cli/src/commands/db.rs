//! Implementation of `ferrik db migrate` and `ferrik db rollback`.

use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::cli::{DbArgs, DbCommand};
use crate::commands::serve::validate_project_root;
use crate::generators::metadata;

#[derive(Debug, Serialize)]
struct DbOutput {
    status: &'static str,
    command: &'static str,
    steps: Option<u32>,
    output: String,
    schema_path: String,
}

fn resolve_root(project_dir: Option<PathBuf>) -> Result<PathBuf> {
    let root = match project_dir {
        Some(dir) => dir,
        None => std::env::current_dir().context("Failed to determine current directory")?,
    };
    validate_project_root(&root)?;
    Ok(root)
}

fn invoke_migrator(root: &Path, action: &str, steps: Option<u32>) -> Result<String> {
    let mut cmd = Command::new("cargo");
    cmd.args(["run", "-p", "migration", "--bin", "ferrik-migrate", "--", action])
        .current_dir(root);
    if let Some(n) = steps {
        cmd.arg(n.to_string());
    }
    let output = cmd
        .output()
        .context("Failed to invoke `cargo run -p migration --bin ferrik-migrate`")?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

    if !output.status.success() {
        bail!(
            "Migration command failed ({}):\n{}\n{}",
            output.status,
            stdout,
            stderr
        );
    }

    Ok(stdout)
}

pub fn run(args: DbArgs, json_output: bool) -> Result<()> {
    match args.action {
        DbCommand::Migrate(p) => {
            let root = resolve_root(p.project_dir)?;
            let out_text = invoke_migrator(&root, "up", None)?;
            // Ensure `.ferrik/schema.json` is valid and up to date.
            let schema = metadata::load_schema(&root)?;
            metadata::save_schema(&root, &schema)?;

            let payload = DbOutput {
                status: "ok",
                command: "db migrate",
                steps: None,
                output: out_text,
                schema_path: ".ferrik/schema.json".to_string(),
            };
            if json_output {
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else {
                println!("{}", payload.output);
                println!("Updated {}", payload.schema_path);
            }
            Ok(())
        }
        DbCommand::Rollback(r) => {
            let root = resolve_root(r.project_dir)?;
            let out_text = invoke_migrator(&root, "down", Some(r.steps))?;

            let payload = DbOutput {
                status: "ok",
                command: "db rollback",
                steps: Some(r.steps),
                output: out_text,
                schema_path: ".ferrik/schema.json".to_string(),
            };
            if json_output {
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else {
                println!("{}", payload.output);
            }
            Ok(())
        }
    }
}
