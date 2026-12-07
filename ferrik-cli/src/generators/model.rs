//! Generator for `ferrik generate model <ModelName> <field:type...>`.

use anyhow::{bail, Context, Result};
use chrono::Utc;
use std::fs;
use std::path::Path;

use crate::generators::fields::{
    is_valid_ident, pluralize, to_pascal_case, to_snake_case, FieldSpec, FieldType,
};
use crate::generators::metadata::{
    inject_before_marker, register_mod, register_test_mod, upsert_manifest_model,
    upsert_schema_table, write_generated_file,
};

/// Result of generating a model and its migration.
#[derive(Debug, Clone)]
pub struct GeneratedModel {
    pub model_name: String,
    pub snake_name: String,
    pub table_name: String,
    pub migration_module: String,
    pub files_created: Vec<String>,
    pub files_modified: Vec<String>,
}

/// Generates a SeaORM model, `InputDTO`, dialect-agnostic migration, metadata updates, and model test.
pub fn generate(
    root: &Path,
    raw_name: &str,
    fields: &[FieldSpec],
    skip_tests: bool,
    force: bool,
) -> Result<GeneratedModel> {
    let snake_name = to_snake_case(raw_name);
    if !is_valid_ident(&snake_name) {
        bail!("Invalid model name '{}'", raw_name);
    }
    let model_name = to_pascal_case(&snake_name);
    let table_name = pluralize(&snake_name);

    let mut files_created = Vec::new();
    let mut files_modified = Vec::new();

    // 1. Write src/models/<snake>.rs
    let model_rel = format!("src/models/{}.rs", snake_name);
    let model_path = root.join(&model_rel);
    write_generated_file(
        &model_path,
        &render_model_rs(&model_name, &table_name, fields),
        force,
    )?;
    files_created.push(model_rel);

    // 2. Register in src/models/mod.rs
    let models_mod = root.join("src/models/mod.rs");
    register_mod(&models_mod, &snake_name)?;
    files_modified.push("src/models/mod.rs".to_string());

    // 3. Write SeaORM migration (reuse existing `m*_create_<table>` if present on --force)
    let migration_src_dir = root.join("migration/src");
    fs::create_dir_all(&migration_src_dir)?;
    let existing_migration = find_existing_create_migration(&migration_src_dir, &table_name)?;
    if existing_migration.is_some() && !force {
        bail!(
            "Migration for table '{}' already exists (pass --force to overwrite)",
            table_name
        );
    }

    let migration_module = match existing_migration {
        Some(existing_mod) => existing_mod,
        None => {
            let timestamp = Utc::now().format("%Y%m%d_%H%M%S").to_string();
            format!("m{}_create_{}", timestamp, table_name)
        }
    };
    let migration_rel = format!("migration/src/{}.rs", migration_module);
    let migration_path = root.join(&migration_rel);
    write_generated_file(
        &migration_path,
        &render_migration_rs(&table_name, fields),
        force,
    )?;
    files_created.push(migration_rel);

    // 4. Register migration in migration/src/lib.rs
    let migration_lib = root.join("migration/src/lib.rs");
    inject_before_marker(
        &migration_lib,
        "// ferrik:migration_mods",
        &format!("mod {};", migration_module),
        &format!("mod {};", migration_module),
    )?;
    inject_before_marker(
        &migration_lib,
        "// ferrik:migrations",
        &format!("{}::Migration", migration_module),
        &format!("Box::new({}::Migration),", migration_module),
    )?;
    files_modified.push("migration/src/lib.rs".to_string());

    // 5. Update .ferrik/schema.json and .ferrik/manifest.json
    upsert_schema_table(root, &table_name, fields)?;
    upsert_manifest_model(root, &model_name, &table_name, fields)?;
    files_modified.push(".ferrik/schema.json".to_string());
    files_modified.push(".ferrik/manifest.json".to_string());

    // 6. Generate tests/models/<snake>_test.rs unless --skip-tests
    if !skip_tests {
        let app_crate = detect_crate_name(root)?;
        let test_rel = format!("tests/models/{}_test.rs", snake_name);
        let test_path = root.join(&test_rel);
        write_generated_file(
            &test_path,
            &render_model_test_rs(&app_crate, &snake_name, &model_name, fields),
            force,
        )?;
        files_created.push(test_rel);

        let harness = root.join("tests/models.rs");
        register_test_mod(&harness, "models", &format!("{}_test", snake_name))?;
        files_modified.push("tests/models.rs".to_string());
    }

    Ok(GeneratedModel {
        model_name,
        snake_name,
        table_name,
        migration_module,
        files_created,
        files_modified,
    })
}

fn find_existing_create_migration(migration_src_dir: &Path, table_name: &str) -> Result<Option<String>> {
    if !migration_src_dir.exists() {
        return Ok(None);
    }
    let suffix = format!("_create_{}.rs", table_name);
    for entry in fs::read_dir(migration_src_dir)? {
        let entry = entry?;
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        if let Some(prefix) = name_str.strip_suffix(&suffix) {
            if let Some(ts) = prefix.strip_prefix('m') {
                if !ts.is_empty() && ts.chars().all(|c| c.is_ascii_digit() || c == '_') {
                    return Ok(Some(name_str.trim_end_matches(".rs").to_string()));
                }
            }
        }
    }
    Ok(None)
}

