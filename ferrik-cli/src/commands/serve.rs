//! Implementation of `ferrik serve [--port 3000] [--host 127.0.0.1]`.

use anyhow::{bail, Context, Result};
use std::path::Path;
use std::process::{Child, Command, Stdio};

use crate::cli::{CssFramework, ServeArgs};
use crate::commands::css;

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

/// Kills the background Tailwind watcher when `ferrik serve` exits (normally or on error).
struct WatcherGuard(Option<Child>);

impl Drop for WatcherGuard {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Starts `tailwindcss --watch` for Tailwind projects (unless `--skip-css` or the CLI is missing).
fn start_css_watcher(root: &Path, args: &ServeArgs) -> Option<Child> {
    if args.skip_css || css::project_css_framework(root) != CssFramework::Tailwind {
        return None;
    }
    if !root.join(css::TAILWIND_INPUT).exists() {
        eprintln!(
            "warning: {} not found; skipping Tailwind CSS watcher",
            css::TAILWIND_INPUT
        );
        return None;
    }
    let Some(bin) = css::resolve_tailwind_bin(root) else {
        eprintln!("warning: {}", css::missing_tailwind_message());
        eprintln!(
            "warning: serving the existing {} without rebuilding",
            css::TAILWIND_OUTPUT
        );
        return None;
    };
    let mut cmd = css::build_tailwind_command(&bin, root, true, false);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    match cmd.spawn() {
        Ok(child) => Some(child),
        Err(err) => {
            eprintln!(
                "warning: failed to start Tailwind CSS watcher ({}): {}",
                bin.display(),
                err
            );
            None
        }
    }
}

/// Executes `ferrik serve` in the current working directory.
pub fn run(args: ServeArgs, json_output: bool) -> Result<()> {
    let cwd = std::env::current_dir().context("Failed to determine current directory")?;
    validate_project_root(&cwd)?;

    let watcher = WatcherGuard(start_css_watcher(&cwd, &args));

    if json_output {
        let payload = serde_json::json!({
            "status": "starting",
            "command": "serve",
            "host": args.host,
            "port": args.port,
            "url": format!("http://{}:{}", args.host, args.port),
            "css": css::project_css_framework(&cwd).as_str(),
            "css_watcher": watcher.0.is_some(),
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
    }

    let status = build_serve_command(&cwd, &args)
        .status()
        .context("Failed to invoke `cargo run`")?;
    drop(watcher);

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
            skip_css: false,
        };
        let cmd = build_serve_command(dir.path(), &args);
        assert_eq!(cmd.get_program(), "cargo");
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(envs
            .iter()
            .any(|(k, v)| *k == "FERRIK_PORT" && *v == Some("4040".as_ref())));
        assert!(envs
            .iter()
            .any(|(k, v)| *k == "FERRIK_HOST" && *v == Some("0.0.0.0".as_ref())));
    }

    #[test]
    fn css_watcher_is_skipped_for_plain_or_opted_out_projects() {
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("config")).unwrap();
        std::fs::write(
            dir.path().join("config/app.toml"),
            "name = \"x\"\ncss = \"plain\"\n",
        )
        .unwrap();
        let mut args = ServeArgs {
            port: 3000,
            host: "127.0.0.1".to_string(),
            skip_css: false,
        };
        assert!(start_css_watcher(dir.path(), &args).is_none());

        std::fs::write(
            dir.path().join("config/app.toml"),
            "name = \"x\"\ncss = \"tailwind\"\n",
        )
        .unwrap();
        // Missing input stylesheet -> watcher is not started.
        assert!(start_css_watcher(dir.path(), &args).is_none());

        args.skip_css = true;
        assert!(start_css_watcher(dir.path(), &args).is_none());
        let _guard = WatcherGuard(None);
    }
}
