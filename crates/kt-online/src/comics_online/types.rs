//! Core data models and shared constants for hidden online comic/manga connectors.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

pub(super) const DEFAULT_CHAPTERS_PER_VOLUME: usize = 10;
pub(super) const MAX_CONCURRENT_PAGE_FETCHES: usize = 32;
pub(super) const MAX_CONCURRENT_CHAPTER_MANIFEST_FETCHES: usize = 10;
pub(super) const MAX_IMAGE_BYTES: usize = 25 * 1024 * 1024;
/// Application User-Agent required by API endpoints that reject generic browser User-Agents.
pub(super) const API_APP_USER_AGENT: &str = concat!("kindle-thing/", env!("CARGO_PKG_VERSION"));

/// Hidden backend connector kinds. Never displayed directly to end users.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HiddenComicProvider {
    WeebCentral,
    MangaDex,
    MangaPill,
    MangaKatana,
    TcbScans,
    Webtoons,
    DynastyScans,
    MangaRead,
    ManhuaPlus,
}

pub const ALL_HIDDEN_COMIC_PROVIDERS: [HiddenComicProvider; 9] = [
    HiddenComicProvider::WeebCentral,
    HiddenComicProvider::MangaDex,
    HiddenComicProvider::MangaPill,
    HiddenComicProvider::MangaKatana,
    HiddenComicProvider::TcbScans,
    HiddenComicProvider::Webtoons,
    HiddenComicProvider::DynastyScans,
    HiddenComicProvider::MangaRead,
    HiddenComicProvider::ManhuaPlus,
];

impl HiddenComicProvider {
    pub(super) fn priority(self) -> u8 {
        match self {
            Self::WeebCentral => 0,
            Self::MangaDex => 1,
            Self::MangaPill => 2,
            Self::MangaKatana => 3,
            Self::TcbScans => 4,
            Self::Webtoons => 5,
            Self::DynastyScans => 6,
            Self::MangaRead => 7,
            Self::ManhuaPlus => 8,
        }
    }

    pub fn referer(self) -> &'static str {
        match self {
            Self::WeebCentral => "https://weebcentral.com/",
            Self::MangaDex => "https://mangadex.org/",
            Self::MangaPill => "https://mangapill.com/",
            Self::MangaKatana => "https://mangakatana.com/",
            Self::TcbScans => "https://tcbonepiecechapters.com/",
            Self::Webtoons => "https://www.webtoons.com/",
            Self::DynastyScans => "https://dynasty-scans.com/",
            Self::MangaRead => "https://www.mangaread.org/",
            Self::ManhuaPlus => "https://manhuaplus.com/",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HiddenComicSourceRef {
    pub provider: HiddenComicProvider,
    pub series_id: String,
    pub series_url: String,
}

/// User-facing comic/manga search result (all underlying backend sources remain hidden).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ComicSeriesResult {
    pub id: String,
    pub title: String,
    pub alt_titles: Vec<String>,
    pub author: String,
    pub description: String,
    pub cover_url: Option<String>,
    pub year: String,
    pub status: String,
    pub media_type: String,
    /// `"rtl"` for manga, `"ltr"` for western comics / manhwa / webtoons.
    pub direction: String,
    pub language: String,
    pub tags: Vec<String>,
    pub sources: Vec<HiddenComicSourceRef>,
    /// Optional catalog UUID used silently to enrich official volume boundaries & volume covers.
    pub mangadex_id: Option<String>,
    /// Optional official volume count hint used as a fallback if chapter-level volume tags
    /// aren't available.
    #[serde(default)]
    pub expected_volume_count: Option<u32>,
}

/// Parsed sortable chapter number supporting integers, decimals (`125.5`), letter suffixes (`125a`),
/// and special/extra/prologue chapters.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChapterKey {
    pub major: i64,
    /// Fractional part scaled by 1000 (e.g. `.5` -> `500`, `.1` -> `100`, `.25` -> `250`).
    pub minor_milli: u32,
    /// Optional part/letter suffix (`a` -> 1, `b` -> 2, `-1` -> 1, `-2` -> 2).
    pub sub_part: u16,
    pub is_extra: bool,
}

impl ChapterKey {
    pub fn integer(n: i64) -> Self {
        Self {
            major: n,
            minor_milli: 0,
            sub_part: 0,
            is_extra: false,
        }
    }

    pub fn is_fractional_or_extra(&self) -> bool {
        self.minor_milli > 0 || self.sub_part > 0 || self.is_extra
    }

    pub fn display_number(&self) -> String {
        let mut s = if self.minor_milli == 0 {
            self.major.to_string()
        } else {
            let frac = format!("{:03}", self.minor_milli);
            let trimmed = frac.trim_end_matches('0');
            format!("{}.{trimmed}", self.major)
        };
        if self.sub_part > 0 && self.sub_part <= 26 {
            let ch = (b'a' + (self.sub_part as u8 - 1)) as char;
            s.push(ch);
        } else if self.sub_part > 26 {
            s.push_str(&format!("-{}", self.sub_part));
        }
        s
    }

    pub fn canonical_lookup_key(&self) -> String {
        if self.minor_milli == 0 {
            self.major.to_string()
        } else {
            let frac = format!("{:03}", self.minor_milli);
            let trimmed = frac.trim_end_matches('0');
            format!("{}.{trimmed}", self.major)
        }
    }
}

impl Ord for ChapterKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor_milli.cmp(&other.minor_milli))
            .then_with(|| self.sub_part.cmp(&other.sub_part))
            .then_with(|| self.is_extra.cmp(&other.is_extra))
    }
}

impl PartialOrd for ChapterKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ComicChapter {
    pub provider: HiddenComicProvider,
    pub chapter_id: String,
    pub chapter_url: String,
    pub raw_title: String,
    pub display_title: String,
    pub key: ChapterKey,
    pub explicit_volume: Option<String>,
    pub language: String,
    pub page_count_hint: usize,
    pub fallback_sources: Vec<(HiddenComicProvider, String, String)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ComicVolume {
    pub volume_number: String,
    pub title: String,
    pub chapter_range_label: String,
    pub is_estimated: bool,
    pub cover_url: Option<String>,
    pub chapters: Vec<ComicChapter>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ComicSeriesDetails {
    pub series: ComicSeriesResult,
    pub volumes: Vec<ComicVolume>,
    pub total_chapters: usize,
}

/// Live per-page progress update emitted while assembling a comic CBZ volume so the UI can show
/// smooth continuous progress, real-time MB/s throughput, and per-item / overall ETA.
#[derive(Clone, Debug)]
pub struct ComicVolumeProgress {
    pub frac: f32,
    pub pages_done: usize,
    pub pages_total: usize,
    pub bytes_delta: u64,
    pub detail: String,
}
