//! Generator for `ferrik generate agent_auth`.

use anyhow::{bail, Result};
use chrono::Utc;
use std::fs;
use std::path::Path;

use crate::generators::metadata::{
    ensure_route_import, inject_before_marker, load_schema, register_mod, save_schema,
    upsert_manifest_routes_and_tools, write_generated_file, ManifestRoute, SchemaColumn,
    SchemaTable,
};
use crate::generators::model::detect_crate_name;

#[derive(Debug, Clone)]
pub struct GeneratedAgentAuth {
    pub files_created: Vec<String>,
    pub files_modified: Vec<String>,
}

/// Generates `AgentKey` model, migration, `HasAgentKeyStore` implementation,
/// `/ai/auth/token` & `/ai/auth/me` endpoints, and `tests/agent_auth_test.rs`.
pub fn generate(root: &Path, skip_tests: bool, force: bool) -> Result<GeneratedAgentAuth> {
    let mut files_created = Vec::new();
    let mut files_modified = Vec::new();

    let model_rel = "src/models/agent_key.rs";
    let schema_before = load_schema(root)?;
    let has_agent_keys_table = schema_before.tables.iter().any(|t| t.name == "agent_keys");
    if !force && (root.join(model_rel).exists() || has_agent_keys_table) {
        bail!(
            "agent_auth is already generated in this project (pass --force to overwrite source files)"
        );
    }

    // 1. Model: src/models/agent_key.rs
    write_generated_file(&root.join(model_rel), &render_agent_key_model_rs(), force)?;
    files_created.push(model_rel.to_string());

    register_mod(&root.join("src/models/mod.rs"), "agent_key")?;
    files_modified.push("src/models/mod.rs".to_string());

    // 2. Migration: migration/src/mYYYYMMDD_HHMMSS_create_agent_keys.rs (skip if already present)
    let migration_lib = root.join("migration/src/lib.rs");
    let migration_lib_text = fs::read_to_string(&migration_lib).unwrap_or_default();
    if !migration_lib_text.contains("_create_agent_keys") {
        let timestamp = Utc::now().format("%Y%m%d_%H%M%S").to_string();
        let migration_mod = format!("m{}_create_agent_keys", timestamp);
        let migration_rel = format!("migration/src/{}.rs", migration_mod);
        write_generated_file(
            &root.join(&migration_rel),
            &render_agent_keys_migration_rs(),
            force,
        )?;
        files_created.push(migration_rel);

        inject_before_marker(
            &migration_lib,
            "// ferrik:migration_mods",
            &format!("mod {};", migration_mod),
            &format!("mod {};", migration_mod),
        )?;
        inject_before_marker(
            &migration_lib,
            "// ferrik:migrations",
            &format!("{}::Migration", migration_mod),
            &format!("Box::new({}::Migration),", migration_mod),
        )?;
        files_modified.push("migration/src/lib.rs".to_string());
    }

    // 3. Auth store implementation: src/auth.rs + register in src/lib.rs
    let auth_rel = "src/auth.rs";
    write_generated_file(&root.join(auth_rel), &render_auth_rs(), force)?;
    files_created.push(auth_rel.to_string());

    inject_before_marker(
        &root.join("src/lib.rs"),
        "// ferrik:lib_mods",
        "pub mod auth;",
        "pub mod auth;",
    )?;
    files_modified.push("src/lib.rs".to_string());

    // 4. Controller: src/controllers/agent_auth_controller.rs
    let ctrl_rel = "src/controllers/agent_auth_controller.rs";
    write_generated_file(
        &root.join(ctrl_rel),
        &render_agent_auth_controller_rs(),
        force,
    )?;
    files_created.push(ctrl_rel.to_string());

    register_mod(
        &root.join("src/controllers/mod.rs"),
        "agent_auth_controller",
    )?;
    files_modified.push("src/controllers/mod.rs".to_string());

    // 5. Inject routes, auth schemes, and MCP key store in src/routes.rs
    let routes_rs = root.join("src/routes.rs");
    ensure_route_import(
        &routes_rs,
        &["axum::routing::post", "routing::{get, post}"],
        "use axum::routing::post;",
    )?;
    ensure_route_import(
        &routes_rs,
        &["HasAgentKeyStore"],
        "use ferrik::auth::HasAgentKeyStore;",
    )?;
    inject_before_marker(
        &routes_rs,
        "// ferrik:controller_imports",
        "controllers::agent_auth_controller;",
        "use crate::controllers::agent_auth_controller;",
    )?;
    inject_before_marker(
        &routes_rs,
        "// ferrik:manifest",
        "oauth2_client_credentials",
        "manifest = manifest.with_auth_schemes(vec![\"bearer\".into(), \"api_key\".into(), \"oauth2_client_credentials\".into()]);",
    )?;
    inject_before_marker(
        &routes_rs,
        "// ferrik:mcp",
        "with_key_store",
        "mcp_server = mcp_server.with_key_store(state.agent_key_store());",
    )?;
    inject_before_marker(
        &routes_rs,
        "// ferrik:routes",
        ".route(\"/ai/auth/token\"",
        "router = router\n        .route(\"/ai/auth/token\", post(agent_auth_controller::token))\n        .route(\"/ai/auth/me\", get(agent_auth_controller::me));",
    )?;
    files_modified.push("src/routes.rs".to_string());

    // 6. Update .ferrik/schema.json and .ferrik/manifest.json
    let mut schema = load_schema(root)?;
    if !schema.tables.iter().any(|t| t.name == "agent_keys") {
        schema.tables.push(SchemaTable {
            name: "agent_keys".to_string(),
            columns: vec![
                SchemaColumn {
                    name: "id".into(),
                    r#type: "integer".into(),
                    nullable: false,
                    primary_key: Some(true),
                    foreign_key: None,
                },
                SchemaColumn {
                    name: "name".into(),
                    r#type: "string".into(),
                    nullable: false,
                    primary_key: None,
                    foreign_key: None,
                },
                SchemaColumn {
                    name: "key_hash".into(),
                    r#type: "string".into(),
                    nullable: false,
                    primary_key: None,
                    foreign_key: None,
                },
                SchemaColumn {
                    name: "scopes".into(),
                    r#type: "string".into(),
                    nullable: false,
                    primary_key: None,
                    foreign_key: None,
                },
                SchemaColumn {
                    name: "last_used_at".into(),
                    r#type: "datetime".into(),
                    nullable: true,
                    primary_key: None,
                    foreign_key: None,
                },
                SchemaColumn {
                    name: "revoked_at".into(),
                    r#type: "datetime".into(),
                    nullable: true,
                    primary_key: None,
                    foreign_key: None,
                },
            ],
        });
        save_schema(root, &schema)?;
    }
    files_modified.push(".ferrik/schema.json".to_string());

    upsert_manifest_routes_and_tools(
        root,
        vec![
            ManifestRoute {
                method: "POST".into(),
                path: "/ai/auth/token".into(),
                controller: "agent_auth_controller::token".into(),
                formats: vec!["json".into()],
            },
            ManifestRoute {
                method: "GET".into(),
                path: "/ai/auth/me".into(),
                controller: "agent_auth_controller::me".into(),
                formats: vec!["json".into(), "ai".into()],
            },
        ],
        Vec::new(),
    )?;
    files_modified.push(".ferrik/manifest.json".to_string());

    // 7. Generate tests/agent_auth_test.rs unless --skip-tests
    if !skip_tests {
        let app_crate = detect_crate_name(root)?;
        let test_rel = "tests/agent_auth_test.rs";
        fs::write(root.join(test_rel), render_agent_auth_test_rs(&app_crate))?;
        files_created.push(test_rel.to_string());
    }

    Ok(GeneratedAgentAuth {
        files_created,
        files_modified,
    })
}

