use super::actions::*;
use super::components::{
    BookCoverThumb, CachedTitleBarView, EmptyState, MutedText, ProgressMeter, SectionCard,
    SegmentedGroup, SettingRow,
};
use super::*;
use crate::model::human_bytes;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, input::Input, native_menu::NativeMenu, switch::Switch, *},
};

const CONTENT_MAX_W: f32 = 860.0;

pub(super) fn muted(text: impl Into<SharedString>, _cx: &App) -> MutedText {
    MutedText::new(text)
}

pub(super) fn icon(name: I) -> Icon {
    Icon::new(name).size_4()
}

impl Render for KindleThing {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(not(feature = "fake-ui"))]
        let _ = window;
        let colors = cx.theme().colors;
        if self.settings_view {
            self.ensure_presets_cache(cx);
        } else if self.device_view {
            self.ensure_device_cache(cx);
        } else if self.calibre_view {
            self.ensure_calibre_cache(cx);
        } else if self.completed_view {
            self.ensure_completed_cache(cx);
        } else {
            self.ensure_queue_cache(cx);
        }
        let body = if self.settings_view {
            self.settings_screen(cx)
        } else {
            let main = div()
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(self.top_bar(cx));

            #[cfg(feature = "fake-ui")]
            let main = main.child(self.fake_bar(cx));

            let main = main
                .when_some(self.notice.clone(), |view, notice| {
                    view.child(
                        div().px_6().pt_4().flex_shrink_0().child(
                            div()
                                .w_full()
                                .max_w(px(CONTENT_MAX_W))
                                .mx_auto()
                                .p_3()
                                .rounded_md()
                                .border_1()
                                .border_color(colors.border)
                                .bg(colors.secondary)
                                .flex()
                                .gap_3()
                                .items_start()
                                .child(icon(I::Info).mt_0p5())
                                .child(div().flex_1().text_sm().child(notice))
                                .child(
                                    Button::new("dismiss-notice")
                                        .ghost()
                                        .small()
                                        .icon(I::X)
                                        .tooltip("Dismiss")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.notice = None;
                                            cx.notify();
                                        })),
                                ),
                        ),
                    )
                })
                .child(div().flex_1().min_h_0().overflow_hidden().flex().child(
                    if self.device_view {
                        self.device_manager_view(cx)
                    } else if self.calibre_view {
                        self.calibre_browser_view(cx)
                    } else {
                        self.queue(cx)
                    },
                ))
                .when(!self.device_view && !self.calibre_view, |view| {
                    view.child(self.footer(cx))
                });

            main.into_any_element()
        };

        div()
            .id("kindle-thing")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.background)
            .text_color(colors.foreground)
            .text_base()
            .on_drop::<ExternalPaths>(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.import_paths(paths.0.to_vec(), window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &crate::OpenBooks, window, cx| this.pick(false, window, cx)),
            )
            .on_action(cx.listener(|this, _: &crate::OpenSettings, _, cx| this.toggle_settings(cx)))
            .on_action(cx.listener(|this, _: &crate::Quit, _, cx| {
                if this.can_close(cx) {
                    cx.quit();
                }
            }))
            .on_action(cx.listener(|this, action: &OpenBookDetailsAction, _, cx| {
                this.open_book_details_window(action.id.clone(), cx);
            }))
            .on_action(cx.listener(|this, action: &PreviewBookAction, _, cx| {
                this.open_comic_preview_window_for(&action.id, cx);
            }))
            .on_action(cx.listener(|this, action: &AssignBookPresetAction, _, cx| {
                this.assign_book_typography_preset(&action.book_id, action.preset_id.clone(), cx);
            }))
            .on_action(cx.listener(|this, action: &OpenNewPresetAction, _, cx| {
                this.open_preset_editor_window(None, action.assign_to_book_id.clone(), cx);
            }))
            .on_action(cx.listener(|this, action: &EditPresetAction, _, cx| {
                this.open_preset_editor_window(Some(action.id.clone()), None, cx);
            }))
            .on_action(cx.listener(|this, action: &DuplicatePresetAction, _, cx| {
                this.duplicate_typography_preset(&action.id, cx);
            }))
            .on_action(cx.listener(|this, action: &DeletePresetAction, _, cx| {
                this.delete_typography_preset(&action.id, cx);
            }))
            .on_action(cx.listener(|this, action: &ExportBookAction, window, cx| {
                this.export_book_by_id(&action.id, window, cx);
            }))
            .on_action(cx.listener(|this, action: &RevealBookOutputAction, _, _| {
                this.reveal_book_output(&action.id);
            }))
            .on_action(cx.listener(|this, action: &RevealBookSourceAction, _, _| {
                this.reveal_book_source(&action.id);
            }))
            .on_action(cx.listener(|this, action: &RetryBookAction, _, cx| {
                this.retry_book(&action.id, cx);
            }))
            .on_action(cx.listener(|this, action: &RequeueBookAction, window, cx| {
                this.requeue_book(&action.id, window, cx);
            }))
            .on_action(cx.listener(|this, action: &RemoveBookAction, _, cx| {
                this.remove_book(&action.id, cx);
            }))
            .on_action(cx.listener(|this, _: &RevealLogsAction, _, _| {
                this.reveal_logs();
            }))
            .on_action(cx.listener(|this, action: &DeleteDeviceBookAction, _, cx| {
                this.delete_device_book(action.filename.clone(), cx);
            }))
            .on_action(
                cx.listener(|this, action: &AddCalibreBookAction, window, cx| {
                    this.add_calibre_book_by_dir(&action.book_dir, window, cx);
                }),
            )
            .on_action(cx.listener(|this, action: &RevealCalibreBookAction, _, _| {
                this.reveal_calibre_book_by_dir(&action.book_dir);
            }))
            .child(
                self.title_bar_view
                    .clone()
                    .cached(CachedTitleBarView::cache_style()),
            )
            .child(body)
            .when_some(
                {
                    #[cfg(feature = "fake-ui")]
                    {
                        self.show_fps
                            .then(|| gpui_fps::fps_monitor(window, cx).anchor(Anchor::BottomLeft))
                    }
                    #[cfg(not(feature = "fake-ui"))]
                    {
                        None::<AnyElement>
                    }
                },
                |root, hud| root.child(hud),
            )
    }
}

impl KindleThing {
    fn top_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let queued = self.queued_count;
        let complete = self.completed_count;
        let device_online = self.connected || (self.device_detected && !self.device_ejected);

        let device_label: SharedString = match self.device_action {
            Some(DeviceAction::Connecting) => "Connecting…".into(),
            Some(DeviceAction::Ejecting) => "Ejecting…".into(),
            None if self.connected => self.device_name.clone().into(),
            None if self.device_detected && self.device_ejected => "Safe to unplug".into(),
            None if self.device_detected => self.device_name.clone().into(),
            None => "No Kindle".into(),
        };
        let device_sub: Option<String> = match self.device_action {
            None if self.connected => {
                if let Some(free) = self.device_free_bytes {
                    Some(format!("{} free", human_bytes(free)))
                } else {
                    Some("Connected".into())
                }
            }
            None if self.device_detected && !self.device_ejected => {
                if let Some(free) = self.device_free_bytes {
                    Some(format!("{} free", human_bytes(free)))
                } else {
                    Some("Ready".into())
                }
            }
            _ => None,
        };

