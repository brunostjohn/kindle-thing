---
name: agent-cli-builder
description: "Best practices and concrete Rust/clap architecture for building dual-mode CLIs that are effortless for humans at a terminal and rock-solid for autonomous AI agents. Activate when designing, building, reviewing, or extending any command-based CLI."
---

# Agent-Friendly CLI Builder (Humans + AI Agents)

> Human DX optimizes for discoverability and forgiveness. Agent DX optimizes for predictability, structured contracts, streaming progress, and defense-in-depth. Build both from one codebase.

## P0: Non-Negotiable Output & Process Contract

1. **Strict stream separation (`stdout` = data only, `stderr` = progress/diagnostics/prompts)**:
   - Never mix banners, spinners, warnings, or progress lines into `stdout`.
   - `mycli ... --json | jq .` and piped `mycli ... | jq .` MUST always parse cleanly with zero ANSI escapes.
2. **Dual-mode output (TTY vs Pipe + explicit flags)**:
   - Support global `--format auto|text|json|ndjson` plus shorthand `--json` / `--ndjson` and `-q/--quiet`.
   - In `auto` mode: rich human formatting when `stdout` is a TTY (`!NO_COLOR`, `TERM != dumb`), clean JSON envelope automatically when `stdout` is piped.
3. **Versioned, uniform JSON envelope on every command**:
   - Success: `{"status":"ok","command":"...","data":...,"warnings":[...],"next_steps":[{"description":"...","command":"..."}],"duration_ms":123}`
   - Error (emitted on `stdout` when JSON mode is active, human formatted to `stderr` in text mode): `{"status":"error","command":"...","error":{"code":"...","message":"...","context":"...","fix":"...","transient":false,"exit_code":3},"duration_ms":12}`
4. **Semantic exit codes** (branchable without regexing strings):
   - `0` = OK
   - `1` = General runtime failure
   - `2` = Usage / validation / missing `--yes` confirmation in non-interactive mode
   - `3` = Resource not found (file, book, device, series)
   - `4` = Auth required / permission denied / rate limit (e.g., daily quota reached)
   - `5` = Conflict / already exists / DRM-protected
   - `75` = Transient failure (network timeout, USB busy) — safe to retry with backoff
   - `78` = Configuration error
5. **Hella Progress (strictly on `stderr`)**:
   - Global `--progress auto|bar|ndjson|text|off`.
   - TTY (`bar`): live animated single-line/multi-stage progress bar with stage name, `%`, item `i/n`, rate (`pages/s`, `MB/s`), elapsed, and ETA.
   - Non-TTY / `--json` / `--progress ndjson`: line-delimited JSON progress events on `stderr`:
     - `{"event":"start","ts":"...","op":"...","total_items":N,...}`
     - `{"event":"item_start","ts":"...","op":"...","item_index":i,"item_total":N,"item":"...","stage":"..."}`
     - `{"event":"progress","ts":"...","op":"...","stage":"...","message":"...","pct":42.5,"item_pct":85.0,"overall_pct":42.5,"current":...,"total":...,"rate":...,"rate_unit":"...","elapsed_ms":...,"eta_ms":...}`
     - `{"event":"item_done","ts":"...","op":"...","item_index":i,"item_total":N,"item":"...","ok":true,"elapsed_ms":...,"detail":{...}}`
     - `{"event":"done","ts":"...","op":"...","ok":true,"elapsed_ms":...,"completed":...,"failed":...}`
6. **Zero interactive hangs**:
   - Destructive ops require `--yes` when `!stdin.is_terminal()` (fail immediately with exit code `2` and exact `--yes` / `--dry-run` fix).
   - Never accept secrets as plain CLI flags (leaks to `ps` and shell history) — use `--password-env`, `--password-file`, or `--password-stdin`.

## P1: Agent Discoverability, Safety & Token Discipline

7. **Noun-verb hierarchy**: `cli <resource> <action>` (`book convert`, `device books`, `online search`, `config set`). Keep global flags (`--json`, `--format`, `--progress`, `--fields`, `--dry-run`, `--yes`, `--quiet`, `--data-dir`, `--no-color`) available at every level via `clap`'s `global = true`.
8. **HATEOAS next-steps & actionable fixes**: Every success response suggests exact next commands; every error explains what failed, context, exact fix command, and whether `transient: true`.
9. **Context window discipline**:
   - Support `--fields a,b,c` to project JSON objects/arrays to only requested keys.
   - Support `--limit` / `--offset` on list & search commands and report `total` / `has_more` with next-page command.
   - Support `--params-json '{...}'` (or `@file.json`) for complex config overrides without 30 flags.
10. **Safety rails**:
    - Support `--dry-run` on EVERY mutating command (returns structured planned operations with zero side effects).
    - Idempotent mutations where possible (`config set`, cached conversions, safe dedupe).
11. **Runtime introspection & companion `SKILL.md`**:
    - Provide `schema [subcommand]` dumping full JSON schema of commands, args, types, defaults, possible values, exit codes, and NDJSON progress events.
    - Provide `guide` printing a concise built-in quickstart for agents with only the binary on `PATH`.
    - Provide `completions <shell>` via `clap_complete`.
    - Ship a companion `SKILL.md` + `docs/CLI.md` with output contract, exit-code decision table, recipes, and gotchas.

## Audit Checklist Before Shipping

- [ ] `stdout` contains ONLY structured data/results; `stderr` carries all progress/logs
- [ ] Piped output contains ZERO ANSI escape sequences (`NO_COLOR`, `TERM=dumb`, `!is_terminal()`)
- [ ] Consistent JSON success & error envelopes on every command
- [ ] Semantic exit codes (`0, 1, 2, 3, 4, 5, 75, 78`) verified in integration tests
- [ ] `--dry-run` implemented on every mutating command
- [ ] `--yes` bypass on destructive commands; non-TTY without `--yes` exits `2` immediately
- [ ] `--fields` projection works on single objects and list payloads
- [ ] NDJSON progress events stream on `stderr` with stages, percentages, throughput, and ETA
- [ ] Secrets accepted ONLY via env var, file, or stdin — never plain CLI flags
- [ ] `--help` includes realistic `EXAMPLES` for every command group
- [ ] `schema`, `guide`, and `completions` subcommands work cleanly
- [ ] Companion `SKILL.md` and `docs/CLI.md` written and verified against actual CLI output
