//! Open Library background metadata and edition-verified Kindle ASIN lookup.

use super::editions::{
    OlSearchDoc, OlSearchResponse, pick_best_broad_doc, pick_best_search_doc,
    resolve_work_editions, resolve_work_editions_detailed,
};
use crate::{
    LookupResult,
    asin_verify::{AMAZON_COVER_CDN_BASE, AsinCoverStatus, verify_amazon_cover_asin_with_base},
    goodreads::{
        GOODREADS_BASE, lookup_goodreads_kindle_asin_with_base, title_has_language_mismatch,
    },
    http::{build_agent, fetch_json},
    identifiers::{clean_search_title, normalize_asin, normalize_isbn},
    matching::{
        build_search_title_variants, normalize_author_for_search, normalize_volume_lookup_query,
        pick_best_isbn, text_matches_exact_volume, token_overlap_score,
    },
    series::normalize_series_index,
};

/// Endpoints used for tiered Kindle ASIN lookup + live Amazon cover CDN verification.
#[derive(Clone, Copy, Debug)]
pub struct AsinLookupEndpoints<'a> {
    pub open_library_base: &'a str,
    pub goodreads_base: Option<&'a str>,
    pub amazon_cover_base: Option<&'a str>,
}

impl<'a> AsinLookupEndpoints<'a> {
    pub const PROD: AsinLookupEndpoints<'static> = AsinLookupEndpoints {
        open_library_base: "https://openlibrary.org",
        goodreads_base: Some(GOODREADS_BASE),
        amazon_cover_base: Some(AMAZON_COVER_CDN_BASE),
    };
}

/// Structured evidence returned by [`lookup_kindle_asin_match_with_endpoints`] so callers
/// (like the PDOC -> EBOK upgrader) can classify matches into high-confidence,
/// needs-review, or no-match gracefully — including live Amazon cover verification.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AsinLookupMatch {
    pub asin: Option<String>,
    pub matched_title: String,
    pub matched_author: String,
    pub matched_publisher: String,
    pub isbn: Option<String>,
    pub title_score: f32,
    pub author_score: Option<f32>,
    pub volume_expected: Option<String>,
    pub volume_matched: bool,
    pub edition_verified: bool,
    pub is_kindle_edition: bool,
    pub used_broad_search: bool,
    /// `Some(true)` = Amazon cover CDN returned a real JPEG/PNG (`>= 1 KB`).
    /// `Some(false)` = Amazon returned a 43B placeholder GIF / 404 (blank cover on MTP Kindles!).
    /// `None` = cover check skipped or offline.
    pub cover_verified: Option<bool>,
    /// `true` when the matched edition's language/title conflicts with the book's language.
    pub language_mismatch: bool,
    pub source: String,
}

fn verify_match_cover(
    agent: &ureq::Agent,
    amazon_cover_base: Option<&str>,
    m: &mut AsinLookupMatch,
) {
    let (Some(base), Some(asin)) = (amazon_cover_base, m.asin.as_deref()) else {
        return;
    };
    match verify_amazon_cover_asin_with_base(agent, base, asin) {
        AsinCoverStatus::LiveCover { .. } => m.cover_verified = Some(true),
        AsinCoverStatus::NoCoverPlaceholder => m.cover_verified = Some(false),
        AsinCoverStatus::Unavailable => m.cover_verified = None,
    }
}

