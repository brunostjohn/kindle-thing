pub const fn quit_keybinding() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "cmd-q"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "ctrl-q"
    }
}

pub const fn open_keybinding() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "cmd-o"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "ctrl-o"
    }
}

pub const fn settings_keybinding() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "cmd-,"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "ctrl-,"
    }
}

#[allow(dead_code)]
pub const fn command_palette_keybinding() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "cmd-k"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "ctrl-k"
    }
}

#[allow(dead_code)]
pub const fn search_keybinding() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "cmd-f"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "ctrl-f"
    }
}

#[allow(dead_code)]
pub const fn paste_keybinding() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "cmd-v"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "ctrl-v"
    }
}

#[allow(dead_code)]
pub const fn convert_keybinding() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "cmd-enter"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "ctrl-enter"
    }
}

#[allow(dead_code)]
pub const fn select_all_keybinding() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "cmd-a"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "ctrl-a"
    }
}
