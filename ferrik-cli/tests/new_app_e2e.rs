//! End-to-end tests verifying that `ferrik new` generates a valid, compilable,
//! and self-testing Ferrik application.

use ferrik_cli::cli::{Cli, Commands, DatabaseDriver, NewArgs};
use std::process::Command;
use tempfile::tempdir;

#[test]
fn generated_app_compiles_and_passes_home_tests() {
    let dir = tempdir().unwrap();

    ferrik_cli::execute(Cli {
        json: false,
        command: Commands::New(NewArgs {
            app_name: "hello_ferrik".to_string(),
            db: DatabaseDriver::Sqlite,
            ferrik_path: None,
            css: ferrik_cli::cli::CssFramework::Tailwind,
            skip_tailwind: false,
            path: Some(dir.path().to_path_buf()),
        }),
    })
    .expect("ferrik new failed");

    let app_dir = dir.path().join("hello_ferrik");
    assert!(app_dir.join("Cargo.toml").exists());

    // Share target dir inside workspace target to speed up repeated test runs.
    let shared_target =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/e2e-generated");

    let output = Command::new("cargo")
        .arg("test")
        .current_dir(&app_dir)
        .env("CARGO_TARGET_DIR", &shared_target)
        .output()
        .expect("Failed to execute cargo test in generated app");

    assert!(
        output.status.success(),
        "Generated app `cargo test` failed!\nSTDOUT:\n{}\nSTDERR:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn generates_postgres_and_mysql_configs() {
    let dir = tempdir().unwrap();

    for (name, driver, expected_feature, expected_prefix) in [
        (
            "pg_app",
            DatabaseDriver::Postgres,
            "db-postgres",
            "postgres://",
        ),
        ("my_app", DatabaseDriver::Mysql, "db-mysql", "mysql://"),
    ] {
        ferrik_cli::execute(Cli {
            json: true,
            command: Commands::New(NewArgs {
                app_name: name.to_string(),
                db: driver,
                ferrik_path: None,
                css: ferrik_cli::cli::CssFramework::Tailwind,
                skip_tailwind: false,
                path: Some(dir.path().to_path_buf()),
            }),
        })
        .unwrap();

        let root = dir.path().join(name);
        let cargo = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
        assert!(cargo.contains(expected_feature));
        let db_toml = std::fs::read_to_string(root.join("config/database.toml")).unwrap();
        assert!(db_toml.contains(expected_prefix));
    }
}
