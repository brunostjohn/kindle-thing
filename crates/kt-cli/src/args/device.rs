//! Argument definitions for `kt device` (USB Mass Storage & MTP Kindle management).

use super::{CliFolderLayout, CliSeriesFormat, ConvertFlags};
use clap::{Args, Subcommand, ValueEnum};
use std::path::PathBuf;

const DEVICE_EXAMPLES: &str = "\
EXAMPLES:
  kt device status --json
  kt device books --series \"Death Note\" --fields documents_path,title,reading_progress_pct
  kt device send ./Dune.epub ./Vol1.cbz --folder-layout author-series
  kt device delete \"Kindle Thing/OldBook.kfx\" --dry-run
  kt device delete \"Kindle Thing/OldBook.kfx\" --yes
  kt device meta \"Kindle Thing/Vol1.kfx\" --series \"Death Note\" --series-index 1
  kt device pdoc-upgrade --dry-run
  kt device pdoc-upgrade --apply --yes
  kt device pdoc-upgrade --to-pdoc --targets \"Kindle Thing/Unlisted.kfx\" --apply --yes
  kt device auto-group --dry-run
  kt device prune-empty --yes
  kt device clippings --export markdown --output ./highlights.md
  kt device vocab --export anki-tsv --output ./vocab.tsv";

#[derive(Debug, Args)]
#[command(after_long_help = DEVICE_EXAMPLES)]
pub struct DeviceArgs {
    #[command(subcommand)]
    pub command: DeviceCommand,
}

#[derive(Debug, Subcommand)]
pub enum DeviceCommand {
    /// Detect connected Kindles (USB/MTP + mounted volumes), model, serial, and storage space.
    Status,
    /// List books on the connected Kindle with reading progress, series, format, and size.
    Books(DeviceBooksArgs),
    /// Convert (if needed) and send books + thumbnails + X-Ray/Word Wise sidecars to Kindle.
    Send(Box<DeviceSendArgs>),
    /// Delete books and unshared `.sdr` sidecars from the connected Kindle (requires `--yes`).
    Delete(DeviceDeleteArgs),
    /// Patch metadata in-place on DRM-free `.kfx` books on Kindle while preserving `.sdr` progress.
    Meta(DeviceMetaArgs),
    /// Analyze on-device `.kfx` books and auto-group detected series clusters.
    AutoGroup(DeviceAutoGroupArgs),
    /// Match real live-cover Amazon `B0…` ASINs for `PDOC` (or fake-ASIN) `.kfx` books and upgrade to `EBOK` (or downgrade unlisted books to `PDOC`).
    PdocUpgrade(DevicePdocUpgradeArgs),
    /// Remove empty legacy subfolders under `documents/` (never touches `Downloads/` or `Kindle Thing/` root).
    PruneEmpty,
    /// Pull books from Kindle to a local folder (losslessly extracts comic `.kfx` to `.cbz`).
    Pull(DevicePullArgs),
    /// Read, filter, and export Kindle `My Clippings.txt` highlights & notes.
    Clippings(DeviceClippingsArgs),
    /// Read, filter, and export Kindle Vocabulary Builder (`vocab.db`) lookups.
    Vocab(DeviceVocabArgs),
    /// Back up or list Kindle `.sdr` reading-progress backups.
    Backup(DeviceBackupArgs),
    /// Install custom `.ttf` / `.otf` reading fonts into the Kindle's `fonts/` folder.
    Fonts(DeviceFontsArgs),
    /// Safely disconnect and eject the connected Kindle.
    Eject,
}

#[derive(Debug, Args)]
pub struct DeviceBooksArgs {
    /// Case-insensitive substring filter across title, author, series, and path.
    #[arg(long)]
    pub query: Option<String>,

    /// Filter to a specific series name (case-insensitive substring).
    #[arg(long)]
    pub series: Option<String>,

    /// Filter by file format (e.g. `KFX`, `EPUB`, `AZW3`, `PDF`).
    #[arg(long)]
    pub format_filter: Option<String>,

