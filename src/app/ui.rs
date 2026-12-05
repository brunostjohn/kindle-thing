use super::*;
use crate::model::human_bytes;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, switch::Switch, *},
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let body = if self.settings_view {
            self.settings_screen(cx)
        } else {
            let main = div()
                .flex_1()
                .min_w_0()
                .h_full()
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
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .flex()
                        .child(self.queue(cx)),
                )
                .child(self.footer(cx));

            div()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .flex()
                .child(main)
                .when(self.selected.is_some(), |view| view.child(self.details(cx)))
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
            .on_action(cx.listener(|this, _: &crate::Quit, _, cx| {
                if this.can_close(cx) {
                    cx.quit();
                }
            }))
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
        let device_sub: Option<&'static str> = match self.device_action {
            None if self.connected => Some("Connected"),
            None if self.device_detected && !self.device_ejected => Some("Ready"),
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
                                !self.completed_view,
                                false,
                                cx,
                            ))
                            .child(self.view_tab(
                                "tab-complete",
                                "Completed",
                                complete,
                                self.completed_view,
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
                                    .h_8()
                                    .px_3()
                                    .rounded(cx.theme().radius)
                                    .border_1()
                                    .border_color(colors.border)
                                    .bg(colors.secondary)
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
                                    .on_click(cx.listener(|this, _, _, _| {
                                        this.open_output_folder()
                                    })),
                            )
                            .child(
                                Button::new("open-settings")
                                    .ghost()
                                    .icon(I::Settings)
                                    .tooltip("Settings")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_settings(cx)
                                    })),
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
                    el.text_color(colors.muted_foreground)
                        .when(!busy, |el| el.hover(move |s| s.text_color(colors.foreground)))
                })
                .when(!busy, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| this.set_spread_mode(mode, cx)))
                })
                .child(label)
        };

        let toggle_row = |id: &'static str,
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
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child(title),
                        )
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
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_settings(cx)
                                    })),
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
                            .gap_4()
                            .child(updates_card)
                            .child(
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
                                    )),
                            ),
                    ),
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
                if this.completed_view != target_completed {
                    this.flush_metadata();
                    this.completed_view = target_completed;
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
                    .items_center()
                    .justify_between()
                    .gap_3()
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
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.fake_toggle_usb(cx)
                                    })),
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
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .when_some(self.batch_progress(), |view, (done, total, overall)| {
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
                                                        .child(format!(
                                                            "{done} of {total} completed"
                                                        )),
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
                            }),
                    )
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
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.start_batch(true, cx)
                                    }))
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
        let overall = ((self.batch_completed as f32 + active_frac) / (total as f32)).clamp(0.0, 1.0);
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
                        .child("Comic folders, CBZ, EPUB, MOBI, AZW3, or KFX"),
                )
                .child(
                    div()
                        .mt_2()
                        .flex()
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
                        ),
                )
                .into_any_element();
        }

        div()
            .id("drop-zone")
            .w_full()
            .px_4()
            .py_3()
            .mb_4()
            .rounded_lg()
            .border_1()
            .border_dashed()
            .border_color(colors.border)
            .bg(colors.secondary)
            .flex()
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
                            .child("Drop comic folders, CBZ, or book files"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_shrink_0()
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
                                let status_line = if book.status == Status::Failed
                                    && !book.message.is_empty()
                                {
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
