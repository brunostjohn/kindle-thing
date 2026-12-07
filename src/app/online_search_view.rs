use super::{
    KindleThing,
    components::{BookCoverThumb, EmptyState, MutedText, ProgressMeter, SegmentedGroup},
};
use crate::engine::{
    comics_online::{ComicSeriesDetails, ComicSeriesResult, ComicVolume},
    downloads::{
        DownloadItemKind, DownloadQueueSnapshot, DownloadTaskSnapshot, DownloadTaskStatus,
        UnifiedSearchResults, fetch_remote_thumb_bytes, index_downloads_by_key,
        shared_thumb_client, shared_thumb_runtime,
    },
    zlibrary::{BookSeriesGroup, ZlibBook, ZlibSession},
};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, ThemeColor,
        button::{Button, ButtonVariants as _},
        input::{Input, InputState},
        scroll::Scrollbar,
    },
    prelude::FluentBuilder,
    *,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    rc::Rc,
    sync::Arc,
};

const MAX_ONLINE_COVERS: usize = 96;
const MAX_COVER_IN_FLIGHT: usize = 4;
const MAX_COVER_PENDING: usize = 48;
const MAX_COVER_FAILED: usize = 256;
const THUMB_MAX_W: u32 = 160;
const THUMB_MAX_H: u32 = 240;

struct UrlCoverEntry {
    image: Arc<RenderImage>,
    last_used: u64,
}

/// Bounded-LRU async remote cover thumbnail cache for online search cards and volume rows.
pub struct RemoteUrlThumbCache {
    entries: HashMap<String, UrlCoverEntry>,
    clock: u64,
    in_flight: HashSet<String>,
    pending: VecDeque<String>,
    pending_set: HashSet<String>,
    failed: HashSet<String>,
}

