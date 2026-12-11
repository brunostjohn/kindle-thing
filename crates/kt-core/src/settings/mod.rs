//! Application settings, device profiles, and persistence.

mod enums;
mod image_enums;
#[cfg(test)]
mod tests;

pub use enums::{
    ComicPanelMode, DEFAULT_MAX_PARALLEL_DOWNLOADS, DeviceFolderLayout, KindleDeviceProfile,
    KindleModel, MAX_COMIC_GAMMA_PCT, MAX_PARALLEL_DOWNLOADS, MAX_WORDWISE_DIFFICULTY,
    MIN_COMIC_GAMMA_PCT, MIN_PARALLEL_DOWNLOADS, MIN_WORDWISE_DIFFICULTY, PdfMode,
    SavedTypographyPreset, SeriesTitleFormat, SpreadMode,
};
pub use image_enums::{
    ColorProfile, ComicAiModel, ComicSharpen, ComicUpscale, InkWeight, PreviewSoftProof,
    SmartCompressionProfile,
};

use crate::{
    fs_util::replace_file,
    serde_util::{default_gamma_pct, default_true, default_wordwise_difficulty},
    typography_config::TypographyConfig,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub(crate) const CURRENT_SETTINGS_VERSION: u32 = 4;

fn default_max_parallel_downloads() -> usize {
    DEFAULT_MAX_PARALLEL_DOWNLOADS
}

fn default_ink_weight() -> InkWeight {
    InkWeight::Subtle
}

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
    pub four_bit_png: bool,
    #[serde(default = "default_true")]
    pub smart_bw_compression: bool,
    #[serde(default)]
    pub smart_compression_profile: SmartCompressionProfile,
    #[serde(default = "default_ink_weight")]
    pub ink_weight: InkWeight,
    #[serde(default)]
    pub comic_upscale: ComicUpscale,
    #[serde(default)]
    pub comic_ai_model: ComicAiModel,
    #[serde(default)]
    pub color_profile: ColorProfile,
    #[serde(default = "default_true")]
    pub local_contrast: bool,
    #[serde(default = "default_true")]
    pub auto_deskew: bool,
    #[serde(default = "default_true")]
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
    pub typography: TypographyConfig,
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
            four_bit_png: false,
            smart_bw_compression: true,
            smart_compression_profile: SmartCompressionProfile::Default,
            ink_weight: InkWeight::Subtle,
            comic_upscale: ComicUpscale::Auto,
            comic_ai_model: ComicAiModel::Hybrid,
            color_profile: ColorProfile::Auto,
            local_contrast: true,
            auto_deskew: true,
            auto_stitch_spreads: true,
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
            typography: TypographyConfig::default(),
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
            existing.four_bit_png = self.four_bit_png;
            existing.color_profile = self.color_profile;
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
            four_bit_png: self.four_bit_png,
            color_profile: self.color_profile,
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
        self.four_bit_png = profile.four_bit_png;
        self.color_profile = profile.color_profile;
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
    pub fn typography_for_preset(&self, preset_id: Option<&str>) -> TypographyConfig {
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
        if settings.settings_version < 2 {
            settings.webtoon_scroll = true;
            settings.hdv_tiles = true;
            settings.auto_contrast = true;
        }
        if settings.settings_version < 4 {
            settings.auto_stitch_spreads = true;
            if settings.comic_upscale == ComicUpscale::Fast {
                settings.comic_upscale = ComicUpscale::Auto;
            }
        }
        if settings.settings_version < CURRENT_SETTINGS_VERSION {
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
        if let Err(err) = replace_file(&temporary, &root.join("settings.json")) {
            let _ = std::fs::remove_file(&temporary);
            return Err(err.into());
        }
        Ok(())
    }
}
