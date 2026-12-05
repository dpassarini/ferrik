//! Implementation of `ferrik db migrate` and `ferrik db rollback`.

use anyhow::{bail, Context, Result};
use ferrik_core::db;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::cli::{DbArgs, DbCommand};
use crate::commands::agent::resolve_database_url;
use crate::commands::serve::validate_project_root;
use crate::generators::metadata::{self, SchemaColumn, SchemaTable};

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

fn refresh_schema_from_database(root: &Path) -> Result<()> {
    let db_url = resolve_database_url(root)?;
    let rt = tokio::runtime::Runtime::new()?;
    let tables = rt.block_on(async {
        let conn = db::connect(&db_url)
            .await
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        let backend = conn.get_database_backend();
        let mut tables = Vec::new();

        match backend {
            DatabaseBackend::Sqlite => {
                let table_rows = conn
                    .query_all_raw(Statement::from_string(
                        backend,
                        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name != 'seaql_migrations' ORDER BY name",
                    ))
                    .await?;
                for row in table_rows {
                    let table_name: String = row.try_get("", "name")?;
                    let escaped = table_name.replace('"', "\"\"");
                    let col_rows = conn
                        .query_all_raw(Statement::from_string(
                            backend,
                            format!("PRAGMA table_info(\"{}\")", escaped),
                        ))
                        .await?;
                    let mut columns = Vec::new();
                    for col in col_rows {
                        let name: String = col.try_get("", "name")?;
                        let col_type: String = col.try_get("", "type").unwrap_or_default();
                        let notnull: i32 = col.try_get("", "notnull").unwrap_or(0);
                        let pk: i32 = col.try_get("", "pk").unwrap_or(0);
                        columns.push(SchemaColumn {
                            name,
                            r#type: col_type.to_lowercase(),
                            nullable: notnull == 0 && pk == 0,
                            primary_key: if pk > 0 { Some(true) } else { None },
                            foreign_key: None,
                        });
                    }
                    tables.push(SchemaTable {
                        name: table_name,
                        columns,
                    });
                }
            }
            DatabaseBackend::Postgres => {
                let table_rows = conn
                    .query_all_raw(Statement::from_string(
                        backend,
                        "SELECT table_name FROM information_schema.tables WHERE table_schema = 'public' AND table_type = 'BASE TABLE' AND table_name != 'seaql_migrations' ORDER BY table_name",
                    ))
                    .await?;
                for row in table_rows {
                    let table_name: String = row.try_get("", "table_name")?;
                    let col_rows = conn
                        .query_all_raw(Statement::from_sql_and_values(
                            backend,
                            "SELECT column_name, data_type, is_nullable FROM information_schema.columns WHERE table_schema = 'public' AND table_name = $1 ORDER BY ordinal_position",
                            [table_name.clone().into()],
                        ))
                        .await?;
                    let mut columns = Vec::new();
                    for col in col_rows {
                        let name: String = col.try_get("", "column_name")?;
                        let col_type: String = col.try_get("", "data_type").unwrap_or_default();
                        let is_nullable: String = col.try_get("", "is_nullable").unwrap_or_default();
                        columns.push(SchemaColumn {
                            name,
                            r#type: col_type.to_lowercase(),
                            nullable: is_nullable.eq_ignore_ascii_case("YES"),
                            primary_key: None,
                            foreign_key: None,
                        });
                    }
                    tables.push(SchemaTable {
                        name: table_name,
                        columns,
                    });
                }
            }
            DatabaseBackend::MySql => {
                let table_rows = conn
                    .query_all_raw(Statement::from_string(
                        backend,
                        "SELECT table_name FROM information_schema.tables WHERE table_schema = DATABASE() AND table_type = 'BASE TABLE' AND table_name != 'seaql_migrations' ORDER BY table_name",
                    ))
                    .await?;
                for row in table_rows {
                    let table_name: String = row.try_get("", "table_name")?;
                    let col_rows = conn
                        .query_all_raw(Statement::from_sql_and_values(
                            backend,
                            "SELECT column_name, data_type, is_nullable, column_key FROM information_schema.columns WHERE table_schema = DATABASE() AND table_name = ? ORDER BY ordinal_position",
                            [table_name.clone().into()],
                        ))
                        .await?;
                    let mut columns = Vec::new();
                    for col in col_rows {
                        let name: String = col.try_get("", "column_name")?;
                        let col_type: String = col.try_get("", "data_type").unwrap_or_default();
                        let is_nullable: String = col.try_get("", "is_nullable").unwrap_or_default();
                        let column_key: String = col.try_get("", "column_key").unwrap_or_default();
                        columns.push(SchemaColumn {
                            name,
                            r#type: col_type.to_lowercase(),
                            nullable: is_nullable.eq_ignore_ascii_case("YES"),
                            primary_key: if column_key == "PRI" { Some(true) } else { None },
                            foreign_key: None,
                        });
                    }
                    tables.push(SchemaTable {
                        name: table_name,
                        columns,
                    });
                }
            }
            _ => {}
        }
        Ok::<Vec<SchemaTable>, anyhow::Error>(tables)
    })?;

    let mut schema = metadata::load_schema(root)?;
    schema.tables = tables;
    metadata::save_schema(root, &schema)?;
    Ok(())
}

pub fn run(args: DbArgs, json_output: bool) -> Result<()> {
    match args.action {
        DbCommand::Migrate(p) => {
            let root = resolve_root(p.project_dir)?;
            let out_text = invoke_migrator(&root, "up", None)?;
            refresh_schema_from_database(&root)?;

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
            refresh_schema_from_database(&root)?;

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
                println!("Updated {}", payload.schema_path);
            }
            Ok(())
        }
    }
}
