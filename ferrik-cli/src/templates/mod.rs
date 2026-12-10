//! Code and configuration templates for `ferrik new`.

use crate::cli::{CssFramework, DatabaseDriver};
use std::path::Path;

/// Context used to render all files for a newly scaffolded Ferrik application.
pub struct NewAppContext {
    pub app_name: String,
    pub db: DatabaseDriver,
    pub css: CssFramework,
    pub ferrik_core_dep: String,
}

impl NewAppContext {
    pub fn new(app_name: String, db: DatabaseDriver, ferrik_core_path: Option<&Path>) -> Self {
        Self::with_css(app_name, db, CssFramework::default(), ferrik_core_path)
    }

    pub fn with_css(
        app_name: String,
        db: DatabaseDriver,
        css: CssFramework,
        ferrik_core_path: Option<&Path>,
    ) -> Self {
        let feature = db.cargo_feature();
        let ferrik_core_dep = match ferrik_core_path {
            Some(path) => format!(
                "ferrik = {{ package = \"ferrik-core\", path = {:?}, default-features = false, features = [\"{}\"] }}",
                path.display().to_string(),
                feature
            ),
            None => format!(
                "ferrik = {{ package = \"ferrik-core\", version = \"{}\", default-features = false, features = [\"{}\"] }}",
                env!("CARGO_PKG_VERSION"),
                feature
            ),
        };

        Self {
            app_name,
            db,
            css,
            ferrik_core_dep,
        }
    }

    pub fn migration_sqlx_feature(&self) -> &'static str {
        match self.db {
            DatabaseDriver::Sqlite => "sqlx-sqlite",
            DatabaseDriver::Postgres => "sqlx-postgres",
            DatabaseDriver::Mysql => "sqlx-mysql",
        }
    }
}

pub fn cargo_toml(ctx: &NewAppContext) -> String {
    format!(
        r#"[workspace]
members = ["migration"]

[package]
name = "{app}"
version = "0.1.0"
edition = "2021"

[dependencies]
{ferrik_dep}
migration = {{ path = "migration" }}
askama = "0.16"
axum = {{ version = "0.8", features = ["multipart"] }}
chrono = {{ version = "0.4", features = ["serde"] }}
rust_decimal = {{ version = "1.36", features = ["serde-with-str"] }}
schemars = {{ version = "1.2", features = ["chrono04", "rust_decimal1"] }}
sea-orm = {{ version = "2.0", default-features = false, features = ["runtime-tokio-rustls", "macros", "with-chrono", "with-rust_decimal", "{sqlx_feat}"] }}
sea-orm-migration = {{ version = "2.0", default-features = false, features = ["runtime-tokio-rustls", "{sqlx_feat}"] }}
serde = {{ version = "1.0", features = ["derive"] }}
serde_json = "1.0.157"
tokio = {{ version = "1.40", features = ["full"] }}
tower-http = {{ version = "0.7", features = ["fs", "trace"] }}
tracing = "0.1"
tracing-subscriber = {{ version = "0.3", features = ["env-filter"] }}
validator = {{ version = "0.21", features = ["derive"] }}
"#,
        app = ctx.app_name,
        ferrik_dep = ctx.ferrik_core_dep,
        sqlx_feat = ctx.migration_sqlx_feature(),
    )
}

pub fn migration_cargo_toml(ctx: &NewAppContext) -> String {
    format!(
        r#"[package]
name = "migration"
version = "0.1.0"
edition = "2021"
publish = false

[lib]
name = "migration"
path = "src/lib.rs"

[[bin]]
name = "ferrik-migrate"
path = "src/main.rs"

[dependencies]
dotenvy = "0.15"
sea-orm-migration = {{ version = "2.0", default-features = false, features = ["runtime-tokio-rustls", "{sqlx_feat}"] }}
tokio = {{ version = "1.40", features = ["macros", "rt-multi-thread"] }}
"#,
        sqlx_feat = ctx.migration_sqlx_feature(),
    )
}

pub fn migration_lib_rs() -> String {
    r#"//! SeaORM migration registry for this Ferrik application.

pub use sea_orm_migration::prelude::*;

// ferrik:migration_mods

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            // ferrik:migrations
        ]
    }
}
"#
    .to_string()
}

pub fn migration_main_rs() -> String {
    r#"//! Migration runner invoked by `ferrik db migrate` and `ferrik db rollback`.

use migration::{Migrator, MigratorTrait};
use sea_orm_migration::sea_orm::Database;
use std::path::Path;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let _ = dotenvy::dotenv();
    let args: Vec<String> = std::env::args().collect();
    let action = args.get(1).map(String::as_str).unwrap_or("up");

    let db_url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "sqlite://storage/development.sqlite3?mode=rwc".to_string());

    if let Some(rest) = db_url.strip_prefix("sqlite://") {
        let path_part = rest.split('?').next().unwrap_or("");
        if !path_part.is_empty() && path_part != ":memory:" {
            if let Some(parent) = Path::new(path_part).parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }
        }
    }

    let db = Database::connect(&db_url).await?;

    match action {
        "up" => {
            Migrator::up(&db, None).await?;
            println!("Migrations applied successfully.");
        }
        "down" => {
            let steps: u32 = args
                .get(2)
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(1);
            Migrator::down(&db, Some(steps)).await?;
            println!("Rolled back {} migration(s).", steps);
        }
        other => {
            eprintln!("Unknown migration action: {}", other);
            std::process::exit(1);
        }
    }

    Ok(())
}
"#
    .to_string()
}

