use crate::engine::{doc_formats::xml_escape, zlibrary::sanitize_filename};
use anyhow::{Context, Result, bail};
use futures::stream::{self, StreamExt as _};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use regex::Regex;
use reqwest::{
    Client,
    header::{ACCEPT, REFERER, USER_AGENT},
};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::{BufWriter, Cursor, Write as _},
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering as AtomicOrdering},
    },
    time::{Duration, Instant},
};
use url::Url;
use uuid::Uuid;

const DEFAULT_CHAPTERS_PER_VOLUME: usize = 10;
const MAX_CONCURRENT_PAGE_FETCHES: usize = 32;
const MAX_CONCURRENT_CHAPTER_MANIFEST_FETCHES: usize = 10;
const MAX_IMAGE_BYTES: usize = 25 * 1024 * 1024;
/// MangaDex API blocks generic browser User-Agents with HTTP 302; it requires an application UA.
const MANGADEX_USER_AGENT: &str = concat!("kindle-thing/", env!("CARGO_PKG_VERSION"));

/// Hidden backend provider kinds (inspired by HakuNeko/HaruNeko connectors).
/// Never displayed directly to end users.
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
    fn priority(self) -> u8 {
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

/// Return the proper `Referer` header for any known comic/book image CDN so cover & page requests
/// don't fail with hotlink HTTP 403s.
pub fn referer_for_image_url(url: &str) -> Option<&'static str> {
    let host = Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    if host.contains("readdetectiveconan.com") || host.contains("mangapill.com") {
        Some("https://mangapill.com/")
    } else if host.contains("compsci88.com")
        || host.contains("weebcentral.com")
        || host.contains("planeptune.us")
        || host.contains("lowee.us")
        || host.contains("leanbox.us")
        || host.contains("ongoing.moe")
    {
        Some("https://weebcentral.com/")
    } else if host.contains("mangadex.org") || host.contains("mangadex.network") {
        Some("https://mangadex.org/")
    } else if host.contains("mangakatana.com") {
        Some("https://mangakatana.com/")
    } else if host.contains("pstatic.net") || host.contains("webtoons.com") {
        Some("https://www.webtoons.com/")
    } else if host.contains("onepiecechapters.com") || host.contains("tcbscans") {
        Some("https://tcbonepiecechapters.com/")
    } else if host.contains("dynasty-scans.com") {
        Some("https://dynasty-scans.com/")
    } else if host.contains("mangaread.org") {
        Some("https://www.mangaread.org/")
    } else if host.contains("manhuaplus.com") {
        Some("https://manhuaplus.com/")
    } else {
        None
    }
}

/// Return a required `User-Agent` override for image CDNs that reject spoofed browser User-Agents.
///
/// MangaDex's `uploads.mangadex.org` and `*.mangadex.network` CDNs serve a `200 text/html` browser
/// verification page to `Mozilla/5.0 Chrome/...` User-Agents, whereas identifying cleanly as an
/// API app (`kindle-thing/<version>`) returns `200 image/jpeg` directly.
pub fn user_agent_for_image_url(url: &str) -> Option<&'static str> {
    let host = Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    if host.contains("mangadex.org") || host.contains("mangadex.network") {
        Some(MANGADEX_USER_AGENT)
    } else {
        None
    }
}

/// Convert a MangaDex `.512.jpg` cover URL to its faster `.256.jpg` variant (~50 KB vs ~160 KB)
/// for UI list thumbnails while keeping `.512.jpg` available for full-resolution CBZ covers.
pub fn mangadex_thumb_256_url(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host == "uploads.mangadex.org"
        && parsed.path().starts_with("/covers/")
        && let Some(stem) = url.strip_suffix(".512.jpg")
    {
        return Some(format!("{stem}.256.jpg"));
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HiddenComicSourceRef {
    pub provider: HiddenComicProvider,
    pub series_id: String,
    pub series_url: String,
}

/// User-facing comic/manga search result (all underlying HakuNeko sources remain hidden).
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
    /// Optional MangaDex UUID used silently to enrich official volume boundaries & volume covers.
    pub mangadex_id: Option<String>,
    /// Optional official volume count hint (e.g. MangaDex `lastVolume`) used as a fallback if
    /// chapter-level volume tags aren't available.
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

// ============================================================================
// Unified Hidden-Source Comic Search
// ============================================================================

/// Search across all hidden HakuNeko/HaruNeko comic/manga connectors concurrently, streaming
/// merged & ranked results via `on_progress` as each provider completes so results appear live
/// instead of blocking on the slowest mirror.
pub async fn search_comics_progressive<F>(
    client: &Client,
    query: &str,
    mut on_progress: F,
) -> Vec<ComicSeriesResult>
where
    F: FnMut(usize, usize, Vec<ComicSeriesResult>),
{
    let q = query.trim();
    if q.is_empty() {
        return Vec::new();
    }

    let total = ALL_HIDDEN_COMIC_PROVIDERS.len();
    let mut set = tokio::task::JoinSet::new();
    for provider in ALL_HIDDEN_COMIC_PROVIDERS {
        let client = client.clone();
        let q = q.to_owned();
        set.spawn(async move {
            let res = tokio::time::timeout(
                Duration::from_millis(4500),
                search_single_provider(&client, provider, &q),
            )
            .await;
            match res {
                Ok(Ok(items)) => items,
                _ => Vec::new(),
            }
        });
    }

    let mut raw: Vec<ComicSeriesResult> = Vec::new();
    let mut completed = 0usize;
    let mut latest_ranked: Vec<ComicSeriesResult> = Vec::new();
    let mut grace_deadline: Option<tokio::time::Instant> = None;

    loop {
        let next = if let Some(deadline) = grace_deadline {
            match tokio::time::timeout_at(deadline, set.join_next()).await {
                Ok(item) => item,
                Err(_) => {
                    // Abort remaining slow/stalled mirrors once the majority have already returned!
                    set.abort_all();
                    if completed < total {
                        on_progress(total, total, latest_ranked.clone());
                    }
                    break;
                }
            }
        } else {
            set.join_next().await
        };

        let Some(joined) = next else {
            break;
        };
        completed += 1;
        if let Ok(items) = joined
            && !items.is_empty()
        {
            raw.extend(items);
            latest_ranked = merge_and_rank_comic_results(raw.clone(), q);
        }
        on_progress(completed, total, latest_ranked.clone());

        if grace_deadline.is_none() && completed >= 5 && !latest_ranked.is_empty() {
            grace_deadline = Some(tokio::time::Instant::now() + Duration::from_millis(1200));
        }
    }

    latest_ranked
}

/// Convenience wrapper returning the final merged comic search results after all hidden connectors
/// complete.
#[allow(dead_code)]
pub async fn search_comics(client: &Client, query: &str) -> Vec<ComicSeriesResult> {
    search_comics_progressive(client, query, |_, _, _| {}).await
}

async fn search_single_provider(
    client: &Client,
    provider: HiddenComicProvider,
    query: &str,
) -> Result<Vec<ComicSeriesResult>> {
    match provider {
        HiddenComicProvider::WeebCentral => search_weebcentral(client, query).await,
        HiddenComicProvider::MangaDex => search_mangadex(client, query).await,
        HiddenComicProvider::MangaPill => search_mangapill(client, query).await,
        HiddenComicProvider::MangaKatana => search_mangakatana(client, query).await,
        HiddenComicProvider::TcbScans => search_tcbscans(client, query).await,
        HiddenComicProvider::Webtoons => search_webtoons(client, query).await,
        HiddenComicProvider::DynastyScans => search_dynastyscans(client, query).await,
        HiddenComicProvider::MangaRead => {
            search_madara(
                client,
                HiddenComicProvider::MangaRead,
                "https://www.mangaread.org",
                query,
            )
            .await
        }
        HiddenComicProvider::ManhuaPlus => {
            search_madara(
                client,
                HiddenComicProvider::ManhuaPlus,
                "https://manhuaplus.com",
                query,
            )
            .await
        }
    }
}

fn is_likely_side_work(title: &str, tags: &[String]) -> bool {
    let lower = title.to_ascii_lowercase();
    lower.contains("doujinshi")
        || lower.contains("anthology")
        || lower.contains("fan colored")
        || tags
            .iter()
            .any(|t| t.eq_ignore_ascii_case("doujinshi") || t.eq_ignore_ascii_case("anthology"))
}

fn merge_and_rank_comic_results(
    raw: Vec<ComicSeriesResult>,
    query: &str,
) -> Vec<ComicSeriesResult> {
    let mut merged: Vec<ComicSeriesResult> = Vec::new();
    // Separate Webtoon vertical-scroll editions from standard Manga/Comic editions so a
    // vertical re-cut with 200+ episodes never pollutes a 27-volume manga's chapters!
    let mut key_to_idx: HashMap<(String, bool), usize> = HashMap::new();

    for item in raw {
        let primary_key = canonical_comic_key(&item.title);
        if primary_key.is_empty() {
            continue;
        }
        let is_webtoon = item.media_type.eq_ignore_ascii_case("webtoon")
            || item
                .sources
                .iter()
                .any(|s| s.provider == HiddenComicProvider::Webtoons);

        let existing_idx = key_to_idx
            .get(&(primary_key.clone(), is_webtoon))
            .copied()
            .or_else(|| {
                item.alt_titles
                    .iter()
                    .map(|a| canonical_comic_key(a))
                    .find_map(|k| key_to_idx.get(&(k, is_webtoon)).copied())
            });

        if let Some(idx) = existing_idx {
            let dst = &mut merged[idx];
            if dst.author.is_empty() && !item.author.is_empty() {
                dst.author = item.author;
            }
            if dst.description.len() < item.description.len() {
                dst.description = item.description;
            }
            if dst.cover_url.is_none() && item.cover_url.is_some() {
                dst.cover_url = item.cover_url;
            }
            if dst.year.is_empty() && !item.year.is_empty() {
                dst.year = item.year;
            }
            if dst.status.is_empty() && !item.status.is_empty() {
                dst.status = item.status;
            }
            if dst.media_type.is_empty() && !item.media_type.is_empty() {
                dst.media_type = item.media_type;
            }
            if dst.tags.len() < item.tags.len() {
                for tag in &item.tags {
                    if !dst.tags.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
                        dst.tags.push(tag.clone());
                    }
                }
            }
            let incoming_better_md = item.mangadex_id.is_some()
                && (dst.mangadex_id.is_none()
                    || item.expected_volume_count.unwrap_or(0)
                        > dst.expected_volume_count.unwrap_or(0));
            if incoming_better_md && !is_likely_side_work(&item.title, &item.tags) {
                dst.mangadex_id = item.mangadex_id;
            }
            if let Some(ev) = item.expected_volume_count {
                dst.expected_volume_count = Some(dst.expected_volume_count.unwrap_or(0).max(ev));
            }
            for src in item.sources {
                if !dst
                    .sources
                    .iter()
                    .any(|s| s.provider == src.provider && s.series_id == src.series_id)
                {
                    dst.sources.push(src);
                }
            }
            dst.sources.sort_by_key(|s| s.provider.priority());
            for alt in item.alt_titles {
                let ak = canonical_comic_key(&alt);
                if !ak.is_empty() {
                    key_to_idx.entry((ak, is_webtoon)).or_insert(idx);
                }
            }
        } else {
            let idx = merged.len();
            key_to_idx.insert((primary_key, is_webtoon), idx);
            for alt in &item.alt_titles {
                let ak = canonical_comic_key(alt);
                if !ak.is_empty() {
                    key_to_idx.entry((ak, is_webtoon)).or_insert(idx);
                }
            }
            merged.push(item);
        }
    }

    let q_key = canonical_comic_key(query);
    let q_tokens: Vec<&str> = q_key.split_whitespace().collect();

    merged.sort_by(|a, b| {
        let score = |c: &ComicSeriesResult| -> (u32, u32, usize, u32) {
            let title_key = canonical_comic_key(&c.title);
            let exact = u32::from(title_key == q_key);
            let starts = u32::from(title_key.starts_with(&q_key));
            let overlap = q_tokens
                .iter()
                .filter(|&&tok| title_key.contains(tok))
                .count() as u32;
            let side_penalty = u32::from(!is_likely_side_work(&c.title, &c.tags));
            let has_meta = u32::from(!c.description.is_empty())
                + u32::from(!c.author.is_empty())
                + u32::from(c.cover_url.is_some());
            (
                exact * 10 + starts * 5 + overlap + side_penalty * 2,
                c.sources.len() as u32,
                usize::from(c.mangadex_id.is_some()),
                has_meta,
            )
        };
        score(b).cmp(&score(a)).then_with(|| a.title.cmp(&b.title))
    });

    merged.truncate(40);
    merged
}

fn pick_best_mangadex_match(
    target_title: &str,
    candidates: Vec<ComicSeriesResult>,
) -> Option<ComicSeriesResult> {
    let target_key = canonical_comic_key(target_title);
    let target_wants_side = is_likely_side_work(target_title, &[]);

    let mut matching: Vec<ComicSeriesResult> = candidates
        .into_iter()
        .filter(|m| {
            let exact = canonical_comic_key(&m.title) == target_key
                || m.alt_titles
                    .iter()
                    .any(|a| canonical_comic_key(a) == target_key);
            if !exact {
                return false;
            }
            target_wants_side || !is_likely_side_work(&m.title, &m.tags)
        })
        .collect();

    matching.sort_by(|a, b| {
        let a_vol = a.expected_volume_count.unwrap_or(0);
        let b_vol = b.expected_volume_count.unwrap_or(0);
        let a_exact_main = u8::from(canonical_comic_key(&a.title) == target_key);
        let b_exact_main = u8::from(canonical_comic_key(&b.title) == target_key);
        b_vol
            .cmp(&a_vol)
            .then_with(|| b_exact_main.cmp(&a_exact_main))
    });
    matching.into_iter().next()
}

/// Fetch complete series metadata, chapters across hidden providers (with transparent fallback),
/// official MangaDex volume mapping + official per-volume covers, and reintegrate chapters into
/// clean volumes — running all independent network branches concurrently from T=0 with a fast
/// grace window so lagging backup providers never stall series loading!
pub async fn load_comic_series_details(
    client: &Client,
    series: &ComicSeriesResult,
) -> Result<ComicSeriesDetails> {
    let mut enriched = series.clone();

    // Branch A (T=0): Enrich metadata from WeebCentral series page only if metadata is sparse.
    let wc_url_opt = enriched
        .sources
        .iter()
        .find(|s| s.provider == HiddenComicProvider::WeebCentral)
        .filter(|_| {
            enriched.description.is_empty()
                || enriched.author.is_empty()
                || enriched.tags.is_empty()
        })
        .map(|s| s.series_url.clone());
    let wc_meta_fut = async {
        let url = wc_url_opt?;
        tokio::time::timeout(
            Duration::from_secs(4),
            fetch_weebcentral_series_meta(client, &url),
        )
        .await
        .ok()
        .and_then(Result::ok)
    };

    // Branch B (T=0): Resolve MangaDex volume boundaries & official per-volume covers.
    let existing_md_id = enriched.mangadex_id.clone();
    let title_for_md = enriched.title.clone();
    let volume_meta_fut = async {
        let mut matched_meta: Option<ComicSeriesResult> = None;
        let md_id = if let Some(id) = existing_md_id {
            Some(id)
        } else if let Ok(Ok(md_matches)) = tokio::time::timeout(
            Duration::from_secs(4),
            search_mangadex(client, &title_for_md),
        )
        .await
            && let Some(matched) = pick_best_mangadex_match(&title_for_md, md_matches)
        {
            let id = matched.mangadex_id.clone();
            matched_meta = Some(matched);
            id
        } else {
            None
        };

        let Some(ref md_id) = md_id else {
            return (matched_meta, HashMap::new(), HashMap::new());
        };
        let (agg, covs) = tokio::join!(
            tokio::time::timeout(
                Duration::from_secs(6),
                fetch_mangadex_volume_map(client, md_id)
            ),
            tokio::time::timeout(
                Duration::from_secs(6),
                fetch_mangadex_volume_covers(client, md_id)
            ),
        );
        let vol_map = agg.ok().and_then(Result::ok).unwrap_or_default();
        let cover_map = covs.ok().and_then(Result::ok).unwrap_or_default();
        (matched_meta, vol_map, cover_map)
    };

    // Branch C (T=0): Fetch chapters from all attached hidden providers concurrently via JoinSet.
    // Wait until the highest-priority attached source finishes (or >= 20 chapters arrive from a
    // fast source) before starting a 2.0s grace timer so a 2-chapter DMCA stub never truncates
    // a flagship series while lagging backup mirrors still can't stall loading forever!
    let sources = enriched.sources.clone();
    let top_priority = sources
        .iter()
        .map(|s| s.provider.priority())
        .min()
        .unwrap_or(0);
    let chapters_fut = async {
        let mut set = tokio::task::JoinSet::new();
        for src in sources {
            let client = client.clone();
            let prio = src.provider.priority();
            set.spawn(async move {
                let res = tokio::time::timeout(
                    Duration::from_secs(8),
                    fetch_chapters_for_source(&client, &src),
                )
                .await;
                match res {
                    Ok(Ok(chs)) => (prio, chs),
                    _ => (prio, Vec::new()),
                }
            });
        }

        let mut collected: Vec<ComicChapter> = Vec::new();
        let mut grace_deadline: Option<tokio::time::Instant> = None;
        loop {
            if let Some(deadline) = grace_deadline {
                match tokio::time::timeout_at(deadline, set.join_next()).await {
                    Ok(Some(Ok((_, chs)))) if !chs.is_empty() => collected.extend(chs),
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(_) => {
                        set.abort_all();
                        break;
                    }
                }
            } else {
                match set.join_next().await {
                    Some(Ok((prio, chs))) if !chs.is_empty() => {
                        let substantial = chs.len() >= 20 || prio == top_priority;
                        collected.extend(chs);
                        if substantial {
                            grace_deadline =
                                Some(tokio::time::Instant::now() + Duration::from_millis(2000));
                        }
                    }
                    Some(_) => {}
                    None => break,
                }
            }
        }
        collected
    };

    let (wc_meta_opt, (md_matched_opt, mut md_volume_map, mut md_volume_covers), all_chapters) =
        tokio::join!(wc_meta_fut, volume_meta_fut, chapters_fut);

    if let Some(meta) = wc_meta_opt {
        if enriched.author.is_empty() && !meta.author.is_empty() {
            enriched.author = meta.author;
        }
        if enriched.description.is_empty() && !meta.description.is_empty() {
            enriched.description = meta.description;
        }
        if enriched.year.is_empty() && !meta.year.is_empty() {
            enriched.year = meta.year;
        }
        if enriched.status.is_empty() && !meta.status.is_empty() {
            enriched.status = meta.status;
        }
        if enriched.media_type.is_empty() && !meta.media_type.is_empty() {
            enriched.media_type = meta.media_type.clone();
            if matches!(
                meta.media_type.to_ascii_lowercase().as_str(),
                "manhwa" | "manhua" | "comic" | "oel" | "webtoon"
            ) {
                enriched.direction = "ltr".to_owned();
            }
        }
        if enriched.tags.is_empty() {
            enriched.tags = meta.tags;
        }
        if enriched.cover_url.is_none() && meta.cover_url.is_some() {
            enriched.cover_url = meta.cover_url;
        }
    }

    if let Some(matched) = md_matched_opt {
        enriched.mangadex_id = matched.mangadex_id;
        if enriched.expected_volume_count.is_none() {
            enriched.expected_volume_count = matched.expected_volume_count;
        }
        if enriched.description.is_empty() {
            enriched.description = matched.description;
        }
        if enriched.author.is_empty() {
            enriched.author = matched.author;
        }
        if enriched.cover_url.is_none() {
            enriched.cover_url = matched.cover_url;
        }
        if enriched.tags.is_empty() {
            enriched.tags = matched.tags;
        }
    }

    if all_chapters.is_empty() {
        bail!(
            "Couldn't find downloadable chapters for \"{}\".",
            enriched.title
        );
    }

    // If MangaDex cover list reveals more official volumes than `expected_volume_count` (e.g.
    // DMCA'd Shonen Jump titles whose `/aggregate` is sparse but `/cover` has all 30+ covers!),
    // use the highest official cover volume number as a volume-count hint!
    let max_cover_vol = md_volume_covers
        .keys()
        .filter_map(|v| v.split('.').next()?.parse::<u32>().ok())
        .max();
    if let Some(mcv) = max_cover_vol
        && mcv >= 2
    {
        enriched.expected_volume_count = Some(enriched.expected_volume_count.unwrap_or(0).max(mcv));
    }

    // Double-check: if the attached MangaDex ID had < 2 mapped volumes despite many chapters,
    // verify whether a higher-followed flagship MangaDex entry exists for the same title.
    let distinct_mapped_vols: HashSet<&String> = md_volume_map.values().collect();
    if distinct_mapped_vols.len() < 2
        && all_chapters.len() >= 15
        && let Ok(Ok(md_matches)) = tokio::time::timeout(
            Duration::from_secs(4),
            search_mangadex(client, &enriched.title),
        )
        .await
        && let Some(better) = pick_best_mangadex_match(&enriched.title, md_matches)
        && let Some(better_id) = better.mangadex_id
        && enriched.mangadex_id.as_deref() != Some(better_id.as_str())
    {
        let (agg, covs) = tokio::join!(
            tokio::time::timeout(
                Duration::from_secs(5),
                fetch_mangadex_volume_map(client, &better_id)
            ),
            tokio::time::timeout(
                Duration::from_secs(5),
                fetch_mangadex_volume_covers(client, &better_id)
            ),
        );
        if let Ok(Ok(new_map)) = agg
            && new_map.len() > md_volume_map.len()
        {
            md_volume_map = new_map;
            enriched.mangadex_id = Some(better_id);
            if let Some(ev) = better.expected_volume_count {
                enriched.expected_volume_count =
                    Some(enriched.expected_volume_count.unwrap_or(0).max(ev));
            }
        }
        if let Ok(Ok(new_covs)) = covs
            && new_covs.len() > md_volume_covers.len()
        {
            md_volume_covers = new_covs;
            if let Some(mcv) = md_volume_covers
                .keys()
                .filter_map(|v| v.split('.').next()?.parse::<u32>().ok())
                .max()
                && mcv >= 2
            {
                enriched.expected_volume_count =
                    Some(enriched.expected_volume_count.unwrap_or(0).max(mcv));
            }
        }
    }

    let volumes = reintegrate_chapters_into_volumes(
        &enriched.title,
        enriched.cover_url.as_deref(),
        all_chapters,
        &md_volume_map,
        &md_volume_covers,
        enriched.expected_volume_count,
    );
    let total_chapters = volumes.iter().map(|v| v.chapters.len()).sum();

    Ok(ComicSeriesDetails {
        series: enriched,
        volumes,
        total_chapters,
    })
}

async fn fetch_chapters_for_source(
    client: &Client,
    src: &HiddenComicSourceRef,
) -> Result<Vec<ComicChapter>> {
    match src.provider {
        HiddenComicProvider::WeebCentral => {
            fetch_weebcentral_chapters(client, &src.series_id).await
        }
        HiddenComicProvider::MangaDex => fetch_mangadex_chapters(client, &src.series_id).await,
        HiddenComicProvider::MangaPill => fetch_mangapill_chapters(client, &src.series_url).await,
        HiddenComicProvider::MangaKatana => {
            fetch_mangakatana_chapters(client, &src.series_url).await
        }
        HiddenComicProvider::TcbScans => fetch_tcbscans_chapters(client, &src.series_url).await,
        HiddenComicProvider::Webtoons => fetch_webtoons_chapters(client, &src.series_id).await,
        HiddenComicProvider::DynastyScans => {
            fetch_dynastyscans_chapters(client, &src.series_id).await
        }
        HiddenComicProvider::MangaRead => {
            fetch_madara_chapters(
                client,
                HiddenComicProvider::MangaRead,
                "https://www.mangaread.org",
                &src.series_url,
            )
            .await
        }
        HiddenComicProvider::ManhuaPlus => {
            fetch_madara_chapters(
                client,
                HiddenComicProvider::ManhuaPlus,
                "https://manhuaplus.com",
                &src.series_url,
            )
            .await
        }
    }
}

// ============================================================================
// Chapter Number Parsing & 3-Tier Volume Reintegration Engine
// ============================================================================

fn vol_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\bvol(?:ume)?\.?\s*(\d+(?:\.\d+)?)").expect("valid vol regex")
    })
}