fn render_agent_key_model_rs() -> String {
    r#"//! SeaORM entity for scoped AI Agent API keys (`agent_keys`).

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "agent_keys")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub name: String,
    #[sea_orm(unique)]
    pub key_hash: String,
    pub scopes: String,
    pub last_used_at: Option<DateTimeWithTimeZone>,
    pub revoked_at: Option<DateTimeWithTimeZone>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
"#
    .to_string()
}

fn render_agent_keys_migration_rs() -> String {
    r#"use sea_orm_migration::{prelude::*, schema::*};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(AgentKeys::Table)
                    .if_not_exists()
                    .col(pk_auto(AgentKeys::Id))
                    .col(string(AgentKeys::Name))
                    .col(string_uniq(AgentKeys::KeyHash))
                    .col(string(AgentKeys::Scopes))
                    .col(timestamp_with_time_zone_null(AgentKeys::LastUsedAt))
                    .col(timestamp_with_time_zone_null(AgentKeys::RevokedAt))
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(AgentKeys::Table).to_owned())
            .await
    }
}

#[derive(DeriveIden)]
enum AgentKeys {
    Table,
    Id,
    Name,
    KeyHash,
    Scopes,
    LastUsedAt,
    RevokedAt,
}
"#
    .to_string()
}

fn render_auth_rs() -> String {
    r#"//! SeaORM-backed `AgentKeyStore` implementation for `AuthActor` extraction.

use ferrik::prelude::*;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, IntoActiveModel, QueryFilter, Set};
use std::sync::Arc;

