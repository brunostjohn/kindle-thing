//! Root `clap` CLI definition, global agent-DX flags, and top-level noun-verb command tree.

pub mod book;
pub mod config;
pub mod device;
pub mod online;

use clap::{Args, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use std::path::PathBuf;

pub use book::{BookArgs, BookCommand, ConvertFlags};
pub use config::{
    CliAiModel, CliColorProfile, CliCompressionProfile, CliFolderLayout, CliInkWeight,
    CliKindleModel, CliPanelMode, CliPdfMode, CliSeriesFormat, CliSharpen, CliSpreadMode,
    CliUpscale, ConfigArgs, ConfigCommand, ModelsArgs, ModelsCommand,
};
pub use device::{DeviceArgs, DeviceCommand};
pub use online::{
    CalibreArgs, CalibreCommand, MetadataArgs, MetadataCommand, OnlineArgs, OnlineAuthCommand,
    OnlineCommand,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    /// Human-readable text on TTY, structured JSON envelope when piped.
    #[default]
    Auto,
    /// Human-readable text tables & summaries (no JSON envelope).
    Text,
    /// Single structured JSON envelope on stdout (`{"status":"ok",...}`).
    Json,
    /// Newline-delimited JSON objects on stdout (ideal for large lists & jq).
    Ndjson,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum ProgressMode {
    /// Animated progress bar on TTY stderr; structured NDJSON progress events when piped.
    #[default]
    Auto,
    /// Animated progress bar on stderr (falls back to plain text if non-TTY or NO_COLOR).
    Bar,
    /// Line-delimited JSON progress events on stderr (recommended for AI agent harnesses).
    Ndjson,
    /// Plain timestamped progress lines on stderr (no ANSI escapes).
    Text,
    /// Suppress all progress output.
    Off,
}

#[derive(Clone, Debug, Args)]
pub struct GlobalArgs {
    /// Output format on stdout (`auto` = text on TTY, JSON envelope when piped).
    #[arg(long, global = true, value_enum, default_value_t = OutputFormat::Auto, env = "KT_FORMAT")]
    pub format: OutputFormat,

    /// Shorthand for `--format json`.
    #[arg(long, global = true, conflicts_with = "ndjson")]
    pub json: bool,

    /// Shorthand for `--format ndjson`.
    #[arg(long, global = true)]
    pub ndjson: bool,

    /// Progress stream format on stderr (`stdout` is always kept pure data).
    #[arg(long, global = true, value_enum, default_value_t = ProgressMode::Auto, env = "KT_PROGRESS")]
    pub progress: ProgressMode,

    /// Comma-separated JSON field projection for token-efficient agent responses (e.g. `title,author,size`).
    #[arg(long, global = true)]
    pub fields: Option<String>,

    /// Preview mutations without writing files or modifying the Kindle.
    #[arg(long, global = true)]
    pub dry_run: bool,

    /// Confirm destructive actions non-interactively (required in pipes/agents).
    #[arg(short = 'y', long, global = true)]
    pub yes: bool,

    /// Suppress non-essential output and progress reporting.
    #[arg(short = 'q', long, global = true)]
    pub quiet: bool,

    /// Disable ANSI color escapes (also honors `NO_COLOR` and `TERM=dumb`).
    #[arg(long, global = true)]
    pub no_color: bool,

    /// Override Kindle Thing data directory (settings, cache, Z-Library session, backups).
    #[arg(long, global = true, env = "KINDLE_THING_DATA")]
    pub data_dir: Option<PathBuf>,
}

const ROOT_EXAMPLES: &str = "\
EXAMPLES:
  kt book inspect ./Dune.epub --json
  kt book convert ./Vol1.cbz --model colorsoft --profile crisp --progress ndjson
  kt device books --json --fields documents_path,title,series,reading_progress_pct
  kt device send ./Vol1.cbz --folder-layout author-series --dry-run
  kt online search \"Death Note\" --json --limit 10
  kt online download --query \"Dune\" --kind book --pick 1 --convert --send
  kt schema                              # Machine-readable CLI + progress schema for AI agents
  kt guide                               # Built-in quickstart guide for AI agents";

#[derive(Debug, Parser)]
#[command(
    name = "kt",
    version,
    about = "Agent-friendly CLI for Kindle Thing — inspect, convert, download, and manage Kindle books & comics.",
    long_about = "Kindle Thing CLI (`kt`) — headless, GPU/SIMD-accelerated book & comic converter, \
online book/manga searcher & downloader, Calibre bridge, and USB/MTP Kindle device manager.\n\n\
Dual-mode output contract:\n\
  stdout  Primary data only (human text on TTY, structured JSON envelope when piped or --json)\n\
  stderr  Live progress bars or NDJSON progress events, warnings, and diagnostics",
    after_long_help = ROOT_EXAMPLES
)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalArgs,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Inspect, convert, merge, split, and fetch local books, comics, and web articles.
    Book(BookArgs),
    /// Manage connected Kindle devices (books, send, delete, metadata, notes, vocab, backups, fonts).
    Device(DeviceArgs),
    /// Search and download books (Z-Library) and comic/manga series with queued progress.
    Online(OnlineArgs),
    /// Scan, search, and push books from a local Calibre library.
    Calibre(CalibreArgs),
    /// Search online book/manga metadata and high-resolution cover art.
    Metadata(MetadataArgs),
    /// View or update persisted Kindle Thing settings, device profiles, and system health.
    Config(ConfigArgs),
    /// Inspect or download the bundled ONNX Waifu2x 2× neural upscaler model.
    Models(ModelsArgs),
    /// Emit machine-readable JSON schema of commands, flags, exit codes, and NDJSON progress events.
    Schema {
        /// Optional top-level command name to inspect (e.g. `book`, `device`, `online`).
        command: Option<String>,
    },
    /// Print a concise built-in AI Agent quickstart guide & workflow recipes.
    Guide,
    /// Generate shell completions (`bash`, `zsh`, `fish`, `powershell`, `elvish`).
    Completions {
        #[arg(value_enum)]
        shell: Shell,
    },
}