fn leading_short_vol_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^\s*v\.?\s*(\d+(?:\.\d+)?)(?:\s|$|[:\-])").expect("valid short vol regex")
    })
}

fn chapter_num_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:\b(?:s?chapter|chap|ch|episode|ep|issue|no|number|#)\.?\s*)(\d+)(?:\.(\d+))?(?:([a-z])\b|-(\d+)\b|\s*part\s*(\d+))?",
        )
        .expect("valid chapter regex")
    })
}

fn bare_num_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^\s*(\d+)(?:\.(\d+))?(?:([a-z])\b|-(\d+)\b)?").expect("valid bare regex")
    })
}

fn any_num_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(\d+)(?:\.(\d+))?").expect("valid any num regex"))
}

fn paren_year_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\((?:19|20)\d{2}\)").expect("valid paren year regex"))
}

/// Parse a raw chapter label (e.g. `"Vol. 14 Ch. 125.5 - Omake"`, `"Group 2 Chapter 386"`,
/// `"Chapter 12a"`, `"Prologue"`, `"Extra 12.1"`) into `(Option<volume>, ChapterKey)`.
pub fn parse_chapter_label(
    raw_title: &str,
    explicit_chapter_str: Option<&str>,
    explicit_volume_str: Option<&str>,
    fallback_ordinal: usize,
) -> (Option<String>, ChapterKey) {
    let volume = explicit_volume_str
        .and_then(normalize_volume_str)
        .or_else(|| {
            vol_regex()
                .captures(raw_title)
                .or_else(|| leading_short_vol_regex().captures(raw_title))
                .and_then(|c| c.get(1))
                .and_then(|m| normalize_volume_str(m.as_str()))
        });

    let title_lower = raw_title.to_ascii_lowercase();
    let is_extra_word = title_lower.contains("omake")
        || title_lower.contains("extra")
        || title_lower.contains("special")
        || title_lower.contains("bonus")
        || title_lower.contains("interlude")
        || title_lower.contains("side story")
        || title_lower.contains("schapter");

    // 1. Explicit numeric chapter string from structured API (e.g. MangaDex `attributes.chapter`).
    if let Some(ch_str) = explicit_chapter_str
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Some(key) = parse_numeric_token(ch_str, is_extra_word)
    {
        return (volume, key);
    }

    // 2. Strip MangaPill-style leading "Group N " prefix so "Group 2 Chapter 386" parses 386, not 2!
    let cleaned_title = strip_group_prefix(raw_title);

    // 3. Explicit chapter keyword ("Chapter 125.5", "Ch. 125a", "Episode 12", "SChapter 1").
    if let Some(caps) = chapter_num_regex().captures(&cleaned_title) {
        let major: i64 = caps
            .get(1)
            .and_then(|m| m.as_str().parse().ok())
            .unwrap_or(fallback_ordinal as i64);
        let minor_milli = caps
            .get(2)
            .map(|m| parse_fractional_milli(m.as_str()))
            .unwrap_or(0);
        let sub_part = parse_sub_part(
            caps.get(3).map(|m| m.as_str()),
            caps.get(4).or_else(|| caps.get(5)).map(|m| m.as_str()),
        );
        return (
            volume,
            ChapterKey {
                major,
                minor_milli,
                sub_part,
                is_extra: is_extra_word || minor_milli > 0 || sub_part > 0,
            },
        );
    }

    // 4. Special named chapters without explicit numbers.
    if title_lower.contains("prologue") {
        return (
            volume,
            ChapterKey {
                major: 0,
                minor_milli: 0,
                sub_part: 0,
                is_extra: true,
            },
        );
    }
    if title_lower.contains("one-shot") || title_lower.contains("oneshot") {
        return (volume, ChapterKey::integer(1));
    }

    // 5. Bare leading number ("125.5 - Side Story") or any number after removing volume tag
    // and parenthesized 4-digit release years like "(2024)".
    let without_vol = vol_regex().replace_all(&cleaned_title, " ");
    let without_vol_and_year = paren_year_regex().replace_all(&without_vol, " ");
    if let Some(caps) = bare_num_regex().captures(&without_vol_and_year)
        && let Some(major) = caps.get(1).and_then(|m| m.as_str().parse::<i64>().ok())
    {
        let minor_milli = caps
            .get(2)
            .map(|m| parse_fractional_milli(m.as_str()))
            .unwrap_or(0);
        let sub_part = parse_sub_part(
            caps.get(3).map(|m| m.as_str()),
            caps.get(4).map(|m| m.as_str()),
        );
        return (
            volume,
            ChapterKey {
                major,
                minor_milli,
                sub_part,
                is_extra: is_extra_word || minor_milli > 0 || sub_part > 0,
            },
        );
    }
    if let Some(caps) = any_num_regex().captures(&without_vol_and_year)
        && let Some(major) = caps.get(1).and_then(|m| m.as_str().parse::<i64>().ok())
    {
        let minor_milli = caps
            .get(2)
            .map(|m| parse_fractional_milli(m.as_str()))
            .unwrap_or(0);
        return (
            volume,
            ChapterKey {
                major,
                minor_milli,
                sub_part: 0,
                is_extra: is_extra_word || minor_milli > 0,
            },
        );
    }

    (
        volume,
        ChapterKey {
            major: fallback_ordinal as i64,
            minor_milli: 0,
            sub_part: 0,
            is_extra: is_extra_word,
        },
    )
}

fn parse_numeric_token(token: &str, is_extra_word: bool) -> Option<ChapterKey> {
    let caps = bare_num_regex().captures(token.trim())?;
    let major: i64 = caps.get(1)?.as_str().parse().ok()?;
    let minor_milli = caps
        .get(2)
        .map(|m| parse_fractional_milli(m.as_str()))
        .unwrap_or(0);
    let sub_part = parse_sub_part(
        caps.get(3).map(|m| m.as_str()),
        caps.get(4).map(|m| m.as_str()),
    );
    Some(ChapterKey {
        major,
        minor_milli,
        sub_part,
        is_extra: is_extra_word || minor_milli > 0 || sub_part > 0,
    })
}

fn parse_fractional_milli(frac_digits: &str) -> u32 {
    let digits: String = frac_digits
        .chars()
        .filter(char::is_ascii_digit)
        .take(3)
        .collect();
    if digits.is_empty() {
        return 0;
    }
    let val: u32 = digits.parse().unwrap_or(0);
    match digits.len() {
        1 => val * 100,
        2 => val * 10,
        _ => val,
    }
}

fn parse_sub_part(letter: Option<&str>, num: Option<&str>) -> u16 {
    if let Some(l) = letter.and_then(|s| s.bytes().next()) {
        let lower = l.to_ascii_lowercase();
        if lower.is_ascii_lowercase() {
            return u16::from(lower - b'a' + 1);
        }
    }
    if let Some(n) = num.and_then(|s| s.parse::<u16>().ok()) {
        return n.min(26);
    }
    0
}

fn strip_group_prefix(raw: &str) -> String {
    static GROUP_RE: OnceLock<Regex> = OnceLock::new();
    let re = GROUP_RE.get_or_init(|| Regex::new(r"(?i)^\s*group\s+\d+\s+").expect("group regex"));
    re.replace(raw, "").into_owned()
}

fn normalize_volume_str(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") || trimmed == "0" {
        return None;
    }
    if let Ok(n) = trimmed.parse::<u32>() {
        return (n > 0).then(|| n.to_string());
    }
    if let Ok(f) = trimmed.parse::<f64>()
        && f > 0.0
    {
        if f.fract() == 0.0 {
            return Some(format!("{}", f as u32));
        }
        return Some(
            trimmed
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_owned(),
        );
    }
    None
}

fn parse_volume_sort_key(vol: &str) -> (u32, u32) {
    if let Some((a, b)) = vol.split_once('.') {
        (
            a.parse::<u32>().unwrap_or(u32::MAX),
            parse_fractional_milli(b),
        )
    } else {
        (vol.parse::<u32>().unwrap_or(u32::MAX), 0)
    }
}

/// Deduplicate raw chapters across hidden providers and reintegrate them into clean Kindle volumes!
///
/// Handles:
/// - Explicit volume tags & cross-referenced MangaDex official volume boundaries
/// - Fractional & extra chapters (`125.5`, `125a`/`125b`, `0.5`, omakes) glued into the right volume
/// - Duplicate scanlations across groups & providers (keeping alternates as download fallbacks!)
/// - Trailing uncollected chapters grouped cleanly into sequential volumes
/// - Volume-less series auto-grouped without ever splitting `.5` chapters from their integer chapter
pub fn reintegrate_chapters_into_volumes(
    series_title: &str,
    series_cover: Option<&str>,
    raw_chapters: Vec<ComicChapter>,
    mangadex_volume_map: &HashMap<String, String>,
    volume_covers: &HashMap<String, String>,
    expected_volume_count: Option<u32>,
) -> Vec<ComicVolume> {
    if raw_chapters.is_empty() {
        return Vec::new();
    }

    // Step 1: Group duplicate chapters by canonical identity `(major, minor_milli, sub_part, is_extra)`
    // so e.g. "Chapter 5" and "Chapter 5: Extra Effort" deduplicate into ONE chapter while keeping
    // distinct "Extra 5" / "Omake 5" specials separate from mainline Chapter 5.
    let mut by_key: BTreeMap<(i64, u32, u16, bool), Vec<ComicChapter>> = BTreeMap::new();
    for ch in raw_chapters {
        by_key
            .entry((
                ch.key.major,
                ch.key.minor_milli,
                ch.key.sub_part,
                ch.key.is_extra,
            ))
            .or_default()
            .push(ch);
    }

    let mut deduped: Vec<ComicChapter> = Vec::with_capacity(by_key.len());
    for (_, mut group) in by_key {
        // Carry forward any explicit volume tag known by any provider for this chapter.
        let shared_vol = group.iter().find_map(|c| c.explicit_volume.clone());

        group.sort_by(|a, b| {
            let a_group_junk = a.raw_title.to_ascii_lowercase().starts_with("group ");
            let b_group_junk = b.raw_title.to_ascii_lowercase().starts_with("group ");
            let a_en = a.language.is_empty() || a.language.eq_ignore_ascii_case("en");
            let b_en = b.language.is_empty() || b.language.eq_ignore_ascii_case("en");
            b_en.cmp(&a_en)
                .then_with(|| a.provider.priority().cmp(&b.provider.priority()))
                .then_with(|| a_group_junk.cmp(&b_group_junk))
                .then_with(|| b.page_count_hint.cmp(&a.page_count_hint))
        });

        let mut iter = group.into_iter();
        let Some(mut best) = iter.next() else {
            continue;
        };
        if best.explicit_volume.is_none() {
            best.explicit_volume = shared_vol;
        }
        // Cross-enrich with MangaDex official volume map (exact key "125.5" or major "125").
        if best.explicit_volume.is_none() {
            let exact_k = best.key.canonical_lookup_key();
            if let Some(v) = mangadex_volume_map.get(&exact_k) {
                best.explicit_volume = Some(v.clone());
            } else if best.key.is_fractional_or_extra()
                && let Some(v) = mangadex_volume_map.get(&best.key.major.to_string())
            {
                best.explicit_volume = Some(v.clone());
            }
        }
        for alt in iter {
            let entry = (alt.provider, alt.chapter_id, alt.chapter_url);
            if !best.fallback_sources.contains(&entry)
                && (alt.provider != best.provider || entry.1 != best.chapter_id)
            {
                best.fallback_sources.push(entry);
            }
        }
        deduped.push(best);
    }

    // Ensure strict reading order.
    deduped.sort_by(|a, b| a.key.cmp(&b.key));

    // Step 2: Check whether we have official/explicit volume assignments.
    let tagged_count = deduped
        .iter()
        .filter(|c| c.explicit_volume.is_some())
        .count();

    let distinct_major_count = |list: &[ComicChapter]| -> usize {
        let mut seen = HashSet::new();
        for c in list {
            seen.insert(c.key.major);
        }
        seen.len()
    };

    if tagged_count == 0 {
        let target_per_vol = match expected_volume_count {
            Some(exp) if exp >= 2 => {
                let majors = distinct_major_count(&deduped);
                if majors >= exp as usize {
                    ((majors as f32 / exp as f32).round() as usize).clamp(3, 14)
                } else {
                    DEFAULT_CHAPTERS_PER_VOLUME
                }
            }
            _ => DEFAULT_CHAPTERS_PER_VOLUME,
        };
        return chunk_into_auto_volumes(
            series_title,
            series_cover,
            deduped,
            1,
            target_per_vol,
            volume_covers,
        );
    }

    // Compute median chapters-per-official-volume so trailing uncollected volumes match the series's
    // real volume density (e.g. ~4 chapters/vol for monthly manga, ~10 for weekly manga).
    let mut official_counts: HashMap<String, usize> = HashMap::new();
    for ch in &deduped {
        if let Some(ref v) = ch.explicit_volume {
            *official_counts.entry(v.clone()).or_insert(0) += 1;
        }
    }
    let mut counts_vec: Vec<usize> = official_counts
        .values()
        .copied()
        .filter(|&n| n >= 2)
        .collect();
    counts_vec.sort_unstable();
    let typical_vol_size = if counts_vec.is_empty() {
        DEFAULT_CHAPTERS_PER_VOLUME
    } else {
        counts_vec[counts_vec.len() / 2].clamp(4, 12)
    };

    // Find highest official volume and the index of the last chapter that carries an official volume.
    let last_official_idx = deduped
        .iter()
        .rposition(|c| c.explicit_volume.is_some())
        .unwrap_or(0);
    let max_official_vol_num = deduped
        .iter()
        .filter_map(|c| c.explicit_volume.as_deref())
        .filter_map(|v| v.split('.').next()?.parse::<u32>().ok())
        .max()
        .unwrap_or(1);

    // Step 3: Assign interior untagged chapters (like Ch. 125.5 / omakes / prologues) to their
    // proper official volume, while collecting trailing uncollected chapters separately.
    let mut vol_buckets: BTreeMap<(u32, u32, String), Vec<ComicChapter>> = BTreeMap::new();
    let mut trailing_uncollected: Vec<ComicChapter> = Vec::new();

    for idx in 0..deduped.len() {
        if idx > last_official_idx {
            // If this is a fractional `.5`/extra attached to the very last official chapter
            // (e.g. Vol. 42 ends at Ch. 373, and Ch. 373.5 has volume=None), keep it in Vol. 42!
            let is_attached_extra = deduped[idx].key.is_fractional_or_extra()
                && deduped[idx].key.major == deduped[last_official_idx].key.major;
            if is_attached_extra
                && let Some(ref last_vol) = deduped[last_official_idx].explicit_volume
            {
                let sk = parse_volume_sort_key(last_vol);
                vol_buckets
                    .entry((sk.0, sk.1, last_vol.clone()))
                    .or_default()
                    .push(deduped[idx].clone());
            } else {
                trailing_uncollected.push(deduped[idx].clone());
            }
            continue;
        }

        let assigned_vol = if let Some(ref v) = deduped[idx].explicit_volume {
            v.clone()
        } else {
            let prev_vol = deduped[..idx]
                .iter()
                .rev()
                .find_map(|c| c.explicit_volume.clone());
            let next_vol = deduped[idx + 1..=last_official_idx]
                .iter()
                .find_map(|c| c.explicit_volume.clone());
            match (prev_vol, next_vol) {
                (Some(pv), Some(nv)) if pv == nv => pv,
                (Some(pv), Some(nv)) => {
                    // Fractional / extra chapter (e.g. 125.5 between Vol 14's 125 and Vol 15's 126)
                    // always stays with the preceding volume!
                    if deduped[idx].key.is_fractional_or_extra() {
                        pv
                    } else {
                        let pv_count = official_counts.get(&pv).copied().unwrap_or(0);
                        if pv_count < typical_vol_size {
                            *official_counts.entry(pv.clone()).or_insert(0) += 1;
                            pv
                        } else {
                            *official_counts.entry(nv.clone()).or_insert(0) += 1;
                            nv
                        }
                    }
                }
                (None, Some(nv)) => nv, // Prologue / Ch. 0 before Vol. 1 -> Vol. 1
                (Some(pv), None) => pv,
                (None, None) => "1".to_owned(),
            }
        };

        let sk = parse_volume_sort_key(&assigned_vol);
        vol_buckets
            .entry((sk.0, sk.1, assigned_vol))
            .or_default()
            .push(deduped[idx].clone());
    }

    let mut volumes: Vec<ComicVolume> = Vec::new();
    for ((_, _, vol_str), mut chapters) in vol_buckets {
        chapters.sort_by(|a, b| a.key.cmp(&b.key));
        let cover_url = volume_covers
            .get(&vol_str)
            .cloned()
            .or_else(|| series_cover.map(str::to_owned));
        volumes.push(build_comic_volume(
            series_title,
            vol_str,
            false,
            cover_url,
            chapters,
        ));
    }

    if !trailing_uncollected.is_empty() {
        let trailing_target = match expected_volume_count {
            Some(exp) if exp > max_official_vol_num + 1 => {
                let remaining_vols = (exp - max_official_vol_num) as usize;
                let trailing_majors = distinct_major_count(&trailing_uncollected);
                if trailing_majors >= remaining_vols {
                    ((trailing_majors as f32 / remaining_vols as f32).round() as usize).clamp(3, 14)
                } else {
                    typical_vol_size
                }
            }
            _ => typical_vol_size,
        };
        let extra_vols = chunk_into_auto_volumes(
            series_title,
            series_cover,
            trailing_uncollected,
            max_official_vol_num + 1,
            trailing_target,
            volume_covers,
        );
        volumes.extend(extra_vols);
    }

    volumes
}

