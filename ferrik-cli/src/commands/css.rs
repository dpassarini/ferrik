//! Implementation of `ferrik css build [--watch] [--minify]` and Tailwind CSS helpers.
//!
//! Ferrik compiles Tailwind CSS v4 with the **standalone CLI** (no Node.js required) into a
//! static, same-origin `public/styles.css`, keeping the Zero-JS CSP (`style-src 'self'`) intact.

use anyhow::{bail, Context, Result};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::cli::{CssArgs, CssBuildArgs, CssCommand, CssFramework, CssInstallArgs};
use crate::commands::serve::validate_project_root;

/// Tailwind CSS input stylesheet (relative to the project root).
pub const TAILWIND_INPUT: &str = "assets/tailwind/application.css";
/// Compiled stylesheet served at `/public/styles.css` (relative to the project root).
pub const TAILWIND_OUTPUT: &str = "public/styles.css";
/// Project-local directory where `ferrik css install` places the Tailwind CLI binary.
pub const TAILWIND_INSTALL_DIR: &str = ".ferrik/bin";
/// Environment variable pointing at an explicit Tailwind CSS executable.
pub const TAILWIND_BIN_ENV: &str = "FERRIK_TAILWIND_BIN";
/// Download page for the Tailwind CSS standalone CLI.
pub const TAILWIND_RELEASES_URL: &str =
    "https://github.com/tailwindlabs/tailwindcss/releases/latest";

/// Reads the `css` strategy from `config/app.toml` (missing/unknown values mean `plain`).
pub fn project_css_framework(root: &Path) -> CssFramework {
    let value = fs::read_to_string(root.join("config/app.toml"))
        .ok()
        .and_then(|text| text.parse::<toml::Table>().ok())
        .and_then(|table| {
            table
                .get("css")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        });
    CssFramework::from_config_value(value.as_deref())
}

fn executable_names() -> &'static [&'static str] {
    if cfg!(windows) {
        &["tailwindcss.exe", "tailwindcss.cmd", "tailwindcss"]
    } else {
        &["tailwindcss"]
    }
}

