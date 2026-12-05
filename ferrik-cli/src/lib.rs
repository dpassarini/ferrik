//! CLI library for the Ferrik web framework.

pub mod cli;
pub mod commands;
pub mod templates;

use anyhow::Result;
use clap::Parser;
use cli::{Cli, Commands};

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
    }
}
