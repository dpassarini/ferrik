//! Command-line interface definitions for `ferrik`.

use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

/// Ferrik — AI-first, full-stack MVC web framework in Rust.
#[derive(Debug, Parser)]
#[command(
    name = "ferrik",
    version,
    about = "AI-first full-stack MVC web framework in Rust"
)]
pub struct Cli {
    /// Emit machine-readable JSON output without ANSI formatting.
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Create a new Ferrik web application.
    New(NewArgs),

    /// Start the development server with automatic SQLite setup and migrations.
    Serve(ServeArgs),

    /// Generate models, controllers, or full-stack scaffolds.
    #[command(visible_alias = "g")]
    Generate(GenerateArgs),

    /// Run or roll back SeaORM database migrations.
    Db(DbArgs),

    /// Print a compact summary of routes, models, DB schema, and `.ai` / MCP tools.
    Inspect(ProjectPathArgs),

    /// Run `cargo check`, Askama template verification, and route/manifest consistency checks.
    Check(ProjectPathArgs),

    /// Run the application test suite (with optional LLVM coverage).
    Test(TestArgs),

    /// Build the application stylesheet (Tailwind CSS standalone CLI).
    Css(CssArgs),

    /// Start the native Model Context Protocol (MCP) server.
    Mcp(McpArgs),

    /// Create a new scoped Agent API key (`ferrik_ak_...`).
    #[command(name = "agent:create-key")]
    AgentCreateKey(AgentCreateKeyArgs),

    /// Revoke an active Agent API key by ID.
    #[command(name = "agent:revoke-key")]
    AgentRevokeKey(AgentRevokeKeyArgs),
}

/// Supported database drivers for `ferrik new --db`.
#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
pub enum DatabaseDriver {
    Sqlite,
    Postgres,
    Mysql,
}

impl DatabaseDriver {
    pub fn as_str(&self) -> &'static str {
        match self {
            DatabaseDriver::Sqlite => "sqlite",
            DatabaseDriver::Postgres => "postgres",
            DatabaseDriver::Mysql => "mysql",
        }
    }

    pub fn cargo_feature(&self) -> &'static str {
        match self {
            DatabaseDriver::Sqlite => "db-sqlite",
            DatabaseDriver::Postgres => "db-postgres",
            DatabaseDriver::Mysql => "db-mysql",
        }
    }

    pub fn default_url(&self, app_name: &str) -> String {
        match self {
            DatabaseDriver::Sqlite => "sqlite://storage/development.sqlite3?mode=rwc".to_string(),
            DatabaseDriver::Postgres => {
                format!(
                    "postgres://postgres:postgres@127.0.0.1:5432/{}_dev",
                    app_name
                )
            }
            DatabaseDriver::Mysql => {
                format!("mysql://root:root@127.0.0.1:3306/{}_dev", app_name)
            }
        }
    }
}

/// Supported CSS strategies for `ferrik new --css`.
#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq, Default)]
pub enum CssFramework {
    /// Tailwind CSS v4 compiled by the standalone CLI into `public/styles.css` (default).
    #[default]
    Tailwind,
    /// Minimal hand-written semantic/classless CSS (no build step).
    Plain,
}

impl CssFramework {
    pub fn as_str(&self) -> &'static str {
        match self {
            CssFramework::Tailwind => "tailwind",
            CssFramework::Plain => "plain",
        }
    }

    /// Parses the `css` value from `config/app.toml` (unknown or missing values fall back to `Plain`).
    pub fn from_config_value(value: Option<&str>) -> Self {
        match value.map(|v| v.trim().to_ascii_lowercase()) {
            Some(v) if v == "tailwind" => CssFramework::Tailwind,
            _ => CssFramework::Plain,
        }
    }
}

#[derive(Debug, Args)]
pub struct NewArgs {
    /// Name of the new application (valid Rust crate identifier).
    pub app_name: String,

    /// Database driver to configure.
    #[arg(long, value_enum, default_value_t = DatabaseDriver::Sqlite)]
    pub db: DatabaseDriver,

