//! Z-Library EAPI book search, single-book detail fetch, and series deduplication/resolution.

use super::{
    http::eapi_request,
    parse::{
        canonical_alpha_key, json_u32, normalize_book_volume, normalize_series_name,
        parse_eapi_book, url_path_segment,
    },
    types::{BookSeriesGroup, ZlibBook, ZlibError, ZlibSearchResult, ZlibSession},
};
use kt_metadata::parse_filename_metadata;
use reqwest::Client;
use std::collections::HashMap;

/// Search Z-Library books via `POST /eapi/book/search`. Works both authenticated and unauthenticated.
#[allow(clippy::too_many_arguments)]
pub async fn search_books(
    client: &Client,
    domain: &str,
    session: Option<&ZlibSession>,
    query: &str,
    page: u32,
    limit: u32,
    extensions: &[&str],
    languages: &[&str],
) -> std::result::Result<ZlibSearchResult, ZlibError> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(ZlibSearchResult {
            domain_used: domain.to_owned(),
            ..Default::default()
        });
    }

    let mut params = vec![
        ("message".to_owned(), q.to_owned()),
        ("page".to_owned(), page.max(1).to_string()),
        ("limit".to_owned(), limit.clamp(1, 50).to_string()),
    ];
    for ext in extensions {
        let e = ext.trim().to_ascii_lowercase();
        if !e.is_empty() {
            params.push(("extensions[]".to_owned(), e));
        }
    }
    for lang in languages {
        let l = lang.trim().to_ascii_lowercase();
        if !l.is_empty() {
            params.push(("languages[]".to_owned(), l));
        }
    }

    let json = eapi_request(
        client,
        domain,
        reqwest::Method::POST,
        "/eapi/book/search",
        Some(&params),
        session,
    )
    .await?;

    let books = json
        .get("books")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| parse_eapi_book(domain, v))
                .collect()
        })
        .unwrap_or_default();

    let pagination = json.get("pagination");
    let current_page = pagination
        .and_then(|p| json_u32(p.get("current")))
        .unwrap_or(page.max(1));
    let total_pages = pagination
        .and_then(|p| json_u32(p.get("total_pages")))
        .unwrap_or(1);

    Ok(ZlibSearchResult {
        books,
        page: current_page,
        total_pages,
        domain_used: domain.to_owned(),
    })
}

/// Fetch full single-book details from `GET /eapi/book/{id}/{hash}`.
pub async fn fetch_book_details(
    client: &Client,
    domain: &str,
    session: Option<&ZlibSession>,
    id: &str,
    hash: &str,
) -> std::result::Result<ZlibBook, ZlibError> {
    let path = format!(
        "/eapi/book/{}/{}",
        url_path_segment(id),
        url_path_segment(hash)
    );
    let json = eapi_request(client, domain, reqwest::Method::GET, &path, None, session).await?;
    let book_val = json.get("book").ok_or_else(|| ZlibError::Unavailable {
        message: "Book details were missing from Z-Library response.".to_owned(),
    })?;
    parse_eapi_book(domain, book_val).ok_or_else(|| ZlibError::Unavailable {
        message: "Couldn't parse book details from Z-Library.".to_owned(),
    })
}

/// Group search results into detected book series so users can spot and one-click download
/// an entire book series directly from search results.
pub fn extract_book_series_groups(books: &[ZlibBook]) -> Vec<BookSeriesGroup> {
    let mut groups: HashMap<String, BookSeriesGroup> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    for book in books {
        let series_clean = normalize_series_name(&book.series);
        if series_clean.is_empty() {
            continue;
        }
        let key = series_clean.to_ascii_lowercase();
        let entry = groups.entry(key.clone()).or_insert_with(|| {
            order.push(key);
            BookSeriesGroup {
                series_name: series_clean.clone(),
                author: book.author.clone(),
                cover_url: book.cover_url.clone(),
                language: book.language.clone(),
                sample_count: 0,
                books: Vec::new(),
            }
        });
        entry.sample_count += 1;
        if entry.author.is_empty() && !book.author.is_empty() {
            entry.author = book.author.clone();
        }
        if entry.cover_url.is_none() && book.cover_url.is_some() {
            entry.cover_url = book.cover_url.clone();
        }
        if entry.language.is_empty() && !book.language.is_empty() {
            entry.language = book.language.clone();
        }
        entry.books.push(book.clone());
    }

    let mut out: Vec<BookSeriesGroup> = order
        .into_iter()
        .filter_map(|k| groups.remove(&k))
        .map(|mut g| {
            g.books = select_best_series_editions(&g.series_name, &g.author, &g.language, g.books);
            g
        })
        .collect();
    out.sort_by(|a, b| {
        b.books
            .len()
            .cmp(&a.books.len())
            .then_with(|| b.sample_count.cmp(&a.sample_count))
    });
    out
}

