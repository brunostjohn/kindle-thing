//! Google Books Volumes API metadata provider.

use crate::{
    filename_parser::extract_series_from_text,
    http::{fetch_json, validate_public_https_url},
    identifiers::normalize_isbn,
    matching::{
        collect_unique_tags, combine_title_and_subtitle, normalize_author_for_search,
        normalize_language_code, strip_html_and_collapse,
    },
    search::{MetadataCandidate, MetadataSource},
    series::normalize_series_index,
};
use kt_core::serde_util::deserialize_null_default;
use serde::Deserialize;
use url::Url;

#[derive(Deserialize)]
struct GbSearchResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    items: Vec<GbVolume>,
}

#[derive(Deserialize)]
struct GbVolume {
    #[serde(
        rename = "volumeInfo",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    volume_info: GbVolumeInfo,
}

#[derive(Deserialize, Default)]
struct GbVolumeInfo {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    title: String,
    #[serde(default)]
    subtitle: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    authors: Vec<String>,
    #[serde(default)]
    publisher: Option<String>,
    #[serde(rename = "publishedDate", default)]
    published_date: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    categories: Vec<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(
        rename = "industryIdentifiers",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    industry_identifiers: Vec<GbIndustryIdentifier>,
    #[serde(rename = "imageLinks", default)]
    image_links: Option<GbImageLinks>,
    #[serde(rename = "pageCount", default)]
    page_count: Option<u32>,
    #[serde(rename = "seriesInfo", default)]
    series_info: Option<GbSeriesInfo>,
}

#[derive(Deserialize, Default)]
struct GbSeriesInfo {
    #[serde(rename = "bookDisplayNumber", default)]
    book_display_number: Option<String>,
}

#[derive(Deserialize)]
struct GbIndustryIdentifier {
    #[serde(
        rename = "type",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    kind: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    identifier: String,
}

#[derive(Deserialize, Default)]
struct GbImageLinks {
    #[serde(default)]
    thumbnail: Option<String>,
    #[serde(rename = "smallThumbnail", default)]
    small_thumbnail: Option<String>,
}

fn upgrade_google_books_cover_url(raw: &str) -> Option<String> {
    let mut parsed = Url::parse(raw.trim()).ok()?;
    if parsed.scheme() == "http" {
        let _ = parsed.set_scheme("https");
    }
    if parsed.scheme() != "https" {
        return None;
    }
    let mut pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("edge"))
        .map(|(k, v)| {
            if k.eq_ignore_ascii_case("zoom") {
                (k.into_owned(), "2".to_owned())
            } else {
                (k.into_owned(), v.into_owned())
            }
        })
        .collect();
    if !pairs.iter().any(|(k, _)| k.eq_ignore_ascii_case("zoom")) {
        pairs.push(("zoom".to_owned(), "2".to_owned()));
    }
    {
        let mut qp = parsed.query_pairs_mut();
        qp.clear();
        for (k, v) in &pairs {
            qp.append_pair(k, v);
        }
    }
    validate_public_https_url(parsed.as_str())
        .ok()
        .map(String::from)
}

pub(crate) fn query_google_books_candidates(
    agent: &ureq::Agent,
    endpoint: &str,
    title: &str,
    author: &str,
    isbn: Option<&str>,
) -> Vec<MetadataCandidate> {
    let norm_author = normalize_author_for_search(author);
    let mut items = Vec::new();
    let mut http_ok = true;
    if let Some(clean_isbn) = isbn
        && let Ok(mut url) = Url::parse(endpoint)
    {
        url.query_pairs_mut()
            .append_pair("q", &format!("isbn:{clean_isbn}"))
            .append_pair("maxResults", "6");
        match fetch_json::<GbSearchResponse>(agent, url.as_str()) {
            Some(resp) => items = resp.items,
            None => http_ok = false,
        }
    }

    if http_ok && items.is_empty() {
        let q = match (title.is_empty(), norm_author.is_empty()) {
            (false, false) => format!("{title} {norm_author}"),
            (false, true) => title.to_owned(),
            (true, false) => format!("inauthor:{norm_author}"),
            (true, true) => String::new(),
        };
        if !q.is_empty()
            && let Ok(mut url) = Url::parse(endpoint)
        {
            url.query_pairs_mut()
                .append_pair("q", &q)
                .append_pair("maxResults", "6");
            if let Some(resp) = fetch_json::<GbSearchResponse>(agent, url.as_str()) {
                items = resp.items;
            }
        }
    }

    items
        .into_iter()
        .filter_map(|vol| {
            let info = vol.volume_info;
            let full_title = combine_title_and_subtitle(&info.title, info.subtitle.as_deref());
            if full_title.is_empty() {
                return None;
            }
            let author_str = info
                .authors
                .iter()
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .take(4)
                .collect::<Vec<_>>()
                .join("; ");
            let description = info
                .description
                .as_deref()
                .map(strip_html_and_collapse)
                .unwrap_or_default();
            let publisher = info
                .publisher
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .to_owned();
            let pub_date = info
                .published_date
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .to_owned();
            let language = info
                .language
                .as_deref()
                .map(normalize_language_code)
                .unwrap_or_default();
            let tags = collect_unique_tags(
                info.categories
                    .iter()
                    .flat_map(|c| c.split('/'))
                    .map(str::trim),
                8,
            );

            let mut isbn13: Option<String> = None;
            let mut isbn10: Option<String> = None;
            for ident in &info.industry_identifiers {
                if let Some(norm) = normalize_isbn(&ident.identifier) {
                    if ident.kind.eq_ignore_ascii_case("ISBN_13") || norm.len() == 13 {
                        isbn13.get_or_insert(norm);
                    } else {
                        isbn10.get_or_insert(norm);
                    }
                }
            }
            let best_isbn = isbn13.or(isbn10).unwrap_or_default();

            let cover_url = info
                .image_links
                .and_then(|links| links.thumbnail.or(links.small_thumbnail))
                .and_then(|u| upgrade_google_books_cover_url(&u));
            let edition_note = info
                .page_count
                .filter(|&p| p > 0)
                .map(|p| format!("{p} pp."))
                .unwrap_or_default();

            let (series, mut series_index) = info
                .subtitle
                .as_deref()
                .and_then(extract_series_from_text)
                .or_else(|| extract_series_from_text(&info.title))
                .or_else(|| extract_series_from_text(&full_title))
                .unwrap_or_default();
            if series_index.is_empty()
                && let Some(num) = info
                    .series_info
                    .as_ref()
                    .and_then(|s| s.book_display_number.as_deref())
            {
                series_index = normalize_series_index(num);
            }

            Some(MetadataCandidate {
                source: MetadataSource::GoogleBooks.label().to_owned(),
                title: full_title,
                author: author_str,
                series,
                series_index,
                description,
                publisher,
                pub_date,
                language,
                tags,
                isbn: best_isbn,
                asin: String::new(),
                sort_title: String::new(),
                author_sort: String::new(),
                edition_note,
                cover_url,
                score: 0,
            })
        })
        .collect()
}