/// Search Open Library (and fall back to Goodreads KindleLink when Open Library misses or returns
/// a dead/placeholder-GIF ASIN), verifying candidate ASINs against Amazon's cover CDN.
/// Never panics; returns an empty match on network failure.
pub fn lookup_kindle_asin_match_with_endpoints(
    endpoints: &AsinLookupEndpoints<'_>,
    title: &str,
    author: &str,
    series: &str,
    series_index: &str,
    existing_isbn: &str,
    language: &str,
) -> AsinLookupMatch {
    let agent = build_agent();
    let mut ol = lookup_open_library_asin_only(
        &agent,
        endpoints.open_library_base,
        title,
        author,
        series,
        series_index,
        existing_isbn,
        language,
    );
    verify_match_cover(&agent, endpoints.amazon_cover_base, &mut ol);

    let ol_is_strong_live = ol.asin.is_some()
        && ol.volume_matched
        && !ol.language_mismatch
        && ol.cover_verified != Some(false)
        && ol.title_score >= 0.75
        && (ol.edition_verified || ol.title_score >= 0.90);

    if !ol_is_strong_live && let Some(gr_base) = endpoints.goodreads_base {
        let mut gr = lookup_goodreads_kindle_asin_with_base(
            &agent,
            gr_base,
            title,
            author,
            series,
            series_index,
            language,
        );
        verify_match_cover(&agent, endpoints.amazon_cover_base, &mut gr);

        if gr.asin.is_some() {
            let gr_live = gr.cover_verified == Some(true);
            let ol_live = ol.cover_verified == Some(true);
            let gr_dead = gr.cover_verified == Some(false);
            let ol_dead = ol.cover_verified == Some(false);

            let prefer_gr = ol.asin.is_none()
                || (ol_dead && !gr_dead)
                || (ol.language_mismatch && !gr.language_mismatch && !gr_dead)
                || (gr_live && !ol_live && !gr.language_mismatch)
                || (!gr_dead
                    && !gr.language_mismatch
                    && gr.volume_matched
                    && (!ol.volume_matched || !ol.edition_verified));

            if prefer_gr {
                if gr.isbn.is_none() {
                    gr.isbn = ol.isbn;
                }
                if gr.matched_publisher.is_empty() {
                    gr.matched_publisher = ol.matched_publisher;
                }
                return gr;
            }
        }
    }

    ol
}

/// Search Open Library (and Goodreads + Amazon cover CDN when using production `openlibrary.org`)
/// for a verified Kindle `B0…` ASIN. Keeps local mock `base_url` calls strictly single-endpoint.
pub fn lookup_kindle_asin_match_with_base(
    base_url: &str,
    title: &str,
    author: &str,
    series: &str,
    series_index: &str,
    existing_isbn: &str,
) -> AsinLookupMatch {
    let is_prod = base_url.to_ascii_lowercase().contains("openlibrary.org");
    let endpoints = AsinLookupEndpoints {
        open_library_base: base_url,
        goodreads_base: is_prod.then_some(GOODREADS_BASE),
        amazon_cover_base: is_prod.then_some(AMAZON_COVER_CDN_BASE),
    };
    lookup_kindle_asin_match_with_endpoints(
        &endpoints,
        title,
        author,
        series,
        series_index,
        existing_isbn,
        "",
    )
}