impl Commands {
    pub fn canonical_name(&self) -> &'static str {
        match self {
            Self::Book(a) => match a.command {
                BookCommand::Inspect(_) => "book inspect",
                BookCommand::Convert(_) => "book convert",
                BookCommand::Merge(_) => "book merge",
                BookCommand::Split(_) => "book split",
                BookCommand::FetchUrl(_) => "book fetch-url",
            },
            Self::Device(a) => match a.command {
                DeviceCommand::Status => "device status",
                DeviceCommand::Books(_) => "device books",
                DeviceCommand::Send(_) => "device send",
                DeviceCommand::Delete(_) => "device delete",
                DeviceCommand::Meta(_) => "device meta",
                DeviceCommand::AutoGroup(_) => "device auto-group",
                DeviceCommand::PdocUpgrade(_) => "device pdoc-upgrade",
                DeviceCommand::PruneEmpty => "device prune-empty",
                DeviceCommand::Pull(_) => "device pull",
                DeviceCommand::Clippings(_) => "device clippings",
                DeviceCommand::Vocab(_) => "device vocab",
                DeviceCommand::Backup(_) => "device backup",
                DeviceCommand::Fonts(_) => "device fonts",
                DeviceCommand::Eject => "device eject",
            },
            Self::Online(a) => match &a.command {
                OnlineCommand::Search(_) => "online search",
                OnlineCommand::ComicInfo(_) => "online comic-info",
                OnlineCommand::Download(_) => "online download",
                OnlineCommand::Auth(sub) => match sub {
                    OnlineAuthCommand::Status => "online auth status",
                    OnlineAuthCommand::Login(_) => "online auth login",
                    OnlineAuthCommand::Logout => "online auth logout",
                    OnlineAuthCommand::Probe => "online auth probe",
                },
            },
            Self::Calibre(a) => match a.command {
                CalibreCommand::Scan(_) => "calibre scan",
                CalibreCommand::Send(_) => "calibre send",
            },
            Self::Metadata(a) => match a.command {
                MetadataCommand::Search(_) => "metadata search",
                MetadataCommand::Covers(_) => "metadata covers",
            },
            Self::Config(a) => match a.command {
                ConfigCommand::Path => "config path",
                ConfigCommand::Show => "config show",
                ConfigCommand::Set(_) => "config set",
                ConfigCommand::Profiles => "config profiles",
                ConfigCommand::Doctor => "config doctor",
                ConfigCommand::InstallSkill(_) => "config install-skill",
            },
            Self::Models(a) => match a.command {
                ModelsCommand::Status => "models status",
                ModelsCommand::Ensure => "models ensure",
            },
            Self::Schema { .. } => "schema",
            Self::Guide => "guide",
            Self::Completions { .. } => "completions",
        }
    }
}
