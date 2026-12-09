use super::super::components::{MutedText, ProgressMeter, SectionCard, SettingRow};
use super::super::*;
use super::{icon, muted};
use crate::model::human_bytes;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, *},
};

impl KindleThing {
    pub(super) fn device_before_block(
        &self,
        block_ix: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match block_ix {
            0 => self.device_status_card(cx),
            1 => self.device_tools_card(cx),
            2 => self.device_sdr_backups_card(cx),
            _ => self.device_books_header(cx),
        }
    }

    fn device_status_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let busy = self.active.is_some() || self.device_loading || !self.engine_ready();
        let can_talk = self.is_device_online();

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
                    .gap_2p5()
                    .child(icon(I::Tablet))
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
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(self.device_name.clone()),
                                    )
                                    .when_some(
                                        self.detected_kindle_model
                                            .filter(|m| *m != KindleModel::Auto),
                                        |row, model| {
                                            row.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px_2()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .border_1()
                                                    .border_color(colors.border)
                                                    .bg(colors.secondary)
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(colors.muted_foreground)
                                                    .child(model.label()),
                                            )
                                        },
                                    )
                                    .when_some(self.active_profile_name.clone(), |row, prof| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .px_2()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(colors.success.opacity(0.14))
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(colors.success)
                                                .child(format!("Profile: {prof}")),
                                        )
                                    }),
                            )
                            .child(muted(storage_sub, cx)),
                    )
                    .when(can_talk && self.device_serial.is_some(), |row| {
                        row.child(
                            Button::new("device-save-profile")
                                .outline()
                                .small()
                                .label(if self.active_profile_name.is_some() {
                                    "Update profile"
                                } else {
                                    "Save profile"
                                })
                                .disabled(busy)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.save_current_kindle_profile(cx);
                                })),
                        )
                    }),
            )
            .when_some(used_frac, |card, frac| {
                card.child(ProgressMeter::new(frac, px(6.)))
            })
            .into_any_element()
    }

    fn device_sdr_backups_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let busy = self.active.is_some() || self.device_loading || !self.engine_ready();
        let can_talk = self.is_device_online();

        let backups_section: AnyElement = if self.sdr_backups.is_empty() {
            div()
                .px_4()
                .py_3()
                .child(MutedText::new("No backups saved yet."))
                .into_any_element()
        } else {
            div()
                .w_full()
                .flex()
                .flex_col()
                .children(
                    self.sdr_backups
                        .iter()
                        .take(6)
                        .enumerate()
                        .map(|(idx, backup)| {
                            let backup_path = backup.path.clone();
                            let stats = format!(
                                "{} {} · {} {} · {}",
                                backup.book_count,
                                if backup.book_count == 1 {
                                    "book"
                                } else {
                                    "books"
                                },
                                backup.file_count,
                                if backup.file_count == 1 {
                                    "file"
                                } else {
                                    "files"
                                },
                                human_bytes(backup.total_bytes),
                            );
                            div()
                                .id(SharedString::from(format!("sdr-backup-row-{idx}")))
                                .px_4()
                                .py_3()
                                .when(idx > 0, |row| row.border_t_1().border_color(colors.border))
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
                                                .min_w_0()
                                                .child(
                                                    div()
                                                        .text_sm()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .truncate()
                                                        .child(backup.created_at.clone()),
                                                )
                                                .when(
                                                    !backup.device_name.trim().is_empty(),
                                                    |row| {
                                                        row.child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(colors.muted_foreground)
                                                                .truncate()
                                                                .child(backup.device_name.clone()),
                                                        )
                                                    },
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(colors.muted_foreground)
                                                .truncate()
                                                .child(stats),
                                        ),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("restore-sdr-{idx}")))
                                        .outline()
                                        .small()
                                        .icon(I::RotateCcw)
                                        .label("Restore")
                                        .disabled(busy || !can_talk || self.sdr_busy)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.restore_device_sdrs(backup_path.clone(), cx);
                                        })),
                                )
                        }),
                )
                .into_any_element()
        };

        SectionCard::new(
            ".sdr Reading-state backups",
            div()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .flex()
                .flex_col()
                .child(SettingRow::new(
                    "Reading progress & bookmarks (.sdr)",
                    "Back up and restore reading positions, notes, and page turns across devices",
                    Button::new("backup-device-sdrs")
                        .outline()
                        .small()
                        .icon(I::HardDrive)
                        .label(if self.sdr_busy {
                            "Working…"
                        } else {
                            "Back up now"
                        })
                        .disabled(busy || !can_talk || self.sdr_busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.backup_device_sdrs(cx);
                        })),
                ))
                .child(backups_section),
        )
        .into_any_element()
    }

    fn device_books_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let can_talk = self.is_device_online();
        let total_books = self.device_books.len();
        let matched_count = self.device_cache.indices.len();
        let query = self.device_search_input.read(cx).value();
        let filtering = !query.trim().is_empty();
        let section_title = if filtering {
            format!("Books on Kindle ({matched_count} of {total_books})")
        } else if self.device_loading && total_books > 0 {
            format!("Books on Kindle ({total_books}…)")
        } else {
            format!("Books on Kindle ({total_books})")
        };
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
                    .child(section_title),
            )
            .when(total_books == 0, |col| {
                col.child(
                    div()
                        .w_full()
                        .rounded_lg()
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.background)
                        .p_4()
                        .child(muted(
                            if self.device_loading {
                                "Reading books from Kindle…"
                            } else if can_talk {
                                "No books found on your Kindle yet."
                            } else {
                                "Connect your Kindle to browse, edit metadata, reprocess, or remove books."
                            },
                            cx,
                        )),
                )
            })
            .into_any_element()
    }
}