fn find_in_dir(dir: &Path) -> Option<PathBuf> {
    executable_names()
        .iter()
        .map(|name| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// Resolves the Tailwind CSS executable for a project.
///
/// Lookup order: explicit override (`FERRIK_TAILWIND_BIN`), `.ferrik/bin/tailwindcss`,
/// `node_modules/.bin/tailwindcss`, then `tailwindcss` on `PATH`.
pub fn resolve_tailwind_bin_with(
    root: &Path,
    explicit: Option<OsString>,
    path_var: Option<OsString>,
) -> Option<PathBuf> {
    if let Some(explicit) = explicit.filter(|v| !v.is_empty()) {
        let pb = PathBuf::from(explicit);
        let pb = if pb.is_relative() { root.join(pb) } else { pb };
        return pb.is_file().then_some(pb);
    }
    if let Some(found) = find_in_dir(&root.join(".ferrik/bin")) {
        return Some(found);
    }
    if let Some(found) = find_in_dir(&root.join("node_modules/.bin")) {
        return Some(found);
    }
    path_var.and_then(|paths| std::env::split_paths(&paths).find_map(|dir| find_in_dir(&dir)))
}

/// Resolves the Tailwind CSS executable using the current process environment.
pub fn resolve_tailwind_bin(root: &Path) -> Option<PathBuf> {
    resolve_tailwind_bin_with(
        root,
        std::env::var_os(TAILWIND_BIN_ENV),
        std::env::var_os("PATH"),
    )
}

/// Human-readable instructions shown when the Tailwind CLI cannot be found.
pub fn missing_tailwind_message() -> String {
    format!(
        "Tailwind CSS CLI not found. Run `ferrik css install` to download the standalone executable \
         to {dir}/tailwindcss (no Node.js required), or download it manually from {url} and place it \
         on your PATH, set {env}=/path/to/tailwindcss, or run `npm install -D tailwindcss @tailwindcss/cli`.",
        dir = TAILWIND_INSTALL_DIR,
        url = TAILWIND_RELEASES_URL,
        env = TAILWIND_BIN_ENV,
    )
}

/// Destination path where `ferrik css install` saves the Tailwind CSS executable.
pub fn tailwind_install_path(root: &Path) -> PathBuf {
    let file_name = if cfg!(windows) {
        "tailwindcss.exe"
    } else {
        "tailwindcss"
    };
    root.join(TAILWIND_INSTALL_DIR).join(file_name)
}

/// Maps `(os, arch, env)` to the official Tailwind CSS standalone release asset filename.
pub fn tailwind_asset_name_for(os: &str, arch: &str, env: &str) -> Result<&'static str> {
    match (os, arch, env) {
        ("linux", "x86_64", "musl") => Ok("tailwindcss-linux-x64-musl"),
        ("linux", "x86_64", _) => Ok("tailwindcss-linux-x64"),
        ("linux", "aarch64", "musl") => Ok("tailwindcss-linux-arm64-musl"),
        ("linux", "aarch64", _) => Ok("tailwindcss-linux-arm64"),
        ("macos", "aarch64", _) => Ok("tailwindcss-macos-arm64"),
        ("macos", "x86_64", _) => Ok("tailwindcss-macos-x64"),
        ("windows", "x86_64", _) => Ok("tailwindcss-windows-x64.exe"),
        _ => bail!(
            "Unsupported platform for automatic Tailwind CLI download ({}/{}{}). Download manually from {}",
            os,
            arch,
            if env.is_empty() {
                String::new()
            } else {
                format!("-{}", env)
            },
            TAILWIND_RELEASES_URL
        ),
    }
}

/// Returns the Tailwind CSS standalone release asset filename for the current host platform.
pub fn current_tailwind_asset_name() -> Result<&'static str> {
    let target_env = if cfg!(target_env = "musl") {
        "musl"
    } else {
        ""
    };
    tailwind_asset_name_for(std::env::consts::OS, std::env::consts::ARCH, target_env)
}

/// Builds the GitHub Releases download URL for a Tailwind CSS standalone asset.
pub fn tailwind_download_url(version: Option<&str>, asset: &str) -> String {
    match version.map(str::trim).filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("latest")) {
        Some(ver) => {
            let tag = if ver.starts_with('v') {
                ver.to_string()
            } else {
                format!("v{}", ver)
            };
            format!(
                "https://github.com/tailwindlabs/tailwindcss/releases/download/{}/{}",
                tag, asset
            )
        }
        None => format!(
            "https://github.com/tailwindlabs/tailwindcss/releases/latest/download/{}",
            asset
        ),
    }
}

async fn download_to_path(url: &str, dest: &Path) -> Result<usize> {
    let client = reqwest::Client::builder()
        .user_agent(format!("ferrik-cli/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .context("Failed to initialize HTTP client")?;

    let response = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("Failed to download Tailwind CSS CLI from {}", url))?;

    if !response.status().is_success() {
        bail!(
            "Failed to download Tailwind CSS CLI from {} (HTTP {})",
            url,
            response.status()
        );
    }

    let bytes = response
        .bytes()
        .await
        .with_context(|| format!("Failed to read response body from {}", url))?;

    if bytes.is_empty() {
        bail!("Downloaded Tailwind CSS CLI from {} is empty", url);
    }

    let parent = dest
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Invalid install destination {}", dest.display()))?;
    fs::create_dir_all(parent)
        .with_context(|| format!("Failed to create directory {}", parent.display()))?;

    let tmp_path = parent.join(".tailwindcss.download");
    fs::write(&tmp_path, &bytes)
        .with_context(|| format!("Failed to write {}", tmp_path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o755))
            .with_context(|| format!("Failed to mark {} executable", tmp_path.display()))?;
    }

    fs::rename(&tmp_path, dest).with_context(|| {
        format!(
            "Failed to move {} to {}",
            tmp_path.display(),
            dest.display()
        )
    })?;

    Ok(bytes.len())
}

