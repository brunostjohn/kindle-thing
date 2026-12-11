//! Setting enums, Kindle screen profiles, folder layouts, and typography presets.

use crate::{
    ids::is_windows_reserved_name,
    serde_util::default_true,
    typography_config::{ReadingPreset, TypographyConfig},
};
use serde::{Deserialize, Serialize};

pub const MIN_WORDWISE_DIFFICULTY: u8 = 1;
pub const MAX_WORDWISE_DIFFICULTY: u8 = 5;
pub const MIN_COMIC_GAMMA_PCT: u16 = 60;
pub const MAX_COMIC_GAMMA_PCT: u16 = 180;
pub const DEFAULT_MAX_PARALLEL_DOWNLOADS: usize = 4;
pub const MIN_PARALLEL_DOWNLOADS: usize = 1;
pub const MAX_PARALLEL_DOWNLOADS: usize = 8;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SavedTypographyPreset {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub typography: TypographyConfig,
}

impl SavedTypographyPreset {
    pub fn new(name: impl Into<String>, typography: TypographyConfig) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.into(),
            typography,
        }
    }

    /// Short human-readable summary shown in the preset list and book details window.
    pub fn summary(&self) -> String {
        let cfg = &self.typography;
        if cfg.is_noop() {
            return "Publisher defaults".to_owned();
        }
        let mut parts: Vec<String> = Vec::new();
        if cfg.preset != ReadingPreset::Publisher {
            parts.push(cfg.preset.label().to_owned());
        }
        if cfg.line_height_pct > 0 {
            let num = format!("{:.2}", f64::from(cfg.line_height_pct) / 100.0);
            let trimmed = num.trim_end_matches('0').trim_end_matches('.');
            parts.push(format!("{trimmed}× line height"));
        }
        if let Some(justify) = cfg.justify_text {
            parts.push(if justify { "Justified" } else { "Left-aligned" }.to_owned());
        }
        if cfg.paragraph_indent_pct > 0 {
            parts.push("Indented".to_owned());
        }
        if cfg.paragraph_spacing_pct > 0 {
            parts.push("Paragraph gap".to_owned());
        }
        if cfg.drop_caps {
            parts.push("Drop caps".to_owned());
        }
        if cfg.letter_spacing_milli_em > 0 {
            parts.push("Wide tracking".to_owned());
        }
        if !cfg.custom_css.trim().is_empty() {
            parts.push("Custom CSS".to_owned());
        }
        if parts.is_empty() {
            "Custom overrides".to_owned()
        } else {
            parts.join(" · ")
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SpreadMode {
    #[default]
    Keep,
    Split,
    Rotate,
    /// Keep the rotated full-screen double-page spread AND insert the two reading-order split halves.
    Both,
}

impl SpreadMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Split => "split",
            Self::Rotate => "rotate",
            Self::Both => "both",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Keep => "Keep",
            Self::Split => "Split",
            Self::Rotate => "Rotate",
            Self::Both => "Split + Full",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ComicPanelMode {
    #[default]
    VirtualPanels,
    GuidedView,
    Off,
}

impl ComicPanelMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VirtualPanels => "virtual_panels",
            Self::GuidedView => "guided_view",
            Self::Off => "off",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::VirtualPanels => "Virtual",
            Self::GuidedView => "Guided",
            Self::Off => "Off",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PdfMode {
    PrintReplica,
    Reflow,
    Comic,
}

impl PdfMode {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::PrintReplica => "print_replica",
            Self::Reflow => "reflow",
            Self::Comic => "comic",
        }
    }

    pub const fn label(&self) -> &'static str {
        match self {
            Self::PrintReplica => "Print Replica",
            Self::Reflow => "Reflowable",
            Self::Comic => "Comic",
        }
    }
}

/// Persisted per-device settings profile matched automatically by USB serial number.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct KindleDeviceProfile {
    pub id: String,
    pub serial: String,
    pub display_name: String,
    #[serde(default)]
    pub kindle_model: KindleModel,
    #[serde(default)]
    pub folder_layout: DeviceFolderLayout,
    #[serde(default = "default_true")]
    pub compress: bool,
    #[serde(default = "default_true")]
    pub rainbow_eraser: bool,
    #[serde(default)]
    pub one_bit_bw: bool,
    #[serde(default)]
    pub four_bit_png: bool,
    #[serde(default)]
    pub color_profile: super::image_enums::ColorProfile,
    #[serde(default = "default_true")]
    pub auto_stitch_spreads: bool,
    #[serde(default)]
    pub series_title_format: SeriesTitleFormat,
    #[serde(default)]
    pub last_seen_epoch_ms: u64,
}

/// Target Kindle screen profile used to tune image downscaling, DPI, and color preservation.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum KindleModel {
    #[default]
    Auto,
    Paperwhite11,
    Paperwhite12,
    Colorsoft,
    Scribe,
    #[serde(rename = "scribe_11", alias = "scribe11")]
    Scribe11,
    ScribeColorsoft,
    Basic,
    Oasis,
}

