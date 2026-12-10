//! Generator for `ferrik generate scaffold <ModelName> <field:type...>`.

use anyhow::{bail, Result};
use std::fs;
use std::path::Path;

use crate::cli::CssFramework;
use crate::commands::css::project_css_framework;
use crate::generators::fields::{pluralize, to_pascal_case, to_snake_case, FieldSpec, FieldType};
use crate::generators::metadata::{
    ensure_route_import, inject_before_marker, register_mod, register_test_mod,
    remove_fenced_blocks_by_prefix, upsert_fenced_block, upsert_manifest_routes_and_tools,
    write_generated_file, ManifestMcpTool, ManifestRoute,
};
use crate::generators::model::{self, detect_crate_name};

#[derive(Debug, Clone)]
pub struct GeneratedScaffold {
    pub model_name: String,
    pub singular: String,
    pub plural: String,
    pub files_created: Vec<String>,
    pub files_modified: Vec<String>,
}

/// Generates a full-stack RESTful resource: model, migration, controller, Askama views,
/// HTML5 templates, routes, AI discovery manifest entries, and CRUD integration tests.
pub fn generate(
    root: &Path,
    raw_name: &str,
    fields: &[FieldSpec],
    protected: bool,
    skip_tests: bool,
    force: bool,
) -> Result<GeneratedScaffold> {
    let preview_plural = pluralize(&to_snake_case(raw_name));
    let routes_rs = root.join("src/routes.rs");
    let routes_text = fs::read_to_string(&routes_rs).unwrap_or_default();
    let ctrl_fence_prefix = format!("// ferrik:controller_routes:{}:", preview_plural);
    if routes_text.contains(&ctrl_fence_prefix) && !force {
        bail!(
            "Resource '/{}' already has standalone controller routes in src/routes.rs (pass --force to replace)",
            preview_plural
        );
    }

    // 1. Generate model + migration + schema/manifest model entry
    let generated_model = model::generate(root, raw_name, fields, true, force)?;
    let singular = generated_model.snake_name.clone();
    let plural = pluralize(&singular);
    let model_name = generated_model.model_name.clone();
    let plural_pascal = to_pascal_case(&plural);

    let mut files_created = generated_model.files_created;
    let mut files_modified = generated_model.files_modified;

    // 2. Generate Askama view structs: src/views/<plural>.rs
    let views_rel = format!("src/views/{}.rs", plural);
    write_generated_file(
        &root.join(&views_rel),
        &render_views_rs(&singular, &plural, &model_name, fields),
        force,
    )?;
    files_created.push(views_rel);

    register_mod(&root.join("src/views/mod.rs"), &plural)?;
    files_modified.push("src/views/mod.rs".to_string());

    // 3. Generate Askama templates (Tailwind-styled or plain semantic HTML5)
    let css = project_css_framework(root);
    let tmpl_dir = root.join(format!("templates/{}", plural));
    fs::create_dir_all(&tmpl_dir)?;

    let template_files = [
        (
            "index.html",
            render_index_html(&plural, &plural_pascal, fields, css),
        ),
        (
            "show.html",
            render_show_html(&singular, &plural, &model_name, fields, css),
        ),
        ("new.html", render_new_html(&plural, &model_name, css)),
        ("edit.html", render_edit_html(&plural, &model_name, css)),
        ("_form.html", render_form_html(fields, css)),
    ];
    for (filename, content) in template_files {
        let rel = format!("templates/{}/{}", plural, filename);
        write_generated_file(&root.join(&rel), &content, force)?;
        files_created.push(rel);
    }

    // 4. Generate RESTful controller: src/controllers/<plural>_controller.rs
    let ctrl_module = format!("{}_controller", plural);
    let ctrl_rel = format!("src/controllers/{}.rs", ctrl_module);
    write_generated_file(
        &root.join(&ctrl_rel),
        &render_scaffold_controller_rs(
            &singular,
            &plural,
            &model_name,
            &plural_pascal,
            fields,
            protected,
        ),
        force,
    )?;
    files_created.push(ctrl_rel);

    register_mod(&root.join("src/controllers/mod.rs"), &ctrl_module)?;
    files_modified.push("src/controllers/mod.rs".to_string());

    // 5. Inject routes and AI manifest entries into src/routes.rs
    if force {
        remove_fenced_blocks_by_prefix(
            &routes_rs,
            &format!("ferrik:controller_routes:{}:", plural),
        )?;
        remove_fenced_blocks_by_prefix(
            &routes_rs,
            &format!("ferrik:controller_manifest:{}:", plural),
        )?;
    }
    ensure_route_import(
        &routes_rs,
        &["axum::routing::post", "routing::{get, post}"],
        "use axum::routing::post;",
    )?;
    ensure_route_import(
        &routes_rs,
        &["AgentEndpoint"],
        "use ferrik::discovery::AgentEndpoint;",
    )?;
    ensure_route_import(
        &routes_rs,
        &["ActionAffordance"],
        "use ferrik::response::ActionAffordance;",
    )?;
    inject_before_marker(
        &routes_rs,
        "// ferrik:controller_imports",
        &format!("controllers::{};", ctrl_module),
        &format!("use crate::controllers::{};", ctrl_module),
    )?;

    let manifest_snippet = format!(
        r#"manifest = manifest
        .with_endpoint(AgentEndpoint::new("{plural}_index", "GET", "/{plural}.ai", "List all {plural}"))
        .with_endpoint(AgentEndpoint::new("{plural}_show", "GET", "/{plural}/{{id}}.ai", "Show a single {singular}"))
        .with_action(ActionAffordance::with_schema::<crate::models::{singular}::InputDTO>("create_{singular}", "POST", "/{plural}", "Create a new {singular}"))
        .with_action(ActionAffordance::with_schema::<crate::models::{singular}::InputDTO>("update_{singular}", "PUT", "/{plural}/{{id}}", "Update an existing {singular}"))
        .with_action(ActionAffordance::new("delete_{singular}", "DELETE", "/{plural}/{{id}}", "Delete a {singular}"));"#,
        plural = plural,
        singular = singular,
    );
    upsert_fenced_block(
        &routes_rs,
        "// ferrik:manifest",
        &format!("ferrik:scaffold_manifest:{}", plural),
        &manifest_snippet,
    )?;

    let routes_snippet = format!(
        r#"router = router
        .route("/{plural}", get({ctrl}::index).post({ctrl}::create))
        .route("/{plural}.html", get({ctrl}::index).post({ctrl}::create))
        .route("/{plural}.json", get({ctrl}::index).post({ctrl}::create))
        .route("/{plural}.ai", get({ctrl}::index).post({ctrl}::create))
        .route("/ai/{plural}", get({ctrl}::index).post({ctrl}::create))
        .route("/{plural}/new", get({ctrl}::new_form))
        .route("/{plural}/new.html", get({ctrl}::new_form))
        .route("/{plural}/new.ai", get({ctrl}::new_form))
        .route("/ai/{plural}/new", get({ctrl}::new_form))
        .route("/{plural}/{{id}}", get({ctrl}::show).put({ctrl}::update).post({ctrl}::update).delete({ctrl}::destroy))
        .route("/ai/{plural}/{{id}}", get({ctrl}::show).put({ctrl}::update).delete({ctrl}::destroy))
        .route("/{plural}/{{id}}/edit", get({ctrl}::edit_form))
        .route("/{plural}/{{id}}/edit.html", get({ctrl}::edit_form))
        .route("/{plural}/{{id}}/edit.ai", get({ctrl}::edit_form))
        .route("/ai/{plural}/{{id}}/edit", get({ctrl}::edit_form))
        .route("/{plural}/{{id}}/delete", post({ctrl}::destroy));"#,
        plural = plural,
        ctrl = ctrl_module,
    );
    upsert_fenced_block(
        &routes_rs,
        "// ferrik:routes",
        &format!("ferrik:scaffold_routes:{}", plural),
        &routes_snippet,
    )?;
    files_modified.push("src/routes.rs".to_string());

    // 6. Update .ferrik/manifest.json with routes and MCP tools
    let manifest_routes = vec![
        ManifestRoute {
            method: "GET".into(),
            path: format!("/{}", plural),
            controller: format!("{}::index", ctrl_module),
            formats: vec!["html".into(), "json".into(), "ai".into()],
        },
        ManifestRoute {
            method: "GET".into(),
            path: format!("/{}/new", plural),
            controller: format!("{}::new_form", ctrl_module),
            formats: vec!["html".into(), "ai".into()],
        },
        ManifestRoute {
            method: "POST".into(),
            path: format!("/{}", plural),
            controller: format!("{}::create", ctrl_module),
            formats: vec!["html".into(), "json".into(), "ai".into()],
        },
        ManifestRoute {
            method: "GET".into(),
            path: format!("/{}/{{id}}", plural),
            controller: format!("{}::show", ctrl_module),
            formats: vec!["html".into(), "json".into(), "ai".into()],
        },
        ManifestRoute {
            method: "GET".into(),
            path: format!("/{}/{{id}}/edit", plural),
            controller: format!("{}::edit_form", ctrl_module),
            formats: vec!["html".into(), "ai".into()],
        },
        ManifestRoute {
            method: "PUT".into(),
            path: format!("/{}/{{id}}", plural),
            controller: format!("{}::update", ctrl_module),
            formats: vec!["html".into(), "json".into(), "ai".into()],
        },
        ManifestRoute {
            method: "DELETE".into(),
            path: format!("/{}/{{id}}", plural),
            controller: format!("{}::destroy", ctrl_module),
            formats: vec!["html".into(), "json".into(), "ai".into()],
        },
    ];
    let input_schema = fields_to_json_schema(fields);
    let mcp_tools = vec![
        ManifestMcpTool {
            name: format!("create_{}", singular),
            method: "POST".into(),
            path: format!("/{}", plural),
            description: format!("Create a new {}", singular),
            input_schema: Some(input_schema.clone()),
        },
        ManifestMcpTool {
            name: format!("update_{}", singular),
            method: "PUT".into(),
            path: format!("/{}/{{id}}", plural),
            description: format!("Update an existing {}", singular),
            input_schema: Some(input_schema),
        },
        ManifestMcpTool {
            name: format!("delete_{}", singular),
            method: "DELETE".into(),
            path: format!("/{}/{{id}}", plural),
            description: format!("Delete a {}", singular),
            input_schema: None,
        },
    ];
    upsert_manifest_routes_and_tools(root, manifest_routes, mcp_tools)?;

    // 7. Generate tests/scaffolds/<plural>_test.rs unless --skip-tests
    if !skip_tests {
        let app_crate = detect_crate_name(root)?;
        let test_rel = format!("tests/scaffolds/{}_test.rs", plural);
        write_generated_file(
            &root.join(&test_rel),
            &render_scaffold_test_rs(&app_crate, &singular, &plural, fields, protected),
            force,
        )?;
        files_created.push(test_rel);

        let harness = root.join("tests/scaffolds.rs");
        register_test_mod(&harness, "scaffolds", &format!("{}_test", plural))?;
        files_modified.push("tests/scaffolds.rs".to_string());
    }

    Ok(GeneratedScaffold {
        model_name,
        singular,
        plural,
        files_created,
        files_modified,
    })
}

