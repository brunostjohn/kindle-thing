# Kindle Thing CLI (`kt`) Reference

`kt` is the headless, GPU/SIMD-accelerated command-line interface for **Kindle Thing** (crate `crates/kt-cli`, zero GUI dependencies). It shares the exact same Rust conversion, compression, online download queue, Calibre, metadata, and USB/MTP Kindle transfer engines as the desktop app, wrapped in an **AI-agent-friendly, dual-mode CLI** with rich live progress streaming.

> **Using an AI coding agent?** Point your agent to [`skills/kindle-thing-cli/SKILL.md`](../skills/kindle-thing-cli/SKILL.md) (or let it call `kt guide --json` and `kt schema --json` directly).

---

## Building & Installing

`kt` is **bundled directly inside every Kindle Thing release package** and updates automatically alongside the desktop app:

- **macOS (`.dmg`):** `Kindle Thing.app/Contents/MacOS/kt` — click **Install `kt` to PATH** in **Settings → CLI & AI agents** to link it into `/usr/local/bin/kt` or `~/.local/bin/kt`.
- **Windows (`.msi`):** installed as `kt.exe` alongside `kindle-thing.exe` and automatically added to your per-user `PATH`.
- **Linux (`.AppImage`):** bundled inside the AppImage (`usr/bin/kt`) and dispatched automatically when invoked via a `kt` symlink (`~/.local/bin/kt -> Kindle-Thing-*.AppImage`) or as `Kindle-Thing-*.AppImage kt ...`.

To install the global AI agent skill into **both** `~/.agents/skills/kindle-thing-cli/SKILL.md` and `~/.claude/skills/kindle-thing-cli/SKILL.md` (auto-updated automatically on first launch of every new Kindle Thing version):
- Open **Settings → CLI & AI agents → Install skill**, or run `kt config install-skill`.

Building from source:

```sh
# Build the release binary (fast — no GPUI compilation required!)
cargo build --release -p kt-cli
./target/release/kt --help

# Or install `kt` into ~/.cargo/bin
cargo install --path crates/kt-cli --locked

# Generate shell completions (bash, zsh, fish, powershell, elvish)
kt completions zsh > ~/.zfunc/_kt
```

---

## Output & Progress Contract (Humans + AI Agents)

`kt` strictly separates **data (`stdout`)** from **live progress & diagnostics (`stderr`)**:

| Stream | Interactive TTY | Piped / Non-TTY / `--json` |
| :--- | :--- | :--- |
| **`stdout`** | Clean human-readable tables, summaries, and `Next steps:` | Single structured JSON envelope (`--format json`) or one JSON record per line (`--ndjson`). **Zero ANSI escapes.** |
| **`stderr`** | Animated progress bar (`[████████░░░░] 48.2% · 27.2 pages/s · ETA 4.3s`) | Throttled **NDJSON progress events** (`start`, `item_start`, `progress`, `item_done`, `done`). **Zero ANSI escapes.** |

### Global Flags

| Flag | Env Var | Default | Purpose |
| :--- | :--- | :--- | :--- |
| `--format <auto\|text\|json\|ndjson>` | `KT_FORMAT` | `auto` | Control `stdout` output format (`--json` / `--ndjson` shorthands included). |
| `--progress <auto\|bar\|ndjson\|text\|off>` | `KT_PROGRESS` | `auto` | Control `stderr` progress output (`ndjson` recommended for agent harnesses). |
| `--fields <a,b,c>` | — | — | Project only selected JSON fields (supports dotted paths like `a.b` and primary list keys like `books`/`items`). |
| `--dry-run` | — | `false` | Preview mutating/destructive operations without writing files or touching the Kindle. |
| `-y, --yes` | — | `false` | Confirm destructive actions non-interactively (required in pipes/agents). |
| `-q, --quiet` | — | `false` | Suppress non-essential output and all progress reporting. |
| `--no-color` | `NO_COLOR`, `TERM=dumb` | `false` | Disable ANSI escape codes everywhere. |
| `--data-dir <PATH>` | `KINDLE_THING_DATA` | App data dir | Override where settings, caches, Z-Library session, and `.sdr` backups live. |

