//! Argument definitions for `kt book` subcommands and shared conversion flags.

use super::{
    CliAiModel, CliColorProfile, CliCompressionProfile, CliFolderLayout, CliInkWeight,
    CliKindleModel, CliPanelMode, CliPdfMode, CliSeriesFormat, CliSharpen, CliSpreadMode,
    CliUpscale,
};
use clap::{Args, Subcommand, ValueEnum};
use std::path::PathBuf;

const BOOK_EXAMPLES: &str = "\
EXAMPLES:
  kt book inspect ./Dune.epub ./MangaVol1.cbz --json
  kt book convert ./MangaVol1.cbz --model colorsoft --profile crisp --export-to ./out
  kt book convert ./Dune.epub --title \"Dune\" --series \"Dune\" --series-index 1 --send
  kt book merge ./ch01.cbz ./ch02.cbz --output ./Vol1.cbz --title \"Vol. 1\" --direction rtl
  kt book split ./HugeOmnibus.cbz --output-dir ./parts --max-mb 1800
  kt book fetch-url https://example.com/essay --output-dir ./articles --convert";

#[derive(Debug, Args)]
#[command(after_long_help = BOOK_EXAMPLES)]
pub struct BookArgs {
    #[command(subcommand)]
    pub command: BookCommand,
}

#[derive(Debug, Subcommand)]
pub enum BookCommand {
    /// Inspect local books, comics, archives, folders, or Calibre book directories.
    Inspect(BookInspectArgs),
    /// Convert one or more books/comics to Kindle KFX with GPU/SIMD processing & live progress.
    Convert(Box<BookConvertArgs>),
    /// Merge comic chapters into one CBZ volume or rich documents into an EPUB 3 anthology.
    Merge(BookMergeArgs),
    /// Split a large comic archive/folder/PDF into multiple CBZ volumes by size, pages, or parts.
    Split(BookSplitArgs),
    /// Fetch a public web article (Readability extraction) into an EPUB, optionally converting/sending.
    FetchUrl(Box<BookFetchUrlArgs>),
}

#[derive(Debug, Args)]
pub struct BookInspectArgs {
    /// Paths to inspect (files, image folders, or Calibre book folders).
    pub paths: Vec<PathBuf>,

    /// Read additional file paths (one per line) from stdin.
    #[arg(long)]
    pub stdin: bool,
}

/// Reusable conversion tuning & metadata override flags shared by `book convert`, `device send`,
/// `calibre send`, `online download --convert`, and `book fetch-url --convert`.
#[derive(Clone, Debug, Default, Args)]
pub struct ConvertFlags {
    /// Target Kindle screen profile (default: persisted setting / auto-detect connected Kindle).
    #[arg(long, value_enum)]
    pub model: Option<CliKindleModel>,

    /// Smart compression quality/size profile (`default`, `crisp`, `compact`).
    #[arg(long, value_enum)]
    pub profile: Option<CliCompressionProfile>,

    /// Kaleido 3 color enhancement profile (`auto`, `standard`, `vivid`, `hyper`).
    #[arg(long, value_enum)]
    pub color_profile: Option<CliColorProfile>,

    /// Low-res comic upscaling mode (`auto`, `off`, `fast` GPU, `ai` ONNX).
    #[arg(long, value_enum)]
    pub upscale: Option<CliUpscale>,

    /// AI 2× upscaler model (`hybrid` default: ArtCNN B&W + Waifu2x color, `artcnn` fast, `waifu2x` quality).
    #[arg(long, value_enum)]
    pub ai_model: Option<CliAiModel>,

    /// Double-page comic spread handling (`keep`, `split`, `rotate`, `both`).
    #[arg(long, value_enum)]
    pub spread: Option<CliSpreadMode>,

    /// Comic panel navigation mode (`virtual-panels`, `guided-view`, `off`).
    #[arg(long, value_enum)]
    pub panel_mode: Option<CliPanelMode>,

