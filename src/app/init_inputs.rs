use super::*;
use std::path::Path;

pub(super) struct InitUiControls {
    pub(super) url_input: Entity<InputState>,
    pub(super) queue_search_input: Entity<InputState>,
    pub(super) completed_search_input: Entity<InputState>,
    pub(super) device_search_input: Entity<InputState>,
    pub(super) calibre_search_input: Entity<InputState>,
    pub(super) preset_search_input: Entity<InputState>,
    pub(super) title_bar_view: Entity<CachedTitleBarView>,
    pub(super) settings_header_view: Entity<CachedSettingsHeaderView>,
    pub(super) command_palette: CommandPaletteState,
    pub(super) reader_notes: ReaderNotesState,
    pub(super) online_search: OnlineSearchState,
    pub(super) zlib_session: ZlibSession,
    pub(super) zlib_domain_input: Entity<InputState>,
    pub(super) zlib_email_input: Entity<InputState>,
    pub(super) zlib_password_input: Entity<InputState>,
    pub(super) zlib_userid_input: Entity<InputState>,
    pub(super) zlib_userkey_input: Entity<InputState>,
    pub(super) kindle_model_select: Entity<SelectState<SearchableVec<SettingsKindleModelItem>>>,
    pub(super) subscriptions: Vec<Subscription>,
}

