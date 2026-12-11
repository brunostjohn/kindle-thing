//! Queue book model, status lifecycle, per-book overrides, and job conversion.

mod job;
#[cfg(test)]
mod tests;

pub use crate::fs_util::human_bytes;
pub use job::{ConvertJob, InspectedSource};

use crate::{
    ids::normalize_asin,
    settings::{
        ColorProfile, ComicAiModel, ComicPanelMode, ComicSharpen, ComicUpscale, InkWeight,
        KindleModel, MAX_COMIC_GAMMA_PCT, MAX_WORDWISE_DIFFICULTY, MIN_COMIC_GAMMA_PCT,
        MIN_WORDWISE_DIFFICULTY, PdfMode, Settings, SmartCompressionProfile, SpreadMode,
    },
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Inspecting,
    Queued,
    Converting,
    Ready,
    #[serde(alias = "verifying")]
    Copying,
    Complete,
    Failed,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Inspecting => "Reading files",
            Self::Queued => "Queued",
            Self::Converting => "Converting",
            Self::Ready => "Ready to copy",
            Self::Copying => "Copying",
            Self::Complete => "On Kindle",
            Self::Failed => "Failed",
        }
    }

    pub fn active(self) -> bool {
        matches!(self, Self::Inspecting | Self::Converting | Self::Copying)
    }
}

/// Per-book conversion overrides that inherit global `Settings` when `None`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct BookOverrides {
    #[serde(default)]
    pub spread_mode: Option<SpreadMode>,
    #[serde(default)]
    pub crop_margins: Option<bool>,
    #[serde(default)]
    pub slice_webtoons: Option<bool>,
    #[serde(default)]
    pub rainbow_eraser: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean_scans: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub one_bit_bw: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub four_bit_png: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smart_bw_compression: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smart_compression_profile: Option<SmartCompressionProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ink_weight: Option<InkWeight>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comic_upscale: Option<ComicUpscale>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comic_ai_model: Option<ComicAiModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_profile: Option<ColorProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_contrast: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_deskew: Option<bool>,
    #[serde(default)]
    pub facing_pages: Option<bool>,
    #[serde(default)]
    pub webtoon_scroll: Option<bool>,
    #[serde(default)]
    pub hdv_tiles: Option<bool>,
    #[serde(default)]
    pub thumbnails: Option<bool>,
    #[serde(default)]
    pub auto_contrast: Option<bool>,
    #[serde(default)]
    pub comic_sharpen: Option<ComicSharpen>,
    #[serde(default)]
    pub comic_gamma_pct: Option<u16>,
    #[serde(default)]
    pub kindle_model: Option<KindleModel>,
    #[serde(default)]
    pub pdf_reflow: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_mode: Option<PdfMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_stitch_spreads: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generate_xray: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generate_wordwise: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wordwise_difficulty: Option<u8>,
}

impl BookOverrides {
    pub fn is_empty(&self) -> bool {
        self.spread_mode.is_none()
            && self.crop_margins.is_none()
            && self.slice_webtoons.is_none()
            && self.rainbow_eraser.is_none()
            && self.clean_scans.is_none()
            && self.one_bit_bw.is_none()
            && self.four_bit_png.is_none()
            && self.smart_bw_compression.is_none()
            && self.smart_compression_profile.is_none()
            && self.ink_weight.is_none()
            && self.comic_upscale.is_none()
            && self.comic_ai_model.is_none()
            && self.color_profile.is_none()
            && self.local_contrast.is_none()
            && self.auto_deskew.is_none()
            && self.facing_pages.is_none()
            && self.webtoon_scroll.is_none()
            && self.hdv_tiles.is_none()
            && self.thumbnails.is_none()
            && self.auto_contrast.is_none()
            && self.comic_sharpen.is_none()
            && self.comic_gamma_pct.is_none()
            && self.kindle_model.is_none()
            && self.pdf_reflow.is_none()
            && self.pdf_mode.is_none()
            && self.auto_stitch_spreads.is_none()
            && self.generate_xray.is_none()
            && self.generate_wordwise.is_none()
            && self.wordwise_difficulty.is_none()
    }

