use super::*;

impl KindleThing {
    pub(super) fn open_online_search(
        &mut self,
        tab: Option<OnlineSearchTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.online_search_view = true;
        self.online_search.show_downloads = false;
        self.settings_view = false;
        self.calibre_view = false;
        self.device_view = false;
        self.reader_notes_view = false;
        self.selection_anchor = None;
        self.focused_row_index = None;
        if let Some(tab) = tab {
            self.online_search.active_tab = tab;
            self.online_search.rebuild_search_rows();
        }
        self.online_search.ensure_downloads_index();
        if self.online_search.detail.is_none() {
            self.online_search
                .search_input
                .update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    pub(super) fn open_online_downloads(&mut self, cx: &mut Context<Self>) {
        self.online_search_view = true;
        self.online_search.show_downloads = true;
        self.settings_view = false;
        self.calibre_view = false;
        self.device_view = false;
        self.reader_notes_view = false;
        self.selection_anchor = None;
        self.focused_row_index = None;
        self.online_search.ensure_downloads_index();
        cx.notify();
    }

    pub(super) fn submit_online_search(&mut self, cx: &mut Context<Self>) {
        let query = self
            .online_search
            .search_input
            .read(cx)
            .value()
            .trim()
            .to_owned();
        if query.is_empty() || !self.engine_ready() {
            return;
        }
        self.online_search.search_gen = self.online_search.search_gen.wrapping_add(1);
        let search_id = self.online_search.search_gen;
        self.online_search.loading = true;
        self.online_search.show_downloads = false;
        self.online_search.detail = None;
        self.online_search.results = None;
        self.online_search.rebuild_search_rows();
        self.online_search.results_scroll.scroll_to_top();
        if !self.send(Request::OnlineSearch { search_id, query }) {
            self.online_search.loading = false;
        }
        cx.notify();
    }

    pub(super) fn open_online_comic_series(
        &mut self,
        series: ComicSeriesResult,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() {
            return;
        }
        self.online_search.detail_gen = self.online_search.detail_gen.wrapping_add(1);
        let request_id = self.online_search.detail_gen;
        self.online_search.show_downloads = false;
        self.online_search.detail = Some(OnlineDetailView::ComicSeries {
            series: series.clone(),
            loading: true,
            details: None,
            error: None,
            expanded_volume: None,
        });
        self.online_search.rebuild_detail_rows();
        self.online_search.detail_scroll.scroll_to_top();
        if !self.send(Request::LoadComicSeriesDetails { request_id, series })
            && let Some(OnlineDetailView::ComicSeries { loading, error, .. }) =
                self.online_search.detail.as_mut()
        {
            *loading = false;
            *error = Some("The conversion engine is unavailable.".into());
        }
        cx.notify();
    }

    pub(super) fn open_online_book_series(
        &mut self,
        series_name: String,
        author: String,
        language: String,
        seed_books: Vec<ZlibBook>,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() {
            return;
        }
        self.online_search.detail_gen = self.online_search.detail_gen.wrapping_add(1);
        let request_id = self.online_search.detail_gen;
        self.online_search.show_downloads = false;
        self.online_search.detail = Some(OnlineDetailView::BookSeries {
            series_name: series_name.clone(),
            author: author.clone(),
            language: language.clone(),
            loading: true,
            group: None,
            error: None,
        });
        self.online_search.rebuild_detail_rows();
        self.online_search.detail_scroll.scroll_to_top();
        if !self.send(Request::LoadBookSeriesDetails {
            request_id,
            series_name,
            author,
            language,
            seed_books,
        }) && let Some(OnlineDetailView::BookSeries { loading, error, .. }) =
            self.online_search.detail.as_mut()
        {
            *loading = false;
            *error = Some("The conversion engine is unavailable.".into());
        }
        cx.notify();
    }

    pub(super) fn enqueue_online_book(&mut self, book: ZlibBook, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        self.send(Request::DownloadBook { book });
        cx.notify();
    }

    pub(super) fn enqueue_online_book_series(
        &mut self,
        series_name: String,
        author: String,
        language: String,
        seed_books: Vec<ZlibBook>,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() {
            return;
        }
        self.send(Request::DownloadBookSeries {
            series_name,
            author,
            language,
            seed_books,
        });
        cx.notify();
    }

    pub(super) fn enqueue_online_comic_volume(
        &mut self,
        series: ComicSeriesResult,
        volume: ComicVolume,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() {
            return;
        }
        self.send(Request::DownloadComicVolume { series, volume });
        cx.notify();
    }

    pub(super) fn enqueue_online_comic_series(
        &mut self,
        series: ComicSeriesResult,
        volumes: Option<Vec<ComicVolume>>,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() {
            return;
        }
        self.send(Request::DownloadComicSeries { series, volumes });
        cx.notify();
    }

    pub(super) fn save_zlib_domain(&mut self, cx: &mut Context<Self>) {
        let raw = self.zlib_domain_input.read(cx).value().trim().to_owned();
        if !raw.is_empty() && crate::engine::zlibrary::normalize_domain(&raw).is_none() {
            self.zlib_auth_error = Some(
                "Invalid Z-Library URL. Enter a domain like https://z-lib.sk or leave blank for Auto."
                    .into(),
            );
            cx.notify();
            return;
        }
        let normalized = crate::engine::zlibrary::normalize_domain(&raw).unwrap_or_default();
        self.zlib_auth_error = None;
        self.settings.zlib_domain = normalized.clone();
        self.persist_settings();
        if self.engine_ready() {
            self.send(Request::ZlibConfigure {
                domain: normalized.clone(),
                max_parallel_downloads: self.settings.max_parallel_downloads,
            });
        }
        self.notice = Some(if normalized.is_empty() {
            "Z-Library mirror set to automatic selection.".into()
        } else {
            format!("Z-Library mirror set to {normalized}.")
        });
        cx.notify();
    }

    pub(super) fn select_zlib_domain(
        &mut self,
        domain: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.zlib_domain_input
            .update(cx, |input, cx| input.set_value(domain.clone(), window, cx));
        self.save_zlib_domain(cx);
    }

    pub(super) fn submit_zlib_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.zlib_auth_busy || !self.engine_ready() {
            return;
        }
        let email = self.zlib_email_input.read(cx).value().trim().to_owned();
        let password = self.zlib_password_input.read(cx).value().to_string();
        let domain = self.zlib_domain_input.read(cx).value().trim().to_owned();
        if email.is_empty() || password.is_empty() {
            self.zlib_auth_error = Some("Enter both your Z-Library email and password.".into());
            cx.notify();
            return;
        }
        self.zlib_auth_busy = true;
        self.zlib_auth_error = None;
        self.settings.zlib_email = email.clone();
        self.persist_settings();
        // Clear plaintext password from the input immediately after handing it off to the engine.
        self.zlib_password_input
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        if !self.send(Request::ZlibLogin {
            email,
            password,
            domain,
        }) {
            self.zlib_auth_busy = false;
        }
        cx.notify();
    }

    pub(super) fn submit_zlib_session_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.zlib_auth_busy || !self.engine_ready() {
            return;
        }
        let user_id = self.zlib_userid_input.read(cx).value().trim().to_owned();
        let user_key = self.zlib_userkey_input.read(cx).value().trim().to_owned();
        let domain = self.zlib_domain_input.read(cx).value().trim().to_owned();
        if user_id.is_empty() || user_key.is_empty() {
            self.zlib_auth_error =
                Some("Enter both remix_userid and remix_userkey from your browser cookies.".into());
            cx.notify();
            return;
        }
        self.zlib_auth_busy = true;
        self.zlib_auth_error = None;
        self.zlib_userkey_input
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        if !self.send(Request::ZlibLoginSessionKeys {
            user_id,
            user_key,
            domain,
        }) {
            self.zlib_auth_busy = false;
        }
        cx.notify();
    }