/// Group chapters into balanced volumes while NEVER splitting fractional/extra chapters (like `10.5`)
/// away from their parent integer chapter (`10`).
fn chunk_into_auto_volumes(
    series_title: &str,
    series_cover: Option<&str>,
    chapters: Vec<ComicChapter>,
    start_vol: u32,
    chapters_per_vol: usize,
    volume_covers: &HashMap<String, String>,
) -> Vec<ComicVolume> {
    if chapters.is_empty() {
        return Vec::new();
    }
    // Single-chapter one-shot or short series <= target + 2 stays as a single clean volume.
    if start_vol == 1 && chapters.len() <= chapters_per_vol + 2 {
        let vol_str = "1".to_owned();
        let cover = volume_covers
            .get(&vol_str)
            .cloned()
            .or_else(|| series_cover.map(str::to_owned));
        let mut vol = build_comic_volume(series_title, vol_str, true, cover, chapters);
        if vol.chapters.len() == 1 {
            vol.title = series_title.to_owned();
        }
        return vec![vol];
    }

    // Group chapters by integer `major` bucket so `10`, `10.1`, `10.5`, `10a` stay atomically glued.
    let mut major_groups: Vec<Vec<ComicChapter>> = Vec::new();
    for ch in chapters {
        if let Some(last) = major_groups.last_mut()
            && last[0].key.major == ch.key.major
        {
            last.push(ch);
        } else {
            major_groups.push(vec![ch]);
        }
    }

    let mut volumes = Vec::new();
    let mut cur_vol_num = start_vol;
    let mut cur_chapters: Vec<ComicChapter> = Vec::new();
    let mut cur_major_count = 0usize;

    for (g_idx, grp) in major_groups.iter().enumerate() {
        let remaining_groups = major_groups.len() - g_idx;
        cur_chapters.extend(grp.iter().cloned());
        cur_major_count += 1;

        // Avoid leaving a tiny 1–2 chapter orphan volume at the very end by folding it into the
        // current volume when close to the boundary.
        let should_flush = cur_major_count >= chapters_per_vol && remaining_groups > 3;
        if should_flush {
            let vol_str = cur_vol_num.to_string();
            let cover = volume_covers
                .get(&vol_str)
                .cloned()
                .or_else(|| series_cover.map(str::to_owned));
            volumes.push(build_comic_volume(
                series_title,
                vol_str,
                true,
                cover,
                std::mem::take(&mut cur_chapters),
            ));
            cur_vol_num += 1;
            cur_major_count = 0;
        }
    }

    if !cur_chapters.is_empty() {
        let vol_str = cur_vol_num.to_string();
        let cover = volume_covers
            .get(&vol_str)
            .cloned()
            .or_else(|| series_cover.map(str::to_owned));
        volumes.push(build_comic_volume(
            series_title,
            vol_str,
            true,
            cover,
            cur_chapters,
        ));
    }

    volumes
}

fn build_comic_volume(
    series_title: &str,
    volume_number: String,
    is_estimated: bool,
    cover_url: Option<String>,
    chapters: Vec<ComicChapter>,
) -> ComicVolume {
    let title = format!("{} Vol. {}", series_title.trim(), volume_number);
    let chapter_range_label = format_chapter_range_label(&chapters);
    ComicVolume {
        volume_number,
        title,
        chapter_range_label,
        is_estimated,
        cover_url,
        chapters,
    }
}

fn format_chapter_range_label(chapters: &[ComicChapter]) -> String {
    if chapters.is_empty() {
        return "0 chapters".to_owned();
    }
    let first = chapters.first().unwrap().key.display_number();
    let last = chapters.last().unwrap().key.display_number();
    let extra_count = chapters
        .iter()
        .filter(|c| c.key.is_fractional_or_extra())
        .count();
    let range = if chapters.len() == 1 || first == last {
        format!("Ch. {first}")
    } else {
        format!("Ch. {first}–{last}")
    };
    let count_word = if chapters.len() == 1 {
        "1 chapter".to_owned()
    } else if extra_count > 0 {
        format!(
            "{} chapters · incl. {extra_count} extra{}",
            chapters.len(),
            if extra_count == 1 { "" } else { "s" }
        )
    } else {
        format!("{} chapters", chapters.len())
    };
    format!("{range} · {count_word}")
}

// ============================================================================
// Hidden Provider 1: MangaDex (`https://api.mangadex.org`)
// ============================================================================

async fn search_mangadex(client: &Client, query: &str) -> Result<Vec<ComicSeriesResult>> {
    let mut url = Url::parse("https://api.mangadex.org/manga")?;
    url.query_pairs_mut()
        .append_pair("title", query)
        .append_pair("limit", "16")
        .append_pair("includes[]", "cover_art")
        .append_pair("includes[]", "author")
        .append_pair("includes[]", "artist")
        .append_pair("order[followedCount]", "desc");

    let resp = client
        .get(url)
        .header(USER_AGENT, MANGADEX_USER_AGENT)
        .header(ACCEPT, "application/json")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("MangaDex search HTTP {}", resp.status());
    }
    let json: serde_json::Value = resp.json().await?;
    let Some(items) = json.get("data").and_then(serde_json::Value::as_array) else {
        return Ok(Vec::new());
    };

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(id) = item.get("id").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let attrs = item.get("attributes").unwrap_or(&serde_json::Value::Null);
        let title_map = attrs.get("title").and_then(serde_json::Value::as_object);
        let title = pick_md_localized(title_map, &["en", "ja-ro", "en-us"]);
        if title.is_empty() {
            continue;
        }
        let mut alt_titles = Vec::new();
        if let Some(alts) = attrs.get("altTitles").and_then(serde_json::Value::as_array) {
            for a in alts {
                if let Some(obj) = a.as_object() {
                    for k in ["en", "ja-ro", "en-us"] {
                        if let Some(t) = obj.get(k).and_then(serde_json::Value::as_str) {
                            let clean = t.trim();
                            if !clean.is_empty() && !alt_titles.iter().any(|x| x == clean) {
                                alt_titles.push(clean.to_owned());
                            }
                        }
                    }
                }
            }
        }

        let desc_map = attrs
            .get("description")
            .and_then(serde_json::Value::as_object);
        let description = pick_md_localized(desc_map, &["en", "en-us"]);
        let year = attrs
            .get("year")
            .and_then(serde_json::Value::as_i64)
            .filter(|&y| y > 0)
            .map(|y| y.to_string())
            .unwrap_or_default();
        let expected_volume_count = attrs
            .get("lastVolume")
            .and_then(serde_json::Value::as_str)
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|&v| v > 0);
        let status = attrs
            .get("status")
            .and_then(serde_json::Value::as_str)
            .map(capitalize_word)
            .unwrap_or_default();
        let orig_lang = attrs
            .get("originalLanguage")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("ja");
        let (media_type, direction) = match orig_lang {
            "ko" => ("Manhwa".to_owned(), "ltr".to_owned()),
            "zh" | "zh-hk" => ("Manhua".to_owned(), "ltr".to_owned()),
            "en" => ("Comic".to_owned(), "ltr".to_owned()),
            _ => ("Manga".to_owned(), "rtl".to_owned()),
        };

        let mut tags = Vec::new();
        if let Some(tag_arr) = attrs.get("tags").and_then(serde_json::Value::as_array) {
            for t in tag_arr {
                let name = pick_md_localized(
                    t.get("attributes")
                        .and_then(|a| a.get("name"))
                        .and_then(serde_json::Value::as_object),
                    &["en"],
                );
                if !name.is_empty() && !tags.iter().any(|x: &String| x.eq_ignore_ascii_case(&name))
                {
                    tags.push(name);
                }
            }
        }
        tags.truncate(8);

        let mut authors = Vec::new();
        let mut cover_url = None;
        if let Some(rels) = item
            .get("relationships")
            .and_then(serde_json::Value::as_array)
        {
            for rel in rels {
                let kind = rel
                    .get("type")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                if (kind == "author" || kind == "artist")
                    && let Some(name) = rel
                        .get("attributes")
                        .and_then(|a| a.get("name"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    && !authors
                        .iter()
                        .any(|a: &String| a.eq_ignore_ascii_case(name))
                {
                    authors.push(name.to_owned());
                } else if kind == "cover_art"
                    && cover_url.is_none()
                    && let Some(fname) = rel
                        .get("attributes")
                        .and_then(|a| a.get("fileName"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains(".."))
                {
                    cover_url = Some(format!(
                        "https://uploads.mangadex.org/covers/{id}/{fname}.512.jpg"
                    ));
                }
            }
        }

        out.push(ComicSeriesResult {
            id: format!("comic:{id}"),
            title,
            alt_titles,
            author: authors.join("; "),
            description,
            cover_url,
            year,
            status,
            media_type,
            direction,
            language: "en".to_owned(),
            tags,
            sources: vec![HiddenComicSourceRef {
                provider: HiddenComicProvider::MangaDex,
                series_id: id.to_owned(),
                series_url: format!("https://mangadex.org/title/{id}"),
            }],
            mangadex_id: Some(id.to_owned()),
            expected_volume_count,
        });
    }
    Ok(out)
}

async fn fetch_mangadex_chapters(client: &Client, manga_id: &str) -> Result<Vec<ComicChapter>> {
    let mut chapters = fetch_mangadex_chapters_for_lang(client, manga_id, Some("en")).await?;
    if chapters.is_empty() {
        chapters = fetch_mangadex_chapters_for_lang(client, manga_id, None).await?;
    }
    Ok(chapters)
}

async fn fetch_mangadex_chapters_for_lang(
    client: &Client,
    manga_id: &str,
    lang: Option<&str>,
) -> Result<Vec<ComicChapter>> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    const LIMIT: usize = 500;

    for _page in 0..8 {
        let mut url = Url::parse(&format!("https://api.mangadex.org/manga/{manga_id}/feed"))?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("limit", &LIMIT.to_string())
                .append_pair("offset", &offset.to_string())
                .append_pair("order[chapter]", "asc")
                .append_pair("includeExternalUrl", "0")
                .append_pair("contentRating[]", "safe")
                .append_pair("contentRating[]", "suggestive")
                .append_pair("contentRating[]", "erotica")
                .append_pair("contentRating[]", "pornographic");
            if let Some(l) = lang {
                qp.append_pair("translatedLanguage[]", l);
            }
        }
        let resp = client
            .get(url)
            .header(USER_AGENT, MANGADEX_USER_AGENT)
            .header(ACCEPT, "application/json")
            .send()
            .await?;
        if !resp.status().is_success() {
            break;
        }
        let json: serde_json::Value = resp.json().await?;
        let Some(arr) = json.get("data").and_then(serde_json::Value::as_array) else {
            break;
        };
        let batch_len = arr.len();
        for (idx, item) in arr.iter().enumerate() {
            let Some(ch_id) = item.get("id").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let attrs = item.get("attributes").unwrap_or(&serde_json::Value::Null);
            let pages = attrs
                .get("pages")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0) as usize;
            let has_external = attrs
                .get("externalUrl")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if pages == 0 || has_external {
                continue;
            }
            let vol_str = attrs.get("volume").and_then(serde_json::Value::as_str);
            let ch_str = attrs.get("chapter").and_then(serde_json::Value::as_str);
            let title_str = attrs
                .get("title")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let ch_lang = attrs
                .get("translatedLanguage")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("en")
                .to_owned();

            let raw_title = match (ch_str.filter(|s| !s.is_empty()), title_str.is_empty()) {
                (Some(c), false) => format!("Ch. {c} - {title_str}"),
                (Some(c), true) => format!("Ch. {c}"),
                (None, false) => title_str.to_owned(),
                (None, true) => format!("Chapter {}", offset + idx + 1),
            };
            let (explicit_volume, key) =
                parse_chapter_label(&raw_title, ch_str, vol_str, offset + idx + 1);
            let display_title = if title_str.is_empty() {
                format!("Ch. {}", key.display_number())
            } else {
                format!("Ch. {} - {title_str}", key.display_number())
            };

            out.push(ComicChapter {
                provider: HiddenComicProvider::MangaDex,
                chapter_id: ch_id.to_owned(),
                chapter_url: format!("https://mangadex.org/chapter/{ch_id}"),
                raw_title,
                display_title,
                key,
                explicit_volume,
                language: ch_lang,
                page_count_hint: pages,
                fallback_sources: Vec::new(),
            });
        }

        let total = json
            .get("total")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as usize;
        offset += batch_len;
        if batch_len < LIMIT || offset >= total {
            break;
        }
    }

    Ok(out)
}

async fn fetch_mangadex_volume_map(
    client: &Client,
    manga_id: &str,
) -> Result<HashMap<String, String>> {
    // Query English AND all-language aggregates concurrently so DMCA'd Shonen Jump / Viz titles
    // (where English is sparse but Japanese/other editions carry official tankobon volume
    // boundaries) resolve in ONE round-trip instead of two serial round-trips!
    let (en_res, all_res) = tokio::join!(
        fetch_mangadex_volume_map_for_lang(client, manga_id, Some("en")),
        fetch_mangadex_volume_map_for_lang(client, manga_id, None),
    );
    let mut map = en_res.unwrap_or_default();
    if let Ok(all_lang_map) = all_res {
        for (ch, vol) in all_lang_map {
            map.entry(ch).or_insert(vol);
        }
    }
    Ok(map)
}

async fn fetch_mangadex_volume_map_for_lang(
    client: &Client,
    manga_id: &str,
    lang: Option<&str>,
) -> Result<HashMap<String, String>> {
    let mut url = Url::parse(&format!(
        "https://api.mangadex.org/manga/{manga_id}/aggregate"
    ))?;
    if let Some(l) = lang {
        url.query_pairs_mut().append_pair("translatedLanguage[]", l);
    }

    let resp = client
        .get(url)
        .header(USER_AGENT, MANGADEX_USER_AGENT)
        .header(ACCEPT, "application/json")
        .send()
        .await?;
    if !resp.status().is_success() {
        return Ok(HashMap::new());
    }
    let json: serde_json::Value = resp.json().await?;
    let mut map = HashMap::new();
    let Some(vols) = json.get("volumes").and_then(serde_json::Value::as_object) else {
        return Ok(map);
    };

    for (vol_key, vol_obj) in vols {
        let Some(norm_vol) = normalize_volume_str(vol_key) else {
            continue;
        };
        let Some(chapters) = vol_obj
            .get("chapters")
            .and_then(serde_json::Value::as_object)
        else {
            continue;
        };
        for ch_key in chapters.keys() {
            if let Some(parsed) = parse_numeric_token(ch_key, false) {
                map.entry(parsed.canonical_lookup_key())
                    .or_insert_with(|| norm_vol.clone());
            }
        }
    }
    Ok(map)
}

async fn fetch_mangadex_volume_covers(
    client: &Client,
    manga_id: &str,
) -> Result<HashMap<String, String>> {
    const LIMIT: usize = 100;
    const MAX_PAGES: usize = 5;
    let mut ranked: HashMap<String, (u8, String)> = HashMap::new();
    let mut offset = 0usize;

    for _ in 0..MAX_PAGES {
        let mut url = Url::parse("https://api.mangadex.org/cover")?;
        url.query_pairs_mut()
            .append_pair("manga[]", manga_id)
            .append_pair("limit", &LIMIT.to_string())
            .append_pair("offset", &offset.to_string())
            .append_pair("order[volume]", "asc");

        let resp = client
            .get(url)
            .header(USER_AGENT, MANGADEX_USER_AGENT)
            .header(ACCEPT, "application/json")
            .send()
            .await?;
        if !resp.status().is_success() {
            break;
        }
        let json: serde_json::Value = resp.json().await?;
        let Some(data) = json.get("data").and_then(serde_json::Value::as_array) else {
            break;
        };
        let batch_len = data.len();
        if batch_len == 0 {
            break;
        }

        for item in data {
            let attrs = item.get("attributes").unwrap_or(&serde_json::Value::Null);
            let Some(vol) = attrs
                .get("volume")
                .and_then(serde_json::Value::as_str)
                .and_then(normalize_volume_str)
            else {
                continue;
            };
            let Some(fname) = attrs
                .get("fileName")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains(".."))
            else {
                continue;
            };
            let locale = attrs
                .get("locale")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let rank = match locale {
                "en" => 0,
                "ja" => 1,
                _ => 2,
            };
            let cover_url =
                format!("https://uploads.mangadex.org/covers/{manga_id}/{fname}.512.jpg");
            ranked
                .entry(vol)
                .and_modify(|cur| {
                    if rank < cur.0 {
                        *cur = (rank, cover_url.clone());
                    }
                })
                .or_insert((rank, cover_url));
        }

        let total = json
            .get("total")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as usize;
        offset += batch_len;
        if batch_len < LIMIT || offset >= total {
            break;
        }
    }

    Ok(ranked.into_iter().map(|(k, (_, v))| (k, v)).collect())
}

