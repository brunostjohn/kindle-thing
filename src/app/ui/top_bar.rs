use super::super::*;
use super::{CONTENT_MAX_W, icon};
use crate::model::human_bytes;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, *},
};

impl KindleThing {
    pub(super) fn top_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let queued = self.queued_count;
        let complete = self.completed_count;
        let device_online = self.is_device_online();

        let device_label: SharedString = match self.device_action {
            Some(DeviceAction::Connecting) => "Connecting…".into(),
            Some(DeviceAction::Ejecting) => "Ejecting…".into(),
            None if self.connected => self.device_name.clone().into(),
            None if self.device_detected && self.device_ejected => "Safe to unplug".into(),
            None if self.device_detected => self.device_name.clone().into(),
            None => "No Kindle".into(),
        };
        let device_sub: Option<String> = match self.device_action {
            None if self.connected => Some(if let Some(free) = self.device_free_bytes {
                format!("{} free", human_bytes(free))
            } else {
                "Connected".into()
            }),
            None if self.device_detected && !self.device_ejected => {
                Some(if let Some(free) = self.device_free_bytes {
                    format!("{} free", human_bytes(free))
                } else {
                    "Ready".into()
                })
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
                                !self.completed_view
                                    && !self.device_view
                                    && !self.calibre_view
                                    && !self.reader_notes_view
                                    && !self.online_search_view,
                                false,
                                cx,
                            ))
                            .child(self.view_tab(
                                "tab-complete",
                                "Completed",
                                complete,
                                self.completed_view
                                    && !self.device_view
                                    && !self.calibre_view
                                    && !self.reader_notes_view
                                    && !self.online_search_view,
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
                            .when_some(self.top_bar_downloads_pill(cx), |view, pill| {
                                view.child(pill)
                            })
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
                                        if this.device_view {
                                            this.device_view = false;
                                            this.selection_anchor = None;
                                            this.focused_row_index = None;
                                            cx.notify();
                                        } else {
                                            this.open_device_view(cx);
                                        }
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
                                Button::new("open-command-palette")
                                    .ghost()
                                    .icon(I::Command)
                                    .tooltip(if cfg!(target_os = "macos") {
                                        "Command Palette (⌘K)"
                                    } else {
                                        "Command Palette (Ctrl+K)"
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_command_palette(window, cx);
                                    })),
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

    pub(super) fn notice_banner(&self, cx: &mut Context<Self>) -> Option<Div> {
        let notice = self.notice.clone()?;
        let colors = cx.theme().colors;
        Some(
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
    }

    fn top_bar_downloads_pill(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dl = &self.online_search.downloads;
        let active = self.online_search.active_download_count();
        let failed = dl.failed_count;
        if dl.tasks.is_empty() {
            return None;
        }
        let colors = cx.theme().colors;
        let on_downloads = self.online_search_view && self.online_search.show_downloads;
        let pct = (dl.aggregate_progress.clamp(0.0, 1.0) * 100.0).round() as u32;
        let label = if active > 0 {
            if pct > 0 {
                format!("Downloading ({active}) · {pct}%")
            } else {
                format!("Downloading ({active})")
            }
        } else if failed > 0 {
            format!("{failed} download failed")
        } else {
            format!("Downloads ({})", dl.completed_count)
        };
        let dot_color = if active > 0 {
            colors.primary
        } else if failed > 0 {
            colors.warning
        } else {
            colors.success
        };
        let fill_frac = dl.aggregate_progress.clamp(0.0, 1.0);
        Some(
            div()
                .id("top-bar-downloads-pill")
                .relative()
                .overflow_hidden()
                .h_8()
                .px_2p5()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(if on_downloads {
                    colors.ring
                } else {
                    colors.border
                })
                .bg(if on_downloads {
                    colors.accent
                } else {
                    colors.secondary
                })
                .cursor_pointer()
                .hover(move |s| s.bg(colors.secondary_hover))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.open_online_downloads(cx);
                }))
                .flex()
                .items_center()
                .gap_1p5()
                .flex_shrink_0()
                .child(div().size_2().rounded_full().bg(dot_color))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.foreground)
                        .child(label),
                )
                .when(active > 0, |pill| {
                    pill.child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .h(px(2.5))
                            .bg(colors.border.opacity(0.6))
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(fill_frac.max(0.04)))
                                    .bg(colors.primary),
                            ),
                    )
                })
                .into_any_element(),
        )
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
                if this.completed_view != target_completed
                    || this.device_view
                    || this.calibre_view
                    || this.reader_notes_view
                    || this.online_search_view
                {
                    this.completed_view = target_completed;
                    this.device_view = false;
                    this.calibre_view = false;
                    this.reader_notes_view = false;
                    this.online_search_view = false;
                    this.selection_anchor = None;
                    this.focused_row_index = None;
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
}
