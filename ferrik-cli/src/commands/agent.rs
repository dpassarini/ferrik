//! Implementation of `ferrik agent:create-key` and `ferrik agent:revoke-key`.

use anyhow::{bail, Context, Result};
use chrono::{Duration, Utc};
use ferrik_core::auth::{agent_key_prefix, generate_agent_key};
use ferrik_core::config::DatabaseConfig;
use ferrik_core::db;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, Value as SeaValue};
use serde::Serialize;
use std::path::{Path, PathBuf};

use crate::cli::{AgentCreateKeyArgs, AgentRevokeKeyArgs};
use crate::commands::serve::validate_project_root;

#[derive(Debug, Serialize)]
pub struct CreateKeyOutput {
    pub status: &'static str,
    pub command: &'static str,
    pub id: i64,
    pub name: String,
    pub key_prefix: String,
    pub scopes: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    pub api_key: String,
}

#[derive(Debug, Serialize)]
pub struct RevokeKeyOutput {
    pub status: &'static str,
    pub command: &'static str,
    pub id: i32,
    pub revoked_at: String,
}

pub(crate) fn resolve_database_url(root: &Path) -> Result<String> {
    let env_path = root.join(".env");
    if env_path.exists() {
        if let Ok(content) = std::fs::read_to_string(&env_path) {
            for line in content.lines() {
                if let Some(val) = line.trim().strip_prefix("DATABASE_URL=") {
                    let trimmed = val.trim().trim_matches('"').trim_matches('\'');
                    if !trimmed.is_empty() {
                        return Ok(resolve_relative_sqlite_url(root, trimmed));
                    }
                }
            }
        }
    }
    let cfg = DatabaseConfig::load_from_path(&root.join("config/database.toml"))
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    Ok(resolve_relative_sqlite_url(root, &cfg.url))
}

fn resolve_relative_sqlite_url(root: &Path, url: &str) -> String {
    if let Some(rest) = url.strip_prefix("sqlite://") {
        let (path_part, query) = match rest.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (rest, None),
        };
        if !path_part.is_empty() && path_part != ":memory:" && !Path::new(path_part).is_absolute() {
            let abs = root.join(path_part);
            return match query {
                Some(q) => format!("sqlite://{}?{}", abs.display(), q),
                None => format!("sqlite://{}", abs.display()),
            };
        }
    }
    url.to_string()
}

fn resolve_root(project_dir: Option<PathBuf>) -> Result<PathBuf> {
    let root = match project_dir {
        Some(dir) => dir,
        None => std::env::current_dir().context("Failed to determine current directory")?,
    };
    validate_project_root(&root)?;
    Ok(root)
}

/// Executes `ferrik agent:create-key --name <name> --scopes <scopes> [--expires-in-days <N>]`.
pub fn create_key(args: AgentCreateKeyArgs, json_output: bool) -> Result<()> {
    if args.expires_in_days == Some(0) {
        bail!("--expires-in-days must be greater than 0");
    }
    let root = resolve_root(args.project_dir)?;
    let db_url = resolve_database_url(&root)?;
    let (raw_key, key_hash) = generate_agent_key();
    let prefix = agent_key_prefix(&raw_key);
    let expires_dt = args
        .expires_in_days
        .map(|days| (Utc::now() + Duration::days(i64::from(days))).fixed_offset());
    let expires_str = expires_dt.map(|dt| dt.to_rfc3339());

    let rt = tokio::runtime::Runtime::new()?;
    let id = rt.block_on(async {
        let conn = db::connect(&db_url)
            .await
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        let backend = conn.get_database_backend();
        let expires_val: SeaValue = match expires_dt {
            Some(dt) => dt.into(),
            None => SeaValue::ChronoDateTimeWithTimeZone(None),
        };
        let values = [
            args.name.clone().into(),
            prefix.clone().into(),
            key_hash.clone().into(),
            args.scopes.clone().into(),
            expires_val,
        ];
        let id = match backend {
            DatabaseBackend::Postgres => {
                let stmt = Statement::from_sql_and_values(
                    backend,
                    "INSERT INTO agent_keys (name, key_prefix, key_hash, scopes, expires_at) VALUES ($1, $2, $3, $4, $5) RETURNING id",
                    values,
                );
                let row = conn
                    .query_one_raw(stmt)
                    .await
                    .context("Failed to insert into agent_keys (did you run `ferrik generate agent_auth` and `ferrik db migrate`?)")?
                    .context("INSERT INTO agent_keys RETURNING id returned no row")?;
                let id_i32: i32 = row.try_get("", "id")?;
                i64::from(id_i32)
            }
            _ => {
                let stmt = Statement::from_sql_and_values(
                    backend,
                    "INSERT INTO agent_keys (name, key_prefix, key_hash, scopes, expires_at) VALUES (?, ?, ?, ?, ?)",
                    values,
                );
                let res = conn
                    .execute_raw(stmt)
                    .await
                    .context("Failed to insert into agent_keys (did you run `ferrik generate agent_auth` and `ferrik db migrate`?)")?;
                res.last_insert_id() as i64
            }
        };
        Ok::<i64, anyhow::Error>(id)
    })?;

    let out = CreateKeyOutput {
        status: "ok",
        command: "agent:create-key",
        id,
        name: args.name,
        key_prefix: prefix,
        scopes: args.scopes,
        expires_at: expires_str,
        api_key: raw_key,
    };

    if json_output {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!(
            "Created Agent API key '{}' (id: {}, prefix: {})",
            out.name, out.id, out.key_prefix
        );
        println!("  Scopes:  {}", out.scopes);
        if let Some(exp) = &out.expires_at {
            println!("  Expires: {}", exp);
        }
        println!("  API Key: {}  (store securely — shown once)", out.api_key);
    }
    Ok(())
}

/// Executes `ferrik agent:revoke-key <id>`.
pub fn revoke_key(args: AgentRevokeKeyArgs, json_output: bool) -> Result<()> {
    let root = resolve_root(args.project_dir)?;
    let db_url = resolve_database_url(&root)?;
    let now_dt = Utc::now().fixed_offset();
    let now = now_dt.to_rfc3339();

    let rt = tokio::runtime::Runtime::new()?;
    let affected = rt.block_on(async {
        let conn = db::connect(&db_url)
            .await
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        let backend = conn.get_database_backend();
        let sql = match backend {
            DatabaseBackend::Postgres => {
                "UPDATE agent_keys SET revoked_at = $1 WHERE id = $2 AND revoked_at IS NULL"
            }
            _ => "UPDATE agent_keys SET revoked_at = ? WHERE id = ? AND revoked_at IS NULL",
        };
        let stmt = Statement::from_sql_and_values(backend, sql, [now_dt.into(), args.id.into()]);
        let res = conn
            .execute_raw(stmt)
            .await
            .context("Failed to revoke key in agent_keys")?;
        Ok::<u64, anyhow::Error>(res.rows_affected())
    })?;

    if affected == 0 {
        bail!("Active agent key with id {} was not found", args.id);
    }

    let out = RevokeKeyOutput {
        status: "ok",
        command: "agent:revoke-key",
        id: args.id,
        revoked_at: now,
    };

    if json_output {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!("Revoked Agent API key id {} at {}", out.id, out.revoked_at);
    }
    Ok(())
}