fn render_views_rs(
    singular: &str,
    plural: &str,
    model_name: &str,
    fields: &[FieldSpec],
) -> String {
    let mut form_fields = String::new();
    let mut default_fields = String::new();
    let mut from_model_fields = String::new();
    let mut from_dto_fields = String::new();

    for f in fields {
        let col = &f.column_name;
        if f.field_type == FieldType::Bool {
            form_fields.push_str(&format!("    pub {}: bool,\n", col));
            default_fields.push_str(&format!("            {}: false,\n", col));
            from_model_fields.push_str(&format!("            {col}: m.{col},\n"));
            from_dto_fields.push_str(&format!("            {col}: d.{col},\n"));
        } else if f.field_type == FieldType::DateTime {
            form_fields.push_str(&format!("    pub {}: String,\n", col));
            default_fields.push_str(&format!("            {}: String::new(),\n", col));
            from_model_fields.push_str(&format!(
                "            {col}: m.{col}.with_timezone(&chrono::Utc).format(\"%Y-%m-%dT%H:%M\").to_string(),\n"
            ));
            from_dto_fields.push_str(&format!(
                "            {col}: d.{col}.with_timezone(&chrono::Utc).format(\"%Y-%m-%dT%H:%M\").to_string(),\n"
            ));
        } else {
            form_fields.push_str(&format!("    pub {}: String,\n", col));
            default_fields.push_str(&format!("            {}: String::new(),\n", col));
            from_model_fields.push_str(&format!("            {col}: m.{col}.to_string(),\n"));
            from_dto_fields.push_str(&format!("            {col}: d.{col}.to_string(),\n"));
        }
    }

    format!(
        r#"//! Askama view templates for `{model_name}` (`{plural}`).

use askama::Template;

use crate::models::{singular}::{{InputDTO, Model}};

#[derive(Debug, Clone)]
pub struct FormValues {{
{form_fields}}}

impl Default for FormValues {{
    fn default() -> Self {{
        Self {{
{default_fields}        }}
    }}
}}

impl From<&Model> for FormValues {{
    fn from(m: &Model) -> Self {{
        Self {{
{from_model_fields}        }}
    }}
}}

impl From<&InputDTO> for FormValues {{
    fn from(d: &InputDTO) -> Self {{
        Self {{
{from_dto_fields}        }}
    }}
}}

#[derive(Template)]
#[template(path = "{plural}/index.html")]
pub struct IndexTemplate {{
    pub items: Vec<Model>,
}}

#[derive(Template)]
#[template(path = "{plural}/show.html")]
pub struct ShowTemplate {{
    pub item: Model,
}}

#[derive(Template)]
#[template(path = "{plural}/new.html")]
pub struct NewTemplate {{
    pub form: FormValues,
    pub errors: Vec<String>,
}}

#[derive(Template)]
#[template(path = "{plural}/edit.html")]
pub struct EditTemplate {{
    pub id: i32,
    pub form: FormValues,
    pub errors: Vec<String>,
}}
"#,
        model_name = model_name,
        plural = plural,
        singular = singular,
        form_fields = form_fields,
        default_fields = default_fields,
        from_model_fields = from_model_fields,
        from_dto_fields = from_dto_fields,
    )
}