use crate::models::agent_key::{Column, Entity};
use crate::AppState;

pub struct DbAgentKeyStore {
    db: DatabaseConnection,
}

#[async_trait]
impl AgentKeyStore for DbAgentKeyStore {
    async fn resolve_by_hash(&self, key_hash: &str) -> Result<Option<AgentPrincipal>, AppError> {
        let Some(record) = Entity::find()
            .filter(Column::KeyHash.eq(key_hash))
            .filter(Column::RevokedAt.is_null())
            .one(&self.db)
            .await?
        else {
            return Ok(None);
        };

        let principal = AgentPrincipal {
            agent_id: record.id,
            name: record.name.clone(),
            scopes: parse_scopes(&record.scopes),
        };

        let mut active = record.into_active_model();
        active.last_used_at = Set(Some(chrono::Utc::now().fixed_offset()));
        let _ = active.update(&self.db).await;

        Ok(Some(principal))
    }
}

impl HasAgentKeyStore for AppState {
    fn agent_key_store(&self) -> Arc<dyn AgentKeyStore> {
        Arc::new(DbAgentKeyStore {
            db: self.db.clone(),
        })
    }
}
"#
    .to_string()
}

fn render_agent_auth_controller_rs() -> String {
    r#"//! Agent authentication endpoints (`POST /ai/auth/token` and `GET /ai/auth/me`).

use axum::extract::State;
use axum::Json;
use ferrik::prelude::*;

use crate::AppState;

/// OAuth2 Client Credentials handshake: exchanges an active Agent API key (`client_secret`)
/// for a bearer token response.
pub async fn token(
    State(state): State<AppState>,
    Json(req): Json<OAuthTokenRequest>,
) -> Result<Json<OAuthTokenResponse>, FormattedError> {
    if req.grant_type != "client_credentials" {
        return Err(
            AppError::BadRequest("Unsupported grant_type; expected 'client_credentials'".into())
                .with_format(ResponseFormat::Json),
        );
    }

    let hash = hash_agent_key(&req.client_secret);
    let principal = state
        .agent_key_store()
        .resolve_by_hash(&hash)
        .await
        .map_err(|e| e.with_format(ResponseFormat::Json))?
        .ok_or_else(|| {
            AppError::Unauthorized("Invalid or revoked agent credentials".into())
                .with_format(ResponseFormat::Json)
        })?;

    if req.client_id.trim() != principal.name {
        return Err(
            AppError::Unauthorized("Invalid client_id for agent credentials".into())
                .with_format(ResponseFormat::Json),
        );
    }

    Ok(Json(OAuthTokenResponse {
        access_token: req.client_secret,
        token_type: "Bearer".to_string(),
        scope: principal.scopes.join(" "),
        expires_in: 3600,
    }))
}

/// Protected endpoint verifying `AuthActor` extraction and `agent:read` scope enforcement.
pub async fn me(
    actor: AuthActor,
    Format(format): Format,
) -> Result<ActionResponse<AuthActor>, FormattedError> {
    actor
        .require_scope("agent:read")
        .map_err(|e| e.with_format(format))?;

    Ok(ActionResponse::new(format, actor)
        .with_title("Authenticated Agent")
        .with_canonical_url("/ai/auth/me"))
}
"#
    .to_string()
}

