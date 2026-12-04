#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod app;
mod appearance;
mod engine;
mod model;
mod platform;

use gpui_kit::{component::TitleBar, *};
use std::path::PathBuf;

gpui_kit::actions!(
    kindle_thing,
    [
        Quit,
        OpenBooks,
        UseSystemAppearance,
        UseLightAppearance,
        UseDarkAppearance
    ]
);

fn main() {
    let root = engine::app_data().expect("Unable to locate application data");
    std::fs::create_dir_all(&root).expect("Unable to create application data");
    let imports: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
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
        ]);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(1240.), px(800.)), cx);
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(980.), px(640.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Kindle Thing".into()),
                    ..TitleBar::title_bar_options()
                }),
                ..TitleBar::window_options()
            },
            cx,
            move |window, cx| {
                cx.new(|cx| {
                    app::KindleThing::new(
                        root,
                        imports,
                        incoming_rx,
                        instance_lock,
                        ipc_guard,
                        window,
                        cx,
                    )
                })
            },
        )
        .expect("Unable to open Kindle Thing");
        cx.activate(true);
    });
}