impl RemoteUrlThumbCache {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            clock: 0,
            in_flight: HashSet::new(),
            pending: VecDeque::new(),
            pending_set: HashSet::new(),
            failed: HashSet::new(),
        }
    }

    pub fn get_or_request(
        &mut self,
        url: &str,
        cx: &mut Context<KindleThing>,
    ) -> Option<Arc<RenderImage>> {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(entry) = self.entries.get_mut(trimmed) {
            self.clock = self.clock.wrapping_add(1);
            entry.last_used = self.clock;
            return Some(entry.image.clone());
        }
        if self.failed.contains(trimmed) || self.in_flight.contains(trimmed) {
            return None;
        }
        if !self.pending_set.contains(trimmed) {
            if self.pending.len() >= MAX_COVER_PENDING
                && let Some(stale) = self.pending.pop_front()
            {
                self.pending_set.remove(&stale);
            }
            let owned = trimmed.to_owned();
            self.pending.push_back(owned.clone());
            self.pending_set.insert(owned);
        }
        self.pump(cx);
        None
    }

    pub fn clear(&mut self, cx: &mut App) {
        for (_, entry) in self.entries.drain() {
            cx.drop_image(entry.image, None);
        }
        self.pending.clear();
        self.pending_set.clear();
        self.failed.clear();
        self.in_flight.clear();
    }

    fn pump(&mut self, cx: &mut Context<KindleThing>) {
        while self.in_flight.len() < MAX_COVER_IN_FLIGHT {
            let Some(next_url) = self.pending.pop_back() else {
                break;
            };
            self.pending_set.remove(&next_url);
            if self.entries.contains_key(&next_url)
                || self.failed.contains(&next_url)
                || !self.in_flight.insert(next_url.clone())
            {
                continue;
            }
            let fetch_url = next_url.clone();
            cx.spawn(async move |this, cx| {
                let decoded = cx
                    .background_executor()
                    .spawn(async move {
                        let bytes = shared_thumb_runtime().block_on(fetch_remote_thumb_bytes(
                            shared_thumb_client(),
                            &fetch_url,
                        ))?;
                        super::components::decode_downscaled_render_image_bytes(
                            &bytes,
                            THUMB_MAX_W,
                            THUMB_MAX_H,
                        )
                    })
                    .await;
                let _ = this.update(cx, |app, cx| {
                    app.online_search
                        .cover_cache
                        .finish_decode(next_url, decoded, cx);
                    app.online_search.cover_cache.pump(cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn finish_decode(&mut self, url: String, decoded: Option<Arc<RenderImage>>, cx: &mut App) {
        self.in_flight.remove(&url);
        let Some(image) = decoded else {
            if self.failed.len() >= MAX_COVER_FAILED {
                self.failed.clear();
            }
            self.failed.insert(url);
            return;
        };
        if let Some(prev) = self.entries.remove(&url) {
            cx.drop_image(prev.image, None);
        }
        while self.entries.len() >= MAX_ONLINE_COVERS {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone());
            let Some(key) = oldest else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&key) {
                cx.drop_image(evicted.image, None);
            }
        }
        self.clock = self.clock.wrapping_add(1);
        self.entries.insert(
            url,
            UrlCoverEntry {
                image,
                last_used: self.clock,
            },
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnlineSearchTab {
    All,
    Books,
    Comics,
    Downloads,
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
    pub loading: bool,
    pub search_gen: u64,
    pub detail_gen: u64,
    pub results: Option<UnifiedSearchResults>,
    pub detail: Option<OnlineDetailView>,
    pub downloads: DownloadQueueSnapshot,
    pub scroll_handle: ScrollHandle,
    pub cover_cache: RemoteUrlThumbCache,
}

impl OnlineSearchState {
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search books, series, manga, or comics…")
        });
        Self {
            search_input,
            active_tab: OnlineSearchTab::All,
            loading: false,
            search_gen: 0,
            detail_gen: 0,
            results: None,
            detail: None,
            downloads: DownloadQueueSnapshot::default(),
            scroll_handle: ScrollHandle::new(),
            cover_cache: RemoteUrlThumbCache::new(),
        }
    }

    pub fn active_download_count(&self) -> usize {
        self.downloads.active_count + self.downloads.queued_count
    }
}

pub type ActionCb = Rc<dyn Fn(&mut Window, &mut App)>;
pub type TabCb = Rc<dyn Fn(OnlineSearchTab, &mut Window, &mut App)>;
pub type DownloadBookCb = Rc<dyn Fn(ZlibBook, &mut Window, &mut App)>;
pub type OpenBookSeriesCb = Rc<dyn Fn(String, String, String, Vec<ZlibBook>, &mut Window, &mut App)>;
pub type DownloadBookSeriesCb =
    Rc<dyn Fn(String, String, String, Vec<ZlibBook>, &mut Window, &mut App)>;
pub type OpenComicSeriesCb = Rc<dyn Fn(ComicSeriesResult, &mut Window, &mut App)>;
pub type DownloadComicSeriesCb =
    Rc<dyn Fn(ComicSeriesResult, Option<Vec<ComicVolume>>, &mut Window, &mut App)>;
pub type DownloadComicVolumeCb = Rc<dyn Fn(ComicSeriesResult, ComicVolume, &mut Window, &mut App)>;
pub type TaskIdCb = Rc<dyn Fn(String, &mut Window, &mut App)>;
pub type ToggleVolumeCb = Rc<dyn Fn(String, &mut Window, &mut App)>;

pub struct OnlineSearchCallbacks {
    pub on_close: ActionCb,
    pub on_open_settings: ActionCb,
    pub on_search: ActionCb,
    pub on_switch_tab: TabCb,
    pub on_close_detail: ActionCb,
    pub on_download_book: DownloadBookCb,
    pub on_open_book_series: OpenBookSeriesCb,
    pub on_download_book_series: DownloadBookSeriesCb,
    pub on_open_comic_series: OpenComicSeriesCb,
    pub on_download_comic_series: DownloadComicSeriesCb,
    pub on_download_comic_volume: DownloadComicVolumeCb,
    pub on_toggle_volume_expand: ToggleVolumeCb,
    pub on_cancel_download: TaskIdCb,
    pub on_retry_download: TaskIdCb,
    pub on_cancel_all_downloads: ActionCb,
    pub on_clear_finished_downloads: ActionCb,
}

impl KindleThing {
    pub(super) fn online_search_screen(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let dl_map = index_downloads_by_key(&self.online_search.downloads);
        let zlib_session = self.zlib_session.clone();
        let max_parallel = self.settings.max_parallel_downloads;
        let engine_ready = self.engine_ready();

        let callbacks = OnlineSearchCallbacks {
            on_close: Rc::new({
                let weak = cx.entity().downgrade();
                move |_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.online_search_view = false;
                        cx.notify();
                    });
                }
            }),
            on_open_settings: Rc::new({
                let weak = cx.entity().downgrade();
                move |_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.open_settings(cx);
                    });
                }
            }),
            on_search: Rc::new({
                let weak = cx.entity().downgrade();
                move |_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.submit_online_search(cx);
                    });
                }
            }),
            on_switch_tab: Rc::new({
                let weak = cx.entity().downgrade();
                move |tab, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.online_search.active_tab = tab;
                        this.online_search.detail = None;
                        super::window_vlist::scroll_handle_to_top(
                            &this.online_search.scroll_handle,
                        );
                        cx.notify();
                    });
                }
            }),
            on_close_detail: Rc::new({
                let weak = cx.entity().downgrade();
                move |_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.online_search.detail = None;
                        super::window_vlist::scroll_handle_to_top(
                            &this.online_search.scroll_handle,
                        );
                        cx.notify();
                    });
                }
            }),
            on_download_book: Rc::new({
                let weak = cx.entity().downgrade();
                move |book, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.enqueue_online_book(book, cx);
                    });
                }
            }),
            on_open_book_series: Rc::new({
                let weak = cx.entity().downgrade();
                move |series_name, author, language, seed_books, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.open_online_book_series(series_name, author, language, seed_books, cx);
                    });
                }
            }),
            on_download_book_series: Rc::new({
                let weak = cx.entity().downgrade();
                move |series_name, author, language, seed_books, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.enqueue_online_book_series(
                            series_name,
                            author,
                            language,
                            seed_books,
                            cx,
                        );
                    });
                }
            }),
            on_open_comic_series: Rc::new({
                let weak = cx.entity().downgrade();
                move |series, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.open_online_comic_series(series, cx);
                    });
                }
            }),
            on_download_comic_series: Rc::new({
                let weak = cx.entity().downgrade();
                move |series, volumes, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.enqueue_online_comic_series(series, volumes, cx);
                    });
                }
            }),
            on_download_comic_volume: Rc::new({
                let weak = cx.entity().downgrade();
                move |series, volume, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.enqueue_online_comic_volume(series, volume, cx);
                    });
                }
            }),
            on_toggle_volume_expand: Rc::new({
                let weak = cx.entity().downgrade();
                move |vol_num, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if let Some(OnlineDetailView::ComicSeries {
                            expanded_volume, ..
                        }) = this.online_search.detail.as_mut()
                        {
                            if expanded_volume.as_deref() == Some(vol_num.as_str()) {
                                *expanded_volume = None;
                            } else {
                                *expanded_volume = Some(vol_num);
                            }
                            cx.notify();
                        }
                    });
                }
            }),
            on_cancel_download: Rc::new({
                let weak = cx.entity().downgrade();
                move |task_id, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.send(crate::engine::Request::CancelOnlineDownload { task_id });
                        cx.notify();
                    });
                }
            }),
            on_retry_download: Rc::new({
                let weak = cx.entity().downgrade();
                move |task_id, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.send(crate::engine::Request::RetryOnlineDownload { task_id });
                        cx.notify();
                    });
                }
            }),
            on_cancel_all_downloads: Rc::new({
                let weak = cx.entity().downgrade();
                move |_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.send(crate::engine::Request::CancelAllOnlineDownloads);
                        cx.notify();
                    });
                }
            }),
            on_clear_finished_downloads: Rc::new({
                let weak = cx.entity().downgrade();
                move |_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.send(crate::engine::Request::ClearFinishedOnlineDownloads);
                        cx.notify();
                    });
                }
            }),
        };

        // Pre-fetch visible covers from our bounded LRU cache.
        let mut cover_images: HashMap<String, Arc<RenderImage>> = HashMap::new();
        let mut collect_cover = |url_opt: Option<&str>| {
            if let Some(u) = url_opt
                && !cover_images.contains_key(u)
                && let Some(img) = self.online_search.cover_cache.get_or_request(u, cx)
            {
                cover_images.insert(u.to_owned(), img);
            }
        };

        if let Some(ref detail) = self.online_search.detail {
            match detail {
                OnlineDetailView::ComicSeries {
                    series, details, ..
                } => {
                    let cover_urls: Vec<String> = {
                        let mut v = Vec::new();
                        if let Some(ref u) = series.cover_url {
                            v.push(u.clone());
                        }
                        if let Some(d) = details {
                            if let Some(ref u) = d.series.cover_url {
                                v.push(u.clone());
                            }
                            for vol in &d.volumes {
                                if let Some(ref u) = vol.cover_url {
                                    v.push(u.clone());
                                }
                            }
                        }
                        v
                    };
                    for u in cover_urls {
                        collect_cover(Some(&u));
                    }
                }
                OnlineDetailView::BookSeries { group, .. } => {
                    let cover_urls: Vec<String> = group
                        .as_ref()
                        .map(|g| {
                            g.books
                                .iter()
                                .filter_map(|b| b.cover_url.clone())
                                .collect()
                        })
                        .unwrap_or_default();
                    for u in cover_urls {
                        collect_cover(Some(&u));
                    }
                }
            }
        } else if self.online_search.active_tab == OnlineSearchTab::Downloads {
            let urls: Vec<String> = self
                .online_search
                .downloads
                .tasks
                .iter()
                .filter_map(|t| t.cover_url.clone())
                .collect();
            for u in urls {
                collect_cover(Some(&u));
            }
        } else if let Some(res) = self.online_search.results.clone() {
            for b in &res.books {
                collect_cover(b.cover_url.as_deref());
            }
            for s in &res.book_series {
                collect_cover(s.cover_url.as_deref());
            }
            for c in &res.comics {
                collect_cover(c.cover_url.as_deref());
            }
        }

        render_online_search_body(
            &self.online_search,
            &zlib_session,
            &dl_map,
            &cover_images,
            max_parallel,
            engine_ready,
            callbacks,
            colors,
            cx,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn render_online_search_body(
    state: &OnlineSearchState,
    zlib_session: &ZlibSession,
    dl_map: &HashMap<String, DownloadTaskSnapshot>,
    covers: &HashMap<String, Arc<RenderImage>>,
    max_parallel: usize,
    engine_ready: bool,
    cb: OnlineSearchCallbacks,
    colors: ThemeColor,
    cx: &mut App,
) -> AnyElement {
    let books_count = state.results.as_ref().map_or(0, |r| r.books.len());
    let comics_count = state.results.as_ref().map_or(0, |r| r.comics.len());
    let all_count = books_count + comics_count;
    let dl_total = state.downloads.tasks.len();
    let dl_active = state.active_download_count();

    let auth_pill = {
        let on_settings = cb.on_open_settings.clone();
        if zlib_session.is_authenticated() {
            let label = zlib_session
                .quota_summary()
                .unwrap_or_else(|| format!("Signed in ({})", zlib_session.email));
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
                .on_click(move |_, window, cx| on_settings(window, cx))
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
                .tooltip("Sign in under Settings for Z-Library downloads (search works unauthenticated)")
                .on_click(move |_, window, cx| on_settings(window, cx))
                .into_any_element()
        }
    };

    let tab_btn = |id: &'static str, label: String, tab: OnlineSearchTab, active: bool| {
        let on_tab = cb.on_switch_tab.clone();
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
            .on_click(move |_, window, cx| on_tab(tab, window, cx))
            .child(label)
    };

    let dl_label = if dl_active > 0 {
        format!("Downloads ({dl_active} active)")
    } else if dl_total > 0 {
        format!("Downloads ({dl_total})")
    } else {
        "Downloads".to_owned()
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
                                .flex()
                                .items_center()
                                .gap_2()
                                .min_w_0()
                                .child(
                                    Icon::new(I::Search)
                                        .size_4()
                                        .text_color(colors.muted_foreground),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("Search Books & Comics"),
                                ),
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
                                        .on_click({
                                            let on_close = cb.on_close.clone();
                                            move |_, window, cx| on_close(window, cx)
                                        }),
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
                                Input::new(&state.search_input)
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
                                .label(if state.loading { "Searching…" } else { "Search" })
                                .disabled(state.loading || !engine_ready)
                                .on_click({
                                    let on_search = cb.on_search.clone();
                                    move |_, window, cx| on_search(window, cx)
                                }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(SegmentedGroup::new([
                            tab_btn(
                                "online-tab-all",
                                if all_count > 0 {
                                    format!("All ({all_count})")
                                } else {
                                    "All".to_owned()
                                },
                                OnlineSearchTab::All,
                                state.active_tab == OnlineSearchTab::All && state.detail.is_none(),
                            ),
                            tab_btn(
                                "online-tab-books",
                                if books_count > 0 {
                                    format!("Books ({books_count})")
                                } else {
                                    "Books".to_owned()
                                },
                                OnlineSearchTab::Books,
                                state.active_tab == OnlineSearchTab::Books
                                    && state.detail.is_none(),
                            ),
                            tab_btn(
                                "online-tab-comics",
                                if comics_count > 0 {
                                    format!("Comics ({comics_count})")
                                } else {
                                    "Comics".to_owned()
                                },
                                OnlineSearchTab::Comics,
                                state.active_tab == OnlineSearchTab::Comics
                                    && state.detail.is_none(),
                            ),
                            tab_btn(
                                "online-tab-downloads",
                                dl_label,
                                OnlineSearchTab::Downloads,
                                state.active_tab == OnlineSearchTab::Downloads
                                    && state.detail.is_none(),
                            ),
                        ]))
                        .when_some(
                            state.results.as_ref().and_then(|r| r.zlib_domain.clone()),
                            |bar, dom| {
                                bar.child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child(format!(
                                            "Books: {} · Comics: Ready",
                                            dom.trim_start_matches("https://")
                                        )),
                                )
                            },
                        ),
                ),
        );

    let content: AnyElement = if let Some(ref detail) = state.detail {
        match detail {
            OnlineDetailView::ComicSeries {
                series,
                loading,
                details,
                error,
                expanded_volume,
            } => render_comic_series_detail(
                series,
                *loading,
                details.as_ref(),
                error.as_deref(),
                expanded_volume.as_deref(),
                dl_map,
                covers,
                &cb,
                colors,
                cx,
            ),
            OnlineDetailView::BookSeries {
                series_name,
                author,
                language,
                loading,
                group,
                error,
            } => render_book_series_detail(
                series_name,
                author,
                language,
                *loading,
                group.as_ref(),
                error.as_deref(),
                dl_map,
                covers,
                &cb,
                colors,
                cx,
            ),
        }
    } else if state.active_tab == OnlineSearchTab::Downloads {
        render_downloads_tab(&state.downloads, max_parallel, covers, &cb, colors, cx)
    } else if state.loading {
        div()
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(colors.border)
            .bg(colors.background)
            .p_6()
            .flex()
            .items_center()
            .justify_center()
            .child(MutedText::new("Searching books & comics…"))
            .into_any_element()
    } else if let Some(ref res) = state.results {
        render_search_results(res, state.active_tab, dl_map, covers, &cb, colors, cx)
    } else {
        div()
            .w_full()
            .py_12()
            .child(EmptyState::new(
                I::Search,
                "Search for any book, novel series, manga, or comic above",
            ))
            .into_any_element()
    };

    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_col()
        .child(header)
        .child(
            div()
                .flex_1()
                .min_h_0()
                .relative()
                .overflow_hidden()
                .child(
                    div()
                        .id("online-search-scroll")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&state.scroll_handle)
                        .px_6()
                        .py_5()
                        .child(
                            div()
                                .w_full()
                                .max_w(px(860.))
                                .mx_auto()
                                .pb_8()
                                .child(content),
                        ),
                )
                .child(
                    div().absolute().inset_0().child(
                        Scrollbar::vertical(&state.scroll_handle)
                            .id("online-search-scrollbar")
                            .viewport_from_layout(),
                    ),
                ),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_search_results(
    res: &UnifiedSearchResults,
    tab: OnlineSearchTab,
    dl_map: &HashMap<String, DownloadTaskSnapshot>,
    covers: &HashMap<String, Arc<RenderImage>>,
    cb: &OnlineSearchCallbacks,
    colors: ThemeColor,
    cx: &App,
) -> AnyElement {
    let show_comics = matches!(tab, OnlineSearchTab::All | OnlineSearchTab::Comics);
    let show_books = matches!(tab, OnlineSearchTab::All | OnlineSearchTab::Books);

    let mut sections: Vec<AnyElement> = Vec::new();

    if show_books && let Some(ref notice) = res.zlib_notice {
        let on_settings = cb.on_open_settings.clone();
        sections.push(
            div()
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
                        .child(div().text_xs().text_color(colors.foreground).child(notice.clone())),
                )
                .child(
                    Button::new("online-zlib-notice-settings")
                        .outline()
                        .small()
                        .label("Settings")
                        .on_click(move |_, window, cx| on_settings(window, cx)),
                )
                .into_any_element(),
        );
    }

    // Section 1: Comics & Manga (hidden HakuNeko sources!)
    if show_comics && !res.comics.is_empty() {
        let count = res.comics.len();
        let rows: Vec<AnyElement> = res
            .comics
            .iter()
            .enumerate()
            .map(|(idx, comic)| {
                render_comic_result_row(
                    comic,
                    idx,
                    idx == 0,
                    idx + 1 == count,
                    covers,
                    cb,
                    colors,
                )
            })
            .collect();
        sections.push(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap_2()
                .child(section_label(
                    format!("Comics & Manga ({count})"),
                    "Chapters auto-grouped into Kindle volumes",
                    colors,
                ))
                .child(div().w_full().flex().flex_col().children(rows))
                .into_any_element(),
        );
    }

    // Section 2: Detected Book Series (for 1-click full book series download!)
    if show_books && !res.book_series.is_empty() {
        let series_cards: Vec<AnyElement> = res
            .book_series
            .iter()
            .take(4)
            .enumerate()
            .map(|(idx, group)| {
                let cov = group
                    .cover_url
                    .as_deref()
                    .and_then(|u| covers.get(u))
                    .cloned();
                let open_cb = cb.on_open_book_series.clone();
                let dl_cb = cb.on_download_book_series.clone();
                let g1 = group.clone();
                let g2 = group.clone();
                div()
                    .id(SharedString::from(format!("book-series-card-{idx}")))
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.secondary)
                    .px_3p5()
                    .py_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .cursor_pointer()
                    .hover(move |s| s.bg(colors.accent.opacity(0.45)))
                    .on_click(move |_, window, cx| {
                        open_cb(
                            g1.series_name.clone(),
                            g1.author.clone(),
                            g1.language.clone(),
                            g1.books.clone(),
                            window,
                            cx,
                        );
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .flex_1()
                            .min_w_0()
                            .child(BookCoverThumb::new(cov, px(36.), px(52.)))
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
                                            .child(if group.author.is_empty() {
                                                format!(
                                                    "{}+ books · EPUB prioritized",
                                                    group.books.len()
                                                )
                                            } else {
                                                format!(
                                                    "{} · {}+ books · EPUB prioritized",
                                                    group.author,
                                                    group.books.len()
                                                )
                                            }),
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
                                Button::new(SharedString::from(format!(
                                    "book-series-dl-{idx}"
                                )))
                                .primary()
                                .small()
                                .icon(I::Download)
                                .label("Download series")
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    dl_cb(
                                        g2.series_name.clone(),
                                        g2.author.clone(),
                                        g2.language.clone(),
                                        g2.books.clone(),
                                        window,
                                        cx,
                                    );
                                }),
                            ),
                    )
                    .into_any_element()
            })
            .collect();
        sections.push(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap_2()
                .child(section_label(
                    "Book Series".to_owned(),
                    "One-click downloads best Kindle format per book",
                    colors,
                ))
                .child(div().w_full().flex().flex_col().gap_2().children(series_cards))
                .into_any_element(),
        );
    }

    // Section 3: Individual Z-Library Books
    if show_books && !res.books.is_empty() {
        let count = res.books.len();
        let rows: Vec<AnyElement> = res
            .books
            .iter()
            .enumerate()
            .map(|(idx, book)| {
                render_book_result_row(
                    book,
                    idx,
                    idx == 0,
                    idx + 1 == count,
                    dl_map,
                    covers,
                    cb,
                    colors,
                    cx,
                )
            })
            .collect();
        sections.push(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap_2()
                .child(section_label(
                    format!("Books ({count})"),
                    "Z-Library",
                    colors,
                ))
                .child(div().w_full().flex().flex_col().children(rows))
                .into_any_element(),
        );
    }

    if sections.is_empty() {
        return div()
            .w_full()
            .py_12()
            .child(EmptyState::new(
                I::Search,
                format!("No matches found for \"{}\"", res.query),
            ))
            .into_any_element();
    }

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_5()
        .children(sections)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_comic_result_row(
    comic: &ComicSeriesResult,
    idx: usize,
    is_first: bool,
    is_last: bool,
    covers: &HashMap<String, Arc<RenderImage>>,
    cb: &OnlineSearchCallbacks,
    colors: ThemeColor,
) -> AnyElement {
    let cover_img = comic
        .cover_url
        .as_deref()
        .and_then(|u| covers.get(u))
        .cloned();
    let open_cb = cb.on_open_comic_series.clone();
    let open_cb_btn = cb.on_open_comic_series.clone();
    let dl_cb = cb.on_download_comic_series.clone();
    let c_open = comic.clone();
    let c_btn = comic.clone();
    let c_dl = comic.clone();

    let mut meta_parts = Vec::new();
    if !comic.author.is_empty() {
        meta_parts.push(comic.author.clone());
    }
    if !comic.year.is_empty() {
        meta_parts.push(comic.year.clone());
    }
    if !comic.status.is_empty() {
        meta_parts.push(comic.status.clone());
    }
    if !comic.tags.is_empty() {
        meta_parts.push(comic.tags.iter().take(3).cloned().collect::<Vec<_>>().join(", "));
    }

    let type_label = if comic.media_type.is_empty() {
        "Comic".to_owned()
    } else {
        comic.media_type.clone()
    };

    div()
        .id(SharedString::from(format!("online-comic-row-{idx}")))
        .w_full()
        .px_4()
        .py_3()
        .border_x_1()
        .border_b_1()
        .border_color(colors.border)
        .bg(colors.background)
        .when(is_first, |el| el.border_t_1().rounded_t_lg())
        .when(is_last, |el| el.rounded_b_lg())
        .cursor_pointer()
        .hover(move |s| s.bg(colors.secondary))
        .on_click(move |_, window, cx| open_cb(c_open.clone(), window, cx))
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
                                .child(mini_badge(&type_label, colors)),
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
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            open_cb_btn(c_btn.clone(), window, cx);
                        }),
                )
                .child(
                    Button::new(SharedString::from(format!("comic-dl-all-btn-{idx}")))
                        .primary()
                        .small()
                        .icon(I::Download)
                        .label("Series")
                        .tooltip("One-click download all volumes of this series")
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            dl_cb(c_dl.clone(), None, window, cx);
                        }),
                ),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_book_result_row(
    book: &ZlibBook,
    idx: usize,
    is_first: bool,
    is_last: bool,
    dl_map: &HashMap<String, DownloadTaskSnapshot>,
    covers: &HashMap<String, Arc<RenderImage>>,
    cb: &OnlineSearchCallbacks,
    colors: ThemeColor,
    _cx: &App,
) -> AnyElement {
    let cover_img = book
        .cover_url
        .as_deref()
        .and_then(|u| covers.get(u))
        .cloned();
    let dl_key = format!("book:{}", book.dedupe_key());
    let dl_state = dl_map.get(&dl_key);
    let dl_cb = cb.on_download_book.clone();
    let open_series_cb = cb.on_open_book_series.clone();
    let b_dl = book.clone();

    let mut meta_parts = Vec::new();
    if !book.author.is_empty() {
        meta_parts.push(book.author.clone());
    }
    if !book.year.is_empty() {
        meta_parts.push(book.year.clone());
    }
    if !book.filesize_label.is_empty() {
        meta_parts.push(book.filesize_label.clone());
    }
    if !book.language.is_empty() {
        meta_parts.push(book.language.clone());
    }
    if !book.publisher.is_empty() {
        meta_parts.push(book.publisher.clone());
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

    div()
        .id(SharedString::from(format!("online-book-row-{idx}")))
        .w_full()
        .px_4()
        .py_3()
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
                                .when_some(series_pill_label, |row, label| {
                                    let s_name = book.series.clone();
                                    let s_author = book.author.clone();
                                    let s_lang = book.language.clone();
                                    let seed = vec![book.clone()];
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
                                            .on_click(move |_, window, cx| {
                                                open_series_cb(
                                                    s_name.clone(),
                                                    s_author.clone(),
                                                    s_lang.clone(),
                                                    seed.clone(),
                                                    window,
                                                    cx,
                                                );
                                            })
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
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .flex_shrink_0()
                .child(
                    Button::new(SharedString::from(format!("book-dl-btn-{idx}")))
                        .outline()
                        .small()
                        .icon(if dl_state.is_some_and(|t| t.status == DownloadTaskStatus::Completed) {
                            I::Check
                        } else {
                            I::Download
                        })
                        .label(btn_label)
                        .disabled(btn_disabled)
                        .on_click(move |_, window, cx| dl_cb(b_dl.clone(), window, cx)),
                ),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_comic_series_detail(
    series: &ComicSeriesResult,
    loading: bool,
    details: Option<&ComicSeriesDetails>,
    error: Option<&str>,
    expanded_volume: Option<&str>,
    dl_map: &HashMap<String, DownloadTaskSnapshot>,
    covers: &HashMap<String, Arc<RenderImage>>,
    cb: &OnlineSearchCallbacks,
    colors: ThemeColor,
    _cx: &App,
) -> AnyElement {
    let active_series = details.map(|d| &d.series).unwrap_or(series);
    let hero_cover = active_series
        .cover_url
        .as_deref()
        .and_then(|u| covers.get(u))
        .cloned();
    let volumes = details.map(|d| d.volumes.as_slice()).unwrap_or(&[]);
    let total_chapters = details.map(|d| d.total_chapters).unwrap_or(0);

    let on_back = cb.on_close_detail.clone();
    let on_dl_all = cb.on_download_comic_series.clone();
    let series_for_all = active_series.clone();
    let vols_for_all = details.map(|d| d.volumes.clone());

    let mut sub_parts = Vec::new();
    if !active_series.author.is_empty() {
        sub_parts.push(active_series.author.clone());
    }
    if !active_series.media_type.is_empty() {
        sub_parts.push(active_series.media_type.clone());
    }
    sub_parts.push(if active_series.direction == "rtl" {
        "Right-to-left".to_owned()
    } else {
        "Left-to-right".to_owned()
    });
    if !active_series.year.is_empty() {
        sub_parts.push(active_series.year.clone());
    }
    if !active_series.status.is_empty() {
        sub_parts.push(active_series.status.clone());
    }

    let hero = div()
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
                                .label(if volumes.is_empty() {
                                    "Download series".to_owned()
                                } else {
                                    format!(
                                        "Download all {} {}",
                                        volumes.len(),
                                        if volumes.len() == 1 { "volume" } else { "volumes" }
                                    )
                                })
                                .disabled(loading || volumes.is_empty())
                                .on_click(move |_, window, cx| {
                                    on_dl_all(
                                        series_for_all.clone(),
                                        vols_for_all.clone(),
                                        window,
                                        cx,
                                    );
                                }),
                        ),
                )
                .when(!active_series.tags.is_empty(), |col| {
                    col.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .children(active_series.tags.iter().take(6).map(|t| mini_badge(t, colors))),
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
        );

    let volumes_body: AnyElement = if loading {
        div()
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(colors.border)
            .bg(colors.background)
            .p_5()
            .child(MutedText::new(
                "Loading chapters, volume boundaries, and volume covers…",
            ))
            .into_any_element()
    } else if let Some(err) = error {
        div()
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(colors.border)
            .bg(colors.secondary)
            .p_4()
            .child(div().text_sm().text_color(colors.warning).child(err.to_owned()))
            .into_any_element()
    } else if volumes.is_empty() {
        div()
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(colors.border)
            .bg(colors.background)
            .p_4()
            .child(MutedText::new("No downloadable volumes found."))
            .into_any_element()
    } else {
        let vol_count = volumes.len();
        let rows: Vec<AnyElement> = volumes
            .iter()
            .enumerate()
            .map(|(idx, vol)| {
                let is_first = idx == 0;
                let is_last = idx + 1 == vol_count;
                let is_expanded = expanded_volume == Some(vol.volume_number.as_str());
                let vol_cov = vol
                    .cover_url
                    .as_deref()
                    .and_then(|u| covers.get(u))
                    .cloned();
                let dl_key = format!("comic:{}:vol:{}", active_series.id, vol.volume_number);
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

                let toggle_cb = cb.on_toggle_volume_expand.clone();
                let vol_num_toggle = vol.volume_number.clone();
                let dl_vol_cb = cb.on_download_comic_volume.clone();
                let s_dl = active_series.clone();
                let v_dl = vol.clone();

                div()
                    .id(SharedString::from(format!("comic-vol-row-{idx}")))
                    .w_full()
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
                                    .id(SharedString::from(format!("comic-vol-toggle-{idx}")))
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .flex_1()
                                    .min_w_0()
                                    .cursor_pointer()
                                    .on_click(move |_, window, cx| {
                                        toggle_cb(vol_num_toggle.clone(), window, cx);
                                    })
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
                                                            .child(vol.title.clone()),
                                                    )
                                                    .when(vol.is_estimated, |row| {
                                                        row.child(mini_badge(
                                                            "Auto-grouped",
                                                            colors,
                                                        ))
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
                                                        Icon::new(if is_expanded {
                                                            I::ChevronDown
                                                        } else {
                                                            I::ChevronRight
                                                        })
                                                        .size_3(),
                                                    )
                                                    .child(vol.chapter_range_label.clone()),
                                            ),
                                    ),
                            )
                            .child(
                                Button::new(SharedString::from(format!("comic-vol-dl-{idx}")))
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
                                    .on_click(move |_, window, cx| {
                                        dl_vol_cb(s_dl.clone(), v_dl.clone(), window, cx);
                                    }),
                            ),
                    )
                    .when(is_expanded && !vol.chapters.is_empty(), |card| {
                        card.child(
                            div()
                                .ml(px(48.))
                                .pt_1()
                                .border_t_1()
                                .border_color(colors.border)
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .children(vol.chapters.iter().map(|ch| {
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .truncate()
                                        .child(ch.display_title.clone())
                                })),
                        )
                    })
                    .into_any_element()
            })
            .collect();

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_label(
                format!(
                    "Volumes ({vol_count}) · {total_chapters} {}",
                    if total_chapters == 1 {
                        "chapter"
                    } else {
                        "chapters"
                    }
                ),
                "Click any volume to inspect its chapters",
                colors,
            ))
            .child(div().w_full().flex().flex_col().children(rows))
            .into_any_element()
    };

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_4()
        .child(
            div().flex().items_center().child(
                Button::new("comic-detail-back")
                    .ghost()
                    .small()
                    .icon(I::ChevronLeft)
                    .label("Back to search")
                    .on_click(move |_, window, cx| on_back(window, cx)),
            ),
        )
        .child(hero)
        .child(volumes_body)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_book_series_detail(
    series_name: &str,
    author: &str,
    language: &str,
    loading: bool,
    group: Option<&BookSeriesGroup>,
    error: Option<&str>,
    dl_map: &HashMap<String, DownloadTaskSnapshot>,
    covers: &HashMap<String, Arc<RenderImage>>,
    cb: &OnlineSearchCallbacks,
    colors: ThemeColor,
    cx: &App,
) -> AnyElement {
    let on_back = cb.on_close_detail.clone();
    let books = group.map(|g| g.books.as_slice()).unwrap_or(&[]);
    let on_dl_all = cb.on_download_book_series.clone();
    let s_name = series_name.to_owned();
    let s_author = author.to_owned();
    let s_lang = language.to_owned();
    let seed = books.to_vec();

    let hero = div()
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
                        .child(series_name.to_owned()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child(if author.is_empty() {
                            format!("Book series · {} books · EPUB prioritized", books.len())
                        } else {
                            format!(
                                "{author} · {} books · EPUB prioritized",
                                books.len()
                            )
                        }),
                ),
        )
        .child(
            Button::new("book-series-detail-dl-all")
                .primary()
                .small()
                .icon(I::Download)
                .label(if books.is_empty() {
                    "Download series".to_owned()
                } else {
                    format!(
                        "Download all {} {}",
                        books.len(),
                        if books.len() == 1 { "book" } else { "books" }
                    )
                })
                .disabled(loading || books.is_empty())
                .on_click(move |_, window, cx| {
                    on_dl_all(
                        s_name.clone(),
                        s_author.clone(),
                        s_lang.clone(),
                        seed.clone(),
                        window,
                        cx,
                    );
                }),
        );

    let body: AnyElement = if loading {
        div()
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(colors.border)
            .bg(colors.background)
            .p_5()
            .child(MutedText::new("Finding all books in this series…"))
            .into_any_element()
    } else if let Some(err) = error {
        div()
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(colors.border)
            .bg(colors.secondary)
            .p_4()
            .child(div().text_sm().text_color(colors.warning).child(err.to_owned()))
            .into_any_element()
    } else if books.is_empty() {
        div()
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(colors.border)
            .bg(colors.background)
            .p_4()
            .child(MutedText::new("No individual books found for this series."))
            .into_any_element()
    } else {
        let count = books.len();
        let rows: Vec<AnyElement> = books
            .iter()
            .enumerate()
            .map(|(idx, book)| {
                render_book_result_row(
                    book,
                    idx,
                    idx == 0,
                    idx + 1 == count,
                    dl_map,
                    covers,
                    cb,
                    colors,
                    cx,
                )
            })
            .collect();
        div()
            .w_full()
            .flex()
            .flex_col()
            .children(rows)
            .into_any_element()
    };

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_4()
        .child(
            div().flex().items_center().child(
                Button::new("book-series-back")
                    .ghost()
                    .small()
                    .icon(I::ChevronLeft)
                    .label("Back to search")
                    .on_click(move |_, window, cx| on_back(window, cx)),
            ),
        )
        .child(hero)
        .child(body)
        .into_any_element()
}