    /// Only list books inside `documents/Kindle Thing/`.
    #[arg(long)]
    pub only_kindle_thing: bool,

    /// Maximum books to return (`0` = unlimited).
    #[arg(long, default_value_t = 100)]
    pub limit: usize,

    /// Skip the first N matching books (pagination).
    #[arg(long, default_value_t = 0)]
    pub offset: usize,
}

#[derive(Debug, Args)]
pub struct DeviceSendArgs {
    /// Local books/comics/folders or already-converted `.kfx` files to send.
    pub paths: Vec<PathBuf>,

    /// Read additional paths (one per line) from stdin.
    #[arg(long)]
    pub stdin: bool,

    /// Destination folder layout inside `documents/Kindle Thing/`.
    #[arg(long, value_enum)]
    pub folder_layout: Option<CliFolderLayout>,

    /// Replace an existing on-device `documents/` path in-place (preserves `.sdr` progress).
    #[arg(long)]
    pub replace: Option<String>,

    /// Force reconversion even if input is already `.kfx`.
    #[arg(long)]
    pub reconvert: bool,

    /// Staging work directory for conversion (default: `<data_dir>/cli-work`).
    #[arg(long)]
    pub work_dir: Option<PathBuf>,

    #[command(flatten)]
    pub opts: ConvertFlags,
}

#[derive(Debug, Args)]
pub struct DeviceDeleteArgs {
    /// Book targets on Kindle (`documents_path`, `relative_path`, or `filename`).
    #[arg(required = true)]
    pub targets: Vec<String>,
}

#[derive(Debug, Args)]
pub struct DeviceMetaArgs {
    /// On-device `.kfx` targets (`documents_path`, `relative_path`, or `filename`).
    #[arg(required = true)]
    pub targets: Vec<String>,

    /// New book title.
    #[arg(long)]
    pub title: Option<String>,

    /// New author(s) (semicolon-separated for multiple).
    #[arg(long)]
    pub author: Option<String>,

    /// New series name.
    #[arg(long)]
    pub series: Option<String>,

    /// Explicit series index (e.g. `1`, `2.5`).
    #[arg(long)]
    pub series_index: Option<String>,

    /// Auto-number targets sequentially starting from `--start-index`.
    #[arg(long)]
    pub auto_number: bool,

    /// Starting index when `--auto-number` is set.
    #[arg(long, default_value_t = 1)]
    pub start_index: u32,

    /// Comma-separated tags.
    #[arg(long)]
    pub tags: Option<String>,

    /// Publisher name.
    #[arg(long)]
    pub publisher: Option<String>,

    /// Book description / synopsis.
    #[arg(long)]
    pub description: Option<String>,

    /// Publication date (e.g. `2021-05-04`).
    #[arg(long)]
    pub pub_date: Option<String>,

    /// Series title formatting mode (`sort-only`, `prefix-series`, `suffix-series`, `off`).
    #[arg(long, value_enum)]
    pub series_format: Option<CliSeriesFormat>,

    /// Language code (e.g. `en`, `ja`).
    #[arg(long)]
    pub language: Option<String>,

    /// ASIN override.
    #[arg(long)]
    pub asin: Option<String>,

    /// Reorganize updated books into this folder layout on Kindle.
    #[arg(long, value_enum)]
    pub organize_layout: Option<CliFolderLayout>,
}

#[derive(Debug, Args)]
pub struct DeviceAutoGroupArgs {
    /// Apply the proposed series metadata updates in-place (omit to preview plan only).
    #[arg(long)]
    pub apply: bool,

    /// Series title formatting mode (`sort-only`, `prefix-series`, `suffix-series`, `off`).
    #[arg(long, value_enum)]
    pub series_format: Option<CliSeriesFormat>,

    /// Optionally reorganize grouped books into folders (`flat`, `author`, `author-series`, `series`).
    #[arg(long, value_enum)]
    pub organize_layout: Option<CliFolderLayout>,
}

