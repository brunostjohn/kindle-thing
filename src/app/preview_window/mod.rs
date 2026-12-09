mod actions;
mod render;
pub(super) mod shared;
mod toolbar;

use super::KindleThing;
use super::components::{CachedWindowTitleBar, decode_render_image_from_bytes};
use crate::settings::{
    ColorProfile, ComicSharpen, MAX_COMIC_GAMMA_PCT, MIN_COMIC_GAMMA_PCT, PreviewSoftProof,
};
use gpui_kit::*;
use std::sync::Arc;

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

#[derive(Clone, Debug)]
pub struct ComicPreviewInit {
    pub book_id: String,
    pub book_title: String,
    pub total_pages: usize,
    pub sharpen: ComicSharpen,
    pub gamma_pct: u16,
    pub clean_scans: bool,
    pub one_bit_bw: bool,
    pub four_bit_png: bool,
    pub color_profile: ColorProfile,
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
    four_bit_png: bool,
    color_profile: ColorProfile,
    soft_proof: PreviewSoftProof,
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
        let initial_title = shared::format_preview_title(&init.book_title, "Comic");
        let (title_bar_view, focus, sub) = shared::setup_preview_window_chrome(
            initial_title.clone(),
            |this: &mut Self, cx| {
                this.clear_resources(cx);
                this.notify_parent_closed(cx);
            },
            |this: &Self| &this.title_bar_view,
            window,
            cx,
        );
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
            four_bit_png: init.four_bit_png,
            color_profile: init.color_profile,
            soft_proof: PreviewSoftProof::Off,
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

    pub(super) fn notify_parent_closed(&self, cx: &mut Context<Self>) {
        let _ = self.parent.update(cx, |app, _| {
            app.on_preview_window_closed();
        });
    }

    pub fn begin_request(&mut self, cx: &mut Context<Self>) -> u64 {
        shared::begin_request(&mut self.request_gen, &mut self.loading, cx)
    }

    fn sync_window_title(&mut self, title: &str, window: &mut Window, cx: &mut Context<Self>) {
        shared::sync_window_title(
            &mut self.last_window_title,
            &self.title_bar_view,
            title,
            "Comic",
            window,
            cx,
        );
    }

    pub fn load_book(
        &mut self,
        init: ComicPreviewInit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (u64, usize, bool, bool, PreviewSoftProof) {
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
        self.four_bit_png = init.four_bit_png;
        self.color_profile = init.color_profile;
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
            self.soft_proof,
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
        four_bit_png: bool,
        color_profile: ColorProfile,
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
        self.four_bit_png = four_bit_png;
        self.color_profile = color_profile;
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
        shared::apply_preview_error(
            &self.book_id,
            self.request_gen,
            &mut self.loading,
            &mut self.status_hint,
            book_id,
            request_id,
            message,
            cx,
        );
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
}