/// Reads the `[package] name = "..."` from `Cargo.toml`.
pub fn detect_crate_name(root: &Path) -> Result<String> {
    let cargo_toml = fs::read_to_string(root.join("Cargo.toml"))
        .context("Failed to read Cargo.toml in Ferrik project")?;
    let mut in_package = false;
    for line in cargo_toml.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_package = trimmed == "[package]";
            continue;
        }
        if in_package {
            if let Some(rest) = trimmed.strip_prefix("name") {
                if let Some((_, val)) = rest.split_once('=') {
                    let name = val.trim().trim_matches('"').trim_matches('\'');
                    if !name.is_empty() {
                        return Ok(name.replace('-', "_"));
                    }
                }
            }
        }
    }
    bail!("Could not determine package name from Cargo.toml")
}

fn render_model_rs(model_name: &str, table_name: &str, fields: &[FieldSpec]) -> String {
    let mut model_fields = String::new();
    let mut dto_fields = String::new();
    let mut active_assignments = String::new();

    for f in fields {
        model_fields.push_str(&format!(
            "    pub {}: {},\n",
            f.column_name,
            f.rust_type()
        ));

        match f.field_type {
            FieldType::String | FieldType::Text => {
                dto_fields.push_str(&format!(
                    "    #[validate(length(min = 1, message = \"{} cannot be blank\"))]\n",
                    f.column_name
                ));
            }
            FieldType::Bool => {
                dto_fields.push_str(
                    "    #[serde(default, deserialize_with = \"ferrik::extract::deserialize_bool_from_anything\")]\n",
                );
            }
            FieldType::DateTime => {
                dto_fields.push_str(
                    "    #[serde(deserialize_with = \"ferrik::extract::deserialize_datetime_from_anything\")]\n",
                );
            }
            _ => {}
        }
        dto_fields.push_str(&format!(
            "    pub {}: {},\n",
            f.column_name,
            f.rust_type()
        ));

        active_assignments.push_str(&format!(
            "            {col}: Set(self.{col}),\n",
            col = f.column_name
        ));
    }

    format!(
        r#"//! SeaORM entity and validated `InputDTO` for `{model_name}`.

use schemars::JsonSchema;
use sea_orm::entity::prelude::*;
use sea_orm::Set;
use serde::{{Deserialize, Serialize}};
use validator::Validate;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "{table_name}")]
pub struct Model {{
    #[sea_orm(primary_key)]
    pub id: i32,
{model_fields}}}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {{}}

impl ActiveModelBehavior for ActiveModel {{}}

/// Validated input payload shared across HTML forms, JSON bodies, `.ai` affordances, and MCP tools.
#[derive(Clone, Debug, Deserialize, Serialize, Validate, JsonSchema)]
pub struct InputDTO {{
{dto_fields}}}

impl InputDTO {{
    /// Converts this validated DTO into a new SeaORM `ActiveModel` ready for insertion.
    pub fn into_active_model(self) -> ActiveModel {{
        ActiveModel {{
{active_assignments}            ..Default::default()
        }}
    }}

    /// Applies this validated DTO onto an existing SeaORM `ActiveModel` for update.
    pub fn apply_to(self, mut active: ActiveModel) -> ActiveModel {{
{apply_assignments}        active
    }}
}}
"#,
        model_name = model_name,
        table_name = table_name,
        model_fields = model_fields,
        dto_fields = dto_fields,
        active_assignments = active_assignments,
        apply_assignments = fields
            .iter()
            .map(|f| format!("        active.{col} = Set(self.{col});\n", col = f.column_name))
            .collect::<String>(),
    )
}

