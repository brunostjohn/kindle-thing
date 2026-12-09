//! Progressive unified book & comic search and series detail loading on [`OnlineManager`].

use super::{
    cache::{
        DETAIL_CACHE_MAX_ENTRIES, DETAIL_CACHE_TTL, SEARCH_CACHE_MAX_ENTRIES, SEARCH_CACHE_TTL,
        cache_get, cache_put,
    },
    events::OnlineEvent,
    manager::OnlineManager,
    types::UnifiedSearchResults,
};
use crate::{
    comics_online::{
        ALL_HIDDEN_COMIC_PROVIDERS, ComicSeriesResult, load_comic_series_details,
        search_comics_progressive,
    },
    zlibrary::{
        BookSeriesGroup, ZlibBook, ZlibError, extract_book_series_groups, find_healthy_domain,
        resolve_book_series, search_books,
    },
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

impl OnlineManager {
    /// Progressive streaming search across Z-Library books and all hidden comic/manga sources in
    /// parallel — results stream into the UI immediately as each source finishes, and recently
    /// searched queries resolve instantaneously from the bounded TTL cache.
    pub fn search_unified(self: &Arc<Self>, search_id: u64, query: String) {
        let this = Arc::clone(self);
        let handle = self.runtime.spawn(async move {
            let trimmed = query.trim().to_owned();
            if trimmed.is_empty() {
                this.events.emit(OnlineEvent::OnlineSearchReady {
                    results: UnifiedSearchResults {
                        search_id,
                        query: trimmed,
                        done: true,
                        completed_sources: 0,
                        total_sources: 0,
                        status_text: String::new(),
                        ..Default::default()
                    },
                });
                return;
            }

            let cache_key = trimmed.to_ascii_lowercase();
            if let Some(mut cached) = cache_get(&this.search_cache, &cache_key, SEARCH_CACHE_TTL) {
                cached.search_id = search_id;
                cached.done = true;
                cached.status_text.clear();
                this.events
                    .emit(OnlineEvent::OnlineSearchReady { results: cached });
                return;
            }

            let total_comic_sources = ALL_HIDDEN_COMIC_PROVIDERS.len();
            let total_sources = 1 + total_comic_sources;

            let shared = Arc::new(Mutex::new(UnifiedSearchResults {
                search_id,
                query: trimmed.clone(),
                books: Vec::new(),
                book_series: Vec::new(),
                comics: Vec::new(),
                zlib_notice: None,
                zlib_domain: None,
                done: false,
                completed_sources: 0,
                total_sources,
                status_text: format!("Searching books & comics… (0/{total_sources})"),
            }));

            let initial_snap = shared.lock().ok().map(|s| s.clone());
            if let Some(snap) = initial_snap {
                this.events
                    .emit(OnlineEvent::OnlineSearchReady { results: snap });
            }

            let zlib_done = Arc::new(AtomicBool::new(false));
            let comics_completed = Arc::new(AtomicUsize::new(0));

            let emit_progress = {
                let events = this.events.clone();
                let shared = Arc::clone(&shared);
                let zlib_done = Arc::clone(&zlib_done);
                let comics_completed = Arc::clone(&comics_completed);
                move || {
                    let z_done = zlib_done.load(Ordering::Relaxed);
                    let c_done = comics_completed.load(Ordering::Relaxed);
                    let completed = usize::from(z_done) + c_done;
                    let is_done = completed >= total_sources;
                    let snap = if let Ok(mut guard) = shared.lock() {
                        guard.completed_sources = completed.min(total_sources);
                        guard.done = is_done;
                        guard.status_text = if is_done {
                            String::new()
                        } else if !z_done && c_done < total_comic_sources {
                            format!(
                                "Searching books & comics… ({}/{total_sources})",
                                guard.completed_sources
                            )
                        } else if !z_done {
                            format!(
                                "Finishing book search… ({}/{total_sources})",
                                guard.completed_sources
                            )
                        } else {
                            format!(
                                "Checking remaining comic catalogs… ({}/{total_sources})",
                                guard.completed_sources
                            )
                        };
                        Some(guard.clone())
                    } else {
                        None
                    };
                    if let Some(results) = snap {
                        events.emit(OnlineEvent::OnlineSearchReady { results });
                    }
                }
            };

            let zlib_fut = {
                let this = Arc::clone(&this);
                let trimmed = trimmed.clone();
                let shared = Arc::clone(&shared);
                let zlib_done = Arc::clone(&zlib_done);
                let emit_progress = emit_progress.clone();
                async move {
                    let session = this.current_session();
                    let sess_opt = session.is_authenticated().then_some(&session);
                    let zlib_res = async {
                        let domain = this.resolve_active_domain().await?;
                        match search_books(
                            &this.client,
                            &domain,
                            sess_opt,
                            &trimmed,
                            1,
                            24,
                            &[],
                            &[],
                        )
                        .await
                        {
                            Ok(res) => Ok(res),
                            Err(ZlibError::BotProtection { .. } | ZlibError::Network(_)) => {
                                let personal = session.personal_domains.clone();
                                let fallback =
                                    find_healthy_domain(&this.client, None, &personal).await?;
                                if let Ok(mut cached) = this.cached_domain.write() {
                                    *cached = Some(fallback.clone());
                                }
                                search_books(
                                    &this.client,
                                    &fallback,
                                    sess_opt,
                                    &trimmed,
                                    1,
                                    24,
                                    &[],
                                    &[],
                                )
                                .await
                            }
                            Err(other) => Err(other),
                        }
                    }
                    .await;

                    if let Ok(mut guard) = shared.lock() {
                        match zlib_res {
                            Ok(res) => {
                                guard.book_series = extract_book_series_groups(&res.books);
                                guard.books = res.books;
                                guard.zlib_notice = None;
                                guard.zlib_domain = Some(res.domain_used);
                            }
                            Err(err) => {
                                guard.zlib_notice = Some(err.to_string());
                            }
                        }
                    }
                    zlib_done.store(true, Ordering::Relaxed);
                    emit_progress();
                }
            };

            let comics_fut = {
                let client = this.client.clone();
                let trimmed = trimmed.clone();
                let shared = Arc::clone(&shared);
                let comics_completed = Arc::clone(&comics_completed);
                let emit_progress = emit_progress.clone();
                async move {
                    search_comics_progressive(&client, &trimmed, |done_cnt, _tot, ranked| {
                        comics_completed.store(done_cnt, Ordering::Relaxed);
                        if let Ok(mut guard) = shared.lock() {
                            guard.comics = ranked;
                        }
                        emit_progress();
                    })
                    .await;
                }
            };

            tokio::join!(zlib_fut, comics_fut);

            zlib_done.store(true, Ordering::Relaxed);
            comics_completed.store(total_comic_sources, Ordering::Relaxed);
            emit_progress();

            if let Ok(final_snap) = shared.lock()
                && final_snap.zlib_notice.is_none()
                && (!final_snap.books.is_empty() || !final_snap.comics.is_empty())
            {
                cache_put(
                    &this.search_cache,
                    cache_key,
                    final_snap.clone(),
                    SEARCH_CACHE_MAX_ENTRIES,
                );
            }
        });
        if let Ok(mut slot) = self.active_search.lock()
            && let Some(prev) = slot.replace(handle)
        {
            prev.abort();
        }
    }

    pub fn load_comic_details(self: &Arc<Self>, request_id: u64, series: ComicSeriesResult) {
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            if let Some(cached) = cache_get(&this.comic_details_cache, &series.id, DETAIL_CACHE_TTL)
            {
                this.events.emit(OnlineEvent::ComicSeriesDetailsReady {
                    request_id,
                    details: cached,
                });
                return;
            }
            match load_comic_series_details(&this.client, &series).await {
                Ok(details) => {
                    cache_put(
                        &this.comic_details_cache,
                        series.id.clone(),
                        details.clone(),
                        DETAIL_CACHE_MAX_ENTRIES,
                    );
                    this.events.emit(OnlineEvent::ComicSeriesDetailsReady {
                        request_id,
                        details,
                    });
                }
                Err(err) => {
                    this.events.emit(OnlineEvent::ComicSeriesDetailsError {
                        request_id,
                        message: err.to_string(),
                    });
                }
            }
        });
    }

    pub fn load_book_series_details(
        self: &Arc<Self>,
        request_id: u64,
        series_name: String,
        author: String,
        language: String,
        seed_books: Vec<ZlibBook>,
    ) {
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            let cache_key = (
                series_name.to_ascii_lowercase(),
                author.to_ascii_lowercase(),
                language.to_ascii_lowercase(),
            );
            if let Some(cached) = cache_get(&this.book_series_cache, &cache_key, DETAIL_CACHE_TTL) {
                this.events.emit(OnlineEvent::BookSeriesDetailsReady {
                    request_id,
                    series: cached,
                });
                return;
            }
            let session = this.current_session();
            let sess_opt = session.is_authenticated().then_some(&session);
            let domain = match this.resolve_active_domain().await {
                Ok(d) => d,
                Err(err) => {
                    this.events.emit(OnlineEvent::BookSeriesDetailsError {
                        request_id,
                        message: err.to_string(),
                    });
                    return;
                }
            };
            match resolve_book_series(
                &this.client,
                &domain,
                sess_opt,
                &series_name,
                &author,
                &language,
                &seed_books,
            )
            .await
            {
                Ok(books) => {
                    let cover_url = books.iter().find_map(|b| b.cover_url.clone());
                    let group = BookSeriesGroup {
                        series_name,
                        author,
                        cover_url,
                        language,
                        sample_count: books.len(),
                        books,
                    };
                    if !group.books.is_empty() {
                        cache_put(
                            &this.book_series_cache,
                            cache_key,
                            group.clone(),
                            DETAIL_CACHE_MAX_ENTRIES,
                        );
                    }
                    this.events.emit(OnlineEvent::BookSeriesDetailsReady {
                        request_id,
                        series: group,
                    });
                }
                Err(err) => {
                    this.events.emit(OnlineEvent::BookSeriesDetailsError {
                        request_id,
                        message: err.to_string(),
                    });
                }
            }
        });
    }
}
