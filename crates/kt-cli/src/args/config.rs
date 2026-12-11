//! Argument definitions for `kt config`, `kt models`, and `clap::ValueEnum` bridges for `kt-core`.

use clap::{Args, Subcommand, ValueEnum};
use kt_core::settings::{
    ColorProfile, ComicAiModel, ComicPanelMode, ComicSharpen, ComicUpscale, DeviceFolderLayout,
    InkWeight, KindleModel, PdfMode, SeriesTitleFormat, SmartCompressionProfile, SpreadMode,
};

const CONFIG_EXAMPLES: &str = "\
EXAMPLES:
  kt config doctor --json
  kt config show --fields kindle_model,smart_compression_profile,calibre_library_path
  kt config set kindle_model=colorsoft smart_compression_profile=crisp --dry-run
  kt config set calibre_library_path=/Users/me/CalibreLibrary";

#[derive(Debug, Args)]
#[command(after_long_help = CONFIG_EXAMPLES)]
pub struct ConfigArgs {
    #[command(subcommand)]
    pub command: ConfigCommand,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Show resolved app data directory, settings path, and cache locations.
    Path,
    /// Print persisted Kindle Thing settings (`settings.json`).
    Show,
    /// Idempotently update one or more settings via `key=value` pairs (supports `--dry-run`).
    Set(ConfigSetArgs),
    /// List saved per-Kindle USB serial device profiles.
    Profiles,
    /// Check GPU, neural upscaler model, connected Kindles, Z-Library auth, and Calibre library.
    Doctor,
    /// Install (or remove) the global `kindle-thing-cli` AI agent skill in `~/.agents/skills/` and `~/.claude/skills/`.
    InstallSkill(ConfigInstallSkillArgs),
}

#[derive(Debug, Args)]
pub struct ConfigSetArgs {
    /// Setting assignments in `key=value` format (e.g. `kindle_model=colorsoft`).
    #[arg(required = true)]
    pub pairs: Vec<String>,
}

#[derive(Debug, Args)]
pub struct ConfigInstallSkillArgs {
    /// Remove the installed skill from `~/.agents/skills/` and `~/.claude/skills/` instead of installing.
    #[arg(long)]
    pub uninstall: bool,

    /// Override the target home directory (useful for isolated sandboxes or CI testing).
    #[arg(long)]
    pub home: Option<std::path::PathBuf>,
}

const MODELS_EXAMPLES: &str = "\
EXAMPLES:
  kt models status --json
  kt models ensure --progress ndjson";

#[derive(Debug, Args)]
#[command(after_long_help = MODELS_EXAMPLES)]
pub struct ModelsArgs {
    #[command(subcommand)]
    pub command: ModelsCommand,
}

#[derive(Debug, Subcommand)]
pub enum ModelsCommand {
    /// Show ONNX Waifu2x 2× neural upscaler cache/bundle path and verification status.
    Status,
    /// Ensure the SHA-256-verified Waifu2x ONNX model is present locally (downloads if missing).
    Ensure,
}

// --- Typed clap ValueEnum wrappers converting cleanly into kt_core::settings enums ---

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliKindleModel {
    Auto,
    Paperwhite11,
    Paperwhite12,
    Colorsoft,
    Scribe,
    Scribe11,
    ScribeColorsoft,
    Basic,
    Oasis,
}

