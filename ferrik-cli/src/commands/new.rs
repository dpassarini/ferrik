//! Implementation of `ferrik new <app_name>`.

use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

use crate::cli::{CssFramework, NewArgs};
use crate::templates::{self, NewAppContext};

#[derive(Debug, Serialize)]
struct NewOutput {
    status: &'static str,
    command: &'static str,
    app_name: String,
    path: String,
    database: &'static str,
    css: &'static str,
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
    let css = args.css_framework();

    let parent = match args.path {
        Some(p) => p,
        None => std::env::current_dir().context("Failed to determine current directory")?,
    };
    let root = parent.join(&args.app_name);
    if root.exists() {
        bail!("Target directory already exists: {}", root.display());
    }

    let ferrik_core_path = resolve_ferrik_core_path(args.ferrik_path.as_deref());
    let ctx = NewAppContext::with_css(
        args.app_name.clone(),
        args.db,
        css,
        ferrik_core_path.as_deref(),
    );

    let mut files: Vec<(&str, String)> = vec![
        (
            ".ferrik/manifest.json",
            templates::ferrik_manifest_json(&ctx),
        ),
        (".ferrik/schema.json", templates::ferrik_schema_json(&ctx)),
        ("config/app.toml", templates::app_toml(&ctx)),
        ("config/database.toml", templates::database_toml(&ctx)),
        ("config/storage.toml", templates::storage_toml()),
        ("config/cache.toml", templates::cache_toml(&ctx)),
        (
            "migration/Cargo.toml",
            templates::migration_cargo_toml(&ctx),
        ),
        ("migration/src/lib.rs", templates::migration_lib_rs()),
        ("migration/src/main.rs", templates::migration_main_rs()),
        ("public/styles.css", templates::public_styles_css(&ctx)),
        ("storage/.gitkeep", String::new()),
        ("src/main.rs", templates::src_main_rs(&ctx)),
        ("src/lib.rs", templates::src_lib_rs()),
        ("src/routes.rs", templates::src_routes_rs()),
        ("src/errors.rs", templates::src_errors_rs()),
        (
            "src/controllers/mod.rs",
            templates::src_controllers_mod_rs(),
        ),
        (
            "src/controllers/home_controller.rs",
            templates::src_controllers_home_rs(),
        ),
        ("src/models/mod.rs", templates::src_models_mod_rs()),
        ("src/views/mod.rs", templates::src_views_mod_rs()),
        ("src/views/home.rs", templates::src_views_home_rs()),
        (
            "templates/layouts/application.html",
            templates::layout_application_html(&ctx),
        ),
        (
            "templates/shared/_errors.html",
            templates::shared_errors_html(&ctx),
        ),
        (
            "templates/home/index.html",
            templates::home_index_html(&ctx),
        ),
        ("tests/home_test.rs", templates::tests_home_test_rs(&ctx)),
        (".env", templates::env_file(&ctx)),
        (".env.example", templates::env_example_file(&ctx)),
        (".gitignore", templates::gitignore()),
        ("Cargo.toml", templates::cargo_toml(&ctx)),
        ("README.md", templates::readme_md(&ctx)),
    ];