#[allow(clippy::too_many_arguments)]
fn lookup_open_library_asin_only(
    agent: &ureq::Agent,
    base_url: &str,
    title: &str,
    author: &str,
    series: &str,
    series_index: &str,
    existing_isbn: &str,
    language: &str,
) -> AsinLookupMatch {
    let mut out = AsinLookupMatch {
        source: "Open Library".to_owned(),
        ..Default::default()
    };

    let clean_title = clean_search_title(title);
    let norm_author = normalize_author_for_search(author);
    let raw_author = author.split(';').next().unwrap_or("").trim();
    let have_isbn = normalize_isbn(existing_isbn);

    // Derive expected volume number from explicit series_index first, else title volume marker.
    let (norm_vol_query, title_vol) = normalize_volume_lookup_query(&clean_title);
    let norm_idx = normalize_series_index(series_index);
    let expected_vol: Option<String> =
        if !norm_idx.is_empty() && norm_idx.as_bytes().iter().all(u8::is_ascii_digit) {
            Some(norm_idx)
        } else {
            title_vol
        };
    out.volume_expected = expected_vol.clone();

    // Build candidate title queries (full clean title, plus series+vol / subtitle-stripped fallback)
    let mut title_queries: Vec<String> = Vec::new();
    if clean_title.len() >= 2 {
        title_queries.push(clean_title.clone());
    }
    let clean_series = series.trim();
    if !clean_series.is_empty()
        && let Some(ref vol) = expected_vol
    {
        let sv = format!("{clean_series} Vol. {vol}");
        if !title_queries.iter().any(|q| q.eq_ignore_ascii_case(&sv)) {
            title_queries.push(sv);
        }
    }
    if let Some((before_colon, _)) = clean_title.split_once(':') {
        let stripped = before_colon.trim();
        if stripped.len() >= 3
            && !title_queries
                .iter()
                .any(|q| q.eq_ignore_ascii_case(stripped))
        {
            title_queries.push(stripped.to_owned());
        }
    }

    let base = base_url.trim_end_matches('/');
    let mut matched_doc: Option<OlSearchDoc> = None;
    let mut matched_by_isbn = false;
    let mut used_broad = false;

    // 1. Exact ISBN lookup
    if let Some(ref isbn) = have_isbn
        && let Ok(mut url) = url::Url::parse(&format!("{base}/search.json"))
    {
        url.query_pairs_mut()
            .append_pair("isbn", isbn)
            .append_pair(
                "fields",
                "key,title,alternative_title,author_name,isbn,id_amazon",
            )
            .append_pair("limit", "3");
        if let Some(resp) = fetch_json::<OlSearchResponse>(agent, url.as_str())
            && !resp.docs.is_empty()
        {
            let idx = resp
                .docs
                .iter()
                .position(|d| d.id_amazon.iter().any(|a| normalize_asin(a).is_some()))
                .unwrap_or(0);
            matched_doc = resp.docs.into_iter().nth(idx);
            matched_by_isbn = matched_doc.is_some();
        }
    }

    // 2. Title + normalized author queries (with volume guard when expected_vol is known)
    if matched_doc.is_none() {
        'title_search: for q_title in &title_queries {
            let Ok(mut url) = url::Url::parse(&format!("{base}/search.json")) else {
                continue;
            };
            {
                let mut pairs = url.query_pairs_mut();
                pairs.append_pair("title", q_title);
                if !norm_author.is_empty() {
                    pairs.append_pair("author", &norm_author);
                }
                pairs
                    .append_pair(
                        "fields",
                        "key,title,alternative_title,author_name,isbn,id_amazon",
                    )
                    .append_pair("limit", "6");
            }
            if let Some(resp) = fetch_json::<OlSearchResponse>(agent, url.as_str()) {
                let filtered: Vec<OlSearchDoc> = if let Some(ref vol) = expected_vol {
                    resp.docs
                        .into_iter()
                        .filter(|d| {
                            text_matches_exact_volume(&d.title, vol)
                                || d.alternative_title
                                    .iter()
                                    .any(|alt| text_matches_exact_volume(alt, vol))
                        })
                        .collect()
                } else {
                    resp.docs
                };
                if let Some(best) = pick_best_search_doc(&filtered, q_title, &norm_author) {
                    matched_doc = Some(best.clone());
                    break 'title_search;
                }
            }
        }
    }

    // 3. Broad `q=` fallback for manga/series volumes and translated works
    if matched_doc.is_none() {
        let mut broad_queries: Vec<String> = Vec::new();
        if !clean_series.is_empty()
            && let Some(ref vol) = expected_vol
        {
            broad_queries.push(format!("{clean_series} {vol}"));
        }
        if norm_vol_query.len() >= 2
            && !broad_queries
                .iter()
                .any(|q| q.eq_ignore_ascii_case(&norm_vol_query))
        {
            broad_queries.push(norm_vol_query.clone());
        }
        for bq in &broad_queries {
            let Ok(mut url) = url::Url::parse(&format!("{base}/search.json")) else {
                continue;
            };
            url.query_pairs_mut()
                .append_pair("q", bq)
                .append_pair(
                    "fields",
                    "key,title,alternative_title,author_name,isbn,id_amazon,editions,editions.title,editions.isbn,editions.id_amazon",
                )
                .append_pair("limit", "8");
            if let Some(resp) = fetch_json::<OlSearchResponse>(agent, url.as_str())
                && let Some(best) = pick_best_broad_doc(&resp.docs, bq, expected_vol.as_deref())
            {
                matched_doc = Some(best);
                used_broad = true;
                break;
            }
        }
    }

    let Some(doc) = matched_doc else {
        return out;
    };

    out.matched_title = doc.title.trim().to_owned();
    out.matched_author = doc
        .author_name
        .first()
        .map(|a| a.trim().to_owned())
        .unwrap_or_default();
    out.used_broad_search = used_broad;

    let mut doc_titles: Vec<&str> = vec![doc.title.as_str()];
    for alt in &doc.alternative_title {
        doc_titles.push(alt.as_str());
    }
    if let Some(ref eds) = doc.editions {
        for ed in &eds.docs {
            if !ed.title.is_empty() {
                doc_titles.push(ed.title.as_str());
            }
        }
    }

    let mut best_title_score = 0.0f32;
    let mut query_variants = title_queries.clone();
    if !norm_vol_query.is_empty() {
        query_variants.push(norm_vol_query);
    }
    for qt in &query_variants {
        for dt in &doc_titles {
            let (norm_dt, _) = normalize_volume_lookup_query(dt);
            best_title_score = best_title_score
                .max(token_overlap_score(qt, dt))
                .max(token_overlap_score(qt, &norm_dt));
        }
    }
    if matched_by_isbn {
        best_title_score = best_title_score.max(0.95);
    }
    out.title_score = best_title_score;

    if !norm_author.is_empty() || !raw_author.is_empty() {
        let mut best_author_score = 0.0f32;
        for doc_a in &doc.author_name {
            let doc_a_norm = normalize_author_for_search(doc_a);
            for qa in [norm_author.as_str(), raw_author] {
                if qa.is_empty() {
                    continue;
                }
                best_author_score = best_author_score
                    .max(token_overlap_score(qa, doc_a))
                    .max(token_overlap_score(qa, &doc_a_norm));
            }
        }
        out.author_score = Some(best_author_score);
    }

    out.volume_matched = match expected_vol.as_deref() {
        None => true,
        Some(vol) => doc_titles
            .iter()
            .any(|dt| text_matches_exact_volume(dt, vol)),
    };

    let resolved = resolve_work_editions_detailed(agent, base, &doc.key, &doc.id_amazon, language);
    out.asin = resolved.asin;
    out.isbn = have_isbn
        .or_else(|| pick_best_isbn(&doc.isbn))
        .or(resolved.isbn);
    out.matched_publisher = resolved.publisher.unwrap_or_default();
    out.edition_verified = resolved.edition_verified;
    out.is_kindle_edition = resolved.is_kindle_edition;
    out.language_mismatch = resolved.language_mismatch
        || title_has_language_mismatch(&out.matched_title, language, &clean_title);

    out
}