/// Builds the Tailwind CLI invocation compiling the project stylesheet.
pub fn build_tailwind_command(bin: &Path, root: &Path, watch: bool, minify: bool) -> Command {
    let mut cmd = Command::new(bin);
    cmd.current_dir(root)
        .arg("--input")
        .arg(TAILWIND_INPUT)
        .arg("--output")
        .arg(TAILWIND_OUTPUT);
    if watch {
        // `always` keeps watching even when stdin is closed (e.g. when spawned by `ferrik serve`).
        cmd.arg("--watch=always");
    }
    if minify {
        cmd.arg("--minify");
    }
    cmd
}

/// Dispatches `ferrik css <action>`.
pub fn run(args: CssArgs, json_output: bool) -> Result<()> {
    match args.action {
        CssCommand::Build(build_args) => build(build_args, json_output),
        CssCommand::Install(install_args) => install(install_args, json_output),
    }
}

fn install(args: CssInstallArgs, json_output: bool) -> Result<()> {
    let root = match args.project_dir {
        Some(p) => p,
        None => std::env::current_dir().context("Failed to determine current directory")?,
    };
    validate_project_root(&root)?;

    let dest = tailwind_install_path(&root);
    if dest.is_file() && !args.force {
        if json_output {
            let payload = serde_json::json!({
                "status": "already_installed",
                "command": "css install",
                "path": dest.display().to_string(),
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
        } else {
            println!(
                "Tailwind CSS CLI is already installed at {} (pass --force to re-download).",
                dest.display()
            );
        }
        return Ok(());
    }

    let asset = current_tailwind_asset_name()?;
    let url = tailwind_download_url(args.version.as_deref(), asset);

    if !json_output {
        println!("Downloading {} -> {}...", url, dest.display());
    }

    let rt = tokio::runtime::Runtime::new()?;
    let bytes = rt.block_on(download_to_path(&url, &dest))?;

    if json_output {
        let payload = serde_json::json!({
            "status": "ok",
            "command": "css install",
            "path": dest.display().to_string(),
            "asset": asset,
            "url": url,
            "bytes": bytes,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        println!(
            "Installed Tailwind CSS CLI ({}, {} bytes) to {}",
            asset,
            bytes,
            dest.display()
        );
    }
    Ok(())
}

fn build(args: CssBuildArgs, json_output: bool) -> Result<()> {
    let root = match args.project_dir {
        Some(p) => p,
        None => std::env::current_dir().context("Failed to determine current directory")?,
    };
    validate_project_root(&root)?;

    if project_css_framework(&root) != CssFramework::Tailwind {
        if json_output {
            let payload = serde_json::json!({
                "status": "skipped",
                "command": "css build",
                "css": "plain",
                "reason": "config/app.toml does not set css = \"tailwind\"",
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
        } else {
            println!("Nothing to build: this application uses plain CSS (set css = \"tailwind\" in config/app.toml to enable Tailwind).");
        }
        return Ok(());
    }

    if !root.join(TAILWIND_INPUT).exists() {
        bail!(
            "Missing Tailwind input stylesheet {} in {}",
            TAILWIND_INPUT,
            root.display()
        );
    }

    let bin =
        resolve_tailwind_bin(&root).ok_or_else(|| anyhow::anyhow!(missing_tailwind_message()))?;

    let mut cmd = build_tailwind_command(&bin, &root, args.watch, args.minify);
    cmd.stdin(Stdio::inherit()).stderr(Stdio::inherit());
    if json_output {
        // Keep stdout reserved for the structured JSON document.
        cmd.stdout(Stdio::null());
        if args.watch {
            let payload = serde_json::json!({
                "status": "watching",
                "command": "css build",
                "input": TAILWIND_INPUT,
                "output": TAILWIND_OUTPUT,
                "tailwind_bin": bin.display().to_string(),
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
        }
    } else {
        cmd.stdout(Stdio::inherit());
    }

    let status = cmd
        .status()
        .with_context(|| format!("Failed to invoke Tailwind CSS CLI at {}", bin.display()))?;
    if !status.success() {
        bail!("Tailwind CSS build failed with status {}", status);
    }

    if json_output && !args.watch {
        let payload = serde_json::json!({
            "status": "ok",
            "command": "css build",
            "input": TAILWIND_INPUT,
            "output": TAILWIND_OUTPUT,
            "minified": args.minify,
            "tailwind_bin": bin.display().to_string(),
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else if !json_output && !args.watch {
        println!("Compiled {} -> {}", TAILWIND_INPUT, TAILWIND_OUTPUT);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn write_app_toml(root: &Path, extra: &str) {
        fs::create_dir_all(root.join("config")).unwrap();
        fs::write(root.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        fs::write(
            root.join("config/app.toml"),
            format!("name = \"x\"\n{}", extra),
        )
        .unwrap();
    }

    fn make_executable(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn detects_css_framework_from_app_toml() {
        let dir = tempdir().unwrap();
        assert_eq!(project_css_framework(dir.path()), CssFramework::Plain);

        write_app_toml(dir.path(), "");
        assert_eq!(project_css_framework(dir.path()), CssFramework::Plain);

        write_app_toml(dir.path(), "css = \"tailwind\"\n");
        assert_eq!(project_css_framework(dir.path()), CssFramework::Tailwind);

        write_app_toml(dir.path(), "css = \"plain\"\n");
        assert_eq!(project_css_framework(dir.path()), CssFramework::Plain);
    }

    #[test]
    fn resolves_tailwind_bin_in_priority_order() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let path_dir = root.join("on_path");
        let name = executable_names()[0];

        assert!(resolve_tailwind_bin_with(root, None, None).is_none());

        make_executable(&path_dir.join(name));
        let path_var = std::env::join_paths([&path_dir]).unwrap();
        assert_eq!(
            resolve_tailwind_bin_with(root, None, Some(path_var.clone())),
            Some(path_dir.join(name))
        );

        make_executable(&root.join("node_modules/.bin").join(name));
        assert_eq!(
            resolve_tailwind_bin_with(root, None, Some(path_var.clone())),
            Some(root.join("node_modules/.bin").join(name))
        );

        make_executable(&root.join(".ferrik/bin").join(name));
        assert_eq!(
            resolve_tailwind_bin_with(root, None, Some(path_var.clone())),
            Some(root.join(".ferrik/bin").join(name))
        );

        let custom = root.join("custom/tw");
        make_executable(&custom);
        assert_eq!(
            resolve_tailwind_bin_with(root, Some("custom/tw".into()), Some(path_var.clone())),
            Some(custom)
        );
        assert!(
            resolve_tailwind_bin_with(root, Some("missing/tw".into()), Some(path_var)).is_none()
        );
    }

    #[test]
    fn builds_tailwind_command_with_flags() {
        let dir = tempdir().unwrap();
        let cmd = build_tailwind_command(Path::new("tailwindcss"), dir.path(), true, true);
        let args: Vec<_> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert_eq!(
            args,
            vec![
                "--input",
                TAILWIND_INPUT,
                "--output",
                TAILWIND_OUTPUT,
                "--watch=always",
                "--minify"
            ]
        );

        let cmd = build_tailwind_command(Path::new("tailwindcss"), dir.path(), false, false);
        assert_eq!(cmd.get_args().count(), 4);
        assert!(missing_tailwind_message().contains(TAILWIND_BIN_ENV));
    }

    #[test]
    fn build_skips_plain_projects_and_requires_input() {
        let dir = tempdir().unwrap();
        write_app_toml(dir.path(), "css = \"plain\"\n");
        let args = |root: &Path| CssBuildArgs {
            watch: false,
            minify: false,
            project_dir: Some(root.to_path_buf()),
        };
        build(args(dir.path()), true).unwrap();

        write_app_toml(dir.path(), "css = \"tailwind\"\n");
        let err = build(args(dir.path()), true).unwrap_err();
        assert!(err.to_string().contains(TAILWIND_INPUT));
    }

    #[cfg(unix)]
    #[test]
    fn build_invokes_project_local_tailwind_bin() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        write_app_toml(root, "css = \"tailwind\"\n");
        fs::create_dir_all(root.join("assets/tailwind")).unwrap();
        fs::write(root.join(TAILWIND_INPUT), "@import \"tailwindcss\";\n").unwrap();
        make_executable(&root.join(".ferrik/bin/tailwindcss"));

        build(
            CssBuildArgs {
                watch: false,
                minify: true,
                project_dir: Some(root.to_path_buf()),
            },
            true,
        )
        .unwrap();
    }

    #[test]
    fn maps_platforms_to_tailwind_release_assets() {
        assert_eq!(
            tailwind_asset_name_for("linux", "x86_64", "").unwrap(),
            "tailwindcss-linux-x64"
        );
        assert_eq!(
            tailwind_asset_name_for("linux", "x86_64", "musl").unwrap(),
            "tailwindcss-linux-x64-musl"
        );
        assert_eq!(
            tailwind_asset_name_for("linux", "aarch64", "").unwrap(),
            "tailwindcss-linux-arm64"
        );
        assert_eq!(
            tailwind_asset_name_for("linux", "aarch64", "musl").unwrap(),
            "tailwindcss-linux-arm64-musl"
        );
        assert_eq!(
            tailwind_asset_name_for("macos", "aarch64", "").unwrap(),
            "tailwindcss-macos-arm64"
        );
        assert_eq!(
            tailwind_asset_name_for("macos", "x86_64", "").unwrap(),
            "tailwindcss-macos-x64"
        );
        assert_eq!(
            tailwind_asset_name_for("windows", "x86_64", "").unwrap(),
            "tailwindcss-windows-x64.exe"
        );
        assert!(tailwind_asset_name_for("freebsd", "riscv64", "").is_err());
    }

    #[test]
    fn builds_tailwind_download_urls() {
        assert_eq!(
            tailwind_download_url(None, "tailwindcss-linux-x64"),
            "https://github.com/tailwindlabs/tailwindcss/releases/latest/download/tailwindcss-linux-x64"
        );
        assert_eq!(
            tailwind_download_url(Some("latest"), "tailwindcss-linux-x64"),
            "https://github.com/tailwindlabs/tailwindcss/releases/latest/download/tailwindcss-linux-x64"
        );
        assert_eq!(
            tailwind_download_url(Some("4.1.0"), "tailwindcss-linux-x64"),
            "https://github.com/tailwindlabs/tailwindcss/releases/download/v4.1.0/tailwindcss-linux-x64"
        );
        assert_eq!(
            tailwind_download_url(Some("v4.1.0"), "tailwindcss-macos-arm64"),
            "https://github.com/tailwindlabs/tailwindcss/releases/download/v4.1.0/tailwindcss-macos-arm64"
        );
    }

    #[test]
    fn install_is_idempotent_when_binary_already_exists() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        write_app_toml(root, "css = \"tailwind\"\n");
        let dest = tailwind_install_path(root);
        make_executable(&dest);

        install(
            CssInstallArgs {
                version: None,
                force: false,
                project_dir: Some(root.to_path_buf()),
            },
            true,
        )
        .unwrap();
        assert!(dest.is_file());
    }

    #[test]
    fn downloads_binary_atomically_and_marks_executable() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = tempdir().unwrap();
        let dest = tailwind_install_path(dir.path());
        let rt = tokio::runtime::Runtime::new().unwrap();

        let bytes = rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();

            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                let body = b"#!/bin/sh\necho ok\n";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                socket.write_all(resp.as_bytes()).await.unwrap();
                socket.write_all(body).await.unwrap();
            });

            let url = format!("http://{}/tailwindcss", addr);
            let n = download_to_path(&url, &dest).await.unwrap();
            server.await.unwrap();
            n
        });

        assert_eq!(bytes, b"#!/bin/sh\necho ok\n".len());
        assert!(dest.is_file());
        assert!(!dest.parent().unwrap().join(".tailwindcss.download").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&dest).unwrap().permissions().mode();
            assert_ne!(mode & 0o111, 0, "installed binary must be executable");
        }
    }
}
