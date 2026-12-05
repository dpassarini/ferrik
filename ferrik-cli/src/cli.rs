//! Command-line interface definitions for `ferrik`.

use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

/// Ferrik — AI-first, full-stack MVC web framework in Rust.
#[derive(Debug, Parser)]
#[command(name = "ferrik", version, about = "AI-first full-stack MVC web framework in Rust")]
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
                format!("postgres://postgres:postgres@127.0.0.1:5432/{}_dev", app_name)
            }
            DatabaseDriver::Mysql => {
                format!("mysql://root:root@127.0.0.1:3306/{}_dev", app_name)
            }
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

    /// Optional local path to `ferrik-core` (for local development).
    #[arg(long)]
    pub ferrik_path: Option<PathBuf>,

    /// Parent directory where the application directory will be created (defaults to current directory).
    #[arg(long)]
    pub path: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct ServeArgs {
    /// Port to bind the HTTP server to.
    #[arg(long, default_value_t = 3000)]
    pub port: u16,

    /// Host interface to bind the HTTP server to.
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,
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
    Scaffold(ModelGenArgs),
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

    /// Skip generating test files.
    #[arg(long)]
    pub skip_tests: bool,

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