pub fn app_toml(ctx: &NewAppContext) -> String {
    format!(
        r#"name = "{app}"
environment = "development"
host = "127.0.0.1"
port = 3000
ai_discovery = true
mcp_enabled = true
mcp_allow_anonymous = false
max_body_bytes = 1048576
request_timeout_secs = 30
rate_limit_per_minute = 120
# CSS strategy used by generators and `ferrik css build`: "tailwind" or "plain".
css = "{css}"
"#,
        app = ctx.app_name,
        css = ctx.css.as_str(),
    )
}

pub fn database_toml(ctx: &NewAppContext) -> String {
    format!(
        r#"url = "{url}"
max_connections = 10
min_connections = 1
"#,
        url = ctx.db.default_url(&ctx.app_name)
    )
}

pub fn storage_toml() -> String {
    r#"# ActiveStorage-inspired file storage configuration.
# Override active service with FERRIK_STORAGE_SERVICE=s3.
default_service = "local"
max_file_size_bytes = 10485760

[services.local]
adapter = "local"
root = "storage/blobs"
# public_base_url = "https://example.com"

# Uncomment to enable Amazon S3, MinIO, Cloudflare R2, or DigitalOcean Spaces:
# [services.s3]
# adapter = "s3"
# bucket = "my-app-uploads"
# region = "us-east-1"
# endpoint = "http://127.0.0.1:9000"
# force_path_style = true
# prefix = "uploads"
"#
    .to_string()
}

pub fn cache_toml(ctx: &NewAppContext) -> String {
    format!(
        r#"# Rails ActiveSupport::Cache-inspired configuration.
# Override active store with FERRIK_CACHE_STORE=redis or FERRIK_CACHE_STORE=memcached.
default_store = "memory_store"
namespace = "{app}"
default_ttl_secs = 300

[stores.memory_store]
adapter = "memory_store"
max_entries = 10000

# Uncomment to enable Redis:
# [stores.redis]
# adapter = "redis"
# url = "redis://127.0.0.1:6379/0"
# timeout_ms = 2000

# Uncomment to enable Memcached:
# [stores.memcached]
# adapter = "memcached"
# servers = ["127.0.0.1:11211"]
# timeout_ms = 2000
"#,
        app = ctx.app_name
    )
}

pub fn env_file(ctx: &NewAppContext) -> String {
    format!(
        r#"FERRIK_ENV=development
FERRIK_HOST=127.0.0.1
FERRIK_PORT=3000
FERRIK_SECRET_KEY={secret}
DATABASE_URL={url}
"#,
        secret = ferrik_core::config::generate_secret_key(),
        url = ctx.db.default_url(&ctx.app_name)
    )
}

pub fn env_example_file(ctx: &NewAppContext) -> String {
    format!(
        r#"FERRIK_ENV=development
FERRIK_HOST=127.0.0.1
FERRIK_PORT=3000
FERRIK_SECRET_KEY=replace-with-32-byte-hex-secret-in-production
DATABASE_URL={url}
# FERRIK_STORAGE_SERVICE=local
# FERRIK_STORAGE_ROOT=storage/blobs
# FERRIK_S3_BUCKET=my-app-uploads
# FERRIK_S3_REGION=us-east-1
# FERRIK_S3_ENDPOINT=http://127.0.0.1:9000
# AWS_ACCESS_KEY_ID=
# AWS_SECRET_ACCESS_KEY=
# FERRIK_CACHE_STORE=memory_store
# REDIS_URL=redis://127.0.0.1:6379/0
# MEMCACHED_SERVERS=127.0.0.1:11211
"#,
        url = ctx.db.default_url(&ctx.app_name)
    )
}

pub fn ferrik_manifest_json(ctx: &NewAppContext) -> String {
    let manifest = serde_json::json!({
        "app_name": ctx.app_name,
        "version": "0.1.0",
        "ferrik_protocol": "1.0",
        "routes": [
            { "method": "GET", "path": "/", "controller": "home_controller::index", "formats": ["html", "json", "ai"] },
            { "method": "GET", "path": "/index.json", "controller": "home_controller::index", "formats": ["json"] },
            { "method": "GET", "path": "/ai", "controller": "home_controller::index", "formats": ["ai"] },
            { "method": "GET", "path": "/.well-known/ferrik-agent.json", "controller": "discovery", "formats": ["json"] }
        ],
        "models": [],
        "mcp_tools": []
    });
    serde_json::to_string_pretty(&manifest).unwrap_or_else(|_| "{}".to_string()) + "\n"
}

