use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SavedTypographyPreset {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub typography: crate::engine::typography::TypographyConfig,
}

impl SavedTypographyPreset {
    pub fn new(
        name: impl Into<String>,
        typography: crate::engine::typography::TypographyConfig,
    ) -> Self {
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
        if cfg.preset != crate::engine::typography::ReadingPreset::Publisher {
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
}

impl SpreadMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Split => "split",
            Self::Rotate => "rotate",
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
    #[cfg_attr(not(test), allow(dead_code))]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::PrintReplica => "print_replica",
            Self::Reflow => "reflow",
            Self::Comic => "comic",
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::PrintReplica => "Print Replica",
            Self::Reflow => "Reflowable",
            Self::Comic => "Comic",
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_gamma_pct() -> u16 {
    100
}

fn default_wordwise_difficulty() -> u8 {
    5
}

pub const MIN_WORDWISE_DIFFICULTY: u8 = 1;
pub const MAX_WORDWISE_DIFFICULTY: u8 = 5;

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
    pub auto_stitch_spreads: bool,
    #[serde(default)]
    pub series_title_format: SeriesTitleFormat,
    #[serde(default)]
    pub last_seen_epoch_ms: u64,
}

fn default_max_parallel_downloads() -> usize {
    DEFAULT_MAX_PARALLEL_DOWNLOADS
}

pub const MIN_COMIC_GAMMA_PCT: u16 = 60;
pub const MAX_COMIC_GAMMA_PCT: u16 = 180;
pub const DEFAULT_MAX_PARALLEL_DOWNLOADS: usize = 4;
pub const MIN_PARALLEL_DOWNLOADS: usize = 1;
pub const MAX_PARALLEL_DOWNLOADS: usize = 8;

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
    ScribeColorsoft,
    Basic,
    Oasis,
}

const ALL_KINDLE_MODELS: [KindleModel; 8] = [
    KindleModel::Auto,
    KindleModel::Paperwhite12,
    KindleModel::Paperwhite11,
    KindleModel::Colorsoft,
    KindleModel::Scribe,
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
            Self::Scribe => "Kindle Scribe (10.2\")",
            Self::ScribeColorsoft => "Kindle Scribe Colorsoft (11\" Color)",
            Self::Basic => "Kindle Basic (6\")",
            Self::Oasis => "Kindle Oasis (7\")",
        }
    }

    /// Native portrait pixel dimensions `(width, height)` for the target device.
    pub const fn dimensions(self) -> (u32, u32) {
        match self {
            Self::Auto | Self::Paperwhite12 | Self::Colorsoft | Self::Oasis => (1264, 1680),
            Self::Paperwhite11 => (1236, 1648),
            Self::Scribe => (1860, 2480),
            Self::ScribeColorsoft => (1980, 2640),
            Self::Basic => (1072, 1448),
        }
    }

    pub const fn is_color(self) -> bool {
        matches!(self, Self::Colorsoft | Self::ScribeColorsoft)
    }

    /// Resolve `Auto` against an auto-detected connected Kindle model (falling back to Paperwhite 12th Gen).
    pub const fn resolve(self, detected: Option<Self>) -> Self {
        match self {
            Self::Auto => match detected {
                Some(Self::Auto) | None => Self::Paperwhite12,
                Some(m) => m,
            },
            other => other,
        }
    }

    /// Best-effort detection of a Kindle model from USB product name, USB PID, or `system/version.txt`.
    pub fn detect_from_device_info(
        product: &str,
        version_txt: Option<&str>,
        usb_pid: Option<u16>,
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
        if has_scribe {
            return Some(Self::Scribe);
        }
        if lower.contains("oasis") || ver_lower.contains("oasis") {
            return Some(Self::Oasis);
        }
        // Check exact Amazon USB Product IDs (VID 0x1949) before falling back from a generic
        // "paperwhite" string to Paperwhite 11th Gen, so a PW12 identified by PID isn't downgraded.
        let pid_model = match usb_pid {
            Some(0x9981 | 0x0971 | 0x0972) => Some(Self::Scribe),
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

    /// Compute sanitized relative subfolder segments beneath `documents/Kindle Thing/`.
    pub fn subfolders(self, author: &str, series: &str) -> Vec<String> {
        let clean = |raw: &str| -> Option<String> {
            let primary = raw.split(';').next().unwrap_or("").trim();
            let filtered: String = primary
                .chars()
                .filter(|c| c.is_alphanumeric() || matches!(c, '_' | ' ' | '.' | '-'))
                .collect();
            let trimmed = filtered.trim_matches(|c| c == ' ' || c == '.');
            let trunc: String = trimmed.chars().take(60).collect();
            let final_seg = trunc.trim_matches(|c| c == ' ' || c == '.');
            if final_seg.is_empty() {
                None
            } else if crate::engine::device::is_windows_reserved_name(final_seg) {
                Some(format!("{final_seg}_"))
            } else {
                Some(final_seg.to_owned())
            }
        };
        let mut parts = Vec::new();
        match self {
            Self::Flat => {}
            Self::ByAuthor => {
                if let Some(a) = clean(author) {
                    parts.push(a);
                }
            }
            Self::BySeries => {
                if let Some(s) = clean(series) {
                    parts.push(s);
                }
            }
            Self::ByAuthorSeries => {
                if let Some(a) = clean(author) {
                    parts.push(a);
                }
                if let Some(s) = clean(series) {
                    parts.push(s);
                }
            }
        }
        parts
    }
}

/// How Kindle Thing formats KFX titles and sort keys (`title_pronunciation`) for books in a series.
///
/// Stock Kindles only stack Amazon store-bought series natively; sideloaded books group together
/// in reading order via KFX sort keys and/or formatted display titles.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SeriesTitleFormat {
    /// Keep the visible title clean, while emitting a zero-padded series sort key
    /// (`title_pronunciation`) so Kindle's "Sort by Title" groups series in reading order.
    #[default]
    SortOnly,
    /// Prefix both KFX title and sort key (e.g. `"Stormlight Archive 01 - The Way of Kings"`).
    PrefixSeries,
    /// Append series + index to KFX title (e.g. `"The Way of Kings (Stormlight Archive #1)"`)
    /// alongside a zero-padded series sort key.
    SuffixSeries,
    /// Leave KFX title and sort key untouched.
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

/// Unsharp-mask sharpening preset applied to comic pages after resizing for crisp E-Ink line art.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ComicSharpen {
    #[default]
    Off,
    Subtle,
    Medium,
    Crisp,
}

