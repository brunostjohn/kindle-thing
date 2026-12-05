use super::{
    KindleThing,
    actions::{AssignBookPresetAction, OpenNewPresetAction},
    components::{
        CachedBookCoverView, CachedWindowTitleBar, MutedText, ProgressMeter, SectionCard,
        SegmentedGroup, SettingRow,
    },
};
use crate::{
    appearance,
    model::{Book, Status, human_bytes},
    settings::{ComicPanelMode, SavedTypographyPreset},
};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
        native_menu::NativeMenu,
        switch::Switch,
    },
    prelude::FluentBuilder,
    *,
};
use std::{path::PathBuf, rc::Rc, time::Duration};

fn truncate_message(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

#[derive(Clone)]
pub struct BookDetailsSnapshot {
    pub book: Book,
    pub is_active: bool,
    pub any_active: bool,
    pub engine_ready: bool,
    pub default_panel_mode: ComicPanelMode,
    pub presets: Vec<SavedTypographyPreset>,
}

pub struct BookDetailsWindow {
    parent: WeakEntity<KindleThing>,
    pub book_id: String,
    snapshot: BookDetailsSnapshot,
    syncing_inputs: bool,
    metadata_dirty: bool,
    save_gen: u64,
    last_window_title: String,
    title_bar_view: Entity<CachedWindowTitleBar>,
    title_input: Entity<InputState>,
    author_input: Entity<InputState>,
    series_input: Entity<InputState>,
    series_index_input: Entity<InputState>,
    isbn_input: Entity<InputState>,
    asin_input: Entity<InputState>,
    cover_view: Entity<CachedBookCoverView>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

fn resolved_book_title(title: &str) -> String {
    if title.trim().is_empty() {
        "Book details".to_owned()
    } else {
        title.to_owned()
    }
}

impl BookDetailsWindow {
    pub fn new(
        parent: WeakEntity<KindleThing>,
        snapshot: BookDetailsSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        appearance::apply_system(window, cx);
        let book = &snapshot.book;
        let initial_title = resolved_book_title(&book.title);
        let weak_close_bar = cx.entity().downgrade();
        let title_bar_view = cx.new(|_| {
            CachedWindowTitleBar::new(
                initial_title.clone(),
                Some(Rc::new(move |window, cx| {
                    let _ = weak_close_bar.update(cx, |this, cx| {
                        this.flush_on_close(window, cx);
                        this.cover_view.update(cx, |v, cx| v.clear(cx));
                    });
                    window.remove_window();
                })),
            )
        });

        let title_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Book title");
            s.set_value(book.title.clone(), window, cx);
            s
        });
        let author_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Author (optional)");
            s.set_value(book.author.clone(), window, cx);
            s
        });
        let series_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Series name (optional)");
            s.set_value(book.series.clone(), window, cx);
            s
        });
        let series_index_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Vol #");
            s.set_value(book.series_index.clone(), window, cx);
            s
        });
        let isbn_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("ISBN-13 or ISBN-10");
            s.set_value(book.isbn.clone(), window, cx);
            s
        });
        let asin_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("B0… or Amazon URL");
            s.set_value(book.asin.clone(), window, cx);
            s
        });

        let cover_view = cx.new(|cx| {
            let mut v = CachedBookCoverView::new();
            v.set_cover(book.cover.clone(), cx);
            v
        });

        let mut subscriptions: Vec<Subscription> = [
            &title_input,
            &author_input,
            &series_input,
            &series_index_input,
            &isbn_input,
            &asin_input,
        ]
        .into_iter()
        .map(|input| {
            cx.subscribe_in(input, window, |this, _, event, window, cx| {
                if this.syncing_inputs {
                    return;
                }
                match event {
                    InputEvent::Change => this.save_metadata(false, window, cx),
                    InputEvent::Blur | InputEvent::PressEnter { .. } => {
                        this.save_metadata(true, window, cx)
                    }
                    InputEvent::Focus => {}
                }
            })
        })
        .collect();

        let weak_theme = cx.entity().downgrade();
        subscriptions.push(window.observe_window_appearance(move |window, cx| {
            let _ = weak_theme.update(cx, |this, cx| {
                appearance::apply_system(window, cx);
                this.title_bar_view.update(cx, |_, cx| cx.notify());
                this.cover_view.update(cx, |_, cx| cx.notify());
                cx.notify();
            });
        }));

        let weak_close = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            let _ = weak_close.update(cx, |this, cx| {
                this.flush_on_close(window, cx);
                this.cover_view.update(cx, |v, cx| v.clear(cx));
            });
            true
        });

        let focus = cx.focus_handle();
        focus.focus(window, cx);

        Self {
            parent,
            book_id: snapshot.book.id.clone(),
            snapshot,
            syncing_inputs: false,
            metadata_dirty: false,
            save_gen: 0,
            last_window_title: initial_title,
            title_bar_view,
            title_input,
            author_input,
            series_input,
            series_index_input,
            isbn_input,
            asin_input,
            cover_view,
            focus,
            _subscriptions: subscriptions,
        }
    }

    fn sync_window_title(&mut self, title: &str, window: &mut Window, cx: &mut Context<Self>) {
        let resolved = resolved_book_title(title);
        if self.last_window_title != resolved {
            self.last_window_title = resolved.clone();
            self.title_bar_view
                .update(cx, |bar, cx| bar.set_title(resolved.clone(), cx));
            window.set_window_title(&resolved);
        }
    }

    pub fn load_book(
        &mut self,
        snapshot: BookDetailsSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.book_id != snapshot.book.id {
            self.flush_on_close(window, cx);
            self.book_id = snapshot.book.id.clone();
            self.metadata_dirty = false;
        }
        self.snapshot = snapshot;
        let book = self.snapshot.book.clone();
        self.sync_fields_from_book(&book, window, cx);
        self.sync_window_title(&book.title, window, cx);
        cx.notify();
    }

    pub fn sync_from_parent(
        &mut self,
        snapshot: Option<BookDetailsSnapshot>,
        sync_inputs: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(snapshot) = snapshot else {
            self.metadata_dirty = false;
            self.cover_view.update(cx, |v, cx| v.clear(cx));
            window.remove_window();
            return;
        };
        self.snapshot = snapshot;
        let book = self.snapshot.book.clone();
        self.cover_view
            .update(cx, |v, cx| v.set_cover(book.cover.clone(), cx));
        if sync_inputs {
            self.sync_fields_from_book(&book, window, cx);
        }
        self.sync_window_title(&book.title, window, cx);
        cx.notify();
    }

    pub fn sync_lookup_fields(
        &mut self,
        snapshot: Option<BookDetailsSnapshot>,
        author: Option<String>,
        isbn: Option<String>,
        asin: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(snap) = snapshot {
            self.snapshot = snap;
        }
        self.syncing_inputs = true;
        if let Some(val) = author {
            self.author_input
                .update(cx, |input, cx| input.set_value(val, window, cx));
        }
        if let Some(val) = isbn {
            self.isbn_input
                .update(cx, |input, cx| input.set_value(val, window, cx));
        }
        if let Some(val) = asin {
            self.asin_input
                .update(cx, |input, cx| input.set_value(val, window, cx));
        }
        self.syncing_inputs = false;
        cx.notify();
    }

    fn sync_fields_from_book(&mut self, book: &Book, window: &mut Window, cx: &mut Context<Self>) {
        self.syncing_inputs = true;
        self.title_input
            .update(cx, |i, cx| i.set_value(book.title.clone(), window, cx));
        self.author_input
            .update(cx, |i, cx| i.set_value(book.author.clone(), window, cx));
        self.series_input
            .update(cx, |i, cx| i.set_value(book.series.clone(), window, cx));
        self.series_index_input.update(cx, |i, cx| {
            i.set_value(book.series_index.clone(), window, cx)
        });
        self.isbn_input
            .update(cx, |i, cx| i.set_value(book.isbn.clone(), window, cx));
        self.asin_input
            .update(cx, |i, cx| i.set_value(book.asin.clone(), window, cx));
        self.syncing_inputs = false;
        self.cover_view
            .update(cx, |v, cx| v.set_cover(book.cover.clone(), cx));
    }

    pub(super) fn flush_on_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.metadata_dirty {
            self.save_metadata(true, window, cx);
        }
    }

    fn save_metadata(&mut self, persist_now: bool, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.title_input.read(cx).value().to_string();
        let author = self.author_input.read(cx).value().to_string();
        let series = self.series_input.read(cx).value().to_string();
        let series_index = self.series_index_input.read(cx).value().to_string();
        let mut isbn = self.isbn_input.read(cx).value().to_string();
        let mut asin = self.asin_input.read(cx).value().to_string();

        if persist_now {
            self.syncing_inputs = true;
            if let Some(norm_isbn) = crate::engine::metadata::normalize_isbn(&isbn)
                && norm_isbn != isbn
            {
                isbn = norm_isbn.clone();
                self.isbn_input
                    .update(cx, |input, cx| input.set_value(norm_isbn, window, cx));
            }
            if let Some(norm_asin) = crate::engine::metadata::normalize_asin(&asin)
                && norm_asin != asin
            {
                asin = norm_asin.clone();
                self.asin_input
                    .update(cx, |input, cx| input.set_value(norm_asin, window, cx));
            }
            self.syncing_inputs = false;
        }

        let prev_has_isbn = !self.snapshot.book.isbn.trim().is_empty();
        let prev_is_ebok = self.snapshot.book.is_ebok();

        // Keep local snapshot fields up to date immediately so derived UI
        // (EBOK badge, Fetch cover button, Amazon link) updates without reading parent.
        self.snapshot.book.title = title.clone();
        self.snapshot.book.author = author.clone();
        self.snapshot.book.series = series.clone();
        self.snapshot.book.series_index = series_index.clone();
        self.snapshot.book.isbn = isbn.clone();
        self.snapshot.book.asin = asin.clone();

        let next_has_isbn = !self.snapshot.book.isbn.trim().is_empty();
        let next_is_ebok = self.snapshot.book.is_ebok();

        self.sync_window_title(&title, window, cx);
        self.save_gen = self.save_gen.wrapping_add(1);
        let save_gen = self.save_gen;

        if persist_now {
            let book_id = self.book_id.clone();
            let _ = self.parent.update(cx, |app, cx| {
                app.apply_book_metadata_edit(
                    &book_id,
                    title,
                    author,
                    series,
                    series_index,
                    isbn,
                    asin,
                    true,
                    cx,
                );
            });
            self.metadata_dirty = false;
            cx.notify();
        } else {
            self.metadata_dirty = true;
            // Debounce syncing to parent KindleThing while typing so keystrokes stay
            // locked at 120fps without redrawing both windows on every character.
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(180))
                    .await;
                let _ = this.update(cx, |win, cx| {
                    if win.save_gen != save_gen || !win.metadata_dirty {
                        return;
                    }
                    let book = &win.snapshot.book;
                    let book_id = win.book_id.clone();
                    let title = book.title.clone();
                    let author = book.author.clone();
                    let series = book.series.clone();
                    let series_index = book.series_index.clone();
                    let isbn = book.isbn.clone();
                    let asin = book.asin.clone();
                    let _ = win.parent.update(cx, |app, cx| {
                        app.apply_book_metadata_edit(
                            &book_id,
                            title,
                            author,
                            series,
                            series_index,
                            isbn,
                            asin,
                            false,
                            cx,
                        );
                    });
                });
            })
            .detach();
            // Only re-render BookDetailsWindow itself when derived controls change;
            // InputState already paints typed characters on its own entity.
            if prev_has_isbn != next_has_isbn || prev_is_ebok != next_is_ebok {
                cx.notify();
            }
        }
    }

    fn show_preset_menu(
        &self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        let book_id = self.book_id.clone();
        let current_preset_id = self.snapshot.book.typography_preset_id.as_deref();
        let mut menu = NativeMenu::new().menu_with_check(
            "None (Publisher defaults)",
            current_preset_id.is_none(),
            Box::new(AssignBookPresetAction {
                book_id: book_id.clone(),
                preset_id: None,
            }),
        );
        if !self.snapshot.presets.is_empty() {
            menu = menu.separator();
            for preset in &self.snapshot.presets {
                let checked = current_preset_id == Some(preset.id.as_str());
                menu = menu.menu_with_check(
                    preset.name.clone(),
                    checked,
                    Box::new(AssignBookPresetAction {
                        book_id: book_id.clone(),
                        preset_id: Some(preset.id.clone()),
                    }),
                );
            }
        }
        menu = menu.separator().menu_with_icon(
            "New preset…",
            Icon::new(I::Plus),
            Box::new(OpenNewPresetAction {
                assign_to_book_id: Some(book_id),
            }),
        );
        menu.show(position, window, cx);
    }
}