/// Best-effort online lookup for missing ISBN / live-cover Kindle `B0…` ASIN / Author
/// (Open Library + Goodreads KindleLink + Amazon cover CDN verification).
/// Always non-panicking and bounded by short network timeouts.
pub fn lookup_open_library(
    title: &str,
    author: &str,
    existing_isbn: &str,
    existing_asin: &str,
) -> LookupResult {
    let mut out = lookup_open_library_with_base(
        "https://openlibrary.org",
        title,
        author,
        existing_isbn,
        existing_asin,
    );
    // Verify Open Library ASIN against Amazon's cover CDN; if missing or a 43B placeholder GIF,
    // try Goodreads KindleLink so comics/books get real live-cover `B0…` ASINs BEFORE initial send!
    let agent = build_agent();
    if let Some(ref asin) = out.asin
        && verify_amazon_cover_asin_with_base(&agent, AMAZON_COVER_CDN_BASE, asin).is_placeholder()
    {
        out.asin = None;
    }
    if out.asin.is_none() && normalize_asin(existing_asin).is_none() {
        let gr = lookup_goodreads_kindle_asin_with_base(
            &agent,
            GOODREADS_BASE,
            title,
            author,
            "",
            "",
            "",
        );
        if let Some(asin) = gr.asin
            && gr.volume_matched
            && !gr.language_mismatch
            && gr.title_score >= 0.72
            && !verify_amazon_cover_asin_with_base(&agent, AMAZON_COVER_CDN_BASE, &asin)
                .is_placeholder()
        {
            out.asin = Some(asin);
            if out.author.is_none() && author.trim().is_empty() && !gr.matched_author.is_empty() {
                out.author = Some(gr.matched_author);
            }
        }
    }
    out
}

