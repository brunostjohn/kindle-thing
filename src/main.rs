#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod app;
mod appearance;
mod engine;
mod model;
mod platform;
mod settings;
mod updater;
mod updater_windows;

use gpui_kit::{component::TitleBar, *};
use std::path::PathBuf;

gpui_kit::actions!(
    kindle_thing,
    [
        Quit,
        OpenBooks,
        OpenSettings,
        OpenCommandPalette,
        FocusSearch,
        PasteFiles,
        ConvertAll,
        SelectAll,
        PreviewSelected,
        DeleteSelected,
        MoveSelectionUp,
        MoveSelectionDown,
        ScrollPageUp,
        ScrollPageDown,
        ScrollHome,
        ScrollEnd,
        EscapeAction,
    ]
);

fn main() {
    let imports: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();

    #[cfg(feature = "fake-ui")]
    let (root, incoming_tx, incoming_rx) = {
        let raw_root =
            std::env::temp_dir().join(format!("kindle-thing-fake-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&raw_root).expect("Unable to create fake UI sandbox directory");
        let root = raw_root
            .canonicalize()
            .map(platform::clean_path)
            .unwrap_or(raw_root);
        let (incoming_tx, incoming_rx) = async_channel::unbounded::<Vec<PathBuf>>();
        (root, incoming_tx, incoming_rx)
    };

    #[cfg(not(feature = "fake-ui"))]
    let (root, instance_lock, incoming_tx, incoming_rx, ipc_guard) = {
        let root = engine::app_data().expect("Unable to locate application data");
        std::fs::create_dir_all(&root).expect("Unable to create application data");
        let instance_lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("app.lock"))
            .expect("Unable to open app lock");
        if instance_lock.try_lock().is_err() {
            if !platform::notify_running_instance(&root, &imports) {
                eprintln!("Kindle Thing is already running. Use the existing window.");
            }
            return;
        }
        let (incoming_tx, incoming_rx) = async_channel::unbounded::<Vec<PathBuf>>();
        let ipc_guard = platform::start_instance_ipc(&root, incoming_tx.clone());
        (root, instance_lock, incoming_tx, incoming_rx, ipc_guard)
    };

    updater::cleanup_leftovers(&root);

    let application = gpui_kit::application().with_assets(gpui_kit::assets::AllAssets);
    application.on_open_urls(move |urls| {
        let paths: Vec<PathBuf> = urls
            .iter()
            .filter_map(|url| platform::file_url_to_path(url))
            .collect();
        let _ = incoming_tx.send_blocking(paths);
    });
    application.on_reopen(|cx| {
        cx.activate(true);
    });
    application.run(move |cx| {
        gpui_kit::init(cx);
        cx.bind_keys([
            KeyBinding::new(platform::quit_keybinding(), Quit, None),
            KeyBinding::new(platform::open_keybinding(), OpenBooks, None),
            KeyBinding::new(platform::settings_keybinding(), OpenSettings, None),
            KeyBinding::new(
                platform::command_palette_keybinding(),
                OpenCommandPalette,
                None,
            ),
            KeyBinding::new(platform::search_keybinding(), FocusSearch, None),
            KeyBinding::new(platform::convert_keybinding(), ConvertAll, None),
            KeyBinding::new(platform::paste_keybinding(), PasteFiles, Some("!Input")),
            KeyBinding::new(
                platform::select_all_keybinding(),
                SelectAll,
                Some("KindleThing && !Input"),
            ),
            KeyBinding::new("space", PreviewSelected, Some("KindleThing && !Input")),
            KeyBinding::new("backspace", DeleteSelected, Some("KindleThing && !Input")),
            KeyBinding::new("delete", DeleteSelected, Some("KindleThing && !Input")),
            KeyBinding::new("up", MoveSelectionUp, Some("KindleThing && !Input")),
            KeyBinding::new("down", MoveSelectionDown, Some("KindleThing && !Input")),
            KeyBinding::new("up", MoveSelectionUp, Some("CommandPalette")),
            KeyBinding::new("down", MoveSelectionDown, Some("CommandPalette")),
            KeyBinding::new("up", MoveSelectionUp, Some("MetadataModal")),
            KeyBinding::new("down", MoveSelectionDown, Some("MetadataModal")),
            KeyBinding::new("pageup", ScrollPageUp, Some("KindleThing && !Input")),
            KeyBinding::new("pagedown", ScrollPageDown, Some("KindleThing && !Input")),
            KeyBinding::new("home", ScrollHome, Some("KindleThing && !Input")),
            KeyBinding::new("end", ScrollEnd, Some("KindleThing && !Input")),
            KeyBinding::new("escape", EscapeAction, Some("KindleThing")),
        ]);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(960.), px(700.)), cx);
        #[cfg(feature = "fake-ui")]
        let window_title = "Kindle Thing · Fake UI Mode";
        #[cfg(not(feature = "fake-ui"))]
        let window_title = "Kindle Thing";
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(740.), px(560.))),
                titlebar: Some(TitlebarOptions {
                    title: Some(window_title.into()),
                    ..TitleBar::title_bar_options()
                }),
                ..TitleBar::window_options()
            },
            cx,
            move |window, cx| {
                cx.new(|cx| {
                    #[cfg(feature = "fake-ui")]
                    {
                        app::KindleThing::new(root, imports, incoming_rx, window, cx)
                    }
                    #[cfg(not(feature = "fake-ui"))]
                    {
                        app::KindleThing::new(
                            root,
                            imports,
                            incoming_rx,
                            instance_lock,
                            ipc_guard,
                            window,
                            cx,
                        )
                    }
                })
            },
        )
        .expect("Unable to open Kindle Thing");
        cx.activate(true);
    });
}