const ALL_COMIC_SHARPENS: [ComicSharpen; 4] = [
    ComicSharpen::Off,
    ComicSharpen::Subtle,
    ComicSharpen::Medium,
    ComicSharpen::Crisp,
];

impl ComicSharpen {
    pub const fn all() -> &'static [Self] {
        &ALL_COMIC_SHARPENS
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Subtle => "subtle",
            Self::Medium => "medium",
            Self::Crisp => "crisp",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Subtle => "Subtle",
            Self::Medium => "Medium",
            Self::Crisp => "Crisp",
        }
    }

    /// Unsharp mask blend strength (`0.0` = disabled).
    pub const fn amount(self) -> f32 {
        match self {
            Self::Off => 0.0,
            Self::Subtle => 0.35,
            Self::Medium => 0.65,
            Self::Crisp => 1.0,
        }
    }
}

const CURRENT_SETTINGS_VERSION: u32 = 2;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Settings {
    #[serde(default)]
    pub settings_version: u32,
    #[serde(default)]
    pub spread_mode: SpreadMode,
    #[serde(default = "default_true")]
    pub crop_margins: bool,
    #[serde(default = "default_true")]
    pub slice_webtoons: bool,
    #[serde(default = "default_true")]
    pub rainbow_eraser: bool,
    #[serde(default = "default_true")]
    pub clean_scans: bool,
    #[serde(default)]
    pub one_bit_bw: bool,
    #[serde(default)]
    pub auto_stitch_spreads: bool,
    #[serde(default)]
    pub panel_mode: ComicPanelMode,
    #[serde(default = "default_true")]
    pub facing_pages: bool,
    #[serde(default = "default_true")]
    pub webtoon_scroll: bool,
    #[serde(default = "default_true")]
    pub hdv_tiles: bool,
    #[serde(default = "default_true")]
    pub thumbnails: bool,
    #[serde(default = "default_true")]
    pub auto_contrast: bool,
    #[serde(default)]
    pub comic_sharpen: ComicSharpen,
    #[serde(default = "default_gamma_pct")]
    pub comic_gamma_pct: u16,
    #[serde(default)]
    pub kindle_model: KindleModel,
    #[serde(default)]
    pub series_title_format: SeriesTitleFormat,
    #[serde(default)]
    pub device_folder_layout: DeviceFolderLayout,
    #[serde(default)]
    pub pdf_reflow: bool,
    #[serde(default = "default_true")]
    pub auto_detect_pdf_comics: bool,
    #[serde(default = "default_true")]
    pub auto_generate_covers: bool,
    #[serde(default = "default_true")]
    pub generate_xray: bool,
    #[serde(default = "default_true")]
    pub generate_wordwise: bool,
    #[serde(default = "default_wordwise_difficulty")]
    pub wordwise_difficulty: u8,
    #[serde(default)]
    pub device_profiles: Vec<KindleDeviceProfile>,
    #[serde(default)]
    pub typography: crate::engine::typography::TypographyConfig,
    #[serde(default)]
    pub typography_presets: Vec<SavedTypographyPreset>,
    #[serde(default)]
    pub calibre_library_path: Option<PathBuf>,
    #[serde(default)]
    pub zlib_domain: String,
    #[serde(default)]
    pub zlib_email: String,
    #[serde(default = "default_max_parallel_downloads")]
    pub max_parallel_downloads: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            settings_version: CURRENT_SETTINGS_VERSION,
            spread_mode: SpreadMode::Keep,
            crop_margins: true,
            slice_webtoons: true,
            rainbow_eraser: true,
            clean_scans: true,
            one_bit_bw: false,
            auto_stitch_spreads: false,
            panel_mode: ComicPanelMode::VirtualPanels,
            facing_pages: true,
            webtoon_scroll: true,
            hdv_tiles: true,
            thumbnails: true,
            auto_contrast: true,
            comic_sharpen: ComicSharpen::Off,
            comic_gamma_pct: default_gamma_pct(),
            kindle_model: KindleModel::Auto,
            series_title_format: SeriesTitleFormat::SortOnly,
            device_folder_layout: DeviceFolderLayout::Flat,
            pdf_reflow: false,
            auto_detect_pdf_comics: true,
            auto_generate_covers: true,
            generate_xray: true,
            generate_wordwise: true,
            wordwise_difficulty: default_wordwise_difficulty(),
            device_profiles: Vec::new(),
            typography: crate::engine::typography::TypographyConfig::default(),
            typography_presets: Vec::new(),
            calibre_library_path: None,
            zlib_domain: String::new(),
            zlib_email: String::new(),
            max_parallel_downloads: DEFAULT_MAX_PARALLEL_DOWNLOADS,
        }
    }
}

