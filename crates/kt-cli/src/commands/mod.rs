//! Top-level command dispatch across all `kt` resource groups.

mod book;
mod book_ops;
mod calibre_meta;
mod config;
mod config_extra;
mod device;
mod device_extra;
mod device_manage;
mod online;
pub(crate) mod online_auth;
pub(crate) mod online_queue;

use crate::{
    args::{Cli, Commands},
    error::CliResult,
    output::CommandOutput,
    schema::{run_guide, run_schema},
};
use clap::CommandFactory as _;
use clap_complete::generate;
use std::io;

pub fn dispatch(cli: &Cli) -> CliResult<Option<CommandOutput>> {
    let g = &cli.global;
    match &cli.command {
        Commands::Book(args) => book::run(args, g).map(Some),
        Commands::Device(args) => device::run(args, g).map(Some),
        Commands::Online(args) => online::run(args, g).map(Some),
        Commands::Calibre(args) => calibre_meta::run_calibre(args, g).map(Some),
        Commands::Metadata(args) => calibre_meta::run_metadata(args, g).map(Some),
        Commands::Config(args) => config::run_config(args, g).map(Some),
        Commands::Models(args) => config_extra::run_models(args, g).map(Some),
        Commands::Schema { command } => run_schema(command.as_deref()).map(Some),
        Commands::Guide => run_guide().map(Some),
        Commands::Completions { shell } => {
            let mut cmd = Cli::command();
            let name = cmd.get_name().to_owned();
            generate(*shell, &mut cmd, name, &mut io::stdout());
            Ok(None)
        }
    }
}
