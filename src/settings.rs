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

fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Settings {
    #[serde(default)]
    pub spread_mode: SpreadMode,
    #[serde(default = "default_true")]
    pub crop_margins: bool,
    #[serde(default = "default_true")]
    pub slice_webtoons: bool,
    #[serde(default = "default_true")]
    pub rainbow_eraser: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            spread_mode: SpreadMode::Keep,
            crop_margins: true,
            slice_webtoons: true,
            rainbow_eraser: true,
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
        };
        updated.save(&root).unwrap();
        assert_eq!(Settings::load(&root).unwrap(), updated);

        let _ = std::fs::remove_dir_all(root);
    }
}