pub fn ferrik_schema_json(ctx: &NewAppContext) -> String {
    let schema = serde_json::json!({
        "database_driver": ctx.db.as_str(),
        "tables": []
    });
    serde_json::to_string_pretty(&schema).unwrap_or_else(|_| "{}".to_string()) + "\n"
}

pub fn gitignore() -> String {
    r#"/target
**/*.rs.bk
storage/*.sqlite3
storage/*.sqlite3-shm
storage/*.sqlite3-wal
storage/blobs/
.env
.ferrik/bin/
node_modules/
"#
    .to_string()
}

pub fn styles_css() -> String {
    r#"/* Minimal semantic CSS for Ferrik Zero-JS views */
:root {
  color-scheme: light dark;
  font-family: system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
  line-height: 1.6;
}

body {
  max-width: 56rem;
  margin: 0 auto;
  padding: 2rem 1.25rem;
}

header, footer {
  border-bottom: 1px solid color-mix(in srgb, currentColor 15%, transparent);
  padding-bottom: 1rem;
  margin-bottom: 2rem;
}

footer {
  border-bottom: none;
  border-top: 1px solid color-mix(in srgb, currentColor 15%, transparent);
  margin-top: 3rem;
  padding-top: 1rem;
  font-size: 0.9rem;
}

nav {
  display: flex;
  gap: 1rem;
  flex-wrap: wrap;
}

table {
  width: 100%;
  border-collapse: collapse;
  margin: 1rem 0;
}

th, td {
  text-align: left;
  padding: 0.5rem 0.75rem;
  border-bottom: 1px solid color-mix(in srgb, currentColor 15%, transparent);
}

form {
  display: grid;
  gap: 1rem;
  max-width: 36rem;
}

label {
  display: grid;
  gap: 0.25rem;
  font-weight: 600;
}

input, textarea, select, button {
  font: inherit;
  padding: 0.5rem 0.75rem;
}

section[role="alert"] {
  border: 1px solid #c62828;
  padding: 0.75rem 1rem;
  margin-bottom: 1rem;
}
"#
    .to_string()
}

/// Initial `public/styles.css` for the selected CSS strategy.
///
/// For Tailwind apps this is a semantic fallback stylesheet that keeps the app readable until
/// `ferrik css build` (or `ferrik serve`) compiles Tailwind and overwrites it.
pub fn public_styles_css(ctx: &NewAppContext) -> String {
    match ctx.css {
        CssFramework::Plain => styles_css(),
        CssFramework::Tailwind => format!(
            "/* Placeholder stylesheet: run `ferrik css build` (or `ferrik serve`) to compile\n * Tailwind CSS from assets/tailwind/application.css into this file. */\n{}",
            styles_css()
        ),
    }
}

