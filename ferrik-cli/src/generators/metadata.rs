//! Helpers for updating `.ferrik/manifest.json`, `.ferrik/schema.json`, and marker-based file injections.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

use crate::generators::fields::FieldSpec;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestRoute {
    pub method: String,
    pub path: String,
    pub controller: String,
    pub formats: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestModel {
    pub name: String,
    pub table: String,
    pub fields: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestMcpTool {
    pub name: String,
    pub method: String,
    pub path: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FerrikManifest {
    pub app_name: String,
    pub version: String,
    pub ferrik_protocol: String,
    #[serde(default)]
    pub routes: Vec<ManifestRoute>,
    #[serde(default)]
    pub models: Vec<ManifestModel>,
    #[serde(default)]
    pub mcp_tools: Vec<ManifestMcpTool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchemaColumn {
    pub name: String,
    pub r#type: String,
    pub nullable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary_key: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub foreign_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchemaTable {
    pub name: String,
    pub columns: Vec<SchemaColumn>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FerrikSchema {
    pub database_driver: String,
    #[serde(default)]
    pub tables: Vec<SchemaTable>,
}

/// Loads `.ferrik/manifest.json` from a Ferrik project root.
pub fn load_manifest(root: &Path) -> Result<FerrikManifest> {
    let path = root.join(".ferrik/manifest.json");
    let raw = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("Invalid JSON in {}", path.display()))
}

/// Saves `.ferrik/manifest.json` to a Ferrik project root.
pub fn save_manifest(root: &Path, manifest: &FerrikManifest) -> Result<()> {
    let path = root.join(".ferrik/manifest.json");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(manifest)? + "\n";
    fs::write(&path, json).with_context(|| format!("Failed to write {}", path.display()))
}

/// Loads `.ferrik/schema.json` from a Ferrik project root.
pub fn load_schema(root: &Path) -> Result<FerrikSchema> {
    let path = root.join(".ferrik/schema.json");
    let raw = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("Invalid JSON in {}", path.display()))
}

/// Saves `.ferrik/schema.json` to a Ferrik project root.
pub fn save_schema(root: &Path, schema: &FerrikSchema) -> Result<()> {
    let path = root.join(".ferrik/schema.json");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(schema)? + "\n";
    fs::write(&path, json).with_context(|| format!("Failed to write {}", path.display()))
}

/// Upserts a table definition in `.ferrik/schema.json` from a model's [`FieldSpec`]s.
pub fn upsert_schema_table(root: &Path, table_name: &str, fields: &[FieldSpec]) -> Result<()> {
    let mut schema = load_schema(root).unwrap_or_else(|_| FerrikSchema {
        database_driver: "sqlite".to_string(),
        tables: Vec::new(),
    });

    let mut columns = vec![SchemaColumn {
        name: "id".to_string(),
        r#type: "integer".to_string(),
        nullable: false,
        primary_key: Some(true),
        foreign_key: None,
    }];

    for field in fields {
        columns.push(SchemaColumn {
            name: field.column_name.clone(),
            r#type: field.schema_type().to_string(),
            nullable: false,
            primary_key: None,
            foreign_key: field
                .references_table
                .as_ref()
                .map(|t| format!("{}(id)", t)),
        });
    }

    let table = SchemaTable {
        name: table_name.to_string(),
        columns,
    };

    if let Some(existing) = schema.tables.iter_mut().find(|t| t.name == table_name) {
        *existing = table;
    } else {
        schema.tables.push(table);
    }

    save_schema(root, &schema)
}

/// Upserts a model entry in `.ferrik/manifest.json`.
pub fn upsert_manifest_model(
    root: &Path,
    model_name: &str,
    table_name: &str,
    fields: &[FieldSpec],
) -> Result<()> {
    let mut manifest = load_manifest(root)?;
    let entry = ManifestModel {
        name: model_name.to_string(),
        table: table_name.to_string(),
        fields: fields
            .iter()
            .map(|f| format!("{}:{}", f.column_name, f.schema_type()))
            .collect(),
    };
    if let Some(existing) = manifest.models.iter_mut().find(|m| m.name == model_name) {
        *existing = entry;
    } else {
        manifest.models.push(entry);
    }
    save_manifest(root, &manifest)
}

/// Appends routes and MCP tools to `.ferrik/manifest.json` idempotently.
pub fn upsert_manifest_routes_and_tools(
    root: &Path,
    routes: Vec<ManifestRoute>,
    tools: Vec<ManifestMcpTool>,
) -> Result<()> {
    let mut manifest = load_manifest(root)?;
    for route in routes {
        if !manifest
            .routes
            .iter()
            .any(|r| r.method == route.method && r.path == route.path)
        {
            manifest.routes.push(route);
        }
    }
    for tool in tools {
        if !manifest.mcp_tools.iter().any(|t| t.name == tool.name) {
            manifest.mcp_tools.push(tool);
        }
    }
    save_manifest(root, &manifest)
}

/// Appends `pub mod <module_name>;` to a `mod.rs` file if not already present.
pub fn register_mod(mod_rs_path: &Path, module_name: &str) -> Result<()> {
    let decl = format!("pub mod {};", module_name);
    let content = if mod_rs_path.exists() {
        fs::read_to_string(mod_rs_path)?
    } else {
        String::new()
    };
    if content.lines().any(|line| line.trim() == decl) {
        return Ok(());
    }
    let mut updated = content;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(&decl);
    updated.push('\n');
    if let Some(parent) = mod_rs_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(mod_rs_path, updated)?;
    Ok(())
}

/// Registers an integration test submodule in a root harness file (e.g. `tests/models.rs`)
/// pointing to `#[path = "<subdir>/<module_name>.rs"] mod <module_name>;`.
pub fn register_test_mod(harness_path: &Path, subdir: &str, module_name: &str) -> Result<()> {
    let decl = format!(
        "#[path = \"{}/{}.rs\"]\nmod {};",
        subdir, module_name, module_name
    );
    let guard = format!("mod {};", module_name);
    let content = if harness_path.exists() {
        fs::read_to_string(harness_path)?
    } else {
        String::new()
    };
    if content.contains(&guard) {
        return Ok(());
    }
    let mut updated = content;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(&decl);
    updated.push('\n');
    if let Some(parent) = harness_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(harness_path, updated)?;
    Ok(())
}

/// Inserts `snippet` immediately before `marker` in a file if `guard` is not already present.
pub fn inject_before_marker(
    file_path: &Path,
    marker: &str,
    guard: &str,
    snippet: &str,
) -> Result<()> {
    let content = fs::read_to_string(file_path)
        .with_context(|| format!("Failed to read {}", file_path.display()))?;
    if content.contains(guard) {
        return Ok(());
    }
    let Some(pos) = content.find(marker) else {
        bail!(
            "Could not find injection marker '{}' in {}",
            marker,
            file_path.display()
        );
    };
    let mut updated = String::with_capacity(content.len() + snippet.len() + 2);
    updated.push_str(&content[..pos]);
    updated.push_str(snippet);
    if !snippet.ends_with('\n') {
        updated.push('\n');
    }
    // Preserve indentation before marker
    let line_start = content[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let indent = &content[line_start..pos];
    updated.push_str(indent);
    updated.push_str(&content[pos..]);
    fs::write(file_path, updated)
        .with_context(|| format!("Failed to write {}", file_path.display()))
}

/// Ensures an import statement is present before `// ferrik:controller_imports`,
/// skipping injection if any of `guards` is already present in the file.
pub fn ensure_route_import(file_path: &Path, guards: &[&str], import_stmt: &str) -> Result<()> {
    let content = fs::read_to_string(file_path)
        .with_context(|| format!("Failed to read {}", file_path.display()))?;
    if guards.iter().any(|guard| content.contains(guard)) {
        return Ok(());
    }
    inject_before_marker(
        file_path,
        "// ferrik:controller_imports",
        import_stmt,
        import_stmt,
    )
}

/// Upserts a fenced block (`// <fence_id>` ... `// /<fence_id>`) immediately before `marker`.
///
/// If the fenced block already exists in `file_path`, its contents are replaced in place;
/// otherwise the block is inserted right before `marker`.
pub fn upsert_fenced_block(
    file_path: &Path,
    marker: &str,
    fence_id: &str,
    body: &str,
) -> Result<()> {
    let start_tag = format!("// {}", fence_id);
    let end_tag = format!("// /{}", fence_id);
    let content = fs::read_to_string(file_path)
        .with_context(|| format!("Failed to read {}", file_path.display()))?;

    if let (Some(s_idx), Some(e_rel)) = (
        content.find(&start_tag),
        content
            .find(&start_tag)
            .and_then(|s| content[s..].find(&end_tag)),
    ) {
        let e_idx = s_idx + e_rel + end_tag.len();
        let line_start = content[..s_idx].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let indent = &content[line_start..s_idx];
        let replacement = format!(
            "{start}\n{indent}{body}\n{indent}{end}",
            start = start_tag,
            indent = indent,
            body = body.trim_end(),
            end = end_tag,
        );
        let mut updated = String::with_capacity(content.len() + replacement.len());
        updated.push_str(&content[..s_idx]);
        updated.push_str(&replacement);
        updated.push_str(&content[e_idx..]);
        return fs::write(file_path, updated)
            .with_context(|| format!("Failed to write {}", file_path.display()));
    }

    let Some(pos) = content.find(marker) else {
        bail!(
            "Could not find injection marker '{}' in {}",
            marker,
            file_path.display()
        );
    };
    let line_start = content[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let indent = &content[line_start..pos];
    let fenced = format!(
        "{start}\n{indent}{body}\n{indent}{end}",
        start = start_tag,
        indent = indent,
        body = body.trim_end(),
        end = end_tag,
    );
    inject_before_marker(file_path, marker, &start_tag, &fenced)
}

/// Removes all fenced blocks whose opening tag starts with `// <fence_prefix>`.
pub fn remove_fenced_blocks_by_prefix(file_path: &Path, fence_prefix: &str) -> Result<()> {
    let start_prefix = format!("// {}", fence_prefix);
    let mut content = fs::read_to_string(file_path)
        .with_context(|| format!("Failed to read {}", file_path.display()))?;

    while let Some(s_idx) = content.find(&start_prefix) {
        let line_end = content[s_idx..]
            .find('\n')
            .map(|i| s_idx + i)
            .unwrap_or(content.len());
        let fence_id = content[s_idx + 3..line_end].trim();
        let end_tag = format!("// /{}", fence_id);
        let Some(e_rel) = content[line_end..].find(&end_tag) else {
            break;
        };
        let mut remove_end = line_end + e_rel + end_tag.len();
        if content[remove_end..].starts_with('\n') {
            remove_end += 1;
        }
        let remove_start = content[..s_idx]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(s_idx);
        content.replace_range(remove_start..remove_end, "");
    }

    fs::write(file_path, content)
        .with_context(|| format!("Failed to write {}", file_path.display()))
}

/// Writes a newly generated source file, refusing to overwrite an existing file unless `force` is true.
pub fn write_generated_file(path: &Path, content: &str, force: bool) -> Result<()> {
    if path.exists() && !force {
        bail!(
            "Refusing to overwrite existing file '{}' (pass --force to overwrite)",
            path.display()
        );
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content).with_context(|| format!("Failed to write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn registers_mods_and_injects_before_markers_idempotently() {
        let dir = tempdir().unwrap();
        let mod_file = dir.path().join("mod.rs");
        register_mod(&mod_file, "post").unwrap();
        register_mod(&mod_file, "post").unwrap();
        assert_eq!(fs::read_to_string(&mod_file).unwrap(), "pub mod post;\n");

        let routes_file = dir.path().join("routes.rs");
        fs::write(&routes_file, "fn reg() {\n    // ferrik:routes\n}\n").unwrap();
        inject_before_marker(
            &routes_file,
            "// ferrik:routes",
            "/posts",
            "router = router.route(\"/posts\", get(posts));",
        )
        .unwrap();
        inject_before_marker(
            &routes_file,
            "// ferrik:routes",
            "/posts",
            "router = router.route(\"/posts\", get(posts));",
        )
        .unwrap();
        let text = fs::read_to_string(&routes_file).unwrap();
        assert_eq!(text.matches("/posts").count(), 1);
        assert!(text.contains("// ferrik:routes"));
    }

    #[test]
    fn ensures_route_imports_idempotently_and_respects_existing_grouped_imports() {
        let dir = tempdir().unwrap();

        // Fresh template without unused imports
        let fresh_routes = dir.path().join("fresh_routes.rs");
        fs::write(&fresh_routes, crate::templates::src_routes_rs()).unwrap();
        let initial = fs::read_to_string(&fresh_routes).unwrap();
        assert!(!initial.contains("routing::{get, post}"));
        assert!(!initial.contains("AgentEndpoint"));
        assert!(!initial.contains("ActionAffordance"));

        ensure_route_import(
            &fresh_routes,
            &["axum::routing::post", "routing::{get, post}"],
            "use axum::routing::post;",
        )
        .unwrap();
        ensure_route_import(
            &fresh_routes,
            &["axum::routing::post", "routing::{get, post}"],
            "use axum::routing::post;",
        )
        .unwrap();
        ensure_route_import(
            &fresh_routes,
            &["AgentEndpoint"],
            "use ferrik::discovery::AgentEndpoint;",
        )
        .unwrap();
        let updated = fs::read_to_string(&fresh_routes).unwrap();
        assert_eq!(updated.matches("use axum::routing::post;").count(), 1);
        assert_eq!(
            updated
                .matches("use ferrik::discovery::AgentEndpoint;")
                .count(),
            1
        );

        // Legacy template that already has grouped `routing::{get, post}`
        let legacy_routes = dir.path().join("legacy_routes.rs");
        fs::write(
            &legacy_routes,
            "use axum::routing::{get, post};\n// ferrik:controller_imports\n",
        )
        .unwrap();
        ensure_route_import(
            &legacy_routes,
            &["axum::routing::post", "routing::{get, post}"],
            "use axum::routing::post;",
        )
        .unwrap();
        let legacy_text = fs::read_to_string(&legacy_routes).unwrap();
        assert!(!legacy_text.contains("use axum::routing::post;"));
    }
}
