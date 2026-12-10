//! CLI library for the Ferrik web framework.

pub mod cli;
pub mod commands;
pub mod generators;
pub mod templates;

use anyhow::Result;
use clap::Parser;
use cli::{Cli, Commands};
use std::fmt;

/// Sentinel error indicating that a command already printed its structured JSON error report
/// and `main` should exit with status 1 without emitting a second JSON document.
#[derive(Debug)]
pub struct SilentExitError(pub String);

impl fmt::Display for SilentExitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SilentExitError {}

/// Parses CLI arguments and executes the requested command.
pub fn run() -> Result<()> {
    let cli = Cli::parse();
    execute(cli)
}

/// Executes a parsed [`Cli`] command.
pub fn execute(cli: Cli) -> Result<()> {
    let json_output = cli.json;
    match cli.command {
        Commands::New(args) => commands::new::run(args, json_output),
        Commands::Serve(args) => commands::serve::run(args, json_output),
        Commands::Generate(args) => commands::generate::run(args, json_output),
        Commands::Db(args) => commands::db::run(args, json_output),
        Commands::Inspect(args) => commands::inspect::run(args, json_output),
        Commands::Check(args) => commands::check::run(args, json_output),
        Commands::Test(args) => commands::test_cmd::run(args, json_output),
        Commands::Css(args) => commands::css::run(args, json_output),
        Commands::Mcp(args) => commands::mcp::run(args),
        Commands::AgentCreateKey(args) => commands::agent::create_key(args, json_output),
        Commands::AgentRevokeKey(args) => commands::agent::revoke_key(args, json_output),
    }
}