    pub(super) fn logout_zlib(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        self.zlib_auth_busy = false;
        self.zlib_auth_error = None;
        self.send(Request::ZlibLogout);
        cx.notify();
    }

    pub(super) fn refresh_zlib_profile(&mut self, cx: &mut Context<Self>) {
        if self.zlib_auth_busy || !self.engine_ready() {
            return;
        }
        self.zlib_auth_busy = true;
        self.zlib_auth_error = None;
        if !self.send(Request::ZlibRefreshProfile) {
            self.zlib_auth_busy = false;
        }
        cx.notify();
    }

    pub(super) fn probe_zlib_domains(&mut self, cx: &mut Context<Self>) {
        if self.zlib_probing_domains || !self.engine_ready() {
            return;
        }
        let custom_domain = self.zlib_domain_input.read(cx).value().trim().to_owned();
        self.zlib_probing_domains = true;
        if !self.send(Request::ZlibProbeDomains { custom_domain }) {
            self.zlib_probing_domains = false;
        }
        cx.notify();
    }

    pub(super) fn set_max_parallel_downloads(&mut self, n: usize, cx: &mut Context<Self>) {
        let clamped = n.clamp(MIN_PARALLEL_DOWNLOADS, MAX_PARALLEL_DOWNLOADS);
        if self.settings.max_parallel_downloads != clamped {
            self.settings.max_parallel_downloads = clamped;
            self.persist_settings();
            if self.engine_ready() {
                self.send(Request::ZlibConfigure {
                    domain: self.settings.zlib_domain.clone(),
                    max_parallel_downloads: clamped,
                });
            }
            cx.notify();
        }
    }
}