const ALL_KINDLE_MODELS: [KindleModel; 9] = [
    KindleModel::Auto,
    KindleModel::Paperwhite12,
    KindleModel::Paperwhite11,
    KindleModel::Colorsoft,
    KindleModel::Scribe,
    KindleModel::Scribe11,
    KindleModel::ScribeColorsoft,
    KindleModel::Basic,
    KindleModel::Oasis,
];

impl KindleModel {
    pub const fn all() -> &'static [Self] {
        &ALL_KINDLE_MODELS
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Paperwhite11 => "paperwhite_11",
            Self::Paperwhite12 => "paperwhite_12",
            Self::Colorsoft => "colorsoft",
            Self::Scribe => "scribe",
            Self::Scribe11 => "scribe_11",
            Self::ScribeColorsoft => "scribe_colorsoft",
            Self::Basic => "basic",
            Self::Oasis => "oasis",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto-detect",
            Self::Paperwhite11 => "Paperwhite 11th Gen (6.8\")",
            Self::Paperwhite12 => "Paperwhite 12th Gen (7\")",
            Self::Colorsoft => "Kindle Colorsoft (7\" Color)",
            Self::Scribe => "Kindle Scribe (10.2\", 2022/2024)",
            Self::Scribe11 => "Kindle Scribe (11\" B&W, 2025)",
            Self::ScribeColorsoft => "Kindle Scribe Colorsoft (11\" Color)",
            Self::Basic => "Kindle Basic (6\")",
            Self::Oasis => "Kindle Oasis (7\")",
        }
    }

    pub const fn dimensions(self) -> (u32, u32) {
        match self {
            Self::Auto | Self::Paperwhite12 | Self::Colorsoft | Self::Oasis => (1264, 1680),
            Self::Paperwhite11 => (1236, 1648),
            Self::Scribe => (1860, 2480),
            Self::Scribe11 | Self::ScribeColorsoft => (1980, 2640),
            Self::Basic => (1072, 1448),
        }
    }

    pub const fn is_color(self) -> bool {
        matches!(self, Self::Colorsoft | Self::ScribeColorsoft)
    }

    pub const fn resolve(self, detected: Option<Self>) -> Self {
        match self {
            Self::Auto => match detected {
                Some(Self::Auto) | None => Self::Paperwhite12,
                Some(m) => m,
            },
            other => other,
        }
    }

    pub fn detect_from_device_info(
        product: &str,
        version_txt: Option<&str>,
        usb_pid: Option<u16>,
        serial: Option<&str>,
    ) -> Option<Self> {
        let lower = product.to_ascii_lowercase();
        let ver_lower = version_txt.unwrap_or("").to_ascii_lowercase();
        let has_scribe = lower.contains("scribe") || ver_lower.contains("scribe");
        let has_colorsoft = lower.contains("colorsoft") || ver_lower.contains("colorsoft");
        if has_scribe && has_colorsoft {
            return Some(Self::ScribeColorsoft);
        }
        if has_colorsoft {
            return Some(Self::Colorsoft);
        }
        let resolve_scribe = || {
            // The 10.2" and 11" B&W Scribes share the "Kindle Scribe" name and USB PID 0x9981,
            // so the 11" panel is told apart by serial-number device-type prefix or name cues.
            let is_scribe_11 = serial.is_some_and(is_scribe_11_serial)
                || lower.contains("11\"")
                || lower.contains("2025");
            if is_scribe_11 {
                Self::Scribe11
            } else {
                Self::Scribe
            }
        };
        if has_scribe {
            return Some(resolve_scribe());
        }
        if lower.contains("oasis") || ver_lower.contains("oasis") {
            return Some(Self::Oasis);
        }
        let pid_model = match usb_pid {
            Some(0x9981 | 0x0971 | 0x0972) => Some(resolve_scribe()),
            Some(0x9982 | 0x9983) => Some(Self::Colorsoft),
            Some(0x9980 | 0x0524) => Some(Self::Paperwhite12),
            Some(0x0004 | 0x0006 | 0x0324) => Some(Self::Paperwhite11),
            Some(0x0008 | 0x0224) => Some(Self::Oasis),
            _ => None,
        };
        if lower.contains("paperwhite") || ver_lower.contains("paperwhite") {
            if lower.contains("12")
                || lower.contains("2024")
                || lower.contains("pw6")
                || ver_lower.contains("12th")
                || ver_lower.contains("paperwhite 12")
                || ver_lower.contains("pw6")
                || ver_lower.contains("2024")
            {
                return Some(Self::Paperwhite12);
            }
            if matches!(pid_model, Some(Self::Paperwhite12 | Self::Paperwhite11)) {
                return pid_model;
            }
            return Some(Self::Paperwhite11);
        }
        if lower.contains("basic") {
            return Some(Self::Basic);
        }
        pid_model
    }
}

