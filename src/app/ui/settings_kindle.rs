use super::super::components::{MutedText, SectionCard, SegmentedGroup, SettingRow};
use super::super::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, select::Select, *},
};

impl KindleThing {
    pub(super) fn settings_kindle_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let busy = self.active.is_some();

        let model_subtitle = if self.settings.kindle_model == KindleModel::Auto {
            if let Some(m) = self
                .detected_kindle_model
                .filter(|m| *m != KindleModel::Auto)
            {
                let (w, h) = m.dimensions();
                format!("Auto-detected: {} ({w}×{h})", m.label())
            } else {
                "Connect Kindle to auto-detect, or defaults to Paperwhite 12th Gen (1264×1680)"
                    .to_owned()
            }
        } else {
            let (w, h) = self.settings.kindle_model.dimensions();
            format!("{} ({w}×{h})", self.settings.kindle_model.label())
        };
        let series_format_pills: Vec<_> = SeriesTitleFormat::all()
            .iter()
            .copied()
            .enumerate()
            .map(|(idx, fmt)| {
                let active = self.settings.series_title_format == fmt;
                div()
                    .id(SharedString::from(format!("setting-series-format-{idx}")))
                    .h(px(26.))
                    .px_2p5()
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
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.set_series_title_format(fmt, cx);
                        }))
                    })
                    .child(fmt.label())
            })
            .collect();
        let layout_pills: Vec<_> = DeviceFolderLayout::all()
            .iter()
            .copied()
            .enumerate()
            .map(|(idx, layout)| {
                let active = self.settings.device_folder_layout == layout;
                div()
                    .id(SharedString::from(format!("setting-folder-layout-{idx}")))
                    .h(px(26.))
                    .px_2p5()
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
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.set_device_folder_layout(layout, cx);
                        }))
                    })
                    .child(layout.label())
            })
            .collect();

        SectionCard::new(
            "Kindle & device storage",
            div()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .flex()
                .flex_col()
                .child(SettingRow::new(
                    "Target Kindle model",
                    model_subtitle,
                    div().w(px(230.)).child(
                        Select::new(&self.kindle_model_select)
                            .menu_width(px(300.))
                            .disabled(busy)
                            .accessibility_label("Target Kindle model"),
                    ),
                ))
                .child(SettingRow::new(
                    "Series library grouping",
                    self.settings.series_title_format.description(),
                    SegmentedGroup::new(series_format_pills).wrap(),
                ))
                .child(SettingRow::new(
                    "On-device folder organization",
                    self.settings.device_folder_layout.description(),
                    SegmentedGroup::new(layout_pills).wrap(),
                ))
                .child(
                    SettingRow::new(
                        "Per-Kindle auto-profiles",
                        if let Some(ref prof_name) = self.active_profile_name {
                            format!(
                                "Active profile: {prof_name} (switches automatically on USB connect)"
                            )
                        } else if self.device_serial.is_some() {
                            "Save your current model, layout, and comic settings for this Kindle's USB serial"
                                .to_owned()
                        } else {
                            "Connect a Kindle over USB to save a profile that auto-switches whenever that device plugs in"
                                .to_owned()
                        },
                        Button::new("settings-save-kindle-profile")
                            .outline()
                            .small()
                            .icon(I::Tablet)
                            .label(if self.active_profile_name.is_some() {
                                "Update profile"
                            } else {
                                "Save profile"
                            })
                            .disabled(busy || self.device_serial.is_none())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.save_current_kindle_profile(cx);
                            })),
                    )
                    .when(self.settings.device_profiles.is_empty(), SettingRow::last),
                )
                .when(!self.settings.device_profiles.is_empty(), |card| {
                    card.children(self.settings.device_profiles.iter().enumerate().map(
                        |(idx, profile)| {
                            let is_active_serial = self
                                .device_serial
                                .as_deref()
                                .is_some_and(|s| s.eq_ignore_ascii_case(&profile.serial));
                            let serial_apply = profile.serial.clone();
                            let id_del = profile.id.clone();
                            let summary = format!(
                                "{} · {} · {}",
                                profile.kindle_model.label(),
                                profile.folder_layout.label(),
                                if profile.auto_stitch_spreads {
                                    "Auto-stitch on"
                                } else {
                                    "Auto-stitch off"
                                }
                            );
                            div()
                                .id(SharedString::from(format!("settings-profile-{idx}")))
                                .px_4()
                                .py_2p5()
                                .border_t_1()
                                .border_color(colors.border)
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
                                                .gap_1p5()
                                                .child(
                                                    div()
                                                        .text_sm()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .truncate()
                                                        .child(profile.display_name.clone()),
                                                )
                                                .when(is_active_serial, |row| {
                                                    row.child(
                                                        div()
                                                            .px_1p5()
                                                            .py_0p5()
                                                            .rounded_sm()
                                                            .bg(colors.success.opacity(0.14))
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(colors.success)
                                                            .child("Connected"),
                                                    )
                                                }),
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
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "apply-profile-{idx}"
                                            )))
                                            .outline()
                                            .small()
                                            .label("Apply")
                                            .disabled(busy)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.apply_saved_kindle_profile(
                                                    &serial_apply,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                        )
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "delete-profile-{idx}"
                                            )))
                                            .ghost()
                                            .small()
                                            .icon(I::Trash)
                                            .tooltip("Delete profile")
                                            .disabled(busy)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.delete_saved_kindle_profile(&id_del, cx);
                                            })),
                                        ),
                                )
                        },
                    ))
                }),
        )
        .into_any_element()
    }

    pub(super) fn settings_presets_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let total_presets = self.settings.typography_presets.len();
        div()
            .w_full()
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
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .when(total_presets == 0, |el| {
                                el.rounded_t_lg().border_t_1().border_x_1()
                            })
                            .when(total_presets > 0, |el| el.rounded_lg().border_1())
                            .border_color(colors.border)
                            .bg(colors.background)
                            .p_4()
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
                                        this.open_preset_editor_window(None, None, cx);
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
            )
            .into_any_element()
    }
}