impl Render for BookDetailsWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let snap = &self.snapshot;
        let book = &snap.book;
        let is_active = snap.is_active;
        let any_active = snap.any_active;
        let engine_ready = snap.engine_ready;
        let default_panel_mode = snap.default_panel_mode;

        let editable = book.editable() && !is_active;
        let book_id = book.id.clone();
        let source = book.source.clone();
        let comic = book.kind == "comic";
        let is_ebok = book.is_ebok();
        let lookup_pending = book.lookup_pending;
        let assigned_preset = book
            .typography_preset_id
            .as_deref()
            .and_then(|pid| snap.presets.iter().find(|p| p.id == pid));

        let field_label = |text: &'static str| {
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.muted_foreground)
                .child(text)
        };

        type PillAction = Box<dyn Fn(&mut BookDetailsWindow, &mut Context<BookDetailsWindow>)>;
        let pill = |id: &'static str, label: &'static str, selected: bool, on_click: PillAction| {
            div()
                .id(id)
                .h(px(26.))
                .px_2p5()
                .rounded(px(5.))
                .flex()
                .items_center()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .when(editable, |el| el.cursor_pointer())
                .when(!editable, |el| el.opacity(0.6))
                .when(selected, |el| {
                    el.bg(colors.background).text_color(colors.foreground)
                })
                .when(!selected, |el| {
                    el.text_color(colors.muted_foreground).when(editable, |h| {
                        h.hover(move |s| s.text_color(colors.foreground))
                    })
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if editable {
                        on_click(this, cx);
                    }
                }))
                .child(label)
        };

        let id_retry = book_id.clone();
        let id_requeue = book_id.clone();
        let id_remove = book_id.clone();
        let src_for_reveal = source;

        let status_summary = if book.output_bytes > 0 {
            format!(
                "{} · {}",
                book.status.label(),
                human_bytes(book.output_bytes)
            )
        } else {
            book.status.label().to_owned()
        };

        div()
            .id("book-details-window")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.background)
            .text_color(colors.foreground)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key.as_str() == "escape" {
                    this.flush_on_close(window, cx);
                    this.cover_view.update(cx, |v, cx| v.clear(cx));
                    window.remove_window();
                }
            }))
            .on_action(
                cx.listener(|this, action: &AssignBookPresetAction, _, cx| {
                    let book_id = action.book_id.clone();
                    let preset_id = action.preset_id.clone();
                    this.snapshot.book.typography_preset_id = preset_id.clone();
                    let _ = this.parent.update(cx, |app, cx| {
                        app.assign_book_typography_preset(&book_id, preset_id, cx);
                    });
                    cx.notify();
                }),
            )
            .on_action(cx.listener(|this, action: &OpenNewPresetAction, _, cx| {
                let assign = action.assign_to_book_id.clone();
                let _ = this.parent.update(cx, |app, cx| {
                    app.open_preset_editor_window(None, assign, cx);
                });
            }))
            .child(
                self.title_bar_view
                    .clone()
                    .cached(CachedWindowTitleBar::cache_style()),
            )
            .child(
                div()
                    .id("book-details-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_6()
                    .py_5()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap_5()
                            .when(
                                book.status.active() && book.status != Status::Inspecting,
                                |body| {
                                    let pct = (book.progress.clamp(0.0, 1.0) * 100.0).round() as u32;
                                    body.child(
                                        div()
                                            .rounded_lg()
                                            .border_1()
                                            .border_color(colors.border)
                                            .bg(colors.secondary)
                                            .p_3p5()
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(colors.muted_foreground)
                                                            .child(if book.message.is_empty() {
                                                                book.status.label().to_owned()
                                                            } else {
                                                                book.message.clone()
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(colors.foreground)
                                                            .child(format!("{pct}%")),
                                                    ),
                                            )
                                            .child(ProgressMeter::new(book.progress, px(5.))),
                                    )
                                },
                            )
                            .when(book.status == Status::Failed && !book.message.is_empty(), |body| {
                                body.child(
                                    div()
                                        .rounded_lg()
                                        .border_1()
                                        .border_color(colors.border)
                                        .bg(colors.secondary)
                                        .p_3p5()
                                        .flex()
                                        .items_start()
                                        .justify_between()
                                        .gap_3()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .items_start()
                                                .gap_2()
                                                .child(
                                                    Icon::new(I::CircleAlert)
                                                        .size_4()
                                                        .mt_0p5()
                                                        .text_color(colors.warning),
                                                )
                                                .child(
                                                    div()
                                                        .text_sm()
                                                        .text_color(colors.warning)
                                                        .child(truncate_message(
                                                            &book.message,
                                                            320,
                                                        )),
                                                ),
                                        )
                                        .child(
                                            Button::new("book-win-logs")
                                                .outline()
                                                .small()
                                                .label("Logs")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    let _ = this.parent.update(cx, |app, _| {
                                                        app.reveal_logs();
                                                    });
                                                })),
                                        ),
                                )
                            })
                            .child(SectionCard::new(
                                "Metadata",
                                div()
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(colors.border)
                                    .bg(colors.background)
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .p_4()
                                            .flex()
                                            .items_center()
                                            .gap_5()
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .min_w(px(136.))
                                                    .flex()
                                                    .flex_col()
                                                    .items_center()
                                                    .justify_center()
                                                    .gap_2p5()
                                                    .child(
                                                        div()
                                                            .id("book-win-cover-box")
                                                            .rounded_md()
                                                            .border_1()
                                                            .border_color(colors.border)
                                                            .overflow_hidden()
                                                            .when(editable, |el| {
                                                                let id = book_id.clone();
                                                                el.cursor_pointer()
                                                                    .hover(move |s| {
                                                                        s.border_color(colors.ring)
                                                                    })
                                                                    .on_click(cx.listener(
                                                                        move |this,
                                                                              _,
                                                                              window,
                                                                              cx| {
                                                                            let id = id.clone();
                                                                            let _ = this.parent.update(
                                                                                cx,
                                                                                |app, cx| {
                                                                                    app.pick_custom_cover_for_book(
                                                                                        id, window, cx,
                                                                                    );
                                                                                },
                                                                            );
                                                                        },
                                                                    ))
                                                            })
                                                            .child(self.cover_view.clone().cached(
                                                                CachedBookCoverView::cache_style(),
                                                            )),
                                                    )
                                                    .when(editable, |view| {
                                                        let has_isbn = !book.isbn.trim().is_empty();
                                                        let has_custom = book.custom_cover.is_some();
                                                        let id_pick = book_id.clone();
                                                        let id_fetch = book_id.clone();
                                                        let id_reset = book_id.clone();
                                                        view.child(
                                                            div()
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .gap_1p5()
                                                                .child(
                                                                    Button::new(
                                                                        "book-win-pick-cover",
                                                                    )
                                                                    .outline()
                                                                    .small()
                                                                    .label("Replace")
                                                                    .tooltip(
                                                                        "Choose custom cover image",
                                                                    )
                                                                    .on_click(cx.listener(
                                                                        move |this,
                                                                              _,
                                                                              window,
                                                                              cx| {
                                                                            let id =
                                                                                id_pick.clone();
                                                                            let _ = this.parent.update(
                                                                                cx,
                                                                                |app, cx| {
                                                                                    app.pick_custom_cover_for_book(
                                                                                        id, window, cx,
                                                                                    );
                                                                                },
                                                                            );
                                                                        },
                                                                    )),
                                                                )
                                                                .when(has_isbn, |row| {
                                                                    row.child(
                                                                        Button::new(
                                                                            "book-win-fetch-cover",
                                                                        )
                                                                        .outline()
                                                                        .small()
                                                                        .label("Fetch")
                                                                        .tooltip(
                                                                            "Download cover from Open Library",
                                                                        )
                                                                        .disabled(!engine_ready)
                                                                        .on_click(cx.listener(
                                                                            move |this,
                                                                                  _,
                                                                                  _,
                                                                                  cx| {
                                                                                let id =
                                                                                    id_fetch.clone();
                                                                                let _ = this.parent.update(
                                                                                    cx,
                                                                                    |app, cx| {
                                                                                        app.fetch_open_library_cover_for_book(
                                                                                            &id, cx,
                                                                                        );
                                                                                    },
                                                                                );
                                                                            },
                                                                        )),
                                                                    )
                                                                })
                                                                .when(has_custom, |row| {
                                                                    row.child(
                                                                        Button::new(
                                                                            "book-win-reset-cover",
                                                                        )
                                                                        .ghost()
                                                                        .small()
                                                                        .icon(I::X)
                                                                        .tooltip(
                                                                            "Reset custom cover",
                                                                        )
                                                                        .on_click(cx.listener(
                                                                            move |this,
                                                                                  _,
                                                                                  _,
                                                                                  cx| {
                                                                                let id =
                                                                                    id_reset.clone();
                                                                                let _ = this.parent.update(
                                                                                    cx,
                                                                                    |app, cx| {
                                                                                        app.clear_custom_cover_for_book(
                                                                                            &id, cx,
                                                                                        );
                                                                                    },
                                                                                );
                                                                            },
                                                                        )),
                                                                    )
                                                                }),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .flex()
                                                    .flex_col()
                                                    .gap_3()
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .flex_col()
                                                            .gap_1()
                                                            .child(field_label("Title"))
                                                            .child(if editable {
                                                                Input::new(&self.title_input)
                                                                    .into_any_element()
                                                            } else {
                                                                div()
                                                                    .text_sm()
                                                                    .child(book.title.clone())
                                                                    .into_any_element()
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .flex_col()
                                                            .gap_1()
                                                            .child(field_label("Author"))
                                                            .child(if editable {
                                                                Input::new(&self.author_input)
                                                                    .into_any_element()
                                                            } else {
                                                                div()
                                                                    .text_sm()
                                                                    .child(if book.author.is_empty()
                                                                    {
                                                                        "—".into()
                                                                    } else {
                                                                        book.author.clone()
                                                                    })
                                                                    .into_any_element()
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .gap_3()
                                                            .child(
                                                                div()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .flex()
                                                                    .flex_col()
                                                                    .gap_1()
                                                                    .child(field_label("Series"))
                                                                    .child(if editable {
                                                                        Input::new(
                                                                            &self.series_input,
                                                                        )
                                                                        .into_any_element()
                                                                    } else {
                                                                        div()
                                                                            .text_sm()
                                                                            .child(
                                                                                if book
                                                                                    .series
                                                                                    .is_empty()
                                                                                {
                                                                                    "—".into()
                                                                                } else {
                                                                                    book.series
                                                                                        .clone()
                                                                                },
                                                                            )
                                                                            .into_any_element()
                                                                    }),
                                                            )
                                                            .child(
                                                                div()
                                                                    .w(px(76.))
                                                                    .flex_shrink_0()
                                                                    .flex()
                                                                    .flex_col()
                                                                    .gap_1()
                                                                    .child(field_label("Vol #"))
                                                                    .child(if editable {
                                                                        Input::new(
                                                                            &self.series_index_input,
                                                                        )
                                                                        .into_any_element()
                                                                    } else {
                                                                        div()
                                                                            .text_sm()
                                                                            .child(
                                                                                if book
                                                                                    .series_index
                                                                                    .is_empty()
                                                                                {
                                                                                    "—".into()
                                                                                } else {
                                                                                    book.series_index
                                                                                        .clone()
                                                                                },
                                                                            )
                                                                            .into_any_element()
                                                                    }),
                                                            ),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .border_t_1()
                                            .border_color(colors.border)
                                            .p_4()
                                            .flex()
                                            .flex_col()
                                            .gap_3()
                                            .child(
                                                div()
                                                    .flex()
                                                    .gap_3()
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .flex()
                                                            .flex_col()
                                                            .gap_1()
                                                            .child(field_label("ISBN"))
                                                            .child(if editable {
                                                                Input::new(&self.isbn_input)
                                                                    .into_any_element()
                                                            } else {
                                                                div()
                                                                    .text_sm()
                                                                    .child(if book.isbn.is_empty() {
                                                                        "—".into()
                                                                    } else {
                                                                        book.isbn.clone()
                                                                    })
                                                                    .into_any_element()
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .flex()
                                                            .flex_col()
                                                            .gap_1()
                                                            .child(
                                                                div()
                                                                    .flex()
                                                                    .items_center()
                                                                    .justify_between()
                                                                    .gap_2()
                                                                    .child(field_label("ASIN"))
                                                                    .child(
                                                                        div()
                                                                            .text_xs()
                                                                            .text_color(
                                                                                if is_ebok
                                                                                    && !lookup_pending
                                                                                {
                                                                                    colors.success
                                                                                } else {
                                                                                    colors.muted_foreground
                                                                                },
                                                                            )
                                                                            .child(if lookup_pending {
                                                                                "Looking up…"
                                                                            } else if is_ebok {
                                                                                "Book · EBOK"
                                                                            } else {
                                                                                "Doc · PDOC"
                                                                            }),
                                                                    ),
                                                            )
                                                            .child(if editable {
                                                                Input::new(&self.asin_input)
                                                                    .into_any_element()
                                                            } else {
                                                                div()
                                                                    .text_sm()
                                                                    .child(if book.asin.is_empty() {
                                                                        "—".into()
                                                                    } else {
                                                                        book.asin.clone()
                                                                    })
                                                                    .into_any_element()
                                                            }),
                                                    ),
                                            )
                                            .when(editable, |sec| {
                                                let id_lookup = book_id.clone();
                                                sec.child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap_2()
                                                        .child(
                                                            Button::new("book-win-lookup")
                                                                .outline()
                                                                .small()
                                                                .label(if lookup_pending {
                                                                    "Looking up…"
                                                                } else {
                                                                    "Look up"
                                                                })
                                                                .disabled(
                                                                    lookup_pending || !engine_ready,
                                                                )
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        let id = id_lookup.clone();
                                                                        let _ = this.parent.update(
                                                                            cx,
                                                                            |app, cx| {
                                                                                app.lookup_book_metadata(
                                                                                    &id, cx,
                                                                                );
                                                                            },
                                                                        );
                                                                    },
                                                                )),
                                                        )
                                                        .child(
                                                            Button::new("book-win-amazon")
                                                                .ghost()
                                                                .small()
                                                                .label("Find on Amazon")
                                                                .on_click(cx.listener(
                                                                    |this, _, _, _| {
                                                                        let b = &this.snapshot.book;
                                                                        let url = crate::engine::metadata::amazon_search_url(
                                                                            &b.title,
                                                                            &b.author,
                                                                            &b.isbn,
                                                                        );
                                                                        crate::platform::open_url(
                                                                            &url,
                                                                        );
                                                                    },
                                                                )),
                                                        ),
                                                )
                                            }),
                                    ),
                            ))
                            .when(!comic, |body| {
                                let preset_label = assigned_preset
                                    .map(|p| p.name.clone())
                                    .unwrap_or_else(|| "None (Publisher defaults)".to_owned());
                                let preset_summary = assigned_preset
                                    .map(SavedTypographyPreset::summary)
                                    .unwrap_or_else(|| {
                                        "Preserves the book's original stylesheet unchanged."
                                            .to_owned()
                                    });
                                let edit_preset_id = assigned_preset.map(|p| p.id.clone());
                                let book_id_for_new = book_id.clone();
                                body.child(SectionCard::new(
                                    "Reading preset",
                                    div()
                                        .rounded_lg()
                                        .border_1()
                                        .border_color(colors.border)
                                        .bg(colors.background)
                                        .p_4()
                                        .flex()
                                        .flex_col()
                                        .gap_2()
                                        .when(editable, |col| {
                                            col.child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .id("book-win-preset-select")
                                                            .flex_1()
                                                            .min_w_0()
                                                            .h_8()
                                                            .px_3()
                                                            .rounded(cx.theme().radius)
                                                            .border_1()
                                                            .border_color(colors.border)
                                                            .bg(colors.background)
                                                            .cursor_pointer()
                                                            .hover(move |s| {
                                                                s.bg(colors.secondary_hover)
                                                            })
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .gap_2()
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(
                                                                    |this,
                                                                     ev: &MouseDownEvent,
                                                                     window,
                                                                     cx| {
                                                                        this.show_preset_menu(
                                                                            ev.position,
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    },
                                                                ),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_sm()
                                                                    .truncate()
                                                                    .child(preset_label.clone()),
                                                            )
                                                            .child(
                                                                Icon::new(I::ChevronDown)
                                                                    .size_4()
                                                                    .text_color(
                                                                        colors.muted_foreground,
                                                                    ),
                                                            ),
                                                    )
                                                    .when_some(edit_preset_id, |row, pid| {
                                                        row.child(
                                                            Button::new("book-win-edit-preset")
                                                                .outline()
                                                                .icon(I::Pencil)
                                                                .label("Edit")
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        let pid = pid.clone();
                                                                        let _ = this.parent.update(
                                                                            cx,
                                                                            |app, cx| {
                                                                                app.open_preset_editor_window(
                                                                                    Some(pid),
                                                                                    None,
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        );
                                                                    },
                                                                )),
                                                        )
                                                    })
                                                    .when(assigned_preset.is_none(), |row| {
                                                        row.child(
                                                            Button::new("book-win-create-preset")
                                                                .outline()
                                                                .icon(I::Plus)
                                                                .label("New preset")
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        let bid =
                                                                            book_id_for_new.clone();
                                                                        let _ = this.parent.update(
                                                                            cx,
                                                                            |app, cx| {
                                                                                app.open_preset_editor_window(
                                                                                    None,
                                                                                    Some(bid),
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        );
                                                                    },
                                                                )),
                                                        )
                                                    }),
                                            )
                                            .child(MutedText::new(preset_summary))
                                        })
                                        .when(!editable, |col| {
                                            col.child(
                                                div().text_sm().child(
                                                    assigned_preset
                                                        .as_ref()
                                                        .map(|p| p.name.clone())
                                                        .unwrap_or_else(|| {
                                                            "None (Publisher defaults)".to_owned()
                                                        }),
                                                ),
                                            )
                                            .when(book.status == Status::Complete, |c| {
                                                c.child(MutedText::new(
                                                    "Queue again to change metadata or assign a different preset.",
                                                ))
                                            })
                                        }),
                                ))
                            })
                            .when(comic, |body| {
                                let id_rtl = book_id.clone();
                                let id_ltr = book_id.clone();
                                let id_pv = book_id.clone();
                                let id_pg = book_id.clone();
                                let id_po = book_id.clone();
                                let id_comp = book_id.clone();
                                let id_prev = book_id.clone();
                                let effective_panel = book.panel_mode.unwrap_or(default_panel_mode);

                                let dir_pills = [
                                    pill(
                                        "book-win-rtl",
                                        "Right to left",
                                        book.direction == "rtl",
                                        Box::new(move |this, cx| {
                                            this.snapshot.book.direction = "rtl".into();
                                            let id = id_rtl.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.set_book_direction(&id, "rtl", cx);
                                            });
                                            cx.notify();
                                        }),
                                    ),
                                    pill(
                                        "book-win-ltr",
                                        "Left to right",
                                        book.direction == "ltr",
                                        Box::new(move |this, cx| {
                                            this.snapshot.book.direction = "ltr".into();
                                            let id = id_ltr.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.set_book_direction(&id, "ltr", cx);
                                            });
                                            cx.notify();
                                        }),
                                    ),
                                ];

                                let panel_pills = [
                                    pill(
                                        "book-win-panel-virtual",
                                        "Virtual",
                                        effective_panel == ComicPanelMode::VirtualPanels,
                                        Box::new(move |this, cx| {
                                            this.snapshot.book.panel_mode =
                                                Some(ComicPanelMode::VirtualPanels);
                                            let id = id_pv.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.set_book_panel_mode_for(
                                                    &id,
                                                    ComicPanelMode::VirtualPanels,
                                                    cx,
                                                );
                                            });
                                            cx.notify();
                                        }),
                                    ),
                                    pill(
                                        "book-win-panel-guided",
                                        "Guided",
                                        effective_panel == ComicPanelMode::GuidedView,
                                        Box::new(move |this, cx| {
                                            this.snapshot.book.panel_mode =
                                                Some(ComicPanelMode::GuidedView);
                                            let id = id_pg.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.set_book_panel_mode_for(
                                                    &id,
                                                    ComicPanelMode::GuidedView,
                                                    cx,
                                                );
                                            });
                                            cx.notify();
                                        }),
                                    ),
                                    pill(
                                        "book-win-panel-off",
                                        "Off",
                                        effective_panel == ComicPanelMode::Off,
                                        Box::new(move |this, cx| {
                                            this.snapshot.book.panel_mode =
                                                Some(ComicPanelMode::Off);
                                            let id = id_po.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.set_book_panel_mode_for(
                                                    &id,
                                                    ComicPanelMode::Off,
                                                    cx,
                                                );
                                            });
                                            cx.notify();
                                        }),
                                    ),
                                ];

                                body.child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_2()
                                        .child(SectionCard::new(
                                            "Comic options",
                                            div()
                                                .rounded_lg()
                                                .border_1()
                                                .border_color(colors.border)
                                                .bg(colors.background)
                                                .flex()
                                                .flex_col()
                                                .child(SettingRow::new(
                                                    "Reading direction",
                                                    "Page turn order on Kindle",
                                                    SegmentedGroup::new(dir_pills),
                                                ))
                                                .child(SettingRow::new(
                                                    "Panel view",
                                                    "How panels advance when tapping",
                                                    SegmentedGroup::new(panel_pills),
                                                ))
                                                .child(SettingRow::new(
                                                    "Smart compression",
                                                    "Optimize images for smaller files while keeping art sharp",
                                                    Switch::new("book-win-compression")
                                                        .checked(book.compress)
                                                        .disabled(!editable)
                                                        .color(colors.primary)
                                                        .accessibility_label("Smart compression")
                                                        .on_change(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.snapshot.book.compress =
                                                                    !this.snapshot.book.compress;
                                                                let id = id_comp.clone();
                                                                let _ = this.parent.update(
                                                                    cx,
                                                                    |app, cx| {
                                                                        app.toggle_book_compression(
                                                                            &id, cx,
                                                                        );
                                                                    },
                                                                );
                                                                cx.notify();
                                                            },
                                                        )),
                                                ))
                                                .child(
                                                    SettingRow::new(
                                                        "Page & panel preview",
                                                        "Inspect cropped pages and Guided View panels",
                                                        Button::new("book-win-preview")
                                                            .outline()
                                                            .small()
                                                            .icon(I::Eye)
                                                            .label("Preview")
                                                            .disabled(!engine_ready)
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    let id = id_prev.clone();
                                                                    let _ = this.parent.update(
                                                                        cx,
                                                                        |app, cx| {
                                                                            app.open_comic_preview_window_for(&id, cx);
                                                                        },
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                    .last(),
                                                ),
                                        ))
                                        .child(
                                            div()
                                                .px_1()
                                                .text_xs()
                                                .text_color(colors.muted_foreground)
                                                .child("Reading presets apply to reflowable text books (EPUB, MOBI, PDF, etc.)."),
                                        ),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .px_6()
                    .py_3()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(colors.border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Icon::new(match book.status {
                                    Status::Complete => I::CircleCheck,
                                    Status::Failed => I::CircleAlert,
                                    _ => I::Info,
                                })
                                .size_4()
                                .text_color(match book.status {
                                    Status::Complete => colors.success,
                                    Status::Failed => colors.warning,
                                    _ => colors.muted_foreground,
                                }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.muted_foreground)
                                    .child(status_summary),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_shrink_0()
                            .gap_1p5()
                            .when_some(book.output.clone(), |row, output: PathBuf| {
                                let export_id = book.id.clone();
                                let export_out = output.clone();
                                let export_title = book.title.clone();
                                row.child(
                                    Button::new("book-win-export")
                                        .outline()
                                        .small()
                                        .icon(I::Download)
                                        .label("Export KFX")
                                        .tooltip("Export converted KFX and sidecars to a folder")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            let id = export_id.clone();
                                            let out = export_out.clone();
                                            let title = export_title.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.pick_export_book(id, out, title, window, cx);
                                            });
                                        })),
                                )
                                .child(
                                    Button::new("book-win-reveal-output")
                                        .outline()
                                        .small()
                                        .icon(I::FolderOpen)
                                        .label("Show KFX")
                                        .tooltip("Show converted book in Finder")
                                        .on_click(cx.listener(move |_, _, _, _| {
                                            crate::platform::reveal_path(&output);
                                        })),
                                )
                            })
                            .when(book.status == Status::Failed, |row| {
                                row.child(
                                    Button::new("book-win-retry")
                                        .primary()
                                        .small()
                                        .label("Retry")
                                        .disabled(any_active || !engine_ready)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let id = id_retry.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.retry_book(&id, cx);
                                            });
                                        })),
                                )
                            })
                            .when(book.status == Status::Complete, |row| {
                                row.child(
                                    Button::new("book-win-requeue")
                                        .outline()
                                        .small()
                                        .label("Queue again")
                                        .disabled(is_active)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            let id = id_requeue.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.requeue_book(&id, window, cx);
                                            });
                                        })),
                                )
                            })
                            .child(
                                Button::new("book-win-source")
                                    .ghost()
                                    .small()
                                    .label("Show source")
                                    .on_click(cx.listener(move |_, _, _, _| {
                                        crate::platform::reveal_path(&src_for_reveal);
                                    })),
                            )
                            .when(!book.status.active() && !is_active, |row| {
                                row.child(
                                    Button::new("book-win-remove")
                                        .ghost()
                                        .small()
                                        .icon(I::Trash)
                                        .label("Remove")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.metadata_dirty = false;
                                            let id = id_remove.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.remove_book(&id, cx);
                                            });
                                            window.remove_window();
                                        })),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }
}
