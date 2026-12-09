use super::super::components::{SectionCard, SettingRow};
use super::super::*;
use super::muted;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, input::Input, *},
};

impl KindleThing {
    pub(super) fn zlib_settings_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let engine_ready = self.engine_ready();
        let auth_busy = self.zlib_auth_busy;
        let signed_in = self.zlib_session.is_authenticated();
        let max_parallel = self.settings.max_parallel_downloads;

        let account_section: AnyElement = if signed_in {
            let identity_label = if !self.zlib_session.name.trim().is_empty()
                && !self.zlib_session.email.trim().is_empty()
            {
                format!("{} ({})", self.zlib_session.name, self.zlib_session.email)
            } else if !self.zlib_session.email.trim().is_empty() {
                self.zlib_session.email.clone()
            } else {
                format!("User #{}", self.zlib_session.user_id)
            };
            let mut detail_parts = Vec::new();
            if let Some(quota) = self.zlib_session.quota_summary() {
                detail_parts.push(quota);
            }
            if !self.zlib_session.domain.trim().is_empty() {
                detail_parts.push(format!(
                    "Mirror: {}",
                    self.zlib_session.domain.trim_start_matches("https://")
                ));
            }
            let detail_line = if detail_parts.is_empty() {
                "Signed in and ready for Z-Library downloads.".to_owned()
            } else {
                detail_parts.join(" · ")
            };

            div()
                .w_full()
                .px_4()
                .py_3p5()
                .border_b_1()
                .border_color(colors.border)
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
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
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .size_2()
                                                .rounded_full()
                                                .bg(colors.success)
                                                .flex_shrink_0(),
                                        )
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::MEDIUM)
                                                .truncate()
                                                .child(format!("Z-Library · {identity_label}")),
                                        ),
                                )
                                .child(muted(detail_line, cx)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .flex_shrink_0()
                                .child(
                                    Button::new("zlib-refresh-profile")
                                        .outline()
                                        .small()
                                        .icon(I::RotateCw)
                                        .label(if auth_busy { "Checking…" } else { "Refresh" })
                                        .disabled(auth_busy || !engine_ready)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.refresh_zlib_profile(cx);
                                        })),
                                )
                                .child(
                                    Button::new("zlib-sign-out")
                                        .outline()
                                        .small()
                                        .label("Sign out")
                                        .disabled(auth_busy || !engine_ready)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.logout_zlib(cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element()
        } else {
            div()
                .w_full()
                .px_4()
                .py_3p5()
                .border_b_1()
                .border_color(colors.border)
                .flex()
                .flex_col()
                .gap_2p5()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child("Z-Library account"),
                        )
                        .child(muted(
                            "Search works without signing in. Sign in with your Z-Library account to download books and unlock higher daily limits.",
                            cx,
                        )),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(Input::new(&self.zlib_email_input)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.zlib_password_input).mask_toggle()),
                        )
                        .child(
                            Button::new("zlib-sign-in")
                                .primary()
                                .label(if auth_busy { "Signing in…" } else { "Sign in" })
                                .disabled(auth_busy || !engine_ready)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_zlib_login(window, cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            Button::new("zlib-toggle-cookie-login")
                                .outline()
                                .small()
                                .label(if self.zlib_show_cookie_login {
                                    "Hide browser cookie login"
                                } else {
                                    "Sign in with browser cookies"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.zlib_show_cookie_login = !this.zlib_show_cookie_login;
                                    cx.notify();
                                })),
                        ),
                )
                .when(self.zlib_show_cookie_login, |col| {
                    col.child(
                        div()
                            .w_full()
                            .p_3()
                            .rounded_md()
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.secondary)
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(muted(
                                "If email/password login is rejected by Z-Library, sign in via your browser and paste the remix_userid and remix_userkey cookie values below.",
                                cx,
                            ))
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .w(px(170.))
                                            .flex_shrink_0()
                                            .child(Input::new(&self.zlib_userid_input)),
                                    )
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Input::new(&self.zlib_userkey_input).mask_toggle(),
                                        ),
                                    )
                                    .child(
                                        Button::new("zlib-save-cookies")
                                            .outline()
                                            .label(if auth_busy {
                                                "Verifying…"
                                            } else {
                                                "Use cookies"
                                            })
                                            .disabled(auth_busy || !engine_ready)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.submit_zlib_session_keys(window, cx);
                                            })),
                                    ),
                            ),
                    )
                })
                .into_any_element()
        };

        let parallel_stepper = div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                Button::new("setting-parallel-dec")
                    .outline()
                    .small()
                    .icon(I::Minus)
                    .tooltip("Fewer simultaneous downloads")
                    .disabled(max_parallel <= MIN_PARALLEL_DOWNLOADS)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let next = this
                            .settings
                            .max_parallel_downloads
                            .saturating_sub(1)
                            .max(MIN_PARALLEL_DOWNLOADS);
                        this.set_max_parallel_downloads(next, cx);
                    })),
            )
            .child(
                div()
                    .min_w(px(36.))
                    .text_center()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(max_parallel.to_string()),
            )
            .child(
                Button::new("setting-parallel-inc")
                    .outline()
                    .small()
                    .icon(I::Plus)
                    .tooltip("More simultaneous downloads")
                    .disabled(max_parallel >= MAX_PARALLEL_DOWNLOADS)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let next = this
                            .settings
                            .max_parallel_downloads
                            .saturating_add(1)
                            .min(MAX_PARALLEL_DOWNLOADS);
                        this.set_max_parallel_downloads(next, cx);
                    })),
            );

        SectionCard::new(
            "Z-Library & online downloads",
            div()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .flex()
                .flex_col()
                .child(account_section)
                .when_some(self.zlib_auth_error.clone(), |col, err| {
                    col.child(
                        div()
                            .w_full()
                            .px_4()
                            .py_2p5()
                            .border_b_1()
                            .border_color(colors.border)
                            .bg(colors.warning.opacity(0.08))
                            .flex()
                            .items_start()
                            .gap_2()
                            .child(Icon::new(I::Info).size_4().text_color(colors.warning).mt_0p5())
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(colors.foreground)
                                    .child(err),
                            ),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .px_4()
                        .py_3p5()
                        .border_b_1()
                        .border_color(colors.border)
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child("Z-Library mirror URL"),
                                )
                                .child(muted(
                                    "Leave blank to auto-select the fastest reachable official mirror, or specify a mirror such as https://z-lib.sk.",
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(Input::new(&self.zlib_domain_input).cleanable(true)),
                                )
                                .child(
                                    Button::new("zlib-save-domain")
                                        .outline()
                                        .label("Save")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.save_zlib_domain(cx);
                                        })),
                                )
                                .child(
                                    Button::new("zlib-probe-domains")
                                        .outline()
                                        .icon(I::RotateCw)
                                        .label(if self.zlib_probing_domains {
                                            "Testing…"
                                        } else {
                                            "Test mirrors"
                                        })
                                        .disabled(self.zlib_probing_domains || !engine_ready)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.probe_zlib_domains(cx);
                                        })),
                                ),
                        )
                        .when(!self.zlib_domain_probes.is_empty(), |col| {
                            col.child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_wrap()
                                    .gap_1p5()
                                    .children(self.zlib_domain_probes.iter().enumerate().map(
                                        |(ix, probe)| {
                                            let dom = probe.domain.clone();
                                            let short = probe
                                                .domain
                                                .trim_start_matches("https://")
                                                .to_owned();
                                            let label = format!("{short} · {}", probe.detail);
                                            let dot_color = if probe.healthy {
                                                colors.success
                                            } else {
                                                colors.muted_foreground
                                            };
                                            div()
                                                .id(SharedString::from(format!(
                                                    "zlib-probe-pill-{ix}"
                                                )))
                                                .px_2()
                                                .py_1()
                                                .rounded_sm()
                                                .border_1()
                                                .border_color(colors.border)
                                                .bg(colors.secondary)
                                                .flex()
                                                .items_center()
                                                .gap_1p5()
                                                .text_xs()
                                                .text_color(if probe.healthy {
                                                    colors.foreground
                                                } else {
                                                    colors.muted_foreground
                                                })
                                                .when(probe.healthy, |el| {
                                                    el.cursor_pointer()
                                                        .hover(move |s| s.bg(colors.accent))
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.select_zlib_domain(
                                                                    dom.clone(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                })
                                                .child(
                                                    div()
                                                        .size_1p5()
                                                        .rounded_full()
                                                        .bg(dot_color),
                                                )
                                                .child(label)
                                        },
                                    )),
                            )
                        }),
                )
                .child(
                    SettingRow::new(
                        "Max parallel downloads",
                        "Maximum number of simultaneous online book or comic volume downloads",
                        parallel_stepper,
                    )
                    .last(),
                ),
        )
        .into_any_element()
    }
}