fn render_index_html(
    plural: &str,
    plural_pascal: &str,
    fields: &[FieldSpec],
    css: CssFramework,
) -> String {
    if css == CssFramework::Tailwind {
        return render_index_tailwind_html(plural, plural_pascal, fields);
    }
    let headers: String = fields
        .iter()
        .map(|f| format!("        <th>{}</th>\n", f.label()))
        .collect();
    let cells: String = fields
        .iter()
        .map(|f| format!("        <td>{{{{ item.{} }}}}</td>\n", f.column_name))
        .collect();

    format!(
        r#"{{% extends "layouts/application.html" %}}

{{% block title %}}{plural_pascal} — Ferrik{{% endblock %}}

{{% block content %}}
<header>
  <h1>{plural_pascal}</h1>
  <p><a href="/{plural}/new">New {singular_title}</a></p>
</header>

{{% if items.is_empty() %}}
<p>No {plural} found yet.</p>
{{% else %}}
<table>
  <thead>
    <tr>
      <th>ID</th>
{headers}      <th>Actions</th>
    </tr>
  </thead>
  <tbody>
    {{% for item in items %}}
    <tr>
      <td>{{{{ item.id }}}}</td>
{cells}      <td>
        <a href="/{plural}/{{{{ item.id }}}}">Show</a>
        <a href="/{plural}/{{{{ item.id }}}}/edit">Edit</a>
        <form method="post" action="/{plural}/{{{{ item.id }}}}/delete">
          <button type="submit">Delete</button>
        </form>
      </td>
    </tr>
    {{% endfor %}}
  </tbody>
</table>
{{% endif %}}
{{% endblock %}}
"#,
        plural = plural,
        plural_pascal = plural_pascal,
        singular_title = plural_pascal.trim_end_matches('s'),
        headers = headers,
        cells = cells,
    )
}

fn render_index_tailwind_html(plural: &str, plural_pascal: &str, fields: &[FieldSpec]) -> String {
    let headers: String = fields
        .iter()
        .map(|f| {
            format!(
                "        <th scope=\"col\" class=\"px-4 py-3 text-left text-xs font-semibold tracking-wider text-slate-600 uppercase dark:text-slate-300\">{}</th>\n",
                f.label()
            )
        })
        .collect();
    let cells: String = fields
        .iter()
        .map(|f| {
            format!(
                "        <td class=\"px-4 py-3 text-sm text-slate-700 dark:text-slate-200\">{{{{ item.{} }}}}</td>\n",
                f.column_name
            )
        })
        .collect();

    format!(
        r#"{{% extends "layouts/application.html" %}}

{{% block title %}}{plural_pascal} — Ferrik{{% endblock %}}

{{% block content %}}
<section class="space-y-6">
  <header class="flex flex-wrap items-center justify-between gap-4">
    <h1 class="text-3xl font-bold tracking-tight text-slate-900 dark:text-white">{plural_pascal}</h1>
    <a href="/{plural}/new" class="inline-flex items-center rounded-md bg-brand-600 px-4 py-2 text-sm font-semibold text-white no-underline shadow-sm transition-colors hover:bg-brand-500">New {singular_title}</a>
  </header>

  {{% if items.is_empty() %}}
  <div class="rounded-xl border border-dashed border-slate-300 bg-white p-10 text-center dark:border-slate-700 dark:bg-slate-900">
    <p class="text-sm text-slate-600 dark:text-slate-400">No {plural} found yet.</p>
    <p class="mt-4">
      <a href="/{plural}/new" class="inline-flex items-center rounded-md bg-brand-600 px-4 py-2 text-sm font-semibold text-white no-underline shadow-sm transition-colors hover:bg-brand-500">Create your first {singular_title}</a>
    </p>
  </div>
  {{% else %}}
  <div class="overflow-x-auto rounded-xl bg-white shadow-sm ring-1 ring-slate-200 dark:bg-slate-900 dark:ring-slate-800">
    <table class="min-w-full divide-y divide-slate-200 dark:divide-slate-800">
      <thead class="bg-slate-50 dark:bg-slate-800/60">
        <tr>
          <th scope="col" class="px-4 py-3 text-left text-xs font-semibold tracking-wider text-slate-600 uppercase dark:text-slate-300">ID</th>
{headers}          <th scope="col" class="px-4 py-3 text-right text-xs font-semibold tracking-wider text-slate-600 uppercase dark:text-slate-300">Actions</th>
        </tr>
      </thead>
      <tbody class="divide-y divide-slate-100 dark:divide-slate-800">
        {{% for item in items %}}
        <tr class="transition-colors hover:bg-slate-50 dark:hover:bg-slate-800/40">
          <td class="px-4 py-3 font-mono text-sm text-slate-500 dark:text-slate-400">{{{{ item.id }}}}</td>
{cells}          <td class="px-4 py-3 text-right text-sm whitespace-nowrap">
            <div class="inline-flex items-center gap-3">
              <a href="/{plural}/{{{{ item.id }}}}" class="font-medium text-brand-600 hover:underline dark:text-brand-400">Show</a>
              <a href="/{plural}/{{{{ item.id }}}}/edit" class="font-medium text-slate-700 hover:underline dark:text-slate-300">Edit</a>
              <form method="post" action="/{plural}/{{{{ item.id }}}}/delete" class="m-0 inline-flex items-center">
                <button type="submit" class="inline-flex cursor-pointer items-center rounded-md bg-red-600 px-2.5 py-1 text-xs font-semibold text-white shadow-sm transition-colors hover:bg-red-500">Delete</button>
              </form>
            </div>
          </td>
        </tr>
        {{% endfor %}}
      </tbody>
    </table>
  </div>
  {{% endif %}}
</section>
{{% endblock %}}
"#,
        plural = plural,
        plural_pascal = plural_pascal,
        singular_title = plural_pascal.trim_end_matches('s'),
        headers = headers,
        cells = cells,
    )
}