impl Settings {
    pub fn preset_by_id(&self, id: &str) -> Option<&SavedTypographyPreset> {
        self.typography_presets.iter().find(|p| p.id == id)
    }

    pub fn find_profile_by_serial(&self, serial: &str) -> Option<&KindleDeviceProfile> {
        let needle = serial.trim();
        if needle.is_empty() {
            return None;
        }
        self.device_profiles
            .iter()
            .find(|p| p.serial.eq_ignore_ascii_case(needle))
    }

    /// Save or update a per-Kindle device profile from the current settings for `serial`.
    pub fn upsert_profile_from_current(
        &mut self,
        serial: &str,
        display_name: &str,
        detected_model: Option<KindleModel>,
    ) -> Option<KindleDeviceProfile> {
        let trimmed_serial = serial.trim();
        if trimmed_serial.is_empty() {
            return None;
        }
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let effective_model = match self.kindle_model {
            KindleModel::Auto => detected_model.unwrap_or(KindleModel::Auto),
            other => other,
        };
        let clean_name = display_name.trim();
        let fallback_name = if clean_name.is_empty() {
            format!(
                "Kindle ({})",
                &trimmed_serial[..trimmed_serial.len().min(6)]
            )
        } else {
            clean_name.to_owned()
        };
        if let Some(existing) = self
            .device_profiles
            .iter_mut()
            .find(|p| p.serial.eq_ignore_ascii_case(trimmed_serial))
        {
            if !clean_name.is_empty() {
                existing.display_name = clean_name.to_owned();
            }
            existing.kindle_model = effective_model;
            existing.folder_layout = self.device_folder_layout;
            existing.rainbow_eraser = self.rainbow_eraser;
            existing.one_bit_bw = self.one_bit_bw;
            existing.auto_stitch_spreads = self.auto_stitch_spreads;
            existing.series_title_format = self.series_title_format;
            existing.last_seen_epoch_ms = now_ms;
            return Some(existing.clone());
        }
        let profile = KindleDeviceProfile {
            id: uuid::Uuid::new_v4().to_string(),
            serial: trimmed_serial.to_owned(),
            display_name: fallback_name,
            kindle_model: effective_model,
            folder_layout: self.device_folder_layout,
            compress: true,
            rainbow_eraser: self.rainbow_eraser,
            one_bit_bw: self.one_bit_bw,
            auto_stitch_spreads: self.auto_stitch_spreads,
            series_title_format: self.series_title_format,
            last_seen_epoch_ms: now_ms,
        };
        self.device_profiles.push(profile.clone());
        Some(profile)
    }

