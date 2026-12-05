//! Implementation of `ferrik serve [--port 3000] [--host 127.0.0.1]`.

use anyhow::{bail, Context, Result};
use std::path::Path;
use std::process::{Command, Stdio};

use crate::cli::ServeArgs;

/// Checks that the given directory looks like a Ferrik application root.
pub fn validate_project_root(root: &Path) -> Result<()> {
    if !root.join("Cargo.toml").exists() || !root.join("config/app.toml").exists() {
        bail!(
            "Not a Ferrik application directory (missing Cargo.toml or config/app.toml in {})",
            root.display()
        );
    }
    Ok(())
}

/// Builds the `cargo run` command configured for serving a Ferrik application.
pub fn build_serve_command(root: &Path, args: &ServeArgs) -> Command {
    let mut cmd = Command::new("cargo");
    cmd.arg("run")
        .current_dir(root)
        .env("FERRIK_HOST", &args.host)
        .env("FERRIK_PORT", args.port.to_string())
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    cmd
}

/// Executes `ferrik serve` in the current working directory.
pub fn run(args: ServeArgs, json_output: bool) -> Result<()> {
    let cwd = std::env::current_dir().context("Failed to determine current directory")?;
    validate_project_root(&cwd)?;

    if json_output {
        let payload = serde_json::json!({
            "status": "starting",
            "command": "serve",
            "host": args.host,
            "port": args.port,
            "url": format!("http://{}:{}", args.host, args.port),
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
    }

    let status = build_serve_command(&cwd, &args)
        .status()
        .context("Failed to invoke `cargo run`")?;

    if !status.success() {
        bail!("Application server exited with status {}", status);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn validates_ferrik_project_root() {
        let dir = tempdir().unwrap();
        assert!(validate_project_root(dir.path()).is_err());

        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        std::fs::create_dir_all(dir.path().join("config")).unwrap();
        std::fs::write(dir.path().join("config/app.toml"), "name = \"x\"\n").unwrap();
        assert!(validate_project_root(dir.path()).is_ok());
    }

    #[test]
    fn builds_serve_command_with_host_and_port() {
        let dir = tempdir().unwrap();
        let args = ServeArgs {
            port: 4040,
            host: "0.0.0.0".to_string(),
        };
        let cmd = build_serve_command(dir.path(), &args);
        assert_eq!(cmd.get_program(), "cargo");
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(envs.iter().any(|(k, v)| *k == "FERRIK_PORT" && *v == Some("4040".as_ref())));
        assert!(envs.iter().any(|(k, v)| *k == "FERRIK_HOST" && *v == Some("0.0.0.0".as_ref())));
    }
}