fn render_show_html(
    singular: &str,
    plural: &str,
    model_name: &str,
    fields: &[FieldSpec],
    css: CssFramework,
) -> String {
    if css == CssFramework::Tailwind {
        return render_show_tailwind_html(singular, plural, model_name, fields);
    }
    let rows: String = fields
        .iter()
        .map(|f| {
            format!(
                "      <tr><th>{}</th><td>{{{{ item.{} }}}}</td></tr>\n",
                f.label(),
                f.column_name
            )
        })
        .collect();

    format!(
        r#"{{% extends "layouts/application.html" %}}

{{% block title %}}{model_name} #{{{{ item.id }}}} — Ferrik{{% endblock %}}

{{% block content %}}
<article>
  <h1>{model_name} #{{{{ item.id }}}}</h1>
  <table>
    <tbody>
      <tr><th>ID</th><td>{{{{ item.id }}}}</td></tr>
{rows}    </tbody>
  </table>
  <nav aria-label="{singular} actions">
    <a href="/{plural}">Back to {plural}</a>
    <a href="/{plural}/{{{{ item.id }}}}/edit">Edit</a>
    <form method="post" action="/{plural}/{{{{ item.id }}}}/delete">
      <button type="submit">Delete</button>
    </form>
  </nav>
</article>
{{% endblock %}}
"#,
        model_name = model_name,
        singular = singular,
        plural = plural,
        rows = rows,
    )
}

fn render_show_tailwind_html(
    singular: &str,
    plural: &str,
    model_name: &str,
    fields: &[FieldSpec],
) -> String {
    let rows: String = fields
        .iter()
        .map(|f| {
            format!(
                "      <div class=\"grid gap-1 px-6 py-4 sm:grid-cols-3 sm:gap-4\">\n        <dt class=\"text-sm font-medium text-slate-500 dark:text-slate-400\">{}</dt>\n        <dd class=\"text-sm text-slate-900 sm:col-span-2 dark:text-white\">{{{{ item.{} }}}}</dd>\n      </div>\n",
                f.label(),
                f.column_name
            )
        })
        .collect();

    format!(
        r#"{{% extends "layouts/application.html" %}}

{{% block title %}}{model_name} #{{{{ item.id }}}} — Ferrik{{% endblock %}}

{{% block content %}}
<article class="max-w-3xl space-y-6">
  <header class="flex flex-wrap items-center justify-between gap-4">
    <h1 class="text-3xl font-bold tracking-tight text-slate-900 dark:text-white">{model_name} #{{{{ item.id }}}}</h1>
    <nav aria-label="{singular} actions" class="flex flex-wrap items-center gap-3">
      <a href="/{plural}" class="inline-flex items-center rounded-md bg-white px-3.5 py-2 text-sm font-medium text-slate-700 no-underline shadow-sm ring-1 ring-slate-300 transition-colors hover:bg-slate-50 dark:bg-slate-900 dark:text-slate-200 dark:ring-slate-700 dark:hover:bg-slate-800">Back to {plural}</a>
      <a href="/{plural}/{{{{ item.id }}}}/edit" class="inline-flex items-center rounded-md bg-brand-600 px-3.5 py-2 text-sm font-semibold text-white no-underline shadow-sm transition-colors hover:bg-brand-500">Edit</a>
      <form method="post" action="/{plural}/{{{{ item.id }}}}/delete" class="m-0 inline-flex items-center">
        <button type="submit" class="inline-flex cursor-pointer items-center rounded-md bg-red-600 px-3.5 py-2 text-sm font-semibold text-white shadow-sm transition-colors hover:bg-red-500">Delete</button>
      </form>
    </nav>
  </header>

  <div class="overflow-hidden rounded-xl bg-white shadow-sm ring-1 ring-slate-200 dark:bg-slate-900 dark:ring-slate-800">
    <dl class="divide-y divide-slate-100 dark:divide-slate-800">
      <div class="grid gap-1 px-6 py-4 sm:grid-cols-3 sm:gap-4">
        <dt class="text-sm font-medium text-slate-500 dark:text-slate-400">ID</dt>
        <dd class="font-mono text-sm text-slate-900 sm:col-span-2 dark:text-white">{{{{ item.id }}}}</dd>
      </div>
{rows}    </dl>
  </div>
</article>
{{% endblock %}}
"#,
        model_name = model_name,
        singular = singular,
        plural = plural,
        rows = rows,
    )
}

fn render_new_html(plural: &str, model_name: &str, css: CssFramework) -> String {
    if css == CssFramework::Tailwind {
        return format!(
            r#"{{% extends "layouts/application.html" %}}

{{% block title %}}New {model_name} — Ferrik{{% endblock %}}

{{% block content %}}
<article class="max-w-2xl space-y-6">
  <h1 class="text-3xl font-bold tracking-tight text-slate-900 dark:text-white">New {model_name}</h1>
  <form method="post" action="/{plural}" class="flex flex-col gap-5 rounded-xl bg-white p-6 shadow-sm ring-1 ring-slate-200 dark:bg-slate-900 dark:ring-slate-800">
    {{% include "{plural}/_form.html" %}}
    <div class="flex flex-wrap items-center gap-4 pt-2">
      <button type="submit" class="inline-flex cursor-pointer items-center rounded-md bg-brand-600 px-4 py-2 text-sm font-semibold text-white shadow-sm transition-colors hover:bg-brand-500">Create {model_name}</button>
      <a href="/{plural}" class="text-sm font-medium text-slate-600 hover:text-slate-900 dark:text-slate-400 dark:hover:text-white">Back to {plural}</a>
    </div>
  </form>
</article>
{{% endblock %}}
"#,
            plural = plural,
            model_name = model_name,
        );
    }
    format!(
        r#"{{% extends "layouts/application.html" %}}

{{% block title %}}New {model_name} — Ferrik{{% endblock %}}

{{% block content %}}
<article>
  <h1>New {model_name}</h1>
  <form method="post" action="/{plural}">
    {{% include "{plural}/_form.html" %}}
    <button type="submit">Create {model_name}</button>
  </form>
  <p><a href="/{plural}">Back to {plural}</a></p>
</article>
{{% endblock %}}
"#,
        plural = plural,
        model_name = model_name,
    )
}

