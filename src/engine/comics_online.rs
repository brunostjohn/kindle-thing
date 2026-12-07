use crate::engine::{doc_formats::xml_escape, zlibrary::sanitize_filename};
use anyhow::{Context, Result, bail};
use futures::stream::{self, StreamExt as _};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use regex::Regex;
use reqwest::{
    Client,
    header::{ACCEPT, REFERER},
};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::{BufWriter, Cursor, Write as _},
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering},
    },
    time::Duration,
};
use url::Url;
use uuid::Uuid;

const DEFAULT_CHAPTERS_PER_VOLUME: usize = 10;
const MAX_CONCURRENT_PAGE_FETCHES: usize = 4;
const MAX_IMAGE_BYTES: usize = 25 * 1024 * 1024;

/// Hidden backend provider kinds (inspired by HakuNeko/HaruNeko connectors).
/// Never displayed directly to end users.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HiddenComicProvider {
    WeebCentral,
    MangaDex,
    MangaPill,
}

impl HiddenComicProvider {
    fn priority(self) -> u8 {
        match self {
            Self::WeebCentral => 0,
            Self::MangaDex => 1,
            Self::MangaPill => 2,
        }
    }

    fn referer(self) -> &'static str {
        match self {
            Self::WeebCentral => "https://weebcentral.com/",
            Self::MangaDex => "https://mangadex.org/",
            Self::MangaPill => "https://mangapill.com/",
        }
    }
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

/// Search across hidden HakuNeko-style comic/manga connectors concurrently, merge & deduplicate
/// results by canonical title, and enrich metadata/covers so the UI looks great while keeping
/// underlying sources completely hidden.
pub async fn search_comics(client: &Client, query: &str) -> Vec<ComicSeriesResult> {
    let q = query.trim();
    if q.is_empty() {
        return Vec::new();
    }

    let (md_res, wc_res, mp_res) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(8), search_mangadex(client, q)),
        tokio::time::timeout(Duration::from_secs(8), search_weebcentral(client, q)),
        tokio::time::timeout(Duration::from_secs(8), search_mangapill(client, q)),
    );

    let mut raw: Vec<ComicSeriesResult> = Vec::new();
    if let Ok(Ok(items)) = wc_res {
        raw.extend(items);
    }
    if let Ok(Ok(items)) = md_res {
        raw.extend(items);
    }
    if let Ok(Ok(items)) = mp_res {
        raw.extend(items);
    }

    merge_and_rank_comic_results(raw, q)
}

fn merge_and_rank_comic_results(
    raw: Vec<ComicSeriesResult>,
    query: &str,
) -> Vec<ComicSeriesResult> {
    let mut merged: Vec<ComicSeriesResult> = Vec::new();
    let mut key_to_idx: HashMap<String, usize> = HashMap::new();

    for item in raw {
        let primary_key = canonical_comic_key(&item.title);
        if primary_key.is_empty() {
            continue;
        }

        let existing_idx = key_to_idx.get(&primary_key).copied().or_else(|| {
            item.alt_titles
                .iter()
                .map(|a| canonical_comic_key(a))
                .find_map(|k| key_to_idx.get(&k).copied())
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
                for tag in item.tags {
                    if !dst.tags.iter().any(|t| t.eq_ignore_ascii_case(&tag)) {
                        dst.tags.push(tag);
                    }
                }
            }
            if dst.mangadex_id.is_none() && item.mangadex_id.is_some() {
                dst.mangadex_id = item.mangadex_id;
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
                    key_to_idx.entry(ak).or_insert(idx);
                }
            }
        } else {
            let idx = merged.len();
            key_to_idx.insert(primary_key, idx);
            for alt in &item.alt_titles {
                let ak = canonical_comic_key(alt);
                if !ak.is_empty() {
                    key_to_idx.entry(ak).or_insert(idx);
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
            let has_meta = u32::from(!c.description.is_empty())
                + u32::from(!c.author.is_empty())
                + u32::from(c.cover_url.is_some());
            (exact * 10 + starts * 5 + overlap, c.sources.len() as u32, usize::from(c.mangadex_id.is_some()), has_meta)
        };
        score(b).cmp(&score(a)).then_with(|| a.title.cmp(&b.title))
    });

    merged.truncate(24);
    merged
}

