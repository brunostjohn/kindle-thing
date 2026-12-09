use super::super::*;
use super::icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, input::Input, *},
};

impl KindleThing {
    pub(super) fn drop_zone(&self, large: bool, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        if large {
            return div()
                .id("drop-zone")
                .w_full()
                .max_w(px(520.))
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
                        .child("Drop books, comics, or folders"),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_center()
                        .gap_1p5()
                        .child(
                            div()
                                .text_sm()
                                .text_color(colors.muted_foreground)
                                .child("EPUB, PDF, CBZ/CBR, MOBI, DOCX"),
                        )
                        .child(
                            div()
                                .id("dropzone-more-formats")
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(colors.background)
                                .border_1()
                                .border_color(colors.border)
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .hover(move |s| s.text_color(colors.foreground))
                                .tooltip(|window, cx| {
                                    tooltip::Tooltip::element(|_, cx| {
                                        let colors = cx.theme().colors;
                                        let row = |label: &'static str, formats: &'static str| {
                                            div()
                                                .flex()
                                                .items_baseline()
                                                .gap_1p5()
                                                .text_xs()
                                                .child(
                                                    div()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(colors.foreground)
                                                        .child(label),
                                                )
                                                .child(
                                                    div()
                                                        .text_color(colors.muted_foreground)
                                                        .child(formats),
                                                )
                                        };
                                        div()
                                            .py_1()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(row("Books:", "EPUB, MOBI, AZW3, KFX, FB2"))
                                            .child(row(
                                                "Comics:",
                                                "CBZ, CBR, CB7, CBT, image folders",
                                            ))
                                            .child(row(
                                                "Docs:",
                                                "PDF, DOCX, ODT, MD, HTML, RTF, TXT, TEX, ORG, ADOC",
                                            ))
                                    })
                                    .build(window, cx)
                                })
                                .child("+13 more"),
                        ),
                )
                .child(
                    div()
                        .mt_2()
                        .flex()
                        .flex_wrap()
                        .justify_center()
                        .gap_2()
                        .child(
                            Button::new("add-files-or-folders-empty")
                                .outline()
                                .icon(I::FolderPlus)
                                .label("Add files or folders")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.pick_files_or_folders(window, cx)
                                })),
                        )
                        .child(
                            Button::new("open-online-search-empty")
                                .primary()
                                .icon(I::Search)
                                .label("Search")
                                .tooltip("Search Z-Library books & comics online")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_online_search(Some(OnlineSearchTab::All), window, cx)
                                })),
                        )
                        .child(
                            Button::new("sources-dropdown-empty")
                                .outline()
                                .icon(I::ChevronDown)
                                .label("Sources")
                                .tooltip("Z-Library, Calibre, Web URL, Clipboard…")
                                .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
                                    this.show_sources_menu(ev.position(), window, cx)
                                })),
                        ),
                )
                .when(self.url_bar_open, |zone| {
                    zone.child(self.web_url_bar(cx))
                })
                .into_any_element();
        }

        let mergeable_comics = self.mergeable_comics;
        let mergeable_docs = self.mergeable_docs;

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
                                    .child("Drop books, comics, or folders"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_shrink_0()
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
                            .child(
                                Button::new("open-online-search")
                                    .primary()
                                    .small()
                                    .icon(I::Search)
                                    .label("Search")
                                    .tooltip("Search Z-Library books & comics online")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_online_search(
                                            Some(OnlineSearchTab::All),
                                            window,
                                            cx,
                                        )
                                    })),
                            )
                            .child(
                                Button::new("sources-dropdown")
                                    .outline()
                                    .small()
                                    .icon(I::ChevronDown)
                                    .label("Sources")
                                    .tooltip("Z-Library, Calibre, Web URL, Clipboard…")
                                    .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
                                        this.show_sources_menu(ev.position(), window, cx)
                                    })),
                            )
                            .child(
                                Button::new("add-files-or-folders")
                                    .outline()
                                    .small()
                                    .icon(I::FolderPlus)
                                    .label("Add files or folders")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_files_or_folders(window, cx)
                                    })),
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
}
