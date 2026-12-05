use serde::{Deserialize, Serialize};
use std::path::Path;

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
        }
    }
}

impl Settings {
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
        };
        updated.save(&root).unwrap();
        assert_eq!(Settings::load(&root).unwrap(), updated);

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
