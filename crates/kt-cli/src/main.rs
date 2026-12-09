//! Kindle Thing CLI (`kt`) entrypoint.
//!
//! Strict dual-mode output contract:
//! - `stdout`: pure structured JSON/NDJSON payload (when piped or `--json`/`--ndjson`), or crisp human output on TTY.
//! - `stderr`: live progress (animated TTY bar or NDJSON progress events), warnings, and text errors.

mod args;
mod commands;
mod convert_ops;
mod error;
mod output;
mod progress;
mod schema;
mod util;

#[cfg(test)]
mod tests;

use args::{Cli, GlobalArgs, OutputFormat, ProgressMode};
use clap::{Parser as _, error::ErrorKind};
use error::{CliError, ErrorCode, exit_code};
use output::{emit_error, emit_success};
use std::{io::IsTerminal as _, process::ExitCode, time::Instant};

fn detect_raw_json_intent() -> bool {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--json" || a == "--ndjson") {
        return true;
    }
    for win in args.windows(2) {
        if win[0] == "--format" && matches!(win[1].as_str(), "json" | "ndjson") {
            return true;
        }
    }
    if let Ok(fmt) = std::env::var("KT_FORMAT")
        && matches!(fmt.as_str(), "json" | "ndjson")
    {
        return true;
    }
    !std::io::stdout().is_terminal()
}

fn main() -> ExitCode {
    let started = Instant::now();
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(err) => {
            if matches!(
                err.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) {
                let _ = err.print();
                return ExitCode::from(exit_code::OK as u8);
            }
            if detect_raw_json_intent() {
                let synthetic_global = GlobalArgs {
                    format: OutputFormat::Json,
                    json: true,
                    ndjson: false,
                    progress: ProgressMode::Off,
                    fields: None,
                    dry_run: false,
                    yes: false,
                    quiet: false,
                    no_color: true,
                    data_dir: None,
                };
                let cli_err = CliError::new(ErrorCode::UsageError, err.to_string().trim())
                    .with_fix("Run `kt --help` or `kt schema --json` to inspect valid subcommands and flags.");
                emit_error("cli", &synthetic_global, started, &cli_err);
            } else {
                let _ = err.print();
            }
            return ExitCode::from(exit_code::USAGE as u8);
        }
    };

    let cmd_name = cli.command.canonical_name();
    match commands::dispatch(&cli) {
        Ok(Some(out)) => {
            if let Err(io_err) = emit_success(cmd_name, &cli.global, started, out) {
                let cli_err = CliError::from_anyhow(io_err.into(), "writing stdout");
                emit_error(cmd_name, &cli.global, started, &cli_err);
                return ExitCode::from(cli_err.exit_code() as u8);
            }
            ExitCode::from(exit_code::OK as u8)
        }
        Ok(None) => ExitCode::from(exit_code::OK as u8),
        Err(err) => {
            emit_error(cmd_name, &cli.global, started, &err);
            ExitCode::from(err.exit_code() as u8)
        }
    }
}