---

## Live NDJSON Progress Stream (`stderr`)

When piped or invoked with `--progress ndjson`, every long-running command (`book convert`, `book merge`, `book split`, `book fetch-url`, `device send`, `device meta`, `device auto-group`, `device pull`, `device backup`, `online search`, `online download`, `calibre scan/send`, `models ensure`) streams machine-readable progress lines on `stderr`:

```jsonl
{"event":"start","ts":"2026-12-09T12:27:26.249Z","op":"book.convert","total_items":1,"detail":{"export_to":null,"send":false}}
{"event":"item_start","ts":"2026-12-09T12:27:26.250Z","op":"book.convert","item_index":1,"item_total":1,"item":"Death Note Vol. 4.cbz","stage":"inspect"}
{"event":"progress","ts":"2026-12-09T12:27:34.500Z","op":"book.convert","item_index":1,"item_total":1,"item":"Death Note Vol. 4.cbz","stage":"converting","message":"Building the comic · streaming KFX to disk · 43.4 / 43.4 MB","pct":97.7,"item_pct":97.7,"overall_pct":97.7,"current":222,"total":227,"rate":27.2,"rate_unit":"pages/s","elapsed_ms":8250,"eta_ms":192}
{"event":"item_done","ts":"2026-12-09T12:27:34.502Z","op":"book.convert","item_index":1,"item_total":1,"item":"Death Note Vol. 4","ok":true,"elapsed_ms":8252,"detail":{"bytes":45596652,"cached":false,"output":".../book.kfx","pages":227,"volumes":1}}
{"event":"done","ts":"2026-12-09T12:27:34.502Z","op":"book.convert","ok":true,"elapsed_ms":8252,"completed":1,"failed":0}
```

### JSON Envelopes (`stdout`)

**Success envelope:**
```json
{
  "status": "ok",
  "command": "book convert",
  "data": { "count": 1, "items": [ ... ] },
  "warnings": [],
  "next_steps": [
    { "description": "Send to connected Kindle", "command": "kt device send \"./Vol4.cbz\"" }
  ],
  "duration_ms": 8253
}
```

