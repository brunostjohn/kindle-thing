---
name: kindle-thing-cli
description: Operate the Kindle Thing CLI (`kt`) autonomously to inspect, convert, merge, split, download (Z-Library & online comics/manga), organize, and manage books, comics, highlights, vocabulary, Calibre libraries, and USB/MTP Kindle devices with structured JSON envelopes and live NDJSON progress streaming.
---

# Kindle Thing CLI (`kt`) — Agent Operator Skill

Use this skill whenever the user asks you to convert books/comics/manga for Kindle, search or download books or comic series, organize a Kindle library, patch KFX series metadata, export Kindle highlights or Vocabulary Builder entries, bridge a local Calibre library, or automate Kindle workflows via the `kt` CLI.

> **Discoverability:** `kt` is bundled with Kindle Thing (Settings → CLI & AI agents). At any time, run `kt guide --json` for a quickstart summary or `kt schema [subcommand] --json` (e.g., `kt schema "book convert" --json`) to inspect every flag, enum value, default, env var, exit code, and NDJSON progress event directly from the live binary.

## 1. Strict Output & Progress Contract

`kt` obeys a strict two-stream contract so agent harnesses can parse results deterministically while monitoring long-running operations:

- **`stdout` = Primary Data ONLY**
  - When piped (non-TTY) or passed `--json`, `stdout` emits **one** JSON envelope and **zero** ANSI escape codes:
    - Success: `{"status":"ok","command":"...","data":{...},"warnings":[...],"next_steps":[...],"duration_ms":123}`
    - Error: `{"status":"error","command":"...","error":{"code":"...","message":"...","context":"...","fix":"...","transient":false,"exit_code":2},"duration_ms":12}`
  - With `--ndjson`, list-producing commands stream one JSON object per line on `stdout`.
  - **Never** merge `stderr` into `stdout` (`2>&1`) before feeding `stdout` to `jq` or a JSON parser.
- **`stderr` = Live Progress Stream ONLY**
  - When piped (or with `--progress ndjson`), `stderr` streams newline-delimited JSON progress events (throttled ~120 ms, guaranteed on stage changes and completion) with zero ANSI codes:
    - `start`: `{"event":"start","ts":"...","op":"book.convert","total_items":3,"detail":{...}}`
    - `item_start`: `{"event":"item_start","ts":"...","op":"book.convert","item_index":1,"item_total":3,"item":"Vol 1.cbz","stage":"inspect"}`
    - `progress`: `{"event":"progress","ts":"...","op":"book.convert","item_index":1,"item_total":3,"item":"Vol 1.cbz","stage":"converting","message":"...","pct":48.2,"item_pct":48.2,"overall_pct":16.1,"current":109,"total":227,"rate":27.2,"rate_unit":"pages/s","elapsed_ms":4010,"eta_ms":4320}`
    - `item_done`: `{"event":"item_done","ts":"...","op":"book.convert","item_index":1,"item_total":3,"item":"Vol 1","ok":true,"elapsed_ms":8252,"detail":{"output":"...","bytes":45596652,"pages":227,"volumes":1,"cached":false}}`
    - `done`: `{"event":"done","ts":"...","op":"book.convert","ok":true,"elapsed_ms":8252,"completed":1,"failed":0}`
  - Pass `--progress off` (or `-q`) only if you intentionally want silent `stderr`.
  - For long conversions or multi-volume downloads, tail `stderr` lines to confirm active forward progress (`pct`, `rate`, `eta_ms`) rather than assuming a hang.

## 2. Semantic Exit Code Decision Table

| Exit Code | Meaning | `error.code` examples | Agent Action |
| :---: | :--- | :--- | :--- |
| `0` | Success | — | Parse `stdout` JSON `.data` and optional `.next_steps`. |
| `1` | General runtime error | `RUNTIME_ERROR`, `CANCELLED` | Inspect `error.message` and `error.fix`; surface to user if unrecoverable. |
| `2` | Usage / validation / safety guard | `USAGE_ERROR`, `CONFIRMATION_REQUIRED` | Fix flags via `kt schema "<cmd>" --json`; if `CONFIRMATION_REQUIRED`, preview with `--dry-run` and re-run with `--yes` once approved. |
| `3` | Resource or device not found | `NOT_FOUND`, `DEVICE_NOT_CONNECTED` | Verify file paths, run `kt device status --json`, or ask user to plug in and unlock the Kindle. |
| `4` | Auth required or daily limit hit | `AUTH_REQUIRED`, `RATE_LIMITED` | Check `kt online auth status --json`; ask user to supply credentials via env/file/stdin or wait for daily quota reset. |
| `5` | Conflict or DRM-protected | `CONFLICT`, `DRM_PROTECTED` | Do **not** retry; inform user (DRM-protected files cannot be converted or patched in-place). |
| `75` | Transient failure (retryable) | `TRANSIENT_NETWORK`, `DEVICE_BUSY` | Safe to retry with exponential backoff; for `DEVICE_BUSY`, ask user to close Calibre/Finder/MTP apps; for network issues, run `kt online auth probe --json`. |
| `78` | Configuration error | `CONFIG_ERROR` | Check `kt config show --json` and fix invalid key/value or `--data-dir`. |