/// Tailwind CSS v4 entrypoint compiled by `ferrik css build` into `public/styles.css`.
pub fn tailwind_application_css() -> String {
    r#"/*
 * Tailwind CSS v4 entrypoint for this Ferrik application.
 *
 * Compiled into public/styles.css by `ferrik css build` (one-off), `ferrik css build --watch`,
 * or automatically by `ferrik serve`. The output is a static, same-origin stylesheet, so it
 * stays compatible with Ferrik's Zero-JS Content-Security-Policy (`style-src 'self'`).
 *
 * Docs: https://tailwindcss.com/docs
 */
@import "tailwindcss" source(none);

/* Scan Askama templates (and Rust sources rendering class names) for utility classes. */
@source "../../templates";
@source "../../src";

@theme {
  --font-sans: ui-sans-serif, system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;

  --color-brand-50: oklch(98% 0.016 73.684);
  --color-brand-100: oklch(95.4% 0.038 75.164);
  --color-brand-200: oklch(90.1% 0.076 70.697);
  --color-brand-300: oklch(83.7% 0.128 66.29);
  --color-brand-400: oklch(75% 0.183 55.934);
  --color-brand-500: oklch(70.5% 0.213 47.604);
  --color-brand-600: oklch(64.6% 0.222 41.116);
  --color-brand-700: oklch(55.3% 0.195 38.402);
  --color-brand-800: oklch(47% 0.157 37.304);
  --color-brand-900: oklch(40.8% 0.123 38.172);
  --color-brand-950: oklch(26.6% 0.079 36.259);
}

/*
 * Semantic defaults so class-free generated views (scaffolds, controllers) look polished
 * out of the box. Utility classes in your templates always win over these base styles.
 */
@layer base {
  html {
    color-scheme: light dark;
    @apply antialiased;
  }

  body {
    @apply bg-slate-50 text-slate-800 dark:bg-slate-950 dark:text-slate-200;
  }

  main h1 {
    @apply text-3xl font-bold tracking-tight text-slate-900 dark:text-white;
  }

  main h2 {
    @apply text-xl font-semibold text-slate-900 dark:text-white;
  }

  main h3 {
    @apply text-lg font-semibold text-slate-900 dark:text-white;
  }

  main p {
    @apply leading-7;
  }

  main a {
    @apply font-medium text-brand-600 underline-offset-4 hover:underline dark:text-brand-400;
  }

  main article > * + *,
  main > header + * {
    @apply mt-6;
  }

  main > header {
    @apply flex flex-wrap items-center justify-between gap-4;
  }

  main table {
    @apply w-full overflow-hidden rounded-lg bg-white text-left text-sm shadow-sm ring-1 ring-slate-200 dark:bg-slate-900 dark:ring-slate-800;
  }

  main thead {
    @apply bg-slate-100 dark:bg-slate-800/60;
  }

  main th {
    @apply px-4 py-3 font-semibold text-slate-900 dark:text-white;
  }

  main td {
    @apply border-t border-slate-100 px-4 py-3 dark:border-slate-800;
  }

  main td > * + * {
    @apply ml-3;
  }

  main form {
    @apply grid max-w-xl gap-5;
  }

  main td form,
  main nav form {
    @apply inline-flex max-w-none;
  }

  main label {
    @apply grid gap-1.5 text-sm font-medium text-slate-700 dark:text-slate-300;
  }

  main input:not([type="checkbox"], [type="radio"], [type="submit"]),
  main textarea,
  main select {
    @apply block w-full rounded-md border border-slate-300 bg-white px-3 py-2 text-base text-slate-900 shadow-sm focus:border-brand-500 focus:ring-2 focus:ring-brand-500/30 focus:outline-none dark:border-slate-700 dark:bg-slate-900 dark:text-white;
  }

  main input[type="checkbox"],
  main input[type="radio"] {
    @apply size-4 accent-brand-600;
  }

  main button,
  main input[type="submit"] {
    @apply inline-flex w-fit cursor-pointer items-center justify-center rounded-md bg-brand-600 px-4 py-2 text-sm font-semibold text-white shadow-sm transition-colors hover:bg-brand-500 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-brand-600;
  }

  main td button,
  main nav button {
    @apply bg-red-600 px-3 py-1 text-xs hover:bg-red-500 focus-visible:outline-red-600;
  }

  main nav {
    @apply flex flex-wrap items-center gap-4;
  }

  main section[role="alert"] {
    @apply rounded-lg border border-red-200 bg-red-50 p-4 text-sm text-red-800 dark:border-red-900 dark:bg-red-950/50 dark:text-red-200;
  }

  main section[role="alert"] h2 {
    @apply text-base text-red-900 dark:text-red-100;
  }

  main section[role="alert"] ul {
    @apply mt-2 list-disc pl-5;
  }
}
"#
    .to_string()
}

/// Base HTML layout for the selected CSS strategy.
pub fn layout_application_html(ctx: &NewAppContext) -> String {
    match ctx.css {
        CssFramework::Plain => template_layout_application_html(),
        CssFramework::Tailwind => template_layout_application_tailwind_html(),
    }
}

/// Validation errors partial for the selected CSS strategy.
pub fn shared_errors_html(ctx: &NewAppContext) -> String {
    match ctx.css {
        CssFramework::Plain => template_shared_errors_html(),
        CssFramework::Tailwind => template_shared_errors_tailwind_html(),
    }
}

/// Home page template for the selected CSS strategy.
pub fn home_index_html(ctx: &NewAppContext) -> String {
    match ctx.css {
        CssFramework::Plain => template_home_index_html(),
        CssFramework::Tailwind => template_home_index_tailwind_html(),
    }
}

pub fn template_layout_application_tailwind_html() -> String {
    r#"<!DOCTYPE html>
<html lang="en" class="h-full">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>{% block title %}Ferrik{% endblock %}</title>
  <link rel="stylesheet" href="/public/styles.css">
  <link rel="agent-manifest" href="/.well-known/ferrik-agent.json">
  <link rel="alternate" type="text/markdown" href="/ai">
</head>
<body class="flex min-h-full flex-col">
  <header class="border-b border-slate-200 bg-white dark:border-slate-800 dark:bg-slate-900">
    <nav aria-label="Primary" class="mx-auto flex w-full max-w-5xl flex-wrap items-center gap-x-6 gap-y-2 px-6 py-4 text-sm font-medium">
      <a href="/" class="mr-auto text-base font-bold tracking-tight text-slate-900 dark:text-white">Home</a>
      <a href="/index.json" class="text-slate-600 transition-colors hover:text-brand-600 dark:text-slate-300 dark:hover:text-brand-400">JSON API</a>
      <a href="/ai" class="text-slate-600 transition-colors hover:text-brand-600 dark:text-slate-300 dark:hover:text-brand-400">AI View</a>
      <a href="/.well-known/ferrik-agent.json" class="text-slate-600 transition-colors hover:text-brand-600 dark:text-slate-300 dark:hover:text-brand-400">Agent Manifest</a>
    </nav>
  </header>
  <main class="mx-auto w-full max-w-5xl flex-1 px-6 py-10">
    {% block content %}{% endblock %}
  </main>
  <footer class="border-t border-slate-200 py-6 text-center text-sm text-slate-500 dark:border-slate-800 dark:text-slate-400">
    <p>Powered by Ferrik — AI-first full-stack MVC web framework in Rust.</p>
  </footer>
</body>
</html>
"#
    .to_string()
}