**Error envelope:**
```json
{
  "status": "error",
  "command": "device delete",
  "error": {
    "code": "CONFIRMATION_REQUIRED",
    "message": "Refusing destructive action (deleting 1 book(s) from Kindle) without --yes in non-interactive mode.",
    "fix": "Preview first with `kt device delete \"Kindle Thing/Book.kfx\" --dry-run`, or confirm with `kt device delete \"Kindle Thing/Book.kfx\" --yes`.",
    "transient": false,
    "exit_code": 2
  },
  "duration_ms": 0
}
```

---

## Semantic Exit Codes

| Code | Name | Meaning |
| :---: | :--- | :--- |
| `0` | `OK` | Command succeeded. |
| `1` | `RUNTIME_ERROR` | General runtime or cancelled error. |
| `2` | `USAGE_ERROR` | Invalid arguments/flags, JSON parse failure, or missing `--yes` on a destructive command. |
| `3` | `NOT_FOUND` | Input file, book, series, or Kindle USB device not found. |
| `4` | `AUTH_OR_LIMIT` | Z-Library authentication required/invalid, or daily download quota reached. |
| `5` | `CONFLICT` | Resource conflict or DRM-protected file. |
| `75` | `TRANSIENT` | Temporary network timeout or USB device busy — safe to retry with backoff. |
| `78` | `CONFIG_ERROR` | Invalid configuration key, value, or `--data-dir`. |

---

## Command Tree

Run `kt <group> --help` or `kt schema "<group> <subcommand>" --json` for every flag and default.

### `kt book` — Local Books, Comics & Web Articles
- `kt book inspect [PATHS...] [--stdin]` — Inspect EPUB, CBZ/CBR/CB7/CBT, comic folders, PDF, DOCX, FB2, Markdown, MOBI/AZW3/KFX metadata, page count, and auto-detected reading direction.
- `kt book convert [PATHS...] [--stdin]` — Convert one or many books/comics to KFX (`CONT` v2) with GPU/SIMD pipeline, smart B&W compression, Kaleido 3 color optimization, thumbnails, X-Ray, and Word Wise.
  - Key flags: `--model <auto|paperwhite11|paperwhite12|colorsoft|scribe|scribe11|scribe-colorsoft|basic|oasis>`, `--profile <default|crisp|compact>`, `--color-profile <auto|standard|vivid|hyper>`, `--upscale <auto|off|fast|ai>`, `--spread <keep|split|rotate|both>`, `--panel-mode <virtual-panels|guided-view|off>`, `--ink-weight <off|subtle|bold>`, `--sharpen <off|subtle|medium|crisp>`, `--gamma <50..200>`, `--pdf-mode <print-replica|reflow|comic>`, `--direction <ltr|rtl>`, `--title`, `--author`, `--series`, `--series-index`, `--cover <IMG>`, `--params-json <JSON|@file.json>`, `--export-to <DIR>`, `--send`, `--force`.
- `kt book merge <INPUTS...> --output <PATH> --title <TITLE> [--mode auto|comic|epub]` — Merge comic chapters into one CBZ (with `ComicInfo.xml`) or rich documents into an EPUB 3 anthology.
- `kt book split <SOURCE> --output-dir <DIR> [--max-mb 1800 | --max-pages N | --parts N]` — Split huge comic archives/folders into Kindle-safe CBZ volumes.
- `kt book fetch-url <URL> [--output-dir <DIR>] [--convert] [--send]` — Fetch a web article, extract clean prose + images into EPUB 3, and optionally convert & send to Kindle.

### `kt device` — Connected Kindle USB / MTP Management
- `kt device status` — Check passive USB/volume detection, connected Kindle model, serial, and free/total storage.
- `kt device books [--query <Q>] [--series <S>] [--format-filter <FMT>] [--only-kindle-thing] [--limit 100] [--offset 0]` — List books on Kindle with title, author, series, reading progress, and `documents_path`.
- `kt device send [PATHS...] [--stdin] [--folder-layout flat|author|author-series|series] [--replace <DOC_PATH>] [--reconvert]` — Convert (or copy prebuilt `.kfx` directly) and transfer to Kindle with cover thumbnails, X-Ray, and Word Wise sidecars.
- `kt device delete <DOC_PATHS...> --yes` — Delete books (and unshared `.sdr` folders) from Kindle (`--dry-run` supported).
- `kt device meta <DOC_PATHS...> [--title ...] [--author ...] [--series ...] [--series-index ...] [--auto-number] [--organize-layout ...]` — Patch DRM-free KFX `$490` metadata in-place on Kindle with zero image/content re-encoding.
- `kt device auto-group [--apply --yes] [--series-format sort-only|prefix-series|suffix-series|off]` — Detect ungrouped series clusters on Kindle and optionally patch them in-place.
- `kt device pull <DOC_PATHS...> --output-dir <DIR>` — Pull books off Kindle onto local disk for re-processing or archiving.
- `kt device clippings [--file <PATH>] [--book <B>] [--query <Q>] [--export json|markdown|readwise-csv --output <PATH>]` — Parse and export Kindle `My Clippings.txt` highlights & notes (works offline with `--file`).
- `kt device vocab [--file <PATH>] [--query <Q>] [--export anki-tsv|csv|markdown|json --output <PATH>]` — Parse and export Kindle `vocab.db` Vocabulary Builder lookups (works offline with `--file`).
- `kt device backup [--list | --restore <BACKUP_DIR> --yes] [--backups-dir <DIR>]` — Create a new backup, list existing backups, or restore Kindle `.sdr` reading-progress/annotation sidecars.
- `kt device fonts <TTF_OR_OTF_PATHS...>` — Install custom `.ttf`/`.otf` reading fonts into the Kindle's `fonts/` folder.
- `kt device eject` — Safely eject/disconnect the Kindle.

### `kt online` — Unified Online Book (Z-Library) & Comic/Manga Search & Download
- `kt online search <QUERY> [--kind all|books|comics] [--limit 15] [--timeout-secs 35]` — Search Z-Library books & book series and online comic/manga series with progressive source updates on `stderr`.
- `kt online comic-info <--query <Q> [--pick 1] | --series-json <JSON|@file>>` — Fetch chapters and reintegrated volumes (handles decimal/bonus chapters like `125.5` automatically).
- `kt online download --kind <book|book-series|comic> <--query <Q> [--pick 1] | --item-json <JSON|@file>> [--volumes all|1-3,5] [--max-parallel 1..8] [--convert] [--export-to <DIR>] [--send]` — Download via the parallel queue with live throughput (`MB/s`), graceful guest/daily-limit handling (exit `4`), and optional one-shot convert + Kindle send.
- `kt online auth <status|login|logout|probe>` — Check quota/session, authenticate safely (using `--password-env`, `--password-file`, `--password-stdin`, or `--remix-userid` + `--remix-userkey-env`), sign out, or probe Z-Library mirror health.

### `kt calibre` & `kt metadata`
- `kt calibre scan [--library <DIR>] [--query <Q>] [--limit 50] [--offset 0]` — Scan and search a local Calibre library with live progress.
- `kt calibre send --query <Q> [--library <DIR>] [--limit 10] [--no-send] [--export-to <DIR>]` — Convert and push matching Calibre books (preserving Calibre OPF metadata & covers).
- `kt metadata search --title <T> [--author <A>] [--isbn <ISBN>] [--kind book|comic]` — Query Apple Books, Google Books, Open Library, and manga catalogs.
- `kt metadata covers --title <T> [--author <A>] [--download-dir <DIR>]` — Fetch high-resolution cover candidates (and optionally save them locally).

### `kt config`, `kt models`, `kt schema`, `kt guide`, `kt completions`
- `kt config path` / `kt config show` / `kt config set <key=value>...` / `kt config profiles` / `kt config doctor` / `kt config install-skill [--uninstall]`
  - Writable `config set` keys: `kindle_model`, `smart_compression_profile`, `color_profile`, `comic_upscale`, `spread_mode`, `panel_mode`, `ink_weight`, `comic_sharpen`, `device_folder_layout`, `series_title_format`, `crop_margins`, `clean_scans`, `auto_deskew`, `hdv_tiles`, `smart_bw_compression`, `one_bit_bw`, `four_bit_png`, `generate_xray`, `generate_wordwise`, `calibre_library_path`, `zlib_domain`, `max_parallel_downloads`.
- `kt models status` / `kt models ensure` — Check or download (with SHA-256 verification and live MB/s progress) the Waifu2x 2× ONNX upscaling model.
- `kt schema [COMMAND]` — Runtime JSON schema for the whole CLI or a specific subcommand (e.g. `kt schema "device send" --json`).
- `kt guide` — Built-in AI agent quickstart guide.
- `kt completions <bash|zsh|fish|powershell|elvish>` — Emit shell completion scripts.

---

## Agent & Scripting Recipes

### Keep `stdout` JSON and `stderr` NDJSON Progress Separate
```sh
kt book convert ./Vol4.cbz --model colorsoft --json --progress ndjson \
  1>result.json \
  2>progress.ndjson

# Final result:
jq '.data.items[0] | {title, pages, bytes, output}' result.json

# Live progress trace:
tail -n 3 progress.ndjson
```

### Pipe `kt online search` directly into `kt online download`
```sh
kt online search "Dune" --kind books --limit 1 --json \
  | jq -c '.data.books[0]' > /tmp/dune.json

kt online download --kind book --item-json @/tmp/dune.json --convert --send --json --progress ndjson
```

### Authenticate Z-Library Without Exposing Secrets in Shell History or Process Args
```sh
export ZLIB_PASSWORD='...'
kt online auth login --email you@example.com --password-env ZLIB_PASSWORD --json
```