    /// CSS strategy: `tailwind` (default, Tailwind CSS v4) or `plain` (classless CSS, no build step).
    #[arg(long, value_enum, default_value_t = CssFramework::Tailwind)]
    pub css: CssFramework,

    /// Shortcut for `--css plain`: generate the application without Tailwind CSS.
    #[arg(long, conflicts_with = "css")]
    pub skip_tailwind: bool,

    /// Optional local path to `ferrik-core` (for local development).
    #[arg(long)]
    pub ferrik_path: Option<PathBuf>,

    /// Parent directory where the application directory will be created (defaults to current directory).
    #[arg(long)]
    pub path: Option<PathBuf>,
}

impl NewArgs {
    /// Resolves the effective CSS strategy (honoring `--skip-tailwind`).
    pub fn css_framework(&self) -> CssFramework {
        if self.skip_tailwind {
            CssFramework::Plain
        } else {
            self.css
        }
    }
}

#[derive(Debug, Args)]
pub struct ServeArgs {
    /// Port to bind the HTTP server to.
    #[arg(long, default_value_t = 3000)]
    pub port: u16,

    /// Host interface to bind the HTTP server to.
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,

    /// Do not start the Tailwind CSS watcher alongside the server.
    #[arg(long)]
    pub skip_css: bool,
}

#[derive(Debug, Args)]
pub struct CssArgs {
    #[command(subcommand)]
    pub action: CssCommand,
}

#[derive(Debug, Subcommand)]
pub enum CssCommand {
    /// Compile `assets/tailwind/application.css` into `public/styles.css`.
    Build(CssBuildArgs),

    /// Download the Tailwind CSS standalone CLI into `.ferrik/bin/tailwindcss`.
    Install(CssInstallArgs),
}

#[derive(Debug, Args)]
pub struct CssBuildArgs {
    /// Rebuild automatically whenever templates or the input stylesheet change.
    #[arg(long)]
    pub watch: bool,

    /// Minify the generated stylesheet (recommended for production).
    #[arg(long)]
    pub minify: bool,