pub(super) fn build_init_ui_controls(
    root: &Path,
    settings: &Settings,
    window: &mut Window,
    cx: &mut Context<KindleThing>,
) -> InitUiControls {
    let url_input =
        cx.new(|cx| InputState::new(window, cx).placeholder("https://example.com/article"));
    let queue_search_input = cx.new(|cx| {
        InputState::new(window, cx).placeholder("Search queue by title, author, series, or preset…")
    });
    let completed_search_input =
        cx.new(|cx| InputState::new(window, cx).placeholder("Search completed books…"));
    let device_search_input =
        cx.new(|cx| InputState::new(window, cx).placeholder("Search books on Kindle…"));
    let calibre_search_input = cx
        .new(|cx| InputState::new(window, cx).placeholder("Search title, author, series, or tag…"));
    let preset_search_input =
        cx.new(|cx| InputState::new(window, cx).placeholder("Search presets…"));
    let title_bar_parent = cx.entity().downgrade();
    let title_bar_view = cx.new(|_| CachedTitleBarView::new(title_bar_parent.clone()));
    let settings_header_view = cx.new(|_| CachedSettingsHeaderView::new(title_bar_parent));
    let mut subscriptions = Vec::new();
    subscriptions.push(
        cx.subscribe_in(&url_input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_web_article_url(window, cx);
            }
        }),
    );
    subscriptions.push(
        cx.subscribe_in(&queue_search_input, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.focused_row_index = None;
                this.selection_anchor = None;
                this.queue_cache.invalidate();
                this.queue_scroll.scroll_to_list_top();
                cx.notify();
            }
        }),
    );
    subscriptions.push(cx.subscribe_in(
        &completed_search_input,
        window,
        |this, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.focused_row_index = None;
                this.selection_anchor = None;
                this.completed_cache.invalidate();
                this.completed_scroll.scroll_to_list_top();
                cx.notify();
            }
        },
    ));
    subscriptions.push(
        cx.subscribe_in(&device_search_input, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.focused_row_index = None;
                this.selection_anchor = None;
                this.device_cache.invalidate();
                this.device_scroll.scroll_to_list_top();
                cx.notify();
            }
        }),
    );
    subscriptions.push(
        cx.subscribe_in(&calibre_search_input, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.focused_row_index = None;
                this.selection_anchor = None;
                this.calibre_cache.invalidate();
                this.calibre_scroll.scroll_to_list_top();
                cx.notify();
            }
        }),
    );
    subscriptions.push(
        cx.subscribe_in(&preset_search_input, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.presets_cache.invalidate();
                this.presets_scroll.scroll_to_list_top();
                cx.notify();
            }
        }),
    );
    let command_palette = CommandPaletteState::new(window, cx);
    subscriptions.push(cx.subscribe_in(
        &command_palette.search_input,
        window,
        |this, _, event, window, cx| match event {
            InputEvent::Change => {
                this.command_palette.selected_index = 0;
                window_vlist::scroll_handle_to_top(&this.command_palette.scroll_handle);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                if this.command_palette.open {
                    let items = this.filtered_palette_items(cx);
                    if !items.is_empty() {
                        let idx = this.command_palette.clamped_selection(items.len());
                        let action = items[idx].action.clone();
                        this.execute_palette_action(action, window, cx);
                    }
                }
            }
            InputEvent::Focus | InputEvent::Blur => {}
        },
    ));
    let reader_notes = ReaderNotesState::new(window, cx);
    let online_search = OnlineSearchState::new(root, window, cx);
    let zlib_session = ZlibSession::load(root);
    let initial_zlib_domain = if !settings.zlib_domain.trim().is_empty() {
        settings.zlib_domain.clone()
    } else {
        zlib_session.domain.clone()
    };
    let initial_zlib_email = if !settings.zlib_email.trim().is_empty() {
        settings.zlib_email.clone()
    } else {
        zlib_session.email.clone()
    };
    let zlib_domain_input = cx.new(|cx| {
        let mut input = InputState::new(window, cx).placeholder("Auto-detect or https://z-lib.sk");
        if !initial_zlib_domain.is_empty() {
            input.set_value(initial_zlib_domain, window, cx);
        }
        input
    });
    let zlib_email_input = cx.new(|cx| {
        let mut input = InputState::new(window, cx).placeholder("Email address");
        if !initial_zlib_email.is_empty() {
            input.set_value(initial_zlib_email, window, cx);
        }
        input
    });
    let zlib_password_input = cx.new(|cx| {
        let mut input = InputState::new(window, cx).placeholder("Password");
        input.set_masked(true, window, cx);
        input
    });
    let zlib_userid_input = cx.new(|cx| {
        let mut input = InputState::new(window, cx).placeholder("remix_userid");
        if !zlib_session.user_id.is_empty() {
            input.set_value(zlib_session.user_id.clone(), window, cx);
        }
        input
    });
    let zlib_userkey_input = cx.new(|cx| {
        let mut input = InputState::new(window, cx).placeholder("remix_userkey");
        input.set_masked(true, window, cx);
        input
    });
    subscriptions.push(cx.subscribe_in(
        &online_search.search_input,
        window,
        |this, _, event, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_online_search(cx);
            }
        },
    ));
    subscriptions.push(
        cx.subscribe_in(&zlib_domain_input, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.save_zlib_domain(cx);
            }
        }),
    );
    subscriptions.push(cx.subscribe_in(
        &zlib_password_input,
        window,
        |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_zlib_login(window, cx);
            }
        },
    ));
    subscriptions.push(cx.subscribe_in(
        &zlib_userkey_input,
        window,
        |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_zlib_session_keys(window, cx);
            }
        },
    ));
    let initial_model_ix = KindleModel::all()
        .iter()
        .position(|&m| m == settings.kindle_model)
        .map(|row| IndexPath::default().row(row));
    let kindle_model_select = cx.new(|cx| {
        SelectState::new(
            SearchableVec::new(SettingsKindleModelItem::all()),
            initial_model_ix,
            window,
            cx,
        )
    });
    subscriptions.push(
        cx.subscribe_in(&kindle_model_select, window, |this, _, event, _, cx| {
            if let SelectEvent::Confirm(Some(model)) = event {
                this.set_kindle_model(*model, cx);
            }
        }),
    );
    subscriptions.push(cx.subscribe_in(
        &reader_notes.search_input,
        window,
        |this, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                window_vlist::scroll_handle_to_top(&this.reader_notes.scroll_handle);
                cx.notify();
            }
        },
    ));
    let theme_weak = cx.entity().downgrade();
    subscriptions.push(window.observe_window_appearance(move |window, cx| {
        let _ = theme_weak.update(cx, |this, cx| {
            appearance::apply_system(window, cx);
            this.title_bar_view.update(cx, |_, cx| cx.notify());
            this.settings_header_view.update(cx, |_, cx| cx.notify());
            cx.notify();
        });
    }));

    InitUiControls {
        url_input,
        queue_search_input,
        completed_search_input,
        device_search_input,
        calibre_search_input,
        preset_search_input,
        title_bar_view,
        settings_header_view,
        command_palette,
        reader_notes,
        online_search,
        zlib_session,
        zlib_domain_input,
        zlib_email_input,
        zlib_password_input,
        zlib_userid_input,
        zlib_userkey_input,
        kindle_model_select,
        subscriptions,
    }
}