fn render_edit_html(plural: &str, model_name: &str, css: CssFramework) -> String {
    if css == CssFramework::Tailwind {
        return format!(
            r#"{{% extends "layouts/application.html" %}}

{{% block title %}}Edit {model_name} #{{{{ id }}}} — Ferrik{{% endblock %}}

{{% block content %}}
<article class="max-w-2xl space-y-6">
  <h1 class="text-3xl font-bold tracking-tight text-slate-900 dark:text-white">Edit {model_name} #{{{{ id }}}}</h1>
  <form method="post" action="/{plural}/{{{{ id }}}}" class="flex flex-col gap-5 rounded-xl bg-white p-6 shadow-sm ring-1 ring-slate-200 dark:bg-slate-900 dark:ring-slate-800">
    {{% include "{plural}/_form.html" %}}
    <div class="flex flex-wrap items-center gap-4 pt-2">
      <button type="submit" class="inline-flex cursor-pointer items-center rounded-md bg-brand-600 px-4 py-2 text-sm font-semibold text-white shadow-sm transition-colors hover:bg-brand-500">Update {model_name}</button>
      <a href="/{plural}/{{{{ id }}}}" class="text-sm font-medium text-brand-600 hover:underline dark:text-brand-400">Show</a>
      <a href="/{plural}" class="text-sm font-medium text-slate-600 hover:text-slate-900 dark:text-slate-400 dark:hover:text-white">Back to {plural}</a>
    </div>
  </form>
</article>
{{% endblock %}}
"#,
            plural = plural,
            model_name = model_name,
        );
    }
    format!(
        r#"{{% extends "layouts/application.html" %}}

{{% block title %}}Edit {model_name} #{{{{ id }}}} — Ferrik{{% endblock %}}

{{% block content %}}
<article>
  <h1>Edit {model_name} #{{{{ id }}}}</h1>
  <form method="post" action="/{plural}/{{{{ id }}}}">
    {{% include "{plural}/_form.html" %}}
    <button type="submit">Update {model_name}</button>
  </form>
  <p><a href="/{plural}/{{{{ id }}}}">Show</a> | <a href="/{plural}">Back to {plural}</a></p>
</article>
{{% endblock %}}
"#,
        plural = plural,
        model_name = model_name,
    )
}

fn render_form_html(fields: &[FieldSpec], css: CssFramework) -> String {
    if css == CssFramework::Tailwind {
        return render_form_tailwind_html(fields);
    }
    let mut inputs = String::from("{% include \"shared/_errors.html\" %}\n");
    for f in fields {
        let col = &f.column_name;
        let label = f.label();
        let control = match f.field_type {
            FieldType::String => format!(
                "<input id=\"{col}\" name=\"{col}\" type=\"text\" value=\"{{{{ form.{col} }}}}\" required>"
            ),
            FieldType::Text => format!(
                "<textarea id=\"{col}\" name=\"{col}\" rows=\"5\" required>{{{{ form.{col} }}}}</textarea>"
            ),
            FieldType::Int | FieldType::BigInt => format!(
                "<input id=\"{col}\" name=\"{col}\" type=\"number\" value=\"{{{{ form.{col} }}}}\" required>"
            ),
            FieldType::Decimal => format!(
                "<input id=\"{col}\" name=\"{col}\" type=\"number\" step=\"any\" value=\"{{{{ form.{col} }}}}\" required>"
            ),
            FieldType::Bool => format!(
                "<input id=\"{col}\" name=\"{col}\" type=\"checkbox\" value=\"true\"{{% if form.{col} %}} checked{{% endif %}}>"
            ),
            FieldType::DateTime => format!(
                "<input id=\"{col}\" name=\"{col}\" type=\"datetime-local\" value=\"{{{{ form.{col} }}}}\" required>"
            ),
            FieldType::References => format!(
                "<select id=\"{col}\" name=\"{col}\"><option value=\"{{{{ form.{col} }}}}\">{{{{ form.{col} }}}}</option></select>"
            ),
        };
        inputs.push_str(&format!(
            "<label for=\"{col}\">{label}\n  {control}\n</label>\n",
            col = col,
            label = label,
            control = control,
        ));
    }
    inputs
}

fn render_form_tailwind_html(fields: &[FieldSpec]) -> String {
    const INPUT_CLASS: &str = "block w-full rounded-md border border-slate-300 bg-white px-3 py-2 text-sm text-slate-900 shadow-sm focus:border-brand-500 focus:ring-2 focus:ring-brand-500/30 focus:outline-none dark:border-slate-700 dark:bg-slate-950 dark:text-white";

    let mut inputs = String::from("{% include \"shared/_errors.html\" %}\n");
    for f in fields {
        let col = &f.column_name;
        let label = f.label();
        if matches!(f.field_type, FieldType::Bool) {
            inputs.push_str(&format!(
                "<label for=\"{col}\" class=\"flex items-center gap-2.5 text-sm font-medium text-slate-700 dark:text-slate-300\">\n  <input id=\"{col}\" name=\"{col}\" type=\"checkbox\" value=\"true\"{{% if form.{col} %}} checked{{% endif %}} class=\"size-4 rounded border-slate-300 accent-brand-600\">\n  <span>{label}</span>\n</label>\n",
                col = col,
                label = label,
            ));
            continue;
        }
        let control = match f.field_type {
            FieldType::String => format!(
                "<input id=\"{col}\" name=\"{col}\" type=\"text\" value=\"{{{{ form.{col} }}}}\" required class=\"{INPUT_CLASS}\">"
            ),
            FieldType::Text => format!(
                "<textarea id=\"{col}\" name=\"{col}\" rows=\"5\" required class=\"{INPUT_CLASS}\">{{{{ form.{col} }}}}</textarea>"
            ),
            FieldType::Int | FieldType::BigInt => format!(
                "<input id=\"{col}\" name=\"{col}\" type=\"number\" value=\"{{{{ form.{col} }}}}\" required class=\"{INPUT_CLASS}\">"
            ),
            FieldType::Decimal => format!(
                "<input id=\"{col}\" name=\"{col}\" type=\"number\" step=\"any\" value=\"{{{{ form.{col} }}}}\" required class=\"{INPUT_CLASS}\">"
            ),
            FieldType::DateTime => format!(
                "<input id=\"{col}\" name=\"{col}\" type=\"datetime-local\" value=\"{{{{ form.{col} }}}}\" required class=\"{INPUT_CLASS}\">"
            ),
            FieldType::References => format!(
                "<select id=\"{col}\" name=\"{col}\" class=\"{INPUT_CLASS}\"><option value=\"{{{{ form.{col} }}}}\">{{{{ form.{col} }}}}</option></select>"
            ),
            FieldType::Bool => unreachable!(),
        };
        inputs.push_str(&format!(
            "<div class=\"space-y-1.5\">\n  <label for=\"{col}\" class=\"block text-sm font-medium text-slate-700 dark:text-slate-300\">{label}</label>\n  {control}\n</div>\n",
            col = col,
            label = label,
            control = control,
        ));
    }
    inputs
}