fn render_agent_auth_test_rs(app_crate: &str) -> String {
    format!(
        r#"//! Auto-generated integration tests for Agent API Key authentication (200, 401, 403).

use ferrik::axum::http::StatusCode;
use ferrik::config::AppConfig;
use ferrik::prelude::generate_agent_key;
use ferrik::testing::TestApp;
use migration::{{Migrator, MigratorTrait}};
use sea_orm::{{ActiveModelTrait, Set}};
use serde_json::Value;

async fn spawn_app() -> TestApp {{
    TestApp::spawn_with(|db| async move {{
        Migrator::up(&db, None).await.expect("migrations failed");
        {app}::build_router(db, AppConfig::default())
    }})
    .await
}}

#[tokio::test]
async fn agent_auth_enforces_200_401_and_403() {{
    let app = spawn_app().await;

    let (read_key, read_hash) = generate_agent_key();
    let (limited_key, limited_hash) = generate_agent_key();
    let (revoked_key, revoked_hash) = generate_agent_key();

    {app}::models::agent_key::ActiveModel {{
        name: Set("reader-agent".into()),
        key_hash: Set(read_hash),
        scopes: Set("agent:read,posts:read".into()),
        ..Default::default()
    }}
    .insert(app.db())
    .await
    .unwrap();

    {app}::models::agent_key::ActiveModel {{
        name: Set("limited-agent".into()),
        key_hash: Set(limited_hash),
        scopes: Set("posts:read".into()),
        ..Default::default()
    }}
    .insert(app.db())
    .await
    .unwrap();

    {app}::models::agent_key::ActiveModel {{
        name: Set("revoked-agent".into()),
        key_hash: Set(revoked_hash),
        scopes: Set("agent:read".into()),
        revoked_at: Set(Some(chrono::Utc::now().fixed_offset())),
        ..Default::default()
    }}
    .insert(app.db())
    .await
    .unwrap();

    // Missing key -> 401
    app.get_json("/ai/auth/me")
        .await
        .assert_status(StatusCode::UNAUTHORIZED);

    // Revoked key -> 401
    app.as_agent(&["agent:read"])
        .with_api_key(&revoked_key)
        .get_ai("/ai/auth/me")
        .await
        .assert_status(StatusCode::UNAUTHORIZED);

    // Valid key without required scope -> 403
    app.as_agent(&["posts:read"])
        .with_api_key(&limited_key)
        .get_ai("/ai/auth/me")
        .await
        .assert_status(StatusCode::FORBIDDEN);

    // Valid key with required scope -> 200
    app.as_agent(&["agent:read"])
        .with_api_key(&read_key)
        .get_ai("/ai/auth/me")
        .await
        .assert_ok()
        .assert_contains("reader-agent");

    // OAuth2 Client Credentials handshake -> 200
    let token_resp: Value = app
        .post_json(
            "/ai/auth/token",
            &serde_json::json!({{
                "grant_type": "client_credentials",
                "client_id": "reader-agent",
                "client_secret": read_key
            }}),
        )
        .await
        .assert_ok()
        .json();
    assert_eq!(token_resp["token_type"], "Bearer");
    assert!(token_resp["scope"].as_str().unwrap().contains("agent:read"));

    // Mismatched client_id -> 401
    app.post_json(
        "/ai/auth/token",
        &serde_json::json!({{
            "grant_type": "client_credentials",
            "client_id": "wrong-agent",
            "client_secret": read_key
        }}),
    )
    .await
    .assert_status(StatusCode::UNAUTHORIZED);

    // Unauthenticated /mcp call -> JSON-RPC -32001
    let unauth_mcp: Value = app
        .post_json(
            "/mcp",
            &serde_json::json!({{
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/list",
                "params": {{}}
            }}),
        )
        .await
        .assert_ok()
        .json();
    assert_eq!(unauth_mcp["error"]["code"], -32001);
}}
"#,
        app = app_crate
    )
}
