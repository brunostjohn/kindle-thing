//! Argument definitions for `kt online`, `kt calibre`, and `kt metadata`.

use super::{CliFolderLayout, ConvertFlags};
use clap::{Args, Subcommand, ValueEnum};
use std::path::PathBuf;

const ONLINE_EXAMPLES: &str = "\
EXAMPLES:
  kt online auth status --json
  ZLIB_PASSWORD=... kt online auth login --email user@example.com --password-env ZLIB_PASSWORD
  kt online search \"Death Note\" --json --limit 10
  kt online comic-info --query \"Death Note\" --pick 1 --json
  kt online download --query \"Dune\" --kind book --pick 1 --convert
  kt online download --query \"Death Note\" --kind comic --pick 1 --volumes 1-3 --convert --send";

#[derive(Debug, Args)]
#[command(after_long_help = ONLINE_EXAMPLES)]
pub struct OnlineArgs {
    #[command(subcommand)]
    pub command: OnlineCommand,
}

#[derive(Debug, Subcommand)]
pub enum OnlineCommand {
    /// Search Z-Library books & series and comic/manga catalogs with progressive source updates.
    Search(OnlineSearchArgs),
    /// Fetch chapters and reintegrated volume list for a comic/manga series.
    ComicInfo(OnlineComicInfoArgs),
    /// Download a book, book series, comic volume(s), or full comic series with live queue progress.
    Download(Box<OnlineDownloadArgs>),
    /// Manage Z-Library authentication, daily quota status, and mirror probing.
    #[command(subcommand)]
    Auth(OnlineAuthCommand),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum SearchKind {
    #[default]
    All,
    Books,
    Comics,
}

#[derive(Debug, Args)]
pub struct OnlineSearchArgs {
    /// Search query (book title, author, ISBN, or comic/manga series name).
    pub query: String,

    /// Restrict results to books, comics, or both.
    #[arg(long, value_enum, default_value_t = SearchKind::All)]
    pub kind: SearchKind,

    /// Maximum results per category (`books`, `book_series`, `comics`).
    #[arg(long, default_value_t = 15)]
    pub limit: usize,

    /// Timeout in seconds for search completion.
    #[arg(long, default_value_t = 35)]
    pub timeout_secs: u64,
}

#[derive(Debug, Args)]
pub struct OnlineComicInfoArgs {
    /// Search query to locate the comic series (used with `--pick`).
    #[arg(long)]
    pub query: Option<String>,

    /// 1-based result index from `--query` comic results.
    #[arg(long, default_value_t = 1)]
    pub pick: usize,

    /// Exact serialized `ComicSeriesResult` JSON (or `@file.json`) from `kt online search --json`.
    #[arg(long)]
    pub series_json: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum DownloadKind {
    #[default]
    Book,
    BookSeries,
    Comic,
}

#[derive(Debug, Args)]
pub struct OnlineDownloadArgs {
    /// Search query to select a target from (paired with `--kind` and `--pick`).
    #[arg(long)]
    pub query: Option<String>,

    /// Target item type (`book`, `book-series`, `comic`).
    #[arg(long, value_enum, default_value_t = DownloadKind::Book)]
    pub kind: DownloadKind,

    /// 1-based match index to download when using `--query`.
    #[arg(long, default_value_t = 1)]
    pub pick: usize,

    /// Exact serialized `ZlibBook`, `BookSeriesGroup`, or `ComicSeriesResult` JSON (or `@file.json`).
    #[arg(long)]
    pub item_json: Option<String>,

    /// Volume filter for comics (e.g. `1`, `1-3`, `1,2,5`, or `all`; default: `all`).
    #[arg(long, default_value = "all")]
    pub volumes: String,

    /// Max parallel downloads (1..=8).
    #[arg(long)]
    pub max_parallel: Option<usize>,

    /// Also convert downloaded files to KFX automatically.
    #[arg(long)]
    pub convert: bool,

    /// Also send converted KFX files to the connected Kindle (implies `--convert`).
    #[arg(long)]
    pub send: bool,

    /// Export converted KFX + sidecars to this directory (implies `--convert`).
    #[arg(long)]
    pub export_to: Option<PathBuf>,

    /// Kindle folder layout when `--send` is set.
    #[arg(long, value_enum)]
    pub folder_layout: Option<CliFolderLayout>,

    #[command(flatten)]
    pub opts: ConvertFlags,
}

#[derive(Debug, Subcommand)]
pub enum OnlineAuthCommand {
    /// Show current Z-Library auth status, active mirror, and remaining daily download quota.
    Status,
    /// Authenticate with Z-Library (secrets accepted ONLY via env var, file, or stdin — never plain flags).
    Login(OnlineLoginArgs),
    /// Clear saved Z-Library session credentials.
    Logout,
    /// Probe known Z-Library EAPI mirrors and rank healthy domains by latency.
    Probe,
}

#[derive(Debug, Args)]
pub struct OnlineLoginArgs {
    /// Account email address (for email + password login).
    #[arg(long)]
    pub email: Option<String>,

    /// Environment variable name holding your Z-Library password (e.g. `ZLIB_PASSWORD`).
    #[arg(long)]
    pub password_env: Option<String>,

    /// File path containing your Z-Library password (trimmed of trailing newline).
    #[arg(long)]
    pub password_file: Option<PathBuf>,