## 3. Core Autonomous Workflows

### A. Preflight Environment & Kindle Check
```sh
kt config doctor --json
kt device status --json
```
Checks GPU acceleration (`gpu_available`), Waifu2x 2× ONNX model cache (`neural_model_ready`), connected USB/MTP Kindles, Z-Library auth/quota, and Calibre library validity.

### B. Inspect, Dry-Run, and Convert Local Books & Manga
```sh
# 1. Inspect metadata, reading direction, page count, and format
kt book inspect ./Vol1.cbz --json --fields source,kind,title,author,series,pages,direction

# 2. Preview planned conversion targets
kt book convert ./Vol1.cbz --model colorsoft --profile crisp --export-to ./out --dry-run --json

# 3. Convert with live NDJSON progress on stderr and pure JSON result on stdout
kt book convert ./Vol1.cbz --model colorsoft --profile crisp --export-to ./out --json --progress ndjson
```
Batch-convert from stdin (e.g. a whole folder of CBZs):
```sh
find ./manga -name '*.cbz' | sort | kt book convert --stdin --model colorsoft --profile default --json --progress ndjson
```
Advanced per-job overrides can be passed as raw JSON or `@file.json`:
```sh
kt book convert ./Vol1.cbz --params-json '{"overrides":{"crop_margins":true,"comic_gamma_pct":95}}' --json
```

### C. Convert & Send Directly to Kindle
```sh
# Preview folder layout & action (direct KFX copy vs convert + copy)
kt device send ./Vol1.cbz ./Vol2.cbz --folder-layout author-series --dry-run --json

# Execute transfer (copies KFX + thumbnails + X-Ray + Word Wise sidecars)
kt device send ./Vol1.cbz ./Vol2.cbz --folder-layout author-series --json --progress ndjson

# Safely eject before unplugging
kt device eject --json
```

### D. Search & Download Online Books (Z-Library) and Comic/Manga Series
```sh
# 1. Unified search across books, book series, and comic/manga series
kt online search "Death Note" --json --limit 8

# 2. Inspect reintegrated comic volumes (handles decimal chapters like 125.5 automatically)
kt online comic-info --query "Death Note" --pick 1 --json --fields volume_number,title,chapter_range_label

# 3. Preview download plan
kt online download --query "Death Note" --kind comic --pick 1 --volumes 1-3 --dry-run --json

# 4. Download via parallel queue, convert to KFX, and send straight to Kindle
kt online download --query "Death Note" --kind comic --pick 1 --volumes 1-3 --max-parallel 4 --convert --send --json --progress ndjson

# Download a Z-Library book (or full book series with --kind book-series)
kt online download --query "Dune" --kind book --pick 1 --convert --json --progress ndjson
```
- Always respect Z-Library quota/errors: exit `4` (`RATE_LIMITED` / `AUTH_REQUIRED`) means do not loop retries; report the quota status from `kt online auth status --json`.
- Comic catalog backend connectors are intentionally hidden from end users — refer only to the unified comic/manga search results, never internal source names.