pub fn template_shared_errors_tailwind_html() -> String {
    r#"{% if !errors.is_empty() %}
<section role="alert" aria-label="Validation errors" class="rounded-lg border border-red-200 bg-red-50 p-4 text-sm text-red-800 dark:border-red-900 dark:bg-red-950/50 dark:text-red-200">
  <h2 class="text-base font-semibold text-red-900 dark:text-red-100">Please fix the following errors:</h2>
  <ul class="mt-2 list-disc space-y-1 pl-5">
    {% for error in errors %}
    <li>{{ error }}</li>
    {% endfor %}
  </ul>
</section>
{% endif %}
"#
    .to_string()
}

pub fn template_home_index_tailwind_html() -> String {
    r#"{% extends "layouts/application.html" %}

{% block title %}{{ app_name }} — Ferrik{% endblock %}

{% block content %}
<article class="space-y-10">
  <section class="rounded-2xl bg-gradient-to-br from-brand-500 to-brand-700 px-8 py-12 text-white shadow-lg">
    <p class="text-sm font-semibold tracking-widest text-brand-100 uppercase">Ferrik v{{ version }}</p>
    <h1 class="mt-2 text-4xl font-bold tracking-tight text-white">Welcome to {{ app_name }}</h1>
    <p class="mt-4 max-w-2xl text-lg text-brand-50">Your Ferrik v{{ version }} application is up and running — serving HTML for humans, JSON for clients, and AI-native Markdown for agents.</p>
  </section>

  <section aria-label="Application status" class="grid gap-4 sm:grid-cols-2">
    <div class="rounded-xl bg-white p-6 shadow-sm ring-1 ring-slate-200 dark:bg-slate-900 dark:ring-slate-800">
      <h2 class="text-sm font-medium text-slate-500 dark:text-slate-400">Framework</h2>
      <p class="mt-1 text-2xl font-semibold text-slate-900 dark:text-white">Ferrik v{{ version }}</p>
    </div>
    <div class="rounded-xl bg-white p-6 shadow-sm ring-1 ring-slate-200 dark:bg-slate-900 dark:ring-slate-800">
      <h2 class="text-sm font-medium text-slate-500 dark:text-slate-400">Database</h2>
      <p class="mt-1 text-2xl font-semibold text-slate-900 dark:text-white">{{ database }}</p>
    </div>
  </section>

  <section aria-label="Endpoints" class="grid gap-4 sm:grid-cols-3">
    <a href="/index.json" class="group rounded-xl bg-white p-6 no-underline shadow-sm ring-1 ring-slate-200 transition hover:ring-brand-500 dark:bg-slate-900 dark:ring-slate-800">
      <h2 class="font-semibold text-slate-900 group-hover:text-brand-600 dark:text-white">JSON API</h2>
      <p class="mt-1 font-mono text-sm text-slate-500 dark:text-slate-400">/index.json</p>
    </a>
    <a href="/ai" class="group rounded-xl bg-white p-6 no-underline shadow-sm ring-1 ring-slate-200 transition hover:ring-brand-500 dark:bg-slate-900 dark:ring-slate-800">
      <h2 class="font-semibold text-slate-900 group-hover:text-brand-600 dark:text-white">AI Entrypoint</h2>
      <p class="mt-1 font-mono text-sm text-slate-500 dark:text-slate-400">/ai</p>
    </a>
    <a href="/.well-known/ferrik-agent.json" class="group rounded-xl bg-white p-6 no-underline shadow-sm ring-1 ring-slate-200 transition hover:ring-brand-500 dark:bg-slate-900 dark:ring-slate-800">
      <h2 class="font-semibold text-slate-900 group-hover:text-brand-600 dark:text-white">Agent Manifest</h2>
      <p class="mt-1 font-mono text-sm text-slate-500 dark:text-slate-400">/.well-known/ferrik-agent.json</p>
    </a>
  </section>
</article>
{% endblock %}
"#
    .to_string()
}

pub fn src_main_rs(ctx: &NewAppContext) -> String {
    format!(
        r#"//! Application entrypoint: loads configuration, initializes database & migrations, and starts Axum.

use ferrik::config::{{AppConfig, DatabaseConfig}};
use ferrik::db;
use migration::{{Migrator, MigratorTrait}};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {{
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let app_config = AppConfig::load()?;
    let db_config = DatabaseConfig::load()?;

    let conn = db::connect_with_config(&db_config).await?;
    Migrator::up(&conn, None).await?;

    let addr = app_config.bind_addr();
    let base_url = format!("http://{{}}", addr);
    let router = {app}::build_router(conn, app_config.clone());

    println!(
        "Ferrik v{{}} running in {{}} mode",
        ferrik::VERSION,
        app_config.environment
    );
    println!("-> Human Web UI:    {{}}", base_url);
    println!("-> JSON API:        {{}}/index.json", base_url);
    println!("-> AI Agent Entry:  {{}}/ai", base_url);
    println!("-> Agent Manifest:  {{}}/.well-known/ferrik-agent.json", base_url);

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, router).await?;
    Ok(())
}}
"#,
        app = ctx.app_name
    )
}

