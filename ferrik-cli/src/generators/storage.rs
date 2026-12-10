//! Generator for `ferrik generate storage`.
//!
//! Scaffolds ActiveStorage-inspired database migrations (`storage_blobs` &
//! `storage_attachments`), mounts `/storage/*` routes, updates `.ferrik/schema.json`
//! and `.ferrik/manifest.json`, and creates `tests/storage_test.rs`.

use anyhow::{bail, Result};
use chrono::Utc;
use std::fs;
use std::path::Path;

use crate::generators::metadata::{
    inject_before_marker, load_schema, save_schema, upsert_manifest_routes_and_tools,
    write_generated_file, ManifestRoute, SchemaColumn, SchemaTable,
};
use crate::generators::model::detect_crate_name;
use crate::templates;

#[derive(Debug, Clone)]
pub struct GeneratedStorage {
    pub files_created: Vec<String>,
    pub files_modified: Vec<String>,
}

/// Generates ActiveStorage migrations, mounts `ferrik::storage::storage_router()`,
/// ensures `config/storage.toml` exists, and creates `tests/storage_test.rs`.
pub fn generate(root: &Path, skip_tests: bool, force: bool) -> Result<GeneratedStorage> {
    let mut files_created = Vec::new();
    let mut files_modified = Vec::new();

    let schema_before = load_schema(root)?;
    let has_storage_blobs = schema_before
        .tables
        .iter()
        .any(|t| t.name == "storage_blobs");
    if !force && has_storage_blobs {
        bail!(
            "storage is already generated in this project (pass --force to overwrite generated files)"
        );
    }

    // 1. Ensure config/storage.toml exists
    let config_rel = "config/storage.toml";
    let config_path = root.join(config_rel);
    if !config_path.exists() || force {
        write_generated_file(&config_path, &templates::storage_toml(), force)?;
        files_created.push(config_rel.to_string());
    }

    // 2. Migration: migration/src/mYYYYMMDD_HHMMSS_create_storage_tables.rs
    let migration_lib = root.join("migration/src/lib.rs");
    let migration_lib_text = fs::read_to_string(&migration_lib).unwrap_or_default();
    if !migration_lib_text.contains("_create_storage_tables") {
        let timestamp = Utc::now().format("%Y%m%d_%H%M%S").to_string();
        let migration_mod = format!("m{}_create_storage_tables", timestamp);
        let migration_rel = format!("migration/src/{}.rs", migration_mod);
        write_generated_file(
            &root.join(&migration_rel),
            &render_storage_migration_rs(),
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

    // 3. Mount `ferrik::storage::storage_router()` in src/routes.rs
    let routes_rs = root.join("src/routes.rs");
    let route_snippet = "    router = router.merge(ferrik::storage::storage_router().layer(DefaultBodyLimit::max(state.storage.max_file_size_bytes())));";
    inject_before_marker(
        &routes_rs,
        "// ferrik:routes",
        "ferrik::storage::storage_router()",
        route_snippet,
    )?;
    files_modified.push("src/routes.rs".to_string());

    // 4. Update .ferrik/schema.json
    let mut schema = load_schema(root)?;
    let col =
        |name: &str, ty: &str, nullable: bool, pk: Option<bool>, fk: Option<&str>| SchemaColumn {
            name: name.to_string(),
            r#type: ty.to_string(),
            nullable,
            primary_key: pk,
            foreign_key: fk.map(str::to_string),
        };
    let blobs_table = SchemaTable {
        name: "storage_blobs".to_string(),
        columns: vec![
            col("id", "bigint", false, Some(true), None),
            col("key", "string", false, None, None),
            col("filename", "string", false, None, None),
            col("content_type", "string", false, None, None),
            col("service_name", "string", false, None, None),
            col("byte_size", "bigint", false, None, None),
            col("checksum", "string", false, None, None),
            col("metadata", "text", true, None, None),
            col("created_at", "datetime", false, None, None),
        ],
    };
    let attachments_table = SchemaTable {
        name: "storage_attachments".to_string(),
        columns: vec![
            col("id", "bigint", false, Some(true), None),
            col("name", "string", false, None, None),
            col("record_type", "string", false, None, None),
            col("record_id", "string", false, None, None),
            col("blob_id", "bigint", false, None, Some("storage_blobs.id")),
            col("created_at", "datetime", false, None, None),
        ],
    };

    for table in [blobs_table, attachments_table] {
        if let Some(existing) = schema.tables.iter_mut().find(|t| t.name == table.name) {
            *existing = table;
        } else {
            schema.tables.push(table);
        }
    }
    save_schema(root, &schema)?;
    files_modified.push(".ferrik/schema.json".to_string());

    // 5. Update .ferrik/manifest.json
    upsert_manifest_routes_and_tools(
        root,
        vec![
            ManifestRoute {
                method: "POST".to_string(),
                path: "/storage/blobs".to_string(),
                controller: "ferrik::storage::upload_blob".to_string(),
                formats: vec!["json".to_string()],
            },
            ManifestRoute {
                method: "GET".to_string(),
                path: "/storage/blobs/{key}".to_string(),
                controller: "ferrik::storage::download_blob".to_string(),
                formats: vec!["binary".to_string()],
            },
            ManifestRoute {
                method: "GET".to_string(),
                path: "/storage/blobs/{key}/url".to_string(),
                controller: "ferrik::storage::signed_url".to_string(),
                formats: vec!["json".to_string()],
            },
            ManifestRoute {
                method: "DELETE".to_string(),
                path: "/storage/blobs/{key}".to_string(),
                controller: "ferrik::storage::delete_blob".to_string(),
                formats: vec!["json".to_string()],
            },
            ManifestRoute {
                method: "POST".to_string(),
                path: "/storage/direct_uploads".to_string(),
                controller: "ferrik::storage::create_direct_upload".to_string(),
                formats: vec!["json".to_string()],
            },
            ManifestRoute {
                method: "PUT".to_string(),
                path: "/storage/disk/{token}".to_string(),
                controller: "ferrik::storage::disk_signed_upload".to_string(),
                formats: vec!["binary".to_string()],
            },
            ManifestRoute {
                method: "GET".to_string(),
                path: "/storage/disk/{token}".to_string(),
                controller: "ferrik::storage::disk_signed_download".to_string(),
                formats: vec!["binary".to_string()],
            },
        ],
        vec![],
    )?;
    files_modified.push(".ferrik/manifest.json".to_string());

    // 6. Generate tests/storage_test.rs
    if !skip_tests {
        let app_crate = detect_crate_name(root)?;
        let test_rel = "tests/storage_test.rs";
        write_generated_file(
            &root.join(test_rel),
            &render_storage_test_rs(&app_crate),
            force,
        )?;
        files_created.push(test_rel.to_string());
    }

    Ok(GeneratedStorage {
        files_created,
        files_modified,
    })
}

fn render_storage_migration_rs() -> String {
    r#"use sea_orm_migration::{prelude::*, schema::*};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(StorageBlobs::Table)
                    .if_not_exists()
                    .col(pk_auto(StorageBlobs::Id))
                    .col(string_uniq(StorageBlobs::Key))
                    .col(string(StorageBlobs::Filename))
                    .col(string(StorageBlobs::ContentType))
                    .col(string(StorageBlobs::ServiceName))
                    .col(big_integer(StorageBlobs::ByteSize))
                    .col(string(StorageBlobs::Checksum))
                    .col(text_null(StorageBlobs::Metadata))
                    .col(timestamp_with_time_zone(StorageBlobs::CreatedAt))
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(StorageAttachments::Table)
                    .if_not_exists()
                    .col(pk_auto(StorageAttachments::Id))
                    .col(string(StorageAttachments::Name))
                    .col(string(StorageAttachments::RecordType))
                    .col(string(StorageAttachments::RecordId))
                    .col(big_integer(StorageAttachments::BlobId))
                    .col(timestamp_with_time_zone(StorageAttachments::CreatedAt))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_storage_attachments_blob_id")
                            .from(StorageAttachments::Table, StorageAttachments::BlobId)
                            .to(StorageBlobs::Table, StorageBlobs::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_storage_attachments_record")
                    .table(StorageAttachments::Table)
                    .col(StorageAttachments::RecordType)
                    .col(StorageAttachments::RecordId)
                    .col(StorageAttachments::Name)
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(StorageAttachments::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(StorageBlobs::Table).to_owned())
            .await
    }
}

#[derive(DeriveIden)]
enum StorageBlobs {
    Table,
    Id,
    Key,
    Filename,
    ContentType,
    ServiceName,
    ByteSize,
    Checksum,
    Metadata,
    CreatedAt,
}

#[derive(DeriveIden)]
enum StorageAttachments {
    Table,
    Id,
    Name,
    RecordType,
    RecordId,
    BlobId,
    CreatedAt,
}
"#
    .to_string()
}

fn render_storage_test_rs(app_crate: &str) -> String {
    format!(
        r#"//! Auto-generated integration tests for Ferrik ActiveStorage (`/storage/*`).

use axum::http::StatusCode;
use ferrik::config::AppConfig;
use ferrik::storage::{{BlobSummary, DirectUploadResponse, StorageService}};
use ferrik::testing::TestApp;
use migration::{{Migrator, MigratorTrait}};

#[tokio::test]
async fn uploads_downloads_direct_uploads_and_purges_blobs() {{
    let temp_dir = std::env::temp_dir().join(format!(
        "ferrik_storage_test_{{}}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let storage_dir = temp_dir.clone();

    let app = TestApp::spawn_with(move |db| async move {{
        Migrator::up(&db, None).await.unwrap();
        let cfg = AppConfig::default();
        let storage = StorageService::local(&storage_dir, cfg.secret_key.clone());
        {app}::build_router_with_storage(db, cfg, storage)
    }})
    .await;

    // 1. Multipart form upload (with browser session + automatic CSRF token)
    let uploaded: BlobSummary = app
        .as_human("42")
        .post_multipart(
            "/storage/blobs",
            &[],
            &[("file", "hello.txt", "text/plain", b"hello from form")],
        )
        .await
        .assert_status(StatusCode::CREATED)
        .json();
    assert_eq!(uploaded.filename, "hello.txt");
    assert_eq!(uploaded.byte_size, 15);

    // 2. Download uploaded blob
    let dl = app.get_json(&uploaded.url).await;
    dl.assert_ok();
    assert_eq!(dl.bytes(), b"hello from form");

    // 3. Direct upload flow (POST /storage/direct_uploads -> PUT /storage/disk/{{token}})
    let direct: DirectUploadResponse = app
        .post_json(
            "/storage/direct_uploads",
            &serde_json::json!({{
                "filename": "report.bin",
                "content_type": "application/octet-stream",
                "byte_size": 6
            }}),
        )
        .await
        .assert_status(StatusCode::CREATED)
        .json();

    app.put_bytes(
        &direct.direct_upload.url,
        "application/octet-stream",
        &[],
        b"direct".to_vec(),
    )
    .await
    .assert_status(StatusCode::NO_CONTENT);

    let direct_dl = app.get_json(&direct.blob.url).await;
    direct_dl.assert_ok();
    assert_eq!(direct_dl.bytes(), b"direct");

    // 4. Purge blob
    app.delete(&uploaded.url)
        .await
        .assert_status(StatusCode::NO_CONTENT);
    app.get_json(&uploaded.url)
        .await
        .assert_status(StatusCode::NOT_FOUND);

    let _ = std::fs::remove_dir_all(&temp_dir);
}}
"#,
        app = app_crate
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{DatabaseDriver, NewArgs};
    use crate::commands::new;
    use tempfile::tempdir;

    #[test]
    fn generates_storage_migration_routes_schema_and_tests() {
        let dir = tempdir().unwrap();
        new::run(
            NewArgs {
                app_name: "media_app".to_string(),
                db: DatabaseDriver::Sqlite,
                ferrik_path: None,
                css: crate::cli::CssFramework::Tailwind,
                skip_tailwind: false,
                path: Some(dir.path().to_path_buf()),
            },
            true,
        )
        .unwrap();

        let root = dir.path().join("media_app");
        assert!(root.join("config/storage.toml").exists());

        let generated = generate(&root, false, false).unwrap();
        assert!(generated
            .files_created
            .iter()
            .any(|f| f.ends_with("_create_storage_tables.rs")));
        assert!(root.join("tests/storage_test.rs").exists());

        let routes = fs::read_to_string(root.join("src/routes.rs")).unwrap();
        assert!(routes.contains("ferrik::storage::storage_router()"));

        let mig_lib = fs::read_to_string(root.join("migration/src/lib.rs")).unwrap();
        assert!(mig_lib.contains("_create_storage_tables"));

        let schema = fs::read_to_string(root.join(".ferrik/schema.json")).unwrap();
        assert!(schema.contains("storage_blobs"));
        assert!(schema.contains("storage_attachments"));

        let manifest = fs::read_to_string(root.join(".ferrik/manifest.json")).unwrap();
        assert!(manifest.contains("/storage/blobs"));
        assert!(manifest.contains("/storage/direct_uploads"));
    }
}