    pub fn count(&self) -> usize {
        usize::from(self.spread_mode.is_some())
            + usize::from(self.crop_margins.is_some())
            + usize::from(self.slice_webtoons.is_some())
            + usize::from(self.rainbow_eraser.is_some())
            + usize::from(self.clean_scans.is_some())
            + usize::from(self.one_bit_bw.is_some())
            + usize::from(self.four_bit_png.is_some())
            + usize::from(self.smart_bw_compression.is_some())
            + usize::from(self.smart_compression_profile.is_some())
            + usize::from(self.ink_weight.is_some())
            + usize::from(self.comic_upscale.is_some())
            + usize::from(self.comic_ai_model.is_some())
            + usize::from(self.color_profile.is_some())
            + usize::from(self.local_contrast.is_some())
            + usize::from(self.auto_deskew.is_some())
            + usize::from(self.facing_pages.is_some())
            + usize::from(self.webtoon_scroll.is_some())
            + usize::from(self.hdv_tiles.is_some())
            + usize::from(self.thumbnails.is_some())
            + usize::from(self.auto_contrast.is_some())
            + usize::from(self.comic_sharpen.is_some())
            + usize::from(self.comic_gamma_pct.is_some())
            + usize::from(self.kindle_model.is_some())
            + usize::from(self.pdf_mode.is_some() || self.pdf_reflow.is_some())
            + usize::from(self.auto_stitch_spreads.is_some())
            + usize::from(self.generate_xray.is_some())
            + usize::from(self.generate_wordwise.is_some())
            + usize::from(self.wordwise_difficulty.is_some())
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Book {
    pub id: String,
    pub source: PathBuf,
    pub kind: String,
    pub title: String,
    pub author: String,
    #[serde(default)]
    pub series: String,
    #[serde(default)]
    pub series_index: String,
    #[serde(default)]
    pub isbn: String,
    #[serde(default)]
    pub asin: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub publisher: String,
    #[serde(default)]
    pub pub_date: String,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub sort_title: String,
    #[serde(default)]
    pub author_sort: String,
    pub direction: String,
    pub compress: bool,
    #[serde(default)]
    pub panel_mode: Option<ComicPanelMode>,
    #[serde(default)]
    pub typography_preset_id: Option<String>,
    #[serde(default)]
    pub overrides: BookOverrides,
    #[serde(default)]
    pub trim_leading_pages: usize,
    #[serde(default)]
    pub trim_trailing_pages: usize,
    #[serde(default)]
    pub pdf_detected_comic: bool,
    pub pages: usize,
    pub source_bytes: u64,
    pub output_bytes: u64,
    pub output: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_volume_count: Option<usize>,
    pub cover: Option<PathBuf>,
    #[serde(default)]
    pub custom_cover: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_origin_path: Option<String>,
    pub status: Status,
    pub progress: f32,
    pub message: String,
    #[serde(skip)]
    pub lookup_pending: bool,
    #[serde(skip)]
    pub author_edited: bool,
    #[serde(skip)]
    pub series_edited: bool,
    #[serde(skip)]
    pub isbn_edited: bool,
    #[serde(skip)]
    pub asin_edited: bool,
    #[serde(skip)]
    pub isbn_pending_lookup: bool,
    #[serde(skip)]
    pub manual_lookup: bool,
    #[serde(skip)]
    pub cached_source_ext: Option<String>,
}

impl Book {
    pub fn new(source: PathBuf) -> Self {
        let title = source
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .trim_end_matches(".fb2")
            .to_owned();
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            source,
            title,
            kind: String::new(),
            author: String::new(),
            series: String::new(),
            series_index: String::new(),
            isbn: String::new(),
            asin: String::new(),
            description: String::new(),
            publisher: String::new(),
            pub_date: String::new(),
            language: String::new(),
            tags: Vec::new(),
            sort_title: String::new(),
            author_sort: String::new(),
            direction: "rtl".into(),
            compress: true,
            panel_mode: None,
            typography_preset_id: None,
            overrides: BookOverrides::default(),
            trim_leading_pages: 0,
            trim_trailing_pages: 0,
            pdf_detected_comic: false,
            pages: 0,
            source_bytes: 0,
            output_bytes: 0,
            output: None,
            split_volume_count: None,
            cover: None,
            custom_cover: None,
            device_origin_path: None,
            status: Status::Inspecting,
            progress: 0.0,
            message: "Reading book details".into(),
            lookup_pending: false,
            author_edited: false,
            series_edited: false,
            isbn_edited: false,
            asin_edited: false,
            isbn_pending_lookup: false,
            manual_lookup: false,
            cached_source_ext: None,
        }
    }

    pub fn is_ebok(&self) -> bool {
        normalize_asin(&self.asin).is_some()
    }

    pub fn editable(&self) -> bool {
        !self.status.active() && self.status != Status::Complete && !self.kind.is_empty()
    }

    pub fn invalidate_output_on_edit(&mut self) {
        if self.output.is_some() || matches!(self.status, Status::Ready | Status::Failed) {
            self.output = None;
            self.output_bytes = 0;
            self.split_volume_count = None;
            self.progress = 0.0;
            self.status = Status::Queued;
            self.message = "Settings updated · ready to convert".into();
        }
    }

    pub fn effective_pdf_mode(&self, settings: &Settings) -> PdfMode {
        if let Some(mode) = self.overrides.pdf_mode {
            return mode;
        }
        if let Some(reflow) = self.overrides.pdf_reflow {
            return if reflow {
                PdfMode::Reflow
            } else {
                PdfMode::PrintReplica
            };
        }
        if self.pdf_detected_comic && settings.auto_detect_pdf_comics {
            return PdfMode::Comic;
        }
        if settings.pdf_reflow {
            PdfMode::Reflow
        } else {
            PdfMode::PrintReplica
        }
    }

    pub fn to_convert_job_for_model(
        &self,
        settings: &Settings,
        detected_model: Option<KindleModel>,
    ) -> ConvertJob {
        let effective_model = self
            .overrides
            .kindle_model
            .unwrap_or(settings.kindle_model)
            .resolve(detected_model);
        let pdf_mode = self.effective_pdf_mode(settings);
        ConvertJob {
            id: self.id.clone(),
            source: self.source.clone(),
            title: self.title.clone(),
            author: self.author.clone(),
            series: self.series.clone(),
            series_index: self.series_index.clone(),
            series_title_format: settings.series_title_format,
            isbn: self.isbn.clone(),
            asin: self.asin.clone(),
            description: self.description.clone(),
            publisher: self.publisher.clone(),
            pub_date: self.pub_date.clone(),
            language: self.language.clone(),
            tags: self.tags.clone(),
            sort_title: self.sort_title.clone(),
            author_sort: self.author_sort.clone(),
            custom_cover: self.custom_cover.clone(),
            direction: self.direction.clone(),
            compress: self.compress,
            spread_mode: self.overrides.spread_mode.unwrap_or(settings.spread_mode),
            crop_margins: self.overrides.crop_margins.unwrap_or(settings.crop_margins),
            slice_webtoons: self
                .overrides
                .slice_webtoons
                .unwrap_or(settings.slice_webtoons),
            rainbow_eraser: self
                .overrides
                .rainbow_eraser
                .unwrap_or_else(|| settings.rainbow_eraser && effective_model.is_color()),
            clean_scans: self.overrides.clean_scans.unwrap_or(settings.clean_scans),
            one_bit_bw: self.overrides.one_bit_bw.unwrap_or(settings.one_bit_bw),
            four_bit_png: self.overrides.four_bit_png.unwrap_or(settings.four_bit_png),
            smart_bw_compression: self
                .overrides
                .smart_bw_compression
                .unwrap_or(settings.smart_bw_compression),
            smart_compression_profile: self
                .overrides
                .smart_compression_profile
                .unwrap_or(settings.smart_compression_profile),
            ink_weight: self.overrides.ink_weight.unwrap_or(settings.ink_weight),
            comic_upscale: self
                .overrides
                .comic_upscale
                .unwrap_or(settings.comic_upscale),
            comic_ai_model: self
                .overrides
                .comic_ai_model
                .unwrap_or(settings.comic_ai_model),
            color_profile: self
                .overrides
                .color_profile
                .unwrap_or(settings.color_profile)
                .resolve(effective_model),
            local_contrast: self
                .overrides
                .local_contrast
                .unwrap_or(settings.local_contrast),
            auto_deskew: self.overrides.auto_deskew.unwrap_or(settings.auto_deskew),
            auto_stitch_spreads: self
                .overrides
                .auto_stitch_spreads
                .unwrap_or(settings.auto_stitch_spreads),
            panel_mode: self.panel_mode.unwrap_or(settings.panel_mode),
            facing_pages: self.overrides.facing_pages.unwrap_or(settings.facing_pages),
            webtoon_scroll: self
                .overrides
                .webtoon_scroll
                .unwrap_or(settings.webtoon_scroll),
            hdv_tiles: self.overrides.hdv_tiles.unwrap_or(settings.hdv_tiles),
            thumbnails: self.overrides.thumbnails.unwrap_or(settings.thumbnails),
            auto_contrast: self
                .overrides
                .auto_contrast
                .unwrap_or(settings.auto_contrast),
            comic_sharpen: self
                .overrides
                .comic_sharpen
                .unwrap_or(settings.comic_sharpen),
            comic_gamma_pct: self
                .overrides
                .comic_gamma_pct
                .unwrap_or(settings.comic_gamma_pct)
                .clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT),
            kindle_model: effective_model,
            trim_leading_pages: self.trim_leading_pages,
            trim_trailing_pages: self.trim_trailing_pages,
            pdf_reflow: pdf_mode == PdfMode::Reflow,
            pdf_comic: pdf_mode == PdfMode::Comic,
            auto_generate_covers: settings.auto_generate_covers,
            generate_xray: self
                .overrides
                .generate_xray
                .unwrap_or(settings.generate_xray),
            generate_wordwise: self
                .overrides
                .generate_wordwise
                .unwrap_or(settings.generate_wordwise),
            wordwise_difficulty: self
                .overrides
                .wordwise_difficulty
                .unwrap_or(settings.wordwise_difficulty)
                .clamp(MIN_WORDWISE_DIFFICULTY, MAX_WORDWISE_DIFFICULTY),
            typography: settings.typography_for_preset(self.typography_preset_id.as_deref()),
            replace_documents_path: self.device_origin_path.clone(),
            max_kfx_bytes: None,
        }
    }
}

pub fn restore_books(path: &std::path::Path) -> anyhow::Result<Vec<Book>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut books: Vec<Book> = serde_json::from_slice(&std::fs::read(path)?)?;
    for book in &mut books {
        if book.status.active() {
            book.status = Status::Failed;
            book.message = "Interrupted. Retry when you're ready.".into();
            book.progress = 0.0;
        }
    }
    Ok(books)
}