pub fn src_lib_rs() -> String {
    r#"//! Application library exports for runtime execution and `ferrik::testing::TestApp`.

pub mod controllers;
pub mod errors;
pub mod models;
pub mod routes;
pub mod views;
// ferrik:lib_mods

use axum::Router;
use ferrik::cache::{CacheStore, HasCache};
use ferrik::config::{AppConfig, CacheConfig, StorageConfig};
use ferrik::storage::{HasStorage, StorageService};
use sea_orm::DatabaseConnection;

/// Shared application state injected into Axum handlers.
#[derive(Clone)]
pub struct AppState {
    pub db: DatabaseConnection,
    pub config: AppConfig,
    pub storage: StorageService,
    pub cache: CacheStore,
}

impl HasStorage for AppState {
    fn storage(&self) -> &StorageService {
        &self.storage
    }

    fn storage_db(&self) -> &DatabaseConnection {
        &self.db
    }
}

impl HasCache for AppState {
    fn cache(&self) -> &CacheStore {
        &self.cache
    }
}

// ferrik:default_auth_store
impl ferrik::auth::HasAgentKeyStore for AppState {
    fn agent_key_store(&self) -> std::sync::Arc<dyn ferrik::auth::AgentKeyStore> {
        std::sync::Arc::new(ferrik::auth::EmptyAgentKeyStore)
    }

    fn auth_secret_key(&self) -> &str {
        &self.config.secret_key
    }
}
// /ferrik:default_auth_store

/// Constructs the complete Axum router for this application.
pub fn build_router(db: DatabaseConnection, config: AppConfig) -> Router {
    let storage = StorageConfig::load()
        .and_then(|cfg| StorageService::from_config(&cfg, config.secret_key.clone()))
        .unwrap_or_else(|_| StorageService::local("storage/blobs", config.secret_key.clone()));
    let cache = CacheConfig::load()
        .and_then(|cfg| CacheStore::from_config(&cfg))
        .unwrap_or_else(|_| CacheStore::memory());
    let state = AppState {
        db,
        config,
        storage,
        cache,
    };
    routes::register(state)
}

/// Constructs the complete Axum router with a custom [`StorageService`] (useful in tests).
pub fn build_router_with_storage(
    db: DatabaseConnection,
    config: AppConfig,
    storage: StorageService,
) -> Router {
    let state = AppState {
        db,
        config,
        storage,
        cache: CacheStore::memory(),
    };
    routes::register(state)
}
"#
    .to_string()
}

pub fn src_routes_rs() -> String {
    r#"//! Central route registry for HTML, JSON, `.ai`, and AI discovery endpoints.

use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::get;
use axum::Router;
use ferrik::discovery::{discovery_router, AgentManifest};
use ferrik::error::format_errors_middleware;
use ferrik::mcp::{mount_mcp, McpServer};
use ferrik::security::{
    csrf_middleware, rate_limit_middleware, request_timeout_middleware,
    security_headers_middleware, CsrfConfig, RateLimiter, TimeoutConfig,
};
use tower_http::services::ServeDir;

use crate::controllers::home_controller;
// ferrik:controller_imports
use crate::AppState;

/// Registers all application routes, AI discovery endpoints, and the native `/mcp` server.
#[allow(unused_mut)]
pub fn register(state: AppState) -> Router {
    let ai_discovery = state.config.ai_discovery;
    let mcp_enabled = state.config.mcp_enabled;
    let mcp_allow_anonymous = state.config.mcp_allow_anonymous;
    let mcp_allowed_origins = state.config.mcp_allowed_origins.clone();

    let mut manifest = AgentManifest::new(state.config.name.clone(), env!("CARGO_PKG_VERSION"));
    // ferrik:manifest

    let mut mcp_server = McpServer::from_manifest(&manifest)
        .with_auth_required(!mcp_allow_anonymous)
        .with_allowed_origins(mcp_allowed_origins);
    // ferrik:mcp

    let mut router = Router::new()
        .route("/", get(home_controller::index))
        .route("/index.html", get(home_controller::index))
        .route("/index.json", get(home_controller::index))
        .route("/ai", get(home_controller::index));
    // ferrik:routes

    if ai_discovery {
        router = router.merge(discovery_router(manifest));
    }

    let csrf_config = CsrfConfig::new(state.config.secret_key.clone())
        .with_secure_cookie(state.config.environment.eq_ignore_ascii_case("production"));
    let max_body_bytes = state.config.max_body_bytes;
    let timeout_config = TimeoutConfig::from_secs(state.config.request_timeout_secs);
    let rate_limiter = RateLimiter::new(state.config.rate_limit_per_minute);

    let app_router = router
        .nest_service("/public", ServeDir::new("public"))
        .layer(middleware::from_fn(format_errors_middleware))
        .layer(middleware::from_fn_with_state(csrf_config, csrf_middleware))
        .with_state(state);

    let full_router = if mcp_enabled {
        mount_mcp(app_router, mcp_server)
    } else {
        app_router
    };

    full_router
        .layer(DefaultBodyLimit::max(max_body_bytes))
        .layer(middleware::from_fn_with_state(
            timeout_config,
            request_timeout_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            rate_limiter,
            rate_limit_middleware,
        ))
        .layer(middleware::from_fn(security_headers_middleware))
}
"#
    .to_string()
}

