//! Multi-source parallel metadata search, candidate scoring, deduplication, and ranking.

use crate::{
    apple_books::query_apple_books_candidates,
    filename_parser::parse_filename_metadata,
    google_books::query_google_books_candidates,
    http::build_search_agent,
    identifiers::{clean_search_title, normalize_isbn},
    manga_providers::{query_anilist_candidates, query_mangadex_candidates},
    matching::{
        build_search_title_variants, normalize_author_for_search, normalize_tokens,
        token_overlap_score,
    },
    open_library::query_open_library_candidates,
    series::{compute_author_sort, compute_sort_title},
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MetadataSource {
    OpenLibrary,
    AppleBooks,
    GoogleBooks,
    AniList,
    MangaDex,
}

impl MetadataSource {
    pub const fn label(self) -> &'static str {
        match self {
            Self::OpenLibrary => "Open Library",
            Self::AppleBooks => "Apple Books",
            Self::GoogleBooks => "Google Books",
            Self::AniList => "AniList",
            Self::MangaDex => "MangaDex",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MetadataSearchQuery {
    pub title: String,
    pub author: String,
    pub isbn: String,
    pub is_comic: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MetadataCandidate {
    pub source: String,
    pub title: String,
    pub author: String,
    pub series: String,
    pub series_index: String,
    pub description: String,
    pub publisher: String,
    pub pub_date: String,
    pub language: String,
    pub tags: Vec<String>,
    pub isbn: String,
    pub asin: String,
    pub sort_title: String,
    pub author_sort: String,
    pub edition_note: String,
    pub cover_url: Option<String>,
    pub score: u32,
}

pub(crate) struct SearchEndpoints<'a> {
    pub(crate) open_library_base: &'a str,
    pub(crate) apple_books_base: &'a str,
    pub(crate) google_books_url: &'a str,
    pub(crate) anilist_url: &'a str,
    pub(crate) mangadex_base: &'a str,
}

const PROD_SEARCH_ENDPOINTS: SearchEndpoints<'static> = SearchEndpoints {
    open_library_base: "https://openlibrary.org",
    apple_books_base: "https://itunes.apple.com",
    google_books_url: "https://www.googleapis.com/books/v1/volumes",
    anilist_url: "https://graphql.anilist.co",
    mangadex_base: "https://api.mangadex.org",
};

fn canonical_dedupe_key(s: &str) -> String {
    normalize_tokens(s).join(" ")
}

struct CandidateRelevance {
    score: u32,
    title_sim: f32,
    author_sim: f32,
    isbn_matched: bool,
    is_comic_source: bool,
}

fn score_candidate(
    cand: &MetadataCandidate,
    query: &MetadataSearchQuery,
    title_variants: &[String],
    alt_title: &str,
    primary_author: &str,
    clean_isbn: Option<&str>,
) -> CandidateRelevance {
    let mut score: u32 = 0;

    let isbn_matched = clean_isbn
        .is_some_and(|q_isbn| !cand.isbn.is_empty() && cand.isbn.eq_ignore_ascii_case(q_isbn));
    if isbn_matched {
        score += 48;
    }

    let mut title_sim = 0.0f32;
    let mut exact_title = false;
    for q_t in title_variants
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(alt_title))
    {
        if q_t.is_empty() {
            continue;
        }
        title_sim = title_sim.max(token_overlap_score(q_t, &cand.title));
        if let Some((head, _)) = cand.title.split_once(':') {
            let head = head.trim();
            if head.len() >= 3 {
                title_sim = title_sim.max(token_overlap_score(q_t, head));
                if head.eq_ignore_ascii_case(q_t) {
                    exact_title = true;
                }
            }
        }
        if !cand.series.is_empty() {
            title_sim = title_sim.max(token_overlap_score(q_t, &cand.series));
        }
        if cand.title.eq_ignore_ascii_case(q_t) {
            exact_title = true;
        }
    }
    let title_weight = if primary_author.is_empty() && !isbn_matched {
        60.0
    } else {
        44.0
    };
    score += (title_sim * title_weight).round() as u32;

    if exact_title {
        score += 8;
    }

    let mut author_sim = 0.0f32;
    if !primary_author.is_empty() && !cand.author.is_empty() {
        author_sim = cand
            .author
            .split(';')
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(|a| {
                let norm_a = normalize_author_for_search(a);
                token_overlap_score(primary_author, a)
                    .max(token_overlap_score(primary_author, &norm_a))
            })
            .fold(0.0f32, f32::max);
        score += (author_sim * 22.0).round() as u32;
    }

    let is_comic_source = cand.source == MetadataSource::AniList.label()
        || cand.source == MetadataSource::MangaDex.label();
    if query.is_comic {
        score += if is_comic_source { 15 } else { 3 };
    } else if !is_comic_source {
        score += 15;
    }

    if cand.cover_url.is_some() {
        score += 4;
    }
    if !cand.description.is_empty() {
        score += 3;
    }
    if !cand.isbn.is_empty() || !cand.asin.is_empty() {
        score += 3;
    }
    if !cand.publisher.is_empty() || !cand.pub_date.is_empty() {
        score += 2;
    }

    CandidateRelevance {
        score: score.min(100),
        title_sim,
        author_sim,
        isbn_matched,
        is_comic_source,
    }
}

fn backfill_candidate_fields(dst: &mut MetadataCandidate, src: MetadataCandidate) {
    if dst.author.is_empty() && !src.author.is_empty() {
        dst.author = src.author;
        dst.author_sort = compute_author_sort(&dst.author);
    }
    if dst.series.is_empty() && !src.series.is_empty() {
        dst.series = src.series;
    }
    if dst.series_index.is_empty() && !src.series_index.is_empty() {
        dst.series_index = src.series_index;
    }
    if dst.description.is_empty() && !src.description.is_empty() {
        dst.description = src.description;
    }
    if dst.publisher.is_empty() && !src.publisher.is_empty() {
        dst.publisher = src.publisher;
    }
    if dst.pub_date.is_empty() && !src.pub_date.is_empty() {
        dst.pub_date = src.pub_date;
    }
    if dst.language.is_empty() && !src.language.is_empty() {
        dst.language = src.language;
    }
    if dst.tags.is_empty() && !src.tags.is_empty() {
        dst.tags = src.tags;
    }
    if dst.isbn.is_empty() && !src.isbn.is_empty() {
        dst.isbn = src.isbn;
    }
    if dst.asin.is_empty() && !src.asin.is_empty() {
        dst.asin = src.asin;
    }
    if dst.cover_url.is_none() && src.cover_url.is_some() {
        dst.cover_url = src.cover_url;
    }
    if dst.edition_note.is_empty() && !src.edition_note.is_empty() {
        dst.edition_note = src.edition_note;
    }
}

fn finalize_and_rank_candidates(
    raw: Vec<MetadataCandidate>,
    query: &MetadataSearchQuery,
    title_variants: &[String],
    alt_title: &str,
    primary_author: &str,
    clean_isbn: Option<&str>,
) -> Vec<MetadataCandidate> {
    let has_title_query = !title_variants.is_empty() || !alt_title.is_empty();
    let mut scored: Vec<MetadataCandidate> = Vec::with_capacity(raw.len());
    for mut cand in raw {
        cand.title = cand.title.trim().to_owned();
        cand.author = cand.author.trim().to_owned();
        if cand.title.is_empty() {
            continue;
        }
        cand.sort_title = compute_sort_title(&cand.title);
        cand.author_sort = compute_author_sort(&cand.author);
        let rel = score_candidate(
            &cand,
            query,
            title_variants,
            alt_title,
            primary_author,
            clean_isbn,
        );
        // Drop clearly unrelated noise when a title was searched and ISBN didn't match.
        if has_title_query && !rel.isbn_matched && rel.title_sim < 0.20 {
            continue;
        }
        // Prevent AniList/MangaDex from hijacking regular non-comic novel searches unless
        // the match genuinely agrees on title (and author when provided).
        if !query.is_comic && rel.is_comic_source {
            let author_ok = primary_author.is_empty() || rel.author_sim >= 0.45;
            if rel.title_sim < 0.70 || !author_ok {
                continue;
            }
        }
        cand.score = rel.score;
        scored.push(cand);
    }

    scored.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.source.cmp(&b.source))
    });

    let mut deduped: Vec<MetadataCandidate> = Vec::with_capacity(scored.len().min(12));
    let mut by_source_title: HashMap<(String, String, String), usize> = HashMap::new();
    let mut by_source_isbn: HashMap<(String, String), usize> = HashMap::new();

    for cand in scored {
        let src_key = cand.source.to_ascii_lowercase();
        let title_key = canonical_dedupe_key(&cand.title);
        let author_key = canonical_dedupe_key(cand.author.split(';').next().unwrap_or(""));
        let st_key = (src_key.clone(), title_key, author_key);

        if let Some(&idx) = by_source_title.get(&st_key) {
            backfill_candidate_fields(&mut deduped[idx], cand);
            continue;
        }
        if !cand.isbn.is_empty() {
            let isbn_key = (src_key, cand.isbn.to_ascii_uppercase());
            if let Some(&idx) = by_source_isbn.get(&isbn_key) {
                backfill_candidate_fields(&mut deduped[idx], cand);
                continue;
            }
            let new_idx = deduped.len();
            by_source_isbn.insert(isbn_key, new_idx);
            by_source_title.insert(st_key, new_idx);
            deduped.push(cand);
        } else {
            let new_idx = deduped.len();
            by_source_title.insert(st_key, new_idx);
            deduped.push(cand);
        }
    }

    deduped.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.source.cmp(&b.source))
    });
    deduped.truncate(12);
    deduped
}

