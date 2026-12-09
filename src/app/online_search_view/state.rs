use super::RemoteUrlThumbCache;
use crate::{
    app::window_vlist::StickyScrollHandle,
    engine::{
        comics_online::{ComicSeriesDetails, ComicSeriesResult},
        downloads::{
            DownloadQueueSnapshot, DownloadTaskSnapshot, DownloadTaskStatus, UnifiedSearchResults,
            index_downloads_by_key,
        },
        zlibrary::BookSeriesGroup,
    },
};
use gpui_kit::{component::input::InputState, *};
use std::{collections::HashMap, path::Path, rc::Rc};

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

#[derive(Clone, Copy)]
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
    pub downloads_index_dirty: bool,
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
            downloads_index_dirty: false,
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
        self.downloads_index_dirty = false;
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

    pub fn ensure_downloads_index(&mut self) {
        if self.downloads_index_dirty {
            self.rebuild_downloads_kinds();
        }
    }

    /// Free decoded RGBA cover textures when leaving Online Search; thumbnails reload in <1ms
    /// from the persistent on-disk JPEG cache if the user returns.
    pub fn release_idle_memory(&mut self, cx: &mut App) {
        self.cover_cache.clear(cx);
    }
}
