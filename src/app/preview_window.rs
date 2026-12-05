use super::KindleThing;
use crate::appearance;
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, TitleBar,
        button::{Button, ButtonVariants as _},
    },
    prelude::FluentBuilder,
    *,
};
use std::path::PathBuf;

pub struct ComicPreviewWindow {
    parent: WeakEntity<KindleThing>,
    pub book_id: String,
    book_title: String,
    direction: String,
    page_index: usize,
    total_pages: usize,
    width: u32,
    height: u32,
    panel_count: usize,
    cropped: bool,
    apply_filters: bool,
    show_panel_boxes: bool,
    loading: bool,
    preview_path: Option<PathBuf>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl ComicPreviewWindow {
    pub fn new(
        parent: WeakEntity<KindleThing>,
        book_id: String,
        book_title: String,
        direction: String,
        total_pages: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        appearance::apply_system(window, cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let weak = cx.entity().downgrade();
        let sub = window.observe_window_appearance(move |window, cx| {
            let _ = weak.update(cx, |_, cx| {
                appearance::apply_system(window, cx);
                cx.notify();
            });
        });
        Self {
            parent,
            book_id,
            book_title,
            direction,
            page_index: 0,
            total_pages: total_pages.max(1),
            width: 0,
            height: 0,
            panel_count: 0,
            cropped: false,
            apply_filters: true,
            show_panel_boxes: true,
            loading: true,
            preview_path: None,
            focus,
            _subscriptions: vec![sub],
        }
    }

    pub fn load_book(
        &mut self,
        book_id: String,
        book_title: String,
        direction: String,
        total_pages: usize,
        cx: &mut Context<Self>,
    ) -> (usize, bool, bool) {
        let changed = self.book_id != book_id;
        self.book_id = book_id;
        self.book_title = book_title;
        self.direction = direction;
        self.total_pages = total_pages.max(1);
        if changed {
            self.page_index = 0;
            self.preview_path = None;
            self.width = 0;
            self.height = 0;
            self.panel_count = 0;
            self.cropped = false;
        } else {
            self.page_index = self.page_index.min(self.total_pages - 1);
        }
        self.loading = true;
        cx.notify();
        (self.page_index, self.apply_filters, self.show_panel_boxes)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply_preview_ready(
        &mut self,
        book_id: &str,
        page_index: usize,
        total_pages: usize,
        width: u32,
        height: u32,
        panel_count: usize,
        cropped: bool,
        preview_path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if self.book_id != book_id {
            return;
        }
        self.page_index = page_index;
        self.total_pages = total_pages.max(1);
        self.width = width;
        self.height = height;
        self.panel_count = panel_count;
        self.cropped = cropped;
        self.loading = false;
        self.preview_path = Some(preview_path);
        cx.notify();
    }

    pub fn set_loading_failed(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            self.loading = false;
            cx.notify();
        }
    }

    fn request_page(
        &mut self,
        page_index: usize,
        apply_filters: bool,
        show_panel_boxes: bool,
        cx: &mut Context<Self>,
    ) {
        let clamped = page_index.min(self.total_pages.saturating_sub(1));
        self.page_index = clamped;
        self.apply_filters = apply_filters;
        self.show_panel_boxes = show_panel_boxes;
        self.loading = true;
        let book_id = self.book_id.clone();
        let _ = self.parent.update(cx, |app, cx| {
            app.request_comic_preview_for_book(
                &book_id,
                clamped,
                apply_filters,
                show_panel_boxes,
                cx,
            );
        });
        cx.notify();
    }
}

impl Render for ComicPreviewWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let can_prev = self.page_index > 0 && !self.loading;
        let can_next = self.page_index + 1 < self.total_pages && !self.loading;
        let page_index = self.page_index;
        let apply_filters = self.apply_filters;
        let show_panels = self.show_panel_boxes;
        let title_text = format!("{} · Preview", self.book_title);

        let meta_summary = if self.width > 0 {
            let mut parts = vec![
                format!("{} × {} px", self.width, self.height),
                if self.panel_count == 1 {
                    "1 Guided View panel".to_owned()
                } else {
                    format!("{} Guided View panels", self.panel_count)
                },
                if self.direction == "rtl" {
                    "Right to left".to_owned()
                } else {
                    "Left to right".to_owned()
                },
            ];
            if self.cropped {
                parts.push("Margins cropped".to_owned());
            }
            parts.join(" · ")
        } else if self.loading {
            "Rendering comic page & panel detection…".to_owned()
        } else {
            "Click Refresh to render preview.".to_owned()
        };

        div()
            .id("comic-preview-window")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.background)
            .text_color(colors.foreground)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => window.remove_window(),
                    "left" if this.page_index > 0 && !this.loading => {
                        this.request_page(
                            this.page_index - 1,
                            this.apply_filters,
                            this.show_panel_boxes,
                            cx,
                        );
                    }
                    "right" if this.page_index + 1 < this.total_pages && !this.loading => {
                        this.request_page(
                            this.page_index + 1,
                            this.apply_filters,
                            this.show_panel_boxes,
                            cx,
                        );
                    }
                    _ => {}
                }
            }))
            .child(
                TitleBar::new()
                    .bg(colors.background)
                    .border_color(colors.border)
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.muted_foreground)
                            .truncate()
                            .child(title_text),
                    ),
            )
            .child(
                div()
                    .px_5()
                    .py_3()
                    .flex_shrink_0()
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
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("preview-win-prev")
                                    .outline()
                                    .small()
                                    .icon(I::ChevronLeft)
                                    .label("Prev")
                                    .disabled(!can_prev)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.request_page(
                                            page_index.saturating_sub(1),
                                            apply_filters,
                                            show_panels,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                div()
                                    .px_2()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.muted_foreground)
                                    .child(format!(
                                        "Page {} of {}",
                                        self.page_index + 1,
                                        self.total_pages
                                    )),
                            )
                            .child(
                                Button::new("preview-win-next")
                                    .outline()
                                    .small()
                                    .icon(I::ChevronRight)
                                    .label("Next")
                                    .disabled(!can_next)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.request_page(
                                            page_index + 1,
                                            apply_filters,
                                            show_panels,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child({
                                let btn = Button::new("preview-win-panels")
                                    .small()
                                    .label(if show_panels {
                                        "Panels · on"
                                    } else {
                                        "Panels · off"
                                    })
                                    .disabled(self.loading)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.request_page(
                                            page_index,
                                            apply_filters,
                                            !show_panels,
                                            cx,
                                        );
                                    }));
                                if show_panels {
                                    btn.primary()
                                } else {
                                    btn.outline()
                                }
                            })
                            .child({
                                let btn = Button::new("preview-win-filters")
                                    .small()
                                    .label(if apply_filters {
                                        "Filters · on"
                                    } else {
                                        "Original"
                                    })
                                    .disabled(self.loading)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.request_page(
                                            page_index,
                                            !apply_filters,
                                            show_panels,
                                            cx,
                                        );
                                    }));
                                if apply_filters {
                                    btn.primary()
                                } else {
                                    btn.outline()
                                }
                            })
                            .child(
                                Button::new("preview-win-refresh")
                                    .outline()
                                    .small()
                                    .icon(I::RefreshCw)
                                    .disabled(self.loading)
                                    .tooltip("Re-render current page")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.request_page(
                                            page_index,
                                            apply_filters,
                                            show_panels,
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p_5()
                    .bg(colors.secondary)
                    .flex()
                    .items_center()
                    .justify_center()
                    .when_some(self.preview_path.clone(), |canvas, path| {
                        canvas.child(img(path).size_full().object_fit(ObjectFit::Contain))
                    })
                    .when(self.preview_path.is_none(), |canvas| {
                        canvas.child(div().text_sm().text_color(colors.muted_foreground).child(
                            if self.loading {
                                "Rendering page preview…"
                            } else {
                                "No preview loaded."
                            },
                        ))
                    }),
            )
            .child(
                div()
                    .px_5()
                    .py_2p5()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(colors.border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child(meta_summary),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child("← / → flip pages · Esc closes"),
                    ),
            )
    }
}
