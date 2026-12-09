//! Dual-mode output formatting (`stdout` = pure data, `stderr` = errors/progress),
//! consistent JSON envelopes, `--fields` projection, and HATEOAS next-step hints.

use crate::{
    args::{GlobalArgs, OutputFormat},
    error::CliError,
};
use serde::Serialize;
use serde_json::{Map, Value};
use std::{
    io::{self, IsTerminal as _, Write as _},
    time::Instant,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvedFormat {
    Text,
    Json,
    Ndjson,
}

#[derive(Clone, Debug, Serialize)]
pub struct NextStep {
    pub description: String,
    pub command: String,
}

impl NextStep {
    pub fn new(description: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            description: description.into(),
            command: command.into(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct CommandOutput {
    pub data: Value,
    pub text: String,
    pub warnings: Vec<String>,
    pub next_steps: Vec<NextStep>,
}

impl CommandOutput {
    pub fn new(data: Value, text: impl Into<String>) -> Self {
        Self {
            data,
            text: text.into(),
            warnings: Vec::new(),
            next_steps: Vec::new(),
        }
    }

    pub fn with_warnings(mut self, warnings: Vec<String>) -> Self {
        self.warnings = warnings;
        self
    }

    pub fn with_next_steps(mut self, steps: Vec<NextStep>) -> Self {
        self.next_steps = steps;
        self
    }
}

#[derive(Serialize)]
struct SuccessEnvelope {
    status: &'static str,
    command: String,
    data: Value,
    warnings: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    next_steps: Vec<NextStep>,
    duration_ms: u64,
}

#[derive(Serialize)]
struct ErrorEnvelope<'a> {
    status: &'static str,
    command: &'a str,
    error: &'a crate::error::StructuredError,
    duration_ms: u64,
}

pub fn use_color_for_stdout(global: &GlobalArgs) -> bool {
    !global.no_color
        && std::env::var_os("NO_COLOR").is_none()
        && std::env::var("TERM").ok().as_deref() != Some("dumb")
        && io::stdout().is_terminal()
}

pub fn use_color_for_stderr(global: &GlobalArgs) -> bool {
    !global.no_color
        && std::env::var_os("NO_COLOR").is_none()
        && std::env::var("TERM").ok().as_deref() != Some("dumb")
        && io::stderr().is_terminal()
}

pub fn resolve_format(global: &GlobalArgs) -> ResolvedFormat {
    if global.json {
        return ResolvedFormat::Json;
    }
    if global.ndjson {
        return ResolvedFormat::Ndjson;
    }
    match global.format {
        OutputFormat::Json => ResolvedFormat::Json,
        OutputFormat::Ndjson => ResolvedFormat::Ndjson,
        OutputFormat::Text => ResolvedFormat::Text,
        OutputFormat::Auto => {
            if io::stdout().is_terminal() {
                ResolvedFormat::Text
            } else {
                ResolvedFormat::Json
            }
        }
    }
}

/// Apply `--fields a,b,c` projection to an object or array of objects (including primary list keys
/// like `items`, `books`, `results`, `entries`, `comics`, `candidates`, `volumes`, `backups`).
pub fn project_fields(value: Value, fields: &[String]) -> Value {
    if fields.is_empty() {
        return value;
    }
    match value {
        Value::Array(arr) => Value::Array(
            arr.into_iter()
                .map(|item| pick_object_fields(item, fields))
                .collect(),
        ),
        Value::Object(mut map) => {
            let mut projected_any_list = false;
            for key in [
                "items",
                "books",
                "comics",
                "book_series",
                "results",
                "entries",
                "candidates",
                "volumes",
                "backups",
                "profiles",
                "proposals",
            ] {
                if let Some(Value::Array(arr)) = map.get_mut(key) {
                    let next = std::mem::take(arr)
                        .into_iter()
                        .map(|item| pick_object_fields(item, fields))
                        .collect();
                    *arr = next;
                    projected_any_list = true;
                }
            }
            if projected_any_list {
                Value::Object(map)
            } else {
                pick_object_fields(Value::Object(map), fields)
            }
        }
        other => other,
    }
}

fn pick_object_fields(value: Value, fields: &[String]) -> Value {
    let Value::Object(map) = value else {
        return value;
    };
    let mut out = Map::new();
    for field in fields {
        let f = field.trim();
        if f.is_empty() {
            continue;
        }
        if let Some(v) = extract_nested_field(&map, f) {
            out.insert(f.to_owned(), v);
        }
    }
    Value::Object(out)
}

fn extract_nested_field(map: &Map<String, Value>, path: &str) -> Option<Value> {
    let mut parts = path.split('.');
    let first = parts.next()?;
    let mut cur = map.get(first)?;
    for seg in parts {
        cur = cur.as_object()?.get(seg)?;
    }
    Some(cur.clone())
}

pub fn parse_fields(global: &GlobalArgs) -> Vec<String> {
    global
        .fields
        .as_deref()
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Emit a successful command result adhering strictly to `stdout = data`, `stderr = warnings`.
pub fn emit_success(
    command: &str,
    global: &GlobalArgs,
    started: Instant,
    output: CommandOutput,
) -> io::Result<()> {
    let format = resolve_format(global);
    let fields = parse_fields(global);
    let duration_ms = started.elapsed().as_millis() as u64;
    let projected = project_fields(output.data, &fields);

    let mut stdout = io::stdout().lock();
    match format {
        ResolvedFormat::Json => {
            let env = SuccessEnvelope {
                status: "ok",
                command: command.to_owned(),
                data: projected,
                warnings: output.warnings,
                next_steps: output.next_steps,
                duration_ms,
            };
            let pretty = io::stdout().is_terminal() && !global.quiet;
            if pretty {
                serde_json::to_writer_pretty(&mut stdout, &env)?;
            } else {
                serde_json::to_writer(&mut stdout, &env)?;
            }
            writeln!(stdout)?;
        }
        ResolvedFormat::Ndjson => {
            emit_ndjson_records(
                &mut stdout,
                command,
                projected,
                &output.warnings,
                duration_ms,
            )?;
        }
        ResolvedFormat::Text => {
            if !output.warnings.is_empty() && !global.quiet {
                let mut stderr = io::stderr().lock();
                for w in &output.warnings {
                    writeln!(stderr, "Warning: {w}")?;
                }
            }
            if !global.quiet {
                if !output.text.is_empty() {
                    writeln!(stdout, "{}", output.text)?;
                }
                if !output.next_steps.is_empty() {
                    let color = use_color_for_stdout(global);
                    if color {
                        writeln!(stdout, "\n\x1b[2mNext steps:\x1b[0m")?;
                    } else {
                        writeln!(stdout, "\nNext steps:")?;
                    }
                    for step in &output.next_steps {
                        writeln!(
                            stdout,
                            "  {:<30} {}",
                            format!("{}:", step.description),
                            step.command
                        )?;
                    }
                }
            }
        }
    }
    stdout.flush()
}

fn emit_ndjson_records(
    stdout: &mut impl io::Write,
    command: &str,
    data: Value,
    warnings: &[String],
    duration_ms: u64,
) -> io::Result<()> {
    match data {
        Value::Array(items) => {
            for item in items {
                serde_json::to_writer(&mut *stdout, &item)?;
                writeln!(stdout)?;
            }
        }
        Value::Object(ref map) => {
            let mut streamed = false;
            for key in [
                "items",
                "books",
                "results",
                "entries",
                "candidates",
                "volumes",
                "backups",
            ] {
                if let Some(Value::Array(items)) = map.get(key) {
                    for item in items {
                        serde_json::to_writer(&mut *stdout, item)?;
                        writeln!(stdout)?;
                    }
                    streamed = true;
                    break;
                }
            }
            if !streamed {
                let env = serde_json::json!({
                    "status": "ok",
                    "command": command,
                    "data": data,
                    "warnings": warnings,
                    "duration_ms": duration_ms,
                });
                serde_json::to_writer(&mut *stdout, &env)?;
                writeln!(stdout)?;
            }
        }
        other => {
            let env = serde_json::json!({
                "status": "ok",
                "command": command,
                "data": other,
                "warnings": warnings,
                "duration_ms": duration_ms,
            });
            serde_json::to_writer(&mut *stdout, &env)?;
            writeln!(stdout)?;
        }
    }
    Ok(())
}

/// Emit a structured error (JSON envelope on `stdout` in JSON/NDJSON mode; actionable text on `stderr` in text mode).
pub fn emit_error(command: &str, global: &GlobalArgs, started: Instant, err: &CliError) {
    let format = resolve_format(global);
    let duration_ms = started.elapsed().as_millis() as u64;
    match format {
        ResolvedFormat::Json | ResolvedFormat::Ndjson => {
            let env = ErrorEnvelope {
                status: "error",
                command,
                error: &err.inner,
                duration_ms,
            };
            let mut stdout = io::stdout().lock();
            let _ = serde_json::to_writer(&mut stdout, &env);
            let _ = writeln!(stdout);
            let _ = stdout.flush();
        }
        ResolvedFormat::Text => {
            let color = use_color_for_stderr(global);
            let mut stderr = io::stderr().lock();
            if color {
                let _ = writeln!(
                    stderr,
                    "\x1b[1;31mError [{:?}]:\x1b[0m {}",
                    err.inner.code, err.inner.message
                );
            } else {
                let _ = writeln!(
                    stderr,
                    "Error [{:?}]: {}",
                    err.inner.code, err.inner.message
                );
            }
            if let Some(ctx) = &err.inner.context {
                let _ = writeln!(stderr, "  Context: {ctx}");
            }
            if let Some(fix) = &err.inner.fix {
                let _ = writeln!(stderr, "  Fix:     {fix}");
            }
            if err.inner.transient {
                let _ = writeln!(
                    stderr,
                    "  Retry:   transient error (exit {}) — safe to retry.",
                    err.inner.exit_code
                );
            }
            let _ = stderr.flush();
        }
    }
}