### E. Manage On-Device Kindle Library & Series Grouping
```sh
# Compact listing (token-efficient field projection + pagination)
kt device books --json --limit 30 --offset 0 --fields documents_path,title,author,series,series_index,reading_progress_pct

# Auto-detect ungrouped series clusters (safe preview by default)
kt device auto-group --dry-run --json

# Apply in-place KFX metadata patching (zero image/content re-encoding!)
kt device auto-group --apply --yes --json

# Patch specific books in-place & auto-number a series
kt device meta "Kindle Thing/Vol1.kfx" "Kindle Thing/Vol2.kfx" \
  --series "Death Note" --auto-number --start-index 1 --organize-layout author-series --json

# Upgrade PDOC / synthetic-ASIN KFX books to EBOK with live Amazon cover verification (preview by default)
kt device pdoc-upgrade --dry-run --json
kt device pdoc-upgrade --apply --yes --json

# Downgrade delisted/unreleased EBOKs to PDOC so MTP Kindles render embedded KFX covers
kt device pdoc-upgrade --to-pdoc --targets "Kindle Thing/Author/Series/Unlisted.kfx" --apply --yes --json

# Prune empty legacy folders under documents/ (leaves Downloads/ & Kindle Thing/ root intact)
kt device prune-empty --yes --json

# Delete books from Kindle (ALWAYS preview with --dry-run first, then require --yes)
kt device delete "Kindle Thing/OldBook.kfx" --dry-run --json
kt device delete "Kindle Thing/OldBook.kfx" --yes --json
```
- **MTP Kindle cover rule (`supports_system_thumbnails: false`)**: Modern MTP Kindles (Scribe Colorsoft, Colorsoft, PW12) hide `system/thumbnails/` and ignore embedded KFX covers for `EBOK` files. Always verify real `B0…` Amazon ASINs (never synthetic `B9…` IDs) before sending as `EBOK`, and keep delisted/unreleased/non-Amazon-US books as `PDOC` so the Kindle displays their embedded KFX covers.
- **Replacing reprocessed books (`--replace`)**: `kt device send --replace <documents_path>` automatically remaps `.sdr/*.yjf` KRDS reading-progress tokens onto the rebuilt KFX's `$265`/`$550` tables and removes stale old-ASIN `XRAY.*`/`LanguageLayer.*` sidecars.

### F. Export Highlights, Vocabulary, Backups & Web Articles
```sh
# Export Kindle My Clippings.txt to Markdown / JSON / Readwise CSV (works offline with --file too)
kt device clippings --export markdown --output ./highlights.md --json

# Export Kindle Vocabulary Builder lookups to Anki TSV / CSV / Markdown / JSON
kt device vocab --export anki-tsv --output ./vocab.tsv --json

# Backup, list, or restore Kindle .sdr reading-progress/annotation sidecars
kt device backup --json
kt device backup --list --json
kt device backup --restore /path/to/backup --yes --json

# Turn a web article URL into a clean EPUB 3 -> KFX -> Kindle
kt book fetch-url "https://example.com/long-essay" --convert --send --json
```

### G. Merge, Split, Calibre & Cover/Metadata Lookups
```sh
# Merge comic chapters into one CBZ (or documents into an EPUB anthology)
kt book merge ./ch01.cbz ./ch02.cbz --mode comic --output ./Vol01.cbz --title "Series Vol. 1" --direction rtl --json

# Split an oversized comic archive into <= 1800 MB (or --parts N / --max-pages N) CBZ volumes
kt book split ./Omnibus.cbz --max-mb 1800 --output-dir ./split --json

# Scan and push books from a local Calibre library
kt calibre scan --library "/path/to/Calibre Library" --query "Sanderson" --json --limit 20
kt calibre send --query "Way of Kings" --limit 1 --dry-run --json

# Search online metadata & cover candidates
kt metadata search --title "Dune" --author "Frank Herbert" --json
kt metadata covers --title "Dune" --download-dir ./covers --json
```

## 4. Safety, Context-Budget, and Security Rules

1. **Always keep responses compact**: pass `--fields` and `--limit` on list commands (`device books`, `calibre scan`, `online search`, `device clippings`, `device vocab`) so you don't flood your context window with huge arrays.
2. **Dry-run before destructive mutations**: run `--dry-run` before `device delete`, `device auto-group --apply`, `device backup --restore`, or large batch sends. Non-interactive destructive commands fail fast with exit `2` (`CONFIRMATION_REQUIRED`) unless `--yes` is explicitly passed.
3. **Never pass secrets as CLI flags**: `kt online auth login` rejects plaintext password arguments by design. Authenticate via `--password-env ZLIB_PASSWORD`, `--password-file /path/to/secret`, or `--password-stdin` (or `--remix-userid` + `--remix-userkey-env ZLIB_USERKEY`).
4. **Isolate test/sandbox state**: pass `--data-dir /tmp/kt-sandbox` (or `KINDLE_THING_DATA=...`) whenever experimenting so you never clobber the user's real settings, Z-Library session, or conversion cache.
5. **Follow HATEOAS `next_steps`**: success envelopes include ready-to-run `next_steps` commands tailored to the current result.