fn render_scaffold_controller_rs(
    singular: &str,
    plural: &str,
    model_name: &str,
    plural_pascal: &str,
    _fields: &[FieldSpec],
    protected: bool,
) -> String {
    let auth_param = if protected {
        "    actor: AuthActor,\n"
    } else {
        ""
    };
    let read_guard = if protected {
        format!(
            "    actor.require_scope(\"{plural}:read\").map_err(|e| e.with_format(format))?;\n"
        )
    } else {
        String::new()
    };
    let write_guard = if protected {
        format!(
            "    actor.require_scope(\"{plural}:write\").map_err(|e| e.with_format(format))?;\n"
        )
    } else {
        String::new()
    };

    format!(
        r#"//! Full-stack RESTful controller for `{model_name}` (`/{plural}`).

use axum::extract::{{Path, State}};
use ferrik::prelude::*;
use sea_orm::{{ActiveModelTrait, EntityTrait, IntoActiveModel, ModelTrait}};

use crate::models::{singular}::{{Entity, InputDTO, Model}};
use crate::views::{plural}::{{EditTemplate, FormValues, IndexTemplate, NewTemplate, ShowTemplate}};
use crate::AppState;

#[derive(Debug, Serialize)]
pub struct DeleteResult {{
    pub deleted: bool,
    pub id: i32,
}}

fn parse_id_param(raw: &str, format: ResponseFormat) -> Result<i32, FormattedError> {{
    let trimmed = raw
        .strip_suffix(".html")
        .or_else(|| raw.strip_suffix(".json"))
        .or_else(|| raw.strip_suffix(".ai"))
        .unwrap_or(raw);
    trimmed
        .parse::<i32>()
        .map_err(|_| AppError::BadRequest(format!("Invalid id '{{}}'", raw)).with_format(format))
}}

/// `GET /{plural}` (`.html`, `.json`, `.ai`)
pub async fn index(
    State(state): State<AppState>,
{auth_param}    Format(format): Format,
) -> Result<ActionResponse<Vec<Model>>, FormattedError> {{
{read_guard}    let items = Entity::find()
        .all(&state.db)
        .await
        .map_err(|e| AppError::from(e).with_format(format))?;

    let tmpl = IndexTemplate {{ items: items.clone() }};
    let resp = ActionResponse::new(format, items)
        .with_title("{plural_pascal}")
        .with_canonical_url("/{plural}")
        .with_ai_alternate("/{plural}.ai")
        .with_template(&tmpl)
        .map_err(|e| e.with_format(format))?
        .with_action(ActionAffordance::with_schema::<InputDTO>(
            "create_{singular}",
            "POST",
            "/{plural}",
            "Create a new {singular}",
        ));
    Ok(resp)
}}

/// `GET /{plural}/new` (`.html`, `.ai`)
pub async fn new_form(
{auth_param}    Format(format): Format,
) -> Result<ActionResponse<serde_json::Value>, FormattedError> {{
{read_guard}    let tmpl = NewTemplate {{
        form: FormValues::default(),
        errors: Vec::new(),
    }};
    let resp = ActionResponse::new(format, serde_json::json!({{ "resource": "{singular}", "form": "new" }}))
        .with_title("New {model_name}")
        .with_canonical_url("/{plural}/new")
        .with_ai_alternate("/{plural}/new.ai")
        .with_template(&tmpl)
        .map_err(|e| e.with_format(format))?
        .with_action(ActionAffordance::with_schema::<InputDTO>(
            "create_{singular}",
            "POST",
            "/{plural}",
            "Submit a new {singular}",
        ));
    Ok(resp)
}}

/// `POST /{plural}` (`.html`, `.json`, `.ai`)
pub async fn create(
    State(state): State<AppState>,
{auth_param}    Format(format): Format,
    ActionInput(input): ActionInput<InputDTO>,
) -> Result<ActionResponse<Model>, FormattedError> {{
{write_guard}    if let Err(validation_errs) = input.validate() {{
        let errors = validation_errors_to_vec(&validation_errs);
        return Err(AppError::Validation(errors).with_format(format));
    }}

    let created = input
        .into_active_model()
        .insert(&state.db)
        .await
        .map_err(|e| AppError::from(e).with_format(format))?;

    let show_url = format!("/{plural}/{{}}", created.id);
    Ok(ActionResponse::new(format, created)
        .with_status(StatusCode::CREATED)
        .with_title("{model_name} Created")
        .with_canonical_url(show_url.clone())
        .with_html_redirect(show_url)
        .with_flash("{model_name} created successfully"))
}}

/// `GET /{plural}/:id` (`.html`, `.json`, `.ai`)
pub async fn show(
    State(state): State<AppState>,
{auth_param}    Format(format): Format,
    Path(raw_id): Path<String>,
) -> Result<ActionResponse<Model>, FormattedError> {{
{read_guard}    let id = parse_id_param(&raw_id, format)?;
    let item = Entity::find_by_id(id)
        .one(&state.db)
        .await
        .map_err(|e| AppError::from(e).with_format(format))?
        .ok_or_else(|| AppError::NotFound(format!("{model_name} {{}} not found", id)).with_format(format))?;

    let tmpl = ShowTemplate {{ item: item.clone() }};
    let canonical = format!("/{plural}/{{}}", id);
    let resp = ActionResponse::new(format, item)
        .with_title(format!("{model_name} #{{}}", id))
        .with_canonical_url(canonical.clone())
        .with_ai_alternate(format!("{{}}.ai", canonical))
        .with_template(&tmpl)
        .map_err(|e| e.with_format(format))?
        .with_action(ActionAffordance::with_schema::<InputDTO>(
            "update_{singular}",
            "PUT",
            canonical.clone(),
            "Update this {singular}",
        ))
        .with_action(ActionAffordance::new(
            "delete_{singular}",
            "DELETE",
            canonical,
            "Delete this {singular}",
        ));
    Ok(resp)
}}

/// `GET /{plural}/:id/edit` (`.html`, `.ai`)
pub async fn edit_form(
    State(state): State<AppState>,
{auth_param}    Format(format): Format,
    Path(raw_id): Path<String>,
) -> Result<ActionResponse<Model>, FormattedError> {{
{read_guard}    let id = parse_id_param(&raw_id, format)?;
    let item = Entity::find_by_id(id)
        .one(&state.db)
        .await
        .map_err(|e| AppError::from(e).with_format(format))?
        .ok_or_else(|| AppError::NotFound(format!("{model_name} {{}} not found", id)).with_format(format))?;

    let tmpl = EditTemplate {{
        id,
        form: FormValues::from(&item),
        errors: Vec::new(),
    }};
    let resp = ActionResponse::new(format, item)
        .with_title(format!("Edit {model_name} #{{}}", id))
        .with_canonical_url(format!("/{plural}/{{}}/edit", id))
        .with_ai_alternate(format!("/{plural}/{{}}/edit.ai", id))
        .with_template(&tmpl)
        .map_err(|e| e.with_format(format))?
        .with_action(ActionAffordance::with_schema::<InputDTO>(
            "update_{singular}",
            "PUT",
            format!("/{plural}/{{}}", id),
            "Save changes to this {singular}",
        ));
    Ok(resp)
}}

/// `PUT /{plural}/:id` (`.html`, `.json`, `.ai`)
pub async fn update(
    State(state): State<AppState>,
{auth_param}    Format(format): Format,
    Path(raw_id): Path<String>,
    ActionInput(input): ActionInput<InputDTO>,
) -> Result<ActionResponse<Model>, FormattedError> {{
{write_guard}    let id = parse_id_param(&raw_id, format)?;
    let existing = Entity::find_by_id(id)
        .one(&state.db)
        .await
        .map_err(|e| AppError::from(e).with_format(format))?
        .ok_or_else(|| AppError::NotFound(format!("{model_name} {{}} not found", id)).with_format(format))?;

    if let Err(validation_errs) = input.validate() {{
        let errors = validation_errors_to_vec(&validation_errs);
        return Err(AppError::Validation(errors).with_format(format));
    }}

    let updated = input
        .apply_to(existing.into_active_model())
        .update(&state.db)
        .await
        .map_err(|e| AppError::from(e).with_format(format))?;

    let show_url = format!("/{plural}/{{}}", id);
    Ok(ActionResponse::new(format, updated)
        .with_title(format!("{model_name} #{{}} Updated", id))
        .with_canonical_url(show_url.clone())
        .with_html_redirect(show_url)
        .with_flash("{model_name} updated successfully"))
}}

/// `DELETE /{plural}/:id` (`.html`, `.json`, `.ai`)
pub async fn destroy(
    State(state): State<AppState>,
{auth_param}    Format(format): Format,
    Path(raw_id): Path<String>,
) -> Result<ActionResponse<DeleteResult>, FormattedError> {{
{write_guard}    let id = parse_id_param(&raw_id, format)?;
    let existing = Entity::find_by_id(id)
        .one(&state.db)
        .await
        .map_err(|e| AppError::from(e).with_format(format))?
        .ok_or_else(|| AppError::NotFound(format!("{model_name} {{}} not found", id)).with_format(format))?;

    existing
        .delete(&state.db)
        .await
        .map_err(|e| AppError::from(e).with_format(format))?;

    Ok(ActionResponse::new(format, DeleteResult {{ deleted: true, id }})
        .with_title("{model_name} Deleted")
        .with_canonical_url("/{plural}")
        .with_html_redirect("/{plural}")
        .with_flash("{model_name} deleted successfully"))
}}
"#,
        singular = singular,
        plural = plural,
        model_name = model_name,
        plural_pascal = plural_pascal,
        auth_param = auth_param,
        read_guard = read_guard,
        write_guard = write_guard,
    )
}