    /// Read password from stdin (single line).
    #[arg(long)]
    pub password_stdin: bool,

    /// Session cookie `remix_userid` (alternative to email/password).
    #[arg(long)]
    pub remix_userid: Option<String>,

    /// Environment variable name holding `remix_userkey` (default: `ZLIB_USERKEY`).
    #[arg(long)]
    pub remix_userkey_env: Option<String>,

    /// Optional preferred Z-Library mirror domain (e.g. `https://z-lib.sk`).
    #[arg(long)]
    pub domain: Option<String>,
}

const CALIBRE_EXAMPLES: &str = "\
EXAMPLES:
  kt calibre scan --library \"~/Calibre Library\" --query \"Sanderson\" --json
  kt calibre send --query \"Dune\" --limit 1 --dry-run";

#[derive(Debug, Args)]
#[command(after_long_help = CALIBRE_EXAMPLES)]
pub struct CalibreArgs {
    #[command(subcommand)]
    pub command: CalibreCommand,
}

#[derive(Debug, Subcommand)]
pub enum CalibreCommand {
    /// Scan and search a local Calibre library with live progress.
    Scan(CalibreScanArgs),
    /// Convert and send matching Calibre books (preserving Calibre OPF metadata & covers).
    Send(Box<CalibreSendArgs>),
}

#[derive(Debug, Args)]
pub struct CalibreScanArgs {
    /// Path to Calibre library root (default: persisted `calibre_library_path` setting).
    #[arg(long)]
    pub library: Option<PathBuf>,

    /// Search filter across title, author, series, tags, and ISBN.
    #[arg(long)]
    pub query: Option<String>,

    /// Maximum matching books to return (`0` = unlimited).
    #[arg(long, default_value_t = 50)]
    pub limit: usize,

    /// Skip the first N matches.
    #[arg(long, default_value_t = 0)]
    pub offset: usize,
}

#[derive(Debug, Args)]
pub struct CalibreSendArgs {
    /// Path to Calibre library root (default: persisted `calibre_library_path`).
    #[arg(long)]
    pub library: Option<PathBuf>,

    /// Search query selecting Calibre books to convert & send.
    #[arg(long)]
    pub query: String,

    /// Maximum matching books to process (safety cap for agents; default: 10).
    #[arg(long, default_value_t = 10)]
    pub limit: usize,

    /// Export KFX bundles locally instead of (or in addition to) sending to Kindle.
    #[arg(long)]
    pub export_to: Option<PathBuf>,

    /// Convert only without sending to Kindle.
    #[arg(long)]
    pub no_send: bool,

    /// Destination Kindle folder layout.
    #[arg(long, value_enum)]
    pub folder_layout: Option<CliFolderLayout>,

    #[command(flatten)]
    pub opts: ConvertFlags,
}

const METADATA_EXAMPLES: &str = "\
EXAMPLES:
  kt metadata search --title \"Dune\" --author \"Frank Herbert\" --json
  kt metadata search --title \"Death Note Vol. 1\" --kind comic --limit 5
  kt metadata covers --title \"Dune\" --download-dir ./covers --limit 3";

#[derive(Debug, Args)]
#[command(after_long_help = METADATA_EXAMPLES)]
pub struct MetadataArgs {
    #[command(subcommand)]
    pub command: MetadataCommand,
}

#[derive(Debug, Subcommand)]
pub enum MetadataCommand {
    /// Search Apple Books, Google Books, OpenLibrary, and manga metadata providers.
    Search(MetadataSearchArgs),
    /// Search and optionally download high-resolution cover art candidates.
    Covers(MetadataCoversArgs),
}

#[derive(Debug, Args)]
pub struct MetadataSearchArgs {
    /// Book or comic title to search.
    #[arg(long)]
    pub title: String,

    /// Optional author or creator name.
    #[arg(long, default_value = "")]
    pub author: String,

    /// Optional ISBN-10 or ISBN-13.
    #[arg(long, default_value = "")]
    pub isbn: String,

    /// Optional ASIN.
    #[arg(long, default_value = "")]
    pub asin: String,

    /// Optional series name.
    #[arg(long, default_value = "")]
    pub series: String,

    /// Optional series volume number.
    #[arg(long, default_value = "")]
    pub series_index: String,

    /// Content kind (`book` or `comic`).
    #[arg(long, default_value = "book")]
    pub kind: String,

    /// Maximum candidates to return.
    #[arg(long, default_value_t = 10)]
    pub limit: usize,
}

#[derive(Debug, Args)]
pub struct MetadataCoversArgs {
    /// Book or comic title.
    #[arg(long)]
    pub title: String,

    /// Optional author name.
    #[arg(long, default_value = "")]
    pub author: String,

    /// Optional ISBN.
    #[arg(long, default_value = "")]
    pub isbn: String,

    /// Optional ASIN.
    #[arg(long, default_value = "")]
    pub asin: String,

    /// Content kind (`book` or `comic`).
    #[arg(long, default_value = "book")]
    pub kind: String,

    /// Maximum cover candidates to return.
    #[arg(long, default_value_t = 6)]
    pub limit: usize,

    /// Download the top cover candidates into this directory.
    #[arg(long)]
    pub download_dir: Option<PathBuf>,
}