fn render_migration_rs(table_name: &str, fields: &[FieldSpec]) -> String {
    let table_iden = to_pascal_case(table_name);
    let mut columns_code = String::new();
    let mut iden_variants = String::new();
    let mut fk_code = String::new();

    for f in fields {
        let variant = f.iden_variant();
        iden_variants.push_str(&format!("    {},\n", variant));

        let col_builder = match f.field_type {
            FieldType::String => format!("string({}::{})", table_iden, variant),
            FieldType::Text => format!("text({}::{})", table_iden, variant),
            FieldType::Int | FieldType::References => format!("integer({}::{})", table_iden, variant),
            FieldType::BigInt => format!("big_integer({}::{})", table_iden, variant),
            FieldType::Decimal => format!("decimal({}::{})", table_iden, variant),
            FieldType::Bool => format!("boolean({}::{}).default(false)", table_iden, variant),
            FieldType::DateTime => {
                format!("timestamp_with_time_zone({}::{})", table_iden, variant)
            }
        };
        columns_code.push_str(&format!("                    .col({})\n", col_builder));

        if let Some(ref_table) = &f.references_table {
            let fk_name = format!("fk_{}_{}", table_name, f.column_name);
            fk_code.push_str(&format!(
                r#"                    .foreign_key(
                        ForeignKey::create()
                            .name("{fk_name}")
                            .from({table_iden}::Table, {table_iden}::{variant})
                            .to(Alias::new("{ref_table}"), Alias::new("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
"#,
                fk_name = fk_name,
                table_iden = table_iden,
                variant = variant,
                ref_table = ref_table,
            ));
        }
    }

    format!(
        r#"use sea_orm_migration::{{prelude::*, schema::*}};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {{
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {{
        manager
            .create_table(
                Table::create()
                    .table({table_iden}::Table)
                    .if_not_exists()
                    .col(pk_auto({table_iden}::Id))
{columns_code}{fk_code}                    .to_owned(),
            )
            .await
    }}

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {{
        manager
            .drop_table(Table::drop().table({table_iden}::Table).to_owned())
            .await
    }}
}}

#[derive(DeriveIden)]
enum {table_iden} {{
    Table,
    Id,
{iden_variants}}}
"#,
        table_iden = table_iden,
        columns_code = columns_code,
        fk_code = fk_code,
        iden_variants = iden_variants,
    )
}

fn render_model_test_rs(
    app_crate: &str,
    snake_name: &str,
    model_name: &str,
    fields: &[FieldSpec],
) -> String {
    let mut sample_fields = String::new();
    for f in fields {
        let val = match f.field_type {
            FieldType::String | FieldType::Text => {
                format!("{}.to_string()", f.sample_json_value(false))
            }
            FieldType::Int | FieldType::References => f.sample_json_value(false),
            FieldType::BigInt => f.sample_json_value(false),
            FieldType::Decimal => "rust_decimal::Decimal::new(999, 2)".to_string(),
            FieldType::Bool => "true".to_string(),
            FieldType::DateTime => "chrono::Utc::now().fixed_offset()".to_string(),
        };
        sample_fields.push_str(&format!("        {}: {},\n", f.column_name, val));
    }

    let has_string_validation = fields
        .iter()
        .any(|f| matches!(f.field_type, FieldType::String | FieldType::Text));

    let validation_test = if has_string_validation {
        let mut invalid_fields = String::new();
        for f in fields {
            let val = match f.field_type {
                FieldType::String | FieldType::Text => "String::new()".to_string(),
                FieldType::Int | FieldType::References => "1".to_string(),
                FieldType::BigInt => "100".to_string(),
                FieldType::Decimal => "rust_decimal::Decimal::ZERO".to_string(),
                FieldType::Bool => "false".to_string(),
                FieldType::DateTime => "chrono::Utc::now().fixed_offset()".to_string(),
            };
            invalid_fields.push_str(&format!("        {}: {},\n", f.column_name, val));
        }
        format!(
            r#"
#[test]
fn {snake}_input_dto_rejects_blank_required_strings() {{
    let invalid = {app}::models::{snake}::InputDTO {{
{invalid_fields}    }};
    assert!(invalid.validate().is_err());
}}
"#,
            app = app_crate,
            snake = snake_name,
            invalid_fields = invalid_fields,
        )
    } else {
        String::new()
    };

    let has_references = fields.iter().any(|f| f.references_table.is_some());
    let sea_orm_imports = if has_references {
        "ActiveModelTrait, ConnectionTrait, EntityTrait"
    } else {
        "ActiveModelTrait, EntityTrait"
    };
    let fk_setup = if has_references {
        "\n    // Disable FK checks in this isolated test so `references` fields work without seeding parent tables.\n    conn.execute_unprepared(\"PRAGMA foreign_keys = OFF\")\n        .await\n        .expect(\"failed to disable foreign keys\");\n"
    } else {
        ""
    };

    format!(
        r#"//! Auto-generated model tests for `{model_name}`.

use ferrik::db;
use migration::{{Migrator, MigratorTrait}};
use sea_orm::{{{sea_orm_imports}}};
use validator::Validate;

#[tokio::test]
async fn {snake}_persists_and_loads_from_database() {{
    let conn = db::connect_in_memory().await.expect("in-memory sqlite failed");
    Migrator::up(&conn, None).await.expect("migrations failed");{fk_setup}

    let dto = {app}::models::{snake}::InputDTO {{
{sample_fields}    }};
    assert!(dto.validate().is_ok());

    let inserted = dto
        .into_active_model()
        .insert(&conn)
        .await
        .expect("insert failed");
    assert!(inserted.id > 0);

    let found = {app}::models::{snake}::Entity::find_by_id(inserted.id)
        .one(&conn)
        .await
        .expect("query failed");
    assert!(found.is_some());
}}
{validation_test}"#,
        app = app_crate,
        snake = snake_name,
        model_name = model_name,
        sea_orm_imports = sea_orm_imports,
        fk_setup = fk_setup,
        sample_fields = sample_fields,
        validation_test = validation_test,
    )
}
