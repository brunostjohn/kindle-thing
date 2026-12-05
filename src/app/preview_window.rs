use super::KindleThing;
use super::components::{CachedWindowTitleBar, decode_render_image_from_path};
use crate::appearance;
use gpui_kit::{
    assets::IconName as I,
    component::{ActiveTheme as _, Disableable as _, Sizable as _, button::Button, switch::Switch},
    prelude::FluentBuilder,
    *,
};
use std::{path::PathBuf, sync::Arc};

pub struct ComicPreviewWindow {
    parent: WeakEntity<KindleThing>,
    pub book_id: String,
    page_index: usize,
    total_pages: usize,
    apply_filters: bool,
    show_panel_boxes: bool,
    loading: bool,
    decode_gen: u64,
    preview_image: Option<Arc<RenderImage>>,
    title_bar_view: Entity<CachedWindowTitleBar>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl ComicPreviewWindow {
    pub fn new(
        parent: WeakEntity<KindleThing>,
        book_id: String,
        book_title: String,
        total_pages: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        appearance::apply_system(window, cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let title_bar_view =
            cx.new(|_| CachedWindowTitleBar::new(format!("{book_title} · Preview"), None));
        let weak = cx.entity().downgrade();
        let sub = window.observe_window_appearance(move |window, cx| {
            let _ = weak.update(cx, |this, cx| {
                appearance::apply_system(window, cx);
                this.title_bar_view.update(cx, |_, cx| cx.notify());
                cx.notify();
            });
        });
        Self {
            parent,
            book_id,
            page_index: 0,
            total_pages: total_pages.max(1),
            apply_filters: true,
            show_panel_boxes: true,
            loading: true,
            decode_gen: 0,
            preview_image: None,
            title_bar_view,
            focus,
            _subscriptions: vec![sub],
        }
    }

    pub fn load_book(
        &mut self,
        book_id: String,
        book_title: String,
        total_pages: usize,
        cx: &mut Context<Self>,
    ) -> (usize, bool, bool) {
        let changed = self.book_id != book_id;
        self.book_id = book_id;
        self.title_bar_view.update(cx, |bar, cx| {
            bar.set_title(format!("{book_title} · Preview"), cx)
        });
        self.total_pages = total_pages.max(1);
        if changed {
            self.page_index = 0;
            self.decode_gen = self.decode_gen.wrapping_add(1);
            if let Some(prev) = self.preview_image.take() {
                cx.drop_image(prev, None);
            }
        } else {
            self.page_index = self.page_index.min(self.total_pages - 1);
        }
        self.loading = true;
        cx.notify();
        (self.page_index, self.apply_filters, self.show_panel_boxes)
    }

    pub fn apply_preview_ready(
        &mut self,
        book_id: &str,
        page_index: usize,
        total_pages: usize,
        preview_path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if self.book_id != book_id {
            return;
        }
        self.page_index = page_index;
        self.total_pages = total_pages.max(1);
        self.decode_gen = self.decode_gen.wrapping_add(1);
        let generation = self.decode_gen;
        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move { decode_render_image_from_path(&preview_path) })
                .await;
            let _ = this.update(cx, |win, cx| {
                if win.decode_gen != generation {
                    if let Some(img) = decoded {
                        cx.drop_image(img, None);
                    }
                    return;
                }
                win.loading = false;
                if let Some(next_image) = decoded
                    && let Some(prev) = win.preview_image.replace(next_image)
                {
                    cx.drop_image(prev, None);
                }
                cx.notify();
            });
        })
        .detach();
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
        let can_prev = self.page_index > 0;
        let can_next = self.page_index + 1 < self.total_pages;
        let page_index = self.page_index;
        let apply_filters = self.apply_filters;
        let show_panels = self.show_panel_boxes;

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
                    "left" if this.page_index > 0 => {
                        this.request_page(
                            this.page_index - 1,
                            this.apply_filters,
                            this.show_panel_boxes,
                            cx,
                        );
                    }
                    "right" if this.page_index + 1 < this.total_pages => {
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
                self.title_bar_view
                    .clone()
                    .cached(CachedWindowTitleBar::cache_style()),
            )
            .child(
                div()
                    .px_5()
                    .py_3()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(colors.border)
                    .flex()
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
                                    .tooltip("Previous page (←)")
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
                                    .tooltip("Next page (→)")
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
                            .gap_4()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(colors.muted_foreground)
                                            .child("Panels"),
                                    )
                                    .child(
                                        Switch::new("preview-win-panels")
                                            .small()
                                            .checked(show_panels)
                                            .color(colors.primary)
                                            .accessibility_label("Show panel overlay boxes")
                                            .on_change(cx.listener(move |this, _, _, cx| {
                                                this.request_page(
                                                    page_index,
                                                    apply_filters,
                                                    !show_panels,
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
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(colors.muted_foreground)
                                            .child("Filters"),
                                    )
                                    .child(
                                        Switch::new("preview-win-filters")
                                            .small()
                                            .checked(apply_filters)
                                            .color(colors.primary)
                                            .accessibility_label("Apply comic image filters")
                                            .on_change(cx.listener(move |this, _, _, cx| {
                                                this.request_page(
                                                    page_index,
                                                    !apply_filters,
                                                    show_panels,
                                                    cx,
                                                );
                                            })),
                                    ),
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
                    .when_some(self.preview_image.clone(), |canvas, image| {
                        canvas.child(img(image).size_full().object_fit(ObjectFit::Contain))
                    })
                    .when(self.preview_image.is_none(), |canvas| {
                        canvas.child(div().text_sm().text_color(colors.muted_foreground).child(
                            if self.loading {
                                "Rendering page preview…"
                            } else {
                                "No preview loaded."
                            },
                        ))
                    }),
            )
    }
}
