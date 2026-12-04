use gpui_kit::{
    Action, App, Hsla, Menu, MenuItem, Window, WindowAppearance,
    component::{Theme, ThemeColor, ThemeMode},
    px, rgb,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    pub fn load(root: &Path) -> anyhow::Result<Self> {
        let path = root.join("appearance.json");
        if !path.exists() {
            return Ok(Self::default());
        }
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }

    pub fn save(self, root: &Path) -> anyhow::Result<()> {
        let temporary = root.join("appearance.tmp");
        std::fs::write(&temporary, serde_json::to_vec(&self)?)?;
        crate::platform::replace_file(&temporary, &root.join("appearance.json"))?;
        Ok(())
    }

    pub const fn next(self) -> Self {
        match self {
            Self::System => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::System,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }

    pub fn resolve(self, system: WindowAppearance) -> ThemeMode {
        match self {
            Self::System => system.into(),
            Self::Light => ThemeMode::Light,
            Self::Dark => ThemeMode::Dark,
        }
    }

    fn update_menus(self, cx: &mut App) {
        let option = |name: &str, mode, action: Box<dyn Action>| MenuItem::Action {
            name: name.to_owned().into(),
            action,
            os_action: None,
            checked: self == mode,
            disabled: false,
        };
        cx.set_menus([
            Menu::new("Kindle Thing").items([MenuItem::action("Quit Kindle Thing", crate::Quit)]),
            Menu::new("File").items([MenuItem::action("Open Books…", crate::OpenBooks)]),
            Menu::new("View").items([MenuItem::submenu(Menu::new("Appearance").items([
                option("System", Self::System, Box::new(crate::UseSystemAppearance)),
                option("Light", Self::Light, Box::new(crate::UseLightAppearance)),
                option("Dark", Self::Dark, Box::new(crate::UseDarkAppearance)),
            ]))]),
        ]);
    }

    pub fn apply(self, window: &mut Window, cx: &mut App) {
        self.update_menus(cx);
        let mode = self.resolve(window.appearance());
        Theme::change(mode, None, cx);
        Theme::update(cx, |theme| {
            theme.colors = palette(mode);
            theme.radius = px(7.);
        });
        window.refresh();
    }
}

pub fn palette(mode: ThemeMode) -> ThemeColor {
    let dark = mode.is_dark();
    let mut colors = if dark {
        *ThemeColor::dark()
    } else {
        *ThemeColor::light()
    };
    let color = |light, dark_color| Hsla::from(rgb(if dark { dark_color } else { light }));
    colors.background = color(0xffffff, 0x18181b);
    colors.foreground = color(0x18181b, 0xf4f4f5);
    colors.sidebar = color(0xfafafa, 0x141416);
    colors.secondary = color(0xfafafa, 0x202023);
    colors.secondary_foreground = colors.foreground;
    colors.secondary_hover = color(0xf4f4f5, 0x2b2b30);
    colors.secondary_active = color(0xe4e4e7, 0x35353c);
    colors.muted = color(0xf4f4f5, 0x27272b);
    colors.muted_foreground = color(0x6b6b74, 0xaaaab4);
    colors.border = color(0xe4e4e7, 0x34343b);
    colors.input = colors.border;
    colors.accent = color(0xeaeaed, 0x303036);
    colors.accent_foreground = colors.foreground;
    colors.primary = colors.foreground;
    colors.primary_foreground = colors.background;
    colors.primary_hover = color(0x303036, 0xdededf);
    colors.primary_active = color(0x45454e, 0xc4c4ca);
    colors.button = colors.background;
    colors.button_foreground = colors.foreground;
    colors.button_hover = colors.secondary_hover;
    colors.button_active = colors.secondary_active;
    colors.button_primary = colors.primary;
    colors.button_primary_foreground = colors.primary_foreground;
    colors.button_primary_hover = colors.primary_hover;
    colors.button_primary_active = colors.primary_active;
    colors.button_secondary = colors.secondary;
    colors.button_secondary_foreground = colors.foreground;
    colors.button_secondary_hover = colors.secondary_hover;
    colors.button_secondary_active = colors.secondary_active;
    colors.ring = color(0x71717a, 0xa1a1aa);
    colors.caret = colors.foreground;
    colors.selection = color(0xd4d4d8, 0x45454e);
    colors.popover = colors.secondary;
    colors.popover_foreground = colors.foreground;
    colors.sidebar_foreground = colors.foreground;
    colors.sidebar_border = colors.border;
    colors.sidebar_accent = colors.accent;
    colors.sidebar_accent_foreground = colors.foreground;
    colors.title_bar = colors.background;
    colors.title_bar_border = colors.border;
    colors.list = colors.background;
    colors.list_hover = colors.secondary;
    colors.list_active = colors.accent;
    colors.list_active_border = colors.ring;
    colors.success = color(0x15803d, 0x4ade80);
    colors.warning = color(0xa15c00, 0xfbbf24);
    colors.progress_bar = colors.foreground;
    colors.scrollbar_thumb = color(0xc4c4ca, 0x45454e);
    colors.scrollbar_thumb_hover = color(0xa1a1aa, 0x65656f);
    colors
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_modes_ignore_the_system_and_system_tracks_it() {
        assert_eq!(
            Appearance::Dark.resolve(WindowAppearance::Light),
            ThemeMode::Dark
        );
        assert_eq!(
            Appearance::Light.resolve(WindowAppearance::Dark),
            ThemeMode::Light
        );
        assert_eq!(
            Appearance::System.resolve(WindowAppearance::VibrantDark),
            ThemeMode::Dark
        );
        assert_eq!(
            Appearance::System.resolve(WindowAppearance::Light),
            ThemeMode::Light
        );
    }

    #[test]
    fn preference_survives_restart_without_touching_the_queue() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("queue.json"), "original queue").unwrap();
        assert_eq!(Appearance::load(&root).unwrap(), Appearance::System);
        Appearance::Dark.save(&root).unwrap();
        assert_eq!(Appearance::load(&root).unwrap(), Appearance::Dark);
        assert_eq!(
            std::fs::read_to_string(root.join("queue.json")).unwrap(),
            "original queue"
        );
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn text_remains_readable_on_both_palettes() {
        let luminance = |color: Hsla| {
            let rgb = color.to_rgb();
            let linear = |value: f32| {
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.0722 * linear(rgb.b)
        };
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let colors = palette(mode);
            assert_eq!(colors.title_bar, colors.background);
            for background in [
                colors.background,
                colors.secondary,
                colors.sidebar,
                colors.muted,
            ] {
                for foreground in [colors.foreground, colors.muted_foreground] {
                    let a = luminance(foreground);
                    let b = luminance(background);
                    let contrast = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                    assert!(contrast >= 4.5, "{mode:?} text contrast was {contrast}");
                }
            }
        }
    }
}
