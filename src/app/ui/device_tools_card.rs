use super::super::components::{SectionCard, SettingRow};
use super::super::*;
use crate::model::human_bytes;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, *},
};

impl KindleThing {
    pub(super) fn device_tools_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let busy = self.active.is_some() || self.device_loading || !self.engine_ready();
        let can_talk = self.is_device_online();

        let reprocessable_count = self
            .device_books
            .iter()
            .filter(|e| is_device_book_reprocessable(e))
            .count();
        let finished_count = self.device_books.iter().filter(|e| e.is_finished).count();
        let kfx_editable_count = self
            .device_books
            .iter()
            .filter(|e| e.format.eq_ignore_ascii_case("KFX") && !e.is_drm_protected)
            .count();
        let pdoc_count = self
            .device_books
            .iter()
            .filter(|e| crate::engine::pdoc_upgrade::is_pdoc_kfx_entry(e))
            .count();
        let scanning_pdoc = self.pdoc_upgrade_scanning;
        let pdoc_desc = if pdoc_count > 0 {
            format!(
                "Match {pdoc_count} DRM-free PDOC KFX {} to verified Kindle B… ASINs, flip to EBOK in-place, and refresh lockscreen covers",
                if pdoc_count == 1 { "book" } else { "books" }
            )
        } else {
            "Match DRM-free PDOC KFX books on your Kindle to verified Kindle B… ASINs and flip them to EBOK in-place"
                .to_owned()
        };
        let reprocess_desc = if reprocessable_count > 0 {
            format!(
                "Pull all {reprocessable_count} DRM-free {} into Kindle Thing to reconvert with your current settings",
                if reprocessable_count == 1 {
                    "book or comic"
                } else {
                    "books & comics"
                }
            )
        } else {
            "Pull DRM-free books & comics from your Kindle into Kindle Thing to reconvert with your current settings"
                .to_owned()
        };
        let finished_bytes: u64 = self
            .device_books
            .iter()
            .filter(|e| e.is_finished)
            .map(|e| e.size)
            .sum();
        let cleanup_desc = if finished_count > 0 {
            format!(
                "Back up .sdr reading progress & highlights first, then remove {finished_count} finished {} (frees {})",
                if finished_count == 1 { "book" } else { "books" },
                human_bytes(finished_bytes)
            )
        } else {
            "Back up .sdr notes & remove books marked finished on your Kindle to free up storage"
                .to_owned()
        };

        SectionCard::new(
            "Tools",
            div()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .flex()
                .flex_col()
                .child(SettingRow::new(
                    "Auto-group series",
                    "Scan DRM-free KFX books on your Kindle, detect ungrouped series, and patch series metadata in-place",
                    Button::new("auto-group-kindle-series")
                        .outline()
                        .small()
                        .icon(I::Layers)
                        .label("Auto-group…")
                        .disabled(busy || !can_talk || kfx_editable_count < 2)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_auto_group_modal(cx);
                        })),
                ))
                .child(SettingRow::new(
                    "Upgrade PDOC → EBOK",
                    pdoc_desc,
                    Button::new("upgrade-pdoc-to-ebok")
                        .outline()
                        .small()
                        .icon(I::Sparkles)
                        .label(if scanning_pdoc {
                            "Matching…".to_owned()
                        } else if pdoc_count > 0 {
                            format!("Upgrade ({pdoc_count})…")
                        } else {
                            "Upgrade…".to_owned()
                        })
                        .disabled(busy || scanning_pdoc || !can_talk || pdoc_count == 0)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.start_pdoc_to_ebok_upgrade(None, cx);
                        })),
                ))
                .child(SettingRow::new(
                    "Clean up finished books",
                    cleanup_desc,
                    Button::new("cleanup-finished-kindle-books")
                        .outline()
                        .small()
                        .icon(I::Trash)
                        .label(if finished_count > 0 {
                            format!("Clean up finished ({finished_count})")
                        } else {
                            "Clean up finished".to_owned()
                        })
                        .disabled(busy || !can_talk || finished_count == 0)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.clean_up_finished_device_books(cx);
                        })),
                ))
                .child(SettingRow::new(
                    "Reprocess books",
                    reprocess_desc,
                    Button::new("reprocess-all-kindle-books")
                        .outline()
                        .small()
                        .icon(I::RotateCw)
                        .label(if reprocessable_count > 0 {
                            format!("Reprocess all ({reprocessable_count})")
                        } else {
                            "Reprocess all".to_owned()
                        })
                        .disabled(busy || !can_talk || reprocessable_count == 0)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.reprocess_all_device_books(cx);
                        })),
                ))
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
                .child(SettingRow::new(
                    "Highlights & Vocabulary Viewer",
                    "Browse, search, and export My Clippings.txt highlights & Kindle Vocabulary Builder words (Anki, Readwise, Obsidian)",
                    Button::new("open-reader-notes-viewer")
                        .outline()
                        .small()
                        .icon(I::BookMarked)
                        .label("Open viewer")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_reader_notes_view(cx);
                        })),
                ))
                .child(
                    SettingRow::new(
                        "Quick export highlights",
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
        )
        .into_any_element()
    }
}
