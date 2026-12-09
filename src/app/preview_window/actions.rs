use super::{ComicPreviewWindow, clamp_trim, normalize_gamma_pct};
use crate::{
    app::KindleThing,
    settings::{ColorProfile, ComicSharpen, PreviewSoftProof},
};
use gpui_kit::*;

impl ComicPreviewWindow {
    pub(super) fn request_page(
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
        let soft_proof = self.soft_proof;
        let sent = self
            .parent
            .update(cx, |app, cx| {
                app.request_comic_preview_for_book(
                    &book_id,
                    request_id,
                    clamped,
                    apply_filters,
                    show_panel_boxes,
                    soft_proof,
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

    pub(super) fn set_soft_proof(&mut self, mode: PreviewSoftProof, cx: &mut Context<Self>) {
        if self.soft_proof == mode {
            return;
        }
        self.soft_proof = mode;
        self.request_page(
            self.page_index,
            self.apply_filters,
            self.show_panel_boxes,
            cx,
        );
    }

    pub(super) fn set_color_profile(&mut self, profile: ColorProfile, cx: &mut Context<Self>) {
        if !self.editable {
            return;
        }
        let book_id = self.book_id.clone();
        let updated = self
            .parent
            .update(cx, |app, cx| {
                if app.set_book_comic_color_profile(&book_id, profile, cx) {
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
        if let Some(next_sig) = updated {
            self.color_profile = profile;
            self.apply_filters = true;
            if let Some(sig) = next_sig {
                self.render_signature = sig;
            }
            self.request_page(self.page_index, true, self.show_panel_boxes, cx);
        }
    }

    pub(super) fn set_sharpen(&mut self, sharpen: ComicSharpen, cx: &mut Context<Self>) {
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

    pub(super) fn set_gamma(&mut self, gamma_pct: u16, cx: &mut Context<Self>) {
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

    fn apply_bool_comic_override(
        &mut self,
        value: bool,
        apply_parent: impl FnOnce(&mut KindleThing, &str, bool, &mut Context<KindleThing>) -> bool,
        set_local: impl FnOnce(&mut Self, bool),
        cx: &mut Context<Self>,
    ) {
        if !self.editable {
            return;
        }
        let book_id = self.book_id.clone();
        let updated = self
            .parent
            .update(cx, |app, cx| {
                if apply_parent(app, &book_id, value, cx) {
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
            set_local(self, value);
            self.apply_filters = true;
            if let Some(sig) = next_signature {
                self.render_signature = sig;
            } else {
                self.render_signature = self.render_signature.wrapping_add(1);
            }
            self.request_page(self.page_index, true, self.show_panel_boxes, cx);
        }
    }

    pub(super) fn set_clean_scans(&mut self, clean_scans: bool, cx: &mut Context<Self>) {
        self.apply_bool_comic_override(
            clean_scans,
            |app, id, val, cx| app.set_book_comic_clean_scans(id, val, cx),
            |this, val| this.clean_scans = val,
            cx,
        );
    }

    pub(super) fn set_one_bit_bw(&mut self, one_bit_bw: bool, cx: &mut Context<Self>) {
        self.apply_bool_comic_override(
            one_bit_bw,
            |app, id, val, cx| app.set_book_comic_one_bit_bw(id, val, cx),
            |this, val| this.one_bit_bw = val,
            cx,
        );
    }

    pub(super) fn set_four_bit_png(&mut self, four_bit_png: bool, cx: &mut Context<Self>) {
        self.apply_bool_comic_override(
            four_bit_png,
            |app, id, val, cx| app.set_book_comic_four_bit_png(id, val, cx),
            |this, val| this.four_bit_png = val,
            cx,
        );
    }

    pub(super) fn set_auto_stitch_spreads(&mut self, auto_stitch: bool, cx: &mut Context<Self>) {
        self.apply_bool_comic_override(
            auto_stitch,
            |app, id, val, cx| app.set_book_comic_auto_stitch_spreads(id, val, cx),
            |this, val| this.auto_stitch_spreads = val,
            cx,
        );
    }

    pub(super) fn set_current_page_as_cover(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn apply_trim(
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
}
