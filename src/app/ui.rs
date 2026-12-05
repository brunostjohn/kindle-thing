use super::*;
use crate::model::human_bytes;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, input::Input, switch::Switch, *},
};

const CONTENT_MAX_W: f32 = 860.0;

pub(super) fn muted(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

pub(super) fn icon(name: I) -> Icon {
    Icon::new(name).size_4()
}

impl Render for KindleThing {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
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

            div()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .flex()
                .child(main)
                .when(
                    !self.device_view && !self.calibre_view && self.selected.is_some(),
                    |view| view.child(self.details(window, cx)),
                )
                .into_any_element()
        };

        div()
            .id("kindle-thing")
            .track_focus(&self.focus)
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
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                if let Some((start_x, start_w)) = this.details_resizing {
                    let max_w = Self::max_details_width(window);
                    let delta = start_x - f32::from(event.position.x);
                    this.details_width = (start_w + delta).clamp(240.0, max_w);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this.details_resizing.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this.details_resizing.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .child(self.title_bar(cx))
            .child(body)
    }
}

impl KindleThing {
    fn title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        TitleBar::new()
            .bg(cx.theme().background)
            .border_color(cx.theme().border)
            .on_close_window(move |_, window, cx| {
                let allow = weak
                    .update(cx, |this, cx| this.can_close(cx))
                    .unwrap_or(true);
                if allow {
                    window.remove_window();
                }
            })
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cx.theme().muted_foreground)
                    .child(if cfg!(feature = "fake-ui") {
                        "Kindle Thing · Fake UI Mode"
                    } else {
                        "Kindle Thing"
                    }),
            )
    }

    fn top_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let queued = self
            .books
            .iter()
            .filter(|book| book.status != Status::Complete)
            .count();
        let complete = self.books.len() - queued;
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
                                        this.flush_metadata();
                                        this.device_view = !this.device_view;
                                        if this.device_view {
                                            this.calibre_view = false;
                                            this.selected = None;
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
                                            colors.border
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
                div()
                    .p_4()
                    .when(!last, |el| el.border_b_1().border_color(colors.border))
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
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
                            .child(muted(description, cx)),
                    )
                    .child(
                        Switch::new(id)
                            .checked(enabled)
                            .disabled(busy)
                            .color(colors.primary)
                            .accessibility_label(title)
                            .on_change(cx.listener(move |this, _, _, cx| on_toggle(this, cx))),
                    )
            };

        let section = |label: &'static str, content: AnyElement| {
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
                        .child(label),
                )
                .child(content)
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
            .child(
                div()
                    .id("settings-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_6()
                    .py_6()
                    .child(
                        div()
                            .w_full()
                            .max_w(px(CONTENT_MAX_W))
                            .mx_auto()
                            .flex()
                            .flex_col()
                            .gap_5()
                            .child(updates_card)
                            .child(section(
                                "Comic & manga image processing",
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
                                            .border_b_1()
                                            .border_color(colors.border)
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
                                                            .text_sm()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .child("Double-page spreads"),
                                                    )
                                                    .child(muted(
                                                        "How wide two-page spreads are handled",
                                                        cx,
                                                    )),
                                            )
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
                                                    .child(spread_option(
                                                        "spread-keep",
                                                        "Keep",
                                                        SpreadMode::Keep,
                                                    ))
                                                    .child(spread_option(
                                                        "spread-split",
                                                        "Split",
                                                        SpreadMode::Split,
                                                    ))
                                                    .child(spread_option(
                                                        "spread-rotate",
                                                        "Rotate",
                                                        SpreadMode::Rotate,
                                                    )),
                                            ),
                                    )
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
                                    ))
                                    .into_any_element(),
                            ))
                            .child(section(
                                "Comic & manga KFX layout",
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
                                            .border_b_1()
                                            .border_color(colors.border)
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
                                                            .text_sm()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .child("Panel navigation"),
                                                    )
                                                    .child(muted(
                                                        "Virtual Panels (Kindle Manga) or auto-detected Guided View",
                                                        cx,
                                                    )),
                                            )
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
                                                    .child(panel_option(
                                                        "panel-virtual",
                                                        ComicPanelMode::VirtualPanels,
                                                    ))
                                                    .child(panel_option(
                                                        "panel-guided",
                                                        ComicPanelMode::GuidedView,
                                                    ))
                                                    .child(panel_option(
                                                        "panel-off",
                                                        ComicPanelMode::Off,
                                                    )),
                                            ),
                                    )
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
                                    ))
                                    .into_any_element(),
                            ))
                            .child(section(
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
                                    ))
                                    .into_any_element(),
                            ))
                            .child(section(
                                "Reading typography & CSS",
                                self.typography_card(cx),
                            )),
                    ),
            )
            .into_any_element()
    }

    fn typography_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let busy = self.active.is_some();
        let cfg = &self.settings.typography;
        let active_preset = cfg.preset;

        type PillAction = Box<dyn Fn(&mut KindleThing, &mut Context<KindleThing>)>;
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
                .when(!busy, |el| el.cursor_pointer())
                .when(selected, |el| {
                    el.bg(colors.background).text_color(colors.foreground)
                })
                .when(!selected, |el| {
                    el.text_color(colors.muted_foreground).when(!busy, |el| {
                        el.hover(move |s| s.text_color(colors.foreground))
                    })
                })
                .when(!busy, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)))
                })
                .child(label)
        };

        let segmented = |items: Vec<Stateful<Div>>| {
            div()
                .p(px(3.))
                .rounded(cx.theme().radius)
                .bg(colors.muted)
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .children(items)
        };

        let preset_pills: Vec<_> = ReadingPreset::all()
            .iter()
            .copied()
            .map(|preset| {
                let id: &'static str = match preset {
                    ReadingPreset::Publisher => "typo-preset-publisher",
                    ReadingPreset::Novel => "typo-preset-novel",
                    ReadingPreset::Modern => "typo-preset-modern",
                    ReadingPreset::Compact => "typo-preset-compact",
                    ReadingPreset::Accessible => "typo-preset-accessible",
                    ReadingPreset::Technical => "typo-preset-technical",
                };
                pill(
                    id,
                    preset.label(),
                    active_preset == preset,
                    Box::new(move |this, cx| this.set_reading_preset(preset, cx)),
                )
            })
            .collect();

        let align_pills = vec![
            pill(
                "typo-align-auto",
                "Auto",
                cfg.justify_text.is_none(),
                Box::new(|this, cx| this.set_typography_justify(None, cx)),
            ),
            pill(
                "typo-align-justify",
                "Justify",
                cfg.justify_text == Some(true),
                Box::new(|this, cx| this.set_typography_justify(Some(true), cx)),
            ),
            pill(
                "typo-align-left",
                "Left",
                cfg.justify_text == Some(false),
                Box::new(|this, cx| this.set_typography_justify(Some(false), cx)),
            ),
        ];

        let lh_pills = [
            ("typo-lh-auto", "Auto", 0u16),
            ("typo-lh-132", "1.32×", 132),
            ("typo-lh-150", "1.5×", 150),
            ("typo-lh-165", "1.65×", 165),
            ("typo-lh-175", "1.75×", 175),
            ("typo-lh-200", "2.0×", 200),
        ]
        .into_iter()
        .map(|(id, label, pct)| {
            pill(
                id,
                label,
                cfg.line_height_pct == pct,
                Box::new(move |this, cx| this.set_typography_line_height(pct, cx)),
            )
        })
        .collect();

        let indent_pills = [
            ("typo-ind-0", "0", 0u16),
            ("typo-ind-100", "1.0em", 100),
            ("typo-ind-120", "1.2em", 120),
            ("typo-ind-150", "1.5em", 150),
        ]
        .into_iter()
        .map(|(id, label, pct)| {
            pill(
                id,
                label,
                cfg.paragraph_indent_pct == pct,
                Box::new(move |this, cx| this.set_typography_para_indent(pct, cx)),
            )
        })
        .collect();

        let spacing_pills = [
            ("typo-sp-0", "0", 0u16),
            ("typo-sp-20", "0.2em", 20),
            ("typo-sp-60", "0.6em", 60),
            ("typo-sp-85", "0.85em", 85),
        ]
        .into_iter()
        .map(|(id, label, pct)| {
            pill(
                id,
                label,
                cfg.paragraph_spacing_pct == pct,
                Box::new(move |this, cx| this.set_typography_para_spacing(pct, cx)),
            )
        })
        .collect();

        let tracking_pills = [
            ("typo-ls-0", "0", 0u16),
            ("typo-ls-20", "+0.02em", 20),
            ("typo-ls-30", "+0.03em", 30),
            ("typo-ls-50", "+0.05em", 50),
        ]
        .into_iter()
        .map(|(id, label, ms)| {
            pill(
                id,
                label,
                cfg.letter_spacing_milli_em == ms,
                Box::new(move |this, cx| this.set_typography_letter_spacing(ms, cx)),
            )
        })
        .collect();

        let code_pills = [
            ("typo-code-85", "85%", 85u16),
            ("typo-code-92", "92%", 92),
            ("typo-code-100", "100%", 100),
        ]
        .into_iter()
        .map(|(id, label, pct)| {
            pill(
                id,
                label,
                cfg.code_font_scale_pct == pct,
                Box::new(move |this, cx| this.set_typography_code_scale(pct, cx)),
            )
        })
        .collect();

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
                    .border_b_1()
                    .border_color(colors.border)
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(280.))
                            .flex()
                            .flex_col()
                            .gap_2p5()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child("Reading preset"),
                                    )
                                    .when(!cfg.is_noop(), |row| {
                                        row.child(
                                            Button::new("typo-reset")
                                                .outline()
                                                .small()
                                                .label("Reset")
                                                .disabled(busy)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.reset_typography(window, cx)
                                                })),
                                        )
                                    }),
                            )
                            .child(segmented(preset_pills))
                            .child(muted(active_preset.description(), cx)),
                    )
                    .when_some(self.typography_preview_path.clone(), |row, preview_path| {
                        row.child(
                            div()
                                .w(px(238.))
                                .h(px(147.))
                                .flex_shrink_0()
                                .rounded_md()
                                .border_1()
                                .border_color(colors.border)
                                .overflow_hidden()
                                .bg(colors.secondary)
                                .child(
                                    img(preview_path)
                                        .w_full()
                                        .h_full()
                                        .object_fit(ObjectFit::Contain),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .p_4()
                    .border_b_1()
                    .border_color(colors.border)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("Line height"),
                            )
                            .child(muted("Vertical spacing between lines of body text", cx)),
                    )
                    .child(segmented(lh_pills)),
            )
            .child(
                div()
                    .p_4()
                    .border_b_1()
                    .border_color(colors.border)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("Paragraph alignment"),
                            )
                            .child(muted("Override book justification or keep publisher style", cx)),
                    )
                    .child(segmented(align_pills)),
            )
            .child(
                div()
                    .p_4()
                    .border_b_1()
                    .border_color(colors.border)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("Indent"),
                            )
                            .child(segmented(indent_pills)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("Spacing"),
                            )
                            .child(segmented(spacing_pills)),
                    ),
            )
            .child(
                div()
                    .p_4()
                    .border_b_1()
                    .border_color(colors.border)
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
                            .gap_0p5()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("Chapter drop caps"),
                            )
                            .child(muted(
                                "Style the first letter of each chapter's opening paragraph as a 3-line drop cap",
                                cx,
                            )),
                    )
                    .child(
                        Switch::new("setting-typo-drop-caps")
                            .checked(cfg.drop_caps)
                            .disabled(busy)
                            .color(colors.primary)
                            .accessibility_label("Chapter drop caps")
                            .on_change(
                                cx.listener(|this, _, _, cx| this.toggle_typography_drop_caps(cx)),
                            ),
                    ),
            )
            .child(
                div()
                    .p_4()
                    .border_b_1()
                    .border_color(colors.border)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("Letter spacing"),
                            )
                            .child(segmented(tracking_pills)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("Code size"),
                            )
                            .child(segmented(code_pills)),
                    ),
            )
            .child(
                div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child("Custom CSS"),
                    )
                    .child(Input::new(&self.custom_css_input))
                    .child(muted(
                        "Appended after preset rules for EPUB, FB2, DOCX, ODT, Markdown, HTML, LaTeX, Org, AsciiDoc, MOBI, and reflowable PDF",
                        cx,
                    )),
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
                view.child(
                    div()
                        .h(px(4.))
                        .w_full()
                        .rounded_full()
                        .bg(colors.border)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(relative(frac))
                                .rounded_full()
                                .bg(colors.foreground),
                        ),
                )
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
                    this.flush_metadata();
                    this.completed_view = target_completed;
                    this.device_view = false;
                    this.calibre_view = false;
                    this.selected = None;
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
            _ if can_talk => "Click Refresh to read storage and books from your Kindle.".into(),
            _ => {
                "Plug in your Kindle with a USB data cable to manage books, fonts, and highlights."
                    .into()
            }
        };

        let section = |label: SharedString, content: AnyElement| {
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
                        .child(label),
                )
                .child(content)
        };

        div()
            .id("device-scroll")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .px_6()
            .py_6()
            .child(
                div()
                    .w_full()
                    .max_w(px(CONTENT_MAX_W))
                    .mx_auto()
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
                                    .justify_between()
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
                                    .child(
                                        Button::new("device-refresh")
                                            .outline()
                                            .small()
                                            .icon(I::RefreshCw)
                                            .label(if self.device_loading {
                                                "Loading…"
                                            } else {
                                                "Refresh"
                                            })
                                            .disabled(busy || !can_talk)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.refresh_device_manager(cx)
                                            })),
                                    ),
                            )
                            .when_some(used_frac, |card, frac| {
                                card.child(
                                    div()
                                        .h(px(6.))
                                        .w_full()
                                        .rounded_full()
                                        .bg(colors.border)
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .h_full()
                                                .w(relative(frac))
                                                .rounded_full()
                                                .bg(colors.foreground),
                                        ),
                                )
                            }),
                    )
                    .child(section(
                        "Tools".into(),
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
                                    .border_b_1()
                                    .border_color(colors.border)
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_4()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child("Custom reading fonts"),
                                            )
                                            .child(muted(
                                                "Install .ttf or .otf fonts into your Kindle's fonts/ folder",
                                                cx,
                                            )),
                                    )
                                    .child(
                                        Button::new("install-kindle-fonts")
                                            .outline()
                                            .small()
                                            .icon(I::Type)
                                            .label("Install fonts…")
                                            .disabled(busy || !can_talk)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.pick_install_fonts(window, cx)
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .p_4()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_4()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child("Highlights & notes (My Clippings.txt)"),
                                            )
                                            .child(muted(
                                                "Extract and deduplicate your Kindle highlights into Markdown and JSON",
                                                cx,
                                            )),
                                    )
                                    .child(
                                        Button::new("extract-kindle-clippings")
                                            .outline()
                                            .small()
                                            .icon(I::Highlighter)
                                            .label("Export highlights…")
                                            .disabled(busy || !can_talk)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.pick_extract_clippings(window, cx)
                                            })),
                                    ),
                            )
                            .into_any_element(),
                    ))
                    .child(section(
                        format!("Books in Kindle Thing ({})", self.device_books.len()).into(),
                        div()
                            .rounded_lg()
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.background)
                            .flex()
                            .flex_col()
                            .when(self.device_books.is_empty(), |card| {
                                card.child(div().p_4().child(muted(
                                    if self.device_loading {
                                        "Reading books from Kindle…"
                                    } else if can_talk {
                                        "No books found in documents/Kindle Thing/ yet."
                                    } else {
                                        "Connect your Kindle to browse and remove books."
                                    },
                                    cx,
                                )))
                            })
                            .children(self.device_books.iter().enumerate().map(|(idx, entry)| {
                                let fname = entry.filename.clone();
                                let is_last = idx + 1 == self.device_books.len();
                                div()
                                    .px_4()
                                    .py_3()
                                    .when(!is_last, |r| r.border_b_1().border_color(colors.border))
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
                                        Button::new(SharedString::from(format!(
                                            "del-dev-book-{idx}"
                                        )))
                                        .outline()
                                        .small()
                                        .label("Delete")
                                        .disabled(busy)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.delete_device_book(fname.clone(), cx)
                                        })),
                                    )
                            }))
                            .into_any_element(),
                    )),
            )
            .into_any_element()
    }

    fn calibre_browser_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let query = self.calibre_search_input.read(cx).value().to_string();
        let matched = crate::engine::calibre::search_calibre_books(&self.calibre_books, &query);
        let match_count = matched.len();
        let total_count = self.calibre_books.len();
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

        let section = |label: SharedString, content: AnyElement| {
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
                        .child(label),
                )
                .child(content)
        };

        let matched_owned: Vec<CalibreBookEntry> = matched.iter().map(|e| (*e).clone()).collect();
        let unqueued_count = matched_owned
            .iter()
            .filter(|e| !self.is_calibre_entry_in_queue(e))
            .count();

        div()
            .id("calibre-scroll")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .px_6()
            .py_6()
            .child(
                div()
                    .w_full()
                    .max_w(px(CONTENT_MAX_W))
                    .mx_auto()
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
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2p5()
                                            .min_w_0()
                                            .child(icon(I::BookOpen))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .min_w_0()
                                                    .child(
                                                        div()
                                                            .text_sm()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .truncate()
                                                            .child(lib_label),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(colors.muted_foreground)
                                                            .truncate()
                                                            .child(if self.calibre_loading {
                                                                "Scanning Calibre metadata.opf sidecars…".to_owned()
                                                            } else {
                                                                lib_path_text
                                                            }),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                Button::new("calibre-change-folder")
                                                    .outline()
                                                    .small()
                                                    .icon(I::FolderOpen)
                                                    .label("Change library…")
                                                    .disabled(self.calibre_loading)
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.pick_calibre_library(window, cx)
                                                    })),
                                            )
                                            .child(
                                                Button::new("calibre-close")
                                                    .outline()
                                                    .small()
                                                    .label("Back to queue")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.calibre_view = false;
                                                        cx.notify();
                                                    })),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .child(Input::new(&self.calibre_search_input)),
                                    )
                                    .child(
                                        Button::new("calibre-import-all")
                                            .primary()
                                            .label(if unqueued_count > 0 {
                                                format!("Import {unqueued_count}")
                                            } else {
                                                "All queued".into()
                                            })
                                            .disabled(
                                                self.calibre_loading || unqueued_count == 0,
                                            )
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.import_calibre_entries(
                                                    matched_owned.clone(),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    ),
                            ),
                    )
                    .child(section(
                        if query.trim().is_empty() {
                            format!("Library books ({total_count})").into()
                        } else {
                            format!("Matching books ({match_count} of {total_count})").into()
                        },
                        div()
                            .rounded_lg()
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.background)
                            .flex()
                            .flex_col()
                            .when(self.calibre_loading, |card| {
                                card.child(div().p_4().child(muted(
                                    "Scanning folders for metadata.opf and cover.jpg…",
                                    cx,
                                )))
                            })
                            .when(!self.calibre_loading && matched.is_empty(), |card| {
                                card.child(div().p_4().child(muted(
                                    if total_count == 0 {
                                        "No convertible books found in this Calibre library."
                                    } else {
                                        "No books match your search."
                                    },
                                    cx,
                                )))
                            })
                            .children(matched.into_iter().take(200).enumerate().map(
                                |(idx, entry)| {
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
                                        let filled = "★".repeat(stars.min(5) as usize);
                                        sub_parts.push(filled);
                                    }
                                    let tags_preview: Option<String> = (!entry.tags.is_empty())
                                        .then(|| {
                                            entry
                                                .tags
                                                .iter()
                                                .take(4)
                                                .cloned()
                                                .collect::<Vec<_>>()
                                                .join(" · ")
                                        });
                                    div()
                                        .px_4()
                                        .py_3()
                                        .when(idx > 0, |row| {
                                            row.border_t_1().border_color(colors.border)
                                        })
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
                                                .child(
                                                    div()
                                                        .w(px(34.))
                                                        .h(px(48.))
                                                        .flex_shrink_0()
                                                        .rounded_sm()
                                                        .border_1()
                                                        .border_color(colors.border)
                                                        .bg(colors.secondary)
                                                        .overflow_hidden()
                                                        .when_some(
                                                            entry.cover_path.clone(),
                                                            |box_el, cov| {
                                                                box_el.child(
                                                                    img(cov)
                                                                        .w_full()
                                                                        .h_full()
                                                                        .object_fit(
                                                                            ObjectFit::Cover,
                                                                        ),
                                                                )
                                                            },
                                                        ),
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
                                                                .child(entry.title.clone()),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(
                                                                    colors.muted_foreground,
                                                                )
                                                                .truncate()
                                                                .child(sub_parts.join(" · ")),
                                                        )
                                                        .when_some(tags_preview, |col, tags| {
                                                            col.child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(
                                                                        colors.muted_foreground,
                                                                    )
                                                                    .truncate()
                                                                    .child(tags),
                                                            )
                                                        }),
                                                ),
                                        )
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "calibre-add-{idx}"
                                            )))
                                            .outline()
                                            .small()
                                            .label(if already { "In queue" } else { "Add" })
                                            .disabled(already)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.import_calibre_entries(
                                                    vec![entry_clone.clone()],
                                                    window,
                                                    cx,
                                                );
                                            })),
                                        )
                                },
                            ))
                            .into_any_element(),
                    )),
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
                                    .child(
                                        div()
                                            .h(px(5.))
                                            .w_full()
                                            .rounded_full()
                                            .bg(colors.border)
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .h_full()
                                                    .w(relative(overall))
                                                    .rounded_full()
                                                    .bg(colors.foreground),
                                            ),
                                    ),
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
        let visible: Vec<_> = self
            .books
            .iter()
            .filter(|book| (book.status == Status::Complete) == self.completed_view)
            .collect();

        if !self.completed_view && visible.is_empty() {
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

        if self.completed_view && visible.is_empty() {
            return div()
                .flex_1()
                .min_w_0()
                .h_full()
                .px_6()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(colors.muted_foreground)
                .child(Icon::new(I::BookCheck).size_8())
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.foreground)
                        .child("No completed books yet"),
                )
                .into_any_element();
        }

        div()
            .id("queue-scroll")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .px_6()
            .py_5()
            .child(
                div()
                    .w_full()
                    .max_w(px(CONTENT_MAX_W))
                    .mx_auto()
                    .when(!self.completed_view, |view| {
                        view.child(self.drop_zone(false, cx))
                    })
                    .children(visible.into_iter().map(|book| self.book_row(book, cx))),
            )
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
                        .child("Drop books here"),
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
            .flex()
            .flex_col()
            .gap_2()
            .mb_4()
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
                                    .child("Drop comic folders, CBZ/CBR/CB7/CBT, or book files"),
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

    fn book_row(&self, book: &Book, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let id = book.id.clone();
        let selected = self.selected.as_ref() == Some(&id);
        let color = match book.status {
            Status::Complete => colors.success,
            Status::Failed => colors.warning,
            _ => colors.muted_foreground,
        };
        div()
            .id(SharedString::from(id.clone()))
            .p_3()
            .mb_2()
            .rounded_lg()
            .border_1()
            .border_color(if selected { colors.ring } else { colors.border })
            .bg(if selected {
                colors.secondary
            } else {
                colors.background
            })
            .cursor_pointer()
            .hover(move |style| style.bg(colors.secondary))
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.selected.as_deref() == Some(id.as_str()) {
                    this.clear_selection(cx);
                } else {
                    this.select(id.clone(), window, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .w(px(42.))
                            .h(px(58.))
                            .flex_shrink_0()
                            .rounded_sm()
                            .overflow_hidden()
                            .bg(colors.muted)
                            .when_some(book.cover.clone(), |view, path| {
                                view.child(img(path).size_full().object_fit(ObjectFit::Contain))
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
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate()
                                    .child(book.title.clone()),
                            )
                            .child(muted(
                                if book.kind == "comic" {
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
                                } else {
                                    format!("Book · {}", human_bytes(book.source_bytes))
                                },
                                cx,
                            ))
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
                            .h(px(6.))
                            .w_full()
                            .rounded_full()
                            .bg(colors.border)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(book.progress.clamp(0.0, 1.0)))
                                    .rounded_full()
                                    .bg(colors.foreground),
                            ),
                    )
                },
            )
            .into_any_element()
    }
}
