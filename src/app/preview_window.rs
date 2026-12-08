use super::KindleThing;
use super::components::{CachedWindowTitleBar, SegmentedGroup, decode_render_image_from_bytes};
use crate::{
    appearance,
    settings::{ComicSharpen, MAX_COMIC_GAMMA_PCT, MIN_COMIC_GAMMA_PCT},
};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        switch::Switch,
    },
    prelude::FluentBuilder,
    *,
};
use std::{rc::Rc, sync::Arc};

const DEFAULT_GAMMA_PCT: u16 = 100;
const GAMMA_STEP: u16 = 10;

fn normalize_gamma_pct(gamma_pct: u16) -> u16 {
    if gamma_pct == 0 {
        DEFAULT_GAMMA_PCT
    } else {
        gamma_pct.clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT)
    }
}

fn clamp_trim(total_pages: usize, trim_leading: usize, trim_trailing: usize) -> (usize, usize) {
    let max_trim = total_pages.saturating_sub(1);
    let leading = trim_leading.min(max_trim);
    let trailing = trim_trailing.min(max_trim.saturating_sub(leading));
    (leading, trailing)
}

fn format_preview_title(book_title: &str) -> String {
    let trimmed = book_title.trim();
    if trimmed.is_empty() {
        "Comic · Preview".to_owned()
    } else {
        format!("{trimmed} · Preview")
    }
}

#[derive(Clone, Debug)]
pub struct ComicPreviewInit {
    pub book_id: String,
    pub book_title: String,
    pub total_pages: usize,
    pub sharpen: ComicSharpen,
    pub gamma_pct: u16,
    pub clean_scans: bool,
    pub one_bit_bw: bool,
    pub auto_stitch_spreads: bool,
    pub trim_leading: usize,
    pub trim_trailing: usize,
    pub editable: bool,
    pub render_signature: u64,
}