pub fn src_errors_rs() -> String {
    r#"//! Application error aliases delegating to `ferrik::error`.

pub use ferrik::error::{AppError, FormattedError};
"#
    .to_string()
}

pub fn src_controllers_mod_rs() -> String {
    r#"pub mod home_controller;
"#
    .to_string()
}

pub fn src_controllers_home_rs() -> String {
    r#"//! Default root controller serving `/`, `/index.json`, and `/ai`.

use axum::extract::State;
use ferrik::prelude::*;

use crate::views::home::HomeIndexTemplate;
use crate::AppState;

#[derive(Debug, Serialize)]
pub struct HomeStatus {
    pub status: &'static str,
    pub framework: &'static str,
    pub version: &'static str,
    pub database: &'static str,
}

/// Handles `GET /`, `GET /index.html`, `GET /index.json`, and `GET /ai`.
pub async fn index(
    State(state): State<AppState>,
    Format(format): Format,
) -> Result<ActionResponse<HomeStatus>, AppError> {
    let db_status = if state.db.ping().await.is_ok() {
        "connected"
    } else {
        "disconnected"
    };

    let payload = HomeStatus {
        status: "ok",
        framework: "ferrik",
        version: ferrik::VERSION,
        database: db_status,
    };

    let template = HomeIndexTemplate {
        app_name: state.config.name.clone(),
        version: ferrik::VERSION.to_string(),
        database: db_status.to_string(),
    };

    ActionResponse::new(format, payload)
        .with_title(format!("Welcome to {}", state.config.name))
        .with_canonical_url("/")
        .with_ai_alternate("/ai")
        .with_template(&template)?
        .with_action(ActionAffordance::new(
            "inspect_manifest",
            "GET",
            "/.well-known/ferrik-agent.json",
            "Retrieve the machine-readable Ferrik Agent Manifest",
        ))
        .with_action(ActionAffordance::new(
            "health_check",
            "GET",
            "/index.json",
            "Check application and database status as JSON",
        ))
        .into_ok()
}

trait IntoOk: Sized {
    fn into_ok(self) -> Result<Self, AppError> {
        Ok(self)
    }
}

impl<T: Serialize> IntoOk for ActionResponse<T> {}
"#
    .to_string()
}

pub fn src_models_mod_rs() -> String {
    r#"//! Database models and input DTOs.
"#
    .to_string()
}

pub fn src_views_mod_rs() -> String {
    r#"pub mod home;
"#
    .to_string()
}

pub fn src_views_home_rs() -> String {
    r#"//! Askama view templates for `HomeController`.

use askama::Template;

#[derive(Template)]
#[template(path = "home/index.html")]
pub struct HomeIndexTemplate {
    pub app_name: String,
    pub version: String,
    pub database: String,
}
"#
    .to_string()
}

pub fn template_layout_application_html() -> String {
    r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>{% block title %}Ferrik{% endblock %}</title>
  <link rel="stylesheet" href="/public/styles.css">
  <link rel="agent-manifest" href="/.well-known/ferrik-agent.json">
  <link rel="alternate" type="text/markdown" href="/ai">
</head>
<body>
  <header>
    <nav aria-label="Primary">
      <a href="/">Home</a>
      <a href="/index.json">JSON API</a>
      <a href="/ai">AI View</a>
      <a href="/.well-known/ferrik-agent.json">Agent Manifest</a>
    </nav>
  </header>
  <main>
    {% block content %}{% endblock %}
  </main>
  <footer>
    <p>Powered by Ferrik — AI-first full-stack MVC web framework in Rust.</p>
  </footer>
</body>
</html>
"#
    .to_string()
}

pub fn template_shared_errors_html() -> String {
    r#"{% if !errors.is_empty() %}
<section role="alert" aria-label="Validation errors">
  <h2>Please fix the following errors:</h2>
  <ul>
    {% for error in errors %}
    <li>{{ error }}</li>
    {% endfor %}
  </ul>
</section>
{% endif %}
"#
    .to_string()
}