/// Resolve all volumes of a book series on Z-Library, deduplicating editions and picking the
/// highest-quality Kindle-friendly format (`EPUB > AZW3 > MOBI > FB2 > PDF`) for each volume.
pub async fn resolve_book_series(
    client: &Client,
    domain: &str,
    session: Option<&ZlibSession>,
    series_name: &str,
    author: &str,
    preferred_language: &str,
    seed_books: &[ZlibBook],
) -> std::result::Result<Vec<ZlibBook>, ZlibError> {
    let clean_series = normalize_series_name(series_name);
    if clean_series.is_empty() {
        return Ok(seed_books.to_vec());
    }
    let primary_author = author.split([';', ',']).next().unwrap_or("").trim();
    let query = if primary_author.is_empty() {
        clean_series.clone()
    } else {
        format!("{clean_series} {primary_author}")
    };

    let lang_filter: Vec<&str> = if preferred_language.trim().is_empty() {
        Vec::new()
    } else {
        vec![preferred_language.trim()]
    };

    let page1 = search_books(client, domain, session, &query, 1, 50, &[], &lang_filter).await?;
    let mut pool = Vec::with_capacity(seed_books.len() + page1.books.len() + 50);
    pool.extend_from_slice(seed_books);
    pool.extend(page1.books);

    // If the series has more results, pull page 2 too so long series (10–20 books) are complete.
    if page1.total_pages > 1
        && let Ok(page2) =
            search_books(client, domain, session, &query, 2, 50, &[], &lang_filter).await
    {
        pool.extend(page2.books);
    }

    Ok(select_best_series_editions(
        &clean_series,
        author,
        preferred_language,
        pool,
    ))
}

/// Deduplicate raw Z-Library candidates belonging to a book series into an ordered volume list,
/// picking the best format & quality edition for each distinct volume/title.
pub fn select_best_series_editions(
    series_name: &str,
    author: &str,
    preferred_language: &str,
    candidates: Vec<ZlibBook>,
) -> Vec<ZlibBook> {
    let target_series_norm = canonical_alpha_key(series_name);
    let target_author_tokens: Vec<String> = author
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|t| t.len() >= 3)
        .collect();
    let pref_lang = preferred_language.trim().to_ascii_lowercase();

    // Filter to candidates that plausibly belong to this series.
    let mut filtered: Vec<ZlibBook> = candidates
        .into_iter()
        .filter(|book| {
            let book_series_norm = canonical_alpha_key(&book.series);
            let title_norm = canonical_alpha_key(&book.title);
            let series_match = !book_series_norm.is_empty()
                && (book_series_norm == target_series_norm
                    || book_series_norm.contains(&target_series_norm)
                    || target_series_norm.contains(&book_series_norm));
            let title_match =
                !target_series_norm.is_empty() && title_norm.contains(&target_series_norm);
            if !series_match && !title_match {
                return false;
            }
            if !target_author_tokens.is_empty() && !book.author.is_empty() {
                let author_l = book.author.to_ascii_lowercase();
                if !target_author_tokens
                    .iter()
                    .any(|tok| author_l.contains(tok))
                {
                    return false;
                }
            }
            // Skip box-sets / omnibus bundles if title explicitly declares a multi-book collection.
            let title_l = book.title.to_ascii_lowercase();
            let is_bundle = title_l.contains("box set")
                || title_l.contains("boxed set")
                || title_l.contains("complete series")
                || title_l.contains("complete collection")
                || title_l.contains("trilogy") && book.volume.trim().is_empty()
                || title_l.contains("books 1-")
                || title_l.contains("volumes 1-");
            !is_bundle
        })
        .collect();

    if filtered.is_empty() {
        return Vec::new();
    }

    // Group by volume slot (volume number if present, else canonical title).
    let mut by_slot: HashMap<String, Vec<ZlibBook>> = HashMap::new();
    for book in filtered.drain(..) {
        let vol = normalize_book_volume(&book.volume).or_else(|| {
            let parsed = parse_filename_metadata(&book.title);
            normalize_book_volume(&parsed.series_index)
        });
        let slot_key = match vol {
            Some(ref v) => format!("vol:{v}"),
            None => format!("title:{}", canonical_alpha_key(&book.title)),
        };
        by_slot.entry(slot_key).or_default().push(book);
    }

    let mut chosen: Vec<(Option<f64>, String, ZlibBook)> = Vec::new();
    for (slot_key, mut editions) in by_slot {
        editions.sort_by(|a, b| {
            edition_rank(b, &pref_lang)
                .cmp(&edition_rank(a, &pref_lang))
                .then_with(|| b.filesize_bytes.cmp(&a.filesize_bytes))
        });
        if let Some(mut best) = editions.into_iter().next() {
            if best.series.trim().is_empty() {
                best.series = series_name.to_owned();
            }
            let vol_num = slot_key
                .strip_prefix("vol:")
                .and_then(|v| v.parse::<f64>().ok());
            if best.volume.trim().is_empty()
                && let Some(v) = slot_key.strip_prefix("vol:")
            {
                best.volume = v.to_owned();
            }
            chosen.push((vol_num, best.title.to_ascii_lowercase(), best));
        }
    }

    chosen.sort_by(|a, b| match (a.0, b.0) {
        (Some(va), Some(vb)) => va.total_cmp(&vb).then_with(|| a.1.cmp(&b.1)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.1.cmp(&b.1),
    });

    chosen.into_iter().map(|(_, _, b)| b).collect()
}

fn edition_rank(book: &ZlibBook, pref_lang: &str) -> (u32, u32, u32, u32) {
    let lang_match = if pref_lang.is_empty() {
        1
    } else if book
        .language
        .trim()
        .to_ascii_lowercase()
        .starts_with(pref_lang)
        || pref_lang.starts_with(&book.language.trim().to_ascii_lowercase())
    {
        2
    } else {
        0
    };
    let fmt_score = book.kindle_format_score();
    let quality = (book.quality.parse::<f32>().unwrap_or(0.0) * 10.0).round() as u32;
    let has_cover = u32::from(book.cover_url.is_some());
    (lang_match, fmt_score, quality, has_cover)
}
