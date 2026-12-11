//! Runtime CLI schema introspection (`kt schema`) and built-in agent quickstart (`kt guide`).

use crate::{
    args::Cli,
    error::{CliError, CliResult, exit_code_catalog},
    output::{CommandOutput, NextStep},
    progress::progress_schema,
};
use clap::{Command, CommandFactory as _};
use serde_json::{Value, json};

fn describe_command(cmd: &Command) -> Value {
    let args: Vec<Value> = cmd
        .get_arguments()
        .filter(|a| a.get_id().as_str() != "help" && a.get_id().as_str() != "version")
        .map(|a| {
            let possible: Vec<String> = a
                .get_possible_values()
                .into_iter()
                .filter(|v| !v.is_hide_set())
                .map(|v| v.get_name().to_owned())
                .collect();
            let defaults: Vec<String> = a
                .get_default_values()
                .iter()
                .map(|v| v.to_string_lossy().into_owned())
                .collect();
            json!({
                "id": a.get_id().as_str(),
                "long": a.get_long(),
                "short": a.get_short().map(|c| c.to_string()),
                "positional": a.is_positional(),
                "required": a.is_required_set(),
                "global": a.is_global_set(),
                "help": a.get_help().map(ToString::to_string),
                "possible_values": possible,
                "defaults": defaults,
                "env": a.get_env().map(|e| e.to_string_lossy().into_owned()),
            })
        })
        .collect();

    let subcommands: Vec<Value> = cmd
        .get_subcommands()
        .filter(|s| s.get_name() != "help")
        .map(describe_command)
        .collect();

    json!({
        "name": cmd.get_name(),
        "about": cmd.get_about().map(ToString::to_string),
        "args": args,
        "subcommands": subcommands,
    })
}

pub fn build_schema_json(filter: Option<&str>) -> CliResult<Value> {
    let root = Cli::command();
    let commands = if let Some(path) = filter {
        let mut cur = &root;
        for seg in path.split_whitespace().filter(|s| !s.is_empty()) {
            cur = cur
                .get_subcommands()
                .find(|s| s.get_name().eq_ignore_ascii_case(seg))
                .ok_or_else(|| {
                    CliError::not_found(
                        format!("Unknown command '{path}' (segment '{seg}' not found)."),
                        "Run `kt schema --json` with no arguments to list all command groups.",
                    )
                })?;
        }
        describe_command(cur)
    } else {
        describe_command(&root)
    };

    Ok(json!({
        "cli": "kt",
        "version": env!("CARGO_PKG_VERSION"),
        "output_contract": {
            "stdout": "Primary structured payload ONLY (JSON envelope on --json or non-TTY pipe; NDJSON on --ndjson; human text on TTY).",
            "stderr": "Live progress events (NDJSON on non-TTY / --progress ndjson; animated bar on TTY), warnings, and text errors.",
            "success_envelope": {
                "status": "ok",
                "command": "string",
                "data": "object | array",
                "warnings": ["string"],
                "next_steps": [{ "description": "string", "command": "string" }],
                "duration_ms": "u64"
            },
            "error_envelope": {
                "status": "error",
                "command": "string",
                "error": {
                    "code": "SCREAMING_SNAKE_CASE",
                    "message": "string",
                    "context": "string?",
                    "fix": "string?",
                    "transient": "bool",
                    "exit_code": "i32"
                },
                "duration_ms": "u64"
            }
        },
        "exit_codes": exit_code_catalog(),
        "progress_events": progress_schema(),
        "commands": commands,
    }))
}

pub fn run_schema(filter: Option<&str>) -> CliResult<CommandOutput> {
    let payload = build_schema_json(filter)?;
    let text = serde_json::to_string_pretty(&payload)
        .map_err(|e| CliError::from_anyhow(e.into(), "serializing schema"))?;
    Ok(CommandOutput::new(payload, text))
}

pub const AGENT_GUIDE_TEXT: &str = r#"# Kindle Thing CLI (`kt`) — AI Agent Quickstart

## Output & Progress Contract
- `stdout` is strictly data: when piped (or `--json`), every command returns ONE JSON envelope:
  `{"status":"ok","command":"...","data":{...},"warnings":[],"next_steps":[...],"duration_ms":...}`
- Errors in JSON mode also return a single JSON object on `stdout` (`status: "error"`) with
  `error.code`, `error.message`, `error.fix`, `error.transient`, and a semantic exit code.
- `stderr` carries live progress ONLY (never pollutes `stdout`). When piped or `--progress ndjson`,
  `stderr` streams newline-delimited JSON events (`start`, `item_start`, `progress`, `item_done`, `done`)
  with `stage`, `pct`, `overall_pct`, `rate`, `rate_unit`, `elapsed_ms`, and `eta_ms`.
- Use `--fields a,b,c` and `--limit N` to keep JSON payloads compact for context windows.
- Always preview destructive/mutating operations with `--dry-run`, then confirm with `--yes`.
- Never pass secrets as plain flags; use `--password-env ZLIB_PASSWORD`, `--password-file`, or `--password-stdin`.

## Exit Codes
  0  OK              1  Runtime error       2  Usage / missing --yes
  3  Not found       4  Auth / daily limit  5  Conflict / DRM-protected
 75  Transient (retry with backoff)        78  Config error

## Core Workflows
1. Check environment & connected Kindle:
   `kt config doctor --json`
   `kt device status --json`
2. Inspect & convert local books/comics (with live NDJSON progress on stderr):
   `kt book inspect ./Vol1.cbz --json`
   `kt book convert ./Vol1.cbz --model colorsoft --profile crisp --export-to ./out --json --progress ndjson`
3. Convert and send directly to Kindle (with thumbnails, X-Ray, Word Wise, series grouping):
   `kt device send ./Vol1.cbz --folder-layout author-series --dry-run --json`
   `kt device send ./Vol1.cbz --folder-layout author-series --json`
4. Search & download online books (Z-Library) or comic/manga series (auto-grouped into volumes):
   `kt online search "Death Note" --json --limit 8`
   `kt online comic-info --query "Death Note" --pick 1 --json`
   `kt online download --query "Death Note" --kind comic --pick 1 --volumes 1-3 --convert --send --json`
5. Manage Kindle library, ASIN/EBOK upgrades, series metadata, highlights, and vocabulary:
   `kt device books --json --fields documents_path,title,series,reading_progress_pct`
   `kt device auto-group --dry-run --json`
   `kt device pdoc-upgrade --dry-run --json`
   `kt device meta "Kindle Thing/Vol1.kfx" --series "Death Note" --series-index 1 --json`
   `kt device prune-empty --dry-run --json`
   `kt device delete "Kindle Thing/Old.kfx" --yes --json`
   `kt device clippings --export markdown --output ./highlights.md --json`
   `kt device vocab --export anki-tsv --output ./vocab.tsv --json`
6. Full runtime command & flag schema introspection:
   `kt schema --json`  or  `kt schema device --json`"#;

pub fn run_guide() -> CliResult<CommandOutput> {
    let data = json!({
        "guide": AGENT_GUIDE_TEXT,
        "exit_codes": exit_code_catalog(),
        "progress_events": progress_schema(),
    });
    Ok(
        CommandOutput::new(data, AGENT_GUIDE_TEXT).with_next_steps(vec![
            NextStep::new("Inspect full JSON schema", "kt schema --json"),
            NextStep::new("Check system & Kindle status", "kt config doctor --json"),
        ]),
    )
}
