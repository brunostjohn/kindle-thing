use super::{
    KindleThing,
    components::{BookCoverThumb, EmptyState, MutedText, ProgressMeter, SegmentedGroup},
    window_vlist::{StickyScrollHandle, sticky_virtual_page},
};
use crate::engine::{
    comics_online::{ComicSeriesDetails, ComicSeriesResult},
    downloads::{
        DownloadItemKind, DownloadQueueSnapshot, DownloadTaskSnapshot, DownloadTaskStatus,
        UnifiedSearchResults, fetch_remote_thumb_bytes_with_fallbacks, format_eta_secs,
        format_speed_bps, index_downloads_by_key, read_thumb_disk_cache, shared_thumb_client,
        shared_thumb_runtime, write_thumb_disk_cache,
    },
    zlibrary::{BookSeriesGroup, ZlibBook},
};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, ThemeColor,
        button::{Button, ButtonVariants as _},
        input::{Input, InputState},
    },
    prelude::FluentBuilder,
    *,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    hash::{Hash as _, Hasher as _},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

const MAX_ONLINE_COVERS: usize = 96;
const MAX_COVER_IN_FLIGHT: usize = 32;
const MAX_COVER_PENDING: usize = 192;
const MAX_COVER_PREFETCH_PENDING: usize = 96;
const MAX_COVER_FAILED: usize = 512;
const IMAGE_OVERSCAN_ROWS: usize = 6;
const THUMB_MAX_W: u32 = 160;
const THUMB_MAX_H: u32 = 240;

const SEARCH_ROW_H: f32 = 88.0;
const SECTION_HEADER_H: f32 = 34.0;
const COMIC_VOL_ROW_H: f32 = 72.0;
const COMIC_CH_ROW_H: f32 = 26.0;
const DOWNLOAD_IDLE_ROW_H: f32 = 84.0;
const DOWNLOAD_ACTIVE_ROW_H: f32 = 108.0;

#[derive(Clone, Copy)]
enum BookRowSource {
    SearchResult(usize),
    SeriesDetail(usize),
}

struct UrlCoverEntry {
    image: Arc<RenderImage>,
    last_used: u64,
}

struct PendingCoverJob {
    key: String,
    primary_url: Option<String>,
    secondary_url: Option<String>,
    fallback_isbn: Option<String>,
}

struct ResolvedCoverRequest<'a> {
    key: String,
    primary: Option<&'a str>,
    secondary: Option<&'a str>,
    isbn: Option<&'a str>,
}

/// Bounded-LRU, single-flight, 32-way parallel remote cover thumbnail cache with persistent
/// on-disk downscaled JPEG caching, off-screen overscan prefetching, and single-consumer
/// batched GPUI UI notifications.
///
/// - Deduplicates identical cover URLs across cards/volumes so each unique image is fetched once.
/// - Checks a persistent bounded on-disk JPEG cache (`<root>/cache/online-thumbs/`) first via
///   SIMD `zune-jpeg` (<1ms, zero network) before hitting the network.
/// - Prioritizes currently visible rows (LIFO) ahead of off-screen overscan prefetch rows (FIFO,
///   closest rows first) so scrolling feels instantaneous without stalling visible covers.
/// - Dispatches HTTP fetches directly on Tokio (never blocking GPUI's executor) with a hard 6s
///   timeout and per-host circuit breaker, so a slow/blocked host can never wedge thumbnail slots.
/// - Coalesces burst cover arrivals in ONE persistent GPUI consumer task so 20 covers arriving
///   together trigger a single frame re-render instead of 20.
type RemoteCoverMsg = (u64, String, Option<Arc<RenderImage>>);

pub struct RemoteUrlThumbCache {
    cache_dir: Arc<PathBuf>,
    entries: HashMap<String, UrlCoverEntry>,
    clock: u64,
    clear_gen: u64,
    in_flight: HashSet<String>,
    pending: VecDeque<PendingCoverJob>,
    pending_set: HashSet<String>,
    prefetch_pending: VecDeque<PendingCoverJob>,
    prefetch_set: HashSet<String>,
    failed: HashSet<String>,
    done_tx: async_channel::Sender<RemoteCoverMsg>,
    done_rx: Option<async_channel::Receiver<RemoteCoverMsg>>,
}

impl RemoteUrlThumbCache {
    pub fn new(cache_dir: PathBuf) -> Self {
        let (done_tx, done_rx) = async_channel::unbounded();
        Self {
            cache_dir: Arc::new(cache_dir),
            entries: HashMap::new(),
            clock: 0,
            clear_gen: 0,
            in_flight: HashSet::new(),
            pending: VecDeque::new(),
            pending_set: HashSet::new(),
            prefetch_pending: VecDeque::new(),
            prefetch_set: HashSet::new(),
            failed: HashSet::new(),
            done_tx,
            done_rx: Some(done_rx),
        }
    }

