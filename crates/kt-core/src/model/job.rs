//! Source inspection output and conversion job parameters.

use crate::{
    serde_util::{default_gamma_pct, default_true, default_wordwise_difficulty},
    settings::{ComicPanelMode, ComicSharpen, KindleModel, SeriesTitleFormat, SpreadMode},
    typography_config::TypographyConfig,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct InspectedSource {
    pub kind: String,
    pub title: String,
    pub author: String,
    pub series: String,
    pub series_index: String,
    pub isbn: String,
    pub asin: String,
    pub description: String,
    pub publisher: String,
    pub pub_date: String,
    pub language: String,
    pub tags: Vec<String>,
    pub sort_title: String,
    pub author_sort: String,
    pub direction: String,
    pub pages: usize,
    pub source_bytes: u64,
    pub cover: String,
    pub custom_cover: Option<PathBuf>,
    #[serde(default)]
    pub pdf_detected_comic: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ConvertJob {
    pub id: String,
    pub source: PathBuf,
    pub title: String,
    pub author: String,
    #[serde(default)]
    pub series: String,
    #[serde(default)]
    pub series_index: String,
    #[serde(default)]
    pub series_title_format: SeriesTitleFormat,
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
    #[serde(default)]
    pub custom_cover: Option<PathBuf>,
    pub direction: String,
    pub compress: bool,
    #[serde(default)]
    pub spread_mode: SpreadMode,
    #[serde(default)]
    pub crop_margins: bool,
    #[serde(default)]
    pub slice_webtoons: bool,
    #[serde(default)]
    pub rainbow_eraser: bool,
    #[serde(default = "default_true")]
    pub clean_scans: bool,
    #[serde(default)]
    pub one_bit_bw: bool,
    #[serde(default)]
    pub auto_stitch_spreads: bool,
    #[serde(default)]
    pub panel_mode: ComicPanelMode,
    #[serde(default)]
    pub facing_pages: bool,
    #[serde(default)]
    pub webtoon_scroll: bool,
    #[serde(default)]
    pub hdv_tiles: bool,
    #[serde(default)]
    pub thumbnails: bool,
    #[serde(default)]
    pub auto_contrast: bool,
    #[serde(default)]
    pub comic_sharpen: ComicSharpen,
    #[serde(default = "default_gamma_pct")]
    pub comic_gamma_pct: u16,
    #[serde(default)]
    pub kindle_model: KindleModel,
    #[serde(default)]
    pub trim_leading_pages: usize,
    #[serde(default)]
    pub trim_trailing_pages: usize,
    #[serde(default)]
    pub pdf_reflow: bool,
    #[serde(default)]
    pub pdf_comic: bool,
    #[serde(default = "default_true")]
    pub auto_generate_covers: bool,
    #[serde(default = "default_true")]
    pub generate_xray: bool,
    #[serde(default = "default_true")]
    pub generate_wordwise: bool,
    #[serde(default = "default_wordwise_difficulty")]
    pub wordwise_difficulty: u8,
    #[serde(default)]
    pub typography: TypographyConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace_documents_path: Option<String>,
}

impl Default for ConvertJob {
    fn default() -> Self {
        Self {
            id: String::new(),
            source: PathBuf::new(),
            title: String::new(),
            author: String::new(),
            series: String::new(),
            series_index: String::new(),
            series_title_format: SeriesTitleFormat::default(),
            isbn: String::new(),
            asin: String::new(),
            description: String::new(),
            publisher: String::new(),
            pub_date: String::new(),
            language: String::new(),
            tags: Vec::new(),
            sort_title: String::new(),
            author_sort: String::new(),
            custom_cover: None,
            direction: String::new(),
            compress: false,
            spread_mode: SpreadMode::default(),
            crop_margins: false,
            slice_webtoons: false,
            rainbow_eraser: false,
            clean_scans: true,
            one_bit_bw: false,
            auto_stitch_spreads: false,
            panel_mode: ComicPanelMode::default(),
            facing_pages: false,
            webtoon_scroll: false,
            hdv_tiles: false,
            thumbnails: false,
            auto_contrast: false,
            comic_sharpen: ComicSharpen::default(),
            comic_gamma_pct: 0,
            kindle_model: KindleModel::default(),
            trim_leading_pages: 0,
            trim_trailing_pages: 0,
            pdf_reflow: false,
            pdf_comic: false,
            auto_generate_covers: false,
            generate_xray: true,
            generate_wordwise: true,
            wordwise_difficulty: default_wordwise_difficulty(),
            typography: TypographyConfig::default(),
            replace_documents_path: None,
        }
    }
}