pub(crate) fn lookup_open_library_with_base(
    base_url: &str,
    title: &str,
    author: &str,
    existing_isbn: &str,
    existing_asin: &str,
) -> LookupResult {
    let mut out = LookupResult::default();
    let have_isbn = normalize_isbn(existing_isbn);
    let have_asin = normalize_asin(existing_asin);
    if have_isbn.is_some() && have_asin.is_some() {
        return out;
    }

    let agent = build_agent();
    let base = base_url.trim_end_matches('/');
    let mut matched_doc: Option<OlSearchDoc> = None;

    // 1. Exact ISBN lookup via Open Library Search API (gives work key + aggregated `id_amazon`)
    if let Some(ref isbn) = have_isbn
        && let Ok(mut url) = url::Url::parse(&format!("{base}/search.json"))
    {
        url.query_pairs_mut()
            .append_pair("isbn", isbn)
            .append_pair("fields", "key,title,author_name,isbn,id_amazon")
            .append_pair("limit", "3");
        if let Some(resp) = fetch_json::<OlSearchResponse>(&agent, url.as_str()) {
            let idx = resp
                .docs
                .iter()
                .position(|d| d.id_amazon.iter().any(|a| normalize_asin(a).is_some()))
                .unwrap_or(0);
            matched_doc = resp.docs.into_iter().nth(idx);
        }
    }

    // 2. Fallback to title + author search when ISBN wasn't present or didn't match
    if matched_doc.is_none() {
        let variants = build_search_title_variants(title);
        let primary_author = normalize_author_for_search(author);
        for candidate_title in &variants {
            if let Ok(mut url) = url::Url::parse(&format!("{base}/search.json")) {
                {
                    let mut pairs = url.query_pairs_mut();
                    pairs.append_pair("title", candidate_title);
                    if !primary_author.is_empty() {
                        pairs.append_pair("author", &primary_author);
                    }
                    pairs
                        .append_pair(
                            "fields",
                            "key,title,alternative_title,author_name,isbn,id_amazon",
                        )
                        .append_pair("limit", "6");
                }
                if let Some(resp) = fetch_json::<OlSearchResponse>(&agent, url.as_str())
                    && let Some(best) =
                        pick_best_search_doc(&resp.docs, candidate_title, &primary_author)
                {
                    matched_doc = Some(best.clone());
                    break;
                }
            }
        }
    }

    // 3. Broad `q=` fallback for manga/comic volumes & translated works (e.g. "Fullmetal Alchemist Vol. 1"
    //    where Open Library indexes the work under its Japanese title `鋼の錬金術師 1` with English editions).
    if matched_doc.is_none() {
        let clean_title = clean_search_title(title);
        let (broad_query, expected_vol) = normalize_volume_lookup_query(&clean_title);
        if broad_query.len() >= 2
            && let Ok(mut url) = url::Url::parse(&format!("{base}/search.json"))
        {
            url.query_pairs_mut()
                .append_pair("q", &broad_query)
                .append_pair(
                    "fields",
                    "key,title,alternative_title,author_name,isbn,id_amazon,editions,editions.title,editions.isbn,editions.id_amazon",
                )
                .append_pair("limit", "8");
            if let Some(resp) = fetch_json::<OlSearchResponse>(&agent, url.as_str())
                && let Some(best) =
                    pick_best_broad_doc(&resp.docs, &broad_query, expected_vol.as_deref())
            {
                matched_doc = Some(best);
            }
        }
    }

    let Some(doc) = matched_doc else {
        return out;
    };

    if have_isbn.is_none() {
        out.isbn = pick_best_isbn(&doc.isbn);
    }
    if author.trim().is_empty()
        && let Some(first_author) = doc.author_name.first()
        && !first_author.trim().is_empty()
    {
        out.author = Some(first_author.trim().to_owned());
    }

    if have_asin.is_none() {
        let (asin, edition_isbn) = resolve_work_editions(&agent, base, &doc.key, &doc.id_amazon);
        out.asin = asin;
        if have_isbn.is_none() && out.isbn.is_none() {
            out.isbn = edition_isbn;
        }
    }

    out
}
