//! Shared data-directory resolution, settings loading, stdin/JSON input parsing,
//! non-interactive confirmation guard, and file hashing helpers.

use crate::{
    args::GlobalArgs,
    error::{CliError, CliResult, ErrorCode},
};
use kt_core::{fs_util::app_data, settings::Settings};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use std::{
    fs,
    io::{self, BufRead as _, IsTerminal as _, Read as _},
    path::{Path, PathBuf},
};

pub fn resolve_data_dir(global: &GlobalArgs) -> CliResult<PathBuf> {
    if let Some(dir) = &global.data_dir {
        if dir.as_os_str().is_empty() {
            return Err(CliError::config(
                "--data-dir must not be empty.",
                "Pass a valid directory path or omit --data-dir to use the default app data directory.",
            ));
        }
        return Ok(dir.clone());
    }
    app_data().map_err(|e| CliError::config(format!("{e:#}"), "Pass `--data-dir <PATH>`."))
}

pub fn load_settings(root: &Path) -> CliResult<Settings> {
    Settings::load(root).map_err(|e| {
        CliError::config(
            format!("Couldn't load settings from {}: {e:#}", root.display()),
            "Inspect `kt config path` and check settings.json syntax.",
        )
    })
}

/// Collect positional paths plus optional newline-delimited paths from `--stdin`.
pub fn collect_input_paths(paths: &[PathBuf], read_stdin: bool) -> CliResult<Vec<PathBuf>> {
    let mut out = paths.to_vec();
    if read_stdin {
        let stdin = io::stdin();
        for line in stdin.lock().lines() {
            let line = line.map_err(|e| CliError::from_anyhow(e.into(), "reading stdin paths"))?;
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                out.push(PathBuf::from(trimmed));
            }
        }
    }
    if out.is_empty() {
        return Err(CliError::usage(
            "No input paths provided.",
            "Pass one or more paths as arguments, or pipe newline-delimited paths with `--stdin`.",
        ));
    }
    Ok(out)
}

/// Parse an inline JSON string OR `@path/to/file.json` payload.
pub fn load_json_arg(raw: &str, flag_name: &str) -> CliResult<Value> {
    let text = if let Some(file_path) = raw.strip_prefix('@') {
        fs::read_to_string(file_path).map_err(|e| {
            CliError::not_found(
                format!("Couldn't read {flag_name} file '{file_path}': {e}"),
                "Verify the path after `@` exists and is readable.",
            )
        })?
    } else {
        raw.to_owned()
    };
    serde_json::from_str(&text).map_err(|e| {
        CliError::usage(
            format!("Invalid JSON in {flag_name}: {e}"),
            format!("Pass valid JSON to `{flag_name} '{{...}}'` or `{flag_name} @file.json`."),
        )
    })
}

/// Enforce non-interactive safety for destructive actions (`--yes` required when not confirmed).
pub fn require_confirmation(global: &GlobalArgs, action: &str, example_cmd: &str) -> CliResult<()> {
    if global.yes {
        return Ok(());
    }
    if !io::stdin().is_terminal() {
        return Err(CliError::confirm_required(action, example_cmd));
    }
    Err(CliError::confirm_required(action, example_cmd))
}

/// Compute SHA-256 hex digest of a local file in 64 KiB chunks (used for direct `.kfx` transfers).
pub fn sha256_file(path: &Path) -> CliResult<(String, u64)> {
    let mut file = fs::File::open(path).map_err(|e| {
        CliError::new(
            ErrorCode::NotFound,
            format!("Couldn't open {}: {e}", path.display()),
        )
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| CliError::from_anyhow(e.into(), format!("hashing {}", path.display())))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hex::encode(hasher.finalize()), total))
}
