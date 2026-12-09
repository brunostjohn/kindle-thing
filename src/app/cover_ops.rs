use super::*;

impl KindleThing {
    pub(super) fn apply_cover_url_for_book(
        &mut self,
        book_id: &str,
        url: String,
        crop_to_kindle: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() || !self.is_book_editable_now(book_id) {
            return;
        }
        self.close_metadata_modal();
        if self.send(Request::ApplyCoverUrl {
            id: book_id.to_owned(),
            url,
            crop_to_kindle,
        }) {
            self.notice = Some("Downloading cover…".into());
        }
        cx.notify();
    }

    pub(super) fn crop_book_cover_to_kindle(&mut self, book_id: &str, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        let cover_path = self
            .books
            .iter()
            .find(|b| {
                b.id == book_id && b.editable() && self.active.as_deref() != Some(b.id.as_str())
            })
            .and_then(|b| {
                b.custom_cover
                    .as_ref()
                    .filter(|p| p.is_file())
                    .or_else(|| b.cover.as_ref().filter(|p| p.is_file()))
                    .cloned()
            });
        let Some(path) = cover_path else {
            self.notice = Some("This book doesn't have a cover image to crop.".into());
            cx.notify();
            return;
        };
        let id = book_id.to_owned();
        self.notice = Some("Cropping cover to Kindle 2:3 ratio…".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let read_res = cx
                .background_executor()
                .spawn(async move { std::fs::read(&path) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if !app.is_book_editable_now(&id) {
                    return;
                }
                match read_res {
                    Ok(bytes) if !bytes.is_empty() => {
                        app.send(Request::ApplyCoverBytes {
                            id,
                            bytes,
                            crop_to_kindle: true,
                        });
                        cx.notify();
                    }
                    Ok(_) => {
                        app.notice = Some("The cover file is empty.".into());
                        cx.notify();
                    }
                    Err(err) => {
                        app.notice = Some(format!("Couldn't read cover image: {err}"));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn apply_clipboard_cover_payload(
        &mut self,
        id: String,
        payload: crate::platform::ClipboardPayload,
        cx: &mut Context<Self>,
    ) {
        if !self.is_book_editable_now(&id) {
            return;
        }
        match payload {
            crate::platform::ClipboardPayload::ImageBytes(bytes) => {
                if self.send(Request::ApplyCoverBytes {
                    id,
                    bytes,
                    crop_to_kindle: true,
                }) {
                    self.notice = Some("Applying cover image from clipboard…".into());
                }
                cx.notify();
            }
            crate::platform::ClipboardPayload::Files(paths) => {
                if let Some(path) = paths
                    .into_iter()
                    .find(|p| p.is_file() && is_cover_image_path(p))
                {
                    self.apply_custom_cover(&id, path, cx);
                } else {
                    self.notice = Some("Clipboard does not contain an image or image URL.".into());
                    cx.notify();
                }
            }
            crate::platform::ClipboardPayload::Url(url) => {
                if self.send(Request::ApplyCoverUrl {
                    id,
                    url,
                    crop_to_kindle: true,
                }) {
                    self.notice = Some("Downloading cover image from clipboard URL…".into());
                }
                cx.notify();
            }
            crate::platform::ClipboardPayload::Empty => {
                self.notice = Some("Clipboard does not contain an image or image URL.".into());
                cx.notify();
            }
        }
    }

    pub(super) fn paste_cover_for_book(&mut self, book_id: &str, cx: &mut Context<Self>) {
        if !self.engine_ready() || !self.is_book_editable_now(book_id) {
            return;
        }
        let id = book_id.to_owned();
        if !crate::platform::read_system_clipboard_needs_background() {
            let payload = crate::platform::read_system_clipboard();
            self.apply_clipboard_cover_payload(id, payload, cx);
            return;
        }
        cx.spawn(async move |this, cx| {
            let payload = cx
                .background_executor()
                .spawn(async move { crate::platform::read_system_clipboard() })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.apply_clipboard_cover_payload(id, payload, cx);
            });
        })
        .detach();
    }

    pub(super) fn pick_custom_cover_for_book(
        &mut self,
        book_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(target_os = "macos")]
        {
            let rx = crate::platform::prompt_for_filtered_files(
                "Choose",
                false,
                crate::platform::SUPPORTED_COVER_SUFFIXES,
            );
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Some(paths)) = rx.recv().await
                    && let Some(path) = paths.into_iter().next()
                {
                    let _ = this.update(cx, |view, cx| {
                        view.apply_custom_cover(&book_id, path, cx);
                    });
                }
            })
            .detach();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let picker = cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("Choose".into()),
            });
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Ok(Some(paths))) = picker.await
                    && let Some(path) = paths.into_iter().next()
                {
                    let _ = this.update(cx, |view, cx| {
                        view.apply_custom_cover(&book_id, path, cx);
                    });
                }
            })
            .detach();
        }
    }

    pub(super) fn apply_custom_cover(
        &mut self,
        book_id: &str,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if !self.is_book_editable_now(book_id) || uuid::Uuid::parse_str(book_id).is_err() {
            return;
        }
        let cov_bytes = match crate::engine::covers::load_custom_cover_jpeg(&path) {
            Ok(b) => b,
            Err(err) => {
                self.notice = Some(err.to_string());
                cx.notify();
                return;
            }
        };
        let folder = self.root.join("books").join(book_id);
        let _ = std::fs::create_dir_all(&folder);
        if let Ok(rd) = std::fs::read_dir(&folder) {
            for entry in rd.flatten() {
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with("custom-cover") && n.ends_with(".jpg"))
                {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        let thumb_path = folder.join(format!(
            "custom-cover-{}.jpg",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ));
        if std::fs::write(&thumb_path, &cov_bytes).is_err() {
            self.notice = Some("Couldn't save custom cover image.".into());
            cx.notify();
            return;
        }
        if let Some(book) = self.books.iter_mut().find(|b| b.id == book_id)
            && book.editable()
            && self.active.as_deref() != Some(book_id)
        {
            if let Some(prev) = book.cover.clone() {
                self.cover_cache.invalidate(&prev, cx);
            }
            book.custom_cover = Some(path);
            book.cover = Some(thumb_path);
            book.invalidate_output_on_edit();
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window_for(Some(book_id), false, cx);
            cx.notify();
        }
    }

    pub(super) fn clear_custom_cover_for_book(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.is_book_editable_now(id) {
            return;
        }
        let folder = self.root.join("books").join(id);
        let restored_thumb = folder.join("cover-thumb.jpg");
        let restored_cover = restored_thumb.is_file().then_some(restored_thumb);
        if let Some(book) = self.books.iter_mut().find(|b| b.id == id)
            && book.editable()
            && self.active.as_deref() != Some(id)
        {
            if let Some(prev) = book.cover.clone() {
                self.cover_cache.invalidate(&prev, cx);
            }
            book.custom_cover = None;
            book.cover = restored_cover;
            book.invalidate_output_on_edit();
            if uuid::Uuid::parse_str(id).is_ok()
                && let Ok(rd) = std::fs::read_dir(&folder)
            {
                for entry in rd.flatten() {
                    if entry
                        .file_name()
                        .to_str()
                        .is_some_and(|n| n.starts_with("custom-cover") && n.ends_with(".jpg"))
                    {
                        let _ = std::fs::remove_file(entry.path());
                    }
                }
            }
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window_for(Some(id), false, cx);
            cx.notify();
        }
    }

    #[allow(dead_code)]
    pub(super) fn fetch_open_library_cover_for_book(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        let target = self
            .books
            .iter()
            .find(|b| b.id == id && b.editable())
            .filter(|b| !b.isbn.trim().is_empty())
            .map(|b| (b.id.clone(), b.isbn.clone()));
        if let Some((id, isbn)) = target {
            self.notice = Some(format!("Fetching cover for ISBN {isbn}…"));
            self.send(Request::FetchOpenLibraryCover { id, isbn });
            cx.notify();
        }
    }
}