#[derive(Debug, Args)]
pub struct DevicePdocUpgradeArgs {
    /// Limit to specific on-device targets (`documents_path`, `relative_path`, or `filename`).
    #[arg(long)]
    pub targets: Vec<String>,

    /// Apply changes in-place on Kindle (omit to preview matched ASINs and cover checks only).
    #[arg(long)]
    pub apply: bool,

    /// Skip online Open Library / Goodreads / Amazon cover CDN lookups (use embedded ASINs only).
    #[arg(long)]
    pub offline: bool,

    /// Also fill missing author/publisher metadata from matched online records.
    #[arg(long)]
    pub fill_metadata: bool,

    /// Downgrade `--targets` from `EBOK` to `PDOC` (generates a 32-char PDOC ID so MTP Kindles render embedded KFX covers for delisted/unreleased books).
    #[arg(long)]
    pub to_pdoc: bool,
}

#[derive(Debug, Args)]
pub struct DevicePullArgs {
    /// On-device book targets (`documents_path`, `relative_path`, or `filename`).
    #[arg(required = true)]
    pub targets: Vec<String>,

    /// Local destination directory for pulled books / extracted `.cbz` comics.
    #[arg(short = 'o', long)]
    pub output_dir: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ClippingsExportFormat {
    Json,
    Markdown,
    ReadwiseCsv,
}

#[derive(Debug, Args)]
pub struct DeviceClippingsArgs {
    /// Read from a local `My Clippings.txt` file instead of connecting to a Kindle.
    #[arg(long)]
    pub file: Option<PathBuf>,

    /// Filter clippings by text/book/author substring.
    #[arg(long)]
    pub query: Option<String>,

    /// Filter to a specific book title substring.
    #[arg(long)]
    pub book: Option<String>,

    /// Maximum books to include in stdout output (`0` = unlimited).
    #[arg(long, default_value_t = 50)]
    pub limit: usize,

    /// Export filtered clippings to a file or directory (`json`, `markdown`, `readwise-csv`).
    #[arg(long, value_enum)]
    pub export: Option<ClippingsExportFormat>,

    /// Destination path when `--export` is specified.
    #[arg(short = 'o', long)]
    pub output: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum VocabExportFormat {
    Json,
    Markdown,
    Csv,
    AnkiTsv,
}

#[derive(Debug, Args)]
pub struct DeviceVocabArgs {
    /// Read from a local `vocab.db` SQLite file instead of connecting to a Kindle.
    #[arg(long)]
    pub file: Option<PathBuf>,

    /// Filter entries by word, stem, usage, or book title substring.
    #[arg(long)]
    pub query: Option<String>,

    /// Filter by language code (e.g. `en`, `ja`).
    #[arg(long)]
    pub lang: Option<String>,

    /// Filter by mastery status (`true` = mastered, `false` = learning).
    #[arg(long)]
    pub mastered: Option<bool>,

    /// Maximum entries to return in stdout (`0` = unlimited).
    #[arg(long, default_value_t = 100)]
    pub limit: usize,

    /// Export filtered vocabulary to a file (`json`, `markdown`, `csv`, `anki-tsv`).
    #[arg(long, value_enum)]
    pub export: Option<VocabExportFormat>,

    /// Destination path when `--export` is specified.
    #[arg(short = 'o', long)]
    pub output: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct DeviceBackupArgs {
    /// List existing local `.sdr` backups instead of creating a new backup.
    #[arg(long)]
    pub list: bool,

    /// Restore an existing backup directory onto the connected Kindle (requires `--yes`).
    #[arg(long)]
    pub restore: Option<PathBuf>,

    /// Override backups storage directory (default: `<data_dir>/sdr-backups`).
    #[arg(long)]
    pub backups_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct DeviceFontsArgs {
    /// Local `.ttf` or `.otf` font files to install into Kindle `fonts/`.
    #[arg(required = true)]
    pub paths: Vec<PathBuf>,
}