async fn fetch_mangadex_chapter_pages(client: &Client, chapter_id: &str) -> Result<Vec<String>> {
    let url = format!("https://api.mangadex.org/at-home/server/{chapter_id}");
    let resp = client
        .get(&url)
        .header(USER_AGENT, MANGADEX_USER_AGENT)
        .header(ACCEPT, "application/json")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Page server returned HTTP {}", resp.status());
    }
    let json: serde_json::Value = resp.json().await?;
    let base_url = json
        .get("baseUrl")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("Missing page server baseUrl"))?
        .trim_end_matches('/');
    let ch = json
        .get("chapter")
        .ok_or_else(|| anyhow::anyhow!("Missing chapter image manifest"))?;
    let hash = ch
        .get("hash")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("Missing chapter hash"))?;

    let (mode, files) = if let Some(arr) = ch
        .get("data")
        .and_then(serde_json::Value::as_array)
        .filter(|a| !a.is_empty())
    {
        ("data", arr)
    } else if let Some(arr) = ch
        .get("dataSaver")
        .and_then(serde_json::Value::as_array)
        .filter(|a| !a.is_empty())
    {
        ("data-saver", arr)
    } else {
        bail!("Chapter contains no downloadable images.");
    };

    let urls: Vec<String> = files
        .iter()
        .filter_map(|v| v.as_str())
        .map(|f| format!("{base_url}/{mode}/{hash}/{f}"))
        .collect();
    Ok(urls)
}

fn pick_md_localized(
    map: Option<&serde_json::Map<String, serde_json::Value>>,
    preferred: &[&str],
) -> String {
    let Some(map) = map else {
        return String::new();
    };
    for &k in preferred {
        if let Some(s) = map.get(k).and_then(serde_json::Value::as_str) {
            let clean = s.trim();
            if !clean.is_empty() {
                return clean.to_owned();
            }
        }
    }
    for v in map.values() {
        if let Some(s) = v.as_str() {
            let clean = s.trim();
            if !clean.is_empty() {
                return clean.to_owned();
            }
        }
    }
    String::new()
}

// ============================================================================
// Hidden Provider 2: WeebCentral (`https://weebcentral.com`)
// ============================================================================