impl From<CliKindleModel> for KindleModel {
    fn from(v: CliKindleModel) -> Self {
        match v {
            CliKindleModel::Auto => Self::Auto,
            CliKindleModel::Paperwhite11 => Self::Paperwhite11,
            CliKindleModel::Paperwhite12 => Self::Paperwhite12,
            CliKindleModel::Colorsoft => Self::Colorsoft,
            CliKindleModel::Scribe => Self::Scribe,
            CliKindleModel::Scribe11 => Self::Scribe11,
            CliKindleModel::ScribeColorsoft => Self::ScribeColorsoft,
            CliKindleModel::Basic => Self::Basic,
            CliKindleModel::Oasis => Self::Oasis,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliCompressionProfile {
    Default,
    Crisp,
    Compact,
}

impl From<CliCompressionProfile> for SmartCompressionProfile {
    fn from(v: CliCompressionProfile) -> Self {
        match v {
            CliCompressionProfile::Default => Self::Default,
            CliCompressionProfile::Crisp => Self::Crisp,
            CliCompressionProfile::Compact => Self::Compact,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliColorProfile {
    Auto,
    Standard,
    Vivid,
    Hyper,
}

impl From<CliColorProfile> for ColorProfile {
    fn from(v: CliColorProfile) -> Self {
        match v {
            CliColorProfile::Auto => Self::Auto,
            CliColorProfile::Standard => Self::Standard,
            CliColorProfile::Vivid => Self::Vivid,
            CliColorProfile::Hyper => Self::Hyper,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliUpscale {
    Auto,
    Off,
    Fast,
    Ai,
}

impl From<CliUpscale> for ComicUpscale {
    fn from(v: CliUpscale) -> Self {
        match v {
            CliUpscale::Auto => Self::Auto,
            CliUpscale::Off => Self::Off,
            CliUpscale::Fast => Self::Fast,
            CliUpscale::Ai => Self::Ai,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliAiModel {
    Hybrid,
    Artcnn,
    Waifu2x,
}

impl From<CliAiModel> for ComicAiModel {
    fn from(v: CliAiModel) -> Self {
        match v {
            CliAiModel::Hybrid => Self::Hybrid,
            CliAiModel::Artcnn => Self::Artcnn,
            CliAiModel::Waifu2x => Self::Waifu2x,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliSpreadMode {
    Keep,
    Split,
    Rotate,
    Both,
}

impl From<CliSpreadMode> for SpreadMode {
    fn from(v: CliSpreadMode) -> Self {
        match v {
            CliSpreadMode::Keep => Self::Keep,
            CliSpreadMode::Split => Self::Split,
            CliSpreadMode::Rotate => Self::Rotate,
            CliSpreadMode::Both => Self::Both,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliPanelMode {
    VirtualPanels,
    GuidedView,
    Off,
}

impl From<CliPanelMode> for ComicPanelMode {
    fn from(v: CliPanelMode) -> Self {
        match v {
            CliPanelMode::VirtualPanels => Self::VirtualPanels,
            CliPanelMode::GuidedView => Self::GuidedView,
            CliPanelMode::Off => Self::Off,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliInkWeight {
    Off,
    Subtle,
    Bold,
}

impl From<CliInkWeight> for InkWeight {
    fn from(v: CliInkWeight) -> Self {
        match v {
            CliInkWeight::Off => Self::Off,
            CliInkWeight::Subtle => Self::Subtle,
            CliInkWeight::Bold => Self::Bold,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliSharpen {
    Off,
    Subtle,
    Medium,
    Crisp,
}

impl From<CliSharpen> for ComicSharpen {
    fn from(v: CliSharpen) -> Self {
        match v {
            CliSharpen::Off => Self::Off,
            CliSharpen::Subtle => Self::Subtle,
            CliSharpen::Medium => Self::Medium,
            CliSharpen::Crisp => Self::Crisp,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliPdfMode {
    PrintReplica,
    Reflow,
    Comic,
}

impl From<CliPdfMode> for PdfMode {
    fn from(v: CliPdfMode) -> Self {
        match v {
            CliPdfMode::PrintReplica => Self::PrintReplica,
            CliPdfMode::Reflow => Self::Reflow,
            CliPdfMode::Comic => Self::Comic,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliFolderLayout {
    Flat,
    Author,
    AuthorSeries,
    Series,
}

impl From<CliFolderLayout> for DeviceFolderLayout {
    fn from(v: CliFolderLayout) -> Self {
        match v {
            CliFolderLayout::Flat => Self::Flat,
            CliFolderLayout::Author => Self::ByAuthor,
            CliFolderLayout::AuthorSeries => Self::ByAuthorSeries,
            CliFolderLayout::Series => Self::BySeries,
        }
    }
}

pub const fn folder_layout_key(layout: DeviceFolderLayout) -> &'static str {
    match layout {
        DeviceFolderLayout::Flat => "flat",
        DeviceFolderLayout::ByAuthor => "by_author",
        DeviceFolderLayout::BySeries => "by_series",
        DeviceFolderLayout::ByAuthorSeries => "by_author_series",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliSeriesFormat {
    SortOnly,
    PrefixSeries,
    SuffixSeries,
    Off,
}

impl From<CliSeriesFormat> for SeriesTitleFormat {
    fn from(v: CliSeriesFormat) -> Self {
        match v {
            CliSeriesFormat::SortOnly => Self::SortOnly,
            CliSeriesFormat::PrefixSeries => Self::PrefixSeries,
            CliSeriesFormat::SuffixSeries => Self::SuffixSeries,
            CliSeriesFormat::Off => Self::Off,
        }
    }
}