    /// Comic ink & lettering weight boost (`off`, `subtle`, `bold`).
    #[arg(long, value_enum)]
    pub ink_weight: Option<CliInkWeight>,

    /// Post-resize unsharp mask preset (`off`, `subtle`, `medium`, `crisp`).
    #[arg(long, value_enum)]
    pub sharpen: Option<CliSharpen>,

    /// Reading direction override (`ltr` or `rtl` for manga).
    #[arg(long)]
    pub direction: Option<String>,

    /// Comic gamma percentage (60..=180; 100 = neutral).
    #[arg(long)]
    pub gamma: Option<u16>,

    /// PDF conversion mode (`print-replica`, `reflow`, `comic`).
    #[arg(long, value_enum)]
    pub pdf_mode: Option<CliPdfMode>,

    /// Series title formatting mode (`sort-only`, `prefix-series`, `suffix-series`, `off`).
    #[arg(long, value_enum)]
    pub series_format: Option<CliSeriesFormat>,

    /// Override book title (applies when converting a single book).
    #[arg(long)]
    pub title: Option<String>,

    /// Override author name.
    #[arg(long)]
    pub author: Option<String>,

    /// Override series name.
    #[arg(long)]
    pub series: Option<String>,

    /// Override series index (e.g. `1`, `2.5`).
    #[arg(long)]
    pub series_index: Option<String>,

    /// Override ASIN / PDOC identifier.
    #[arg(long)]
    pub asin: Option<String>,

    /// Override ISBN.
    #[arg(long)]
    pub isbn: Option<String>,

    /// Override language code (e.g. `en`, `ja`).
    #[arg(long)]
    pub language: Option<String>,

    /// Override publisher name.
    #[arg(long)]
    pub publisher: Option<String>,

    /// Override book description / synopsis.
    #[arg(long)]
    pub description: Option<String>,

    /// Override publication date (e.g. `2021-05-04`).
    #[arg(long)]
    pub pub_date: Option<String>,

    /// Comma-separated metadata tags.
    #[arg(long)]
    pub tags: Option<String>,

    /// Custom cover image path (`.jpg`, `.png`, `.webp`).
    #[arg(long)]
    pub cover: Option<PathBuf>,

    /// Trim N leading pages from a comic source.
    #[arg(long)]
    pub trim_start: Option<usize>,

    /// Trim N trailing pages from a comic source.
    #[arg(long)]
    pub trim_end: Option<usize>,

    /// Disable comic margin cropping.
    #[arg(long)]
    pub no_crop: bool,

    /// Disable scan cleanup (paper whitening / spine flattening / bleed removal).
    #[arg(long)]
    pub no_clean: bool,

    /// Disable automatic page deskewing.
    #[arg(long)]
    pub no_deskew: bool,

    /// Disable HDV high-resolution zoom tiles.
    #[arg(long)]
    pub no_hdv: bool,

    /// Disable offline X-Ray sidecar generation for reflowable books.
    #[arg(long)]
    pub no_xray: bool,

    /// Disable offline Word Wise sidecar generation for reflowable books.
    #[arg(long)]
    pub no_wordwise: bool,

    /// Force 1-bit monochrome PNG encoding for pure B&W comics.
    #[arg(long)]
    pub one_bit: bool,

    /// Force 4-bit 16-level E-Ink PNG encoding for B&W comics.
    #[arg(long)]
    pub four_bit: bool,

    /// Disable smart B&W tiered compression (always use standard JPEG).
    #[arg(long)]
    pub no_smart_bw: bool,

    /// Force re-conversion ignoring cached output manifest.
    #[arg(long)]
    pub force: bool,

    /// Raw JSON (or `@path/to/params.json`) overriding `BookOverrides` / metadata fields directly.
    #[arg(long)]
    pub params_json: Option<String>,
}

#[derive(Debug, Args)]
pub struct BookConvertArgs {
    /// Files, comic folders, or Calibre book folders to convert.
    pub paths: Vec<PathBuf>,

    /// Read additional input paths (one per line) from stdin.
    #[arg(long)]
    pub stdin: bool,