    fn resolve_key_and_urls<'a>(
        primary_url: Option<&'a str>,
        secondary_url: Option<&'a str>,
        fallback_isbn: Option<&'a str>,
    ) -> Option<ResolvedCoverRequest<'a>> {
        let primary = primary_url.map(str::trim).filter(|s| !s.is_empty());
        let secondary = secondary_url
            .map(str::trim)
            .filter(|s| !s.is_empty() && primary != Some(*s));
        let isbn = fallback_isbn.map(str::trim).filter(|s| !s.is_empty());

        let key = if let Some(u) = primary {
            u.to_owned()
        } else if let Some(s) = secondary {
            s.to_owned()
        } else {
            let i = isbn?;
            format!("isbn:{i}")
        };
        Some(ResolvedCoverRequest {
            key,
            primary,
            secondary,
            isbn,
        })
    }

    pub fn get_or_request(
        &mut self,
        primary_url: Option<&str>,
        fallback_isbn: Option<&str>,
        cx: &mut Context<KindleThing>,
    ) -> Option<Arc<RenderImage>> {
        self.get_or_request_with_fallback(primary_url, None, fallback_isbn, cx)
    }

    pub fn get_or_request_with_fallback(
        &mut self,
        primary_url: Option<&str>,
        secondary_url: Option<&str>,
        fallback_isbn: Option<&str>,
        cx: &mut Context<KindleThing>,
    ) -> Option<Arc<RenderImage>> {
        let ResolvedCoverRequest {
            key,
            primary,
            secondary,
            isbn,
        } = Self::resolve_key_and_urls(primary_url, secondary_url, fallback_isbn)?;

        if let Some(entry) = self.entries.get_mut(&key) {
            self.clock = self.clock.wrapping_add(1);
            entry.last_used = self.clock;
            return Some(entry.image.clone());
        }
        if self.failed.contains(&key) || self.in_flight.contains(&key) {
            return None;
        }
        if self.prefetch_set.remove(&key) {
            self.prefetch_pending.retain(|j| j.key != key);
        }
        if !self.pending_set.contains(&key) {
            if self.pending.len() >= MAX_COVER_PENDING
                && let Some(stale) = self.pending.pop_front()
            {
                self.pending_set.remove(&stale.key);
            }
            self.pending_set.insert(key.clone());
            self.pending.push_back(PendingCoverJob {
                key,
                primary_url: primary.map(str::to_owned),
                secondary_url: secondary.map(str::to_owned),
                fallback_isbn: isbn.map(str::to_owned),
            });
        }
        self.pump(cx);
        None
    }

    /// Warm a remote cover thumbnail for an off-screen overscan row at lower priority than
    /// visible rows. Dispatched FIFO (closest rows first) once visible `pending` is empty.
    pub fn prefetch(
        &mut self,
        primary_url: Option<&str>,
        secondary_url: Option<&str>,
        fallback_isbn: Option<&str>,
        cx: &mut Context<KindleThing>,
    ) {
        let Some(ResolvedCoverRequest {
            key,
            primary,
            secondary,
            isbn,
        }) = Self::resolve_key_and_urls(primary_url, secondary_url, fallback_isbn)
        else {
            return;
        };
        if self.entries.contains_key(&key)
            || self.failed.contains(&key)
            || self.in_flight.contains(&key)
            || self.pending_set.contains(&key)
            || self.prefetch_set.contains(&key)
        {
            return;
        }
        if self.prefetch_pending.len() >= MAX_COVER_PREFETCH_PENDING
            && let Some(stale) = self.prefetch_pending.pop_back()
        {
            self.prefetch_set.remove(&stale.key);
        }
        self.prefetch_set.insert(key.clone());
        self.prefetch_pending.push_back(PendingCoverJob {
            key,
            primary_url: primary.map(str::to_owned),
            secondary_url: secondary.map(str::to_owned),
            fallback_isbn: isbn.map(str::to_owned),
        });
        self.pump(cx);
    }

    pub fn clear(&mut self, cx: &mut App) {
        self.clear_gen = self.clear_gen.wrapping_add(1);
        for (_, entry) in self.entries.drain() {
            cx.drop_image(entry.image, None);
        }
        self.pending.clear();
        self.pending_set.clear();
        self.prefetch_pending.clear();
        self.prefetch_set.clear();
        self.failed.clear();
        self.in_flight.clear();
    }

    fn ensure_consumer_loop(&mut self, cx: &mut Context<KindleThing>) {
        let Some(rx) = self.done_rx.take() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            while let Ok(first) = rx.recv().await {
                let mut batch = vec![first];
                while let Ok(item) = rx.try_recv() {
                    batch.push(item);
                }
                if batch.len() < 8 {
                    cx.background_executor()
                        .timer(Duration::from_millis(8))
                        .await;
                    while let Ok(item) = rx.try_recv() {
                        batch.push(item);
                    }
                }
                let ok = this.update(cx, |app, cx| {
                    let mut any_succeeded = false;
                    for (epoch, key, decoded) in batch {
                        if app
                            .online_search
                            .cover_cache
                            .finish_decode(epoch, key, decoded, cx)
                        {
                            any_succeeded = true;
                        }
                    }
                    app.online_search.cover_cache.pump(cx);
                    if app.online_search_view && any_succeeded {
                        cx.notify();
                    }
                });
                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn pump(&mut self, cx: &mut Context<KindleThing>) {
        if self.pending.is_empty() && self.prefetch_pending.is_empty() {
            return;
        }
        self.ensure_consumer_loop(cx);

        while self.in_flight.len() < MAX_COVER_IN_FLIGHT {
            // LIFO visible rows always win over FIFO off-screen overscan rows!
            let job = if let Some(job) = self.pending.pop_back() {
                self.pending_set.remove(&job.key);
                job
            } else if let Some(job) = self.prefetch_pending.pop_front() {
                self.prefetch_set.remove(&job.key);
                job
            } else {
                break;
            };
            if self.entries.contains_key(&job.key)
                || self.failed.contains(&job.key)
                || !self.in_flight.insert(job.key.clone())
            {
                continue;
            }
            let key = job.key;
            let primary_url = job.primary_url;
            let secondary_url = job.secondary_url;
            let fallback_isbn = job.fallback_isbn;
            let cache_dir = Arc::clone(&self.cache_dir);
            let done_tx = self.done_tx.clone();
            let epoch = self.clear_gen;

            shared_thumb_runtime().spawn(async move {
                // Fast path: check persistent on-disk downscaled JPEG cache (<1ms, zero network).
                let disk_key = key.clone();
                let disk_dir = Arc::clone(&cache_dir);
                let disk_hit = tokio::task::spawn_blocking(move || {
                    let cached = read_thumb_disk_cache(&disk_dir, &disk_key)?;
                    super::components::decode_downscaled_render_image_bytes(
                        &cached,
                        THUMB_MAX_W,
                        THUMB_MAX_H,
                    )
                })
                .await
                .ok()
                .flatten();

                let decoded = if let Some(img) = disk_hit {
                    Some(img)
                } else {
                    let save_key = key.clone();
                    tokio::time::timeout(Duration::from_secs(6), async move {
                        let bytes = fetch_remote_thumb_bytes_with_fallbacks(
                            shared_thumb_client(),
                            primary_url.as_deref(),
                            secondary_url.as_deref(),
                            fallback_isbn.as_deref(),
                        )
                        .await?;
                        tokio::task::spawn_blocking(move || {
                            let (img, jpeg_opt) = super::components::decode_and_encode_thumb_jpeg(
                                &bytes,
                                THUMB_MAX_W,
                                THUMB_MAX_H,
                            )?;
                            if let Some(jpeg) = jpeg_opt {
                                write_thumb_disk_cache(&cache_dir, &save_key, &jpeg);
                            }
                            Some(img)
                        })
                        .await
                        .ok()
                        .flatten()
                    })
                    .await
                    .ok()
                    .flatten()
                };
                let _ = done_tx.send((epoch, key, decoded)).await;
            });
        }
    }

    fn finish_decode(
        &mut self,
        epoch: u64,
        key: String,
        decoded: Option<Arc<RenderImage>>,
        cx: &mut App,
    ) -> bool {
        if epoch != self.clear_gen {
            if let Some(img) = decoded {
                cx.drop_image(img, None);
            }
            return false;
        }
        self.in_flight.remove(&key);
        let Some(image) = decoded else {
            if self.failed.len() >= MAX_COVER_FAILED {
                self.failed.clear();
            }
            self.failed.insert(key);
            return false;
        };
        if let Some(prev) = self.entries.remove(&key) {
            cx.drop_image(prev.image, None);
        }
        while self.entries.len() >= MAX_ONLINE_COVERS {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone());
            let Some(evict_key) = oldest else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&evict_key) {
                cx.drop_image(evicted.image, None);
            }
        }
        self.clock = self.clock.wrapping_add(1);
        self.entries.insert(
            key,
            UrlCoverEntry {
                image,
                last_used: self.clock,
            },
        );
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnlineSearchTab {
    All,
    Books,
    Comics,
}

#[derive(Clone)]
pub enum OnlineSearchRow {
    /// Height class `1` (`SECTION_HEADER_H`).
    SectionHeader { title: String, top_pad: bool },
    /// Height class `0` (`SEARCH_ROW_H`).
    BookSeries {
        index: usize,
        is_first: bool,
        is_last: bool,
    },
    /// Height class `0` (`SEARCH_ROW_H`).
    Comic {
        index: usize,
        is_first: bool,
        is_last: bool,
    },
    /// Height class `0` (`SEARCH_ROW_H`).
    Book {
        index: usize,
        is_first: bool,
        is_last: bool,
    },
}

#[derive(Clone)]
pub enum ComicDetailRow {
    /// Height class `0` (`COMIC_VOL_ROW_H`).
    Volume {
        vol_idx: usize,
        is_first: bool,
        is_last_card: bool,
        expanded: bool,
    },
    /// Height class `1` (`COMIC_CH_ROW_H`).
    Chapter {
        vol_idx: usize,
        ch_idx: usize,
        is_last_in_vol: bool,
        is_last_card: bool,
    },
}

#[allow(clippy::large_enum_variant)]
pub enum OnlineDetailView {
    ComicSeries {
        series: ComicSeriesResult,
        loading: bool,
        details: Option<ComicSeriesDetails>,
        error: Option<String>,
        expanded_volume: Option<String>,
    },
    BookSeries {
        series_name: String,
        author: String,
        language: String,
        loading: bool,
        group: Option<BookSeriesGroup>,
        error: Option<String>,
    },
}

pub struct OnlineSearchState {
    pub search_input: Entity<InputState>,
    pub active_tab: OnlineSearchTab,
    pub show_downloads: bool,
    pub loading: bool,
    pub search_gen: u64,
    pub detail_gen: u64,
    pub results: Option<UnifiedSearchResults>,
    pub detail: Option<OnlineDetailView>,
    pub downloads: DownloadQueueSnapshot,
    pub downloads_by_key: Rc<HashMap<String, DownloadTaskSnapshot>>,
    pub results_scroll: StickyScrollHandle,
    pub detail_scroll: StickyScrollHandle,
    pub downloads_scroll: StickyScrollHandle,
    pub search_rows: Vec<OnlineSearchRow>,
    pub search_row_kinds: Rc<Vec<u8>>,
    pub comic_detail_rows: Vec<ComicDetailRow>,
    pub comic_detail_kinds: Rc<Vec<u8>>,
    pub book_series_kinds: Rc<Vec<u8>>,
    pub downloads_kinds: Rc<Vec<u8>>,
    pub cover_cache: RemoteUrlThumbCache,
}

impl OnlineSearchState {
    pub fn new(root: &Path, window: &mut Window, cx: &mut App) -> Self {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search books, series, manga, or comics…")
        });
        let thumb_cache_dir = root.join("cache").join("online-thumbs");
        Self {
            search_input,
            active_tab: OnlineSearchTab::All,
            show_downloads: false,
            loading: false,
            search_gen: 0,
            detail_gen: 0,
            results: None,
            detail: None,
            downloads: DownloadQueueSnapshot::default(),
            downloads_by_key: Rc::new(HashMap::new()),
            results_scroll: StickyScrollHandle::new(),
            detail_scroll: StickyScrollHandle::new(),
            downloads_scroll: StickyScrollHandle::new(),
            search_rows: Vec::new(),
            search_row_kinds: Rc::new(Vec::new()),
            comic_detail_rows: Vec::new(),
            comic_detail_kinds: Rc::new(Vec::new()),
            book_series_kinds: Rc::new(Vec::new()),
            downloads_kinds: Rc::new(Vec::new()),
            cover_cache: RemoteUrlThumbCache::new(thumb_cache_dir),
        }
    }

    pub fn active_download_count(&self) -> usize {
        self.downloads.active_count + self.downloads.queued_count
    }

    pub fn active_scroll_handle(&self) -> &StickyScrollHandle {
        if self.show_downloads {
            &self.downloads_scroll
        } else if self.detail.is_some() {
            &self.detail_scroll
        } else {
            &self.results_scroll
        }
    }

    pub fn rebuild_search_rows(&mut self) {
        let mut rows = Vec::new();
        let mut kinds = Vec::new();

        if let Some(ref res) = self.results {
            let show_comics = matches!(
                self.active_tab,
                OnlineSearchTab::All | OnlineSearchTab::Comics
            );
            let show_books = matches!(
                self.active_tab,
                OnlineSearchTab::All | OnlineSearchTab::Books
            );

            if show_comics && !res.comics.is_empty() {
                let count = res.comics.len();
                rows.push(OnlineSearchRow::SectionHeader {
                    title: format!("Comics & Manga ({count})"),
                    top_pad: !rows.is_empty(),
                });
                kinds.push(1);
                for idx in 0..count {
                    rows.push(OnlineSearchRow::Comic {
                        index: idx,
                        is_first: idx == 0,
                        is_last: idx + 1 == count,
                    });
                    kinds.push(0);
                }
            }

            if show_books && !res.book_series.is_empty() {
                let count = res.book_series.len().min(6);
                rows.push(OnlineSearchRow::SectionHeader {
                    title: "Book Series".to_owned(),
                    top_pad: !rows.is_empty(),
                });
                kinds.push(1);
                for idx in 0..count {
                    rows.push(OnlineSearchRow::BookSeries {
                        index: idx,
                        is_first: idx == 0,
                        is_last: idx + 1 == count,
                    });
                    kinds.push(0);
                }
            }

            if show_books && !res.books.is_empty() {
                let count = res.books.len();
                rows.push(OnlineSearchRow::SectionHeader {
                    title: format!("Books ({count})"),
                    top_pad: !rows.is_empty(),
                });
                kinds.push(1);
                for idx in 0..count {
                    rows.push(OnlineSearchRow::Book {
                        index: idx,
                        is_first: idx == 0,
                        is_last: idx + 1 == count,
                    });
                    kinds.push(0);
                }
            }
        }

        self.search_rows = rows;
        if *self.search_row_kinds != kinds {
            self.search_row_kinds = Rc::new(kinds);
        }
    }

    pub fn rebuild_detail_rows(&mut self) {
        self.comic_detail_rows.clear();
        let mut comic_kinds = Vec::new();
        let mut book_kinds = Vec::new();

        match self.detail.as_ref() {
            Some(OnlineDetailView::ComicSeries {
                details: Some(details),
                expanded_volume,
                ..
            }) => {
                let vol_count = details.volumes.len();
                for (vol_idx, vol) in details.volumes.iter().enumerate() {
                    let expanded = expanded_volume.as_deref() == Some(vol.volume_number.as_str())
                        && !vol.chapters.is_empty();
                    let is_last_vol = vol_idx + 1 == vol_count;
                    self.comic_detail_rows.push(ComicDetailRow::Volume {
                        vol_idx,
                        is_first: vol_idx == 0,
                        is_last_card: is_last_vol && !expanded,
                        expanded,
                    });
                    comic_kinds.push(0);
                    if expanded {
                        let ch_count = vol.chapters.len();
                        for ch_idx in 0..ch_count {
                            let is_last_in_vol = ch_idx + 1 == ch_count;
                            self.comic_detail_rows.push(ComicDetailRow::Chapter {
                                vol_idx,
                                ch_idx,
                                is_last_in_vol,
                                is_last_card: is_last_vol && is_last_in_vol,
                            });
                            comic_kinds.push(1);
                        }
                    }
                }
            }
            Some(OnlineDetailView::BookSeries {
                group: Some(group), ..
            }) => {
                book_kinds.resize(group.books.len(), 0);
            }
            _ => {}
        }

        if *self.comic_detail_kinds != comic_kinds {
            self.comic_detail_kinds = Rc::new(comic_kinds);
        }
        if *self.book_series_kinds != book_kinds {
            self.book_series_kinds = Rc::new(book_kinds);
        }
    }

    pub fn rebuild_downloads_kinds(&mut self) {
        self.downloads_by_key = Rc::new(index_downloads_by_key(&self.downloads));
        let kinds: Vec<u8> = self
            .downloads
            .tasks
            .iter()
            .map(|t| u8::from(t.status == DownloadTaskStatus::Downloading))
            .collect();
        // Preserve pointer identity when row heights haven't changed so StickyVirtualPage's
        // `Rc::ptr_eq` fast path skips layout recomputation on every progress tick!
        if *self.downloads_kinds != kinds {
            self.downloads_kinds = Rc::new(kinds);
        }
    }

    /// Free decoded RGBA cover textures when leaving Online Search; thumbnails reload in <1ms
    /// from the persistent on-disk JPEG cache if the user returns.
    pub fn release_idle_memory(&mut self, cx: &mut App) {
        self.cover_cache.clear(cx);
    }
}