/// Serial-number device-type prefixes (first 4 chars) of the 2025 Kindle Scribe 11" B&W.
const SCRIBE_11_SERIAL_PREFIXES: &[&str] = &["G6G4"];

fn is_scribe_11_serial(serial: &str) -> bool {
    let serial = serial.trim();
    SCRIBE_11_SERIAL_PREFIXES.iter().any(|p| {
        serial
            .get(..p.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(p))
    })
}

/// How Kindle Thing organizes copied books inside `documents/Kindle Thing/` on the Kindle.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeviceFolderLayout {
    #[default]
    Flat,
    ByAuthor,
    BySeries,
    ByAuthorSeries,
}

const ALL_FOLDER_LAYOUTS: [DeviceFolderLayout; 4] = [
    DeviceFolderLayout::Flat,
    DeviceFolderLayout::ByAuthor,
    DeviceFolderLayout::BySeries,
    DeviceFolderLayout::ByAuthorSeries,
];

impl DeviceFolderLayout {
    pub const fn all() -> &'static [Self] {
        &ALL_FOLDER_LAYOUTS
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Flat => "Flat",
            Self::ByAuthor => "Author",
            Self::BySeries => "Series",
            Self::ByAuthorSeries => "Author / Series",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::Flat => "documents/Kindle Thing/<Book>.kfx",
            Self::ByAuthor => "documents/Kindle Thing/<Author>/<Book>.kfx",
            Self::BySeries => "documents/Kindle Thing/<Series>/<Book>.kfx",
            Self::ByAuthorSeries => "documents/Kindle Thing/<Author>/<Series>/<Book>.kfx",
        }
    }

    pub fn subfolders(self, author: &str, series: &str) -> Vec<String> {
        let clean = |raw: &str, primary_only: bool| -> Option<String> {
            let text = if primary_only {
                raw.split(';').next().unwrap_or("").trim()
            } else {
                raw.trim()
            };
            let filtered: String = text
                .chars()
                .filter(|c| c.is_alphanumeric() || matches!(c, '_' | ' ' | '.' | '-'))
                .collect();
            let trimmed = filtered.trim_matches(|c| c == ' ' || c == '.');
            let trunc: String = trimmed.chars().take(60).collect();
            let final_seg = trunc.trim_matches(|c| c == ' ' || c == '.');
            if final_seg.is_empty() {
                None
            } else if is_windows_reserved_name(final_seg) {
                Some(format!("{final_seg}_"))
            } else {
                Some(final_seg.to_owned())
            }
        };
        let mut parts = Vec::new();
        match self {
            Self::Flat => {}
            Self::ByAuthor => {
                if let Some(a) = clean(author, true) {
                    parts.push(a);
                }
            }
            Self::BySeries => {
                if let Some(s) = clean(series, false) {
                    parts.push(s);
                }
            }
            Self::ByAuthorSeries => {
                if let Some(a) = clean(author, true) {
                    parts.push(a);
                }
                if let Some(s) = clean(series, false) {
                    parts.push(s);
                }
            }
        }
        parts
    }
}

/// How Kindle Thing formats KFX titles and sort keys (`title_pronunciation`) for books in a series.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SeriesTitleFormat {
    #[default]
    SortOnly,
    PrefixSeries,
    SuffixSeries,
    Off,
}

const ALL_SERIES_TITLE_FORMATS: [SeriesTitleFormat; 4] = [
    SeriesTitleFormat::SortOnly,
    SeriesTitleFormat::PrefixSeries,
    SeriesTitleFormat::SuffixSeries,
    SeriesTitleFormat::Off,
];

impl SeriesTitleFormat {
    pub const fn all() -> &'static [Self] {
        &ALL_SERIES_TITLE_FORMATS
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SortOnly => "sort_only",
            Self::PrefixSeries => "prefix_series",
            Self::SuffixSeries => "suffix_series",
            Self::Off => "off",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::SortOnly => "Sort together",
            Self::PrefixSeries => "Series 01 - Title",
            Self::SuffixSeries => "Title (Series #1)",
            Self::Off => "Off",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::SortOnly => {
                "Stock Kindles only stack Amazon Store series visually. Keeps titles clean and sets KFX sort keys so Kindle's Sort by Title groups series in order (use Series 01 - Title to see order under Sort by Recent)."
            }
            Self::PrefixSeries => {
                "Stock Kindles only stack Amazon Store series visually. Shows \"Stormlight Archive 01 - The Way of Kings\" so series stay clearly ordered under any Kindle sort."
            }
            Self::SuffixSeries => {
                "Stock Kindles only stack Amazon Store series visually. Shows \"The Way of Kings (Stormlight Archive #1)\" and groups them together under Kindle's Sort by Title."
            }
            Self::Off => {
                "Leaves KFX titles and sort keys untouched. Folders under documents/Kindle Thing/ still follow your layout below."
            }
        }
    }
}
