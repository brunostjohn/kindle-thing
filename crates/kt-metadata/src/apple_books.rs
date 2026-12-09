//! Apple Books (iTunes Search API) metadata provider.

use crate::{
    filename_parser::extract_series_from_text,
    http::{fetch_json, validate_public_https_url},
    identifiers::normalize_isbn,
    matching::{collect_unique_tags, normalize_author_for_search, strip_html_and_collapse},
    search::{MetadataCandidate, MetadataSource},
};
use kt_core::serde_util::deserialize_null_default;
use serde::Deserialize;
use url::Url;

#[derive(Deserialize)]
struct AppleBooksResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    results: Vec<AppleBooksItem>,
}

#[derive(Deserialize)]
struct AppleBooksItem {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    kind: String,
    #[serde(
        rename = "trackName",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    track_name: String,
    #[serde(
        rename = "artistName",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    artist_name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(rename = "releaseDate", default)]
    release_date: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    genres: Vec<String>,
    #[serde(rename = "artworkUrl100", default)]
    artwork_url_100: Option<String>,
    #[serde(rename = "artworkUrl60", default)]
    artwork_url_60: Option<String>,
}

fn upgrade_apple_books_cover_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let upgraded = if let Some((prefix, _)) = trimmed.rsplit_once('/')
        && (trimmed.ends_with("100x100bb.jpg")
            || trimmed.ends_with("60x60bb.jpg")
            || trimmed.ends_with("100x100bb.png")
            || trimmed.ends_with("60x60bb.png"))
    {
        format!("{prefix}/1000x1000bb.jpg")
    } else {
        trimmed.to_owned()
    };
    validate_public_https_url(&upgraded).ok().map(String::from)
}

fn extract_isbn_from_apple_artwork_url(url: &str) -> String {
    for seg in url.split('/') {
        let stem = seg.split('.').next().unwrap_or(seg);
        if stem.len() == 13
            && (stem.starts_with("978") || stem.starts_with("979"))
            && let Some(isbn) = normalize_isbn(stem)
        {
            return isbn;
        }
    }
    String::new()
}

pub(crate) fn query_apple_books_candidates(
    agent: &ureq::Agent,
    base_url: &str,
    title_variants: &[String],
    author: &str,
    isbn: Option<&str>,
) -> Vec<MetadataCandidate> {
    let base = base_url.trim_end_matches('/');
    let norm_author = normalize_author_for_search(author);
    let primary_title = title_variants.first().map(String::as_str).unwrap_or("");

    let mut items = Vec::new();
    let mut http_ok = true;

    if let Some(clean_isbn) = isbn
        && let Ok(mut url) = Url::parse(&format!("{base}/lookup"))
    {
        url.query_pairs_mut().append_pair("isbn", clean_isbn);
        match fetch_json::<AppleBooksResponse>(agent, url.as_str()) {
            Some(resp) => items = resp.results,
            None => http_ok = false,
        }
    }

    let run_search = |term: &str| -> Option<Vec<AppleBooksItem>> {
        let mut url = Url::parse(&format!("{base}/search")).ok()?;
        url.query_pairs_mut()
            .append_pair("term", term)
            .append_pair("media", "ebook")
            .append_pair("entity", "ebook")
            .append_pair("limit", "8");
        fetch_json::<AppleBooksResponse>(agent, url.as_str()).map(|r| r.results)
    };

    if http_ok && items.is_empty() && (!primary_title.is_empty() || !norm_author.is_empty()) {
        let term = match (primary_title.is_empty(), norm_author.is_empty()) {
            (false, false) => format!("{primary_title} {norm_author}"),
            (false, true) => primary_title.to_owned(),
            (true, false) => norm_author.clone(),
            (true, true) => String::new(),
        };
        if !term.is_empty() {
            match run_search(&term) {
                Some(found) => items = found,
                None => http_ok = false,
            }
        }
        // Title-only fallback if author string was misspelled or mismatched
        if http_ok && items.is_empty() && !primary_title.is_empty() && !norm_author.is_empty() {
            match run_search(primary_title) {
                Some(found) => items = found,
                None => http_ok = false,
            }
        }
        // Fallback to shorter subtitle-stripped variant if available
        if http_ok
            && items.is_empty()
            && let Some(alt) = title_variants.get(1)
            && let Some(found) = run_search(alt)
        {
            items = found;
        }
    }

    items
        .into_iter()
        .filter(|it| it.kind.is_empty() || it.kind.eq_ignore_ascii_case("ebook"))
        .filter_map(|it| {
            let title = it.track_name.trim().to_owned();
            if title.is_empty() {
                return None;
            }
            let author_str = it.artist_name.trim().to_owned();
            let description = it
                .description
                .as_deref()
                .map(strip_html_and_collapse)
                .unwrap_or_default();
            let pub_date = it
                .release_date
                .as_deref()
                .and_then(|raw| raw.split('T').next())
                .map(str::trim)
                .unwrap_or("")
                .to_owned();
            let tags = collect_unique_tags(
                it.genres
                    .iter()
                    .map(String::as_str)
                    .filter(|g| !g.eq_ignore_ascii_case("Books")),
                8,
            );
            let raw_art = it
                .artwork_url_100
                .as_deref()
                .or(it.artwork_url_60.as_deref())
                .unwrap_or("");
            let cover_url = upgrade_apple_books_cover_url(raw_art);
            let extracted_isbn = extract_isbn_from_apple_artwork_url(raw_art);
            let best_isbn = if !extracted_isbn.is_empty() {
                extracted_isbn
            } else {
                isbn.unwrap_or("").to_owned()
            };
            let (series, series_index) = extract_series_from_text(&title).unwrap_or_default();

            Some(MetadataCandidate {
                source: MetadataSource::AppleBooks.label().to_owned(),
                title,
                author: author_str,
                series,
                series_index,
                description,
                publisher: String::new(),
                pub_date,
                language: String::new(),
                tags,
                isbn: best_isbn,
                asin: String::new(),
                sort_title: String::new(),
                author_sort: String::new(),
                edition_note: "eBook".to_owned(),
                cover_url,
                score: 0,
            })
        })
        .collect()
}