pub(crate) fn search_metadata_candidates_with_endpoints(
    query: &MetadataSearchQuery,
    endpoints: &SearchEndpoints<'_>,
) -> Vec<MetadataCandidate> {
    let title_variants = build_search_title_variants(&query.title);
    let primary_title = title_variants.first().cloned().unwrap_or_default();
    let parsed_title = parse_filename_metadata(&query.title);
    let manga_title = if query.is_comic && !parsed_title.series.is_empty() {
        parsed_title.series
    } else if !primary_title.is_empty() {
        primary_title.clone()
    } else if !parsed_title.title.is_empty() {
        parsed_title.title
    } else {
        clean_search_title(&query.title)
    };
    let primary_author = normalize_author_for_search(&query.author);
    let clean_isbn = normalize_isbn(&query.isbn);

    if title_variants.is_empty() && primary_author.is_empty() && clean_isbn.is_none() {
        return Vec::new();
    }

    let query_comic_sources =
        !manga_title.is_empty() && (query.is_comic || !primary_title.is_empty());

    let agent = build_search_agent();
    let (ol, ab, gb, al, md) = std::thread::scope(|scope| {
        let ol_handle = scope.spawn(|| {
            query_open_library_candidates(
                &agent,
                endpoints.open_library_base,
                &title_variants,
                &primary_author,
                clean_isbn.as_deref(),
            )
        });
        let ab_handle = scope.spawn(|| {
            query_apple_books_candidates(
                &agent,
                endpoints.apple_books_base,
                &title_variants,
                &primary_author,
                clean_isbn.as_deref(),
            )
        });
        let gb_handle = scope.spawn(|| {
            query_google_books_candidates(
                &agent,
                endpoints.google_books_url,
                &primary_title,
                &primary_author,
                clean_isbn.as_deref(),
            )
        });
        let al_handle = scope.spawn(|| {
            if !query_comic_sources {
                Vec::new()
            } else {
                query_anilist_candidates(&agent, endpoints.anilist_url, &manga_title)
            }
        });
        let md_handle = scope.spawn(|| {
            if !query_comic_sources {
                Vec::new()
            } else {
                query_mangadex_candidates(&agent, endpoints.mangadex_base, &manga_title)
            }
        });

        (
            ol_handle.join().unwrap_or_default(),
            ab_handle.join().unwrap_or_default(),
            gb_handle.join().unwrap_or_default(),
            al_handle.join().unwrap_or_default(),
            md_handle.join().unwrap_or_default(),
        )
    });

    let mut all = Vec::with_capacity(ol.len() + ab.len() + gb.len() + al.len() + md.len());
    all.extend(ol);
    all.extend(ab);
    all.extend(gb);
    all.extend(al);
    all.extend(md);

    finalize_and_rank_candidates(
        all,
        query,
        &title_variants,
        &manga_title,
        &primary_author,
        clean_isbn.as_deref(),
    )
}

/// Query Open Library, Apple Books, Google Books, AniList, and MangaDex in parallel, deduplicate,
/// score relevance (`0..=100`), and return up to 12 ranked metadata candidates.
/// Always non-panicking; provider timeouts or network failures simply omit that provider.
pub fn search_metadata_candidates(query: &MetadataSearchQuery) -> Vec<MetadataCandidate> {
    search_metadata_candidates_with_endpoints(query, &PROD_SEARCH_ENDPOINTS)
}
