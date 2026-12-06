//! Generator for `ferrik generate controller <Name> [actions...]`.

use anyhow::{bail, Result};
use std::fs;
use std::path::Path;

use crate::generators::fields::{is_valid_ident, to_pascal_case, to_snake_case};
use crate::generators::metadata::{
    ensure_route_import, inject_before_marker, register_mod, register_test_mod,
    remove_fenced_blocks_by_prefix, upsert_fenced_block, upsert_manifest_routes_and_tools,
    write_generated_file, ManifestRoute,
};
use crate::generators::model::detect_crate_name;

#[derive(Debug, Clone)]
pub struct GeneratedController {
    pub name: String,
    pub snake_name: String,
    pub actions: Vec<String>,
    pub files_created: Vec<String>,
    pub files_modified: Vec<String>,
}

/// Generates a triple-response controller, registers routes & manifest entries, and creates controller tests.
pub fn generate(
    root: &Path,
    raw_name: &str,
    raw_actions: &[String],
    protected: bool,
    skip_tests: bool,
    force: bool,
) -> Result<GeneratedController> {
    let snake_name = to_snake_case(raw_name);
    if !is_valid_ident(&snake_name) {
        bail!("Invalid controller name '{}'", raw_name);
    }
    let actions: Vec<String> = if raw_actions.is_empty() {
        vec!["index".to_string()]
    } else {
        raw_actions
            .iter()
            .map(|a| to_snake_case(a))
            .collect()
    };
    for action in &actions {
        if !is_valid_ident(action) {
            bail!("Invalid action name '{}'", action);
        }
    }

    let mut files_created = Vec::new();
    let mut files_modified = Vec::new();

    // Check for conflicting scaffold routes before modifying files
    let routes_rs = root.join("src/routes.rs");
    let routes_text = fs::read_to_string(&routes_rs).unwrap_or_default();
    let scaffold_fence = format!("// ferrik:scaffold_routes:{}", snake_name);
    if routes_text.contains(&scaffold_fence) && !force {
        bail!(
            "Resource '/{}' already has scaffold routes registered in src/routes.rs (pass --force to replace)",
            snake_name
        );
    }

    let ctrl_module = format!("{}_controller", snake_name);
    let ctrl_rel = format!("src/controllers/{}.rs", ctrl_module);
    write_generated_file(
        &root.join(&ctrl_rel),
        &render_controller_rs(&snake_name, &actions, protected),
        force,
    )?;
    files_created.push(ctrl_rel);

    register_mod(&root.join("src/controllers/mod.rs"), &ctrl_module)?;
    files_modified.push("src/controllers/mod.rs".to_string());

    if force {
        remove_fenced_blocks_by_prefix(&routes_rs, &format!("ferrik:scaffold_routes:{}", snake_name))?;
        remove_fenced_blocks_by_prefix(
            &routes_rs,
            &format!("ferrik:scaffold_manifest:{}", snake_name),
        )?;
        remove_fenced_blocks_by_prefix(
            &routes_rs,
            &format!("ferrik:controller_routes:{}:", snake_name),
        )?;
        remove_fenced_blocks_by_prefix(
            &routes_rs,
            &format!("ferrik:controller_manifest:{}:", snake_name),
        )?;
    }

    // Inject routes and manifest entries in src/routes.rs
    ensure_route_import(
        &routes_rs,
        &["AgentEndpoint"],
        "use ferrik::discovery::AgentEndpoint;",
    )?;
    inject_before_marker(
        &routes_rs,
        "// ferrik:controller_imports",
        &format!("controllers::{};", ctrl_module),
        &format!("use crate::controllers::{};", ctrl_module),
    )?;

    let mut manifest_routes = Vec::new();
    for action in &actions {
        let base_path = if action == "index" {
            format!("/{}", snake_name)
        } else {
            format!("/{}/{}", snake_name, action)
        };
        let route_snippet = format!(
            "router = router\n        .route(\"{base}\", get({ctrl}::{action}))\n        .route(\"{base}.html\", get({ctrl}::{action}))\n        .route(\"{base}.json\", get({ctrl}::{action}))\n        .route(\"{base}.ai\", get({ctrl}::{action}))\n        .route(\"/ai{base}\", get({ctrl}::{action}));",
            base = base_path,
            ctrl = ctrl_module,
            action = action
        );
        upsert_fenced_block(
            &routes_rs,
            "// ferrik:routes",
            &format!("ferrik:controller_routes:{}:{}", snake_name, action),
            &route_snippet,
        )?;

        let manifest_snippet = format!(
            "manifest = manifest.with_endpoint(AgentEndpoint::new(\"{snake}_{action}\", \"GET\", \"{base}.ai\", \"{title} {action} endpoint\"));",
            snake = snake_name,
            action = action,
            base = base_path,
            title = to_pascal_case(&snake_name),
        );
        upsert_fenced_block(
            &routes_rs,
            "// ferrik:manifest",
            &format!("ferrik:controller_manifest:{}:{}", snake_name, action),
            &manifest_snippet,
        )?;

        manifest_routes.push(ManifestRoute {
            method: "GET".to_string(),
            path: base_path,
            controller: format!("{}::{}", ctrl_module, action),
            formats: vec!["html".into(), "json".into(), "ai".into()],
        });
    }
    files_modified.push("src/routes.rs".to_string());

    upsert_manifest_routes_and_tools(root, manifest_routes, Vec::new())?;
    files_modified.push(".ferrik/manifest.json".to_string());

    if !skip_tests {
        let app_crate = detect_crate_name(root)?;
        let test_rel = format!("tests/controllers/{}_test.rs", snake_name);
        write_generated_file(
            &root.join(&test_rel),
            &render_controller_test_rs(&app_crate, &snake_name, &actions, protected),
            force,
        )?;
        files_created.push(test_rel);

        let harness = root.join("tests/controllers.rs");
        register_test_mod(&harness, "controllers", &format!("{}_test", snake_name))?;
        files_modified.push("tests/controllers.rs".to_string());
    }

    Ok(GeneratedController {
        name: to_pascal_case(&snake_name),
        snake_name,
        actions,
        files_created,
        files_modified,
    })
}