    /// Cache/staging work directory (default: `<data_dir>/cli-work`).
    #[arg(long)]
    pub work_dir: Option<PathBuf>,

    /// Export clean `.kfx` + `.sdr/` + lockscreen `thumbnail_*.jpg` bundle into this directory.
    #[arg(long)]
    pub export_to: Option<PathBuf>,

    /// Immediately send converted book(s) and sidecars to the connected Kindle.
    #[arg(long)]
    pub send: bool,

    /// Kindle folder layout when `--send` is enabled (`flat`, `author`, `author-series`, `series`).
    #[arg(long, value_enum)]
    pub folder_layout: Option<CliFolderLayout>,

    #[command(flatten)]
    pub opts: ConvertFlags,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum MergeMode {
    /// Auto-detect from inputs (comic archives/folders -> CBZ; rich docs -> EPUB 3).
    Auto,
    /// Merge comic folders/archives/PDFs into a single chaptered CBZ volume.
    Comic,
    /// Merge rich documents (`.md`, `.txt`, `.html`, `.docx`, `.fb2`, etc.) into an EPUB 3 anthology.
    Epub,
}

#[derive(Debug, Args)]
pub struct BookMergeArgs {
    /// Input chapters/documents in reading order.
    #[arg(required = true)]
    pub inputs: Vec<PathBuf>,

    /// Destination `.cbz` or `.epub` path.
    #[arg(short = 'o', long)]
    pub output: PathBuf,

    /// Merge mode (`auto`, `comic`, `epub`).
    #[arg(long, value_enum, default_value_t = MergeMode::Auto)]
    pub mode: MergeMode,

    /// Merged volume/anthology title.
    #[arg(long)]
    pub title: String,

    /// Author / creator name.
    #[arg(long, default_value = "")]
    pub author: String,

    /// Optional series name (comic CBZ metadata).
    #[arg(long)]
    pub series: Option<String>,

    /// Optional volume number label (comic CBZ metadata).
    #[arg(long)]
    pub volume: Option<String>,

    /// Comic reading direction (`ltr` or `rtl`).
    #[arg(long, default_value = "ltr")]
    pub direction: String,
}

#[derive(Debug, Args)]
pub struct BookSplitArgs {
    /// Source comic folder, archive (`.cbz`/`.cbr`/`.cb7`/`.cbt`), or PDF.
    pub source: PathBuf,

    /// Output directory where split `.cbz` parts will be written.
    #[arg(short = 'o', long)]
    pub output_dir: PathBuf,

    /// Base filename prefix for output parts (default: source stem).
    #[arg(long)]
    pub base_name: Option<String>,

    /// Target maximum megabytes per split volume (e.g. `1800` for Kindle-safe < 2 GB).
    #[arg(long, group = "split_strategy")]
    pub max_mb: Option<u64>,

    /// Maximum pages per split volume.
    #[arg(long, group = "split_strategy")]
    pub max_pages: Option<usize>,

    /// Split into N roughly equal parts.
    #[arg(long, group = "split_strategy")]
    pub parts: Option<usize>,

    /// Trim N leading pages before splitting.
    #[arg(long, default_value_t = 0)]
    pub trim_start: usize,

    /// Trim N trailing pages before splitting.
    #[arg(long, default_value_t = 0)]
    pub trim_end: usize,
}

#[derive(Debug, Args)]
pub struct BookFetchUrlArgs {
    /// Public `http://` or `https://` web article URL.
    pub url: String,

    /// Directory to write the extracted `.epub` file (default: `<data_dir>/staged`).
    #[arg(short = 'o', long)]
    pub output_dir: Option<PathBuf>,

    /// Also convert the fetched article to KFX right away.
    #[arg(long)]
    pub convert: bool,

    /// Also send the converted KFX to the connected Kindle (implies `--convert`).
    #[arg(long)]
    pub send: bool,

    #[command(flatten)]
    pub opts: ConvertFlags,
}
