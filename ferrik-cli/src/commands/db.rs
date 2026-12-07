//! Implementation of `ferrik db migrate` and `ferrik db rollback`.

use anyhow::{bail, Context, Result};
use ferrik_core::db;
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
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

async fn introspect_tables(conn: &DatabaseConnection) -> Result<Vec<SchemaTable>> {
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

                let fk_rows = conn
                    .query_all_raw(Statement::from_string(
                        backend,
                        format!("PRAGMA foreign_key_list(\"{}\")", escaped),
                    ))
                    .await?;
                let mut fk_map: HashMap<String, String> = HashMap::new();
                for fk in fk_rows {
                    let from_col: String = fk.try_get("", "from")?;
                    let ref_table: String = fk.try_get("", "table")?;
                    let ref_col: String = fk
                        .try_get::<Option<String>>("", "to")
                        .ok()
                        .flatten()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "id".to_string());
                    fk_map.insert(from_col, format!("{}({})", ref_table, ref_col));
                }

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
                    let foreign_key = fk_map.get(&name).cloned();
                    columns.push(SchemaColumn {
                        name,
                        r#type: col_type.to_lowercase(),
                        nullable: notnull == 0 && pk == 0,
                        primary_key: if pk > 0 { Some(true) } else { None },
                        foreign_key,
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

                let pk_rows = conn
                    .query_all_raw(Statement::from_sql_and_values(
                        backend,
                        "SELECT kcu.column_name \
                         FROM information_schema.table_constraints tc \
                         JOIN information_schema.key_column_usage kcu \
                           ON tc.constraint_name = kcu.constraint_name \
                          AND tc.table_schema = kcu.table_schema \
                         WHERE tc.constraint_type = 'PRIMARY KEY' \
                           AND tc.table_schema = 'public' \
                           AND tc.table_name = $1",
                        [table_name.clone().into()],
                    ))
                    .await?;
                let mut pk_cols: HashSet<String> = HashSet::new();
                for pk in pk_rows {
                    if let Ok(col_name) = pk.try_get::<String>("", "column_name") {
                        pk_cols.insert(col_name);
                    }
                }

                let fk_rows = conn
                    .query_all_raw(Statement::from_sql_and_values(
                        backend,
                        "SELECT kcu.column_name, \
                                ccu.table_name AS foreign_table_name, \
                                ccu.column_name AS foreign_column_name \
                         FROM information_schema.table_constraints tc \
                         JOIN information_schema.key_column_usage kcu \
                           ON tc.constraint_name = kcu.constraint_name \
                          AND tc.table_schema = kcu.table_schema \
                         JOIN information_schema.constraint_column_usage ccu \
                           ON ccu.constraint_name = tc.constraint_name \
                          AND ccu.table_schema = tc.table_schema \
                         WHERE tc.constraint_type = 'FOREIGN KEY' \
                           AND tc.table_schema = 'public' \
                           AND tc.table_name = $1",
                        [table_name.clone().into()],
                    ))
                    .await?;
                let mut fk_map: HashMap<String, String> = HashMap::new();
                for fk in fk_rows {
                    if let (Ok(col_name), Ok(ref_table), Ok(ref_col)) = (
                        fk.try_get::<String>("", "column_name"),
                        fk.try_get::<String>("", "foreign_table_name"),
                        fk.try_get::<String>("", "foreign_column_name"),
                    ) {
                        fk_map.insert(col_name, format!("{}({})", ref_table, ref_col));
                    }
                }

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
                    let is_pk = pk_cols.contains(&name);
                    let foreign_key = fk_map.get(&name).cloned();
                    columns.push(SchemaColumn {
                        name,
                        r#type: col_type.to_lowercase(),
                        nullable: is_nullable.eq_ignore_ascii_case("YES") && !is_pk,
                        primary_key: if is_pk { Some(true) } else { None },
                        foreign_key,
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

                let fk_rows = conn
                    .query_all_raw(Statement::from_sql_and_values(
                        backend,
                        "SELECT column_name, referenced_table_name, referenced_column_name \
                         FROM information_schema.key_column_usage \
                         WHERE table_schema = DATABASE() \
                           AND table_name = ? \
                           AND referenced_table_name IS NOT NULL",
                        [table_name.clone().into()],
                    ))
                    .await?;
                let mut fk_map: HashMap<String, String> = HashMap::new();
                for fk in fk_rows {
                    if let (Ok(col_name), Ok(ref_table), Ok(ref_col)) = (
                        fk.try_get::<String>("", "column_name"),
                        fk.try_get::<String>("", "referenced_table_name"),
                        fk.try_get::<String>("", "referenced_column_name"),
                    ) {
                        fk_map.insert(col_name, format!("{}({})", ref_table, ref_col));
                    }
                }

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
                    let foreign_key = fk_map.get(&name).cloned();
                    columns.push(SchemaColumn {
                        name,
                        r#type: col_type.to_lowercase(),
                        nullable: is_nullable.eq_ignore_ascii_case("YES"),
                        primary_key: if column_key == "PRI" { Some(true) } else { None },
                        foreign_key,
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
    Ok(tables)
}

fn refresh_schema_from_database(root: &Path) -> Result<()> {
    let db_url = resolve_database_url(root)?;
    let rt = tokio::runtime::Runtime::new()?;
    let tables = rt.block_on(async {
        let conn = db::connect(&db_url)
            .await
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        introspect_tables(&conn).await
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn introspects_sqlite_tables_primary_keys_and_foreign_keys() {
        let conn = db::connect("sqlite::memory:").await.unwrap();
        let backend = conn.get_database_backend();

        conn.execute_raw(Statement::from_string(
            backend,
            "CREATE TABLE seaql_migrations (version TEXT PRIMARY KEY)",
        ))
        .await
        .unwrap();
        conn.execute_raw(Statement::from_string(
            backend,
            "CREATE TABLE users (id INTEGER PRIMARY KEY AUTOINCREMENT, email TEXT NOT NULL, bio TEXT)",
        ))
        .await
        .unwrap();
        conn.execute_raw(Statement::from_string(
            backend,
            "CREATE TABLE posts (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL, user_id INTEGER NOT NULL REFERENCES users(id))",
        ))
        .await
        .unwrap();

        let tables = introspect_tables(&conn).await.unwrap();
        assert_eq!(tables.len(), 2);
        assert_eq!(tables[0].name, "posts");
        assert_eq!(tables[1].name, "users");

        let posts = &tables[0];
        let id_col = posts.columns.iter().find(|c| c.name == "id").unwrap();
        assert_eq!(id_col.primary_key, Some(true));
        assert!(!id_col.nullable);
        assert_eq!(id_col.foreign_key, None);

        let user_id_col = posts.columns.iter().find(|c| c.name == "user_id").unwrap();
        assert_eq!(user_id_col.primary_key, None);
        assert!(!user_id_col.nullable);
        assert_eq!(user_id_col.foreign_key.as_deref(), Some("users(id)"));

        let users = &tables[1];
        let bio_col = users.columns.iter().find(|c| c.name == "bio").unwrap();
        assert!(bio_col.nullable);
        assert_eq!(bio_col.primary_key, None);
    }

    #[tokio::test]
    async fn introspects_postgres_tables_primary_keys_and_foreign_keys() {
        use sea_orm::{MockDatabase, Value};
        use std::collections::BTreeMap;

        let table_row = BTreeMap::from([("table_name", Value::from("posts"))]);
        let pk_row = BTreeMap::from([("column_name", Value::from("id"))]);
        let fk_row = BTreeMap::from([
            ("column_name", Value::from("user_id")),
            ("foreign_table_name", Value::from("users")),
            ("foreign_column_name", Value::from("id")),
        ]);
        let col_rows = vec![
            BTreeMap::from([
                ("column_name", Value::from("id")),
                ("data_type", Value::from("INTEGER")),
                ("is_nullable", Value::from("NO")),
            ]),
            BTreeMap::from([
                ("column_name", Value::from("title")),
                ("data_type", Value::from("CHARACTER VARYING")),
                ("is_nullable", Value::from("YES")),
            ]),
            BTreeMap::from([
                ("column_name", Value::from("user_id")),
                ("data_type", Value::from("INTEGER")),
                ("is_nullable", Value::from("NO")),
            ]),
        ];

        let conn = MockDatabase::new(DatabaseBackend::Postgres)
            .append_query_results([vec![table_row]])
            .append_query_results([vec![pk_row]])
            .append_query_results([vec![fk_row]])
            .append_query_results([col_rows])
            .into_connection();

        let tables = introspect_tables(&conn).await.unwrap();
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].name, "posts");

        let id_col = tables[0].columns.iter().find(|c| c.name == "id").unwrap();
        assert_eq!(id_col.primary_key, Some(true));
        assert!(!id_col.nullable);
        assert_eq!(id_col.foreign_key, None);

        let title_col = tables[0].columns.iter().find(|c| c.name == "title").unwrap();
        assert_eq!(title_col.r#type, "character varying");
        assert!(title_col.nullable);
        assert_eq!(title_col.primary_key, None);

        let user_id_col = tables[0]
            .columns
            .iter()
            .find(|c| c.name == "user_id")
            .unwrap();
        assert_eq!(user_id_col.primary_key, None);
        assert!(!user_id_col.nullable);
        assert_eq!(user_id_col.foreign_key.as_deref(), Some("users(id)"));
    }

    #[tokio::test]
    async fn introspects_mysql_tables_primary_keys_and_foreign_keys() {
        use sea_orm::{MockDatabase, Value};
        use std::collections::BTreeMap;

        let table_row = BTreeMap::from([("table_name", Value::from("posts"))]);
        let fk_row = BTreeMap::from([
            ("column_name", Value::from("user_id")),
            ("referenced_table_name", Value::from("users")),
            ("referenced_column_name", Value::from("id")),
        ]);
        let col_rows = vec![
            BTreeMap::from([
                ("column_name", Value::from("id")),
                ("data_type", Value::from("INT")),
                ("is_nullable", Value::from("NO")),
                ("column_key", Value::from("PRI")),
            ]),
            BTreeMap::from([
                ("column_name", Value::from("user_id")),
                ("data_type", Value::from("INT")),
                ("is_nullable", Value::from("NO")),
                ("column_key", Value::from("MUL")),
            ]),
        ];

        let conn = MockDatabase::new(DatabaseBackend::MySql)
            .append_query_results([vec![table_row]])
            .append_query_results([vec![fk_row]])
            .append_query_results([col_rows])
            .into_connection();

        let tables = introspect_tables(&conn).await.unwrap();
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].name, "posts");

        let id_col = tables[0].columns.iter().find(|c| c.name == "id").unwrap();
        assert_eq!(id_col.primary_key, Some(true));
        assert!(!id_col.nullable);

        let user_id_col = tables[0]
            .columns
            .iter()
            .find(|c| c.name == "user_id")
            .unwrap();
        assert_eq!(user_id_col.primary_key, None);
        assert_eq!(user_id_col.foreign_key.as_deref(), Some("users(id)"));
    }
}