    /// Target Ferrik project directory (defaults to current working directory).
    #[arg(long)]
    pub project_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct CssInstallArgs {
    /// Tailwind CSS release tag (e.g. `v4.1.0`); defaults to the latest release.
    #[arg(long)]
    pub version: Option<String>,

    /// Re-download and overwrite an existing `.ferrik/bin/tailwindcss` binary.
    #[arg(long)]
    pub force: bool,

    /// Target Ferrik project directory (defaults to current working directory).
    #[arg(long)]
    pub project_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct GenerateArgs {
    #[command(subcommand)]
    pub kind: GenerateCommand,
}

#[derive(Debug, Subcommand)]
pub enum GenerateCommand {
    /// Generate a SeaORM model, InputDTO, migration, and model tests.
    Model(ModelGenArgs),

    /// Generate a triple-response controller, routes, and controller tests.
    Controller(ControllerGenArgs),

    /// Generate a full-stack RESTful resource (model, migration, controller, Askama views, routes, tests).
    Scaffold(ScaffoldGenArgs),

    /// Generate scoped AI Agent API key authentication (`agent_keys`, `AuthActor`, `/ai/auth/*`).
    #[command(name = "agent_auth")]
    AgentAuth(AgentAuthGenArgs),

    /// Generate ActiveStorage-inspired file storage migrations (`storage_blobs`, `storage_attachments`), routes, and tests.
    Storage(StorageGenArgs),
}

#[derive(Debug, Args)]
pub struct StorageGenArgs {
    /// Skip generating `tests/storage_test.rs`.
    #[arg(long)]
    pub skip_tests: bool,

    /// Overwrite existing generated files.
    #[arg(long)]
    pub force: bool,

    /// Target Ferrik project directory (defaults to current working directory).
    #[arg(long)]
    pub project_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct AgentAuthGenArgs {
    /// Skip generating `tests/agent_auth_test.rs`.
    #[arg(long)]
    pub skip_tests: bool,

    /// Overwrite existing generated files.
    #[arg(long)]
    pub force: bool,

    /// Target Ferrik project directory (defaults to current working directory).
    #[arg(long)]
    pub project_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct ModelGenArgs {
    /// Model name (e.g. `Post` or `BlogPost`).
    pub name: String,

    /// Field specifications in `name:type` format (e.g. `title:string body:text published:bool`).
    #[arg(required = true)]
    pub fields: Vec<String>,

    /// Skip generating test files.
    #[arg(long)]
    pub skip_tests: bool,

    /// Overwrite existing generated files.
    #[arg(long)]
    pub force: bool,

    /// Target Ferrik project directory (defaults to current working directory).
    #[arg(long)]
    pub project_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct ScaffoldGenArgs {
    /// Model name (e.g. `Post` or `BlogPost`).
    pub name: String,

    /// Field specifications in `name:type` format (e.g. `title:string body:text published:bool`).
    #[arg(required = true)]
    pub fields: Vec<String>,

    /// Require `AuthActor` authentication and `<plural>:read` / `<plural>:write` scopes on generated actions.
    #[arg(long)]
    pub protected: bool,

    /// Skip generating test files.
    #[arg(long)]
    pub skip_tests: bool,

    /// Overwrite existing generated files.
    #[arg(long)]
    pub force: bool,

    /// Target Ferrik project directory (defaults to current working directory).
    #[arg(long)]
    pub project_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct ControllerGenArgs {
    /// Controller name (e.g. `pages` or `admin_dashboard`).
    pub name: String,

    /// Controller action names (defaults to `index`).
    pub actions: Vec<String>,

    /// Require `AuthActor` authentication and `<name>:read` scope on generated actions.
    #[arg(long)]
    pub protected: bool,

    /// Skip generating test files.
    #[arg(long)]
    pub skip_tests: bool,

    /// Overwrite existing generated files.
    #[arg(long)]
    pub force: bool,

    /// Target Ferrik project directory (defaults to current working directory).
    #[arg(long)]
    pub project_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct DbArgs {
    #[command(subcommand)]
    pub action: DbCommand,
}

#[derive(Debug, Subcommand)]
pub enum DbCommand {
    /// Apply all pending database migrations and refresh `.ferrik/schema.json`.
    Migrate(ProjectPathArgs),

    /// Roll back applied database migrations.
    Rollback(RollbackArgs),
}

#[derive(Debug, Args)]
pub struct RollbackArgs {
    /// Number of migration steps to roll back.
    #[arg(long, default_value_t = 1)]
    pub steps: u32,

    /// Target Ferrik project directory (defaults to current working directory).
    #[arg(long)]
    pub project_dir: Option<PathBuf>,
}

#[derive(Debug, Args, Default)]
pub struct ProjectPathArgs {
    /// Target Ferrik project directory (defaults to current working directory).
    #[arg(long)]
    pub project_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct TestArgs {
    /// Collect line/region coverage using `cargo llvm-cov`.
    #[arg(long)]
    pub coverage: bool,

    /// Target Ferrik project directory (defaults to current working directory).
    #[arg(long)]
    pub project_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct McpArgs {
    #[command(subcommand)]
    pub action: McpCommand,
}

#[derive(Debug, Subcommand)]
pub enum McpCommand {
    /// Serve MCP JSON-RPC 2.0 over stdio.
    Serve(ProjectPathArgs),
}

#[derive(Debug, Args)]
pub struct AgentCreateKeyArgs {
    /// Human-readable agent name (e.g. `ci-agent`).
    #[arg(long)]
    pub name: String,

    /// Comma-separated scopes (e.g. `agent:read,posts:write`).
    #[arg(long)]
    pub scopes: String,

    /// Optional key lifetime in days (omit for non-expiring key).
    #[arg(long)]
    pub expires_in_days: Option<u32>,

    /// Target Ferrik project directory (defaults to current working directory).
    #[arg(long)]
    pub project_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct AgentRevokeKeyArgs {
    /// Numeric ID of the agent key to revoke.
    pub id: i32,

    /// Target Ferrik project directory (defaults to current working directory).
    #[arg(long)]
    pub project_dir: Option<PathBuf>,
}