    /// Apply a saved device profile matching `serial` onto `self`, updating `last_seen_epoch_ms`.
    /// Returns the applied profile's display name if matched.
    pub fn apply_device_profile(&mut self, serial: &str) -> Option<String> {
        let needle = serial.trim();
        if needle.is_empty() {
            return None;
        }
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let idx = self
            .device_profiles
            .iter()
            .position(|p| p.serial.eq_ignore_ascii_case(needle))?;
        self.device_profiles[idx].last_seen_epoch_ms = now_ms;
        let profile = self.device_profiles[idx].clone();
        self.kindle_model = profile.kindle_model;
        self.device_folder_layout = profile.folder_layout;
        self.rainbow_eraser = profile.rainbow_eraser;
        self.one_bit_bw = profile.one_bit_bw;
        self.auto_stitch_spreads = profile.auto_stitch_spreads;
        self.series_title_format = profile.series_title_format;
        Some(profile.display_name)
    }

    pub fn delete_device_profile(&mut self, id: &str) -> bool {
        let before = self.device_profiles.len();
        self.device_profiles.retain(|p| p.id != id);
        self.device_profiles.len() != before
    }

    /// Resolve the effective `TypographyConfig` for a book given its optional assigned preset ID.
    /// Books without an assigned preset preserve the publisher's original styles unchanged.
    pub fn typography_for_preset(
        &self,
        preset_id: Option<&str>,
    ) -> crate::engine::typography::TypographyConfig {
        preset_id
            .and_then(|id| self.preset_by_id(id))
            .map(|p| p.typography.clone())
            .unwrap_or_default()
    }
    pub fn load(root: &Path) -> anyhow::Result<Self> {
        let path = root.join("settings.json");
        if !path.exists() {
            return Ok(Self::default());
        }
        let mut settings: Self = serde_json::from_slice(&std::fs::read(path)?)?;
        if settings.settings_version < CURRENT_SETTINGS_VERSION {
            // Migrate v0/v1 configs to v2 defaults: native webtoon scroll, HDV tiles, and
            // auto-contrast hint are now enabled by default.
            settings.webtoon_scroll = true;
            settings.hdv_tiles = true;
            settings.auto_contrast = true;
            settings.settings_version = CURRENT_SETTINGS_VERSION;
        }
        Ok(settings)
    }

