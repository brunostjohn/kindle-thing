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

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Settings {
    #[serde(default)]
    pub spread_mode: SpreadMode,
    #[serde(default = "default_true")]
    pub crop_margins: bool,
    #[serde(default = "default_true")]
    pub slice_webtoons: bool,
    #[serde(default = "default_true")]
    pub rainbow_eraser: bool,
    #[serde(default)]
    pub panel_mode: ComicPanelMode,
    #[serde(default = "default_true")]
    pub facing_pages: bool,
    #[serde(default)]
    pub webtoon_scroll: bool,
    #[serde(default = "default_true")]
    pub hdv_tiles: bool,
    #[serde(default = "default_true")]
    pub thumbnails: bool,
    #[serde(default)]
    pub auto_contrast: bool,
    #[serde(default)]
    pub pdf_reflow: bool,
    #[serde(default = "default_true")]
    pub auto_generate_covers: bool,
    #[serde(default)]
    pub typography: crate::engine::typography::TypographyConfig,
    #[serde(default)]
    pub typography_presets: Vec<SavedTypographyPreset>,
    #[serde(default)]
    pub calibre_library_path: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            spread_mode: SpreadMode::Keep,
            crop_margins: true,
            slice_webtoons: true,
            rainbow_eraser: true,
            panel_mode: ComicPanelMode::VirtualPanels,
            facing_pages: true,
            webtoon_scroll: false,
            hdv_tiles: true,
            thumbnails: true,
            auto_contrast: false,
            pdf_reflow: false,
            auto_generate_covers: true,
            typography: crate::engine::typography::TypographyConfig::default(),
            typography_presets: Vec::new(),
            calibre_library_path: None,
        }
    }
}

impl Settings {
    pub fn preset_by_id(&self, id: &str) -> Option<&SavedTypographyPreset> {
        self.typography_presets.iter().find(|p| p.id == id)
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
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }

    pub fn save(&self, root: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(root)?;
        let temporary = root.join("settings.tmp");
        std::fs::write(&temporary, serde_json::to_vec_pretty(self)?)?;
        crate::platform::replace_file(&temporary, &root.join("settings.json"))?;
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
        assert!(defaults.crop_margins);
        assert!(defaults.slice_webtoons);
        assert!(defaults.rainbow_eraser);

        let updated = Settings {
            spread_mode: SpreadMode::Split,
            crop_margins: false,
            slice_webtoons: true,
            rainbow_eraser: false,
            panel_mode: ComicPanelMode::GuidedView,
            facing_pages: false,
            webtoon_scroll: true,
            hdv_tiles: false,
            thumbnails: false,
            auto_contrast: true,
            pdf_reflow: true,
            auto_generate_covers: false,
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

        // Legacy settings.json without new fields must still load with defaults.
        std::fs::write(
            root.join("settings.json"),
            r#"{"spread_mode":"rotate","crop_margins":false}"#,
        )
        .unwrap();
        let legacy = Settings::load(&root).unwrap();
        assert_eq!(legacy.spread_mode, SpreadMode::Rotate);
        assert!(!legacy.crop_margins);
        assert_eq!(legacy.panel_mode, ComicPanelMode::VirtualPanels);
        assert!(legacy.facing_pages);
        assert!(!legacy.webtoon_scroll);
        assert!(legacy.hdv_tiles);
        assert!(legacy.thumbnails);
        assert!(!legacy.auto_contrast);
        assert!(legacy.typography.is_noop());

        let _ = std::fs::remove_dir_all(root);
    }
}
