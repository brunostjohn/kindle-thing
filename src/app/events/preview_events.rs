use super::super::*;
use super::EventOutcome;

impl KindleThing {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_comic_preview_ready(
        &mut self,
        book_id: String,
        request_id: u64,
        page_index: usize,
        total_pages: usize,
        preview_jpeg: Vec<u8>,
        stitched_with_page: Option<usize>,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        let mut out = EventOutcome::SILENT;
        if total_pages > 0
            && let Some(book) = self.books.iter_mut().find(|b| b.id == book_id)
            && book.pages == 0
        {
            book.pages = total_pages;
            out.persist = true;
            out.notify = true;
        }
        if let Some((win_handle, ref view)) = self.preview_window {
            let view = view.clone();
            let updated = win_handle.update(cx, |_, _, cx| {
                view.update(cx, |win, cx| {
                    win.apply_preview_ready(
                        &book_id,
                        request_id,
                        page_index,
                        total_pages,
                        preview_jpeg,
                        stitched_with_page,
                        cx,
                    );
                });
            });
            if updated.is_err() {
                self.preview_window = None;
            }
        }
        out
    }

    pub(super) fn on_comic_preview_error(
        &mut self,
        book_id: String,
        request_id: u64,
        message: String,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        if let Some((win_handle, ref view)) = self.preview_window {
            let view = view.clone();
            if win_handle
                .update(cx, |_, _, cx| {
                    view.update(cx, |win, cx| {
                        win.apply_preview_error(&book_id, request_id, message, cx);
                    });
                })
                .is_err()
            {
                self.preview_window = None;
            }
        }
        EventOutcome::SILENT
    }

    pub(super) fn on_book_preview_ready(
        &mut self,
        book_id: String,
        request_id: u64,
        output: crate::engine::book_preview::BookPreviewOutput,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        if let Some((win_handle, ref view)) = self.book_preview_window {
            let view = view.clone();
            if win_handle
                .update(cx, |_, window, cx| {
                    view.update(cx, |win, cx| {
                        win.apply_preview_ready(&book_id, request_id, output, window, cx);
                    });
                })
                .is_err()
            {
                self.book_preview_window = None;
            }
        }
        EventOutcome::SILENT
    }

    pub(super) fn on_book_preview_error(
        &mut self,
        book_id: String,
        request_id: u64,
        message: String,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        if let Some((win_handle, ref view)) = self.book_preview_window {
            let view = view.clone();
            if win_handle
                .update(cx, |_, _, cx| {
                    view.update(cx, |win, cx| {
                        win.apply_preview_error(&book_id, request_id, message, cx);
                    });
                })
                .is_err()
            {
                self.book_preview_window = None;
            }
        }
        EventOutcome::SILENT
    }
}
