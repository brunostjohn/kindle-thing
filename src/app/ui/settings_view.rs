use super::super::components::{CachedSettingsHeaderView, MutedText, ProgressMeter};
use super::super::*;
use super::{CONTENT_MAX_W, icon, muted};
use crate::model::human_bytes;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, input::Input, *},
};
use std::hash::{Hash, Hasher};

impl KindleThing {
    pub(super) fn settings_screen(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let total_presets = self.settings.typography_presets.len();
        let indices = self.presets_cache.indices.clone();
        let item_kinds = self.presets_cache.item_kinds.clone();
        let matched_presets = indices.len();
        let preset_query = self.preset_search_input.read(cx).value();
        let filtering_presets = !preset_query.trim().is_empty();

        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        std::mem::discriminant(&self.update_state).hash(&mut hasher);
        match &self.update_state {
            UpdateState::Downloading { total, .. } => {
                matches!(total, Some(t) if *t > 0).hash(&mut hasher);
            }
            UpdateState::ManagedExternally { label, command } => {
                label.hash(&mut hasher);
                command.hash(&mut hasher);
            }
            UpdateState::Error(msg) => msg.hash(&mut hasher),
            _ => {}
        }
        (total_presets == 0).hash(&mut hasher);
        self.detected_kindle_model
            .map(KindleModel::as_str)
            .hash(&mut hasher);
        self.settings.kindle_model.as_str().hash(&mut hasher);
        self.settings.series_title_format.as_str().hash(&mut hasher);
        self.settings.device_folder_layout.label().hash(&mut hasher);
        self.settings.auto_stitch_spreads.hash(&mut hasher);
        self.settings.generate_xray.hash(&mut hasher);
        self.settings.generate_wordwise.hash(&mut hasher);
        self.settings.wordwise_difficulty.hash(&mut hasher);
        self.device_serial.hash(&mut hasher);
        self.active_profile_name.hash(&mut hasher);
        self.settings.device_profiles.len().hash(&mut hasher);
        for p in &self.settings.device_profiles {
            p.id.hash(&mut hasher);
            p.display_name.hash(&mut hasher);
            p.kindle_model.as_str().hash(&mut hasher);
        }
        self.zlib_session.is_authenticated().hash(&mut hasher);
        self.zlib_session.domain.hash(&mut hasher);
        self.zlib_session.email.hash(&mut hasher);
        self.zlib_session.daily_used.hash(&mut hasher);
        self.zlib_session.daily_limit.hash(&mut hasher);
        self.zlib_auth_busy.hash(&mut hasher);
        self.zlib_auth_error.hash(&mut hasher);
        self.zlib_show_cookie_login.hash(&mut hasher);
        self.zlib_probing_domains.hash(&mut hasher);
        self.zlib_domain_probes.len().hash(&mut hasher);
        for probe in &self.zlib_domain_probes {
            probe.domain.hash(&mut hasher);
            probe.healthy.hash(&mut hasher);
            probe.detail.hash(&mut hasher);
        }
        self.settings.zlib_domain.hash(&mut hasher);
        self.settings.max_parallel_downloads.hash(&mut hasher);
        self.agent_skill_status.hash(&mut hasher);
        self.cli_install_status.hash(&mut hasher);
        self.agent_cli_feedback.hash(&mut hasher);
        let before_layout_key = hasher.finish();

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
                        Some(this.preset_row(preset, row_ix == 0, row_ix + 1 == total_matched, cx))
                    })
                    .collect()
            },
        )
        .max_width(px(CONTENT_MAX_W))
        .pad_x(px(24.))
        .pad_top(px(24.))
        .pad_bottom(px(24.))
        .before_blocks(
            cx.entity().clone(),
            before_layout_key,
            8,
            px(20.),
            if total_presets > 0 { px(4.) } else { px(0.) },
            |this, block_ix, _window, cx| this.settings_before_block(block_ix, cx),
        );

        let page = if total_presets > 0 {
            page.sticky(
                div()
                    .w_full()
                    .bg(colors.background)
                    .pt_2()
                    .pb_2p5()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.preset_search_input)
                                .prefix(icon(I::Search).text_color(colors.muted_foreground))
                                .cleanable(true),
                        ),
                    )
                    .when(filtering_presets, |bar| {
                        bar.child(
                            div()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .flex_shrink_0()
                                .child(format!("{matched_presets} of {total_presets}")),
                        )
                    }),
            )
            .sticky_fade(colors.background, px(24.), px(-1.))
        } else {
            page
        };

        let page = if total_presets > 0 && matched_presets == 0 {
            page.after(
                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .px_4()
                    .py_5()
                    .child(MutedText::new("No presets match your search.")),
            )
        } else {
            page
        };

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                self.settings_header_view
                    .clone()
                    .cached(CachedSettingsHeaderView::cache_style()),
            )
            .when_some(self.notice_banner(cx), |view, banner| view.child(banner))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(page),
            )
            .into_any_element()
    }

    fn settings_before_block(&self, block_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        match block_ix {
            0 => self.updates_card(cx),
            1 => self.settings_kindle_card(cx),
            2 => self.zlib_settings_card(cx),
            3 => self.settings_comic_processing_card(cx),
            4 => self.settings_comic_layout_card(cx),
            5 => self.settings_books_pdf_card(cx),
            6 => self.settings_agent_cli_card(cx),
            _ => self.settings_presets_header(cx),
        }
    }

    fn preset_row(
        &self,
        preset: &SavedTypographyPreset,
        is_first: bool,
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
            .pb(px(12.))
            .border_x_1()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.background)
            .when(is_first, |row| row.pt(px(11.)).border_t_1().rounded_t_lg())
            .when(!is_first, |row| row.pt(px(12.)))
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
            .w_full()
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
}