    if css == CssFramework::Tailwind {
        files.push((
            crate::commands::css::TAILWIND_INPUT,
            templates::tailwind_application_css(),
        ));
    }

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
            css: css.as_str(),
            files_created: created,
        };
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!(
            "Created Ferrik application '{}' ({}, css: {}) at {}",
            args.app_name,
            args.db.as_str(),
            css.as_str(),
            root.display()
        );
        println!("\nNext steps:");
        println!("  cd {}", args.app_name);
        if css == CssFramework::Tailwind {
            println!("  ferrik css install # download Tailwind CSS standalone CLI into .ferrik/bin/");
            println!("  ferrik css build   # compile Tailwind CSS (also runs automatically with `ferrik serve`)");
        }
        println!("  ferrik serve");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{CssFramework, DatabaseDriver};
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
            css: crate::cli::CssFramework::Tailwind,
            skip_tailwind: false,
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
            css: crate::cli::CssFramework::Tailwind,
            skip_tailwind: false,
            path: Some(dir.path().to_path_buf()),
        };
        assert!(run(dup, false).is_err());
    }

    fn new_args(name: &str, dir: &Path, css: CssFramework, skip_tailwind: bool) -> NewArgs {
        NewArgs {
            app_name: name.to_string(),
            db: DatabaseDriver::Sqlite,
            ferrik_path: None,
            css,
            skip_tailwind,
            path: Some(dir.to_path_buf()),
        }
    }

    #[test]
    fn tailwind_is_the_default_css_strategy() {
        let dir = tempdir().unwrap();
        run(
            new_args("tw_app", dir.path(), CssFramework::default(), false),
            true,
        )
        .unwrap();

        let root = dir.path().join("tw_app");
        let input = fs::read_to_string(root.join(crate::commands::css::TAILWIND_INPUT)).unwrap();
        assert!(input.contains("@import \"tailwindcss\""));
        assert!(input.contains("@source \"../../templates\""));

        let app_toml = fs::read_to_string(root.join("config/app.toml")).unwrap();
        assert!(app_toml.contains("css = \"tailwind\""));
        assert_eq!(
            crate::commands::css::project_css_framework(&root),
            CssFramework::Tailwind
        );

        let layout = fs::read_to_string(root.join("templates/layouts/application.html")).unwrap();
        assert!(layout.contains("class=\"flex min-h-full flex-col\""));
        assert!(layout.contains("href=\"/public/styles.css\""));
        assert!(!layout.contains("<script"), "layout must stay Zero-JS");

        let home = fs::read_to_string(root.join("templates/home/index.html")).unwrap();
        assert!(home.contains("Welcome to {{ app_name }}"));

        let styles = fs::read_to_string(root.join("public/styles.css")).unwrap();
        assert!(styles.contains("ferrik css build"));

        let readme = fs::read_to_string(root.join("README.md")).unwrap();
        assert!(readme.contains("Tailwind CSS"));
        let gitignore = fs::read_to_string(root.join(".gitignore")).unwrap();
        assert!(gitignore.contains(".ferrik/bin/"));
    }

    #[test]
    fn plain_css_strategy_skips_tailwind() {
        let dir = tempdir().unwrap();
        for (name, css, skip) in [
            ("plain_app", CssFramework::Plain, false),
            ("skip_app", CssFramework::Tailwind, true),
        ] {
            run(new_args(name, dir.path(), css, skip), false).unwrap();

            let root = dir.path().join(name);
            assert!(!root.join("assets").exists());
            let app_toml = fs::read_to_string(root.join("config/app.toml")).unwrap();
            assert!(app_toml.contains("css = \"plain\""));
            assert_eq!(
                crate::commands::css::project_css_framework(&root),
                CssFramework::Plain
            );
            let layout =
                fs::read_to_string(root.join("templates/layouts/application.html")).unwrap();
            assert!(!layout.contains("class="));
            let styles = fs::read_to_string(root.join("public/styles.css")).unwrap();
            assert!(styles.starts_with("/* Minimal semantic CSS"));
        }
    }

    #[test]
    fn skip_tailwind_flag_parses_and_conflicts_with_css() {
        use crate::cli::{Cli, Commands};
        use clap::Parser;

        let cli = Cli::try_parse_from(["ferrik", "new", "demo"]).unwrap();
        let Commands::New(args) = cli.command else {
            panic!("expected new")
        };
        assert_eq!(args.css_framework(), CssFramework::Tailwind);

        let cli = Cli::try_parse_from(["ferrik", "new", "demo", "--skip-tailwind"]).unwrap();
        let Commands::New(args) = cli.command else {
            panic!("expected new")
        };
        assert_eq!(args.css_framework(), CssFramework::Plain);

        let cli = Cli::try_parse_from(["ferrik", "new", "demo", "--css", "plain"]).unwrap();
        let Commands::New(args) = cli.command else {
            panic!("expected new")
        };
        assert_eq!(args.css_framework(), CssFramework::Plain);

        assert!(Cli::try_parse_from([
            "ferrik",
            "new",
            "demo",
            "--css",
            "tailwind",
            "--skip-tailwind"
        ])
        .is_err());
    }
}