fn render_downloads_tab(
    queue: &DownloadQueueSnapshot,
    max_parallel: usize,
    covers: &HashMap<String, Arc<RenderImage>>,
    cb: &OnlineSearchCallbacks,
    colors: ThemeColor,
    _cx: &App,
) -> AnyElement {
    let active_total = queue.active_count + queue.queued_count;
    let finished_total = queue
        .tasks
        .iter()
        .filter(|t| t.status.is_finished())
        .count();

    let summary = div()
        .w_full()
        .rounded_lg()
        .border_1()
        .border_color(colors.border)
        .bg(colors.background)
        .px_4()
        .py_3()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!(
                            "{} active · {} queued · {} completed",
                            queue.active_count, queue.queued_count, queue.completed_count
                        )),
                )
                .child(MutedText::new(format!(
                    "Max {max_parallel} parallel downloads · finished items auto-import into your Kindle queue"
                ))),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .flex_shrink_0()
                .when(active_total > 0, |row| {
                    let on_cancel_all = cb.on_cancel_all_downloads.clone();
                    row.child(
                        Button::new("dl-cancel-all")
                            .outline()
                            .small()
                            .icon(I::X)
                            .label("Cancel all")
                            .on_click(move |_, window, cx| on_cancel_all(window, cx)),
                    )
                })
                .when(finished_total > 0, |row| {
                    let on_clear = cb.on_clear_finished_downloads.clone();
                    row.child(
                        Button::new("dl-clear-finished")
                            .outline()
                            .small()
                            .label("Clear finished")
                            .on_click(move |_, window, cx| on_clear(window, cx)),
                    )
                }),
        );

    if queue.tasks.is_empty() {
        return div()
            .w_full()
            .flex()
            .flex_col()
            .gap_4()
            .child(summary)
            .child(div().py_12().child(EmptyState::new(
                I::Download,
                "Your download queue is empty",
            )))
            .into_any_element();
    }

    let total = queue.tasks.len();
    let rows: Vec<AnyElement> = queue
        .tasks
        .iter()
        .enumerate()
        .map(|(idx, task)| {
            let is_first = idx == 0;
            let is_last = idx + 1 == total;
            let cover_img = task
                .cover_url
                .as_deref()
                .and_then(|u| covers.get(u))
                .cloned();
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
            let id_cancel = task.id.clone();
            let id_retry = task.id.clone();
            let on_cancel = cb.on_cancel_download.clone();
            let on_retry = cb.on_retry_download.clone();
            let on_settings = cb.on_open_settings.clone();

            div()
                .id(SharedString::from(format!("dl-task-row-{idx}")))
                .w_full()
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
                                                .text_xs()
                                                .text_color(status_color)
                                                .child(task.detail.clone()),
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
                                        .on_click(move |_, window, cx| on_settings(window, cx)),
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
                                        .on_click(move |_, window, cx| {
                                            on_cancel(id_cancel.clone(), window, cx);
                                        }),
                                    )
                                })
                                .when(
                                    matches!(
                                        task.status,
                                        DownloadTaskStatus::Failed | DownloadTaskStatus::Cancelled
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
                                            .on_click(move |_, window, cx| {
                                                on_retry(id_retry.clone(), window, cx);
                                            }),
                                        )
                                    },
                                ),
                        ),
                )
                .when(task.status == DownloadTaskStatus::Downloading, |card| {
                    card.child(ProgressMeter::new(task.progress, px(4.)))
                })
                .into_any_element()
        })
        .collect();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_4()
        .child(summary)
        .child(div().w_full().flex().flex_col().children(rows))
        .into_any_element()
}

fn section_label(title: String, hint: &str, colors: ThemeColor) -> Div {
    div()
        .px_1()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.muted_foreground)
                .child(title),
        )
        .child(
            div()
                .text_xs()
                .text_color(colors.muted_foreground.opacity(0.8))
                .child(hint.to_owned()),
        )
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
