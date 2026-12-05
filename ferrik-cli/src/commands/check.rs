//! Implementation of `ferrik check [--json]`.
//!
//! Runs `cargo check --message-format=json` (which also compiles and validates Askama templates)
//! and verifies route/manifest consistency.

use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::fs;
use std::path::Path;
use std::process::Command;

use crate::cli::ProjectPathArgs;
use crate::commands::serve::validate_project_root;
use crate::generators::metadata::load_manifest;

#[derive(Debug, Serialize)]
pub struct CheckDiagnostic {
    pub level: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct CheckReport {
    pub status: &'static str,
    pub command: &'static str,
    pub cargo_check_passed: bool,
    pub routes_consistent: bool,
    pub diagnostics: Vec<CheckDiagnostic>,
}

/// Checks consistency between `.ferrik/manifest.json` routes and `src/routes.rs`.
pub fn check_route_consistency(root: &Path) -> Result<Vec<CheckDiagnostic>> {
    let manifest = load_manifest(root)?;
    let routes_src = fs::read_to_string(root.join("src/routes.rs"))
        .context("Failed to read src/routes.rs")?;

    let mut issues = Vec::new();
    for route in &manifest.routes {
        if route.path == "/.well-known/ferrik-agent.json" {
            continue;
        }
        if !routes_src.contains(&format!("\"{}\"", route.path)) {
            issues.push(CheckDiagnostic {
                level: "error".to_string(),
                message: format!(
                    "Route '{}' declared in .ferrik/manifest.json was not found in src/routes.rs",
                    route.path
                ),
                file: Some("src/routes.rs".to_string()),
                line: None,
            });
        }
    }
    Ok(issues)
}

/// Parses `cargo check --message-format=json` output into structured diagnostics.
pub fn parse_cargo_json_diagnostics(stdout: &str) -> Vec<CheckDiagnostic> {
    let mut diagnostics = Vec::new();
    for line in stdout.lines() {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if val.get("reason").and_then(|r| r.as_str()) != Some("compiler-message") {
            continue;
        }
        if let Some(msg) = val.get("message") {
            let level = msg
                .get("level")
                .and_then(|l| l.as_str())
                .unwrap_or("info")
                .to_string();
            if level != "error" && level != "warning" {
                continue;
            }
            let text = msg
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .to_string();
            let span = msg
                .get("spans")
                .and_then(|s| s.as_array())
                .and_then(|arr| arr.first());
            let file = span
                .and_then(|s| s.get("file_name"))
                .and_then(|f| f.as_str())
                .map(String::from);
            let line_num = span.and_then(|s| s.get("line_start")).and_then(|l| l.as_u64());
            diagnostics.push(CheckDiagnostic {
                level,
                message: text,
                file,
                line: line_num,
            });
        }
    }
    diagnostics
}

pub fn run(args: ProjectPathArgs, json_output: bool) -> Result<()> {
    let root = match args.project_dir {
        Some(dir) => dir,
        None => std::env::current_dir().context("Failed to determine current directory")?,
    };
    validate_project_root(&root)?;

    let output = Command::new("cargo")
        .args(["check", "--all-targets", "--message-format=json"])
        .current_dir(&root)
        .output()
        .context("Failed to invoke `cargo check`")?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut diagnostics = parse_cargo_json_diagnostics(&stdout);
    let route_issues = check_route_consistency(&root)?;
    let routes_consistent = route_issues.is_empty();
    diagnostics.extend(route_issues);

    let cargo_check_passed = output.status.success();
    let passed = cargo_check_passed && routes_consistent;

    let report = CheckReport {
        status: if passed { "ok" } else { "error" },
        command: "check",
        cargo_check_passed,
        routes_consistent,
        diagnostics,
    };

    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if passed {
        println!("Ferrik check passed: compilation, Askama templates, and routes are consistent.");
    } else {
        println!("Ferrik check failed:");
        for d in &report.diagnostics {
            match (&d.file, d.line) {
                (Some(f), Some(l)) => println!("  [{}] {}:{}: {}", d.level, f, l, d.message),
                (Some(f), None) => println!("  [{}] {}: {}", d.level, f, d.message),
                _ => println!("  [{}] {}", d.level, d.message),
            }
        }
    }

    if !passed {
        if json_output {
            return Err(anyhow::Error::new(crate::SilentExitError(
                "Ferrik check found errors".to_string(),
            )));
        }
        bail!("Ferrik check found errors");
    }

    Ok(())
}
