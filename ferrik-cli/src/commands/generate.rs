//! Implementation of `ferrik generate model|controller|scaffold`.

use anyhow::{Context, Result};
use serde::Serialize;
use std::path::PathBuf;

use crate::cli::{GenerateArgs, GenerateCommand};
use crate::commands::serve::validate_project_root;
use crate::generators::{agent_auth, controller, fields::parse_fields, model, scaffold, storage};

#[derive(Debug, Serialize)]
struct GenerateOutput {
    status: &'static str,
    command: String,
    name: String,
    files_created: Vec<String>,
    files_modified: Vec<String>,
}

fn resolve_root(project_dir: Option<PathBuf>) -> Result<PathBuf> {
    let root = match project_dir {
        Some(dir) => dir,
        None => std::env::current_dir().context("Failed to determine current directory")?,
    };
    validate_project_root(&root)?;
    Ok(root)
}

pub fn run(args: GenerateArgs, json_output: bool) -> Result<()> {
    match args.kind {
        GenerateCommand::Model(m) => {
            let root = resolve_root(m.project_dir)?;
            let parsed_fields = parse_fields(&m.fields)?;
            let res = model::generate(&root, &m.name, &parsed_fields, m.skip_tests, m.force)?;
            emit_output(
                json_output,
                GenerateOutput {
                    status: "ok",
                    command: "generate model".to_string(),
                    name: res.model_name,
                    files_created: res.files_created,
                    files_modified: res.files_modified,
                },
            )
        }
        GenerateCommand::Controller(c) => {
            let root = resolve_root(c.project_dir)?;
            let res = controller::generate(
                &root,
                &c.name,
                &c.actions,
                c.protected,
                c.skip_tests,
                c.force,
            )?;
            emit_output(
                json_output,
                GenerateOutput {
                    status: "ok",
                    command: "generate controller".to_string(),
                    name: res.name,
                    files_created: res.files_created,
                    files_modified: res.files_modified,
                },
            )
        }
        GenerateCommand::Scaffold(s) => {
            let root = resolve_root(s.project_dir)?;
            let parsed_fields = parse_fields(&s.fields)?;
            let res = scaffold::generate(
                &root,
                &s.name,
                &parsed_fields,
                s.protected,
                s.skip_tests,
                s.force,
            )?;
            emit_output(
                json_output,
                GenerateOutput {
                    status: "ok",
                    command: "generate scaffold".to_string(),
                    name: res.model_name,
                    files_created: res.files_created,
                    files_modified: res.files_modified,
                },
            )
        }
        GenerateCommand::AgentAuth(a) => {
            let root = resolve_root(a.project_dir)?;
            let res = agent_auth::generate(&root, a.skip_tests, a.force)?;
            emit_output(
                json_output,
                GenerateOutput {
                    status: "ok",
                    command: "generate agent_auth".to_string(),
                    name: "agent_auth".to_string(),
                    files_created: res.files_created,
                    files_modified: res.files_modified,
                },
            )
        }
        GenerateCommand::Storage(st) => {
            let root = resolve_root(st.project_dir)?;
            let res = storage::generate(&root, st.skip_tests, st.force)?;
            emit_output(
                json_output,
                GenerateOutput {
                    status: "ok",
                    command: "generate storage".to_string(),
                    name: "storage".to_string(),
                    files_created: res.files_created,
                    files_modified: res.files_modified,
                },
            )
        }
    }
}

fn emit_output(json_output: bool, out: GenerateOutput) -> Result<()> {
    if json_output {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!("Generated {} '{}'", out.command, out.name);
        for f in &out.files_created {
            println!("  create  {}", f);
        }
        for f in &out.files_modified {
            println!("  update  {}", f);
        }
    }
    Ok(())
}