fn fields_to_json_schema(fields: &[FieldSpec]) -> serde_json::Value {
    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();
    for f in fields {
        let prop = match f.field_type {
            FieldType::String | FieldType::Text => {
                serde_json::json!({ "type": "string", "minLength": 1 })
            }
            FieldType::Int | FieldType::References => {
                serde_json::json!({ "type": "integer", "format": "int32" })
            }
            FieldType::BigInt => {
                serde_json::json!({ "type": "integer", "format": "int64" })
            }
            FieldType::Decimal => {
                serde_json::json!({ "type": "string" })
            }
            FieldType::Bool => {
                serde_json::json!({ "type": "boolean", "default": false })
            }
            FieldType::DateTime => {
                serde_json::json!({ "type": "string", "format": "date-time" })
            }
        };
        properties.insert(f.column_name.clone(), prop);
        if !matches!(f.field_type, FieldType::Bool) {
            required.push(serde_json::Value::String(f.column_name.clone()));
        }
    }
    serde_json::json!({
        "type": "object",
        "properties": properties,
        "required": required,
    })
}

fn render_scaffold_test_rs(
    app_crate: &str,
    singular: &str,
    plural: &str,
    fields: &[FieldSpec],
    protected: bool,
) -> String {
    let has_references = fields.iter().any(|f| f.references_table.is_some());
    let fk_import = if has_references {
        "use sea_orm::ConnectionTrait;\n"
    } else {
        ""
    };
    let fk_setup = if has_references {
        "\n        // Disable FK checks in this isolated test so `references` fields work without seeding parent tables.\n        db.execute_unprepared(\"PRAGMA foreign_keys = OFF\")\n            .await\n            .expect(\"failed to disable foreign keys\");"
    } else {
        ""
    };

    let create_json_fields: String = fields
        .iter()
        .map(|f| format!("        \"{}\": {},\n", f.column_name, f.sample_json_value(false)))
        .collect();
    let update_json_fields: String = fields
        .iter()
        .map(|f| format!("        \"{}\": {},\n", f.column_name, f.sample_json_value(true)))
        .collect();
    let create_form_fields: String = fields
        .iter()
        .map(|f| {
            format!(
                "            (\"{}\", \"{}\"),\n",
                f.column_name,
                f.sample_form_value(false)
            )
        })
        .collect();

    if protected {
        return format!(
            r#"//! Auto-generated protected CRUD & CSRF integration tests for `/{plural}`.

use ferrik::axum::http::StatusCode;
use ferrik::config::AppConfig;
use ferrik::testing::TestApp;
use migration::{{Migrator, MigratorTrait}};
{fk_import}use serde_json::Value;

async fn spawn_app() -> TestApp {{
    TestApp::spawn_with(|db| async move {{
        Migrator::up(&db, None).await.expect("migrations failed");{fk_setup}
        {app}::build_router(db, AppConfig::default())
    }})
    .await
}}

#[tokio::test]
async fn {plural}_protected_crud_enforces_auth_and_csrf() {{
    let app = spawn_app().await;

    // 1. Unauthenticated requests are rejected with 401
    app.get_json("/{plural}.json")
        .await
        .assert_status(StatusCode::UNAUTHORIZED);
    let payload = serde_json::json!({{
{create_json_fields}    }});
    app.post_json("/{plural}.json", &payload)
        .await
        .assert_status(StatusCode::UNAUTHORIZED);

    // 2. Authenticated human session without CSRF token is rejected with 403
    app.as_human("dev-user")
        .without_csrf()
        .post_form(
            "/{plural}",
            &[
{create_form_fields}            ],
        )
        .await
        .assert_status(StatusCode::FORBIDDEN);

    // 3. Authenticated human session with valid session + CSRF performs full CRUD
    let human = app.as_human("dev-user");
    human
        .get_html("/{plural}/new")
        .await
        .assert_ok()
        .assert_contains("name=\"_csrf_token\"");

    let created: Value = human
        .post_json("/{plural}.json", &payload)
        .await
        .assert_status(StatusCode::CREATED)
        .json();
    let id = created["id"].as_i64().expect("missing id");

    let updated_payload = serde_json::json!({{
{update_json_fields}    }});
    human
        .put_json(&format!("/{plural}/{{}}.json", id), &updated_payload)
        .await
        .assert_ok();

    human
        .post_form(
            "/{plural}",
            &[
{create_form_fields}            ],
        )
        .await
        .assert_status(StatusCode::SEE_OTHER);

    let deleted: Value = human
        .delete(&format!("/{plural}/{{}}.json", id))
        .await
        .assert_ok()
        .json();
    assert_eq!(deleted["deleted"], true);
}}
"#,
            app = app_crate,
            plural = plural,
            fk_import = fk_import,
            fk_setup = fk_setup,
            create_json_fields = create_json_fields,
            update_json_fields = update_json_fields,
            create_form_fields = create_form_fields,
        );
    }

    let has_string_validation = fields
        .iter()
        .any(|f| matches!(f.field_type, FieldType::String | FieldType::Text));

    let validation_block = if has_string_validation {
        let invalid_json_fields: String = fields
            .iter()
            .map(|f| {
                let val = match f.field_type {
                    FieldType::String | FieldType::Text => "\"\"".to_string(),
                    _ => f.sample_json_value(false),
                };
                format!("        \"{}\": {},\n", f.column_name, val)
            })
            .collect();
        format!(
            r#"
#[tokio::test]
async fn {plural}_rejects_invalid_payload_with_422() {{
    let app = spawn_app().await;

    let invalid = serde_json::json!({{
{invalid_json_fields}    }});

    app.post_json("/{plural}.json", &invalid)
        .await
        .assert_status(StatusCode::UNPROCESSABLE_ENTITY);
}}
"#,
            plural = plural,
            invalid_json_fields = invalid_json_fields,
        )
    } else {
        String::new()
    };

    format!(
        r#"//! Auto-generated full-stack CRUD integration tests for `/{plural}` (HTML, JSON, `.ai`, and 422).

use ferrik::axum::http::StatusCode;
use ferrik::config::AppConfig;
use ferrik::testing::TestApp;
use migration::{{Migrator, MigratorTrait}};
{fk_import}use serde_json::Value;

async fn spawn_app() -> TestApp {{
    TestApp::spawn_with(|db| async move {{
        Migrator::up(&db, None).await.expect("migrations failed");{fk_setup}
        {app}::build_router(db, AppConfig::default())
    }})
    .await
}}

#[tokio::test]
async fn {plural}_full_crud_across_json_html_and_ai() {{
    let app = spawn_app().await;

    // 1. Index starts empty in HTML, JSON, and AI
    app.get_html("/{plural}").await.assert_ok();
    let list: Vec<Value> = app.get_json("/{plural}.json").await.assert_ok().json();
    assert!(list.is_empty());
    app.get_ai("/{plural}.ai")
        .await
        .assert_ok()
        .assert_has_action("create_{singular}");

    // 2. Create via JSON
    let payload = serde_json::json!({{
{create_json_fields}    }});
    let created: Value = app
        .post_json("/{plural}.json", &payload)
        .await
        .assert_status(StatusCode::CREATED)
        .json();
    let id = created["id"].as_i64().expect("missing id");

    // 3. Show in HTML, JSON, and AI
    app.get_html(&format!("/{plural}/{{}}", id))
        .await
        .assert_ok()
        .assert_header_contains("link", "/.well-known/ferrik-agent.json");
    let shown: Value = app
        .get_json(&format!("/{plural}/{{}}.json", id))
        .await
        .assert_ok()
        .json();
    assert_eq!(shown["id"], id);
    app.get_ai(&format!("/{plural}/{{}}.ai", id))
        .await
        .assert_ok()
        .assert_has_action("update_{singular}")
        .assert_has_action("delete_{singular}");

    // 4. New and Edit views
    app.get_html("/{plural}/new").await.assert_ok();
    app.get_html(&format!("/{plural}/{{}}/edit", id)).await.assert_ok();

    // 5. Update via JSON
    let updated_payload = serde_json::json!({{
{update_json_fields}    }});
    let updated: Value = app
        .put_json(&format!("/{plural}/{{}}.json", id), &updated_payload)
        .await
        .assert_ok()
        .json();
    assert_eq!(updated["id"], id);

    // 6. Create via HTML form (PRG 303 redirect)
    app.post_form(
        "/{plural}",
        &[
{create_form_fields}        ],
    )
    .await
    .assert_status(StatusCode::SEE_OTHER);

    // 7. Delete via JSON
    let deleted: Value = app
        .delete(&format!("/{plural}/{{}}.json", id))
        .await
        .assert_ok()
        .json();
    assert_eq!(deleted["deleted"], true);

    // 8. Show deleted record returns 404
    app.get_json(&format!("/{plural}/{{}}.json", id))
        .await
        .assert_status(StatusCode::NOT_FOUND);
}}
{validation_block}"#,
        app = app_crate,
        singular = singular,
        plural = plural,
        fk_import = fk_import,
        fk_setup = fk_setup,
        create_json_fields = create_json_fields,
        update_json_fields = update_json_fields,
        create_form_fields = create_form_fields,
        validation_block = validation_block,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{DatabaseDriver, NewArgs};
    use crate::commands::new;
    use crate::generators::fields::parse_fields;
    use tempfile::tempdir;

    fn scaffold_project(name: &str, css: CssFramework) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempdir().unwrap();
        new::run(
            NewArgs {
                app_name: name.to_string(),
                db: DatabaseDriver::Sqlite,
                css,
                skip_tailwind: false,
                ferrik_path: None,
                path: Some(dir.path().to_path_buf()),
            },
            true,
        )
        .unwrap();
        let root = dir.path().join(name);
        let fields = parse_fields(&[
            "title:string".to_string(),
            "body:text".to_string(),
            "published:bool".to_string(),
        ])
        .unwrap();
        generate(&root, "Post", &fields, false, true, false).unwrap();
        (dir, root)
    }

    #[test]
    fn generates_tailwind_styled_views_for_tailwind_projects() {
        let (_dir, root) = scaffold_project("tw_blog", CssFramework::Tailwind);
        for file in ["index.html", "show.html", "new.html", "edit.html", "_form.html"] {
            let html = fs::read_to_string(root.join("templates/posts").join(file)).unwrap();
            assert!(html.contains("class=\""), "{} should contain Tailwind classes", file);
            assert!(!html.contains("<script"), "{} must stay Zero-JS", file);
        }
        let form = fs::read_to_string(root.join("templates/posts/_form.html")).unwrap();
        assert!(form.contains("bg-white"));
        assert!(form.contains("accent-brand-600"));
        let show = fs::read_to_string(root.join("templates/posts/show.html")).unwrap();
        assert!(show.contains("<dl "));
    }

    #[test]
    fn generates_classless_semantic_views_for_plain_projects() {
        let (_dir, root) = scaffold_project("plain_blog", CssFramework::Plain);
        for file in ["index.html", "show.html", "new.html", "edit.html", "_form.html"] {
            let html = fs::read_to_string(root.join("templates/posts").join(file)).unwrap();
            assert!(
                !html.contains("class=\""),
                "{} should remain classless in plain CSS projects",
                file
            );
        }
    }
}