    pub fn save(&self, root: &Path) -> anyhow::Result<()> {
        use std::io::Write as _;
        std::fs::create_dir_all(root)?;
        let temporary = root.join(format!(
            "settings.{}.tmp",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ));
        let payload = serde_json::to_vec_pretty(self)?;
        let write_res = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&temporary)?;
            file.write_all(&payload)?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = std::fs::remove_file(&temporary);
            return Err(err.into());
        }
        if let Err(err) = crate::platform::replace_file(&temporary, &root.join("settings.json")) {
            let _ = std::fs::remove_file(&temporary);
            return Err(err.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_round_trip_persistence() {
        let root =
            std::env::temp_dir().join(format!("kindle-thing-settings-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();

        let defaults = Settings::load(&root).unwrap();
        assert_eq!(defaults.spread_mode, SpreadMode::Keep);
        assert_eq!(defaults.series_title_format, SeriesTitleFormat::SortOnly);
        assert!(defaults.crop_margins);
        assert!(defaults.slice_webtoons);
        assert!(defaults.rainbow_eraser);
        assert!(defaults.clean_scans);
        assert!(defaults.auto_detect_pdf_comics);

        assert_eq!(PdfMode::PrintReplica.as_str(), "print_replica");
        assert_eq!(PdfMode::Reflow.as_str(), "reflow");
        assert_eq!(PdfMode::Comic.as_str(), "comic");
        assert_eq!(PdfMode::PrintReplica.label(), "Print Replica");
        assert_eq!(PdfMode::Reflow.label(), "Reflowable");
        assert_eq!(PdfMode::Comic.label(), "Comic");
        assert_eq!(
            serde_json::from_str::<PdfMode>("\"print_replica\"").unwrap(),
            PdfMode::PrintReplica
        );
        assert_eq!(
            serde_json::from_str::<PdfMode>("\"reflow\"").unwrap(),
            PdfMode::Reflow
        );
        assert_eq!(
            serde_json::from_str::<PdfMode>("\"comic\"").unwrap(),
            PdfMode::Comic
        );

        let updated = Settings {
            settings_version: CURRENT_SETTINGS_VERSION,
            spread_mode: SpreadMode::Split,
            crop_margins: false,
            slice_webtoons: true,
            rainbow_eraser: false,
            clean_scans: false,
            one_bit_bw: true,
            auto_stitch_spreads: true,
            panel_mode: ComicPanelMode::GuidedView,
            facing_pages: false,
            webtoon_scroll: true,
            hdv_tiles: true,
            thumbnails: false,
            auto_contrast: true,
            comic_sharpen: ComicSharpen::Medium,
            comic_gamma_pct: 85,
            kindle_model: KindleModel::Colorsoft,
            series_title_format: SeriesTitleFormat::PrefixSeries,
            device_folder_layout: DeviceFolderLayout::ByAuthorSeries,
            pdf_reflow: true,
            auto_detect_pdf_comics: false,
            auto_generate_covers: false,
            generate_xray: false,
            generate_wordwise: true,
            wordwise_difficulty: 3,
            device_profiles: vec![KindleDeviceProfile {
                id: "prof-1".into(),
                serial: "G0920X0123456789".into(),
                display_name: "Colorsoft".into(),
                kindle_model: KindleModel::Colorsoft,
                folder_layout: DeviceFolderLayout::BySeries,
                compress: true,
                rainbow_eraser: true,
                one_bit_bw: false,
                auto_stitch_spreads: true,
                series_title_format: SeriesTitleFormat::PrefixSeries,
                last_seen_epoch_ms: 1_700_000_000_000,
            }],
            typography: crate::engine::typography::TypographyConfig::from_preset(
                crate::engine::typography::ReadingPreset::Novel,
            ),
            typography_presets: vec![SavedTypographyPreset::new(
                "Classic Novel",
                crate::engine::typography::TypographyConfig::from_preset(
                    crate::engine::typography::ReadingPreset::Novel,
                ),
            )],
            calibre_library_path: Some(PathBuf::from("/tmp/Calibre Library")),
            zlib_domain: "https://z-lib.by".to_owned(),
            zlib_email: "reader@example.com".to_owned(),
            max_parallel_downloads: 4,
        };
        updated.save(&root).unwrap();
        let reloaded = Settings::load(&root).unwrap();
        assert_eq!(reloaded, updated);
        let pid = &reloaded.typography_presets[0].id;
        assert_eq!(
            reloaded.typography_for_preset(Some(pid)).preset,
            crate::engine::typography::ReadingPreset::Novel
        );
        assert!(reloaded.typography_for_preset(None).is_noop());

        // Legacy v0/v1 settings.json migrates webtoon_scroll, hdv_tiles, and auto_contrast to true.
        std::fs::write(
            root.join("settings.json"),
            r#"{"spread_mode":"rotate","crop_margins":false,"hdv_tiles":false,"webtoon_scroll":false,"auto_contrast":false}"#,
        )
        .unwrap();
        let legacy = Settings::load(&root).unwrap();
        assert_eq!(legacy.spread_mode, SpreadMode::Rotate);
        assert_eq!(legacy.series_title_format, SeriesTitleFormat::SortOnly);
        assert!(!legacy.crop_margins);
        assert_eq!(legacy.panel_mode, ComicPanelMode::VirtualPanels);
        assert!(legacy.facing_pages);
        assert!(legacy.webtoon_scroll);
        assert!(legacy.hdv_tiles);
        assert_eq!(legacy.settings_version, CURRENT_SETTINGS_VERSION);
        assert!(legacy.thumbnails);
        assert!(legacy.auto_contrast);
        assert!(legacy.clean_scans);
        assert!(legacy.auto_detect_pdf_comics);
        assert!(legacy.typography.is_noop());

        // Current-version settings preserve explicit false choices.
        let explicit_off = Settings {
            webtoon_scroll: false,
            hdv_tiles: false,
            auto_contrast: false,
            ..Settings::default()
        };
        explicit_off.save(&root).unwrap();
        let reloaded_off = Settings::load(&root).unwrap();
        assert!(!reloaded_off.webtoon_scroll);
        assert!(!reloaded_off.hdv_tiles);
        assert!(!reloaded_off.auto_contrast);

        // Scribe Colorsoft detection must not be misclassified as 7" Colorsoft.
        assert_eq!(
            KindleModel::detect_from_device_info("Kindle Scribe Colorsoft", None, None),
            Some(KindleModel::ScribeColorsoft)
        );
        assert_eq!(KindleModel::ScribeColorsoft.dimensions(), (1980, 2640));
        assert!(KindleModel::ScribeColorsoft.is_color());

        // PW12 USB PID must win over generic "Kindle Paperwhite" PW11 fallback,
        // and firmware strings like "5.12.2" on PW11 must not trigger PW12.
        assert_eq!(
            KindleModel::detect_from_device_info("Kindle Paperwhite", None, Some(0x9980)),
            Some(KindleModel::Paperwhite12)
        );
        assert_eq!(
            KindleModel::detect_from_device_info(
                "Kindle Paperwhite",
                Some("Kindle 5.12.2 (Paperwhite 11th Gen)"),
                None,
            ),
            Some(KindleModel::Paperwhite11)
        );

        // Windows reserved device names must be safely suffixed in folder layouts.
        let folders = DeviceFolderLayout::ByAuthorSeries.subfolders("CON", "AUX");
        assert_eq!(folders.len(), 2);
        assert!(!folders[0].eq_ignore_ascii_case("CON"));
        assert!(!folders[1].eq_ignore_ascii_case("AUX"));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn device_profile_upsert_apply_and_delete_round_trip() {
        let mut settings = Settings {
            kindle_model: KindleModel::ScribeColorsoft,
            device_folder_layout: DeviceFolderLayout::BySeries,
            rainbow_eraser: true,
            one_bit_bw: false,
            auto_stitch_spreads: true,
            series_title_format: SeriesTitleFormat::PrefixSeries,
            ..Settings::default()
        };

        let p1 = settings
            .upsert_profile_from_current("G001TESTCOLOR", "My Colorsoft", None)
            .expect("profile should save");
        assert_eq!(p1.display_name, "My Colorsoft");
        assert_eq!(p1.kindle_model, KindleModel::ScribeColorsoft);
        assert!(settings.find_profile_by_serial("g001testcolor").is_some());

        // Switch settings to a B&W Paperwhite and save a second profile
        settings.kindle_model = KindleModel::Paperwhite12;
        settings.device_folder_layout = DeviceFolderLayout::ByAuthor;
        settings.rainbow_eraser = false;
        settings.one_bit_bw = true;
        settings.auto_stitch_spreads = false;
        settings.series_title_format = SeriesTitleFormat::SortOnly;
        let p2 = settings
            .upsert_profile_from_current("G002TESTPW12", "Bedside PW12", None)
            .expect("second profile should save");
        assert_eq!(settings.device_profiles.len(), 2);

        // Applying Colorsoft profile restores all Colorsoft settings cleanly
        let applied = settings.apply_device_profile("g001testcolor");
        assert_eq!(applied.as_deref(), Some("My Colorsoft"));
        assert_eq!(settings.kindle_model, KindleModel::ScribeColorsoft);
        assert_eq!(settings.device_folder_layout, DeviceFolderLayout::BySeries);
        assert!(settings.rainbow_eraser);
        assert!(!settings.one_bit_bw);
        assert!(settings.auto_stitch_spreads);
        assert_eq!(
            settings.series_title_format,
            SeriesTitleFormat::PrefixSeries
        );

        // Updating existing serial mutates in-place instead of duplicating
        settings.auto_stitch_spreads = false;
        let p1_updated = settings
            .upsert_profile_from_current("G001TESTCOLOR", "Desk Colorsoft", None)
            .unwrap();
        assert_eq!(p1_updated.id, p1.id);
        assert_eq!(settings.device_profiles.len(), 2);
        assert_eq!(p1_updated.display_name, "Desk Colorsoft");
        assert!(!p1_updated.auto_stitch_spreads);

        assert!(settings.delete_device_profile(&p2.id));
        assert_eq!(settings.device_profiles.len(), 1);
        assert!(!settings.delete_device_profile("nonexistent"));
    }
}
