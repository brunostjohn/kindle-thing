use super::{
    BookPreviewWindow,
    metrics::{PageItem, PaginationKey},
    pagination::paginate_chapter_blocks,
};
use crate::{
    app::components::decode_render_image_from_bytes,
    engine::{
        book_preview::{BookPreviewBlock, BookPreviewContent},
        typography::ReadingPreset,
    },
};
use gpui_kit::*;
use std::{
    hash::{Hash, Hasher},
    sync::Arc,
};

impl BookPreviewWindow {
    pub(super) fn request_section(
        &mut self,
        section_index: Option<usize>,
        apply_processing: bool,
        cx: &mut Context<Self>,
    ) {
        self.apply_processing = apply_processing;
        if let Some(idx) = section_index {
            self.section_index = idx.min(self.total_sections.saturating_sub(1));
        }
        self.status_hint = None;
        let request_id = self.begin_request(cx);
        let book_id = self.book_id.clone();
        let sent = self
            .parent
            .update(cx, |app, cx| {
                app.request_book_preview_for_book(
                    &book_id,
                    request_id,
                    section_index,
                    apply_processing,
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

    pub(super) fn go_prev_page(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        if self.page_in_section > 0 {
            self.page_in_section -= 1;
            cx.notify();
        } else if self.section_index > 0 {
            let prev_section = self.section_index - 1;
            self.pending_open_at_last_page = true;
            self.request_section(Some(prev_section), self.apply_processing, cx);
        }
    }

    pub(super) fn go_next_page(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let is_reflow = matches!(
            self.loaded_output.as_ref().map(|o| &o.content),
            Some(BookPreviewContent::Reflow { .. })
        );
        let pages_in_section = if is_reflow {
            self.paginated_pages.len().max(1)
        } else {
            1
        };
        if self.page_in_section + 1 < pages_in_section {
            self.page_in_section += 1;
            cx.notify();
        } else if self.section_index + 1 < self.total_sections {
            let next_section = self.section_index + 1;
            self.pending_open_at_last_page = false;
            self.request_section(Some(next_section), self.apply_processing, cx);
        }
    }

    pub(super) fn go_prev_section(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.section_index == 0 {
            return;
        }
        self.pending_open_at_last_page = false;
        self.request_section(Some(self.section_index - 1), self.apply_processing, cx);
    }

    pub(super) fn go_next_section(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.section_index + 1 >= self.total_sections {
            return;
        }
        self.pending_open_at_last_page = false;
        self.request_section(Some(self.section_index + 1), self.apply_processing, cx);
    }

    pub(super) fn ensure_paginated(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(output) = self.loaded_output.as_ref() else {
            return;
        };
        let BookPreviewContent::Reflow {
            chapter_title,
            blocks,
            effective_css,
            publisher_sans,
            applied_drop_caps,
        } = &output.content
        else {
            return;
        };

        let mut css_hasher = std::collections::hash_map::DefaultHasher::new();
        format!("{effective_css:?}").hash(&mut css_hasher);
        let key = PaginationKey {
            request_gen: self.request_gen,
            section_index: output.section_index,
            viewport: self.viewport,
            font_scale_pct: self.font_scale_pct,
            apply_processing: self.apply_processing,
            typography_fp: if self.apply_processing {
                self.typography.fingerprint()
            } else {
                String::new()
            },
            css_hash: css_hasher.finish(),
        };

        if self.paginated_key.as_ref() != Some(&key) {
            let metrics = self.compute_reflow_metrics(effective_css, *publisher_sans, cx);
            let pages = paginate_chapter_blocks(
                chapter_title,
                blocks,
                effective_css,
                self.apply_processing && *applied_drop_caps,
                if self.apply_processing {
                    self.typography.preset
                } else {
                    ReadingPreset::Publisher
                },
                &metrics,
                window,
            );
            self.paginated_pages = pages;
            self.paginated_key = Some(key);
            if self.pending_open_at_last_page {
                self.pending_open_at_last_page = false;
                self.page_in_section = self.paginated_pages.len().saturating_sub(1);
            } else {
                self.page_in_section = self
                    .page_in_section
                    .min(self.paginated_pages.len().saturating_sub(1));
            }
            self.decoded_inline_key = None;
        }

        // Lazily decode ONLY inline images that appear on the currently visible page!
        self.ensure_inline_images_for_current_page(cx);
    }

    fn ensure_inline_images_for_current_page(&mut self, cx: &mut Context<Self>) {
        let page_key = (self.section_index, self.page_in_section, self.request_gen);
        if self.decoded_inline_key == Some(page_key) {
            return;
        }
        self.decoded_inline_key = Some(page_key);

        let needed_indices: Vec<usize> = self
            .paginated_pages
            .get(self.page_in_section)
            .map(|page| {
                page.items
                    .iter()
                    .filter_map(|item| match item {
                        PageItem::Image { block_idx, .. } => Some(*block_idx),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();

        // Drop textures not on the current page so GPU memory stays minimal
        let stale_keys: Vec<usize> = self
            .inline_images
            .keys()
            .copied()
            .filter(|k| !needed_indices.contains(k))
            .collect();
        for k in stale_keys {
            if let Some(img) = self.inline_images.remove(&k) {
                cx.drop_image(img, None);
            }
        }

        let Some(BookPreviewContent::Reflow { blocks, .. }) =
            self.loaded_output.as_ref().map(|o| &o.content)
        else {
            return;
        };

        let to_decode: Vec<(usize, Vec<u8>)> = needed_indices
            .into_iter()
            .filter(|idx| !self.inline_images.contains_key(idx))
            .filter_map(|idx| match blocks.get(idx) {
                Some(BookPreviewBlock::Image { jpeg_bytes, .. }) => Some((idx, jpeg_bytes.clone())),
                _ => None,
            })
            .collect();

        if to_decode.is_empty() {
            return;
        }

        self.decode_gen = self.decode_gen.wrapping_add(1);
        let generation = self.decode_gen;
        cx.spawn(async move |this, cx| {
            let decoded: Vec<(usize, Option<Arc<RenderImage>>)> = cx
                .background_executor()
                .spawn(async move {
                    to_decode
                        .into_iter()
                        .map(|(idx, bytes)| (idx, decode_render_image_from_bytes(&bytes)))
                        .collect()
                })
                .await;
            let _ = this.update(cx, |win, cx| {
                if win.decode_gen != generation {
                    for (_, img) in decoded {
                        if let Some(img) = img {
                            cx.drop_image(img, None);
                        }
                    }
                    return;
                }
                for (idx, img) in decoded {
                    if let Some(img) = img
                        && let Some(prev) = win.inline_images.insert(idx, img)
                    {
                        cx.drop_image(prev, None);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