        div()
            .h(px(56.))
            .flex_shrink_0()
            .px_6()
            .border_b_1()
            .border_color(colors.border)
            .flex()
            .items_center()
            .child(
                div()
                    .w_full()
                    .max_w(px(CONTENT_MAX_W))
                    .mx_auto()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .h_8()
                            .p(px(3.))
                            .rounded(cx.theme().radius)
                            .bg(colors.muted)
                            .flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .child(self.view_tab(
                                "tab-queue",
                                "Queue",
                                queued,
                                !self.completed_view && !self.device_view && !self.calibre_view,
                                false,
                                cx,
                            ))
                            .child(self.view_tab(
                                "tab-complete",
                                "Completed",
                                complete,
                                self.completed_view && !self.device_view && !self.calibre_view,
                                true,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .when_some(self.top_bar_update_button(cx), |view, button| {
                                view.child(button)
                            })
                            .child(
                                div()
                                    .id("device-status-pill")
                                    .h_8()
                                    .px_3()
                                    .rounded(cx.theme().radius)
                                    .border_1()
                                    .border_color(if self.device_view {
                                        colors.ring
                                    } else {
                                        colors.border
                                    })
                                    .bg(if self.device_view {
                                        colors.accent
                                    } else {
                                        colors.secondary
                                    })
                                    .cursor_pointer()
                                    .hover(move |style| style.bg(colors.secondary_hover))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.device_view = !this.device_view;
                                        if this.device_view {
                                            this.calibre_view = false;
                                            if (this.connected
                                                || (this.device_detected && !this.device_ejected))
                                                && !this.device_loading
                                            {
                                                this.refresh_device_manager(cx);
                                                return;
                                            }
                                        }
                                        cx.notify();
                                    }))
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .min_w_0()
                                    .child(div().size_2().rounded_full().flex_shrink_0().bg(
                                        if device_online {
                                            colors.success
                                        } else {
                                            colors.muted_foreground.opacity(0.65)
                                        },
                                    ))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(if self.connected || self.device_detected {
                                                colors.foreground
                                            } else {
                                                colors.muted_foreground
                                            })
                                            .truncate()
                                            .child(device_label),
                                    )
                                    .when_some(device_sub, |view, status| {
                                        view.child(
                                            div()
                                                .text_xs()
                                                .text_color(colors.muted_foreground)
                                                .flex_shrink_0()
                                                .child(format!("· {status}")),
                                        )
                                    }),
                            )
                            .when(
                                self.connected || (self.device_detected && self.device_ejected),
                                |view| {
                                    view.child(
                                        Button::new("device-action")
                                            .outline()
                                            .label(if self.connected {
                                                "Eject"
                                            } else {
                                                "Reconnect"
                                            })
                                            .disabled(
                                                self.device_busy()
                                                    || self.active.is_some()
                                                    || !self.engine_ready(),
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.device_action(this.connected, cx)
                                            })),
                                    )
                                },
                            )
                            .child(
                                Button::new("output-folder")
                                    .ghost()
                                    .icon(I::FolderOpen)
                                    .tooltip("Output folder")
                                    .on_click(
                                        cx.listener(|this, _, _, _| this.open_output_folder()),
                                    ),
                            )
                            .child(
                                Button::new("open-settings")
                                    .ghost()
                                    .icon(I::Settings)
                                    .tooltip(if cfg!(target_os = "macos") {
                                        "Settings (⌘,)"
                                    } else {
                                        "Settings (Ctrl+,)"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx))),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn settings_screen(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let busy = self.active.is_some();
        let updates_card = self.updates_card(cx);

        let spread_option = |id: &'static str, label: &'static str, mode: SpreadMode| {
            let active = self.settings.spread_mode == mode;
            div()
                .id(id)
                .h(px(26.))
                .px_3()
                .rounded(px(5.))
                .flex()
                .items_center()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .when(!busy, |el| el.cursor_pointer())
                .when(active, |el| {
                    el.bg(colors.background).text_color(colors.foreground)
                })
                .when(!active, |el| {
                    el.text_color(colors.muted_foreground).when(!busy, |el| {
                        el.hover(move |s| s.text_color(colors.foreground))
                    })
                })
                .when(!busy, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| this.set_spread_mode(mode, cx)))
                })
                .child(label)
        };

        let panel_option = |id: &'static str, mode: ComicPanelMode| {
            let active = self.settings.panel_mode == mode;
            div()
                .id(id)
                .h(px(26.))
                .px_3()
                .rounded(px(5.))
                .flex()
                .items_center()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .when(!busy, |el| el.cursor_pointer())
                .when(active, |el| {
                    el.bg(colors.background).text_color(colors.foreground)
                })
                .when(!active, |el| {
                    el.text_color(colors.muted_foreground).when(!busy, |el| {
                        el.hover(move |s| s.text_color(colors.foreground))
                    })
                })
                .when(!busy, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| this.set_panel_mode(mode, cx)))
                })
                .child(mode.label())
        };

        let toggle_row =
            |id: &'static str,
             title: &'static str,
             description: &'static str,
             enabled: bool,
             last: bool,
             on_toggle: fn(&mut KindleThing, &mut Context<Self>)| {
                let row = SettingRow::new(
                    title,
                    description,
                    Switch::new(id)
                        .checked(enabled)
                        .disabled(busy)
                        .color(colors.primary)
                        .accessibility_label(title)
                        .on_change(cx.listener(move |this, _, _, cx| on_toggle(this, cx))),
                );
                if last { row.last() } else { row }
            };

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(56.))
                    .flex_shrink_0()
                    .px_6()
                    .border_b_1()
                    .border_color(colors.border)
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .w_full()
                            .max_w(px(CONTENT_MAX_W))
                            .mx_auto()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                Button::new("settings-back")
                                    .ghost()
                                    .icon(I::ArrowLeft)
                                    .tooltip("Back")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.close_settings(cx)),
                                    ),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Settings"),
                            ),
                    ),
            )
            .child({
                let total_presets = self.settings.typography_presets.len();
                let indices = self.presets_cache.indices.clone();
                let item_kinds = self.presets_cache.item_kinds.clone();
                let matched_presets = indices.len();
                let preset_query = self.preset_search_input.read(cx).value();
                let filtering_presets = !preset_query.trim().is_empty();

                let before_section = div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_5()
                    .child(updates_card)
                    .child(SectionCard::new(
                        "Comic & manga image processing",
                        div()
                            .rounded_lg()
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.background)
                            .flex()
                            .flex_col()
                            .child(SettingRow::new(
                                "Double-page spreads",
                                "How wide two-page spreads are handled",
                                SegmentedGroup::new([
                                    spread_option("spread-keep", "Keep", SpreadMode::Keep),
                                    spread_option("spread-split", "Split", SpreadMode::Split),
                                    spread_option("spread-rotate", "Rotate", SpreadMode::Rotate),
                                ]),
                            ))
                            .child(toggle_row(
                                "setting-crop-margins",
                                "Margin cropping",
                                "Trim empty outer borders on comic and manga pages",
                                self.settings.crop_margins,
                                false,
                                KindleThing::toggle_crop_margins,
                            ))
                            .child(toggle_row(
                                "setting-slice-webtoons",
                                "Webtoon strip slicing",
                                "Slice tall vertical strips at horizontal panel gutters",
                                self.settings.slice_webtoons,
                                false,
                                KindleThing::toggle_slice_webtoons,
                            ))
                            .child(toggle_row(
                                "setting-rainbow-eraser",
                                "Colorsoft rainbow eraser",
                                "Reduce diagonal halftone moiré on color e-ink screens",
                                self.settings.rainbow_eraser,
                                true,
                                KindleThing::toggle_rainbow_eraser,
                            )),
                    ))
                    .child(SectionCard::new(
                        "Comic & manga KFX layout",
                        div()
                            .rounded_lg()
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.background)
                            .flex()
                            .flex_col()
                            .child(SettingRow::new(
                                "Panel navigation",
                                "Virtual Panels (Kindle Manga) or auto-detected Guided View",
                                SegmentedGroup::new([
                                    panel_option("panel-virtual", ComicPanelMode::VirtualPanels),
                                    panel_option("panel-guided", ComicPanelMode::GuidedView),
                                    panel_option("panel-off", ComicPanelMode::Off),
                                ]),
                            ))
                            .child(toggle_row(
                                "setting-facing-pages",
                                "Dynamic landscape facing spreads",
                                "Show 1 page in portrait and 2-page spreads in landscape on Kindle",
                                self.settings.facing_pages,
                                false,
                                KindleThing::toggle_facing_pages,
                            ))
                            .child(toggle_row(
                                "setting-webtoon-scroll",
                                "Native webtoon continuous scroll",
                                "Use Kindle vertical scroll mode instead of slicing tall strips",
                                self.settings.webtoon_scroll,
                                false,
                                KindleThing::toggle_webtoon_scroll,
                            ))
                            .child(toggle_row(
                                "setting-hdv-tiles",
                                "HDV tiled high-res images",
                                "Tile oversized pages (>1920px) for crisp pan & zoom on Kindle",
                                self.settings.hdv_tiles,
                                false,
                                KindleThing::toggle_hdv_tiles,
                            ))
                            .child(toggle_row(
                                "setting-thumbnails",
                                "Page thumbnail scrubber",
                                "Embed page thumbnails for Kindle's quick scrubber bar",
                                self.settings.thumbnails,
                                false,
                                KindleThing::toggle_thumbnails,
                            ))
                            .child(toggle_row(
                                "setting-auto-contrast",
                                "Auto-contrast hint",
                                "Ask Kindle to automatically boost comic page contrast",
                                self.settings.auto_contrast,
                                true,
                                KindleThing::toggle_auto_contrast,
                            )),
                    ))
                    .child(SectionCard::new(
                        "Documents & PDF",
                        div()
                            .rounded_lg()
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.background)
                            .flex()
                            .flex_col()
                            .child(toggle_row(
                                "setting-pdf-reflow",
                                "Reflowable PDF mode",
                                "Extract PDF text & chapters into reflowable KFX with X-Ray & Word Wise instead of Print Replica",
                                self.settings.pdf_reflow,
                                false,
                                KindleThing::toggle_pdf_reflow,
                            ))
                            .child(toggle_row(
                                "setting-auto-covers",
                                "Auto-generate covers",
                                "Create clean typographic covers for coverless Markdown, TXT, LaTeX, Org, AsciiDoc, and PDF files",
                                self.settings.auto_generate_covers,
                                true,
                                KindleThing::toggle_auto_generate_covers,
                            )),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .px_1()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.muted_foreground)
                                    .child("Reading typography & CSS"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .rounded_t_lg()
                                            .border_t_1()
                                            .border_x_1()
                                            .border_color(colors.border)
                                            .bg(colors.background)
                                            .p_4()
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .justify_between()
                                            .gap_3()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(200.))
                                                    .flex()
                                                    .flex_col()
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .text_sm()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .child("Reading presets"),
                                                    )
                                                    .child(MutedText::new(
                                                        "Create named typography and CSS presets, then assign them to books.",
                                                    )),
                                            )
                                            .child(
                                                Button::new("new-typography-preset")
                                                    .outline()
                                                    .small()
                                                    .icon(I::Plus)
                                                    .label("New preset")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.open_preset_editor_window(
                                                            None, None, cx,
                                                        );
                                                    })),
                                            ),
                                    )
                                    .when(total_presets == 0, |col| {
                                        col.child(
                                            div()
                                                .rounded_b_lg()
                                                .border_1()
                                                .border_color(colors.border)
                                                .bg(colors.background)
                                                .px_4()
                                                .py_5()
                                                .child(MutedText::new(
                                                    "No presets yet. Click \"New preset\" to create one.",
                                                )),
                                        )
                                    }),
                            ),
                    );

                let page = sticky_virtual_page(
                    cx.entity().clone(),
                    "settings-scroll",
                    &self.presets_scroll,
                    item_kinds,
                    move |this, range, _window, cx| {
                        let total_matched = indices.len();
                        range
                            .filter_map(|row_ix| {
                                let preset_ix = *indices.get(row_ix)?;
                                let preset = this.settings.typography_presets.get(preset_ix)?;
                                Some(this.preset_row(preset, row_ix + 1 == total_matched, cx))
                            })
                            .collect()
                    },
                )
                .max_width(px(CONTENT_MAX_W))
                .pad_x(px(24.))
                .pad_top(px(24.))
                .pad_bottom(px(24.))
                .before(before_section);

                let page = if total_presets > 0 {
                    page.sticky(
                        div()
                            .w_full()
                            .bg(colors.background)
                            .occlude()
                            .child(
                                div()
                                    .w_full()
                                    .border_1()
                                    .border_color(colors.border)
                                    .bg(colors.background)
                                    .px_4()
                                    .py_2p5()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Input::new(&self.preset_search_input)
                                                .prefix(
                                                    icon(I::Search)
                                                        .text_color(colors.muted_foreground),
                                                )
                                                .cleanable(true),
                                        ),
                                    )
                                    .when(filtering_presets, |bar| {
                                        bar.child(
                                            div()
                                                .text_xs()
                                                .text_color(colors.muted_foreground)
                                                .flex_shrink_0()
                                                .child(format!(
                                                    "{matched_presets} of {total_presets}"
                                                )),
                                        )
                                    }),
                            ),
                    )
                    .sticky_fade(colors.background, px(20.), px(1.))
                } else {
                    page
                };

                let page = if total_presets > 0 && matched_presets == 0 {
                    page.after(
                        div()
                            .w_full()
                            .rounded_b_lg()
                            .border_x_1()
                            .border_b_1()
                            .border_color(colors.border)
                            .bg(colors.background)
                            .px_4()
                            .py_5()
                            .child(MutedText::new("No presets match your search.")),
                    )
                } else {
                    page
                };

                div().flex_1().min_h_0().w_full().child(page)
            })
            .into_any_element()
    }

    fn show_preset_context_menu(
        &self,
        preset_id: String,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        NativeMenu::new()
            .menu_with_icon(
                "Edit…",
                Icon::new(I::Pencil),
                Box::new(EditPresetAction {
                    id: preset_id.clone(),
                }),
            )
            .menu_with_icon(
                "Duplicate",
                Icon::new(I::Copy),
                Box::new(DuplicatePresetAction {
                    id: preset_id.clone(),
                }),
            )
            .separator()
            .menu_with_icon(
                "Delete",
                Icon::new(I::Trash),
                Box::new(DeletePresetAction { id: preset_id }),
            )
            .show(position, window, cx);
    }

    fn show_book_context_menu(
        &self,
        book_id: &str,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(book) = self.books.iter().find(|b| b.id == book_id) else {
            return;
        };
        self.focus.focus(window, cx);
        let id = book.id.clone();
        let is_active = self.active.as_deref() == Some(book.id.as_str());
        let editable = book.editable() && !is_active;
        let comic = book.kind == "comic";

        let mut menu = NativeMenu::new().menu_with_icon(
            if editable {
                "Edit details…"
            } else {
                "View details…"
            },
            Icon::new(if editable { I::Pencil } else { I::Info }),
            Box::new(OpenBookDetailsAction { id: id.clone() }),
        );

        if comic {
            menu = menu.menu_with_icon_disabled(
                "Preview pages…",
                Icon::new(I::Eye),
                !self.engine_ready(),
                Box::new(PreviewBookAction { id: id.clone() }),
            );
        } else if editable {
            let mut preset_menu = NativeMenu::new().menu_with_check(
                "None (Publisher defaults)",
                book.typography_preset_id.is_none(),
                Box::new(AssignBookPresetAction {
                    book_id: id.clone(),
                    preset_id: None,
                }),
            );
            if !self.settings.typography_presets.is_empty() {
                preset_menu = preset_menu.separator();
                for preset in &self.settings.typography_presets {
                    let checked = book.typography_preset_id.as_deref() == Some(preset.id.as_str());
                    preset_menu = preset_menu.menu_with_check(
                        preset.name.clone(),
                        checked,
                        Box::new(AssignBookPresetAction {
                            book_id: id.clone(),
                            preset_id: Some(preset.id.clone()),
                        }),
                    );
                }
            }
            preset_menu = preset_menu.separator().menu_with_icon(
                "New preset…",
                Icon::new(I::Plus),
                Box::new(OpenNewPresetAction {
                    assign_to_book_id: Some(id.clone()),
                }),
            );
            menu = menu.submenu("Reading preset", preset_menu);
        }

        menu = menu.separator();

        if book.status == Status::Failed {
            menu = menu.menu_with_icon_disabled(
                "Retry",
                Icon::new(I::RotateCw),
                self.active.is_some() || !self.engine_ready(),
                Box::new(RetryBookAction { id: id.clone() }),
            );
        }
        if book.status == Status::Complete {
            menu = menu.menu_with_icon_disabled(
                "Queue again",
                Icon::new(I::RotateCcw),
                is_active,
                Box::new(RequeueBookAction { id: id.clone() }),
            );
        }
        if book.output.is_some() {
            menu = menu
                .menu_with_icon(
                    "Export KFX…",
                    Icon::new(I::Download),
                    Box::new(ExportBookAction { id: id.clone() }),
                )
                .menu_with_icon(
                    "Show converted book",
                    Icon::new(I::FolderOpen),
                    Box::new(RevealBookOutputAction { id: id.clone() }),
                );
        }
        menu = menu.menu_with_icon(
            "Show source",
            Icon::new(I::Folder),
            Box::new(RevealBookSourceAction { id: id.clone() }),
        );
        if book.status == Status::Failed {
            menu = menu.menu_with_icon(
                "View conversion logs",
                Icon::new(I::FileText),
                Box::new(RevealLogsAction),
            );
        }

        if !book.status.active() && !is_active {
            menu = menu.separator().menu_with_icon(
                if book.status == Status::Complete {
                    "Remove from list"
                } else {
                    "Remove from queue"
                },
                Icon::new(I::Trash),
                Box::new(RemoveBookAction { id }),
            );
        }

        menu.show(position, window, cx);
    }

    fn preset_row(
        &self,
        preset: &SavedTypographyPreset,
        is_last: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let id_open = preset.id.clone();
        let id_ctx = preset.id.clone();
        let id_dots = preset.id.clone();
        let summary = preset.summary();
        div()
            .id(SharedString::from(format!("preset-row-{}", preset.id)))
            .w_full()
            .px_4()
            .py_3()
            .border_x_1()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.background)
            .when(is_last, |row| row.rounded_b_lg())
            .cursor_pointer()
            .hover(move |s| s.bg(colors.secondary))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_preset_editor_window(Some(id_open.clone()), None, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.show_preset_context_menu(id_ctx.clone(), event.position, window, cx);
                }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(preset.name.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .truncate()
                            .child(summary),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("preset-menu-btn-{}", preset.id)))
                    .size_7()
                    .rounded(cx.theme().radius)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(colors.muted_foreground)
                    .hover(move |s| s.bg(colors.accent).text_color(colors.foreground))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.show_preset_context_menu(
                                id_dots.clone(),
                                event.position,
                                window,
                                cx,
                            );
                        }),
                    )
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(Icon::new(I::Ellipsis).size_4()),
            )
            .into_any_element()
    }

    fn top_bar_update_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let UpdateState::ReadyToRestart { version } = &self.update_state else {
            return None;
        };
        Some(
            Button::new("top-bar-update-restart")
                .primary()
                .icon(I::RotateCw)
                .label("Restart to update")
                .tooltip(format!("Restart into Kindle Thing v{version}"))
                .on_click(cx.listener(|this, _, _, cx| this.restart_to_update(cx)))
                .into_any_element(),
        )
    }

    fn updates_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let status_text: String = match &self.update_state {
            UpdateState::Idle => "Downloads updates automatically in the background".into(),
            UpdateState::Checking => "Checking GitHub Releases…".into(),
            UpdateState::UpToDate => "You're on the latest version".into(),
            UpdateState::Downloading {
                version,
                done,
                total,
            } => match total {
                Some(total) if *total > 0 => format!(
                    "Downloading v{version} · {} of {}",
                    human_bytes(*done),
                    human_bytes(*total)
                ),
                _ => format!("Downloading v{version} · {}", human_bytes(*done)),
            },
            UpdateState::Installing { version } => format!("Installing Kindle Thing v{version}…"),
            UpdateState::ReadyToRestart { version } => {
                format!("Kindle Thing v{version} is ready. Restart to update.")
            }
            UpdateState::ManagedExternally { label, command } => match command {
                Some(cmd) => format!("Updates are managed externally ({label}) — run `{cmd}`"),
                None => format!("Updates are managed externally ({label})"),
            },
            UpdateState::Error(message) => message.clone(),
        };

        let progress_frac = match &self.update_state {
            UpdateState::Downloading {
                done,
                total: Some(total),
                ..
            } if *total > 0 => Some((*done as f32 / *total as f32).clamp(0.0, 1.0)),
            _ => None,
        };

        let action: Option<AnyElement> = match &self.update_state {
            UpdateState::Idle | UpdateState::UpToDate | UpdateState::Error(_) => Some(
                Button::new("settings-check-updates")
                    .outline()
                    .label("Check for updates")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.start_update(false, window, cx)),
                    )
                    .into_any_element(),
            ),
            UpdateState::Checking => Some(
                Button::new("settings-check-updates")
                    .outline()
                    .label("Checking…")
                    .disabled(true)
                    .into_any_element(),
            ),
            UpdateState::Downloading { .. } => Some(
                Button::new("settings-downloading-update")
                    .outline()
                    .label("Downloading…")
                    .disabled(true)
                    .into_any_element(),
            ),
            UpdateState::Installing { .. } => Some(
                Button::new("settings-installing-update")
                    .outline()
                    .label("Installing…")
                    .disabled(true)
                    .into_any_element(),
            ),
            UpdateState::ReadyToRestart { .. } => Some(
                Button::new("settings-restart-update")
                    .primary()
                    .icon(I::RotateCw)
                    .label("Restart")
                    .on_click(cx.listener(|this, _, _, cx| this.restart_to_update(cx)))
                    .into_any_element(),
            ),
            UpdateState::ManagedExternally { .. } => None,
        };

        div()
            .rounded_lg()
            .border_1()
            .border_color(colors.border)
            .bg(colors.background)
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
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
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child("Updates"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
                                    ),
                            )
                            .child(muted(status_text, cx)),
                    )
                    .when_some(action, |view, button| view.child(button)),
            )
            .when_some(progress_frac, |view, frac| {
                view.child(ProgressMeter::new(frac, px(4.)))
            })
            .into_any_element()
    }

    fn view_tab(
        &self,
        id: &'static str,
        label: &'static str,
        count: usize,
        active: bool,
        target_completed: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        div()
            .id(id)
            .h(px(26.))
            .px_3()
            .rounded(px(5.))
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .when(active, |el| {
                el.bg(colors.background).text_color(colors.foreground)
            })
            .when(!active, |el| {
                el.text_color(colors.muted_foreground)
                    .hover(move |style| style.text_color(colors.foreground))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.completed_view != target_completed || this.device_view || this.calibre_view
                {
                    this.completed_view = target_completed;
                    this.device_view = false;
                    this.calibre_view = false;
                    cx.notify();
                }
            }))
            .child(label)
            .child(
                div()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child(count.to_string()),
            )
            .into_any_element()
    }

    fn device_manager_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let busy = self.active.is_some() || self.device_loading || !self.engine_ready();
        let can_talk = self.connected || (self.device_detected && !self.device_ejected);
        let used_frac = match (self.device_free_bytes, self.device_total_bytes) {
            (Some(free), Some(total)) if total > 0 => {
                Some(((total.saturating_sub(free)) as f32 / total as f32).clamp(0.0, 1.0))
            }
            _ => None,
        };
        let storage_sub = match (self.device_free_bytes, self.device_total_bytes) {
            (Some(free), Some(total)) if total > 0 => format!(
                "{} free of {} ({} used)",
                human_bytes(free),
                human_bytes(total),
                human_bytes(total.saturating_sub(free))
            ),
            _ if can_talk && self.device_loading => {
                "Reading storage and books from your Kindle…".into()
            }
            _ if can_talk => "Connected to Kindle.".into(),
            _ => {
                "Plug in your Kindle with a USB data cable to manage books, fonts, and highlights."
                    .into()
            }
        };

        let total_books = self.device_books.len();
        let indices = self.device_cache.indices.clone();
        let item_kinds = self.device_cache.item_kinds.clone();
        let matched_count = indices.len();
        let query = self.device_search_input.read(cx).value();
        let filtering = !query.trim().is_empty();
        let section_title = if filtering {
            format!("Books in Kindle Thing ({matched_count} of {total_books})")
        } else if self.device_loading && total_books > 0 {
            format!("Books in Kindle Thing ({total_books}…)")
        } else {
            format!("Books in Kindle Thing ({total_books})")
        };

        let before_section = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_5()
            .child(
                div()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2p5()
                            .child(icon(I::Tablet))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(self.device_name.clone()),
                                    )
                                    .child(muted(storage_sub, cx)),
                            ),
                    )
                    .when_some(used_frac, |card, frac| {
                        card.child(ProgressMeter::new(frac, px(6.)))
                    }),
            )
            .child(SectionCard::new(
                "Tools",
                div()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .flex()
                    .flex_col()
                    .child(SettingRow::new(
                        "Custom reading fonts",
                        "Install .ttf or .otf fonts into your Kindle's fonts/ folder",
                        Button::new("install-kindle-fonts")
                            .outline()
                            .small()
                            .icon(I::Type)
                            .label("Install fonts")
                            .disabled(busy || !can_talk)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick_install_fonts(window, cx)
                            })),
                    ))
                    .child(
                        SettingRow::new(
                            "Highlights & notes (My Clippings.txt)",
                            "Extract and deduplicate your Kindle highlights into Markdown and JSON",
                            Button::new("extract-kindle-clippings")
                                .outline()
                                .small()
                                .icon(I::Highlighter)
                                .label("Export highlights")
                                .disabled(busy || !can_talk)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.pick_extract_clippings(window, cx)
                                })),
                        )
                        .last(),
                    ),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when(total_books > 0, |col| col.pb_2())
                    .child(
                        div()
                            .px_1()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.muted_foreground)
                            .child(section_title),
                    )
                    .when(total_books == 0, |col| {
                        col.child(
                            div()
                                .rounded_lg()
                                .border_1()
                                .border_color(colors.border)
                                .bg(colors.background)
                                .p_4()
                                .child(muted(
                                    if self.device_loading {
                                        "Reading books from Kindle…"
                                    } else if can_talk {
                                        "No books found in documents/Kindle Thing/ yet."
                                    } else {
                                        "Connect your Kindle to browse and remove books."
                                    },
                                    cx,
                                )),
                        )
                    }),
            );

        let page = sticky_virtual_page(
            cx.entity().clone(),
            "device-scroll",
            &self.device_scroll,
            item_kinds,
            move |this, range, _window, cx| {
                let row_busy = this.active.is_some() || this.device_loading || !this.engine_ready();
                let total_matched = indices.len();
                range
                    .filter_map(|row_ix| {
                        let entry_ix = *indices.get(row_ix)?;
                        let entry = this.device_books.get(entry_ix)?;
                        Some(this.device_book_row(
                            entry,
                            entry_ix,
                            row_ix + 1 == total_matched,
                            row_busy,
                            cx,
                        ))
                    })
                    .collect()
            },
        )
        .max_width(px(CONTENT_MAX_W))
        .pad_x(px(24.))
        .pad_top(px(24.))
        .pad_bottom(px(24.))
        .before(before_section);

        let page = if total_books > 0 {
            page.sticky(
                div().w_full().bg(colors.background).occlude().child(
                    div()
                        .w_full()
                        .rounded_t_lg()
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.background)
                        .px_4()
                        .py_2p5()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.device_search_input)
                                    .prefix(icon(I::Search).text_color(colors.muted_foreground))
                                    .cleanable(true),
                            ),
                        ),
                ),
            )
            .sticky_fade(colors.background, px(20.), px(1.))
        } else {
            page
        };

        let page = if total_books > 0 && matched_count == 0 {
            page.after(
                div()
                    .w_full()
                    .rounded_b_lg()
                    .border_x_1()
                    .border_b_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_4()
                    .child(muted("No books on Kindle match your search.", cx)),
            )
        } else {
            page
        };

        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(page)
            .into_any_element()
    }

    fn device_book_row(
        &self,
        entry: &crate::engine::device::RemoteBookEntry,
        entry_ix: usize,
        is_last: bool,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let fname = entry.filename.clone();
        let fname_ctx = entry.filename.clone();
        div()
            .id(SharedString::from(format!("dev-book-row-{entry_ix}")))
            .w_full()
            .px_4()
            .py_3()
            .border_x_1()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.background)
            .when(is_last, |r| r.rounded_b_lg())
            .hover(move |s| s.bg(colors.secondary))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    NativeMenu::new()
                        .menu_with_icon_disabled(
                            "Delete from Kindle",
                            Icon::new(I::Trash),
                            busy,
                            Box::new(DeleteDeviceBookAction {
                                filename: fname_ctx.clone(),
                            }),
                        )
                        .show(ev.position, window, cx);
                }),
            )
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(entry.filename.clone()),
                    )
                    .child(muted(human_bytes(entry.size), cx)),
            )
            .child(
                Button::new(SharedString::from(format!("del-dev-book-{entry_ix}")))
                    .outline()
                    .small()
                    .label("Delete")
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.delete_device_book(fname.clone(), cx)
                    })),
            )
            .into_any_element()
    }

    fn calibre_browser_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let query = self.calibre_search_input.read(cx).value();
        let indices = self.calibre_cache.indices.clone();
        let item_kinds = self.calibre_cache.item_kinds.clone();
        let match_count = indices.len();
        let total_count = self.calibre_books.len();
        let unqueued_count = self.calibre_unqueued_count;
        let lib_label = self
            .calibre_root
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("Calibre Library")
            .to_owned();
        let lib_path_text = self
            .calibre_root
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();

        let count_label = if self.calibre_loading {
            if self.calibre_total_candidates > 0 && total_count > 0 {
                format!("Loading {total_count} / {}…", self.calibre_total_candidates)
            } else if total_count > 0 {
                format!("Loading {total_count}…")
            } else {
                "Scanning…".to_owned()
            }
        } else if query.trim().is_empty() {
            if total_count == 1 {
                "1 book".to_owned()
            } else {
                format!("{total_count} books")
            }
        } else {
            format!("{match_count} of {total_count} books")
        };

        let header_bar = div()
            .w_full()
            .rounded_t_lg()
            .border_t_1()
            .border_x_1()
            .border_color(colors.border)
            .bg(colors.background)
            .px_4()
            .py_3()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(icon(I::BookOpen).text_color(colors.muted_foreground))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate()
                            .child(lib_label),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .flex_shrink_0()
                    .child(
                        div()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .mr_1()
                            .child(count_label),
                    )
                    .child(
                        Button::new("calibre-change-folder")
                            .ghost()
                            .small()
                            .icon(I::FolderOpen)
                            .tooltip(if lib_path_text.is_empty() {
                                "Choose Calibre library folder".to_owned()
                            } else {
                                format!("Change library ({lib_path_text})")
                            })
                            .disabled(self.calibre_loading)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick_calibre_library(window, cx)
                            })),
                    )
                    .child(
                        Button::new("calibre-close")
                            .ghost()
                            .small()
                            .icon(I::X)
                            .tooltip("Back to queue")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.calibre_view = false;
                                cx.notify();
                            })),
                    ),
            );

        let sticky_search = div().w_full().bg(colors.background).occlude().child(
            div()
                .w_full()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .px_4()
                .py_3()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(&self.calibre_search_input)
                            .prefix(icon(I::Search).text_color(colors.muted_foreground))
                            .cleanable(true),
                    ),
                )
                .child(
                    Button::new("calibre-import-all")
                        .primary()
                        .label(if unqueued_count > 0 {
                            format!("Import {unqueued_count}")
                        } else {
                            "All queued".into()
                        })
                        .disabled(self.calibre_loading || unqueued_count == 0)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.import_filtered_calibre_entries(window, cx);
                        })),
                ),
        );

        let page = sticky_virtual_page(
            cx.entity().clone(),
            "calibre-scroll",
            &self.calibre_scroll,
            item_kinds,
            move |this, range, _window, cx| {
                let total_matched = indices.len();
                range
                    .filter_map(|row_ix| {
                        let entry_ix = *indices.get(row_ix)?;
                        let cover_path = this.calibre_books.get(entry_ix)?.cover_path.clone();
                        let cover_img = this.cover_thumb_for(cover_path.as_deref(), cx);
                        let entry = this.calibre_books.get(entry_ix)?;
                        Some(this.calibre_book_row(
                            entry,
                            entry_ix,
                            row_ix + 1 == total_matched,
                            cover_img,
                            cx,
                        ))
                    })
                    .collect()
            },
        )
        .max_width(px(CONTENT_MAX_W))
        .pad_x(px(24.))
        .pad_top(px(24.))
        .pad_bottom(px(24.))
        .before(header_bar)
        .sticky(sticky_search)
        .sticky_fade(colors.background, px(20.), px(1.));

        let page = if self.calibre_loading && total_count == 0 {
            page.after(
                div()
                    .w_full()
                    .rounded_b_lg()
                    .border_x_1()
                    .border_b_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_4()
                    .child(muted(
                        "Scanning folders for metadata.opf and cover.jpg…",
                        cx,
                    )),
            )
        } else if !self.calibre_loading && match_count == 0 {
            page.after(
                div()
                    .w_full()
                    .rounded_b_lg()
                    .border_x_1()
                    .border_b_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_4()
                    .child(muted(
                        if total_count == 0 {
                            "No convertible books found in this Calibre library."
                        } else {
                            "No books match your search."
                        },
                        cx,
                    )),
            )
        } else {
            page
        };

        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(page)
            .into_any_element()
    }

    fn calibre_book_row(
        &self,
        entry: &CalibreBookEntry,
        entry_ix: usize,
        is_last: bool,
        cover_img: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let already = self.is_calibre_entry_in_queue(entry);
        let entry_clone = entry.clone();
        let author_text = entry.author_display();
        let mut sub_parts: Vec<String> = Vec::new();
        if !author_text.is_empty() {
            sub_parts.push(author_text);
        }
        if let Some(ref series) = entry.series {
            if let Some(ref si) = entry.series_index {
                sub_parts.push(format!("{series} #{si}"));
            } else {
                sub_parts.push(series.clone());
            }
        }
        sub_parts.push(entry.primary_format.to_ascii_uppercase());
        if let Some(stars) = entry.rating
            && stars > 0
        {
            sub_parts.push("★".repeat(stars.min(5) as usize));
        }
        let book_dir_ctx = entry.book_dir.to_string_lossy().into_owned();
        div()
            .id(SharedString::from(format!("calibre-row-{entry_ix}")))
            .w_full()
            .px_4()
            .py_3()
            .border_x_1()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.background)
            .when(is_last, |row| row.rounded_b_lg())
            .hover(move |s| s.bg(colors.secondary))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    NativeMenu::new()
                        .menu_with_icon_disabled(
                            if already {
                                "Already in queue"
                            } else {
                                "Add to queue"
                            },
                            Icon::new(I::Plus),
                            already,
                            Box::new(AddCalibreBookAction {
                                book_dir: book_dir_ctx.clone(),
                            }),
                        )
                        .menu_with_icon(
                            "Show folder",
                            Icon::new(I::FolderOpen),
                            Box::new(RevealCalibreBookAction {
                                book_dir: book_dir_ctx.clone(),
                            }),
                        )
                        .show(ev.position, window, cx);
                }),
            )
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .flex_1()
                    .min_w_0()
                    .child(BookCoverThumb::new(cover_img, px(36.), px(48.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate()
                                    .child(entry.title.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .truncate()
                                    .child(sub_parts.join(" · ")),
                            ),
                    ),
            )
            .child(
                Button::new(SharedString::from(format!("calibre-add-{entry_ix}")))
                    .outline()
                    .small()
                    .label(if already { "In queue" } else { "Add" })
                    .disabled(already)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.import_calibre_entries(vec![entry_clone.clone()], true, window, cx);
                    })),
            )
            .into_any_element()
    }

    #[cfg(feature = "fake-ui")]
    fn fake_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        div()
            .px_6()
            .py_2()
            .flex_shrink_0()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.secondary)
            .child(
                div()
                    .w_full()
                    .max_w(px(CONTENT_MAX_W))
                    .mx_auto()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.muted_foreground)
                            .child("Fake UI mode"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("fake-toggle-usb")
                                    .outline()
                                    .small()
                                    .label(if self.device_detected {
                                        "Unplug Kindle"
                                    } else {
                                        "Plug in Kindle"
                                    })
                                    .disabled(!self.engine_ready())
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.fake_toggle_usb(cx)),
                                    ),
                            )
                            .child(
                                Button::new("fake-add-sample")
                                    .outline()
                                    .small()
                                    .label("+ Sample")
                                    .disabled(!self.engine_ready())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.fake_add_sample(window, cx)
                                    })),
                            )
                            .child(
                                Button::new("fake-update")
                                    .outline()
                                    .small()
                                    .label("Simulate update")
                                    .disabled(
                                        self.update_state.is_busy()
                                            || matches!(
                                                self.update_state,
                                                UpdateState::ReadyToRestart { .. }
                                            ),
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.start_update(false, window, cx)
                                    })),
                            )
                            .child({
                                let btn = Button::new("fake-toggle-fps")
                                    .small()
                                    .label(if self.show_fps { "FPS · on" } else { "FPS" })
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_fps(cx)));
                                if self.show_fps {
                                    btn.primary()
                                } else {
                                    btn.outline()
                                }
                            })
                            .child(
                                Button::new("fake-reset")
                                    .outline()
                                    .small()
                                    .label("Reset")
                                    .disabled(self.active.is_some())
                                    .on_click(cx.listener(|this, _, _, cx| this.fake_reset(cx))),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let eligible = self.books.iter().any(|book| {
            !book.kind.is_empty()
                && matches!(book.status, Status::Queued | Status::Ready | Status::Failed)
        });
        let active = self.active.is_some();
        let needs_conversion = self.books.iter().any(|book| {
            !book.kind.is_empty() && matches!(book.status, Status::Queued | Status::Failed)
        });

        div()
            .h(px(60.))
            .flex_shrink_0()
            .px_6()
            .border_t_1()
            .border_color(colors.border)
            .flex()
            .items_center()
            .child(
                div()
                    .w_full()
                    .max_w(px(CONTENT_MAX_W))
                    .mx_auto()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(div().flex_1().min_w_0().when_some(
                        self.batch_progress(),
                        |view, (done, total, overall)| {
                            let pct = (overall * 100.0).round() as u32;
                            view.child(
                                div()
                                    .w_full()
                                    .max_w(px(360.))
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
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
                                                    .child(format!("{done} of {total} completed")),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(colors.foreground)
                                                    .child(format!("{pct}%")),
                                            ),
                                    )
                                    .child(ProgressMeter::new(overall, px(5.))),
                            )
                        },
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_shrink_0()
                            .when(!active, |view| {
                                view.child(
                                    Button::new("convert-only")
                                        .outline()
                                        .label("Convert only")
                                        .disabled(!needs_conversion || !self.engine_ready())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.start_batch(false, cx)
                                        })),
                                )
                            })
                            .child(if active {
                                Button::new("stop-batch")
                                    .outline()
                                    .label(if self.running {
                                        "Stop after this book"
                                    } else {
                                        "Finishing this book…"
                                    })
                                    .disabled(!self.running)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.running = false;
                                        this.pending.clear();
                                        this.batch_total = this.batch_completed + 1;
                                        cx.notify();
                                    }))
                            } else {
                                Button::new("convert-copy")
                                    .primary()
                                    .icon(I::ArrowRight)
                                    .label("Convert & copy")
                                    .disabled(!eligible || !self.engine_ready())
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.start_batch(true, cx)),
                                    )
                            }),
                    ),
            )
            .into_any_element()
    }

    fn batch_progress(&self) -> Option<(usize, usize, f32)> {
        let active_id = self.active.as_ref()?;
        let total = self
            .batch_total
            .max(self.batch_completed + self.pending.len() + 1);
        if total <= 1 {
            return None;
        }
        let active_frac = self
            .books
            .iter()
            .find(|b| &b.id == active_id)
            .map(|b| b.progress.clamp(0.0, 1.0))
            .unwrap_or(0.0);
        let overall =
            ((self.batch_completed as f32 + active_frac) / (total as f32)).clamp(0.0, 1.0);
        Some((self.batch_completed, total, overall))
    }

    fn queue(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let total = if self.completed_view {
            self.completed_count
        } else {
            self.queued_count
        };

        if !self.completed_view && total == 0 {
            return div()
                .flex_1()
                .min_w_0()
                .h_full()
                .px_6()
                .py_6()
                .flex()
                .items_center()
                .justify_center()
                .child(self.drop_zone(true, cx))
                .into_any_element();
        }

        if self.completed_view && total == 0 {
            return EmptyState::new(I::BookCheck, "No completed books yet").into_any_element();
        }

        let (cache, scroll_handle, search_input, list_id) = if self.completed_view {
            (
                &self.completed_cache,
                self.completed_scroll.clone(),
                &self.completed_search_input,
                "completed-scroll",
            )
        } else {
            (
                &self.queue_cache,
                self.queue_scroll.clone(),
                &self.queue_search_input,
                "queue-scroll",
            )
        };
        let indices = cache.indices.clone();
        let item_kinds = cache.item_kinds.clone();
        let matched = indices.len();
        let query = search_input.read(cx).value();
        let filtering = !query.trim().is_empty();

        let sticky_search = div()
            .w_full()
            .bg(colors.background)
            .pt_2()
            .pb_2p5()
            .occlude()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(search_input)
                        .prefix(icon(I::Search).text_color(colors.muted_foreground))
                        .cleanable(true),
                ),
            )
            .when(filtering, |bar| {
                bar.child(
                    div()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .flex_shrink_0()
                        .child(format!("{matched} of {total}")),
                )
            });

        let mut page = sticky_virtual_page(
            cx.entity().clone(),
            list_id,
            &scroll_handle,
            item_kinds,
            move |this, range, _window, cx| {
                let total_matched = indices.len();
                range
                    .filter_map(|row_ix| {
                        let book_ix = *indices.get(row_ix)?;
                        let cover_path = this.books.get(book_ix)?.cover.clone();
                        let cover_img = this.cover_thumb_for(cover_path.as_deref(), cx);
                        let book = this.books.get(book_ix)?;
                        Some(this.book_row(
                            book,
                            cover_img,
                            row_ix == 0,
                            row_ix + 1 == total_matched,
                            cx,
                        ))
                    })
                    .collect()
            },
        )
        .max_width(px(CONTENT_MAX_W))
        .pad_x(px(24.))
        .pad_top(if self.completed_view {
            px(12.)
        } else {
            px(20.)
        })
        .pad_bottom(px(20.))
        .sticky(sticky_search)
        .sticky_fade(colors.background, px(24.), px(-1.));

        if !self.completed_view {
            page = page.before(self.drop_zone(false, cx));
        }

        if matched == 0 {
            page = page.after(div().py_8().flex().justify_center().child(muted(
                if self.completed_view {
                    "No completed books match your search."
                } else {
                    "No books in the queue match your search."
                },
                cx,
            )));
        }

        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(page)
            .into_any_element()
    }

    fn drop_zone(&self, large: bool, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        if large {
            return div()
                .id("drop-zone")
                .w_full()
                .max_w(px(500.))
                .py(px(48.))
                .px_8()
                .rounded_xl()
                .border_1()
                .border_dashed()
                .border_color(colors.border)
                .bg(colors.secondary)
                .flex()
                .flex_col()
                .items_center()
                .gap_3()
                .drag_over::<ExternalPaths>(move |style, _, _, _| {
                    style.bg(colors.accent).border_color(colors.success)
                })
                .child(
                    div()
                        .size_11()
                        .rounded_lg()
                        .bg(colors.muted)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(Icon::new(I::Upload).size_5()),
                )
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Drop books, PDFs, comics, or folders."),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(colors.muted_foreground)
                        .text_center()
                        .child("EPUB, FB2, DOCX, ODT, MD, HTML, RTF, TXT, TEX, ORG, ADOC, PDF, MOBI/AZW3, KFX, or comic folders/CBZ/CBR/CB7/CBT"),
                )
                .child(
                    div()
                        .mt_2()
                        .flex()
                        .flex_wrap()
                        .justify_center()
                        .gap_2()
                        .child(
                            Button::new("add-comics")
                                .outline()
                                .icon(I::FolderPlus)
                                .label("Comic folder")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.pick(true, window, cx)),
                                ),
                        )
                        .child(
                            Button::new("add-books")
                                .outline()
                                .icon(I::FilePlus)
                                .label("Book files")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.pick(false, window, cx)),
                                ),
                        )
                        .child(
                            Button::new("add-calibre-empty")
                                .outline()
                                .icon(I::BookOpen)
                                .label("Calibre")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_or_pick_calibre(window, cx)
                                })),
                        )
                        .child({
                            let btn = Button::new("add-web-url-empty")
                                .icon(I::Globe)
                                .label("Web URL")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_url_bar(window, cx)
                                }));
                            if self.url_bar_open {
                                btn.primary()
                            } else {
                                btn.outline()
                            }
                        }),
                )
                .when(self.url_bar_open, |zone| {
                    zone.child(self.web_url_bar(cx))
                })
                .into_any_element();
        }

        let mergeable_comics = self
            .books
            .iter()
            .filter(|b| b.status != Status::Complete && b.kind == "comic")
            .count();
        let mergeable_docs = self
            .books
            .iter()
            .filter(|b| {
                b.status != Status::Complete
                    && b.kind == "book"
                    && crate::engine::doc_formats::detect_doc_format(&b.source).is_some()
            })
            .count();

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .mb_1()
            .child(
                div()
                    .id("drop-zone")
                    .w_full()
                    .px_4()
                    .py_3()
                    .rounded_lg()
                    .border_1()
                    .border_dashed()
                    .border_color(colors.border)
                    .bg(colors.secondary)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .drag_over::<ExternalPaths>(move |style, _, _, _| {
                        style.bg(colors.accent).border_color(colors.success)
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2p5()
                            .min_w_0()
                            .child(icon(I::Upload).text_color(colors.muted_foreground))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(colors.muted_foreground)
                                    .truncate()
                                    .child("Drop books, PDFs, comics, or folders."),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .when(mergeable_comics >= 2, |bar| {
                                bar.child(
                                    Button::new("merge-comics")
                                        .outline()
                                        .small()
                                        .icon(I::Layers)
                                        .label(format!("Merge {mergeable_comics}"))
                                        .tooltip("Merge queued comic chapters into one multi-chapter CBZ volume")
                                        .disabled(self.active.is_some() || !self.engine_ready())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.merge_queued_books(true, cx)
                                        })),
                                )
                            })
                            .when(mergeable_comics < 2 && mergeable_docs >= 2, |bar| {
                                bar.child(
                                    Button::new("merge-docs")
                                        .outline()
                                        .small()
                                        .icon(I::Layers)
                                        .label(format!("Merge {mergeable_docs}"))
                                        .tooltip("Merge queued documents into one multi-chapter EPUB anthology")
                                        .disabled(self.active.is_some() || !self.engine_ready())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.merge_queued_books(false, cx)
                                        })),
                                )
                            })
                            .child({
                                let btn = Button::new("add-web-url")
                                    .small()
                                    .icon(I::Globe)
                                    .label("Web URL")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_url_bar(window, cx)
                                    }));
                                if self.url_bar_open {
                                    btn.primary()
                                } else {
                                    btn.outline()
                                }
                            })
                            .child(
                                Button::new("add-calibre")
                                    .outline()
                                    .small()
                                    .icon(I::BookOpen)
                                    .label("Calibre")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_or_pick_calibre(window, cx)
                                    })),
                            )
                            .child(
                                Button::new("add-comics")
                                    .outline()
                                    .small()
                                    .icon(I::FolderPlus)
                                    .label("Comic folder")
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.pick(true, window, cx)),
                                    ),
                            )
                            .child(
                                Button::new("add-books")
                                    .outline()
                                    .small()
                                    .icon(I::FilePlus)
                                    .label("Book files")
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.pick(false, window, cx)),
                                    ),
                            ),
                    ),
            )
            .when(self.url_bar_open, |wrap| wrap.child(self.web_url_bar(cx)))
            .into_any_element()
    }

    fn web_url_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        div()
            .w_full()
            .p_2p5()
            .rounded_lg()
            .border_1()
            .border_color(colors.border)
            .bg(colors.background)
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w_0().child(Input::new(&self.url_input)))
            .child(
                Button::new("import-url-go")
                    .primary()
                    .label(if self.url_importing {
                        "Fetching…"
                    } else {
                        "Import article"
                    })
                    .disabled(self.url_importing || !self.engine_ready())
                    .on_click(
                        cx.listener(|this, _, window, cx| this.submit_web_article_url(window, cx)),
                    ),
            )
            .into_any_element()
    }

    fn book_row(
        &self,
        book: &Book,
        cover_img: Option<Arc<RenderImage>>,
        is_first: bool,
        is_last: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let id = book.id.clone();
        let id_ctx = id.clone();
        let color = match book.status {
            Status::Complete => colors.success,
            Status::Failed => colors.warning,
            _ => colors.muted_foreground,
        };
        let preset_name = book
            .typography_preset_id
            .as_deref()
            .and_then(|pid| self.settings.preset_by_id(pid))
            .map(|p| p.name.as_str());
        let subtitle_text = if book.kind == "comic" {
            let label = if book.direction == "rtl" {
                "Manga"
            } else {
                "Comic"
            };
            format!(
                "{label} · {} pages · {}",
                book.pages,
                human_bytes(book.source_bytes)
            )
        } else if book.kind.is_empty() {
            if book.status == Status::Inspecting {
                "Reading files…".into()
            } else {
                "Unrecognized item".into()
            }
        } else if let Some(preset) = preset_name {
            format!("Book · {} · {preset}", human_bytes(book.source_bytes))
        } else {
            format!("Book · {}", human_bytes(book.source_bytes))
        };

        // Keep exact uniform vertical chrome across first/middle/last rows
        // (1px top border + 11px top padding == 12px top padding) so virtualized
        // row heights stay pixel-exact with zero hairline gaps or overlaps.
        div()
            .id(SharedString::from(id.clone()))
            .w_full()
            .px_3()
            .pb(px(12.))
            .border_x_1()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.background)
            .when(is_first, |row| row.pt(px(11.)).border_t_1().rounded_t_lg())
            .when(!is_first, |row| row.pt(px(12.)))
            .when(is_last, |row| row.rounded_b_lg())
            .cursor_pointer()
            .hover(move |style| style.bg(colors.secondary))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_book_details_window(id.clone(), cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.show_book_context_menu(&id_ctx, event.position, window, cx);
                }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        BookCoverThumb::new(cover_img, px(42.), px(58.))
                            .contain()
                            .borderless(),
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
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate()
                                    .child(book.title.clone()),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(colors.muted_foreground)
                                    .truncate()
                                    .child(subtitle_text),
                            )
                            .child({
                                let status_line =
                                    if book.status == Status::Failed && !book.message.is_empty() {
                                        book.message.clone()
                                    } else if book.status.active() && !book.message.is_empty() {
                                        format!("{} · {}", book.status.label(), book.message)
                                    } else {
                                        book.status.label().to_owned()
                                    };
                                div()
                                    .text_xs()
                                    .text_color(color)
                                    .truncate()
                                    .child(status_line)
                            }),
                    )
                    .when(
                        book.status.active() && book.status != Status::Inspecting,
                        |view| {
                            let pct = (book.progress.clamp(0.0, 1.0) * 100.0).round() as u32;
                            view.child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.foreground)
                                    .flex_shrink_0()
                                    .child(format!("{pct}%")),
                            )
                        },
                    )
                    .when(book.status == Status::Complete, |view| {
                        view.child(icon(I::CircleCheck).text_color(colors.success))
                    })
                    .when(book.status == Status::Failed, |view| {
                        view.child(icon(I::CircleAlert).text_color(colors.warning))
                    }),
            )
            .when(
                book.status.active() && book.status != Status::Inspecting,
                |view| {
                    view.child(
                        div()
                            .mt_3()
                            .child(ProgressMeter::new(book.progress, px(6.))),
                    )
                },
            )
            .into_any_element()
    }
}