impl KindleThing {
    pub(super) fn online_search_screen(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.online_search.show_downloads {
            return self.render_downloads_screen(cx);
        }

        let colors = cx.theme().colors;
        let books_count = self
            .online_search
            .results
            .as_ref()
            .map_or(0, |r| r.books.len());
        let comics_count = self
            .online_search
            .results
            .as_ref()
            .map_or(0, |r| r.comics.len());
        let all_count = books_count + comics_count;
        let engine_ready = self.engine_ready();
        let active_tab = self.online_search.active_tab;
        let in_detail = self.online_search.detail.is_some();

        let auth_pill = self.render_online_auth_pill(cx);

        let tab_btn = |id: &'static str, label: String, tab: OnlineSearchTab, active: bool| {
            div()
                .id(id)
                .h(px(26.))
                .px_3()
                .rounded(px(5.))
                .flex()
                .items_center()
                .gap_1p5()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .when(active, |el| {
                    el.bg(colors.background).text_color(colors.foreground)
                })
                .when(!active, |el| {
                    el.text_color(colors.muted_foreground)
                        .hover(move |s| s.text_color(colors.foreground))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.online_search.active_tab = tab;
                    this.online_search.detail = None;
                    this.online_search.rebuild_search_rows();
                    this.online_search.results_scroll.scroll_to_top();
                    cx.notify();
                }))
                .child(label)
        };

        let header = div()
            .w_full()
            .flex_shrink_0()
            .px_6()
            .pt_5()
            .pb_3()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.background)
            .child(
                div()
                    .w_full()
                    .max_w(px(860.))
                    .mx_auto()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Search Books & Comics"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .flex_shrink_0()
                                    .child(auth_pill)
                                    .child(
                                        Button::new("online-close")
                                            .ghost()
                                            .small()
                                            .icon(I::X)
                                            .tooltip("Back to queue")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.leave_online_search(cx);
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.online_search.search_input)
                                        .prefix(
                                            Icon::new(I::Search)
                                                .size_4()
                                                .text_color(colors.muted_foreground),
                                        )
                                        .cleanable(true),
                                ),
                            )
                            .child(
                                Button::new("online-search-submit")
                                    .primary()
                                    .label(if self.online_search.loading {
                                        "Searching…"
                                    } else {
                                        "Search"
                                    })
                                    .disabled(!engine_ready)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.submit_online_search(cx);
                                    })),
                            ),
                    )
                    .child(div().flex().items_center().child(SegmentedGroup::new([
                        tab_btn(
                            "online-tab-all",
                            if all_count > 0 {
                                format!("All ({all_count})")
                            } else {
                                "All".to_owned()
                            },
                            OnlineSearchTab::All,
                            active_tab == OnlineSearchTab::All && !in_detail,
                        ),
                        tab_btn(
                            "online-tab-books",
                            if books_count > 0 {
                                format!("Books ({books_count})")
                            } else {
                                "Books".to_owned()
                            },
                            OnlineSearchTab::Books,
                            active_tab == OnlineSearchTab::Books && !in_detail,
                        ),
                        tab_btn(
                            "online-tab-comics",
                            if comics_count > 0 {
                                format!("Comics ({comics_count})")
                            } else {
                                "Comics".to_owned()
                            },
                            OnlineSearchTab::Comics,
                            active_tab == OnlineSearchTab::Comics && !in_detail,
                        ),
                    ]))),
            );

        let body: AnyElement = match self.online_search.detail.as_ref() {
            Some(OnlineDetailView::ComicSeries { .. }) => self.render_comic_detail_page(cx),
            Some(OnlineDetailView::BookSeries { .. }) => self.render_book_series_detail_page(cx),
            None => self.render_search_results_page(cx),
        };

        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(header)
            .child(div().flex_1().min_h_0().overflow_hidden().child(body))
            .into_any_element()
    }

    fn render_online_auth_pill(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        if self.zlib_session.is_authenticated() {
            let label = self
                .zlib_session
                .quota_summary()
                .unwrap_or_else(|| format!("Signed in ({})", self.zlib_session.email));
            div()
                .id("online-zlib-status")
                .h(px(28.))
                .px_2p5()
                .rounded_md()
                .border_1()
                .border_color(colors.border)
                .bg(colors.secondary)
                .cursor_pointer()
                .hover(move |s| s.bg(colors.secondary_hover))
                .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx)))
                .flex()
                .items_center()
                .gap_1p5()
                .child(div().size_2().rounded_full().bg(colors.success))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.foreground)
                        .truncate()
                        .child(label),
                )
                .into_any_element()
        } else {
            Button::new("online-zlib-signin")
                .outline()
                .small()
                .icon(I::User)
                .label("Sign in to Z-Library")
                .tooltip(
                    "Sign in under Settings for Z-Library downloads (search works unauthenticated)",
                )
                .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx)))
                .into_any_element()
        }
    }

    fn search_results_before_block(&self, block_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let loading = self.online_search.loading;
        let active_tab = self.online_search.active_tab;
        let row_count = self.online_search.search_rows.len();

        let (progress_frac, status_text, zlib_notice) =
            if let Some(ref res) = self.online_search.results {
                let frac = if res.total_sources > 0 {
                    (res.completed_sources as f32 / res.total_sources as f32).clamp(0.06, 1.0)
                } else {
                    0.15
                };
                let status = if !res.status_text.is_empty() {
                    res.status_text.clone()
                } else {
                    "Searching books & comics…".to_owned()
                };
                (frac, status, res.zlib_notice.as_deref())
            } else {
                (0.1, "Searching books & comics…".to_owned(), None)
            };

        let show_zlib_notice = matches!(active_tab, OnlineSearchTab::All | OnlineSearchTab::Books)
            && zlib_notice.is_some();

        let is_progress_block = loading && block_ix == 0;
        if is_progress_block {
            return div()
                .w_full()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.secondary)
                .px_4()
                .py_3()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(colors.foreground)
                                .child(status_text),
                        )
                        .when(row_count > 0, |row| {
                            row.child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child("Updating live as more results arrive"),
                            )
                        }),
                )
                .child(ProgressMeter::new(progress_frac, px(4.)))
                .into_any_element();
        }

        if show_zlib_notice && let Some(notice) = zlib_notice {
            return div()
                .w_full()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.secondary)
                .px_4()
                .py_3()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .child(Icon::new(I::Info).size_4().text_color(colors.warning))
                        .child(
                            div()
                                .text_xs()
                                .text_color(colors.foreground)
                                .child(notice.to_owned()),
                        ),
                )
                .child(
                    Button::new("online-zlib-notice-settings")
                        .outline()
                        .small()
                        .label("Settings")
                        .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx))),
                )
                .into_any_element();
        }

        div().into_any_element()
    }

    fn render_search_results_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let loading = self.online_search.loading;
        let active_tab = self.online_search.active_tab;
        let has_results_obj = self.online_search.results.is_some();
        let row_count = self.online_search.search_rows.len();
        let query_str = self
            .online_search
            .results
            .as_ref()
            .map(|r| r.query.as_str())
            .unwrap_or("")
            .to_owned();
        let show_zlib_notice = matches!(active_tab, OnlineSearchTab::All | OnlineSearchTab::Books)
            && self
                .online_search
                .results
                .as_ref()
                .and_then(|r| r.zlib_notice.as_deref())
                .is_some();

        let before_count = usize::from(loading) + usize::from(show_zlib_notice);
        let before_layout_key = {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            loading.hash(&mut hasher);
            show_zlib_notice.hash(&mut hasher);
            if show_zlib_notice
                && let Some(notice) = self
                    .online_search
                    .results
                    .as_ref()
                    .and_then(|r| r.zlib_notice.as_deref())
            {
                notice.hash(&mut hasher);
            }
            hasher.finish()
        };

        let item_kinds = self.online_search.search_row_kinds.clone();
        let dl_map = self.online_search.downloads_by_key.clone();

        let mut page = sticky_virtual_page(
            cx.entity().clone(),
            "online-search-results-vlist",
            &self.online_search.results_scroll,
            item_kinds,
            move |this, range, _window, cx| {
                let colors = cx.theme().colors;
                let mut rendered = Vec::with_capacity(range.len());
                for row_ix in range.clone() {
                    let Some(row) = this.online_search.search_rows.get(row_ix).cloned() else {
                        continue;
                    };
                    match row {
                        OnlineSearchRow::SectionHeader { title, top_pad } => {
                            rendered.push(
                                div()
                                    .w_full()
                                    .h(px(SECTION_HEADER_H))
                                    .px_1()
                                    .when(top_pad, |el| el.pt_3())
                                    .pb_1()
                                    .flex()
                                    .items_end()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(colors.muted_foreground)
                                            .child(title),
                                    )
                                    .into_any_element(),
                            );
                        }
                        OnlineSearchRow::Comic {
                            index,
                            is_first,
                            is_last,
                        } => {
                            let cover_url = this
                                .online_search
                                .results
                                .as_ref()
                                .and_then(|r| r.comics.get(index))
                                .and_then(|c| c.cover_url.clone());
                            let cover_img = this.online_search.cover_cache.get_or_request(
                                cover_url.as_deref(),
                                None,
                                cx,
                            );
                            let Some(comic) = this
                                .online_search
                                .results
                                .as_ref()
                                .and_then(|r| r.comics.get(index))
                            else {
                                continue;
                            };
                            rendered.push(this.render_comic_result_row(
                                comic, index, is_first, is_last, cover_img, cx,
                            ));
                        }
                        OnlineSearchRow::BookSeries {
                            index,
                            is_first,
                            is_last,
                        } => {
                            let (cover_url, fallback_isbn) = this
                                .online_search
                                .results
                                .as_ref()
                                .and_then(|r| r.book_series.get(index))
                                .map(|g| {
                                    let isbn = g
                                        .books
                                        .iter()
                                        .find(|b| !b.isbn.trim().is_empty())
                                        .map(|b| b.isbn.clone());
                                    (g.cover_url.clone(), isbn)
                                })
                                .unwrap_or((None, None));
                            let cover_img = this.online_search.cover_cache.get_or_request(
                                cover_url.as_deref(),
                                fallback_isbn.as_deref(),
                                cx,
                            );
                            let Some(group) = this
                                .online_search
                                .results
                                .as_ref()
                                .and_then(|r| r.book_series.get(index))
                            else {
                                continue;
                            };
                            rendered.push(this.render_book_series_row(
                                group, index, is_first, is_last, cover_img, cx,
                            ));
                        }
                        OnlineSearchRow::Book {
                            index,
                            is_first,
                            is_last,
                        } => {
                            let (cover_url, fallback_isbn) = this
                                .online_search
                                .results
                                .as_ref()
                                .and_then(|r| r.books.get(index))
                                .map(|b| {
                                    let isbn = (!b.isbn.trim().is_empty())
                                        .then(|| b.isbn.trim().to_owned());
                                    (b.cover_url.clone(), isbn)
                                })
                                .unwrap_or((None, None));
                            let cover_img = this.online_search.cover_cache.get_or_request(
                                cover_url.as_deref(),
                                fallback_isbn.as_deref(),
                                cx,
                            );
                            let Some(book) = this
                                .online_search
                                .results
                                .as_ref()
                                .and_then(|r| r.books.get(index))
                            else {
                                continue;
                            };
                            rendered.push(this.render_book_result_row(
                                book,
                                BookRowSource::SearchResult(index),
                                is_first,
                                is_last,
                                &dl_map,
                                cover_img,
                                cx,
                            ));
                        }
                    }
                }
                let total_rows = this.online_search.search_rows.len();
                let below = range.end
                    ..range
                        .end
                        .saturating_add(IMAGE_OVERSCAN_ROWS)
                        .min(total_rows);
                let above = range.start.saturating_sub(IMAGE_OVERSCAN_ROWS)..range.start;
                for row_ix in below.chain(above.rev()) {
                    let Some(row) = this.online_search.search_rows.get(row_ix).cloned() else {
                        continue;
                    };
                    match row {
                        OnlineSearchRow::SectionHeader { .. } => {}
                        OnlineSearchRow::Comic { index, .. } => {
                            let url = this
                                .online_search
                                .results
                                .as_ref()
                                .and_then(|r| r.comics.get(index))
                                .and_then(|c| c.cover_url.clone());
                            this.online_search
                                .cover_cache
                                .prefetch(url.as_deref(), None, None, cx);
                        }
                        OnlineSearchRow::BookSeries { index, .. } => {
                            let (url, isbn) = this
                                .online_search
                                .results
                                .as_ref()
                                .and_then(|r| r.book_series.get(index))
                                .map(|g| {
                                    let isbn = g
                                        .books
                                        .iter()
                                        .find(|b| !b.isbn.trim().is_empty())
                                        .map(|b| b.isbn.clone());
                                    (g.cover_url.clone(), isbn)
                                })
                                .unwrap_or((None, None));
                            this.online_search.cover_cache.prefetch(
                                url.as_deref(),
                                None,
                                isbn.as_deref(),
                                cx,
                            );
                        }
                        OnlineSearchRow::Book { index, .. } => {
                            let (url, isbn) = this
                                .online_search
                                .results
                                .as_ref()
                                .and_then(|r| r.books.get(index))
                                .map(|b| {
                                    let isbn = (!b.isbn.trim().is_empty())
                                        .then(|| b.isbn.trim().to_owned());
                                    (b.cover_url.clone(), isbn)
                                })
                                .unwrap_or((None, None));
                            this.online_search.cover_cache.prefetch(
                                url.as_deref(),
                                None,
                                isbn.as_deref(),
                                cx,
                            );
                        }
                    }
                }
                rendered
            },
        )
        .max_width(px(860.))
        .pad_x(px(24.))
        .pad_top(px(16.))
        .pad_bottom(px(32.));

        if before_count > 0 {
            page = page.before_blocks(
                cx.entity().clone(),
                before_layout_key,
                before_count,
                px(10.),
                px(12.),
                |this, block_ix, _window, cx| this.search_results_before_block(block_ix, cx),
            );
        }

        if row_count == 0 && !loading {
            let empty_msg = if has_results_obj && !query_str.is_empty() {
                format!("No matches found for \"{query_str}\"")
            } else {
                "Search for any book, novel series, manga, or comic above".to_owned()
            };
            page = page.after(
                div()
                    .w_full()
                    .py_12()
                    .child(EmptyState::new(I::Search, empty_msg)),
            );
        }

        page.into_any_element()
    }

    fn render_comic_result_row(
        &self,
        comic: &ComicSeriesResult,
        idx: usize,
        is_first: bool,
        is_last: bool,
        cover_img: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;

        let mut meta_parts: Vec<&str> = Vec::with_capacity(4);
        if !comic.author.is_empty() && !comic.author.eq_ignore_ascii_case(&comic.title) {
            meta_parts.push(comic.author.as_str());
        }
        if !comic.year.is_empty() {
            meta_parts.push(comic.year.as_str());
        }
        if !comic.status.is_empty() {
            meta_parts.push(comic.status.as_str());
        }
        let tags_joined = if !comic.tags.is_empty() {
            Some(
                comic
                    .tags
                    .iter()
                    .take(3)
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", "),
            )
        } else {
            None
        };
        if let Some(ref tags) = tags_joined {
            meta_parts.push(tags.as_str());
        }

        let type_label = if comic.media_type.is_empty() {
            "Comic"
        } else {
            comic.media_type.as_str()
        };

        div()
            .id(SharedString::from(format!("online-comic-row-{idx}")))
            .w_full()
            .h(px(SEARCH_ROW_H))
            .overflow_hidden()
            .px_4()
            .border_x_1()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.background)
            .when(is_first, |el| el.border_t_1().rounded_t_lg())
            .when(is_last, |el| el.rounded_b_lg())
            .cursor_pointer()
            .hover(move |s| s.bg(colors.secondary))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(series) = this
                    .online_search
                    .results
                    .as_ref()
                    .and_then(|r| r.comics.get(idx))
                    .cloned()
                {
                    this.open_online_comic_series(series, cx);
                }
            }))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .flex_1()
                    .min_w_0()
                    .child(BookCoverThumb::new(cover_img, px(44.), px(64.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .truncate()
                                            .child(comic.title.clone()),
                                    )
                                    .child(mini_badge(type_label, colors)),
                            )
                            .when(!meta_parts.is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .truncate()
                                        .child(meta_parts.join(" · ")),
                                )
                            })
                            .when(!comic.description.is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground.opacity(0.85))
                                        .truncate()
                                        .child(truncate_chars(&comic.description, 120)),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("comic-card-actions-{idx}")))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .flex_shrink_0()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        Button::new(SharedString::from(format!("comic-volumes-btn-{idx}")))
                            .outline()
                            .small()
                            .label("Volumes")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(series) = this
                                    .online_search
                                    .results
                                    .as_ref()
                                    .and_then(|r| r.comics.get(idx))
                                    .cloned()
                                {
                                    this.open_online_comic_series(series, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("comic-dl-all-btn-{idx}")))
                            .primary()
                            .small()
                            .icon(I::Download)
                            .label("Series")
                            .tooltip("Download all volumes of this series")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(series) = this
                                    .online_search
                                    .results
                                    .as_ref()
                                    .and_then(|r| r.comics.get(idx))
                                    .cloned()
                                {
                                    this.enqueue_online_comic_series(series, None, cx);
                                }
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_book_series_row(
        &self,
        group: &BookSeriesGroup,
        idx: usize,
        is_first: bool,
        is_last: bool,
        cover_img: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;

        let book_word = if group.books.len() == 1 {
            "book"
        } else {
            "books"
        };
        let subtitle =
            if group.author.is_empty() || group.author.eq_ignore_ascii_case(&group.series_name) {
                format!("{}+ {book_word}", group.books.len())
            } else {
                format!("{} · {}+ {book_word}", group.author, group.books.len())
            };

        div()
            .id(SharedString::from(format!("book-series-card-{idx}")))
            .w_full()
            .h(px(SEARCH_ROW_H))
            .overflow_hidden()
            .px_4()
            .border_x_1()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.secondary)
            .when(is_first, |el| el.border_t_1().rounded_t_lg())
            .when(is_last, |el| el.rounded_b_lg())
            .cursor_pointer()
            .hover(move |s| s.bg(colors.accent.opacity(0.45)))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(g) = this
                    .online_search
                    .results
                    .as_ref()
                    .and_then(|r| r.book_series.get(idx))
                    .cloned()
                {
                    this.open_online_book_series(g.series_name, g.author, g.language, g.books, cx);
                }
            }))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .flex_1()
                    .min_w_0()
                    .child(BookCoverThumb::new(cover_img, px(44.), px(64.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .truncate()
                                            .child(group.series_name.clone()),
                                    )
                                    .child(mini_badge("Book Series", colors)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .truncate()
                                    .child(subtitle),
                            ),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("book-series-actions-{idx}")))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .flex_shrink_0()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        Button::new(SharedString::from(format!("book-series-dl-{idx}")))
                            .primary()
                            .small()
                            .icon(I::Download)
                            .label("Download series")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(g) = this
                                    .online_search
                                    .results
                                    .as_ref()
                                    .and_then(|r| r.book_series.get(idx))
                                    .cloned()
                                {
                                    this.enqueue_online_book_series(
                                        g.series_name,
                                        g.author,
                                        g.language,
                                        g.books,
                                        cx,
                                    );
                                }
                            })),
                    ),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_book_result_row(
        &self,
        book: &ZlibBook,
        row_source: BookRowSource,
        is_first: bool,
        is_last: bool,
        dl_map: &HashMap<String, DownloadTaskSnapshot>,
        cover_img: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let idx = match row_source {
            BookRowSource::SearchResult(i) | BookRowSource::SeriesDetail(i) => i,
        };
        let dl_key = format!("book:{}", book.dedupe_key());
        let dl_state = dl_map.get(&dl_key);
        let kindle_match = self.match_online_book_on_kindle(book).cloned();
        let in_queue = self.is_online_book_in_queue(book);

        let mut meta_parts: Vec<&str> = Vec::with_capacity(5);
        if !book.author.is_empty() && !book.author.trim().eq_ignore_ascii_case(book.title.trim()) {
            meta_parts.push(book.author.as_str());
        }
        if !book.year.is_empty() {
            meta_parts.push(book.year.as_str());
        }
        if !book.filesize_label.is_empty() {
            meta_parts.push(book.filesize_label.as_str());
        }
        if !book.language.is_empty() {
            meta_parts.push(book.language.as_str());
        }
        if !book.publisher.is_empty() {
            meta_parts.push(book.publisher.as_str());
        }

        let series_pill_label = if !book.series.is_empty() {
            if !book.volume.is_empty() {
                Some(format!("{} #{}", book.series, book.volume))
            } else {
                Some(book.series.clone())
            }
        } else {
            None
        };

        let (btn_label, btn_disabled) = match dl_state.map(|t| t.status) {
            Some(DownloadTaskStatus::Queued) => ("Queued".to_owned(), true),
            Some(DownloadTaskStatus::Downloading) => {
                let pct = (dl_state.unwrap().progress * 100.0).round() as u32;
                (
                    if pct > 0 {
                        format!("{pct}%")
                    } else {
                        "Downloading…".to_owned()
                    },
                    true,
                )
            }
            Some(DownloadTaskStatus::Completed) => ("Added".to_owned(), true),
            _ => ("Download".to_owned(), false),
        };

        let lookup_book = |this: &KindleThing, src: BookRowSource| -> Option<ZlibBook> {
            match src {
                BookRowSource::SearchResult(i) => this
                    .online_search
                    .results
                    .as_ref()
                    .and_then(|r| r.books.get(i))
                    .cloned(),
                BookRowSource::SeriesDetail(i) => {
                    this.online_search.detail.as_ref().and_then(|d| {
                        if let OnlineDetailView::BookSeries { group: Some(g), .. } = d {
                            g.books.get(i).cloned()
                        } else {
                            None
                        }
                    })
                }
            }
        };

        div()
            .id(SharedString::from(format!("online-book-row-{idx}")))
            .w_full()
            .h(px(SEARCH_ROW_H))
            .overflow_hidden()
            .px_4()
            .border_x_1()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.background)
            .when(is_first, |el| el.border_t_1().rounded_t_lg())
            .when(is_last, |el| el.rounded_b_lg())
            .hover(move |s| s.bg(colors.secondary))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .flex_1()
                    .min_w_0()
                    .child(BookCoverThumb::new(cover_img, px(44.), px(64.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .truncate()
                                            .child(book.title.clone()),
                                    )
                                    .child(mini_badge(&book.display_extension(), colors))
                                    .when_some(kindle_match, |row, km| {
                                        let (label, fg, bg) = if km.is_upgradeable_to_kfx() {
                                            (
                                                format!("Upgrade {} → KFX", km.format),
                                                colors.primary,
                                                colors.primary.opacity(0.14),
                                            )
                                        } else if km.is_drm_protected {
                                            (
                                                "On Kindle (DRM)".to_owned(),
                                                colors.warning,
                                                colors.warning.opacity(0.14),
                                            )
                                        } else {
                                            (
                                                "On Kindle".to_owned(),
                                                colors.success,
                                                colors.success.opacity(0.14),
                                            )
                                        };
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .h(px(18.))
                                                .px_1p5()
                                                .rounded_sm()
                                                .bg(bg)
                                                .flex()
                                                .items_center()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(fg)
                                                .child(label),
                                        )
                                    })
                                    .when(in_queue, |row| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .h(px(18.))
                                                .px_1p5()
                                                .rounded_sm()
                                                .bg(colors.secondary)
                                                .border_1()
                                                .border_color(colors.border)
                                                .flex()
                                                .items_center()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(colors.muted_foreground)
                                                .child("In Queue"),
                                        )
                                    })
                                    .when_some(series_pill_label, |row, label| {
                                        row.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "book-series-pill-{idx}"
                                                )))
                                                .flex_shrink_0()
                                                .h(px(18.))
                                                .px_1p5()
                                                .rounded_sm()
                                                .border_1()
                                                .border_color(colors.ring.opacity(0.45))
                                                .bg(colors.secondary)
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(colors.secondary_hover))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if let Some(b) = lookup_book(this, row_source) {
                                                        this.open_online_book_series(
                                                            b.series.clone(),
                                                            b.author.clone(),
                                                            b.language.clone(),
                                                            vec![b],
                                                            cx,
                                                        );
                                                    }
                                                }))
                                                .flex()
                                                .items_center()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(colors.foreground)
                                                .child(truncate_chars(&label, 28)),
                                        )
                                    }),
                            )
                            .when(!meta_parts.is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .truncate()
                                        .child(meta_parts.join(" · ")),
                                )
                            })
                            .when(!book.description.is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground.opacity(0.85))
                                        .truncate()
                                        .child(truncate_chars(&book.description, 120)),
                                )
                            }),
                    ),
            )
            .child(
                div().flex().items_center().gap_1p5().flex_shrink_0().child(
                    Button::new(SharedString::from(format!("book-dl-btn-{idx}")))
                        .outline()
                        .small()
                        .icon(
                            if dl_state.is_some_and(|t| t.status == DownloadTaskStatus::Completed) {
                                I::Check
                            } else {
                                I::Download
                            },
                        )
                        .label(btn_label)
                        .disabled(btn_disabled)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(b) = lookup_book(this, row_source) {
                                this.enqueue_online_book(b, cx);
                            }
                        })),
                ),
            )
            .into_any_element()
    }

    fn comic_detail_before_block(&mut self, block_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        match block_ix {
            0 => div()
                .flex()
                .items_center()
                .child(
                    Button::new("comic-detail-back")
                        .ghost()
                        .small()
                        .icon(I::ChevronLeft)
                        .label("Back to search")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.online_search.detail = None;
                            this.online_search.results_scroll.scroll_to_top();
                            cx.notify();
                        })),
                )
                .into_any_element(),
            1 => {
                let cover_url = match self.online_search.detail.as_ref() {
                    Some(OnlineDetailView::ComicSeries {
                        series, details, ..
                    }) => details
                        .as_ref()
                        .map(|d| &d.series)
                        .unwrap_or(series)
                        .cover_url
                        .clone(),
                    _ => return div().into_any_element(),
                };
                let hero_cover =
                    self.online_search
                        .cover_cache
                        .get_or_request(cover_url.as_deref(), None, cx);

                let Some(OnlineDetailView::ComicSeries {
                    series,
                    loading,
                    details,
                    ..
                }) = self.online_search.detail.as_ref()
                else {
                    return div().into_any_element();
                };
                let active_series = details.as_ref().map(|d| &d.series).unwrap_or(series);
                let vol_count = details.as_ref().map_or(0, |d| d.volumes.len());
                let loading = *loading;

                let mut sub_parts: Vec<&str> = Vec::with_capacity(5);
                if !active_series.author.is_empty() {
                    sub_parts.push(active_series.author.as_str());
                }
                if !active_series.media_type.is_empty() {
                    sub_parts.push(active_series.media_type.as_str());
                }
                sub_parts.push(if active_series.direction == "rtl" {
                    "Right-to-left"
                } else {
                    "Left-to-right"
                });
                if !active_series.year.is_empty() {
                    sub_parts.push(active_series.year.as_str());
                }
                if !active_series.status.is_empty() {
                    sub_parts.push(active_series.status.as_str());
                }

                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_4()
                    .flex()
                    .gap_4()
                    .child(BookCoverThumb::new(hero_cover, px(92.), px(134.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_start()
                                    .justify_between()
                                    .gap_3()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_base()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(active_series.title.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(colors.muted_foreground)
                                                    .child(sub_parts.join(" · ")),
                                            ),
                                    )
                                    .child(
                                        Button::new("comic-detail-dl-all")
                                            .primary()
                                            .small()
                                            .icon(I::Download)
                                            .label(if vol_count == 0 {
                                                "Download series".to_owned()
                                            } else {
                                                format!(
                                                    "Download all {vol_count} {}",
                                                    if vol_count == 1 {
                                                        "volume"
                                                    } else {
                                                        "volumes"
                                                    }
                                                )
                                            })
                                            .disabled(loading || vol_count == 0)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(OnlineDetailView::ComicSeries {
                                                    series,
                                                    details,
                                                    ..
                                                }) = this.online_search.detail.as_ref()
                                                {
                                                    let s = details
                                                        .as_ref()
                                                        .map(|d| d.series.clone())
                                                        .unwrap_or_else(|| series.clone());
                                                    let vols =
                                                        details.as_ref().map(|d| d.volumes.clone());
                                                    this.enqueue_online_comic_series(s, vols, cx);
                                                }
                                            })),
                                    ),
                            )
                            .when(!active_series.tags.is_empty(), |col| {
                                col.child(
                                    div().flex().flex_wrap().gap_1().children(
                                        active_series
                                            .tags
                                            .iter()
                                            .take(6)
                                            .map(|t| mini_badge(t, colors)),
                                    ),
                                )
                            })
                            .when(!active_series.description.is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child(truncate_chars(&active_series.description, 320)),
                                )
                            }),
                    )
                    .into_any_element()
            }
            2 => div()
                .px_1()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.muted_foreground)
                .child("Volumes")
                .into_any_element(),
            _ => div().into_any_element(),
        }
    }

    fn render_comic_detail_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let (loading, vol_count, error, before_layout_key) =
            match self.online_search.detail.as_ref() {
                Some(OnlineDetailView::ComicSeries {
                    series,
                    loading,
                    details,
                    error,
                    ..
                }) => {
                    let active = details.as_ref().map(|d| &d.series).unwrap_or(series);
                    let vc = details.as_ref().map_or(0, |d| d.volumes.len());
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    active.id.hash(&mut hasher);
                    active.title.hash(&mut hasher);
                    active.description.len().hash(&mut hasher);
                    active.tags.len().hash(&mut hasher);
                    (*loading).hash(&mut hasher);
                    vc.hash(&mut hasher);
                    error.is_some().hash(&mut hasher);
                    (*loading, vc, error.clone(), hasher.finish())
                }
                _ => return div().into_any_element(),
            };

        let before_count = if !loading && error.is_none() && vol_count > 0 {
            3
        } else {
            2
        };

        let dl_map = self.online_search.downloads_by_key.clone();
        let item_kinds = self.online_search.comic_detail_kinds.clone();

        let mut page = sticky_virtual_page(
            cx.entity().clone(),
            "online-comic-detail-vlist",
            &self.online_search.detail_scroll,
            item_kinds,
            move |this, range, _window, cx| {
                let colors = cx.theme().colors;
                let mut rendered = Vec::with_capacity(range.len());
                for row_ix in range.clone() {
                    let Some(row) = this.online_search.comic_detail_rows.get(row_ix).cloned()
                    else {
                        continue;
                    };
                    match row {
                        ComicDetailRow::Volume {
                            vol_idx,
                            is_first,
                            is_last_card,
                            expanded,
                        } => {
                            let (vol_cover_url, series_cover_url) = this
                                .online_search
                                .detail
                                .as_ref()
                                .and_then(|d| {
                                    if let OnlineDetailView::ComicSeries {
                                        details: Some(det),
                                        ..
                                    } = d
                                    {
                                        Some((
                                            det.volumes
                                                .get(vol_idx)
                                                .and_then(|v| v.cover_url.clone()),
                                            det.series.cover_url.clone(),
                                        ))
                                    } else {
                                        None
                                    }
                                })
                                .unwrap_or((None, None));
                            let vol_cov =
                                this.online_search.cover_cache.get_or_request_with_fallback(
                                    vol_cover_url.as_deref(),
                                    series_cover_url.as_deref(),
                                    None,
                                    cx,
                                );
                            let Some((
                                series_id,
                                series_title,
                                vol_title,
                                vol_num,
                                vol_estimated,
                                vol_ch_label,
                            )) = this.online_search.detail.as_ref().and_then(|d| {
                                if let OnlineDetailView::ComicSeries {
                                    details: Some(det),
                                    ..
                                } = d
                                {
                                    det.volumes.get(vol_idx).map(|v| {
                                        (
                                            det.series.id.as_str(),
                                            det.series.title.clone(),
                                            v.title.clone(),
                                            v.volume_number.clone(),
                                            v.is_estimated,
                                            v.chapter_range_label.clone(),
                                        )
                                    })
                                } else {
                                    None
                                }
                            })
                            else {
                                continue;
                            };

                            let vol_on_kindle = this
                                .match_comic_volume_on_kindle(&series_title, &vol_title, &vol_num)
                                .is_some();
                            let vol_in_queue =
                                this.is_comic_volume_in_queue(&series_title, &vol_title, &vol_num);

                            let dl_key = format!("comic:{series_id}:vol:{vol_num}");
                            let dl_state = dl_map.get(&dl_key);
                            let (btn_label, btn_disabled) = match dl_state.map(|t| t.status) {
                                Some(DownloadTaskStatus::Queued) => ("Queued".to_owned(), true),
                                Some(DownloadTaskStatus::Downloading) => {
                                    let pct = (dl_state.unwrap().progress * 100.0).round() as u32;
                                    (format!("{pct}%"), true)
                                }
                                Some(DownloadTaskStatus::Completed) => ("Added".to_owned(), true),
                                _ => ("Download".to_owned(), false),
                            };

                            rendered.push(
                                div()
                                    .id(SharedString::from(format!("comic-vol-row-{vol_idx}")))
                                    .w_full()
                                    .h(px(COMIC_VOL_ROW_H))
                                    .overflow_hidden()
                                    .px_4()
                                    .border_x_1()
                                    .when(!expanded, |el| el.border_b_1())
                                    .border_color(colors.border)
                                    .bg(colors.background)
                                    .when(is_first, |el| el.border_t_1().rounded_t_lg())
                                    .when(is_last_card, |el| el.rounded_b_lg())
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "comic-vol-toggle-{vol_idx}"
                                            )))
                                            .flex()
                                            .items_center()
                                            .gap_3()
                                            .flex_1()
                                            .min_w_0()
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(OnlineDetailView::ComicSeries {
                                                    expanded_volume,
                                                    ..
                                                }) = this.online_search.detail.as_mut()
                                                {
                                                    if expanded_volume.as_deref()
                                                        == Some(vol_num.as_str())
                                                    {
                                                        *expanded_volume = None;
                                                    } else {
                                                        *expanded_volume = Some(vol_num.clone());
                                                    }
                                                    this.online_search.rebuild_detail_rows();
                                                    cx.notify();
                                                }
                                            }))
                                            .child(BookCoverThumb::new(vol_cov, px(36.), px(52.)))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .flex()
                                                    .flex_col()
                                                    .gap_0p5()
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .gap_1p5()
                                                            .min_w_0()
                                                            .child(
                                                                div()
                                                                    .text_sm()
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .truncate()
                                                                    .child(vol_title),
                                                            )
                                                            .when(vol_estimated, |row| {
                                                                row.child(mini_badge(
                                                                    "Auto-grouped",
                                                                    colors,
                                                                ))
                                                            })
                                                            .when(vol_on_kindle, |row| {
                                                                row.child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .h(px(18.))
                                                                        .px_1p5()
                                                                        .rounded_sm()
                                                                        .bg(colors.success.opacity(0.14))
                                                                        .flex()
                                                                        .items_center()
                                                                        .text_xs()
                                                                        .font_weight(FontWeight::MEDIUM)
                                                                        .text_color(colors.success)
                                                                        .child("On Kindle"),
                                                                )
                                                            })
                                                            .when(vol_in_queue && !vol_on_kindle, |row| {
                                                                row.child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .h(px(18.))
                                                                        .px_1p5()
                                                                        .rounded_sm()
                                                                        .bg(colors.secondary)
                                                                        .border_1()
                                                                        .border_color(colors.border)
                                                                        .flex()
                                                                        .items_center()
                                                                        .text_xs()
                                                                        .font_weight(FontWeight::MEDIUM)
                                                                        .text_color(colors.muted_foreground)
                                                                        .child("In Queue"),
                                                                )
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .gap_1()
                                                            .text_xs()
                                                            .text_color(colors.muted_foreground)
                                                            .child(
                                                                Icon::new(if expanded {
                                                                    I::ChevronDown
                                                                } else {
                                                                    I::ChevronRight
                                                                })
                                                                .size_3(),
                                                            )
                                                            .child(vol_ch_label),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "comic-vol-dl-{vol_idx}"
                                        )))
                                        .outline()
                                        .small()
                                        .icon(
                                            if dl_state.is_some_and(|t| {
                                                t.status == DownloadTaskStatus::Completed
                                            }) {
                                                I::Check
                                            } else {
                                                I::Download
                                            },
                                        )
                                        .label(btn_label)
                                        .disabled(btn_disabled)
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                if let Some(OnlineDetailView::ComicSeries {
                                                    details: Some(det),
                                                    ..
                                                }) = this.online_search.detail.as_ref()
                                                    && let Some(vol) =
                                                        det.volumes.get(vol_idx).cloned()
                                                {
                                                    let series = det.series.clone();
                                                    this.enqueue_online_comic_volume(
                                                        series, vol, cx,
                                                    );
                                                }
                                            }),
                                        ),
                                    )
                                    .into_any_element(),
                            );
                        }
                        ComicDetailRow::Chapter {
                            vol_idx,
                            ch_idx,
                            is_last_in_vol,
                            is_last_card,
                        } => {
                            let Some(ch_title) = this.online_search.detail.as_ref().and_then(|d| {
                                if let OnlineDetailView::ComicSeries {
                                    details: Some(det), ..
                                } = d
                                {
                                    det.volumes
                                        .get(vol_idx)
                                        .and_then(|v| v.chapters.get(ch_idx))
                                        .map(|c| c.display_title.clone())
                                } else {
                                    None
                                }
                            }) else {
                                continue;
                            };
                            rendered.push(
                                div()
                                    .w_full()
                                    .h(px(COMIC_CH_ROW_H))
                                    .overflow_hidden()
                                    .pl(px(64.))
                                    .pr_4()
                                    .border_x_1()
                                    .when(is_last_in_vol, |el| el.border_b_1())
                                    .when(is_last_card, |el| el.rounded_b_lg())
                                    .border_color(colors.border)
                                    .bg(colors.secondary.opacity(0.45))
                                    .flex()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .truncate()
                                            .child(ch_title),
                                    )
                                    .into_any_element(),
                            );
                        }
                    }
                }
                let total_rows = this.online_search.comic_detail_rows.len();
                let below = range.end
                    ..range
                        .end
                        .saturating_add(IMAGE_OVERSCAN_ROWS)
                        .min(total_rows);
                let above = range.start.saturating_sub(IMAGE_OVERSCAN_ROWS)..range.start;
                for row_ix in below.chain(above.rev()) {
                    let Some(ComicDetailRow::Volume { vol_idx, .. }) =
                        this.online_search.comic_detail_rows.get(row_ix).cloned()
                    else {
                        continue;
                    };
                    let (vol_cover_url, series_cover_url) = this
                        .online_search
                        .detail
                        .as_ref()
                        .and_then(|d| {
                            if let OnlineDetailView::ComicSeries {
                                details: Some(det), ..
                            } = d
                            {
                                Some((
                                    det.volumes.get(vol_idx).and_then(|v| v.cover_url.clone()),
                                    det.series.cover_url.clone(),
                                ))
                            } else {
                                None
                            }
                        })
                        .unwrap_or((None, None));
                    this.online_search.cover_cache.prefetch(
                        vol_cover_url.as_deref(),
                        series_cover_url.as_deref(),
                        None,
                        cx,
                    );
                }
                rendered
            },
        )
        .max_width(px(860.))
        .pad_x(px(24.))
        .pad_top(px(16.))
        .pad_bottom(px(32.))
        .before_blocks(
            cx.entity().clone(),
            before_layout_key,
            before_count,
            px(14.),
            px(8.),
            |this, block_ix, _window, cx| this.comic_detail_before_block(block_ix, cx),
        );

        if loading {
            page = page.after(
                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_5()
                    .child(MutedText::new(
                        "Loading chapters, volume boundaries, and volume covers…",
                    )),
            );
        } else if let Some(err) = error {
            page = page.after(
                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.secondary)
                    .p_4()
                    .child(div().text_sm().text_color(colors.warning).child(err)),
            );
        } else if vol_count == 0 {
            page = page.after(
                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_4()
                    .child(MutedText::new("No downloadable volumes found.")),
            );
        }

        page.into_any_element()
    }

    fn book_series_before_block(&self, block_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        match block_ix {
            0 => div()
                .flex()
                .items_center()
                .child(
                    Button::new("book-series-back")
                        .ghost()
                        .small()
                        .icon(I::ChevronLeft)
                        .label("Back to search")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.online_search.detail = None;
                            this.online_search.results_scroll.scroll_to_top();
                            cx.notify();
                        })),
                )
                .into_any_element(),
            1 => {
                let Some(OnlineDetailView::BookSeries {
                    series_name,
                    author,
                    loading,
                    group,
                    ..
                }) = self.online_search.detail.as_ref()
                else {
                    return div().into_any_element();
                };
                let books_count = group.as_ref().map_or(0, |g| g.books.len());
                let book_word = if books_count == 1 { "book" } else { "books" };
                let subtitle = if author.is_empty() {
                    format!("{books_count} {book_word}")
                } else {
                    format!("{author} · {books_count} {book_word}")
                };

                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_4()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(series_name.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        Button::new("book-series-detail-dl-all")
                            .primary()
                            .small()
                            .icon(I::Download)
                            .label(if books_count == 0 {
                                "Download series".to_owned()
                            } else {
                                format!("Download all {books_count} {book_word}")
                            })
                            .disabled(*loading || books_count == 0)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(OnlineDetailView::BookSeries {
                                    series_name,
                                    author,
                                    language,
                                    group,
                                    ..
                                }) = this.online_search.detail.as_ref()
                                {
                                    let s_name = series_name.clone();
                                    let s_author = author.clone();
                                    let s_lang = language.clone();
                                    let seed =
                                        group.as_ref().map(|g| g.books.clone()).unwrap_or_default();
                                    this.enqueue_online_book_series(
                                        s_name, s_author, s_lang, seed, cx,
                                    );
                                }
                            })),
                    )
                    .into_any_element()
            }
            _ => div().into_any_element(),
        }
    }

    fn render_book_series_detail_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let (loading, books_count, error, before_layout_key) =
            match self.online_search.detail.as_ref() {
                Some(OnlineDetailView::BookSeries {
                    series_name,
                    author,
                    loading,
                    group,
                    error,
                    ..
                }) => {
                    let count = group.as_ref().map_or(0, |g| g.books.len());
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    series_name.hash(&mut hasher);
                    author.hash(&mut hasher);
                    (*loading).hash(&mut hasher);
                    count.hash(&mut hasher);
                    (*loading, count, error.clone(), hasher.finish())
                }
                _ => return div().into_any_element(),
            };

        let dl_map = self.online_search.downloads_by_key.clone();
        let item_kinds = self.online_search.book_series_kinds.clone();

        let mut page = sticky_virtual_page(
            cx.entity().clone(),
            "online-book-series-vlist",
            &self.online_search.detail_scroll,
            item_kinds,
            move |this, range, _window, cx| {
                let mut rendered = Vec::with_capacity(range.len());
                for idx in range.clone() {
                    let (cover_url, fallback_isbn, total) = this
                        .online_search
                        .detail
                        .as_ref()
                        .and_then(|d| {
                            if let OnlineDetailView::BookSeries { group: Some(g), .. } = d {
                                g.books.get(idx).map(|b| {
                                    let isbn = (!b.isbn.trim().is_empty())
                                        .then(|| b.isbn.trim().to_owned());
                                    (b.cover_url.clone(), isbn, g.books.len())
                                })
                            } else {
                                None
                            }
                        })
                        .unwrap_or((None, None, 0));
                    if total == 0 {
                        continue;
                    }
                    let cover_img = this.online_search.cover_cache.get_or_request(
                        cover_url.as_deref(),
                        fallback_isbn.as_deref(),
                        cx,
                    );
                    let Some(book) = this.online_search.detail.as_ref().and_then(|d| {
                        if let OnlineDetailView::BookSeries { group: Some(g), .. } = d {
                            g.books.get(idx)
                        } else {
                            None
                        }
                    }) else {
                        continue;
                    };
                    rendered.push(this.render_book_result_row(
                        book,
                        BookRowSource::SeriesDetail(idx),
                        idx == 0,
                        idx + 1 == total,
                        &dl_map,
                        cover_img,
                        cx,
                    ));
                }
                let total_books = this
                    .online_search
                    .detail
                    .as_ref()
                    .and_then(|d| match d {
                        OnlineDetailView::BookSeries { group: Some(g), .. } => Some(g.books.len()),
                        _ => None,
                    })
                    .unwrap_or(0);
                let below = range.end
                    ..range
                        .end
                        .saturating_add(IMAGE_OVERSCAN_ROWS)
                        .min(total_books);
                let above = range.start.saturating_sub(IMAGE_OVERSCAN_ROWS)..range.start;
                for idx in below.chain(above.rev()) {
                    let (url, isbn) = this
                        .online_search
                        .detail
                        .as_ref()
                        .and_then(|d| match d {
                            OnlineDetailView::BookSeries { group: Some(g), .. } => {
                                g.books.get(idx).map(|b| {
                                    let isbn = (!b.isbn.trim().is_empty())
                                        .then(|| b.isbn.trim().to_owned());
                                    (b.cover_url.clone(), isbn)
                                })
                            }
                            _ => None,
                        })
                        .unwrap_or((None, None));
                    this.online_search.cover_cache.prefetch(
                        url.as_deref(),
                        None,
                        isbn.as_deref(),
                        cx,
                    );
                }
                rendered
            },
        )
        .max_width(px(860.))
        .pad_x(px(24.))
        .pad_top(px(16.))
        .pad_bottom(px(32.))
        .before_blocks(
            cx.entity().clone(),
            before_layout_key,
            2,
            px(14.),
            px(12.),
            |this, block_ix, _window, cx| this.book_series_before_block(block_ix, cx),
        );

        if loading {
            page = page.after(
                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_5()
                    .child(MutedText::new("Finding all books in this series…")),
            );
        } else if let Some(err) = error {
            page = page.after(
                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.secondary)
                    .p_4()
                    .child(div().text_sm().text_color(colors.warning).child(err)),
            );
        } else if books_count == 0 {
            page = page.after(
                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_4()
                    .child(MutedText::new("No individual books found for this series.")),
            );
        }

        page.into_any_element()
    }

    fn downloads_summary_before_block(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let queue = &self.online_search.downloads;
        let active_total = queue.active_count + queue.queued_count;
        let finished_total = queue
            .tasks
            .iter()
            .filter(|t| t.status.is_finished())
            .count();

        let mut agg_right_parts = Vec::new();
        if queue.aggregate_speed_bps > 0 {
            agg_right_parts.push(format_speed_bps(queue.aggregate_speed_bps));
        }
        if let Some(eta) = queue.aggregate_eta_secs {
            agg_right_parts.push(format!("ETA {}", format_eta_secs(eta)));
        }
        if queue.batch_total > 0 {
            let pct = (queue.aggregate_progress * 100.0).round() as u32;
            agg_right_parts.push(format!("{pct}%"));
        }

        div()
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(colors.border)
            .bg(colors.background)
            .px_4()
            .py_3()
            .flex()
            .flex_col()
            .gap_2p5()
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2p5()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(format!(
                                        "{} active · {} queued · {} completed",
                                        queue.active_count,
                                        queue.queued_count,
                                        queue.completed_count
                                    )),
                            )
                            .when(!agg_right_parts.is_empty(), |row| {
                                row.child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(colors.muted_foreground)
                                        .child(agg_right_parts.join(" · ")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .flex_shrink_0()
                            .when(active_total > 0, |row| {
                                row.child(
                                    Button::new("dl-cancel-all")
                                        .outline()
                                        .small()
                                        .icon(I::X)
                                        .label("Cancel all")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.send(
                                                crate::engine::Request::CancelAllOnlineDownloads,
                                            );
                                            cx.notify();
                                        })),
                                )
                            })
                            .when(finished_total > 0, |row| {
                                row.child(
                                    Button::new("dl-clear-finished")
                                        .outline()
                                        .small()
                                        .label("Clear finished")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.send(
                                                crate::engine::Request::ClearFinishedOnlineDownloads,
                                            );
                                            cx.notify();
                                        })),
                                )
                            }),
                    ),
            )
            .when(queue.batch_total > 0, |card| {
                card.child(ProgressMeter::new(queue.aggregate_progress, px(6.)))
            })
            .into_any_element()
    }

    fn render_downloads_screen(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let total_tasks = self.online_search.downloads.tasks.len();
        let has_batch_bar = self.online_search.downloads.batch_total > 0;
        let before_layout_key = u64::from(has_batch_bar);

        let header = div()
            .w_full()
            .flex_shrink_0()
            .px_6()
            .pt_5()
            .pb_3p5()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.background)
            .child(
                div()
                    .w_full()
                    .max_w(px(860.))
                    .mx_auto()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div().flex().items_center().gap_2().child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Downloads"),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_shrink_0()
                            .child(
                                Button::new("downloads-open-search")
                                    .outline()
                                    .small()
                                    .icon(I::Search)
                                    .label("Search Books & Comics")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_online_search(None, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("downloads-close")
                                    .ghost()
                                    .small()
                                    .icon(I::X)
                                    .tooltip("Back to queue")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.leave_online_search(cx);
                                        cx.notify();
                                    })),
                            ),
                    ),
            );

        let item_kinds = self.online_search.downloads_kinds.clone();

        let mut page = sticky_virtual_page(
            cx.entity().clone(),
            "online-downloads-vlist",
            &self.online_search.downloads_scroll,
            item_kinds,
            move |this, range, _window, cx| {
                let colors = cx.theme().colors;
                let total = this.online_search.downloads.tasks.len();
                let mut rendered = Vec::with_capacity(range.len());
                for idx in range.clone() {
                    let (cover_url, fallback_isbn) = this
                        .online_search
                        .downloads
                        .tasks
                        .get(idx)
                        .map(|t| (t.cover_url.clone(), t.fallback_isbn.clone()))
                        .unwrap_or((None, None));
                    let cover_img = this.online_search.cover_cache.get_or_request(
                        cover_url.as_deref(),
                        fallback_isbn.as_deref(),
                        cx,
                    );
                    let Some(task) = this.online_search.downloads.tasks.get(idx) else {
                        continue;
                    };
                    let is_first = idx == 0;
                    let is_last = idx + 1 == total;
                    let is_downloading = task.status == DownloadTaskStatus::Downloading;
                    let kind_badge = match task.kind {
                        DownloadItemKind::Book => "Book",
                        DownloadItemKind::ComicVolume => "Comic Vol.",
                    };
                    let status_color = match task.status {
                        DownloadTaskStatus::Completed => colors.success,
                        DownloadTaskStatus::Failed => colors.warning,
                        DownloadTaskStatus::Downloading => colors.foreground,
                        _ => colors.muted_foreground,
                    };

                    let mut right_metrics = Vec::new();
                    if is_downloading {
                        if task.speed_bps > 0 {
                            right_metrics.push(format_speed_bps(task.speed_bps));
                        }
                        if let Some(eta) = task.eta_secs {
                            right_metrics.push(format!("~{} left", format_eta_secs(eta)));
                        }
                        let pct = (task.progress * 100.0).round() as u32;
                        if pct > 0 {
                            right_metrics.push(format!("{pct}%"));
                        }
                    }

                    let id_cancel = task.id.clone();
                    let id_retry = task.id.clone();

                    rendered.push(
                        div()
                            .id(SharedString::from(format!("dl-task-row-{idx}")))
                            .w_full()
                            .h(px(if is_downloading {
                                DOWNLOAD_ACTIVE_ROW_H
                            } else {
                                DOWNLOAD_IDLE_ROW_H
                            }))
                            .overflow_hidden()
                            .px_4()
                            .py_3()
                            .border_x_1()
                            .border_b_1()
                            .border_color(colors.border)
                            .bg(colors.background)
                            .when(is_first, |el| el.border_t_1().rounded_t_lg())
                            .when(is_last, |el| el.rounded_b_lg())
                            .flex()
                            .flex_col()
                            .justify_center()
                            .gap_2()
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_3()
                                            .flex_1()
                                            .min_w_0()
                                            .child(BookCoverThumb::new(cover_img, px(34.), px(48.)))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .flex()
                                                    .flex_col()
                                                    .gap_0p5()
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .gap_1p5()
                                                            .min_w_0()
                                                            .child(
                                                                div()
                                                                    .text_sm()
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .truncate()
                                                                    .child(task.title.clone()),
                                                            )
                                                            .child(mini_badge(kind_badge, colors)),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(colors.muted_foreground)
                                                            .truncate()
                                                            .child(task.subtitle.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .gap_2()
                                                            .min_w_0()
                                                            .child(
                                                                div()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .text_xs()
                                                                    .text_color(status_color)
                                                                    .truncate()
                                                                    .child(task.detail.clone()),
                                                            )
                                                            .when(
                                                                !right_metrics.is_empty(),
                                                                |row| {
                                                                    row.child(
                                                                        div()
                                                                            .flex_shrink_0()
                                                                            .text_xs()
                                                                            .font_weight(
                                                                                FontWeight::MEDIUM,
                                                                            )
                                                                            .text_color(
                                                                                colors
                                                                                    .muted_foreground,
                                                                            )
                                                                            .child(
                                                                                right_metrics
                                                                                    .join(" · "),
                                                                            ),
                                                                    )
                                                                },
                                                            ),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1p5()
                                            .flex_shrink_0()
                                            .when(task.auth_required || task.rate_limited, |row| {
                                                row.child(
                                                    Button::new(SharedString::from(format!(
                                                        "dl-settings-{idx}"
                                                    )))
                                                    .outline()
                                                    .small()
                                                    .label("Z-Library Settings")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.open_settings(cx);
                                                    })),
                                                )
                                            })
                                            .when(task.status.is_active_or_queued(), |row| {
                                                row.child(
                                                    Button::new(SharedString::from(format!(
                                                        "dl-cancel-{idx}"
                                                    )))
                                                    .ghost()
                                                    .small()
                                                    .icon(I::X)
                                                    .tooltip("Cancel download")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.send(
                                                            crate::engine::Request::CancelOnlineDownload {
                                                                task_id: id_cancel.clone(),
                                                            },
                                                        );
                                                        cx.notify();
                                                    })),
                                                )
                                            })
                                            .when(
                                                matches!(
                                                    task.status,
                                                    DownloadTaskStatus::Failed
                                                        | DownloadTaskStatus::Cancelled
                                                ),
                                                |row| {
                                                    row.child(
                                                        Button::new(SharedString::from(format!(
                                                            "dl-retry-{idx}"
                                                        )))
                                                        .outline()
                                                        .small()
                                                        .icon(I::RotateCw)
                                                        .label("Retry")
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.send(
                                                                    crate::engine::Request::RetryOnlineDownload {
                                                                        task_id: id_retry.clone(),
                                                                    },
                                                                );
                                                                cx.notify();
                                                            },
                                                        )),
                                                    )
                                                },
                                            ),
                                    ),
                            )
                            .when(is_downloading, |card| {
                                card.child(ProgressMeter::new(task.progress, px(4.)))
                            })
                            .into_any_element(),
                    );
                }
                let below = range.end..range.end.saturating_add(IMAGE_OVERSCAN_ROWS).min(total);
                let above = range.start.saturating_sub(IMAGE_OVERSCAN_ROWS)..range.start;
                for idx in below.chain(above.rev()) {
                    let (url, isbn) = this
                        .online_search
                        .downloads
                        .tasks
                        .get(idx)
                        .map(|t| (t.cover_url.clone(), t.fallback_isbn.clone()))
                        .unwrap_or((None, None));
                    this.online_search
                        .cover_cache
                        .prefetch(url.as_deref(), None, isbn.as_deref(), cx);
                }
                rendered
            },
        )
        .max_width(px(860.))
        .pad_x(px(24.))
        .pad_top(px(16.))
        .pad_bottom(px(32.))
        .before_blocks(
            cx.entity().clone(),
            before_layout_key,
            1,
            px(0.),
            px(12.),
            |this, _, _window, cx| this.downloads_summary_before_block(cx),
        );

        if total_tasks == 0 {
            page = page.after(
                div()
                    .py_12()
                    .child(EmptyState::new(I::Download, "Your download queue is empty")),
            );
        }

        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(header)
            .child(div().flex_1().min_h_0().overflow_hidden().child(page))
            .into_any_element()
    }
}

fn mini_badge(label: &str, colors: ThemeColor) -> Div {
    div()
        .flex_shrink_0()
        .h(px(18.))
        .px_1p5()
        .rounded_sm()
        .border_1()
        .border_color(colors.border)
        .bg(colors.secondary)
        .flex()
        .items_center()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors.muted_foreground)
        .child(label.to_owned())
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut iter = s.chars();
    let prefix: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}
