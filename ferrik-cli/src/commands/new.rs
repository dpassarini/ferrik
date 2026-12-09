//! Implementation of `ferrik new <app_name>`.

use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

use crate::cli::NewArgs;
use crate::templates::{self, NewAppContext};

#[derive(Debug, Serialize)]
struct NewOutput {
    status: &'static str,
    command: &'static str,
    app_name: String,
    path: String,
    database: &'static str,
    files_created: Vec<String>,
}

/// Validates that an application name is a valid Rust crate identifier.
pub fn validate_app_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("Application name cannot be empty");
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    if !(first.is_ascii_alphabetic() || first == '_') {
        bail!(
            "Invalid application name '{}': must start with an ASCII letter or underscore",
            name
        );
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        bail!(
            "Invalid application name '{}': only ASCII letters, digits, and underscores are allowed",
            name
        );
    }
    Ok(())
}

/// Resolves a local `ferrik-core` path if explicitly provided, set via `FERRIK_CORE_PATH`,
/// or available alongside the `ferrik-cli` workspace during local development.
pub fn resolve_ferrik_core_path(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()));
    }
    if let Ok(env_path) = std::env::var("FERRIK_CORE_PATH") {
        if !env_path.is_empty() {
            let pb = PathBuf::from(env_path);
            return Some(fs::canonicalize(&pb).unwrap_or(pb));
        }
    }
    if let Some(cli_dir) = option_env!("CARGO_MANIFEST_DIR") {
        let candidate = Path::new(cli_dir).join("../ferrik-core");
        if candidate.join("Cargo.toml").exists() {
            return fs::canonicalize(candidate).ok();
        }
    }
    None
}

/// Executes `ferrik new`.
pub fn run(args: NewArgs, json_output: bool) -> Result<()> {
    validate_app_name(&args.app_name)?;

    let parent = match args.path {
        Some(p) => p,
        None => std::env::current_dir().context("Failed to determine current directory")?,
    };
    let root = parent.join(&args.app_name);
    if root.exists() {
        bail!("Target directory already exists: {}", root.display());
    }

    let ferrik_core_path = resolve_ferrik_core_path(args.ferrik_path.as_deref());
    let ctx = NewAppContext::new(args.app_name.clone(), args.db, ferrik_core_path.as_deref());

    let files: Vec<(&str, String)> = vec![
        (".ferrik/manifest.json", templates::ferrik_manifest_json(&ctx)),
        (".ferrik/schema.json", templates::ferrik_schema_json(&ctx)),
        ("config/app.toml", templates::app_toml(&ctx)),
        ("config/database.toml", templates::database_toml(&ctx)),
        ("config/storage.toml", templates::storage_toml()),
        ("config/cache.toml", templates::cache_toml(&ctx)),
        ("migration/Cargo.toml", templates::migration_cargo_toml(&ctx)),
        ("migration/src/lib.rs", templates::migration_lib_rs()),
        ("migration/src/main.rs", templates::migration_main_rs()),
        ("public/styles.css", templates::styles_css()),
        ("storage/.gitkeep", String::new()),
        ("src/main.rs", templates::src_main_rs(&ctx)),
        ("src/lib.rs", templates::src_lib_rs()),
        ("src/routes.rs", templates::src_routes_rs()),
        ("src/errors.rs", templates::src_errors_rs()),
        ("src/controllers/mod.rs", templates::src_controllers_mod_rs()),
        (
            "src/controllers/home_controller.rs",
            templates::src_controllers_home_rs(),
        ),
        ("src/models/mod.rs", templates::src_models_mod_rs()),
        ("src/views/mod.rs", templates::src_views_mod_rs()),
        ("src/views/home.rs", templates::src_views_home_rs()),
        (
            "templates/layouts/application.html",
            templates::template_layout_application_html(),
        ),
        (
            "templates/shared/_errors.html",
            templates::template_shared_errors_html(),
        ),
        (
            "templates/home/index.html",
            templates::template_home_index_html(),
        ),
        ("tests/home_test.rs", templates::tests_home_test_rs(&ctx)),
        (".env", templates::env_file(&ctx)),
        (".env.example", templates::env_example_file(&ctx)),
        (".gitignore", templates::gitignore()),
        ("Cargo.toml", templates::cargo_toml(&ctx)),
        ("README.md", templates::readme_md(&ctx)),
    ];

    let mut created = Vec::with_capacity(files.len());
    for (rel_path, content) in files {
        let full_path = root.join(rel_path);
        if let Some(dir) = full_path.parent() {
            fs::create_dir_all(dir)
                .with_context(|| format!("Failed to create directory {}", dir.display()))?;
        }
        fs::write(&full_path, content)
            .with_context(|| format!("Failed to write file {}", full_path.display()))?;
        created.push(rel_path.to_string());
    }

    if json_output {
        let out = NewOutput {
            status: "ok",
            command: "new",
            app_name: args.app_name,
            path: root.display().to_string(),
            database: args.db.as_str(),
            files_created: created,
        };
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!(
            "Created Ferrik application '{}' ({}) at {}",
            args.app_name,
            args.db.as_str(),
            root.display()
        );
        println!("\nNext steps:");
        println!("  cd {}", args.app_name);
        println!("  ferrik serve");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::DatabaseDriver;
    use tempfile::tempdir;

    #[test]
    fn validates_app_names() {
        assert!(validate_app_name("hello_ferrik").is_ok());
        assert!(validate_app_name("_app1").is_ok());
        assert!(validate_app_name("").is_err());
        assert!(validate_app_name("123app").is_err());
        assert!(validate_app_name("my-app").is_err());
    }

    #[test]
    fn scaffolds_complete_project_structure() {
        let dir = tempdir().unwrap();
        let args = NewArgs {
            app_name: "demo_app".to_string(),
            db: DatabaseDriver::Sqlite,
            ferrik_path: None,
            path: Some(dir.path().to_path_buf()),
        };

        run(args, true).unwrap();

        let root = dir.path().join("demo_app");
        for expected in [
            ".ferrik/manifest.json",
            ".ferrik/schema.json",
            "config/app.toml",
            "config/database.toml",
            "migration/Cargo.toml",
            "migration/src/lib.rs",
            "public/styles.css",
            "storage/.gitkeep",
            "src/main.rs",
            "src/lib.rs",
            "src/routes.rs",
            "src/controllers/home_controller.rs",
            "src/views/home.rs",
            "templates/layouts/application.html",
            "templates/home/index.html",
            "tests/home_test.rs",
            ".env",
            "Cargo.toml",
            "README.md",
        ] {
            assert!(root.join(expected).exists(), "Missing {}", expected);
        }

        // Duplicate creation must fail.
        let dup = NewArgs {
            app_name: "demo_app".to_string(),
            db: DatabaseDriver::Postgres,
            ferrik_path: None,
            path: Some(dir.path().to_path_buf()),
        };
        assert!(run(dup, false).is_err());
    }
}