pub fn template_home_index_html() -> String {
    r#"{% extends "layouts/application.html" %}

{% block title %}{{ app_name }} — Ferrik{% endblock %}

{% block content %}
<article>
  <h1>Welcome to {{ app_name }}</h1>
  <p>Your Ferrik v{{ version }} application is up and running.</p>
  <table>
    <thead>
      <tr>
        <th>Component</th>
        <th>Status / Endpoint</th>
      </tr>
    </thead>
    <tbody>
      <tr>
        <td>Framework</td>
        <td>Ferrik v{{ version }}</td>
      </tr>
      <tr>
        <td>Database</td>
        <td>{{ database }}</td>
      </tr>
      <tr>
        <td>JSON API</td>
        <td><a href="/index.json">/index.json</a></td>
      </tr>
      <tr>
        <td>AI Entrypoint</td>
        <td><a href="/ai">/ai</a></td>
      </tr>
      <tr>
        <td>Agent Manifest</td>
        <td><a href="/.well-known/ferrik-agent.json">/.well-known/ferrik-agent.json</a></td>
      </tr>
    </tbody>
  </table>
</article>
{% endblock %}
"#
    .to_string()
}

pub fn tests_home_test_rs(ctx: &NewAppContext) -> String {
    format!(
        r#"//! Auto-generated integration tests for `HomeController` and AI discovery endpoints.

use ferrik::config::AppConfig;
use ferrik::testing::TestApp;
use migration::{{Migrator, MigratorTrait}};
use serde_json::Value;

async fn spawn_app() -> TestApp {{
    TestApp::spawn_with(|db| async move {{
        Migrator::up(&db, None).await.expect("migrations failed");
        let config = AppConfig {{
            name: "{app}".to_string(),
            ..AppConfig::default()
        }};
        {app}::build_router(db, config)
    }})
    .await
}}

#[tokio::test]
async fn home_renders_html_with_discovery_links() {{
    let app = spawn_app().await;

    app.get_html("/")
        .await
        .assert_ok()
        .assert_contains("Welcome to {app}")
        .assert_contains("rel=\"agent-manifest\"")
        .assert_header_contains("link", "/.well-known/ferrik-agent.json")
        .assert_header_contains("link", "/ai")
        .assert_header_contains("content-security-policy", "script-src 'none'")
        .assert_header_contains("x-content-type-options", "nosniff");
}}

#[tokio::test]
async fn home_renders_json_status() {{
    let app = spawn_app().await;

    let payload: Value = app.get_json("/index.json").await.assert_ok().json();
    assert_eq!(payload["status"], "ok");
    assert_eq!(payload["framework"], "ferrik");
    assert_eq!(payload["version"], ferrik::VERSION);
    assert_eq!(payload["database"], "connected");
}}

#[tokio::test]
async fn home_renders_ai_markdown_with_affordances() {{
    let app = spawn_app().await;

    app.get_ai("/ai")
        .await
        .assert_ok()
        .assert_contains("canonical_url: /")
        .assert_contains("| database | connected |")
        .assert_has_action("inspect_manifest")
        .assert_has_action("health_check");
}}

#[tokio::test]
async fn well_known_agent_manifest_is_valid() {{
    let app = spawn_app().await;

    let manifest: Value = app
        .get_json("/.well-known/ferrik-agent.json")
        .await
        .assert_ok()
        .json();
    assert_eq!(manifest["ferrik_protocol"], "1.0");
    assert_eq!(manifest["app_name"], "{app}");
    assert_eq!(manifest["ai_entrypoint"], "/ai");
}}
"#,
        app = ctx.app_name
    )
}

pub fn readme_md(ctx: &NewAppContext) -> String {
    format!(
        r#"# {app}

A full-stack, AI-first web application built with **Ferrik**.

## Quickstart

```bash
ferrik serve
```

Endpoints:
- Human Web UI: `http://127.0.0.1:3000/`
- JSON API: `http://127.0.0.1:3000/index.json`
- AI Agent Entry: `http://127.0.0.1:3000/ai`
- Agent Manifest: `http://127.0.0.1:3000/.well-known/ferrik-agent.json`

{css_section}
## Running Tests

```bash
cargo test
```
"#,
        app = ctx.app_name,
        css_section = readme_css_section(ctx),
    )
}

fn readme_css_section(ctx: &NewAppContext) -> &'static str {
    match ctx.css {
        CssFramework::Tailwind => {
            r#"## Styling (Tailwind CSS)

Styles are written with [Tailwind CSS v4](https://tailwindcss.com) in
`assets/tailwind/application.css` and compiled to `public/styles.css`.
`ferrik serve` starts the Tailwind watcher automatically; to build manually:

```bash
ferrik css install         # download the Tailwind standalone CLI into .ferrik/bin/
ferrik css build           # one-off build
ferrik css build --watch   # rebuild on template changes
ferrik css build --minify  # production build
```

The build uses the Tailwind standalone CLI (no Node.js required). Ferrik looks for it in
`$FERRIK_TAILWIND_BIN`, `.ferrik/bin/tailwindcss`, `node_modules/.bin/tailwindcss`, or `tailwindcss`
on your `PATH`.
"#
        }
        CssFramework::Plain => {
            r#"## Styling

This app uses minimal classless CSS in `public/styles.css` (no build step).
"#
        }
    }
}
