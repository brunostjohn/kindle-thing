use crate::archives::CbtArchiveIndex;
use anyhow::{Result, bail};
use image::RgbImage;
use kt_core::settings::{
    ColorProfile, ComicAiModel, ComicSharpen, ComicUpscale, InkWeight, KindleModel,
    SmartCompressionProfile, SpreadMode,
};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering as AtomicOrdering},
};

pub const MAX_INFLIGHT_DECODE_BYTES: usize = 512 * 1024 * 1024;
pub const DEFAULT_SPOOL_THRESHOLD: u64 = 64 * 1024 * 1024;
pub const CANCELLED_ERROR_MARKER: &str = "Conversion cancelled.";

#[inline]
pub fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(AtomicOrdering::Relaxed))
}

#[inline]
pub fn check_cancelled(cancel: Option<&AtomicBool>) -> Result<()> {
    if is_cancelled(cancel) {
        bail!("{CANCELLED_ERROR_MARKER}");
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OriginalRecord {
    pub path: String,
    pub bytes: u64,
    #[serde(default)]
    pub mtime_nanos: u128,
}

#[derive(Clone, Debug)]
pub struct PreparedPage {
    pub blob: super::spool::MediaBlob,
    pub width: u32,
    pub height: u32,
    pub source_bytes: u64,
    pub bytes: u64,
    pub color: bool,
    pub format: String,
    pub psnr: f64,
    pub chapter: Option<String>,
    /// Original 0-based page index in the untrimmed comic source (for `ComicInfo.xml` mapping).
    pub source_page_index: usize,
    /// `true` when this page was produced by splitting a spread or slicing a webtoon strip.
    pub was_split: bool,
    /// `true` when this page was produced by slicing a tall vertical webtoon strip (`h/w >= 2.0`).
    pub was_webtoon_sliced: bool,
    /// `true` when the encoded/passthrough JPEG scan contains restart markers (`DRI`/`RST0..7`).
    pub has_rst_marker: bool,
}

/// Stage 2 derived assets to precompute directly inside Stage 1 while each page is already
/// decoded in memory (eliminating a full re-read + re-decode pass across the comic).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DerivedAssetRequest {
    pub thumbnails: bool,
    pub guided_view: bool,
    pub rtl: bool,
    pub hdv_tiles: bool,
    pub hdv_threshold: u32,
    pub hdv_tile_size: u32,
    pub hdv_tile_padding: u32,
}

impl DerivedAssetRequest {
    #[inline]
    pub fn effective_tile_size(self) -> u32 {
        if self.hdv_tile_size == 0 {
            512
        } else {
            self.hdv_tile_size.max(256)
        }
    }

    #[inline]
    pub fn needs_hdv_for(self, _index: usize, _sub_idx: usize, w: u32, h: u32) -> bool {
        let tile_edge = self.effective_tile_size();
        self.hdv_tiles
            && w.max(h) > self.hdv_threshold
            && (w.div_ceil(tile_edge) > 1 || h.div_ceil(tile_edge) > 1)
    }
}

#[derive(Clone, Debug)]
pub struct ImageOptions {
    pub compress: bool,
    pub direction: String,
    pub spread_mode: SpreadMode,
    pub auto_stitch_spreads: bool,
    pub chapter_starts: Vec<usize>,
    pub crop_margins: bool,
    pub slice_webtoons: bool,
    pub rainbow_eraser: bool,
    pub clean_scans: bool,
    pub one_bit_bw: bool,
    pub four_bit_png: bool,
    pub smart_bw_compression: bool,
    pub smart_compression_profile: SmartCompressionProfile,
    pub ink_weight: InkWeight,
    pub comic_upscale: ComicUpscale,
    pub comic_ai_model: ComicAiModel,
    pub color_profile: ColorProfile,
    pub local_contrast: bool,
    pub auto_deskew: bool,
    pub comic_sharpen: ComicSharpen,
    pub comic_gamma_pct: u16,
    pub kindle_model: KindleModel,
    pub trim_leading_pages: usize,
    pub trim_trailing_pages: usize,
    pub derived: DerivedAssetRequest,
}

impl Default for ImageOptions {
    fn default() -> Self {
        Self {
            compress: false,
            direction: "rtl".into(),
            spread_mode: SpreadMode::Keep,
            auto_stitch_spreads: false,
            chapter_starts: Vec::new(),
            crop_margins: false,
            slice_webtoons: false,
            rainbow_eraser: false,
            clean_scans: true,
            one_bit_bw: false,
            four_bit_png: false,
            smart_bw_compression: false,
            smart_compression_profile: SmartCompressionProfile::Default,
            ink_weight: InkWeight::Off,
            comic_upscale: ComicUpscale::Off,
            comic_ai_model: ComicAiModel::default(),
            color_profile: ColorProfile::Standard,
            local_contrast: false,
            auto_deskew: false,
            comic_sharpen: ComicSharpen::Off,
            comic_gamma_pct: 100,
            kindle_model: KindleModel::Auto,
            trim_leading_pages: 0,
            trim_trailing_pages: 0,
            derived: DerivedAssetRequest::default(),
        }
    }
}

impl ImageOptions {
    pub fn simple(compress: bool) -> Self {
        Self {
            compress,
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PrepareStats {
    pub done: usize,
    pub total: usize,
    pub source_bytes: u64,
    pub output_bytes: u64,
}

pub enum RenderedPageSource {
    RawJpeg(Vec<u8>),
    Rgb(RgbImage),
}

pub trait CustomPageSession {
    fn extract_page(&mut self, index: usize, target_max_dim: u32) -> Result<RenderedPageSource>;
}

pub trait CustomPageSource: Sync {
    fn page_count(&self) -> usize;
    fn prewarm_all_pages(&self) {}
    fn page_label(&self, index: usize) -> String {
        format!("Page {}", index + 1)
    }
    fn chapter_for_page(&self, _index: usize) -> Option<String> {
        None
    }
    fn create_worker_session(&self) -> Box<dyn CustomPageSession + '_>;
}

pub enum ComicPageInputs<'a> {
    Folder {
        root: &'a Path,
        paths: &'a [PathBuf],
    },
    Cbz {
        archive_path: &'a Path,
        entries: &'a [String],
    },
    Cbt {
        archive_path: &'a Path,
        entries: &'a [String],
    },
    CbtIndexed {
        archive_path: &'a Path,
        index: &'a CbtArchiveIndex,
        entries: &'a [String],
    },
    Custom {
        source: &'a dyn CustomPageSource,
        target_max_dim: u32,
    },
}

#[derive(Clone, Debug)]
pub(super) struct PassthroughSourceRef {
    pub(super) path: PathBuf,
    pub(super) offset: u64,
    pub(super) len: u64,
}

/// Build a mapping from untrimmed 0-based source page index (`0..source_page_count`) to the
/// corresponding output page index in `pages` (accounting for trimmed, split, or stitched pages).
pub fn build_source_to_output_page_map(
    pages: &[PreparedPage],
    source_page_count: usize,
) -> Vec<usize> {
    if pages.is_empty() || source_page_count == 0 {
        return Vec::new();
    }
    let mut map = vec![0usize; source_page_count];
    let mut last_out = 0usize;
    let mut page_cursor = 0usize;
    for (src_idx, slot) in map.iter_mut().enumerate() {
        while page_cursor < pages.len() && pages[page_cursor].source_page_index <= src_idx {
            last_out = page_cursor;
            if pages[page_cursor].source_page_index == src_idx {
                break;
            }
            page_cursor += 1;
        }
        *slot = last_out;
    }
    map
}

/// Remap a single untrimmed 0-based `source_page_index` into its corresponding output page index
/// in `pages` (if a page was stitched into its predecessor, maps cleanly to that stitched spread).
pub fn remap_source_page_index(pages: &[PreparedPage], source_page_index: usize) -> Option<usize> {
    if pages.is_empty() {
        return None;
    }
    if let Some(exact) = pages
        .iter()
        .position(|p| p.source_page_index == source_page_index)
    {
        return Some(exact);
    }
    pages
        .iter()
        .rposition(|p| p.source_page_index < source_page_index)
}

/// Compute aspect-preserving target dimensions fitting `(w, h)` inside `(max_w, max_h)`.
pub fn fit_dimensions(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if w == 0 || h == 0 || max_w == 0 || max_h == 0 {
        return (w.min(max_w), h.min(max_h));
    }
    let sx = f64::from(max_w) / f64::from(w);
    let sy = f64::from(max_h) / f64::from(h);
    let scale = sx.min(sy);
    let tw = ((f64::from(w) * scale).round() as u32).clamp(1, max_w);
    let th = ((f64::from(h) * scale).round() as u32).clamp(1, max_h);
    (tw, th)
}

/// Compute target downscale dimensions for `model` while preserving double-page landscape spreads
/// at 2× screen width and tall unsliced webtoon strips at screen width.
pub fn target_dimensions_for_model(w: u32, h: u32, model: KindleModel) -> Option<(u32, u32)> {
    if w == 0 || h == 0 {
        return None;
    }
    let (max_w, max_h) = model.dimensions();
    let is_spread = (w as f32) / (h as f32) >= 1.25;
    let is_tall_strip = (h as f32) / (w as f32) >= 2.5;
    let (box_w, box_h) = if is_spread {
        (max_w.saturating_mul(2), max_h)
    } else if is_tall_strip {
        (max_w, u32::from(u16::MAX))
    } else {
        (max_w, max_h)
    };
    if w <= box_w && h <= box_h {
        return None;
    }
    let sx = box_w as f64 / w as f64;
    let sy = box_h as f64 / h as f64;
    let scale = sx.min(sy);
    let nw = ((w as f64 * scale).round() as u32).clamp(1, box_w);
    let nh = ((h as f64 * scale).round() as u32).clamp(1, box_h);
    if (nw, nh) == (w, h) {
        None
    } else {
        Some((nw, nh))
    }
}

/// Compute aspect-preserving upscale target dimensions (capped at 2× native pixels) when a page
/// is genuinely low-resolution relative to `model` (skipping ultra-tall unsliced webtoon strips).
pub fn target_upscale_dimensions_for_model(
    w: u32,
    h: u32,
    model: KindleModel,
) -> Option<(u32, u32)> {
    if w < 64 || h < 64 || (h as f32) / (w as f32) >= 2.5 {
        return None;
    }
    let (max_w, max_h) = model.dimensions();
    let is_spread = (w as f32) / (h as f32) >= 1.25;
    let (box_w, box_h) = if is_spread {
        (max_w.saturating_mul(2), max_h)
    } else {
        (max_w, max_h)
    };
    let (fit_w, fit_h) = fit_dimensions(w, h, box_w, box_h);
    let cap_w = fit_w.min(w.saturating_mul(2));
    let cap_h = fit_h.min(h.saturating_mul(2));
    let (uw, uh) = fit_dimensions(w, h, cap_w, cap_h);
    if crate::filters::needs_comic_upscale(w, h, uw, uh) {
        Some((uw, uh))
    } else {
        None
    }
}
