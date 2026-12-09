mod cache;
mod overlay;
mod render;
mod source;
#[cfg(test)]
mod tests;

pub use render::{extract_comic_page_as_cover_jpeg, render_comic_page_preview};

use kt_core::{
    serde_util::default_true,
    settings::{ComicPanelMode, ComicSharpen, KindleModel},
};
use serde::{Deserialize, Serialize};

pub(super) const PDF_PREVIEW_TARGET_MAX_EDGE: u32 = 1400;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ComicPreviewRequest {
    pub page_index: usize,
    pub rtl: bool,
    pub panel_mode: ComicPanelMode,
    pub crop_margins: bool,
    #[serde(default)]
    pub auto_stitch_spreads: bool,
    pub rainbow_eraser: bool,
    #[serde(default = "default_true")]
    pub clean_scans: bool,
    #[serde(default)]
    pub one_bit_bw: bool,
    pub auto_contrast: bool,
    pub comic_sharpen: ComicSharpen,
    pub comic_gamma_pct: u16,
    pub kindle_model: KindleModel,
    pub compress: bool,
    pub apply_filters: bool,
    pub show_panel_boxes: bool,
}

impl Default for ComicPreviewRequest {
    fn default() -> Self {
        Self {
            page_index: 0,
            rtl: false,
            panel_mode: ComicPanelMode::default(),
            crop_margins: false,
            auto_stitch_spreads: false,
            rainbow_eraser: false,
            clean_scans: true,
            one_bit_bw: false,
            auto_contrast: false,
            comic_sharpen: ComicSharpen::Off,
            comic_gamma_pct: 100,
            kindle_model: KindleModel::Auto,
            compress: true,
            apply_filters: true,
            show_panel_boxes: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ComicPreviewOutput {
    pub page_index: usize,
    pub total_pages: usize,
    /// When `auto_stitch_spreads` detected a split spread involving `page_index`, carries the
    /// 0-based index of the paired neighbor page so the UI can display `"Stitched with p. N"`.
    pub stitched_with_page: Option<usize>,
    #[cfg(test)]
    pub panel_count: usize,
    pub preview_jpeg: Vec<u8>,
}