async fn search_weebcentral(client: &Client, query: &str) -> Result<Vec<ComicSeriesResult>> {
    let mut url = Url::parse("https://weebcentral.com/search/data")?;
    url.query_pairs_mut()
        .append_pair("text", query)
        .append_pair("display_mode", "Full Display")
        .append_pair("limit", "20");

    let resp = client.get(url).send().await?;
    if !resp.status().is_success() {
        bail!("WeebCentral search HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    Ok(parse_weebcentral_search_html(&html))
}

fn parse_weebcentral_search_html(html: &str) -> Vec<ComicSeriesResult> {
    let dom = parse_html_dom(html);
    let mut articles = Vec::new();
    collect_elements_by_tag(&dom.document, "article", &mut articles);

    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();

    for art in articles {
        let mut links = Vec::new();
        collect_elements_by_tag(&art, "a", &mut links);
        let Some(series_href) = links
            .iter()
            .filter_map(|a| element_attr(a, "href"))
            .find(|h| h.contains("/series/"))
        else {
            continue;
        };

        let Some(series_id) = extract_weebcentral_series_id(&series_href) else {
            continue;
        };
        if !seen_ids.insert(series_id.clone()) {
            continue;
        }
        let series_url = if series_href.starts_with("http") {
            series_href
        } else {
            format!("https://weebcentral.com{series_href}")
        };

        // Title from link text (longest non-empty text among /series/ links) or img alt.
        let mut title = links
            .iter()
            .filter(|a| element_attr(a, "href").is_some_and(|h| h.contains("/series/")))
            .map(collect_text)
            .map(|t| collapse_ws(&t))
            .find(|t| !t.is_empty() && !t.eq_ignore_ascii_case("official"))
            .unwrap_or_default();

        let mut imgs = Vec::new();
        collect_elements_by_tag(&art, "img", &mut imgs);
        let cover_url = imgs
            .iter()
            .filter_map(|img| {
                let src = element_attr(img, "src")?;
                if src.contains("/cover/") || src.starts_with("http") {
                    Some(src)
                } else {
                    None
                }
            })
            .next();

        if title.is_empty() {
            title = imgs
                .iter()
                .filter_map(|img| element_attr(img, "alt"))
                .map(|alt| alt.trim_end_matches(" cover").trim().to_owned())
                .find(|s| !s.is_empty())
                .unwrap_or_default();
        }
        if title.is_empty() {
            continue;
        }

        let full_text = collapse_ws(&collect_text(&art));
        let (media_type, direction) = if full_text.contains("Manhwa") {
            ("Manhwa".to_owned(), "ltr".to_owned())
        } else if full_text.contains("Manhua") {
            ("Manhua".to_owned(), "ltr".to_owned())
        } else if full_text.contains("OEL") {
            ("Comic".to_owned(), "ltr".to_owned())
        } else {
            ("Manga".to_owned(), "rtl".to_owned())
        };

        let status = if full_text.contains("Complete") {
            "Completed".to_owned()
        } else if full_text.contains("Ongoing") {
            "Ongoing".to_owned()
        } else if full_text.contains("Hiatus") {
            "Hiatus".to_owned()
        } else {
            String::new()
        };

        let mut author = String::new();
        for a in &links {
            if let Some(href) = element_attr(a, "href")
                && href.contains("author=")
            {
                let name = collapse_ws(&collect_text(a));
                if !name.is_empty() {
                    if !author.is_empty() {
                        author.push_str("; ");
                    }
                    author.push_str(&name);
                }
            }
        }

        out.push(ComicSeriesResult {
            id: format!("comic:wc:{series_id}"),
            title,
            alt_titles: Vec::new(),
            author,
            description: String::new(),
            cover_url,
            year: String::new(),
            status,
            media_type,
            direction,
            language: "en".to_owned(),
            tags: Vec::new(),
            sources: vec![HiddenComicSourceRef {
                provider: HiddenComicProvider::WeebCentral,
                series_id,
                series_url,
            }],
            mangadex_id: None,
            expected_volume_count: None,
        });
    }
    out
}

fn extract_weebcentral_series_id(href: &str) -> Option<String> {
    let idx = href.find("/series/")?;
    let rest = &href[idx + "/series/".len()..];
    let id = rest.split('/').next()?.trim();
    (!id.is_empty()).then(|| id.to_owned())
}

#[derive(Default)]
struct WeebCentralMeta {
    author: String,
    description: String,
    year: String,
    status: String,
    media_type: String,
    tags: Vec<String>,
    cover_url: Option<String>,
}

async fn fetch_weebcentral_series_meta(
    client: &Client,
    series_url: &str,
) -> Result<WeebCentralMeta> {
    let resp = client.get(series_url).send().await?;
    if !resp.status().is_success() {
        bail!("WeebCentral series HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    let dom = parse_html_dom(&html);
    let mut meta = WeebCentralMeta::default();

    let mut lis = Vec::new();
    collect_elements_by_tag(&dom.document, "li", &mut lis);
    for li in lis {
        let mut strongs = Vec::new();
        collect_elements_by_tag(&li, "strong", &mut strongs);
        let label = strongs
            .first()
            .map(|s| collapse_ws(&collect_text(s)).to_ascii_lowercase())
            .unwrap_or_default();
        if label.starts_with("author") {
            let mut links = Vec::new();
            collect_elements_by_tag(&li, "a", &mut links);
            let names: Vec<String> = links
                .iter()
                .map(|a| collapse_ws(&collect_text(a)))
                .filter(|s| !s.is_empty())
                .collect();
            if !names.is_empty() {
                meta.author = names.join("; ");
            }
        } else if label.starts_with("tag") {
            let mut links = Vec::new();
            collect_elements_by_tag(&li, "a", &mut links);
            meta.tags = links
                .iter()
                .map(|a| collapse_ws(&collect_text(a)))
                .filter(|s| !s.is_empty())
                .take(8)
                .collect();
        } else if label.starts_with("type") {
            let mut links = Vec::new();
            collect_elements_by_tag(&li, "a", &mut links);
            if let Some(t) = links.first().map(|a| collapse_ws(&collect_text(a))) {
                meta.media_type = t;
            }
        } else if label.starts_with("status") {
            let mut links = Vec::new();
            collect_elements_by_tag(&li, "a", &mut links);
            if let Some(s) = links.first().map(|a| collapse_ws(&collect_text(a))) {
                meta.status = s;
            }
        } else if label.starts_with("released") {
            let text = collapse_ws(&collect_text(&li));
            if let Some(y) = text
                .split_whitespace()
                .find(|w| w.len() == 4 && w.chars().all(|c| c.is_ascii_digit()))
            {
                meta.year = y.to_owned();
            }
        } else if label.starts_with("description") {
            let mut ps = Vec::new();
            collect_elements_by_tag(&li, "p", &mut ps);
            if let Some(p) = ps.first() {
                meta.description = collapse_ws(&collect_text(p));
            }
        }
    }

    if meta.description.is_empty() {
        let mut metas = Vec::new();
        collect_elements_by_tag(&dom.document, "meta", &mut metas);
        for m in metas {
            let is_desc = element_attr(&m, "property").as_deref() == Some("og:description")
                || element_attr(&m, "name").as_deref() == Some("description");
            if is_desc && let Some(content) = element_attr(&m, "content") {
                let clean = collapse_ws(&content);
                if clean.len() > 20 {
                    meta.description = clean;
                    break;
                }
            }
        }
    }

    Ok(meta)
}

async fn fetch_weebcentral_chapters(client: &Client, series_id: &str) -> Result<Vec<ComicChapter>> {
    let url = format!("https://weebcentral.com/series/{series_id}/full-chapter-list");
    let resp = client.get(&url).send().await?;
    if !resp.status().is_success() {
        bail!("WeebCentral chapter list HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    Ok(parse_weebcentral_chapters_html(&html))
}

fn parse_weebcentral_chapters_html(html: &str) -> Vec<ComicChapter> {
    let dom = parse_html_dom(html);
    let mut links = Vec::new();
    collect_elements_by_tag(&dom.document, "a", &mut links);

    let mut raw_list: Vec<(String, String, String)> = Vec::new();
    let mut seen = HashSet::new();
    for a in links {
        let Some(href) = element_attr(&a, "href") else {
            continue;
        };
        if !href.contains("/chapters/") {
            continue;
        }
        let ch_id = href
            .split("/chapters/")
            .nth(1)
            .unwrap_or("")
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("")
            .trim()
            .to_owned();
        if ch_id.is_empty() || !seen.insert(ch_id.clone()) {
            continue;
        }
        let mut spans = Vec::new();
        collect_elements_by_tag(&a, "span", &mut spans);
        let label = spans
            .iter()
            .map(|s| collapse_ws(&collect_text(s)))
            .find(|t| {
                !t.is_empty() && !t.eq_ignore_ascii_case("last read") && !t.contains("Last Read")
            })
            .unwrap_or_else(|| collapse_ws(&collect_text(&a)));
        let ch_url = if href.starts_with("http") {
            href
        } else {
            format!("https://weebcentral.com{href}")
        };
        raw_list.push((ch_id, ch_url, label));
    }

    // WeebCentral lists newest chapters first; reverse so fallback ordinals match reading order.
    raw_list.reverse();
    raw_list
        .into_iter()
        .enumerate()
        .map(|(idx, (ch_id, ch_url, label))| {
            let (explicit_volume, key) = parse_chapter_label(&label, None, None, idx + 1);
            let display_title = if label.is_empty() {
                format!("Ch. {}", key.display_number())
            } else {
                label.clone()
            };
            ComicChapter {
                provider: HiddenComicProvider::WeebCentral,
                chapter_id: ch_id,
                chapter_url: ch_url,
                raw_title: label,
                display_title,
                key,
                explicit_volume,
                language: "en".to_owned(),
                page_count_hint: 0,
                fallback_sources: Vec::new(),
            }
        })
        .collect()
}

async fn fetch_weebcentral_chapter_pages(client: &Client, chapter_id: &str) -> Result<Vec<String>> {
    let url = format!(
        "https://weebcentral.com/chapters/{chapter_id}/images?is_prev=False&current_page=1&reading_style=long_strip"
    );
    let resp = client
        .get(&url)
        .header(
            REFERER,
            format!("https://weebcentral.com/chapters/{chapter_id}"),
        )
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("WeebCentral images HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    let dom = parse_html_dom(&html);
    let mut imgs = Vec::new();
    collect_elements_by_tag(&dom.document, "img", &mut imgs);
    let urls: Vec<String> = imgs
        .into_iter()
        .filter_map(|img| {
            let src = element_attr(&img, "src")?;
            if src.contains("/static/images/") || src.trim().is_empty() {
                return None;
            }
            Some(if src.starts_with("http") {
                src
            } else {
                format!("https://weebcentral.com{src}")
            })
        })
        .collect();
    if urls.is_empty() {
        bail!("No page images found for chapter.");
    }
    Ok(urls)
}

// ============================================================================
// Hidden Provider 3: MangaPill (`https://mangapill.com`)
// ============================================================================

async fn search_mangapill(client: &Client, query: &str) -> Result<Vec<ComicSeriesResult>> {
    let mut url = Url::parse("https://mangapill.com/search")?;
    url.query_pairs_mut().append_pair("q", query);
    let resp = client
        .get(url)
        .header(REFERER, "https://mangapill.com/")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("MangaPill search HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    Ok(parse_mangapill_search_html(&html))
}

fn parse_mangapill_search_html(html: &str) -> Vec<ComicSeriesResult> {
    let dom = parse_html_dom(html);
    let mut links = Vec::new();
    collect_elements_by_tag(&dom.document, "a", &mut links);

    let mut by_path: HashMap<String, (String, Option<String>)> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    for a in links {
        let Some(href) = element_attr(&a, "href") else {
            continue;
        };
        if !href.starts_with("/manga/") {
            continue;
        }
        let mut imgs = Vec::new();
        collect_elements_by_tag(&a, "img", &mut imgs);
        let img_cover = imgs
            .first()
            .and_then(|img| element_attr(img, "data-src").or_else(|| element_attr(img, "src")));
        let text_title = collapse_ws(&collect_text(&a));

        let entry = by_path.entry(href.clone()).or_insert_with(|| {
            order.push(href.clone());
            (String::new(), None)
        });
        if entry.0.is_empty() && !text_title.is_empty() {
            entry.0 = text_title;
        }
        if entry.1.is_none() && img_cover.is_some() {
            entry.1 = img_cover;
        }
    }

    order
        .into_iter()
        .filter_map(|path| {
            let (title, cover_url) = by_path.remove(&path)?;
            if title.is_empty() {
                return None;
            }
            Some(ComicSeriesResult {
                id: format!("comic:mp:{path}"),
                title,
                alt_titles: Vec::new(),
                author: String::new(),
                description: String::new(),
                cover_url,
                year: String::new(),
                status: String::new(),
                media_type: "Manga".to_owned(),
                direction: "rtl".to_owned(),
                language: "en".to_owned(),
                tags: Vec::new(),
                sources: vec![HiddenComicSourceRef {
                    provider: HiddenComicProvider::MangaPill,
                    series_id: path.clone(),
                    series_url: format!("https://mangapill.com{path}"),
                }],
                mangadex_id: None,
                expected_volume_count: None,
            })
        })
        .take(18)
        .collect()
}

async fn fetch_mangapill_chapters(client: &Client, series_url: &str) -> Result<Vec<ComicChapter>> {
    let resp = client
        .get(series_url)
        .header(REFERER, "https://mangapill.com/")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("MangaPill series HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    let dom = parse_html_dom(&html);
    let mut links = Vec::new();
    collect_elements_by_tag(&dom.document, "a", &mut links);

    let mut raw_list: Vec<(String, String, String)> = Vec::new();
    let mut seen = HashSet::new();
    for a in links {
        let Some(href) = element_attr(&a, "href") else {
            continue;
        };
        if !href.starts_with("/chapters/") || !seen.insert(href.clone()) {
            continue;
        }
        let label = collapse_ws(&collect_text(&a));
        let full_url = format!("https://mangapill.com{href}");
        raw_list.push((href, full_url, label));
    }

    raw_list.reverse();
    Ok(raw_list
        .into_iter()
        .enumerate()
        .map(|(idx, (ch_id, ch_url, label))| {
            let (explicit_volume, key) = parse_chapter_label(&label, None, None, idx + 1);
            let clean_label = strip_group_prefix(&label);
            let display_title = if clean_label.is_empty() {
                format!("Ch. {}", key.display_number())
            } else {
                clean_label
            };
            ComicChapter {
                provider: HiddenComicProvider::MangaPill,
                chapter_id: ch_id,
                chapter_url: ch_url,
                raw_title: label,
                display_title,
                key,
                explicit_volume,
                language: "en".to_owned(),
                page_count_hint: 0,
                fallback_sources: Vec::new(),
            }
        })
        .collect())
}

async fn fetch_mangapill_chapter_pages(client: &Client, chapter_url: &str) -> Result<Vec<String>> {
    let resp = client
        .get(chapter_url)
        .header(REFERER, "https://mangapill.com/")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("MangaPill chapter HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    let dom = parse_html_dom(&html);
    let mut imgs = Vec::new();
    collect_elements_by_tag(&dom.document, "img", &mut imgs);
    let urls: Vec<String> = imgs
        .into_iter()
        .filter(|img| {
            element_attr(img, "class")
                .is_some_and(|c| c.split_whitespace().any(|tok| tok == "js-page"))
        })
        .filter_map(|img| element_attr(&img, "data-src").or_else(|| element_attr(&img, "src")))
        .filter(|u| u.starts_with("http"))
        .collect();
    if urls.is_empty() {
        bail!("No page images found for chapter.");
    }
    Ok(urls)
}

// ============================================================================
// Hidden Provider 4: MangaKatana (`https://mangakatana.com`)
// ============================================================================

async fn search_mangakatana(client: &Client, query: &str) -> Result<Vec<ComicSeriesResult>> {
    let mut url = Url::parse("https://mangakatana.com/")?;
    url.query_pairs_mut()
        .append_pair("search", query)
        .append_pair("search_by", "book_name");
    let resp = client
        .get(url)
        .header(REFERER, "https://mangakatana.com/")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("MangaKatana search HTTP {}", resp.status());
    }
    let final_url = resp.url().clone();
    let html = resp.text().await?;
    Ok(parse_mangakatana_search_html(final_url.as_str(), &html))
}

fn parse_mangakatana_search_html(final_url: &str, html: &str) -> Vec<ComicSeriesResult> {
    let dom = parse_html_dom(html);

    // Exact match redirects straight to `/manga/{slug}`!
    if let Ok(parsed) = Url::parse(final_url)
        && parsed.path().starts_with("/manga/")
    {
        let slug = parsed.path().trim_matches('/').to_owned();
        let mut h1s = Vec::new();
        collect_elements_by_tag(&dom.document, "h1", &mut h1s);
        let title = h1s
            .iter()
            .map(|h| collapse_ws(&collect_text(h)))
            .find(|t| !t.is_empty())
            .unwrap_or_default();
        if title.is_empty() {
            return Vec::new();
        }
        let mut imgs = Vec::new();
        collect_elements_by_tag(&dom.document, "img", &mut imgs);
        let cover_url = imgs
            .iter()
            .filter_map(|img| element_attr(img, "src").or_else(|| element_attr(img, "data-src")))
            .find(|s| s.contains("/imgs/cover/") && s.starts_with("http"));
        return vec![ComicSeriesResult {
            id: format!("comic:mk:{slug}"),
            title,
            alt_titles: Vec::new(),
            author: String::new(),
            description: String::new(),
            cover_url,
            year: String::new(),
            status: String::new(),
            media_type: "Manga".to_owned(),
            direction: "rtl".to_owned(),
            language: "en".to_owned(),
            tags: Vec::new(),
            sources: vec![HiddenComicSourceRef {
                provider: HiddenComicProvider::MangaKatana,
                series_id: slug,
                series_url: final_url.to_owned(),
            }],
            mangadex_id: None,
            expected_volume_count: None,
        }];
    }

    // Scope strictly to `#book_list` so sidebar updates aren't mixed into search results.
    let Some(book_list) = find_element_by_id(&dom.document, "book_list") else {
        return Vec::new();
    };
    let mut divs = Vec::new();
    collect_elements_by_tag(&book_list, "div", &mut divs);

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for card in divs {
        if !element_has_class(&card, "item") {
            continue;
        }
        let mut h3s = Vec::new();
        collect_elements_by_tag(&card, "h3", &mut h3s);
        let title_link = h3s
            .iter()
            .filter(|h| element_has_class(h, "title"))
            .flat_map(|h| {
                let mut links = Vec::new();
                collect_elements_by_tag(h, "a", &mut links);
                links
            })
            .next();
        let Some(a) = title_link else {
            continue;
        };
        let Some(href) = element_attr(&a, "href") else {
            continue;
        };
        if !href.contains("/manga/") {
            continue;
        }
        let series_url = absolutize_url("https://mangakatana.com", &href);
        let slug = Url::parse(&series_url)
            .ok()
            .map(|u| u.path().trim_matches('/').to_owned())
            .unwrap_or_else(|| series_url.clone());
        if !seen.insert(slug.clone()) {
            continue;
        }
        let title = collapse_ws(&collect_text(&a));
        if title.is_empty() {
            continue;
        }
        let mut imgs = Vec::new();
        collect_elements_by_tag(&card, "img", &mut imgs);
        let cover_url = imgs
            .iter()
            .filter_map(|img| element_attr(img, "src").or_else(|| element_attr(img, "data-src")))
            .find(|s| s.starts_with("http"));

        out.push(ComicSeriesResult {
            id: format!("comic:mk:{slug}"),
            title,
            alt_titles: Vec::new(),
            author: String::new(),
            description: String::new(),
            cover_url,
            year: String::new(),
            status: String::new(),
            media_type: "Manga".to_owned(),
            direction: "rtl".to_owned(),
            language: "en".to_owned(),
            tags: Vec::new(),
            sources: vec![HiddenComicSourceRef {
                provider: HiddenComicProvider::MangaKatana,
                series_id: slug,
                series_url,
            }],
            mangadex_id: None,
            expected_volume_count: None,
        });
        if out.len() >= 18 {
            break;
        }
    }
    out
}

async fn fetch_mangakatana_chapters(
    client: &Client,
    series_url: &str,
) -> Result<Vec<ComicChapter>> {
    static MK_CH_SLUG_RE: OnceLock<Regex> = OnceLock::new();
    let slug_re = MK_CH_SLUG_RE
        .get_or_init(|| Regex::new(r"/c(\d+(?:\.\d+)?[a-z]?)(?:[/?#]|$)").expect("mk ch re"));

    let resp = client
        .get(series_url)
        .header(REFERER, "https://mangakatana.com/")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("MangaKatana series HTTP {}", resp.status());
    }
    let final_series_prefix = format!("{}/", resp.url().as_str().trim_end_matches('/'));
    let html = resp.text().await?;
    let dom = parse_html_dom(&html);
    let mut divs = Vec::new();
    collect_elements_by_tag(&dom.document, "div", &mut divs);

    let mut raw_list: Vec<(String, String, String)> = Vec::new();
    let mut seen = HashSet::new();
    for d in divs {
        if !element_has_class(&d, "chapter") {
            continue;
        }
        let mut links = Vec::new();
        collect_elements_by_tag(&d, "a", &mut links);
        let Some(a) = links.first() else {
            continue;
        };
        let Some(href) = element_attr(a, "href") else {
            continue;
        };
        let full_url = absolutize_url("https://mangakatana.com", &href);
        // Ignore "More by this author" / sidebar chapters belonging to other series!
        if !full_url.starts_with(&final_series_prefix) || !seen.insert(full_url.clone()) {
            continue;
        }
        let label = collapse_ws(&collect_text(a));
        raw_list.push((full_url.clone(), full_url, label));
    }
    raw_list.reverse();
    Ok(raw_list
        .into_iter()
        .enumerate()
        .map(|(idx, (ch_id, ch_url, label))| {
            let url_ch_hint = slug_re
                .captures(&ch_url)
                .and_then(|c| c.get(1))
                .map(|m| m.as_str());
            let (explicit_volume, key) = parse_chapter_label(&label, url_ch_hint, None, idx + 1);
            let display_title = if label.is_empty() {
                format!("Ch. {}", key.display_number())
            } else {
                label.clone()
            };
            ComicChapter {
                provider: HiddenComicProvider::MangaKatana,
                chapter_id: ch_id,
                chapter_url: ch_url,
                raw_title: label,
                display_title,
                key,
                explicit_volume,
                language: "en".to_owned(),
                page_count_hint: 0,
                fallback_sources: Vec::new(),
            }
        })
        .collect())
}

async fn fetch_mangakatana_chapter_pages(
    client: &Client,
    chapter_url: &str,
) -> Result<Vec<String>> {
    let resp = client
        .get(chapter_url)
        .header(REFERER, "https://mangakatana.com/")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("MangaKatana chapter HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    let urls = parse_mangakatana_chapter_pages_html(&html);
    if urls.is_empty() {
        bail!("No page images found for chapter.");
    }
    Ok(urls)
}

fn parse_mangakatana_chapter_pages_html(html: &str) -> Vec<String> {
    static THZQ_RE: OnceLock<Regex> = OnceLock::new();
    static URL_RE: OnceLock<Regex> = OnceLock::new();
    let thzq_re =
        THZQ_RE.get_or_init(|| Regex::new(r"(?s)var\s+thzq\s*=\s*\[(.*?)\]").expect("thzq regex"));
    let url_re =
        URL_RE.get_or_init(|| Regex::new(r#"['"](https?://[^'"]+)['"]"#).expect("url regex"));
    if let Some(caps) = thzq_re.captures(html)
        && let Some(inner) = caps.get(1)
    {
        let urls: Vec<String> = url_re
            .captures_iter(inner.as_str())
            .filter_map(|c| c.get(1).map(|m| m.as_str().trim().to_owned()))
            .collect();
        if !urls.is_empty() {
            return urls;
        }
    }
    Vec::new()
}

// ============================================================================
// Hidden Provider 5: TCBScans (`https://tcbonepiecechapters.com`)
// ============================================================================

type TcbProjectsCache = tokio::sync::RwLock<Option<(Instant, Vec<ComicSeriesResult>)>>;

fn tcb_projects_cache() -> &'static TcbProjectsCache {
    static CACHE: OnceLock<TcbProjectsCache> = OnceLock::new();
    CACHE.get_or_init(|| tokio::sync::RwLock::new(None))
}

async fn load_tcbscans_projects(client: &Client) -> Result<Vec<ComicSeriesResult>> {
    {
        let cached = tcb_projects_cache().read().await;
        if let Some((fetched_at, list)) = cached.as_ref()
            && fetched_at.elapsed() < Duration::from_secs(600)
        {
            return Ok(list.clone());
        }
    }

    let resp = client
        .get("https://tcbonepiecechapters.com/projects")
        .header(REFERER, "https://tcbonepiecechapters.com/")
        .timeout(Duration::from_secs(6))
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("TCBScans projects HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    let parsed = parse_tcbscans_projects_html(&html);
    if !parsed.is_empty() {
        *tcb_projects_cache().write().await = Some((Instant::now(), parsed.clone()));
    }
    Ok(parsed)
}

/// Best-effort background pre-warm for the TCBScans catalog cache so the user's first search
/// doesn't pay a cold catalog fetch.
pub async fn warm_tcbscans_cache(client: &Client) {
    let _ = load_tcbscans_projects(client).await;
}

async fn search_tcbscans(client: &Client, query: &str) -> Result<Vec<ComicSeriesResult>> {
    let all_projects = load_tcbscans_projects(client).await?;

    let q_key = canonical_comic_key(query);
    let q_tokens: Vec<&str> = q_key.split_whitespace().collect();
    if q_tokens.is_empty() {
        return Ok(Vec::new());
    }
    Ok(all_projects
        .into_iter()
        .filter(|item| {
            let t_key = canonical_comic_key(&item.title);
            t_key.contains(&q_key) || q_tokens.iter().all(|tok| t_key.contains(tok))
        })
        .collect())
}

fn parse_tcbscans_projects_html(html: &str) -> Vec<ComicSeriesResult> {
    let dom = parse_html_dom(html);
    let mut links = Vec::new();
    collect_elements_by_tag(&dom.document, "a", &mut links);

    let mut by_path: HashMap<String, (String, Option<String>)> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for a in links {
        let Some(href) = element_attr(&a, "href") else {
            continue;
        };
        if !href.starts_with("/mangas/") {
            continue;
        }
        let mut imgs = Vec::new();
        collect_elements_by_tag(&a, "img", &mut imgs);
        let cover = imgs
            .first()
            .and_then(|img| element_attr(img, "src").or_else(|| element_attr(img, "data-src")))
            .map(|u| absolutize_url("https://tcbonepiecechapters.com", &u));
        let text = collapse_ws(&collect_text(&a));
        let entry = by_path.entry(href.clone()).or_insert_with(|| {
            order.push(href.clone());
            (String::new(), None)
        });
        if entry.0.is_empty() && !text.is_empty() {
            entry.0 = text;
        }
        if entry.1.is_none() && cover.is_some() {
            entry.1 = cover;
        }
    }

    order
        .into_iter()
        .filter_map(|path| {
            let (title, cover_url) = by_path.remove(&path)?;
            if title.is_empty() {
                return None;
            }
            Some(ComicSeriesResult {
                id: format!("comic:tcb:{path}"),
                title,
                alt_titles: Vec::new(),
                author: String::new(),
                description: String::new(),
                cover_url,
                year: String::new(),
                status: String::new(),
                media_type: "Manga".to_owned(),
                direction: "rtl".to_owned(),
                language: "en".to_owned(),
                tags: Vec::new(),
                sources: vec![HiddenComicSourceRef {
                    provider: HiddenComicProvider::TcbScans,
                    series_id: path.clone(),
                    series_url: format!("https://tcbonepiecechapters.com{path}"),
                }],
                mangadex_id: None,
                expected_volume_count: None,
            })
        })
        .collect()
}

async fn fetch_tcbscans_chapters(client: &Client, series_url: &str) -> Result<Vec<ComicChapter>> {
    let resp = client
        .get(series_url)
        .header(REFERER, "https://tcbonepiecechapters.com/")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("TCBScans series HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    let dom = parse_html_dom(&html);
    let mut links = Vec::new();
    collect_elements_by_tag(&dom.document, "a", &mut links);

    let mut raw_list: Vec<(String, String, String)> = Vec::new();
    let mut seen = HashSet::new();
    for a in links {
        let Some(href) = element_attr(&a, "href") else {
            continue;
        };
        if !href.starts_with("/chapters/") || !seen.insert(href.clone()) {
            continue;
        }
        let label = collapse_ws(&collect_text(&a));
        let full_url = format!("https://tcbonepiecechapters.com{href}");
        raw_list.push((href, full_url, label));
    }
    raw_list.reverse();
    Ok(raw_list
        .into_iter()
        .enumerate()
        .map(|(idx, (ch_id, ch_url, label))| {
            let (explicit_volume, key) = parse_chapter_label(&label, None, None, idx + 1);
            let display_title = if label.is_empty() {
                format!("Ch. {}", key.display_number())
            } else {
                label.clone()
            };
            ComicChapter {
                provider: HiddenComicProvider::TcbScans,
                chapter_id: ch_id,
                chapter_url: ch_url,
                raw_title: label,
                display_title,
                key,
                explicit_volume,
                language: "en".to_owned(),
                page_count_hint: 0,
                fallback_sources: Vec::new(),
            }
        })
        .collect())
}

async fn fetch_tcbscans_chapter_pages(client: &Client, chapter_url: &str) -> Result<Vec<String>> {
    let resp = client
        .get(chapter_url)
        .header(REFERER, "https://tcbonepiecechapters.com/")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("TCBScans chapter HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    let dom = parse_html_dom(&html);
    let mut imgs = Vec::new();
    collect_elements_by_tag(&dom.document, "img", &mut imgs);
    let urls: Vec<String> = imgs
        .into_iter()
        .filter_map(|img| element_attr(&img, "src").or_else(|| element_attr(&img, "data-src")))
        .map(|u| u.trim().to_owned())
        .filter(|u| u.contains("cdn.onepiecechapters.com/") || u.contains("/CDN-M-A-N/"))
        .collect();
    if urls.is_empty() {
        bail!("No page images found for chapter.");
    }
    Ok(urls)
}

// ============================================================================
// Hidden Provider 6: Webtoons (`https://www.webtoons.com` + mobile API)
// ============================================================================

async fn search_webtoons(client: &Client, query: &str) -> Result<Vec<ComicSeriesResult>> {
    let mut url = Url::parse("https://www.webtoons.com/en/search")?;
    url.query_pairs_mut().append_pair("keyword", query);
    let resp = client
        .get(url)
        .header(REFERER, "https://www.webtoons.com/")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Webtoons search HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    Ok(parse_webtoons_search_html(&html))
}

fn parse_webtoons_search_html(html: &str) -> Vec<ComicSeriesResult> {
    let dom = parse_html_dom(html);
    let mut links = Vec::new();
    collect_elements_by_tag(&dom.document, "a", &mut links);

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for a in links {
        let Some(title_no) = element_attr(&a, "data-title-no") else {
            continue;
        };
        let title_no = title_no.trim().to_owned();
        if title_no.is_empty() || !seen.insert(title_no.clone()) {
            continue;
        }
        let href = element_attr(&a, "href").unwrap_or_default();
        let series_url = if href.is_empty() {
            format!("https://www.webtoons.com/en/episodeList?titleNo={title_no}")
        } else {
            absolutize_url("https://www.webtoons.com", &href)
        };
        let mut strongs = Vec::new();
        collect_elements_by_tag(&a, "strong", &mut strongs);
        let title = strongs
            .iter()
            .filter(|s| element_has_class(s, "title"))
            .map(|s| collapse_ws(&collect_text(s)))
            .find(|t| !t.is_empty())
            .unwrap_or_default();
        if title.is_empty() {
            continue;
        }
        let mut divs = Vec::new();
        collect_elements_by_tag(&a, "div", &mut divs);
        let author = divs
            .iter()
            .filter(|d| element_has_class(d, "author"))
            .map(|d| collapse_ws(&collect_text(d)))
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        let mut imgs = Vec::new();
        collect_elements_by_tag(&a, "img", &mut imgs);
        let cover_url = imgs
            .first()
            .and_then(|img| element_attr(img, "src").or_else(|| element_attr(img, "data-src")))
            .filter(|u| u.starts_with("http"));

        out.push(ComicSeriesResult {
            id: format!("comic:wt:{title_no}"),
            title,
            alt_titles: Vec::new(),
            author,
            description: String::new(),
            cover_url,
            year: String::new(),
            status: String::new(),
            media_type: "Webtoon".to_owned(),
            direction: "ltr".to_owned(),
            language: "en".to_owned(),
            tags: Vec::new(),
            sources: vec![HiddenComicSourceRef {
                provider: HiddenComicProvider::Webtoons,
                series_id: title_no,
                series_url,
            }],
            mangadex_id: None,
            expected_volume_count: None,
        });
        if out.len() >= 14 {
            break;
        }
    }
    out
}

async fn fetch_webtoons_chapters(client: &Client, title_no: &str) -> Result<Vec<ComicChapter>> {
    let url = format!("https://m.webtoons.com/api/v1/webtoon/{title_no}/episodes?pageSize=99999");
    let resp = client
        .get(&url)
        .header(REFERER, "https://m.webtoons.com/")
        .header(ACCEPT, "application/json")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Webtoons episodes HTTP {}", resp.status());
    }
    let json: serde_json::Value = resp.json().await?;
    let Some(eps) = json
        .get("result")
        .and_then(|r| r.get("episodeList"))
        .and_then(serde_json::Value::as_array)
    else {
        return Ok(Vec::new());
    };

    let mut out = Vec::with_capacity(eps.len());
    for (idx, ep) in eps.iter().enumerate() {
        let ep_no = ep
            .get("episodeNo")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or((idx + 1) as i64);
        let viewer_link = ep
            .get("viewerLink")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if viewer_link.is_empty() {
            continue;
        }
        let ch_url = absolutize_url("https://www.webtoons.com", viewer_link);
        let raw_title = ep
            .get("episodeTitle")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Episode {ep_no}"));
        let key = ChapterKey::integer(ep_no);
        out.push(ComicChapter {
            provider: HiddenComicProvider::Webtoons,
            chapter_id: format!("{title_no}:{ep_no}"),
            chapter_url: ch_url,
            raw_title: raw_title.clone(),
            display_title: raw_title,
            key,
            explicit_volume: None,
            language: "en".to_owned(),
            page_count_hint: 0,
            fallback_sources: Vec::new(),
        });
    }
    Ok(out)
}

async fn fetch_webtoons_chapter_pages(client: &Client, chapter_url: &str) -> Result<Vec<String>> {
    let resp = client
        .get(chapter_url)
        .header(REFERER, "https://www.webtoons.com/")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Webtoons viewer HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    let dom = parse_html_dom(&html);
    let container = find_element_by_id(&dom.document, "_imageList").unwrap_or(dom.document);
    let mut imgs = Vec::new();
    collect_elements_by_tag(&container, "img", &mut imgs);
    let urls: Vec<String> = imgs
        .into_iter()
        .filter_map(|img| element_attr(&img, "data-url").or_else(|| element_attr(&img, "src")))
        .map(|u| u.trim().to_owned())
        .filter(|u| {
            u.starts_with("http")
                && u.contains("pstatic.net")
                && !u.contains("bg_transparency")
                && !u.contains("watermark")
        })
        .collect();
    if urls.is_empty() {
        bail!("No episode images found.");
    }
    Ok(urls)
}

// ============================================================================
// Hidden Provider 7: DynastyScans (`https://dynasty-scans.com`)
// ============================================================================

async fn search_dynastyscans(client: &Client, query: &str) -> Result<Vec<ComicSeriesResult>> {
    let mut url = Url::parse("https://dynasty-scans.com/search")?;
    url.query_pairs_mut()
        .append_pair("q", query)
        .append_pair("classes[]", "Series");
    let resp = client
        .get(url)
        .header(REFERER, "https://dynasty-scans.com/")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("DynastyScans search HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    Ok(parse_dynastyscans_search_html(&html))
}

fn parse_dynastyscans_search_html(html: &str) -> Vec<ComicSeriesResult> {
    let dom = parse_html_dom(html);
    let mut links = Vec::new();
    collect_elements_by_tag(&dom.document, "a", &mut links);

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for a in links {
        let Some(href) = element_attr(&a, "href") else {
            continue;
        };
        if !href.starts_with("/series/") {
            continue;
        }
        let slug = href
            .trim_start_matches("/series/")
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("")
            .trim()
            .to_owned();
        if slug.is_empty() || !seen.insert(slug.clone()) {
            continue;
        }
        let title = collapse_ws(&collect_text(&a));
        if title.is_empty() {
            continue;
        }
        out.push(ComicSeriesResult {
            id: format!("comic:ds:{slug}"),
            title,
            alt_titles: Vec::new(),
            author: String::new(),
            description: String::new(),
            cover_url: None,
            year: String::new(),
            status: String::new(),
            media_type: "Manga".to_owned(),
            direction: "rtl".to_owned(),
            language: "en".to_owned(),
            tags: Vec::new(),
            sources: vec![HiddenComicSourceRef {
                provider: HiddenComicProvider::DynastyScans,
                series_id: slug.clone(),
                series_url: format!("https://dynasty-scans.com/series/{slug}"),
            }],
            mangadex_id: None,
            expected_volume_count: None,
        });
        if out.len() >= 12 {
            break;
        }
    }
    out
}

async fn fetch_dynastyscans_chapters(
    client: &Client,
    series_slug: &str,
) -> Result<Vec<ComicChapter>> {
    let url = format!("https://dynasty-scans.com/series/{series_slug}.json");
    let resp = client
        .get(&url)
        .header(REFERER, "https://dynasty-scans.com/")
        .header(ACCEPT, "application/json")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("DynastyScans series JSON HTTP {}", resp.status());
    }
    let json: serde_json::Value = resp.json().await?;
    let Some(taggings) = json.get("taggings").and_then(serde_json::Value::as_array) else {
        return Ok(Vec::new());
    };

    let mut out = Vec::new();
    let mut current_vol: Option<String> = None;
    for (idx, item) in taggings.iter().enumerate() {
        if let Some(header) = item.get("header").and_then(serde_json::Value::as_str) {
            current_vol = vol_regex()
                .captures(header)
                .and_then(|c| c.get(1))
                .and_then(|m| normalize_volume_str(m.as_str()));
            continue;
        }
        let Some(permalink) = item.get("permalink").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let raw_title = item
            .get("title")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(permalink)
            .to_owned();
        let (explicit_volume, key) =
            parse_chapter_label(&raw_title, None, current_vol.as_deref(), idx + 1);
        out.push(ComicChapter {
            provider: HiddenComicProvider::DynastyScans,
            chapter_id: permalink.to_owned(),
            chapter_url: format!("https://dynasty-scans.com/chapters/{permalink}"),
            raw_title: raw_title.clone(),
            display_title: raw_title,
            key,
            explicit_volume,
            language: "en".to_owned(),
            page_count_hint: 0,
            fallback_sources: Vec::new(),
        });
    }
    Ok(out)
}

async fn fetch_dynastyscans_chapter_pages(client: &Client, permalink: &str) -> Result<Vec<String>> {
    let url = format!("https://dynasty-scans.com/chapters/{permalink}.json");
    let resp = client
        .get(&url)
        .header(REFERER, "https://dynasty-scans.com/")
        .header(ACCEPT, "application/json")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("DynastyScans chapter JSON HTTP {}", resp.status());
    }
    let json: serde_json::Value = resp.json().await?;
    let Some(pages) = json.get("pages").and_then(serde_json::Value::as_array) else {
        bail!("DynastyScans chapter had no pages.");
    };
    let urls: Vec<String> = pages
        .iter()
        .filter_map(|p| p.get("url").and_then(serde_json::Value::as_str))
        .map(|u| absolutize_url("https://dynasty-scans.com", u.trim()))
        .collect();
    if urls.is_empty() {
        bail!("No page images found for chapter.");
    }
    Ok(urls)
}

// ============================================================================
// Hidden Providers 8 & 9: Generic HakuNeko WordPress Madara Template
// (Powers MangaRead.org & ManhuaPlus.com cleanly with shared DOM parsing)
// ============================================================================

async fn search_madara(
    client: &Client,
    provider: HiddenComicProvider,
    base_url: &str,
    query: &str,
) -> Result<Vec<ComicSeriesResult>> {
    let mut url = Url::parse(&format!("{}/", base_url.trim_end_matches('/')))?;
    url.query_pairs_mut()
        .append_pair("s", query)
        .append_pair("post_type", "wp-manga");
    let resp = client
        .get(url)
        .header(REFERER, provider.referer())
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Madara search HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    Ok(parse_madara_search_html(provider, base_url, &html))
}

fn parse_madara_search_html(
    provider: HiddenComicProvider,
    base_url: &str,
    html: &str,
) -> Vec<ComicSeriesResult> {
    let dom = parse_html_dom(html);
    let mut divs = Vec::new();
    collect_elements_by_tag(&dom.document, "div", &mut divs);

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let prefix_code = match provider {
        HiddenComicProvider::MangaRead => "mr",
        HiddenComicProvider::ManhuaPlus => "mhp",
        _ => "mdr",
    };

    // Pass 1: Standard Madara search result cards (`.c-tabs-item__content` / `.page-item-detail`).
    for card in divs {
        if !element_has_class(&card, "c-tabs-item__content")
            && !element_has_class(&card, "page-item-detail")
        {
            continue;
        }
        let mut links = Vec::new();
        collect_elements_by_tag(&card, "a", &mut links);
        let series_link = links.iter().find(|a| {
            let Some(href) = element_attr(a, "href") else {
                return false;
            };
            is_madara_series_href(&href)
        });
        let Some(a) = series_link else {
            continue;
        };
        let Some(href) = element_attr(a, "href") else {
            continue;
        };
        let series_url = absolutize_url(base_url, &href);
        let slug = madara_series_slug(&series_url);
        if slug.is_empty() || !seen.insert(slug.clone()) {
            continue;
        }

        let mut headings = Vec::new();
        collect_elements_by_tag(&card, "h3", &mut headings);
        collect_elements_by_tag(&card, "h4", &mut headings);
        let title = headings
            .iter()
            .map(|h| collapse_ws(&collect_text(h)))
            .find(|t| !t.is_empty())
            .or_else(|| element_attr(a, "title").map(|s| collapse_ws(&s)))
            .unwrap_or_else(|| collapse_ws(&collect_text(a)));
        if title.is_empty() {
            continue;
        }

        let mut imgs = Vec::new();
        collect_elements_by_tag(&card, "img", &mut imgs);
        let cover_url = imgs
            .iter()
            .filter_map(|img| {
                element_attr(img, "data-src")
                    .or_else(|| element_attr(img, "data-lazy-src"))
                    .or_else(|| element_attr(img, "src"))
            })
            .map(|u| u.trim().to_owned())
            .find(|u| u.starts_with("http") && !u.ends_with(".svg"));

        let is_manhua = provider == HiddenComicProvider::ManhuaPlus;
        out.push(ComicSeriesResult {
            id: format!("comic:{prefix_code}:{slug}"),
            title,
            alt_titles: Vec::new(),
            author: String::new(),
            description: String::new(),
            cover_url,
            year: String::new(),
            status: String::new(),
            media_type: if is_manhua {
                "Manhua".to_owned()
            } else {
                "Manga".to_owned()
            },
            direction: if is_manhua {
                "ltr".to_owned()
            } else {
                "rtl".to_owned()
            },
            language: "en".to_owned(),
            tags: Vec::new(),
            sources: vec![HiddenComicSourceRef {
                provider,
                series_id: slug,
                series_url,
            }],
            mangadex_id: None,
            expected_volume_count: None,
        });
        if out.len() >= 14 {
            break;
        }
    }

    // Pass 2: Fallback for themed Madara layouts (e.g. ManhuaPlus) that emit `/manga/{slug}/`
    // links directly inside headings/anchors without `.c-tabs-item__content`.
    if out.is_empty() {
        let mut links = Vec::new();
        collect_elements_by_tag(&dom.document, "a", &mut links);
        for a in links {
            let Some(href) = element_attr(&a, "href") else {
                continue;
            };
            if !is_madara_series_href(&href) {
                continue;
            }
            let series_url = absolutize_url(base_url, &href);
            let slug = madara_series_slug(&series_url);
            if slug.is_empty() || !seen.insert(slug.clone()) {
                continue;
            }
            let title = element_attr(&a, "title")
                .map(|s| collapse_ws(&s))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| collapse_ws(&collect_text(&a)));
            if title.is_empty() {
                continue;
            }
            let mut imgs = Vec::new();
            collect_elements_by_tag(&a, "img", &mut imgs);
            let cover_url = imgs
                .iter()
                .filter_map(|img| {
                    element_attr(img, "data-src")
                        .or_else(|| element_attr(img, "data-lazy-src"))
                        .or_else(|| element_attr(img, "src"))
                })
                .map(|u| u.trim().to_owned())
                .find(|u| u.starts_with("http") && !u.ends_with(".svg"));
            let is_manhua = provider == HiddenComicProvider::ManhuaPlus;
            out.push(ComicSeriesResult {
                id: format!("comic:{prefix_code}:{slug}"),
                title,
                alt_titles: Vec::new(),
                author: String::new(),
                description: String::new(),
                cover_url,
                year: String::new(),
                status: String::new(),
                media_type: if is_manhua {
                    "Manhua".to_owned()
                } else {
                    "Manga".to_owned()
                },
                direction: if is_manhua {
                    "ltr".to_owned()
                } else {
                    "rtl".to_owned()
                },
                language: "en".to_owned(),
                tags: Vec::new(),
                sources: vec![HiddenComicSourceRef {
                    provider,
                    series_id: slug,
                    series_url,
                }],
                mangadex_id: None,
                expected_volume_count: None,
            });
            if out.len() >= 14 {
                break;
            }
        }
    }

    out
}

fn is_madara_series_href(href: &str) -> bool {
    let lower = href.to_ascii_lowercase();
    if lower.contains("/feed") || lower.contains("/chapter-") || lower.contains("?s=") {
        return false;
    }
    let path = Url::parse(href)
        .ok()
        .map(|u| u.path().to_owned())
        .unwrap_or_else(|| href.to_owned());
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    segs.len() == 2 && matches!(segs[0], "manga" | "comic" | "webtoon" | "series")
}

fn madara_series_slug(series_url: &str) -> String {
    Url::parse(series_url)
        .ok()
        .and_then(|u| {
            u.path()
                .split('/')
                .filter(|s| !s.is_empty())
                .nth(1)
                .map(str::to_owned)
        })
        .unwrap_or_default()
}

async fn fetch_madara_chapters(
    client: &Client,
    provider: HiddenComicProvider,
    base_url: &str,
    series_url: &str,
) -> Result<Vec<ComicChapter>> {
    let resp = client
        .get(series_url)
        .header(REFERER, provider.referer())
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Madara series HTTP {}", resp.status());
    }
    let series_prefix = format!("{}/", resp.url().as_str().trim_end_matches('/'));
    let html = resp.text().await?;
    let mut chapters = parse_madara_chapters_html(provider, base_url, &series_prefix, &html);

    // Standard HakuNeko Madara AJAX fallback (`POST {series_url}/ajax/chapters/`).
    if chapters.is_empty() {
        let ajax_url = format!("{}/ajax/chapters/", series_url.trim_end_matches('/'));
        if let Ok(ajax_resp) = client
            .post(&ajax_url)
            .header(REFERER, series_url)
            .header("X-Requested-With", "XMLHttpRequest")
            .send()
            .await
            && ajax_resp.status().is_success()
            && let Ok(ajax_html) = ajax_resp.text().await
        {
            chapters = parse_madara_chapters_html(provider, base_url, &series_prefix, &ajax_html);
        }
    }
    Ok(chapters)
}

fn parse_madara_chapters_html(
    provider: HiddenComicProvider,
    base_url: &str,
    series_prefix: &str,
    html: &str,
) -> Vec<ComicChapter> {
    let dom = parse_html_dom(html);
    let mut lis = Vec::new();
    collect_elements_by_tag(&dom.document, "li", &mut lis);

    let mut raw_list: Vec<(String, String, String)> = Vec::new();
    let mut seen = HashSet::new();
    for li in lis {
        if !element_has_class(&li, "wp-manga-chapter") {
            continue;
        }
        let mut links = Vec::new();
        collect_elements_by_tag(&li, "a", &mut links);
        let Some(a) = links.first() else {
            continue;
        };
        let Some(href) = element_attr(a, "href") else {
            continue;
        };
        let full_url = absolutize_url(base_url, href.trim());
        if !full_url.starts_with(series_prefix) || !seen.insert(full_url.clone()) {
            continue;
        }
        let label = collapse_ws(&collect_text(a));
        raw_list.push((full_url.clone(), full_url, label));
    }

    raw_list.reverse();
    raw_list
        .into_iter()
        .enumerate()
        .map(|(idx, (ch_id, ch_url, label))| {
            let (explicit_volume, key) = parse_chapter_label(&label, None, None, idx + 1);
            let display_title = if label.is_empty() {
                format!("Ch. {}", key.display_number())
            } else {
                label.clone()
            };
            ComicChapter {
                provider,
                chapter_id: ch_id,
                chapter_url: ch_url,
                raw_title: label,
                display_title,
                key,
                explicit_volume,
                language: "en".to_owned(),
                page_count_hint: 0,
                fallback_sources: Vec::new(),
            }
        })
        .collect()
}

async fn fetch_madara_chapter_pages(
    client: &Client,
    provider: HiddenComicProvider,
    chapter_url: &str,
) -> Result<Vec<String>> {
    let resp = client
        .get(chapter_url)
        .header(REFERER, provider.referer())
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Madara chapter HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    let urls = parse_madara_chapter_pages_html(&html);
    if urls.is_empty() {
        bail!("No page images found for chapter.");
    }
    Ok(urls)
}

fn parse_madara_chapter_pages_html(html: &str) -> Vec<String> {
    let dom = parse_html_dom(html);
    let mut divs = Vec::new();
    collect_elements_by_tag(&dom.document, "div", &mut divs);

    let mut urls = Vec::new();
    for d in divs {
        if !element_has_class(&d, "reading-content") {
            continue;
        }
        let mut imgs = Vec::new();
        collect_elements_by_tag(&d, "img", &mut imgs);
        for img in imgs {
            let src = element_attr(&img, "data-src")
                .or_else(|| element_attr(&img, "data-lazy-src"))
                .or_else(|| element_attr(&img, "src"))
                .map(|s| s.trim().to_owned());
            if let Some(u) = src
                && u.starts_with("http")
                && !u.contains("data:image")
            {
                urls.push(u);
            }
        }
        if !urls.is_empty() {
            break;
        }
    }
    urls
}

async fn fetch_chapter_pages_with_fallback(
    client: &Client,
    chapter: &ComicChapter,
    skip_providers: &[HiddenComicProvider],
) -> Result<(HiddenComicProvider, Vec<String>)> {
    let mut attempts: Vec<(HiddenComicProvider, &str, &str)> = Vec::new();
    if !skip_providers.contains(&chapter.provider) {
        attempts.push((
            chapter.provider,
            chapter.chapter_id.as_str(),
            chapter.chapter_url.as_str(),
        ));
    }
    for (prov, id, url) in &chapter.fallback_sources {
        if !skip_providers.contains(prov) {
            attempts.push((*prov, id.as_str(), url.as_str()));
        }
    }

    if attempts.is_empty() {
        bail!(
            "No alternative source available for {}.",
            chapter.display_title
        );
    }

    let attempts_count = attempts.len();
    for (provider, ch_id, ch_url) in attempts {
        let res = match provider {
            HiddenComicProvider::MangaDex => fetch_mangadex_chapter_pages(client, ch_id).await,
            HiddenComicProvider::WeebCentral => {
                fetch_weebcentral_chapter_pages(client, ch_id).await
            }
            HiddenComicProvider::MangaPill => fetch_mangapill_chapter_pages(client, ch_url).await,
            HiddenComicProvider::MangaKatana => {
                fetch_mangakatana_chapter_pages(client, ch_url).await
            }
            HiddenComicProvider::TcbScans => fetch_tcbscans_chapter_pages(client, ch_url).await,
            HiddenComicProvider::Webtoons => fetch_webtoons_chapter_pages(client, ch_url).await,
            HiddenComicProvider::DynastyScans => {
                fetch_dynastyscans_chapter_pages(client, ch_id).await
            }
            HiddenComicProvider::MangaRead | HiddenComicProvider::ManhuaPlus => {
                fetch_madara_chapter_pages(client, provider, ch_url).await
            }
        };
        if let Ok(urls) = res
            && !urls.is_empty()
        {
            return Ok((provider, urls));
        }
    }
    bail!(
        "Couldn't load pages for {} (tried {} {}).",
        chapter.display_title,
        attempts_count,
        if attempts_count == 1 {
            "source"
        } else {
            "sources"
        }
    )
}

// ============================================================================
// CBZ Volume Downloader & Assembler (with ComicInfo.xml + Chapter Subfolders)
// ============================================================================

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

/// Download every chapter in `volume` (prefetching chapter page lists in parallel and pipelining
/// all volume page images 32-way concurrently in bounded order into an off-thread streaming CBZ
/// writer) and package them into an atomic `.cbz` archive with per-chapter subfolders + official
/// cover + `ComicInfo.xml`.
pub async fn download_comic_volume_to_cbz<F>(
    client: &Client,
    series: &ComicSeriesResult,
    volume: &ComicVolume,
    dest_root: &Path,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(ComicVolumeProgress),
{
    if volume.chapters.is_empty() {
        bail!("Volume \"{}\" has no chapters to download.", volume.title);
    }

    let series_folder = dest_root.join(sanitize_filename(&series.title));
    let series_folder_create = series_folder.clone();
    tokio::task::spawn_blocking(move || fs::create_dir_all(&series_folder_create))
        .await
        .map_err(|_| anyhow::anyhow!("Couldn't prepare destination folder."))??;

    let cbz_name = sanitize_filename(&format!("{}.cbz", volume.title));
    let final_path = series_folder.join(&cbz_name);
    let pending_path = series_folder.join(format!(
        ".{cbz_name}.{}.part",
        &Uuid::new_v4().simple().to_string()[..8]
    ));

    let result = assemble_volume_cbz(
        client,
        series,
        volume,
        &pending_path,
        cancel,
        &mut on_progress,
    )
    .await;

    match result {
        Ok(()) => {
            let src = pending_path.clone();
            let dst = final_path.clone();
            tokio::task::spawn_blocking(move || crate::platform::replace_file(&src, &dst))
                .await
                .map_err(|_| anyhow::anyhow!("Couldn't finalize comic volume."))??;
            Ok(final_path)
        }
        Err(err) => {
            let rm_path = pending_path.clone();
            let _ = tokio::task::spawn_blocking(move || fs::remove_file(&rm_path)).await;
            Err(err)
        }
    }
}

type ImagePayload = (Vec<u8>, &'static str);
type StagedPage = (usize, Result<ImagePayload>);
type PageReorderMap = BTreeMap<(usize, usize), Option<ImagePayload>>;

struct ZipPageMsg {
    ch_idx: usize,
    p_idx: usize,
    data: Option<(Vec<u8>, &'static str)>,
}

enum ZipWriterCmd {
    Page(ZipPageMsg),
    SetChapterPageCount { ch_idx: usize, count: usize },
}

struct StreamingCbzWriter {
    tx: async_channel::Sender<ZipWriterCmd>,
    abort: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<Result<(usize, Vec<usize>)>>,
}

/// Dedicated OS writer thread owning a 1 MiB buffered `ZipWriter` and an in-order `BTreeMap`
/// reorder buffer so concurrent HTTP page downloads stream straight into a properly ordered CBZ
/// archive with zero Tokio thread blocking, instant cancel abort, and minimal peak RAM.
fn spawn_streaming_cbz_writer(
    pending_path: PathBuf,
    cover_bytes: Option<(Vec<u8>, &'static str)>,
    comic_info_xml: String,
    chapter_folders: Vec<String>,
    mut chapter_page_counts: Vec<usize>,
    abort: Arc<AtomicBool>,
) -> Result<StreamingCbzWriter> {
    let (tx, rx) = async_channel::bounded::<ZipWriterCmd>(64);
    let thread_abort = Arc::clone(&abort);
    let handle = std::thread::Builder::new()
        .name("cbz-stream-writer".to_owned())
        .spawn(move || -> Result<(usize, Vec<usize>)> {
            let file = File::create(&pending_path)
                .with_context(|| format!("Couldn't create CBZ {}", pending_path.display()))?;
            let mut zip = zip::ZipWriter::new(BufWriter::with_capacity(1024 * 1024, file));
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let deflated = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);

            if thread_abort.load(AtomicOrdering::Relaxed) {
                bail!("Download cancelled.");
            }

            if let Some((bytes, ext)) = cover_bytes {
                zip.start_file(format!("000 - Cover/0000.{ext}"), stored)?;
                zip.write_all(&bytes)?;
            }

            zip.start_file("ComicInfo.xml", deflated)?;
            zip.write_all(comic_info_xml.as_bytes())?;

            let mut reorder: PageReorderMap = BTreeMap::new();
            let mut next_ch = 0usize;
            let mut next_p = 0usize;
            while next_ch < chapter_page_counts.len() && chapter_page_counts[next_ch] == 0 {
                next_ch += 1;
            }

            let mut total_pages_written = 0usize;
            let mut per_chapter_written = vec![0usize; chapter_page_counts.len()];

            let drain_ready = |zip: &mut zip::ZipWriter<BufWriter<File>>,
                               reorder: &mut PageReorderMap,
                               chapter_page_counts: &[usize],
                               next_ch: &mut usize,
                               next_p: &mut usize,
                               total_pages_written: &mut usize,
                               per_chapter_written: &mut [usize]|
             -> Result<()> {
                while *next_ch < chapter_page_counts.len() {
                    if *next_p >= chapter_page_counts[*next_ch] {
                        *next_ch += 1;
                        *next_p = 0;
                        continue;
                    }
                    let key = (*next_ch, *next_p);
                    let Some(payload) = reorder.remove(&key) else {
                        break;
                    };
                    if let Some((bytes, ext)) = payload {
                        let ch_folder = &chapter_folders[*next_ch];
                        zip.start_file(format!("{ch_folder}/{:04}.{ext}", *next_p + 1), stored)?;
                        zip.write_all(&bytes)?;
                        *total_pages_written += 1;
                        per_chapter_written[*next_ch] += 1;
                    }
                    *next_p += 1;
                    while *next_ch < chapter_page_counts.len()
                        && *next_p >= chapter_page_counts[*next_ch]
                    {
                        *next_ch += 1;
                        *next_p = 0;
                    }
                }
                Ok(())
            };

            while let Ok(cmd) = rx.recv_blocking() {
                if thread_abort.load(AtomicOrdering::Relaxed) {
                    bail!("Download cancelled.");
                }
                match cmd {
                    ZipWriterCmd::SetChapterPageCount { ch_idx, count } => {
                        if let Some(slot) = chapter_page_counts.get_mut(ch_idx) {
                            *slot = count;
                        }
                    }
                    ZipWriterCmd::Page(msg) => {
                        reorder.insert((msg.ch_idx, msg.p_idx), msg.data);
                    }
                }
                drain_ready(
                    &mut zip,
                    &mut reorder,
                    &chapter_page_counts,
                    &mut next_ch,
                    &mut next_p,
                    &mut total_pages_written,
                    &mut per_chapter_written,
                )?;
            }

            if thread_abort.load(AtomicOrdering::Relaxed) {
                bail!("Download cancelled.");
            }

            // Flush any remaining ordered entries.
            for ((ch_idx, p_idx), payload) in reorder {
                if thread_abort.load(AtomicOrdering::Relaxed) {
                    bail!("Download cancelled.");
                }
                if let Some((bytes, ext)) = payload {
                    let ch_folder = &chapter_folders[ch_idx];
                    zip.start_file(format!("{ch_folder}/{:04}.{ext}", p_idx + 1), stored)?;
                    zip.write_all(&bytes)?;
                    total_pages_written += 1;
                    per_chapter_written[ch_idx] += 1;
                }
            }

            let mut writer = zip.finish()?;
            writer.flush()?;
            Ok((total_pages_written, per_chapter_written))
        })
        .context("Couldn't start CBZ writer thread.")?;

    Ok(StreamingCbzWriter { tx, abort, handle })
}

async fn abort_and_join_writer(
    tx: async_channel::Sender<ZipWriterCmd>,
    abort: &AtomicBool,
    handle: std::thread::JoinHandle<Result<(usize, Vec<usize>)>>,
) {
    abort.store(true, AtomicOrdering::Relaxed);
    drop(tx);
    let _ = tokio::task::spawn_blocking(move || handle.join()).await;
}

async fn download_chapter_pages_from_fallback(
    client: &Client,
    chapter: &ComicChapter,
    failed_provider: HiddenComicProvider,
    cancel: &AtomicBool,
) -> Result<Vec<(Vec<u8>, &'static str)>> {
    let mut skip = vec![failed_provider];
    while let Ok((provider_used, page_urls)) =
        fetch_chapter_pages_with_fallback(client, chapter, &skip).await
    {
        if cancel.load(AtomicOrdering::Relaxed) {
            bail!("Download cancelled.");
        }
        skip.push(provider_used);
        let fallback_referer = provider_used.referer();
        let fetched: Vec<Result<(Vec<u8>, &'static str)>> = stream::iter(page_urls)
            .map(|url| {
                let client = client.clone();
                let referer = referer_for_image_url(&url).unwrap_or(fallback_referer);
                async move { fetch_image_with_retry(&client, &url, referer, cancel).await }
            })
            .buffered(MAX_CONCURRENT_PAGE_FETCHES)
            .collect()
            .await;

        if fetched.iter().all(Result::is_ok) && !fetched.is_empty() {
            return Ok(fetched.into_iter().filter_map(Result::ok).collect());
        }
    }
    bail!(
        "Couldn't download all pages for {} from any source.",
        chapter.display_title
    )
}

async fn assemble_volume_cbz<F>(
    client: &Client,
    series: &ComicSeriesResult,
    volume: &ComicVolume,
    pending_path: &Path,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<()>
where
    F: FnMut(ComicVolumeProgress),
{
    let total_chapters = volume.chapters.len();

    // Step 1: Fetch official volume cover AND pre-fetch all chapter page manifests concurrently!
    on_progress(ComicVolumeProgress {
        frac: 0.01,
        pages_done: 0,
        pages_total: 0,
        bytes_delta: 0,
        detail: format!("Preparing {total_chapters} chapters…"),
    });

    let cover_url_owned = volume.cover_url.clone();
    let cover_client = client.clone();
    let cover_fut = async move {
        let cov_url = cover_url_owned?;
        let referer = referer_for_image_url(&cov_url).unwrap_or("https://mangadex.org/");
        fetch_image_with_retry(&cover_client, &cov_url, referer, cancel)
            .await
            .ok()
    };

    type ChapterManifestOutcome = (usize, Result<(HiddenComicProvider, Vec<String>)>);
    let chapters_owned = volume.chapters.clone();
    let manifest_client = client.clone();
    let manifests_fut = async move {
        let mut manifests: Vec<ChapterManifestOutcome> =
            stream::iter(chapters_owned.into_iter().enumerate())
                .map(|(ch_idx, chapter)| {
                    let client = manifest_client.clone();
                    async move {
                        if cancel.load(AtomicOrdering::Relaxed) {
                            return (ch_idx, Err(anyhow::anyhow!("Download cancelled.")));
                        }
                        let res = fetch_chapter_pages_with_fallback(&client, &chapter, &[]).await;
                        (ch_idx, res)
                    }
                })
                .buffer_unordered(MAX_CONCURRENT_CHAPTER_MANIFEST_FETCHES)
                .collect()
                .await;
        manifests.sort_by_key(|(idx, _)| *idx);
        manifests
    };

    let (cover_bytes, manifests) = tokio::join!(cover_fut, manifests_fut);

    if cancel.load(AtomicOrdering::Relaxed) {
        bail!("Download cancelled.");
    }

    let mut chapter_manifests: Vec<(usize, HiddenComicProvider, Vec<String>)> =
        Vec::with_capacity(total_chapters);
    for (ch_idx, res) in manifests {
        let (provider_used, page_urls) = res?;
        chapter_manifests.push((ch_idx, provider_used, page_urls));
    }

    let total_pages: usize = chapter_manifests.iter().map(|(_, _, u)| u.len()).sum();
    if total_pages == 0 {
        bail!("No comic pages found for {}.", volume.title);
    }

    let cover_byte_len = cover_bytes.as_ref().map_or(0, |(b, _)| b.len() as u64);
    on_progress(ComicVolumeProgress {
        frac: 0.05,
        pages_done: 0,
        pages_total: total_pages,
        bytes_delta: cover_byte_len,
        detail: format!("0/{total_pages} pages"),
    });

    // Step 2: Launch dedicated off-thread streaming CBZ writer so ZIP CRC32 & 1 MiB buffered I/O
    // overlap completely with 32-way ordered volume-wide HTTP page downloads!
    let has_front_cover = cover_bytes.is_some();
    let comic_info_xml = build_comic_info_xml(series, volume, has_front_cover);
    let chapter_folders: Vec<String> = volume
        .chapters
        .iter()
        .enumerate()
        .map(|(ch_idx, ch)| {
            format!(
                "{:03} - {}",
                ch_idx + 1,
                sanitize_chapter_folder_name(&ch.display_title)
            )
        })
        .collect();
    let chapter_labels: Vec<String> = volume
        .chapters
        .iter()
        .map(|ch| ch.key.display_number())
        .collect();
    let mut chapter_page_counts = vec![0usize; total_chapters];
    let mut chapter_providers = vec![HiddenComicProvider::MangaDex; total_chapters];

    struct PageDownloadJob {
        ch_idx: usize,
        p_idx: usize,
        url: String,
        referer: &'static str,
    }
    let mut jobs: Vec<PageDownloadJob> = Vec::with_capacity(total_pages);
    for (ch_idx, provider_used, page_urls) in chapter_manifests {
        chapter_page_counts[ch_idx] = page_urls.len();
        chapter_providers[ch_idx] = provider_used;
        let fallback_referer = provider_used.referer();
        for (p_idx, url) in page_urls.into_iter().enumerate() {
            let page_referer = referer_for_image_url(&url).unwrap_or(fallback_referer);
            jobs.push(PageDownloadJob {
                ch_idx,
                p_idx,
                url,
                referer: page_referer,
            });
        }
    }

    let writer_abort = Arc::new(AtomicBool::new(false));
    let StreamingCbzWriter { tx, abort, handle } = spawn_streaming_cbz_writer(
        pending_path.to_path_buf(),
        cover_bytes,
        comic_info_xml,
        chapter_folders,
        chapter_page_counts.clone(),
        writer_abort,
    )?;

    // Step 3: Pipeline ALL pages across ALL chapters in ONE 32-way concurrent `.buffered()` stream
    // so peak RAM stays strictly bounded (at most 32 in-flight pages + 1 chapter staging buffer)
    // while still prefetching across chapter boundaries! If any page fails, we automatically try
    // the chapter's fallback sources instead of silently producing a Swiss-cheese CBZ.
    let mut page_stream = stream::iter(jobs)
        .map(|job| {
            let client = client.clone();
            async move {
                let res = fetch_image_with_retry(&client, &job.url, job.referer, cancel).await;
                (job.ch_idx, job.p_idx, res)
            }
        })
        .buffered(MAX_CONCURRENT_PAGE_FETCHES);

    let mut pages_done = 0usize;
    let mut current_ch: Option<usize> = None;
    let mut staged_chapter: Vec<StagedPage> = Vec::new();

    // Helper closure isn't async-friendly with mutable borrows, so inline flush logic via macro-free helper.
    while let Some((ch_idx, p_idx, res)) = page_stream.next().await {
        if cancel.load(AtomicOrdering::Relaxed) {
            abort_and_join_writer(tx, &abort, handle).await;
            bail!("Download cancelled.");
        }
        pages_done += 1;
        let bytes_delta = res.as_ref().map_or(0, |(b, _)| b.len() as u64);
        let frac = 0.05 + 0.93 * (pages_done as f32 / total_pages.max(1) as f32);
        let ch_label = chapter_labels.get(ch_idx).map_or("", String::as_str);
        on_progress(ComicVolumeProgress {
            frac,
            pages_done,
            pages_total: total_pages,
            bytes_delta,
            detail: format!("Ch. {ch_label} · {pages_done}/{total_pages} pages"),
        });

        current_ch = Some(ch_idx);
        staged_chapter.push((p_idx, res));

        // Because `.buffered()` yields in strict `(ch_idx, p_idx)` order, once we have collected
        // all pages for `ch_idx`, verify completeness (or retry via fallback) and stream straight
        // to the off-thread ZIP writer!
        if staged_chapter.len() >= chapter_page_counts[ch_idx] {
            let pages_to_send = resolve_staged_chapter(
                client,
                &volume.chapters[ch_idx],
                chapter_providers[ch_idx],
                std::mem::take(&mut staged_chapter),
                cancel,
            )
            .await;
            let pages_to_send = match pages_to_send {
                Ok(pages) => pages,
                Err(err) => {
                    abort_and_join_writer(tx, &abort, handle).await;
                    return Err(err);
                }
            };
            if pages_to_send.len() != chapter_page_counts[ch_idx]
                && tx
                    .send(ZipWriterCmd::SetChapterPageCount {
                        ch_idx,
                        count: pages_to_send.len(),
                    })
                    .await
                    .is_err()
            {
                abort_and_join_writer(tx, &abort, handle).await;
                bail!("CBZ writer closed unexpectedly.");
            }
            for (out_p_idx, data) in pages_to_send.into_iter().enumerate() {
                if tx
                    .send(ZipWriterCmd::Page(ZipPageMsg {
                        ch_idx,
                        p_idx: out_p_idx,
                        data: Some(data),
                    }))
                    .await
                    .is_err()
                {
                    drop(tx);
                    let writer_res = tokio::task::spawn_blocking(move || handle.join())
                        .await
                        .map_err(|e| anyhow::anyhow!("CBZ writer join error: {e}"))?
                        .map_err(|_| anyhow::anyhow!("CBZ writer thread panicked"))?;
                    writer_res?;
                    bail!("CBZ writer closed unexpectedly.");
                }
            }
            current_ch = None;
        }
    }

    if let Some(ch_idx) = current_ch
        && !staged_chapter.is_empty()
    {
        let pages_to_send = match resolve_staged_chapter(
            client,
            &volume.chapters[ch_idx],
            chapter_providers[ch_idx],
            std::mem::take(&mut staged_chapter),
            cancel,
        )
        .await
        {
            Ok(pages) => pages,
            Err(err) => {
                abort_and_join_writer(tx, &abort, handle).await;
                return Err(err);
            }
        };
        for (out_p_idx, data) in pages_to_send.into_iter().enumerate() {
            if tx
                .send(ZipWriterCmd::Page(ZipPageMsg {
                    ch_idx,
                    p_idx: out_p_idx,
                    data: Some(data),
                }))
                .await
                .is_err()
            {
                abort_and_join_writer(tx, &abort, handle).await;
                bail!("CBZ writer closed unexpectedly.");
            }
        }
    }

    if cancel.load(AtomicOrdering::Relaxed) {
        abort_and_join_writer(tx, &abort, handle).await;
        bail!("Download cancelled.");
    }

    on_progress(ComicVolumeProgress {
        frac: 0.99,
        pages_done: total_pages,
        pages_total: total_pages,
        bytes_delta: 0,
        detail: "Finalizing CBZ volume…".to_owned(),
    });

    // Signal EOF to writer thread and await flush + central directory write off-Tokio.
    drop(tx);
    let (total_pages_written, per_chapter_written) =
        tokio::task::spawn_blocking(move || handle.join())
            .await
            .map_err(|e| anyhow::anyhow!("CBZ writer join error: {e}"))?
            .map_err(|_| anyhow::anyhow!("CBZ writer thread panicked"))??;

    for (ch_idx, written) in per_chapter_written.into_iter().enumerate() {
        if written == 0 {
            let chapter = &volume.chapters[ch_idx];
            bail!(
                "Couldn't download any pages for {} ({}).",
                volume.title,
                chapter.display_title
            );
        }
    }

    if total_pages_written == 0 {
        bail!("No comic pages were downloaded for {}.", volume.title);
    }

    Ok(())
}

async fn resolve_staged_chapter(
    client: &Client,
    chapter: &ComicChapter,
    provider_used: HiddenComicProvider,
    staged: Vec<StagedPage>,
    cancel: &AtomicBool,
) -> Result<Vec<ImagePayload>> {
    let mut failed_idx: Option<(usize, String)> = None;
    let mut ok_pages = Vec::with_capacity(staged.len());
    for (p_idx, res) in staged {
        match res {
            Ok(data) => ok_pages.push(data),
            Err(err) => {
                if failed_idx.is_none() {
                    failed_idx = Some((p_idx, err.to_string()));
                }
            }
        }
    }
    let Some((bad_page, reason)) = failed_idx else {
        return Ok(ok_pages);
    };
    if cancel.load(AtomicOrdering::Relaxed) {
        bail!("Download cancelled.");
    }
    if !chapter.fallback_sources.is_empty()
        && let Ok(fallback_pages) =
            download_chapter_pages_from_fallback(client, chapter, provider_used, cancel).await
    {
        return Ok(fallback_pages);
    }
    bail!(
        "Couldn't download page {} of {} ({reason}).",
        bad_page + 1,
        chapter.display_title
    )
}

async fn wait_for_cancel(cancel: &AtomicBool) {
    while !cancel.load(AtomicOrdering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn read_image_bytes_capped(
    mut resp: reqwest::Response,
    max_bytes: usize,
    cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    if let Some(cl) = resp.content_length()
        && cl > max_bytes as u64
    {
        bail!("Page image exceeded size limit.");
    }
    let mut buf = Vec::with_capacity(
        resp.content_length()
            .map_or(64 * 1024, |n| (n as usize).min(max_bytes)),
    );
    loop {
        if cancel.load(AtomicOrdering::Relaxed) {
            bail!("Download cancelled.");
        }
        let next_chunk = tokio::select! {
            biased;
            () = wait_for_cancel(cancel) => bail!("Download cancelled."),
            chunk = resp.chunk() => chunk,
        };
        match next_chunk {
            Ok(Some(chunk)) => {
                if buf.len().saturating_add(chunk.len()) > max_bytes {
                    bail!("Page image exceeded size limit.");
                }
                buf.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(err) => {
                if err.is_timeout() {
                    bail!("Page download timed out.");
                }
                bail!("Page download interrupted.");
            }
        }
    }
    Ok(buf)
}

async fn fetch_image_with_retry(
    client: &Client,
    url: &str,
    referer: &str,
    cancel: &AtomicBool,
) -> Result<(Vec<u8>, &'static str)> {
    const TIMEOUT_SECS: [u64; 3] = [8, 15, 25];
    const BACKOFF_MS: [u64; 3] = [0, 120, 300];
    let mut last_err = anyhow::anyhow!("Couldn't fetch page image.");
    for attempt in 0..3 {
        if cancel.load(AtomicOrdering::Relaxed) {
            bail!("Download cancelled.");
        }
        if BACKOFF_MS[attempt] > 0 {
            tokio::select! {
                biased;
                () = wait_for_cancel(cancel) => bail!("Download cancelled."),
                () = tokio::time::sleep(Duration::from_millis(BACKOFF_MS[attempt])) => {}
            }
        }
        let mut req = client
            .get(url)
            .header(REFERER, referer)
            .header(
                ACCEPT,
                "image/webp,image/png,image/jpeg,image/gif,*/*;q=0.8",
            )
            .timeout(Duration::from_secs(TIMEOUT_SECS[attempt]));
        if let Some(ua) = user_agent_for_image_url(url) {
            req = req.header(USER_AGENT, ua);
        }
        let req_fut = req.send();
        let resp = tokio::select! {
            biased;
            () = wait_for_cancel(cancel) => bail!("Download cancelled."),
            r = req_fut => match r {
                Ok(r) => r,
                Err(err) => {
                    last_err = if err.is_timeout() {
                        anyhow::anyhow!("Page server timed out.")
                    } else if err.is_connect() {
                        anyhow::anyhow!("Couldn't connect to page server.")
                    } else {
                        anyhow::anyhow!("Page request failed.")
                    };
                    continue;
                }
            }
        };
        let status = resp.status();
        if !status.is_success() {
            last_err = anyhow::anyhow!("Page server returned HTTP {}.", status.as_u16());
            if status.as_u16() == 404 || status.as_u16() == 410 {
                break;
            }
            continue;
        }
        let bytes = match read_image_bytes_capped(resp, MAX_IMAGE_BYTES, cancel).await {
            Ok(b) => b,
            Err(err) => {
                if cancel.load(AtomicOrdering::Relaxed) {
                    return Err(err);
                }
                last_err = err;
                continue;
            }
        };
        if bytes.is_empty() {
            last_err = anyhow::anyhow!("Downloaded page image was empty.");
            continue;
        }
        if let Some(ext) = sniff_image_ext(&bytes) {
            return Ok((bytes, ext));
        }
        last_err = anyhow::anyhow!("Downloaded payload was not a supported image.");
    }
    Err(last_err)
}

pub(crate) fn sniff_image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        Some("jpg")
    } else if bytes.len() >= 8 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else if bytes.len() >= 6 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        Some("gif")
    } else if bytes.len() >= 2 && &bytes[0..2] == b"BM" {
        Some("bmp")
    } else {
        None
    }
}

fn build_comic_info_xml(
    series: &ComicSeriesResult,
    volume: &ComicVolume,
    has_front_cover: bool,
) -> String {
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ComicInfo>\n");
    xml.push_str(&format!(
        "  <Title>{}</Title>\n",
        xml_escape(volume.title.trim())
    ));
    if !series.title.trim().is_empty() {
        xml.push_str(&format!(
            "  <Series>{}</Series>\n",
            xml_escape(series.title.trim())
        ));
    }
    if !volume.volume_number.trim().is_empty() {
        xml.push_str(&format!(
            "  <Number>{}</Number>\n  <Volume>{}</Volume>\n",
            xml_escape(volume.volume_number.trim()),
            xml_escape(volume.volume_number.trim())
        ));
    }
    if !series.author.trim().is_empty() {
        xml.push_str(&format!(
            "  <Writer>{}</Writer>\n",
            xml_escape(series.author.trim())
        ));
    }
    if !series.description.trim().is_empty() {
        xml.push_str(&format!(
            "  <Summary>{}</Summary>\n",
            xml_escape(series.description.trim())
        ));
    }
    if !series.year.trim().is_empty()
        && let Ok(y) = series.year.trim().parse::<u32>()
    {
        xml.push_str(&format!("  <Year>{y}</Year>\n"));
    }
    if !series.language.trim().is_empty() {
        xml.push_str(&format!(
            "  <LanguageISO>{}</LanguageISO>\n",
            xml_escape(series.language.trim())
        ));
    }
    if !series.tags.is_empty() {
        xml.push_str(&format!(
            "  <Genre>{}</Genre>\n",
            xml_escape(&series.tags.join(", "))
        ));
    }
    let manga_tag = if series.direction.eq_ignore_ascii_case("rtl") {
        "YesAndRightToLeft"
    } else {
        "No"
    };
    xml.push_str(&format!("  <Manga>{manga_tag}</Manga>\n"));
    if has_front_cover {
        xml.push_str("  <Pages>\n    <Page Image=\"0\" Type=\"FrontCover\" />\n  </Pages>\n");
    }
    xml.push_str("</ComicInfo>\n");
    xml
}

fn sanitize_chapter_folder_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => ' ',
            _ => c,
        })
        .collect();
    let collapsed = collapse_ws(&cleaned);
    let truncated: String = collapsed.chars().take(64).collect();
    let trimmed = truncated.trim().trim_matches('.');
    if trimmed.is_empty() {
        "Chapter".to_owned()
    } else {
        trimmed.to_owned()
    }
}

// ============================================================================
// Lightweight HTML DOM Helpers (using html5ever / markup5ever_rcdom)
// ============================================================================

fn parse_html_dom(html: &str) -> RcDom {
    parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(html.as_bytes()))
        .unwrap_or_default()
}

fn collect_elements_by_tag(handle: &Handle, tag: &str, out: &mut Vec<Handle>) {
    if let NodeData::Element { ref name, .. } = handle.data
        && name.local.as_ref().eq_ignore_ascii_case(tag)
    {
        out.push(handle.clone());
    }
    for child in handle.children.borrow().iter() {
        collect_elements_by_tag(child, tag, out);
    }
}

fn element_attr(handle: &Handle, attr_name: &str) -> Option<String> {
    if let NodeData::Element { ref attrs, .. } = handle.data {
        for attr in attrs.borrow().iter() {
            if attr.name.local.as_ref().eq_ignore_ascii_case(attr_name) {
                return Some(attr.value.to_string());
            }
        }
    }
    None
}

fn element_has_class(handle: &Handle, class_name: &str) -> bool {
    element_attr(handle, "class").is_some_and(|c| {
        c.split_whitespace()
            .any(|tok| tok.eq_ignore_ascii_case(class_name))
    })
}

fn find_element_by_id(handle: &Handle, target_id: &str) -> Option<Handle> {
    if let NodeData::Element { .. } = handle.data
        && element_attr(handle, "id").is_some_and(|id| id == target_id)
    {
        return Some(handle.clone());
    }
    for child in handle.children.borrow().iter() {
        if let Some(found) = find_element_by_id(child, target_id) {
            return Some(found);
        }
    }
    None
}

fn absolutize_url(base: &str, href: &str) -> String {
    let trimmed = href.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_owned()
    } else if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else if trimmed.starts_with('/') {
        format!("{}{trimmed}", base.trim_end_matches('/'))
    } else {
        format!("{}/{trimmed}", base.trim_end_matches('/'))
    }
}

fn collect_text(handle: &Handle) -> String {
    let mut out = String::new();
    fn walk(h: &Handle, buf: &mut String) {
        match h.data {
            NodeData::Text { ref contents } => {
                buf.push_str(&contents.borrow());
                buf.push(' ');
            }
            NodeData::Element { ref name, .. } => {
                let tag = name.local.as_ref();
                if tag.eq_ignore_ascii_case("script") || tag.eq_ignore_ascii_case("style") {
                    return;
                }
                for child in h.children.borrow().iter() {
                    walk(child, buf);
                }
            }
            _ => {
                for child in h.children.borrow().iter() {
                    walk(child, buf);
                }
            }
        }
    }
    walk(handle, &mut out);
    out
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn capitalize_word(s: &str) -> String {
    let mut chars = s.trim().chars();
    match chars.next() {
        Some(c) => format!(
            "{}{}",
            c.to_uppercase(),
            chars.as_str().to_ascii_lowercase()
        ),
        None => String::new(),
    }
}

fn canonical_comic_key(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_chapter(
        provider: HiddenComicProvider,
        id: &str,
        raw_title: &str,
        explicit_vol: Option<&str>,
        pages: usize,
    ) -> ComicChapter {
        let (parsed_vol, key) = parse_chapter_label(raw_title, None, explicit_vol, 1);
        ComicChapter {
            provider,
            chapter_id: id.into(),
            chapter_url: format!("https://example.test/{id}"),
            raw_title: raw_title.into(),
            display_title: raw_title.into(),
            key,
            explicit_volume: parsed_vol,
            language: "en".into(),
            page_count_hint: pages,
            fallback_sources: Vec::new(),
        }
    }

    #[test]
    fn parses_funny_hakuneko_chapter_numbers_and_orders_correctly() {
        let cases = [
            "Prologue",
            "Chapter 0.5",
            "Chapter 1",
            "Vol. 14 Ch. 125",
            "Chapter 125.1",
            "Chapter 125.5 - Omake",
            "Chapter 125a",
            "Chapter 125b",
            "Chapter 126",
            "Group 2 Chapter 386",
        ];
        let keys: Vec<ChapterKey> = cases
            .iter()
            .enumerate()
            .map(|(i, s)| parse_chapter_label(s, None, None, i + 1).1)
            .collect();

        assert_eq!(keys[0].major, 0);
        assert_eq!(keys[1].display_number(), "0.5");
        assert_eq!(keys[3].display_number(), "125");
        assert_eq!(keys[4].display_number(), "125.1");
        assert_eq!(keys[5].display_number(), "125.5");
        assert_eq!(keys[6].display_number(), "125a");
        assert_eq!(keys[7].display_number(), "125b");
        assert_eq!(keys[8].display_number(), "126");
        assert_eq!(keys[9].display_number(), "386");

        // Verify strict ascending ordering: 0 < 0.5 < 1 < 125 < 125a < 125b < 125.1 < 125.5 < 126 < 386
        assert!(keys[0] < keys[1]);
        assert!(keys[1] < keys[2]);
        assert!(keys[2] < keys[3]);
        assert!(keys[3] < keys[4]);
        assert!(keys[4] < keys[5]);
        assert!(keys[5] < keys[8]);
        assert!(keys[6] < keys[7]);
        assert!(keys[8] < keys[9]);
    }

    #[test]
    fn reintegrates_decimal_chapter_into_preceding_volume_and_deduplicates_providers() {
        let chapters = vec![
            mk_chapter(
                HiddenComicProvider::WeebCentral,
                "wc-124",
                "Chapter 124",
                None,
                20,
            ),
            mk_chapter(
                HiddenComicProvider::WeebCentral,
                "wc-125",
                "Chapter 125",
                None,
                20,
            ),
            mk_chapter(
                HiddenComicProvider::MangaDex,
                "md-125",
                "Ch. 125",
                Some("14"),
                20,
            ),
            // Funny case: Ch. 125.5 has NO volume tag at the boundary between Vol 14 (125) and Vol 15 (126)!
            mk_chapter(
                HiddenComicProvider::WeebCentral,
                "wc-125.5",
                "Chapter 125.5 - Side Story",
                None,
                8,
            ),
            mk_chapter(
                HiddenComicProvider::MangaDex,
                "md-126",
                "Ch. 126",
                Some("15"),
                20,
            ),
            mk_chapter(
                HiddenComicProvider::MangaDex,
                "md-127",
                "Ch. 127",
                Some("15"),
                20,
            ),
        ];

        let mut md_map = HashMap::new();
        md_map.insert("124".to_owned(), "14".to_owned());
        md_map.insert("125".to_owned(), "14".to_owned());
        md_map.insert("126".to_owned(), "15".to_owned());
        md_map.insert("127".to_owned(), "15".to_owned());

        let vols = reintegrate_chapters_into_volumes(
            "Test Manga",
            None,
            chapters,
            &md_map,
            &HashMap::new(),
            None,
        );
        assert_eq!(vols.len(), 2);
        assert_eq!(vols[0].volume_number, "14");
        let v14_nums: Vec<String> = vols[0]
            .chapters
            .iter()
            .map(|c| c.key.display_number())
            .collect();
        assert_eq!(v14_nums, vec!["124", "125", "125.5"]);
        // Chapter 125 should prefer WeebCentral primary with MangaDex as fallback!
        assert_eq!(
            vols[0].chapters[1].provider,
            HiddenComicProvider::WeebCentral
        );
        assert_eq!(vols[0].chapters[1].fallback_sources.len(), 1);
        assert_eq!(
            vols[0].chapters[1].fallback_sources[0].0,
            HiddenComicProvider::MangaDex
        );

        assert_eq!(vols[1].volume_number, "15");
        let v15_nums: Vec<String> = vols[1]
            .chapters
            .iter()
            .map(|c| c.key.display_number())
            .collect();
        assert_eq!(v15_nums, vec!["126", "127"]);
    }

    #[test]
    fn auto_chunking_never_splits_fractional_chapter_from_parent_chapter() {
        let mut chapters = Vec::new();
        for i in 1..=22 {
            chapters.push(mk_chapter(
                HiddenComicProvider::WeebCentral,
                &format!("c-{i}"),
                &format!("Chapter {i}"),
                None,
                18,
            ));
            if i == 10 {
                chapters.push(mk_chapter(
                    HiddenComicProvider::WeebCentral,
                    "c-10.5",
                    "Chapter 10.5 - Bonus",
                    None,
                    6,
                ));
            }
        }

        let vols = reintegrate_chapters_into_volumes(
            "Webtoon Saga",
            None,
            chapters,
            &HashMap::new(),
            &HashMap::new(),
            None,
        );
        assert_eq!(vols.len(), 2);
        // Volume 1 must contain 1..=10 AND 10.5 together!
        assert_eq!(
            vols[0].chapters.last().unwrap().key.display_number(),
            "10.5"
        );
        assert_eq!(vols[1].chapters.first().unwrap().key.display_number(), "11");
    }

    #[test]
    fn groups_trailing_uncollected_chapters_into_sequential_volumes() {
        let mut chapters = Vec::new();
        for i in 1..=8 {
            chapters.push(mk_chapter(
                HiddenComicProvider::MangaDex,
                &format!("c-{i}"),
                &format!("Ch. {i}"),
                Some("1"),
                20,
            ));
        }
        // 12 uncollected chapters after Vol. 1
        for i in 9..=20 {
            chapters.push(mk_chapter(
                HiddenComicProvider::MangaDex,
                &format!("c-{i}"),
                &format!("Ch. {i}"),
                None,
                20,
            ));
        }

        let vols = reintegrate_chapters_into_volumes(
            "Ongoing Hit",
            None,
            chapters,
            &HashMap::new(),
            &HashMap::new(),
            None,
        );
        assert_eq!(vols.len(), 3);
        assert_eq!(vols[0].volume_number, "1");
        assert!(!vols[0].is_estimated);
        assert_eq!(vols[1].volume_number, "2");
        assert!(vols[1].is_estimated);
        assert_eq!(vols[2].volume_number, "3");
        assert!(vols[2].is_estimated);
    }

    #[test]
    fn chapter_label_ignores_parenthesized_release_year_in_fallback() {
        let (_, key) = parse_chapter_label("Special Story (2024)", None, None, 15);
        assert_eq!(key.major, 15);
        assert!(key.is_extra);
    }

    #[test]
    fn expected_volume_count_guides_monthly_manga_auto_chunking() {
        // Monthly manga with 108 chapters and 27 expected volumes -> ~4 chapters/vol (~27 volumes).
        let chapters: Vec<ComicChapter> = (1..=108)
            .map(|i| {
                mk_chapter(
                    HiddenComicProvider::WeebCentral,
                    &format!("c-{i}"),
                    &format!("Chapter {i}"),
                    None,
                    40,
                )
            })
            .collect();
        let vols = reintegrate_chapters_into_volumes(
            "Monthly Epic",
            None,
            chapters,
            &HashMap::new(),
            &HashMap::new(),
            Some(27),
        );
        assert!((26..=28).contains(&vols.len()), "got {} vols", vols.len());
    }

    #[test]
    fn image_referer_maps_all_known_cdns() {
        assert_eq!(
            referer_for_image_url("https://cdn.readdetectiveconan.com/file/mangap/1.jpg"),
            Some("https://mangapill.com/")
        );
        assert_eq!(
            referer_for_image_url("https://temp.compsci88.com/cover/normal/01.webp"),
            Some("https://weebcentral.com/")
        );
        assert_eq!(
            referer_for_image_url("https://webtoon-phinf.pstatic.net/2025/95.jpg"),
            Some("https://www.webtoons.com/")
        );
        assert_eq!(
            referer_for_image_url("https://i1.mangakatana.com/token/abc/0.jpg"),
            Some("https://mangakatana.com/")
        );
        assert_eq!(
            referer_for_image_url("https://cdn.onepiecechapters.com/file/CDN-M-A-N/01.png"),
            Some("https://tcbonepiecechapters.com/")
        );
        assert_eq!(
            user_agent_for_image_url("https://uploads.mangadex.org/covers/abc/def.jpg.512.jpg"),
            Some(MANGADEX_USER_AGENT)
        );
        assert_eq!(
            user_agent_for_image_url("https://temp.compsci88.com/cover/normal/01.webp"),
            None
        );
        assert_eq!(
            mangadex_thumb_256_url("https://uploads.mangadex.org/covers/abc/def.jpg.512.jpg")
                .as_deref(),
            Some("https://uploads.mangadex.org/covers/abc/def.jpg.256.jpg")
        );
        assert_eq!(
            mangadex_thumb_256_url("https://temp.compsci88.com/cover/normal/01.512.jpg"),
            None
        );
    }

    #[test]
    fn parses_new_hakuneko_provider_html_fixtures() {
        let mk_html = r#"
            <div id="book_list">
                <div class="item">
                    <img src="https://mangakatana.com/imgs/cover/1.jpg">
                    <h3 class="title"><a href="https://mangakatana.com/manga/berserk.1087">Berserk</a></h3>
                </div>
            </div>
        "#;
        let mk = parse_mangakatana_search_html(
            "https://mangakatana.com/?search=berserk&search_by=book_name",
            mk_html,
        );
        assert_eq!(mk.len(), 1);
        assert_eq!(mk[0].title, "Berserk");
        assert_eq!(
            mk[0].cover_url.as_deref(),
            Some("https://mangakatana.com/imgs/cover/1.jpg")
        );

        let mk_pages = parse_mangakatana_chapter_pages_html(
            r#"<script>var thzq=['https://i1.mangakatana.com/0.jpg','https://i1.mangakatana.com/1.jpg'];</script>"#,
        );
        assert_eq!(mk_pages.len(), 2);

        let wt_html = r#"
            <a href="https://www.webtoons.com/en/fantasy/tower-of-god/list?title_no=95" class="link _card_item" data-title-no="95">
                <img src="https://webtoon-phinf.pstatic.net/95.jpg">
                <div class="info_text">
                    <strong class="title">Tower of God</strong>
                    <div class="author">SIU</div>
                </div>
            </a>
        "#;
        let wt = parse_webtoons_search_html(wt_html);
        assert_eq!(wt.len(), 1);
        assert_eq!(wt[0].title, "Tower of God");
        assert_eq!(wt[0].author, "SIU");
        assert_eq!(wt[0].direction, "ltr");

        let madara_html = r#"
            <div class="reading-content">
                <img class="wp-manga-chapter-img" data-src="  https://www.mangaread.org/uploads/1.webp  " />
                <img class="wp-manga-chapter-img" src="https://www.mangaread.org/uploads/2.webp" />
            </div>
        "#;
        let madara_pages = parse_madara_chapter_pages_html(madara_html);
        assert_eq!(
            madara_pages,
            vec![
                "https://www.mangaread.org/uploads/1.webp",
                "https://www.mangaread.org/uploads/2.webp"
            ]
        );
    }

    #[test]
    fn streaming_cbz_writer_reorders_out_of_order_pages_strictly() {
        let dir = std::env::temp_dir().join(format!(
            "kindle-thing-cbz-stream-test-{}",
            Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).unwrap();
        let cbz_path = dir.join("vol1.cbz");

        let writer = spawn_streaming_cbz_writer(
            cbz_path.clone(),
            Some((b"cover-bytes".to_vec(), "jpg")),
            "<ComicInfo><Title>Vol 1</Title></ComicInfo>".to_owned(),
            vec!["001 - Ch 1".to_owned(), "002 - Ch 2".to_owned()],
            vec![3, 2],
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();

        // Send pages completely out of order across both chapters, including one failed (None) page!
        let messages = vec![
            ZipPageMsg {
                ch_idx: 1,
                p_idx: 1,
                data: Some((b"ch2-p2".to_vec(), "png")),
            },
            ZipPageMsg {
                ch_idx: 0,
                p_idx: 2,
                data: Some((b"ch1-p3".to_vec(), "jpg")),
            },
            ZipPageMsg {
                ch_idx: 0,
                p_idx: 1,
                data: None, // simulated failed page
            },
            ZipPageMsg {
                ch_idx: 1,
                p_idx: 0,
                data: Some((b"ch2-p1".to_vec(), "png")),
            },
            ZipPageMsg {
                ch_idx: 0,
                p_idx: 0,
                data: Some((b"ch1-p1".to_vec(), "jpg")),
            },
        ];
        for msg in messages {
            writer.tx.send_blocking(ZipWriterCmd::Page(msg)).unwrap();
        }
        drop(writer.tx);

        let (total_written, per_ch) = writer.handle.join().unwrap().unwrap();
        assert_eq!(total_written, 4);
        assert_eq!(per_ch, vec![2, 2]);

        let file = File::open(&cbz_path).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let mut names = Vec::new();
        for i in 0..archive.len() {
            names.push(archive.by_index(i).unwrap().name().unwrap().into_owned());
        }
        assert_eq!(
            names,
            vec![
                "000 - Cover/0000.jpg",
                "ComicInfo.xml",
                "001 - Ch 1/0001.jpg",
                "001 - Ch 1/0003.jpg",
                "002 - Ch 2/0001.png",
                "002 - Ch 2/0002.png",
            ]
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
