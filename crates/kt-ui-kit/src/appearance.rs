use gpui_kit::{
    Action, App, Hsla, Menu, MenuItem, SharedString, Window, WindowAppearance,
    component::{Theme, ThemeColor, ThemeMode, scroll::ScrollbarMode},
    px, rgb,
};

pub struct MenuActions {
    pub open_settings: Box<dyn Action>,
    pub open_command_palette: Box<dyn Action>,
    pub quit: Box<dyn Action>,
    pub open_books: Box<dyn Action>,
    pub paste_files: Box<dyn Action>,
    pub convert_all: Box<dyn Action>,
}

fn menu_action(name: &'static str, action: Box<dyn Action>) -> MenuItem {
    MenuItem::Action {
        name: SharedString::from(name),
        action,
        os_action: None,
        checked: false,
        disabled: false,
    }
}

pub fn resolve_system(system: WindowAppearance) -> ThemeMode {
    system.into()
}

pub fn setup_menus(cx: &mut App, actions: MenuActions) {
    cx.set_menus([
        Menu::new("Kindle Thing").items([
            menu_action("Settings…", actions.open_settings),
            menu_action("Command Palette…", actions.open_command_palette),
            MenuItem::separator(),
            menu_action("Quit Kindle Thing", actions.quit),
        ]),
        Menu::new("File").items([
            menu_action("Open Books…", actions.open_books),
            menu_action("Paste Files or URL", actions.paste_files),
            MenuItem::separator(),
            menu_action("Convert & Copy Queue", actions.convert_all),
        ]),
    ]);
}

pub fn apply_system(window: &mut Window, cx: &mut App) {
    let mode = resolve_system(window.appearance());
    Theme::change(mode, None, cx);
    Theme::update(cx, |theme| {
        theme.colors = palette(mode);
        theme.radius = px(7.);
        // Always show slim interactive scrollbars whenever a scroll container overflows
        // (gpui_base automatically hides the scrollbar whenever content fits the viewport).
        theme.scrollbar_mode = ScrollbarMode::Always;
        let mut hl = (*theme.highlight_theme).clone();
        hl.style.editor_background = Some(theme.colors.background);
        hl.style.editor_gutter_background = Some(theme.colors.background);
        hl.style.editor_active_line = None;
        theme.highlight_theme = std::sync::Arc::new(hl);
    });
    window.refresh();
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
    colors.switch = color(0xd4d4d8, 0x3f3f46);
    colors.switch_thumb = colors.background;
    colors.progress_bar = colors.foreground;
    colors.scrollbar_thumb = color(0xc4c4ca, 0x45454e);
    colors.scrollbar_thumb_hover = color(0xa1a1aa, 0x65656f);
    colors
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_system_appearance() {
        assert_eq!(
            resolve_system(WindowAppearance::VibrantDark),
            ThemeMode::Dark
        );
        assert_eq!(resolve_system(WindowAppearance::Dark), ThemeMode::Dark);
        assert_eq!(resolve_system(WindowAppearance::Light), ThemeMode::Light);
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
            0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.722 * linear(rgb.b)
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