/// Fetch complete series metadata, chapters across hidden providers (with transparent fallback),
/// official MangaDex volume mapping + official per-volume covers, and reintegrate chapters into
/// clean volumes!
pub async fn load_comic_series_details(
    client: &Client,
    series: &ComicSeriesResult,
) -> Result<ComicSeriesDetails> {
    let mut enriched = series.clone();

    // Enrich metadata from WeebCentral series page if present and metadata is still sparse.
    if let Some(wc_src) = enriched
        .sources
        .iter()
        .find(|s| s.provider == HiddenComicProvider::WeebCentral)
        .cloned()
        && (enriched.description.is_empty()
            || enriched.author.is_empty()
            || enriched.tags.is_empty())
        && let Ok(Ok(meta)) = tokio::time::timeout(
            Duration::from_secs(8),
            fetch_weebcentral_series_meta(client, &wc_src.series_url),
        )
        .await
    {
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
                "manhwa" | "manhua" | "comic" | "oel"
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

    // If we don't yet have a MangaDex ID for volume boundaries & volume covers, do a quick
    // best-effort silent lookup by exact title.
    if enriched.mangadex_id.is_none()
        && let Ok(Ok(md_matches)) =
            tokio::time::timeout(Duration::from_secs(6), search_mangadex(client, &enriched.title))
                .await
    {
        let target_key = canonical_comic_key(&enriched.title);
        if let Some(matched) = md_matches.into_iter().find(|m| {
            canonical_comic_key(&m.title) == target_key
                || m.alt_titles
                    .iter()
                    .any(|a| canonical_comic_key(a) == target_key)
        }) {
            enriched.mangadex_id = matched.mangadex_id;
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
    }

    // Fetch chapters from all attached hidden providers concurrently, PLUS MangaDex official
    // volume map & per-volume covers in parallel!
    let md_id_clone = enriched.mangadex_id.clone();
    let volume_meta_fut = async {
        let Some(ref md_id) = md_id_clone else {
            return (HashMap::new(), HashMap::new());
        };
        let (agg, covs) = tokio::join!(
            tokio::time::timeout(
                Duration::from_secs(8),
                fetch_mangadex_volume_map(client, md_id)
            ),
            tokio::time::timeout(
                Duration::from_secs(8),
                fetch_mangadex_volume_covers(client, md_id)
            ),
        );
        let vol_map = agg.ok().and_then(Result::ok).unwrap_or_default();
        let cover_map = covs.ok().and_then(Result::ok).unwrap_or_default();
        (vol_map, cover_map)
    };

    let sources = enriched.sources.clone();
    let chapters_fut = async {
        let futs = sources.iter().map(|src| async move {
            let res = tokio::time::timeout(
                Duration::from_secs(15),
                fetch_chapters_for_source(client, src),
            )
            .await;
            match res {
                Ok(Ok(chs)) => chs,
                _ => Vec::new(),
            }
        });
        futures::future::join_all(futs).await
    };

    let ((md_volume_map, md_volume_covers), chapter_lists) =
        tokio::join!(volume_meta_fut, chapters_fut);

    let all_chapters: Vec<ComicChapter> = chapter_lists.into_iter().flatten().collect();
    if all_chapters.is_empty() {
        bail!(
            "Couldn't find downloadable chapters for \"{}\".",
            enriched.title
        );
    }

    let volumes = reintegrate_chapters_into_volumes(
        &enriched.title,
        enriched.cover_url.as_deref(),
        all_chapters,
        &md_volume_map,
        &md_volume_covers,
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
        HiddenComicProvider::WeebCentral => fetch_weebcentral_chapters(client, &src.series_id).await,
        HiddenComicProvider::MangaDex => fetch_mangadex_chapters(client, &src.series_id).await,
        HiddenComicProvider::MangaPill => fetch_mangapill_chapters(client, &src.series_url).await,
    }
}

// ============================================================================
// Chapter Number Parsing & 3-Tier Volume Reintegration Engine
// ============================================================================

fn vol_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:\bvol(?:ume)?\.?\s*|\bv)(\d+(?:\.\d+)?)").expect("valid vol regex")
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
    if let Some(ch_str) = explicit_chapter_str.map(str::trim).filter(|s| !s.is_empty())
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

    // 5. Bare leading number ("125.5 - Side Story") or any number after removing volume tag.
    let without_vol = vol_regex().replace_all(&cleaned_title, " ");
    if let Some(caps) = bare_num_regex().captures(&without_vol)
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
    if let Some(caps) = any_num_regex().captures(&without_vol)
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
        return Some(trimmed.trim_end_matches('0').trim_end_matches('.').to_owned());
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
) -> Vec<ComicVolume> {
    if raw_chapters.is_empty() {
        return Vec::new();
    }

    // Step 1: Group duplicate chapters by canonical ChapterKey (keeping alternates as fallbacks).
    let mut by_key: BTreeMap<ChapterKey, Vec<ComicChapter>> = BTreeMap::new();
    for ch in raw_chapters {
        by_key.entry(ch.key.clone()).or_default().push(ch);
    }

    let mut deduped: Vec<ComicChapter> = Vec::with_capacity(by_key.len());
    for (_, mut group) in by_key {
        // Carry forward any explicit volume tag known by any provider for this chapter.
        let shared_vol = group
            .iter()
            .find_map(|c| c.explicit_volume.clone());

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

    if tagged_count == 0 {
        return chunk_into_auto_volumes(
            series_title,
            series_cover,
            deduped,
            1,
            DEFAULT_CHAPTERS_PER_VOLUME,
            volume_covers,
        );
    }

    // Compute median chapters-per-official-volume so trailing uncollected volumes match the series's
    // real volume density (e.g. ~8 chapters/vol for monthly manga, ~10 for weekly manga).
    let mut official_counts: HashMap<String, usize> = HashMap::new();
    for ch in &deduped {
        if let Some(ref v) = ch.explicit_volume {
            *official_counts.entry(v.clone()).or_insert(0) += 1;
        }
    }
    let mut counts_vec: Vec<usize> = official_counts.values().copied().filter(|&n| n >= 2).collect();
    counts_vec.sort_unstable();
    let typical_vol_size = if counts_vec.is_empty() {
        DEFAULT_CHAPTERS_PER_VOLUME
    } else {
        counts_vec[counts_vec.len() / 2].clamp(6, 12)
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
            if is_attached_extra && let Some(ref last_vol) = deduped[last_official_idx].explicit_volume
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
                            pv
                        } else {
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
        let extra_vols = chunk_into_auto_volumes(
            series_title,
            series_cover,
            trailing_uncollected,
            max_official_vol_num + 1,
            typical_vol_size,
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
        format!("{} chapters · incl. {extra_count} extra{}", chapters.len(), if extra_count == 1 { "" } else { "s" })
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
        .append_pair("order[relevance]", "desc");

    let resp = client
        .get(url)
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

        let desc_map = attrs.get("description").and_then(serde_json::Value::as_object);
        let description = pick_md_localized(desc_map, &["en", "en-us"]);
        let year = attrs
            .get("year")
            .and_then(serde_json::Value::as_i64)
            .filter(|&y| y > 0)
            .map(|y| y.to_string())
            .unwrap_or_default();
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
                let kind = rel.get("type").and_then(serde_json::Value::as_str).unwrap_or("");
                if (kind == "author" || kind == "artist")
                    && let Some(name) = rel
                        .get("attributes")
                        .and_then(|a| a.get("name"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    && !authors.iter().any(|a: &String| a.eq_ignore_ascii_case(name))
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
    let mut url = Url::parse(&format!(
        "https://api.mangadex.org/manga/{manga_id}/aggregate"
    ))?;
    url.query_pairs_mut()
        .append_pair("translatedLanguage[]", "en");

    let resp = client
        .get(url)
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
        let Some(chapters) = vol_obj.get("chapters").and_then(serde_json::Value::as_object) else {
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
    let mut url = Url::parse("https://api.mangadex.org/cover")?;
    url.query_pairs_mut()
        .append_pair("manga[]", manga_id)
        .append_pair("limit", "100")
        .append_pair("order[volume]", "asc");

    let resp = client
        .get(url)
        .header(ACCEPT, "application/json")
        .send()
        .await?;
    if !resp.status().is_success() {
        return Ok(HashMap::new());
    }
    let json: serde_json::Value = resp.json().await?;
    let Some(data) = json.get("data").and_then(serde_json::Value::as_array) else {
        return Ok(HashMap::new());
    };

    let mut ranked: HashMap<String, (u8, String)> = HashMap::new();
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
        let cover_url = format!("https://uploads.mangadex.org/covers/{manga_id}/{fname}.512.jpg");
        ranked
            .entry(vol)
            .and_modify(|cur| {
                if rank < cur.0 {
                    *cur = (rank, cover_url.clone());
                }
            })
            .or_insert((rank, cover_url));
    }

    Ok(ranked.into_iter().map(|(k, (_, v))| (k, v)).collect())
}

async fn fetch_mangadex_chapter_pages(client: &Client, chapter_id: &str) -> Result<Vec<String>> {
    let url = format!("https://api.mangadex.org/at-home/server/{chapter_id}");
    let resp = client
        .get(&url)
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
            if let Some(y) = text.split_whitespace().find(|w| w.len() == 4 && w.chars().all(|c| c.is_ascii_digit())) {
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

async fn fetch_weebcentral_chapters(
    client: &Client,
    series_id: &str,
) -> Result<Vec<ComicChapter>> {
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
                !t.is_empty()
                    && !t.eq_ignore_ascii_case("last read")
                    && !t.contains("Last Read")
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

async fn fetch_weebcentral_chapter_pages(
    client: &Client,
    chapter_id: &str,
) -> Result<Vec<String>> {
    let url = format!(
        "https://weebcentral.com/chapters/{chapter_id}/images?is_prev=False&current_page=1&reading_style=long_strip"
    );
    let resp = client
        .get(&url)
        .header(REFERER, format!("https://weebcentral.com/chapters/{chapter_id}"))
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
            })
        })
        .take(18)
        .collect()
}

async fn fetch_mangapill_chapters(
    client: &Client,
    series_url: &str,
) -> Result<Vec<ComicChapter>> {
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

async fn fetch_mangapill_chapter_pages(
    client: &Client,
    chapter_url: &str,
) -> Result<Vec<String>> {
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

async fn fetch_chapter_pages_with_fallback(
    client: &Client,
    chapter: &ComicChapter,
) -> Result<(HiddenComicProvider, Vec<String>)> {
    let mut attempts: Vec<(HiddenComicProvider, &str, &str)> = vec![(
        chapter.provider,
        chapter.chapter_id.as_str(),
        chapter.chapter_url.as_str(),
    )];
    for (prov, id, url) in &chapter.fallback_sources {
        attempts.push((*prov, id.as_str(), url.as_str()));
    }

    let mut last_err = anyhow::anyhow!("No source available for chapter.");
    for (provider, ch_id, ch_url) in attempts {
        let res = match provider {
            HiddenComicProvider::MangaDex => fetch_mangadex_chapter_pages(client, ch_id).await,
            HiddenComicProvider::WeebCentral => {
                fetch_weebcentral_chapter_pages(client, ch_id).await
            }
            HiddenComicProvider::MangaPill => fetch_mangapill_chapter_pages(client, ch_url).await,
        };
        match res {
            Ok(urls) if !urls.is_empty() => return Ok((provider, urls)),
            Ok(_) => last_err = anyhow::anyhow!("Chapter had 0 pages."),
            Err(err) => last_err = err,
        }
    }
    Err(last_err)
}

// ============================================================================
// CBZ Volume Downloader & Assembler (with ComicInfo.xml + Chapter Subfolders)
// ============================================================================

/// Download every chapter in `volume` (with bounded page concurrency and per-chapter hidden
/// source fallback) and package them into an atomic `.cbz` archive with per-chapter subfolders
/// (for clickable Kindle KFX TOC) + official volume cover + rich `ComicInfo.xml` metadata.
pub async fn download_comic_volume_to_cbz<F>(
    client: &Client,
    series: &ComicSeriesResult,
    volume: &ComicVolume,
    dest_root: &Path,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(f32, &str),
{
    if volume.chapters.is_empty() {
        bail!("Volume \"{}\" has no chapters to download.", volume.title);
    }

    let series_folder = dest_root.join(sanitize_filename(&series.title));
    fs::create_dir_all(&series_folder)?;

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
            crate::platform::replace_file(&pending_path, &final_path)?;
            Ok(final_path)
        }
        Err(err) => {
            let _ = fs::remove_file(&pending_path);
            Err(err)
        }
    }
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
    F: FnMut(f32, &str),
{
    let total_chapters = volume.chapters.len();

    // Fetch official volume cover (best-effort) so page 0 is the clean tankobon cover.
    let mut cover_bytes: Option<(Vec<u8>, &'static str)> = None;
    if let Some(ref cov_url) = volume.cover_url {
        on_progress(0.01, "Fetching volume cover…");
        if let Ok((bytes, ext)) = fetch_image_with_retry(client, cov_url, "https://mangadex.org/", cancel).await {
            cover_bytes = Some((bytes, ext));
        }
    }

    let file = File::create(pending_path)
        .with_context(|| format!("Couldn't create CBZ {}", pending_path.display()))?;
    let mut zip = zip::ZipWriter::new(BufWriter::with_capacity(256 * 1024, file));
    let stored = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored);
    let deflated = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    let has_front_cover = cover_bytes.is_some();
    if let Some((bytes, ext)) = cover_bytes {
        zip.start_file(format!("000 - Cover/0000.{ext}"), stored)?;
        zip.write_all(&bytes)?;
    }

    let comic_info_xml = build_comic_info_xml(series, volume, has_front_cover);
    zip.start_file("ComicInfo.xml", deflated)?;
    zip.write_all(comic_info_xml.as_bytes())?;

    let mut total_pages_written = 0usize;

    for (ch_idx, chapter) in volume.chapters.iter().enumerate() {
        if cancel.load(AtomicOrdering::Relaxed) {
            bail!("Download cancelled.");
        }
        let ch_num_display = ch_idx + 1;
        let ch_base = 0.03 + 0.95 * (ch_idx as f32 / total_chapters.max(1) as f32);
        let ch_span = 0.95 / total_chapters.max(1) as f32;
        on_progress(
            ch_base,
            &format!(
                "Ch. {} ({ch_num_display}/{total_chapters}) · loading pages…",
                chapter.key.display_number()
            ),
        );

        let (provider_used, page_urls) = fetch_chapter_pages_with_fallback(client, chapter).await?;
        let referer = provider_used.referer();
        let page_count = page_urls.len();
        let done_pages = AtomicUsize::new(0);

        // Fetch chapter pages with bounded concurrency while preserving exact page order.
        type PageFetchOutcome = (usize, Result<(Vec<u8>, &'static str)>);
        let mut results: Vec<PageFetchOutcome> =
            stream::iter(page_urls.into_iter().enumerate())
                .map(|(p_idx, url)| {
                    let client = client.clone();
                    let done_ref = &done_pages;
                    async move {
                        let res = fetch_image_with_retry(&client, &url, referer, cancel).await;
                        done_ref.fetch_add(1, AtomicOrdering::Relaxed);
                        (p_idx, res)
                    }
                })
                .buffer_unordered(MAX_CONCURRENT_PAGE_FETCHES)
                .collect()
                .await;

        if cancel.load(AtomicOrdering::Relaxed) {
            bail!("Download cancelled.");
        }

        results.sort_by_key(|(idx, _)| *idx);
        let ch_folder = format!(
            "{:03} - {}",
            ch_idx + 1,
            sanitize_chapter_folder_name(&chapter.display_title)
        );
        let mut chapter_pages = 0usize;
        for (p_idx, res) in results {
            match res {
                Ok((bytes, ext)) => {
                    zip.start_file(format!("{ch_folder}/{:04}.{ext}", p_idx + 1), stored)?;
                    zip.write_all(&bytes)?;
                    chapter_pages += 1;
                    total_pages_written += 1;
                }
                Err(err) => {
                    // Fail only if cancellation happened or the whole chapter has zero pages.
                    if cancel.load(AtomicOrdering::Relaxed) {
                        return Err(err);
                    }
                }
            }
        }
        if chapter_pages == 0 {
            bail!(
                "Couldn't download any pages for {} ({}).",
                volume.title,
                chapter.display_title
            );
        }

        on_progress(
            ch_base + ch_span,
            &format!(
                "Ch. {} ({ch_num_display}/{total_chapters}) · {page_count} pages",
                chapter.key.display_number()
            ),
        );
    }

    if total_pages_written == 0 {
        bail!("No comic pages were downloaded for {}.", volume.title);
    }

    on_progress(0.99, "Packaging CBZ volume…");
    let mut writer = zip.finish()?;
    writer.flush()?;
    Ok(())
}

async fn fetch_image_with_retry(
    client: &Client,
    url: &str,
    referer: &str,
    cancel: &AtomicBool,
) -> Result<(Vec<u8>, &'static str)> {
    let mut last_err = anyhow::anyhow!("Failed fetching image {url}");
    for attempt in 0..3 {
        if cancel.load(AtomicOrdering::Relaxed) {
            bail!("Download cancelled.");
        }
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(350 * (1u64 << attempt))).await;
        }
        let resp = match client
            .get(url)
            .header(REFERER, referer)
            .timeout(Duration::from_secs(30))
            .send()
            .await
        {
            Ok(r) => r,
            Err(err) => {
                last_err = err.into();
                continue;
            }
        };
        if !resp.status().is_success() {
            last_err = anyhow::anyhow!("Image HTTP {}", resp.status());
            continue;
        }
        let bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(err) => {
                last_err = err.into();
                continue;
            }
        };
        if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
            last_err = anyhow::anyhow!("Invalid image byte length ({})", bytes.len());
            continue;
        }
        if let Some(ext) = sniff_image_ext(&bytes) {
            return Ok((bytes.to_vec(), ext));
        }
        last_err = anyhow::anyhow!("Downloaded payload was not a supported image.");
    }
    Err(last_err)
}

fn sniff_image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        Some("jpg")
    } else if bytes.len() >= 8 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else if bytes.len() >= 6 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        Some("gif")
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
        Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str().to_ascii_lowercase()),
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
            mk_chapter(HiddenComicProvider::WeebCentral, "wc-124", "Chapter 124", None, 20),
            mk_chapter(HiddenComicProvider::WeebCentral, "wc-125", "Chapter 125", None, 20),
            mk_chapter(HiddenComicProvider::MangaDex, "md-125", "Ch. 125", Some("14"), 20),
            // Funny case: Ch. 125.5 has NO volume tag at the boundary between Vol 14 (125) and Vol 15 (126)!
            mk_chapter(HiddenComicProvider::WeebCentral, "wc-125.5", "Chapter 125.5 - Side Story", None, 8),
            mk_chapter(HiddenComicProvider::MangaDex, "md-126", "Ch. 126", Some("15"), 20),
            mk_chapter(HiddenComicProvider::MangaDex, "md-127", "Ch. 127", Some("15"), 20),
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
        assert_eq!(vols[0].chapters[1].provider, HiddenComicProvider::WeebCentral);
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
        );
        assert_eq!(vols.len(), 2);
        // Volume 1 must contain 1..=10 AND 10.5 together!
        assert_eq!(
            vols[0].chapters.last().unwrap().key.display_number(),
            "10.5"
        );
        assert_eq!(
            vols[1].chapters.first().unwrap().key.display_number(),
            "11"
        );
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
        );
        assert_eq!(vols.len(), 3);
        assert_eq!(vols[0].volume_number, "1");
        assert!(!vols[0].is_estimated);
        assert_eq!(vols[1].volume_number, "2");
        assert!(vols[1].is_estimated);
        assert_eq!(vols[2].volume_number, "3");
        assert!(vols[2].is_estimated);
    }
}