fn render_controller_rs(snake_name: &str, actions: &[String], protected: bool) -> String {
    let mut handlers = String::new();
    let title = to_pascal_case(snake_name);

    for action in actions {
        let base_path = if action == "index" {
            format!("/{}", snake_name)
        } else {
            format!("/{}/{}", snake_name, action)
        };
        if protected {
            handlers.push_str(&format!(
                r#"
pub async fn {action}(
    actor: AuthActor,
    Format(format): Format,
) -> Result<ActionResponse<ControllerPayload>, FormattedError> {{
    actor
        .require_scope("{snake_name}:read")
        .map_err(|e| e.with_format(format))?;
    let payload = ControllerPayload {{
        controller: "{snake_name}",
        action: "{action}",
        status: "ok",
    }};
    let html = format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>{title} — {action}</title></head><body><main><h1>{title}::{action}</h1><p>Status: ok</p></main></body></html>"
    );
    Ok(ActionResponse::new(format, payload)
        .with_title("{title} — {action}")
        .with_canonical_url("{base_path}")
        .with_html(html))
}}
"#,
                action = action,
                snake_name = snake_name,
                title = title,
                base_path = base_path,
            ));
        } else {
            handlers.push_str(&format!(
                r#"
pub async fn {action}(Format(format): Format) -> Result<ActionResponse<ControllerPayload>, AppError> {{
    let payload = ControllerPayload {{
        controller: "{snake_name}",
        action: "{action}",
        status: "ok",
    }};
    let html = format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>{title} — {action}</title></head><body><main><h1>{title}::{action}</h1><p>Status: ok</p></main></body></html>"
    );
    Ok(ActionResponse::new(format, payload)
        .with_title("{title} — {action}")
        .with_canonical_url("{base_path}")
        .with_html(html))
}}
"#,
                action = action,
                snake_name = snake_name,
                title = title,
                base_path = base_path,
            ));
        }
    }

    format!(
        r#"//! Controller `{snake_name}` generated by `ferrik generate controller`.

use ferrik::prelude::*;

#[derive(Debug, Serialize)]
pub struct ControllerPayload {{
    pub controller: &'static str,
    pub action: &'static str,
    pub status: &'static str,
}}
{handlers}"#,
        snake_name = snake_name,
        handlers = handlers,
    )
}

fn render_controller_test_rs(
    app_crate: &str,
    snake_name: &str,
    actions: &[String],
    protected: bool,
) -> String {
    let mut tests = String::new();
    for action in actions {
        let base_path = if action == "index" {
            format!("/{}", snake_name)
        } else {
            format!("/{}/{}", snake_name, action)
        };
        if protected {
            tests.push_str(&format!(
                r#"
#[tokio::test]
async fn {snake}_{action}_enforces_auth_and_renders_for_human_session() {{
    let app = TestApp::spawn_with(|db| async move {{
        {app}::build_router(db, AppConfig::default())
    }})
    .await;

    app.get_json("{base_path}.json")
        .await
        .assert_status(ferrik::axum::http::StatusCode::UNAUTHORIZED);

    let human = app.as_human("test-user");
    human
        .get_html("{base_path}")
        .await
        .assert_ok()
        .assert_contains("{action}");

    let json: Value = human.get_json("{base_path}.json").await.assert_ok().json();
    assert_eq!(json["controller"], "{snake}");
    assert_eq!(json["action"], "{action}");
}}
"#,
                app = app_crate,
                snake = snake_name,
                action = action,
                base_path = base_path,
            ));
        } else {
            tests.push_str(&format!(
                r#"
#[tokio::test]
async fn {snake}_{action}_renders_html_json_and_ai() {{
    let app = TestApp::spawn_with(|db| async move {{
        {app}::build_router(db, AppConfig::default())
    }})
    .await;

    app.get_html("{base_path}")
        .await
        .assert_ok()
        .assert_contains("{action}");

    let json: Value = app.get_json("{base_path}.json").await.assert_ok().json();
    assert_eq!(json["controller"], "{snake}");
    assert_eq!(json["action"], "{action}");

    app.get_ai("{base_path}.ai")
        .await
        .assert_ok()
        .assert_contains("canonical_url: {base_path}");
}}
"#,
                app = app_crate,
                snake = snake_name,
                action = action,
                base_path = base_path,
            ));
        }
    }

    format!(
        r#"//! Auto-generated controller tests for `{snake_name}`.

use ferrik::config::AppConfig;
use ferrik::testing::TestApp;
use serde_json::Value;
{tests}"#,
        snake_name = snake_name,
        tests = tests,
    )
}
