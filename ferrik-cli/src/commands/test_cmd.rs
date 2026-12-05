//! Implementation of `ferrik test [--coverage] [--json]`.

use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::process::Command;

use crate::cli::TestArgs;
use crate::commands::serve::validate_project_root;

#[derive(Debug, Serialize)]
struct TestReport {
    status: &'static str,
    command: &'static str,
    coverage: bool,
    exit_code: i32,
    stdout: String,
    stderr: String,
}

pub fn run(args: TestArgs, json_output: bool) -> Result<()> {
    let root = match args.project_dir {
        Some(dir) => dir,
        None => std::env::current_dir().context("Failed to determine current directory")?,
    };
    validate_project_root(&root)?;

    let mut cmd = Command::new("cargo");
    if args.coverage {
        cmd.args(["llvm-cov", "--summary-only"]);
    } else {
        cmd.arg("test");
    }
    cmd.current_dir(&root);

    let output = cmd.output().context("Failed to execute test runner")?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let exit_code = output.status.code().unwrap_or(1);
    let passed = output.status.success();

    if json_output {
        let report = TestReport {
            status: if passed { "ok" } else { "error" },
            command: "test",
            coverage: args.coverage,
            exit_code,
            stdout,
            stderr,
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", stdout);
        eprint!("{}", stderr);
    }

    if !passed {
        if json_output {
            return Err(anyhow::Error::new(crate::SilentExitError(format!(
                "Test suite failed with exit code {}",
                exit_code
            ))));
        }
        bail!("Test suite failed with exit code {}", exit_code);
    }

    Ok(())
}