pub struct ComicPreviewWindow {
    parent: WeakEntity<KindleThing>,
    pub book_id: String,
    page_index: usize,
    total_pages: usize,
    has_real_page_count: bool,
    apply_filters: bool,
    show_panel_boxes: bool,
    sharpen: ComicSharpen,
    gamma_pct: u16,
    clean_scans: bool,
    one_bit_bw: bool,
    auto_stitch_spreads: bool,
    stitched_with_page: Option<usize>,
    trim_leading: usize,
    trim_trailing: usize,
    editable: bool,
    render_signature: u64,
    pending_cover_set: bool,
    status_hint: Option<String>,
    loading: bool,
    request_gen: u64,
    decode_gen: u64,
    preview_image: Option<Arc<RenderImage>>,
    last_window_title: String,
    title_bar_view: Entity<CachedWindowTitleBar>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl ComicPreviewWindow {
    pub fn new(
        parent: WeakEntity<KindleThing>,
        init: ComicPreviewInit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        appearance::apply_system(window, cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let initial_title = format_preview_title(&init.book_title);
        let weak_close_bar = cx.entity().downgrade();
        let title_bar_view = cx.new(|_| {
            CachedWindowTitleBar::new(
                initial_title.clone(),
                Some(Rc::new(move |window, cx| {
                    let _ = weak_close_bar.update(cx, |this, cx| {
                        this.clear_resources(cx);
                        this.notify_parent_closed(cx);
                    });
                    window.remove_window();
                })),
            )
        });
        let weak = cx.entity().downgrade();
        let sub = window.observe_window_appearance(move |window, cx| {
            let _ = weak.update(cx, |this, cx| {
                appearance::apply_system(window, cx);
                this.title_bar_view.update(cx, |_, cx| cx.notify());
                cx.notify();
            });
        });
        let weak_close = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_, cx| {
            let _ = weak_close.update(cx, |this, cx| {
                this.clear_resources(cx);
                this.notify_parent_closed(cx);
            });
            true
        });
        let has_real_page_count = init.total_pages > 0;
        let total_pages = init.total_pages.max(1);
        let (trim_leading, trim_trailing) = if has_real_page_count {
            clamp_trim(total_pages, init.trim_leading, init.trim_trailing)
        } else {
            (init.trim_leading, init.trim_trailing)
        };
        Self {
            parent,
            book_id: init.book_id,
            page_index: 0,
            total_pages,
            has_real_page_count,
            apply_filters: true,
            show_panel_boxes: true,
            sharpen: init.sharpen,
            gamma_pct: normalize_gamma_pct(init.gamma_pct),
            clean_scans: init.clean_scans,
            one_bit_bw: init.one_bit_bw,
            auto_stitch_spreads: init.auto_stitch_spreads,
            stitched_with_page: None,
            trim_leading,
            trim_trailing,
            editable: init.editable,
            render_signature: init.render_signature,
            pending_cover_set: false,
            status_hint: None,
            loading: false,
            request_gen: 0,
            decode_gen: 0,
            preview_image: None,
            last_window_title: initial_title,
            title_bar_view,
            focus,
            _subscriptions: vec![sub],
        }
    }

    pub fn clear_resources(&mut self, cx: &mut Context<Self>) {
        self.request_gen = self.request_gen.wrapping_add(1);
        self.decode_gen = self.decode_gen.wrapping_add(1);
        if let Some(prev) = self.preview_image.take() {
            cx.drop_image(prev, None);
        }
    }

    fn notify_parent_closed(&self, cx: &mut Context<Self>) {
        let _ = self.parent.update(cx, |app, _| {
            app.on_preview_window_closed();
        });
    }

    pub fn begin_request(&mut self, cx: &mut Context<Self>) -> u64 {
        self.request_gen = self.request_gen.wrapping_add(1);
        self.loading = true;
        cx.notify();
        self.request_gen
    }

    fn sync_window_title(&mut self, title: &str, window: &mut Window, cx: &mut Context<Self>) {
        let next = format_preview_title(title);
        if self.last_window_title != next {
            self.last_window_title = next.clone();
            self.title_bar_view
                .update(cx, |bar, cx| bar.set_title(next.clone(), cx));
            window.set_window_title(&next);
        }
    }

    pub fn load_book(
        &mut self,
        init: ComicPreviewInit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (u64, usize, bool, bool) {
        let changed = self.book_id != init.book_id;
        self.book_id = init.book_id;
        self.sync_window_title(&init.book_title, window, cx);
        let has_real_page_count = init.total_pages > 0;
        self.has_real_page_count = has_real_page_count;
        self.total_pages = init.total_pages.max(1);
        let (trim_leading, trim_trailing) = if has_real_page_count {
            clamp_trim(self.total_pages, init.trim_leading, init.trim_trailing)
        } else {
            (init.trim_leading, init.trim_trailing)
        };
        self.sharpen = init.sharpen;
        self.gamma_pct = normalize_gamma_pct(init.gamma_pct);
        self.clean_scans = init.clean_scans;
        self.one_bit_bw = init.one_bit_bw;
        self.auto_stitch_spreads = init.auto_stitch_spreads;
        self.trim_leading = trim_leading;
        self.trim_trailing = trim_trailing;
        self.editable = init.editable;
        self.render_signature = init.render_signature;
        if changed {
            self.page_index = 0;
            self.stitched_with_page = None;
            self.pending_cover_set = false;
            self.status_hint = None;
            self.decode_gen = self.decode_gen.wrapping_add(1);
            if let Some(prev) = self.preview_image.take() {
                cx.drop_image(prev, None);
            }
        } else {
            self.page_index = self.page_index.min(self.total_pages - 1);
        }
        let req_id = self.begin_request(cx);
        (
            req_id,
            self.page_index,
            self.apply_filters,
            self.show_panel_boxes,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sync_book_state(
        &mut self,
        book_id: &str,
        book_title: &str,
        total_pages: usize,
        sharpen: ComicSharpen,
        gamma_pct: u16,
        clean_scans: bool,
        one_bit_bw: bool,
        auto_stitch_spreads: bool,
        trim_leading: usize,
        trim_trailing: usize,
        editable: bool,
        render_signature: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.book_id != book_id {
            return;
        }
        self.sync_window_title(book_title, window, cx);
        if total_pages > 0 {
            self.has_real_page_count = true;
            self.total_pages = total_pages;
            self.page_index = self.page_index.min(self.total_pages - 1);
        }
        let (trim_leading, trim_trailing) = if self.has_real_page_count {
            clamp_trim(self.total_pages, trim_leading, trim_trailing)
        } else {
            (trim_leading, trim_trailing)
        };
        let render_changed = self.render_signature != render_signature;
        self.sharpen = sharpen;
        self.gamma_pct = normalize_gamma_pct(gamma_pct);
        self.clean_scans = clean_scans;
        self.one_bit_bw = one_bit_bw;
        self.auto_stitch_spreads = auto_stitch_spreads;
        self.trim_leading = trim_leading;
        self.trim_trailing = trim_trailing;
        self.editable = editable;
        self.render_signature = render_signature;
        if render_changed {
            self.request_page(
                self.page_index,
                self.apply_filters,
                self.show_panel_boxes,
                cx,
            );
        } else {
            cx.notify();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply_preview_ready(
        &mut self,
        book_id: &str,
        request_id: u64,
        page_index: usize,
        total_pages: usize,
        preview_jpeg: Vec<u8>,
        stitched_with_page: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if self.book_id != book_id || request_id != self.request_gen {
            return;
        }
        self.has_real_page_count = total_pages > 0;
        self.total_pages = total_pages.max(1);
        self.page_index = page_index.min(self.total_pages - 1);
        self.stitched_with_page = stitched_with_page;
        let (trim_leading, trim_trailing) =
            clamp_trim(self.total_pages, self.trim_leading, self.trim_trailing);
        self.trim_leading = trim_leading;
        self.trim_trailing = trim_trailing;
        self.decode_gen = self.decode_gen.wrapping_add(1);
        let generation = self.decode_gen;
        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move { decode_render_image_from_bytes(&preview_jpeg) })
                .await;
            let _ = this.update(cx, |win, cx| {
                if win.decode_gen != generation {
                    if let Some(img) = decoded {
                        cx.drop_image(img, None);
                    }
                    return;
                }
                win.loading = false;
                if let Some(next_image) = decoded {
                    if let Some(prev) = win.preview_image.replace(next_image) {
                        cx.drop_image(prev, None);
                    }
                } else {
                    win.status_hint = Some("Couldn't decode preview image.".to_owned());
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn apply_preview_error(
        &mut self,
        book_id: &str,
        request_id: u64,
        message: String,
        cx: &mut Context<Self>,
    ) {
        if self.book_id != book_id || request_id != self.request_gen {
            return;
        }
        self.loading = false;
        self.status_hint = Some(message);
        cx.notify();
    }

    pub fn notify_cover_updated(&mut self, book_id: &str, cx: &mut Context<Self>) {
        if self.book_id == book_id && self.pending_cover_set {
            self.pending_cover_set = false;
            self.status_hint = Some("Updated book cover from page.".to_owned());
            cx.notify();
        }
    }

    pub fn notify_cover_error(&mut self, message: String, cx: &mut Context<Self>) {
        if self.pending_cover_set {
            self.pending_cover_set = false;
            self.status_hint = Some(message);
            cx.notify();
        }
    }

    pub fn set_loading_failed(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.pending_cover_set {
            self.loading = false;
            self.pending_cover_set = false;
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
        if clamped != self.page_index {
            self.status_hint = None;
        }
        self.page_index = clamped;
        self.apply_filters = apply_filters;
        self.show_panel_boxes = show_panel_boxes;
        let request_id = self.begin_request(cx);
        let book_id = self.book_id.clone();
        let sent = self
            .parent
            .update(cx, |app, cx| {
                app.request_comic_preview_for_book(
                    &book_id,
                    request_id,
                    clamped,
                    apply_filters,
                    show_panel_boxes,
                    cx,
                )
            })
            .unwrap_or(false);
        if !sent {
            self.loading = false;
            self.status_hint = Some("Preview engine is unavailable.".to_owned());
        }
        cx.notify();
    }

    fn set_sharpen(&mut self, sharpen: ComicSharpen, cx: &mut Context<Self>) {
        if !self.editable || (self.sharpen == sharpen && self.apply_filters) {
            return;
        }
        let changed = self.sharpen != sharpen;
        self.sharpen = sharpen;
        if changed {
            let book_id = self.book_id.clone();
            let _ = self.parent.update(cx, |app, cx| {
                app.set_book_comic_image_overrides(&book_id, Some(sharpen), None, cx);
            });
        }
        self.request_page(self.page_index, true, self.show_panel_boxes, cx);
    }

    fn set_gamma(&mut self, gamma_pct: u16, cx: &mut Context<Self>) {
        if !self.editable {
            return;
        }
        let gamma_pct = normalize_gamma_pct(gamma_pct);
        if self.gamma_pct == gamma_pct && self.apply_filters {
            return;
        }
        let changed = self.gamma_pct != gamma_pct;
        self.gamma_pct = gamma_pct;
        if changed {
            let book_id = self.book_id.clone();
            let _ = self.parent.update(cx, |app, cx| {
                app.set_book_comic_image_overrides(&book_id, None, Some(gamma_pct), cx);
            });
        }
        self.request_page(self.page_index, true, self.show_panel_boxes, cx);
    }

    fn set_clean_scans(&mut self, clean_scans: bool, cx: &mut Context<Self>) {
        if !self.editable {
            return;
        }
        let book_id = self.book_id.clone();
        let updated = self
            .parent
            .update(cx, |app, cx| {
                if app.set_book_comic_clean_scans(&book_id, clean_scans, cx) {
                    Some(
                        app.comic_preview_init(&book_id)
                            .map(|init| init.render_signature),
                    )
                } else {
                    None
                }
            })
            .ok()
            .flatten();
        if let Some(next_signature) = updated {
            self.clean_scans = clean_scans;
            self.apply_filters = true;
            if let Some(sig) = next_signature {
                self.render_signature = sig;
            } else {
                self.render_signature = self.render_signature.wrapping_add(1);
            }
            self.request_page(self.page_index, true, self.show_panel_boxes, cx);
        }
    }

    fn set_one_bit_bw(&mut self, one_bit_bw: bool, cx: &mut Context<Self>) {
        if !self.editable {
            return;
        }
        let book_id = self.book_id.clone();
        let updated = self
            .parent
            .update(cx, |app, cx| {
                if app.set_book_comic_one_bit_bw(&book_id, one_bit_bw, cx) {
                    Some(
                        app.comic_preview_init(&book_id)
                            .map(|init| init.render_signature),
                    )
                } else {
                    None
                }
            })
            .ok()
            .flatten();
        if let Some(next_signature) = updated {
            self.one_bit_bw = one_bit_bw;
            self.apply_filters = true;
            if let Some(sig) = next_signature {
                self.render_signature = sig;
            } else {
                self.render_signature = self.render_signature.wrapping_add(1);
            }
            self.request_page(self.page_index, true, self.show_panel_boxes, cx);
        }
    }

    fn set_auto_stitch_spreads(&mut self, auto_stitch: bool, cx: &mut Context<Self>) {
        if !self.editable {
            return;
        }
        let book_id = self.book_id.clone();
        let updated = self
            .parent
            .update(cx, |app, cx| {
                if app.set_book_comic_auto_stitch_spreads(&book_id, auto_stitch, cx) {
                    Some(
                        app.comic_preview_init(&book_id)
                            .map(|init| init.render_signature),
                    )
                } else {
                    None
                }
            })
            .ok()
            .flatten();
        if let Some(next_signature) = updated {
            self.auto_stitch_spreads = auto_stitch;
            self.apply_filters = true;
            if let Some(sig) = next_signature {
                self.render_signature = sig;
            } else {
                self.render_signature = self.render_signature.wrapping_add(1);
            }
            self.request_page(self.page_index, true, self.show_panel_boxes, cx);
        }
    }

    fn set_current_page_as_cover(&mut self, cx: &mut Context<Self>) {
        if !self.editable {
            return;
        }
        let book_id = self.book_id.clone();
        let page_index = self.page_index;
        let sent = self
            .parent
            .update(cx, |app, cx| {
                app.set_comic_page_as_cover(&book_id, page_index, true, cx)
            })
            .unwrap_or(false);
        if sent {
            self.pending_cover_set = true;
            self.status_hint = Some(format!("Setting page {} as cover…", page_index + 1));
        } else {
            self.pending_cover_set = false;
            self.status_hint = Some("Couldn't update cover right now.".to_owned());
        }
        cx.notify();
    }

    fn apply_trim(
        &mut self,
        trim_leading: usize,
        trim_trailing: usize,
        hint: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if !self.editable {
            return;
        }
        let (trim_leading, trim_trailing) =
            clamp_trim(self.total_pages, trim_leading, trim_trailing);
        if self.trim_leading == trim_leading && self.trim_trailing == trim_trailing {
            return;
        }
        self.trim_leading = trim_leading;
        self.trim_trailing = trim_trailing;
        self.status_hint = hint;
        let book_id = self.book_id.clone();
        let _ = self.parent.update(cx, |app, cx| {
            app.set_book_comic_trim(&book_id, trim_leading, trim_trailing, cx);
        });
        cx.notify();
    }

    fn render_navigation_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = cx.theme().colors;
        let can_prev = self.page_index > 0;
        let can_next = self.page_index + 1 < self.total_pages;
        let apply_filters = self.apply_filters;
        let show_panels = self.show_panel_boxes;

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
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.request_page(
                                    this.page_index.saturating_sub(1),
                                    this.apply_filters,
                                    this.show_panel_boxes,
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
                    .when_some(
                        self.apply_filters
                            .then_some(self.stitched_with_page)
                            .flatten(),
                        |bar, other_page| {
                            bar.child(
                                div()
                                    .px_2()
                                    .py(px(2.))
                                    .rounded_full()
                                    .bg(colors.success.opacity(0.14))
                                    .border_1()
                                    .border_color(colors.success.opacity(0.35))
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.success)
                                    .child(format!("Stitched with p. {}", other_page + 1)),
                            )
                        },
                    )
                    .child(
                        Button::new("preview-win-next")
                            .outline()
                            .small()
                            .icon(I::ChevronRight)
                            .label("Next")
                            .tooltip("Next page (→)")
                            .disabled(!can_next)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.request_page(
                                    this.page_index + 1,
                                    this.apply_filters,
                                    this.show_panel_boxes,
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
                                    .on_change(cx.listener(|this, _, _, cx| {
                                        this.request_page(
                                            this.page_index,
                                            this.apply_filters,
                                            !this.show_panel_boxes,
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
                                    .on_change(cx.listener(|this, _, _, cx| {
                                        this.request_page(
                                            this.page_index,
                                            !this.apply_filters,
                                            this.show_panel_boxes,
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            )
    }

    fn render_tools_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = cx.theme().colors;
        let editable = self.editable;
        let sharpen = self.sharpen;
        let gamma_pct = self.gamma_pct;
        let clean_scans = self.clean_scans;
        let one_bit_bw = self.one_bit_bw;
        let auto_stitch = self.auto_stitch_spreads;
        let page_index = self.page_index;
        let total_pages = self.total_pages;
        let trim_leading = self.trim_leading;
        let trim_trailing = self.trim_trailing;
        let has_trim = trim_leading > 0 || trim_trailing > 0;
        let candidate_trailing = total_pages.saturating_sub(1).saturating_sub(page_index);

        let trim_before_disabled = !editable
            || page_index == 0
            || page_index == trim_leading
            || page_index.saturating_add(trim_trailing) >= total_pages;
        let trim_after_disabled = !editable
            || page_index + 1 >= total_pages
            || candidate_trailing == trim_trailing
            || trim_leading.saturating_add(candidate_trailing) >= total_pages;

        let sharpen_pills: Vec<_> = ComicSharpen::all()
            .iter()
            .copied()
            .map(|mode| {
                let selected = sharpen == mode;
                let id = SharedString::from(format!("preview-win-sharpen-{}", mode.as_str()));
                div()
                    .id(id)
                    .h(px(22.))
                    .px_2()
                    .rounded(px(5.))
                    .flex()
                    .items_center()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .when(editable, |el| el.cursor_pointer())
                    .when(!editable, |el| el.opacity(0.6))
                    .when(selected, |el| {
                        el.bg(colors.background).text_color(colors.foreground)
                    })
                    .when(!selected, |el| {
                        el.text_color(colors.muted_foreground).when(editable, |h| {
                            h.hover(move |s| s.text_color(colors.foreground))
                        })
                    })
                    .when(editable, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.set_sharpen(mode, cx);
                        }))
                    })
                    .child(mode.label())
            })
            .collect();

        div()
            .px_5()
            .py_2()
            .flex_shrink_0()
            .bg(colors.secondary)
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
                    .flex_wrap()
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
                                    .child("Sharpen"),
                            )
                            .child(SegmentedGroup::new(sharpen_pills)),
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
                                    .child("Gamma"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        Button::new("preview-win-gamma-dec")
                                            .outline()
                                            .small()
                                            .icon(I::Minus)
                                            .tooltip("Darker blacks & midtones (-10%)")
                                            .disabled(!editable || gamma_pct <= MIN_COMIC_GAMMA_PCT)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let next = this
                                                    .gamma_pct
                                                    .saturating_sub(GAMMA_STEP)
                                                    .max(MIN_COMIC_GAMMA_PCT);
                                                this.set_gamma(next, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("preview-win-gamma-reset")
                                            .ghost()
                                            .small()
                                            .compact()
                                            .min_w(px(44.))
                                            .label(format!("{gamma_pct}%"))
                                            .tooltip("Reset gamma to 100%")
                                            .disabled(!editable)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.set_gamma(DEFAULT_GAMMA_PCT, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("preview-win-gamma-inc")
                                            .outline()
                                            .small()
                                            .icon(I::Plus)
                                            .tooltip("Brighter midtones (+10%)")
                                            .disabled(!editable || gamma_pct >= MAX_COMIC_GAMMA_PCT)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let next = this
                                                    .gamma_pct
                                                    .saturating_add(GAMMA_STEP)
                                                    .min(MAX_COMIC_GAMMA_PCT);
                                                this.set_gamma(next, cx);
                                            })),
                                    ),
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
                                    .child("Clean scans"),
                            )
                            .child(
                                Switch::new("preview-win-clean-scans")
                                    .small()
                                    .checked(clean_scans)
                                    .disabled(!editable)
                                    .color(colors.primary)
                                    .accessibility_label(
                                        "Clean comic scans (pure white paper & true blacks)",
                                    )
                                    .on_change(cx.listener(|this, _, _, cx| {
                                        let next = !this.clean_scans;
                                        this.set_clean_scans(next, cx);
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
                                    .child("1-bit B&W"),
                            )
                            .child(
                                Switch::new("preview-win-one-bit-bw")
                                    .small()
                                    .checked(one_bit_bw)
                                    .disabled(!editable)
                                    .color(colors.primary)
                                    .accessibility_label(
                                        "1-bit B&W compression for grayscale manga pages",
                                    )
                                    .on_change(cx.listener(|this, _, _, cx| {
                                        let next = !this.one_bit_bw;
                                        this.set_one_bit_bw(next, cx);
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
                                    .child("Auto-stitch"),
                            )
                            .child(
                                Switch::new("preview-win-auto-stitch")
                                    .small()
                                    .checked(auto_stitch)
                                    .disabled(!editable)
                                    .color(colors.primary)
                                    .accessibility_label("Auto-stitch split double-page spreads")
                                    .on_change(cx.listener(|this, _, _, cx| {
                                        let next = !this.auto_stitch_spreads;
                                        this.set_auto_stitch_spreads(next, cx);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("preview-win-set-cover")
                            .outline()
                            .small()
                            .icon(I::Image)
                            .label("Set as Cover")
                            .tooltip("Use this page as the book cover (cropped to 2:3)")
                            .disabled(!editable)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_current_page_as_cover(cx);
                            })),
                    )
                    .child(
                        Button::new("preview-win-trim-before")
                            .outline()
                            .small()
                            .icon(I::Scissors)
                            .label("Trim Before")
                            .tooltip("Skip all pages before this page during conversion")
                            .disabled(trim_before_disabled)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let next_leading = this.page_index;
                                let hint = if next_leading == 1 {
                                    "Trimmed first page".to_owned()
                                } else {
                                    format!("Trimmed first {next_leading} pages")
                                };
                                this.apply_trim(next_leading, this.trim_trailing, Some(hint), cx);
                            })),
                    )
                    .child(
                        Button::new("preview-win-trim-after")
                            .outline()
                            .small()
                            .icon(I::Scissors)
                            .label("Trim After")
                            .tooltip("Skip all pages after this page during conversion")
                            .disabled(trim_after_disabled)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let next_trailing = this
                                    .total_pages
                                    .saturating_sub(1)
                                    .saturating_sub(this.page_index);
                                let hint = if next_trailing == 1 {
                                    "Trimmed last page".to_owned()
                                } else {
                                    format!("Trimmed last {next_trailing} pages")
                                };
                                this.apply_trim(this.trim_leading, next_trailing, Some(hint), cx);
                            })),
                    )
                    .when(has_trim, |group| {
                        group.child(
                            Button::new("preview-win-reset-trim")
                                .ghost()
                                .small()
                                .icon(I::RotateCcw)
                                .label("Reset trim")
                                .tooltip("Keep all pages")
                                .disabled(!editable)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.apply_trim(0, 0, Some("Reset page trim".to_owned()), cx);
                                })),
                        )
                    }),
            )
    }

    fn render_status_strip(&self, cx: &mut Context<Self>) -> Option<Div> {
        let has_trim = self.trim_leading > 0 || self.trim_trailing > 0;
        let is_trimmed = self.page_index < self.trim_leading
            || self.page_index >= self.total_pages.saturating_sub(self.trim_trailing);
        if !is_trimmed && !has_trim && self.status_hint.is_none() {
            return None;
        }

        let colors = cx.theme().colors;
        let total_pages = self.total_pages;
        let first_kept = self.trim_leading + 1;
        let last_kept = total_pages.saturating_sub(self.trim_trailing);
        let kept_summary = if first_kept >= last_kept {
            format!("Keeping page {first_kept} of {total_pages}")
        } else {
            format!("Keeping pages {first_kept}–{last_kept} of {total_pages}")
        };

        Some(
            div()
                .px_5()
                .py_2()
                .flex_shrink_0()
                .bg(colors.background)
                .border_b_1()
                .border_color(colors.border)
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .when(is_trimmed || has_trim, |strip| {
                    strip.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .when(is_trimmed, |left| {
                                left.child(
                                    div()
                                        .px_2p5()
                                        .py(px(2.))
                                        .rounded_full()
                                        .bg(colors.warning.opacity(0.14))
                                        .border_1()
                                        .border_color(colors.warning.opacity(0.35))
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(colors.warning)
                                        .child(
                                            "This page is trimmed and will be skipped during conversion",
                                        ),
                                )
                            })
                            .when(has_trim, |left| {
                                left.child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(colors.muted_foreground)
                                        .child(kept_summary),
                                )
                            }),
                    )
                })
                .when_some(self.status_hint.clone(), |strip, hint| {
                    strip.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.foreground)
                                    .child(hint),
                            )
                            .child(
                                Button::new("preview-win-dismiss-hint")
                                    .ghost()
                                    .xsmall()
                                    .icon(I::X)
                                    .tooltip("Dismiss")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.status_hint = None;
                                        cx.notify();
                                    })),
                            ),
                    )
                }),
        )
    }
}

impl Render for ComicPreviewWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let nav_bar = self.render_navigation_bar(cx);
        let tools_bar = self.render_tools_bar(cx);
        let status_strip = self.render_status_strip(cx);

        div()
            .id("comic-preview-window")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.background)
            .text_color(colors.foreground)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.modifiers.modified() {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "escape" => {
                        this.clear_resources(cx);
                        this.notify_parent_closed(cx);
                        window.remove_window();
                    }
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
            .on_action(cx.listener(|this, _: &crate::Quit, _, cx| {
                let _ = this.parent.update(cx, |app, cx| {
                    if app.can_close(cx) {
                        cx.quit();
                    }
                });
            }))
            .child(
                self.title_bar_view
                    .clone()
                    .cached(CachedWindowTitleBar::cache_style()),
            )
            .child(nav_bar)
            .child(tools_bar)
            .when_some(status_strip, |root, strip| root.child(strip))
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
