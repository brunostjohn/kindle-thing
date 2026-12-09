//! Open Library interactive metadata search provider.

use crate::{
    filename_parser::extract_series_from_text,
    http::fetch_json,
    identifiers::normalize_asin,
    matching::{
        collect_unique_tags, combine_title_and_subtitle, normalize_author_for_search,
        normalize_language_code, normalize_volume_lookup_query, pick_best_isbn,
    },
    search::{MetadataCandidate, MetadataSource},
};
use kt_core::serde_util::deserialize_null_default;
use serde::Deserialize;
use url::Url;

#[derive(Deserialize)]
struct OlRichSearchResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    docs: Vec<OlRichSearchDoc>,
}

#[derive(Deserialize)]
struct OlRichSearchDoc {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    title: String,
    #[serde(default)]
    subtitle: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    author_name: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    publisher: Vec<String>,
    #[serde(default)]
    first_publish_year: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    language: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    subject: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    isbn: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    id_amazon: Vec<String>,
    #[serde(default)]
    cover_i: Option<u64>,
    #[serde(default)]
    edition_count: Option<u32>,
}

pub(crate) fn query_open_library_candidates(
    agent: &ureq::Agent,
    base_url: &str,
    title_variants: &[String],
    author: &str,
    isbn: Option<&str>,
) -> Vec<MetadataCandidate> {
    let base = base_url.trim_end_matches('/');
    const FIELDS: &str = "key,title,subtitle,author_name,publisher,first_publish_year,language,subject,isbn,id_amazon,cover_i,edition_count";
    let norm_author = normalize_author_for_search(author);
    let primary_title = title_variants.first().map(String::as_str).unwrap_or("");

    let mut docs = Vec::new();
    let mut http_ok = true;

    let run_query = |pairs: &[(&str, &str)]| -> Option<Vec<OlRichSearchDoc>> {
        let mut url = Url::parse(&format!("{base}/search.json")).ok()?;
        {
            let mut q = url.query_pairs_mut();
            for &(k, v) in pairs {
                q.append_pair(k, v);
            }
            q.append_pair("fields", FIELDS).append_pair("limit", "8");
        }
        fetch_json::<OlRichSearchResponse>(agent, url.as_str()).map(|r| r.docs)
    };

    if let Some(clean_isbn) = isbn {
        match run_query(&[("isbn", clean_isbn)]) {
            Some(found) => docs = found,
            None => http_ok = false,
        }
    }

    // 1. Structured title + author across progressively cleaner title variants
    if http_ok && docs.is_empty() && (!title_variants.is_empty() || !norm_author.is_empty()) {
        if title_variants.is_empty() {
            if let Some(found) = run_query(&[("author", &norm_author)]) {
                docs = found;
            } else {
                http_ok = false;
            }
        } else {
            for variant in title_variants.iter().take(3) {
                let res = if norm_author.is_empty() {
                    run_query(&[("title", variant.as_str())])
                } else {
                    run_query(&[("title", variant.as_str()), ("author", &norm_author)])
                };
                match res {
                    Some(found) if !found.is_empty() => {
                        docs = found;
                        break;
                    }
                    Some(_) => {}
                    None => {
                        http_ok = false;
                        break;
                    }
                }
            }
        }
    }

    // 2. Broad full-text `q=` fallback (handles typos, volume numbers, translated titles)
    if http_ok && docs.is_empty() && !primary_title.is_empty() {
        let (vol_title, _) = normalize_volume_lookup_query(primary_title);
        let broad = if norm_author.is_empty() {
            vol_title
        } else {
            format!("{vol_title} {norm_author}")
        };
        match run_query(&[("q", &broad)]) {
            Some(found) => docs = found,
            None => http_ok = false,
        }
    }

    // 3. Title-only retry when author metadata on the file was misspelled/mismatched
    if http_ok && docs.is_empty() && !primary_title.is_empty() && !norm_author.is_empty() {
        if let Some(found) = run_query(&[("title", primary_title)]) {
            docs = found;
        } else {
            http_ok = false;
        }
        if http_ok
            && docs.is_empty()
            && let Some(found) = run_query(&[("q", primary_title)])
        {
            docs = found;
        }
    }

    docs.into_iter()
        .filter_map(|doc| {
            let full_title = combine_title_and_subtitle(&doc.title, doc.subtitle.as_deref());
            if full_title.is_empty() {
                return None;
            }
            let authors: Vec<&str> = doc
                .author_name
                .iter()
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .take(3)
                .collect();
            let author_str = authors.join("; ");
            let publisher = doc
                .publisher
                .iter()
                .map(String::as_str)
                .map(str::trim)
                .find(|s| !s.is_empty())
                .unwrap_or("")
                .to_owned();
            let pub_date = doc
                .first_publish_year
                .filter(|&y| y > 0)
                .map(|y| y.to_string())
                .unwrap_or_default();
            let language = doc
                .language
                .first()
                .map(String::as_str)
                .map(normalize_language_code)
                .unwrap_or_default();
            let tags = collect_unique_tags(&doc.subject, 8);
            let best_isbn = pick_best_isbn(&doc.isbn).unwrap_or_default();
            let best_asin = doc
                .id_amazon
                .iter()
                .find_map(|a| normalize_asin(a))
                .unwrap_or_default();
            let cover_url = doc
                .cover_i
                .filter(|&id| id > 0)
                .map(|id| format!("https://covers.openlibrary.org/b/id/{id}-L.jpg"));
            let edition_note = doc
                .edition_count
                .filter(|&n| n > 1)
                .map(|n| format!("{n} editions"))
                .unwrap_or_default();

            let (series, series_index) = doc
                .subtitle
                .as_deref()
                .and_then(extract_series_from_text)
                .or_else(|| extract_series_from_text(&doc.title))
                .or_else(|| extract_series_from_text(&full_title))
                .unwrap_or_default();

            Some(MetadataCandidate {
                source: MetadataSource::OpenLibrary.label().to_owned(),
                title: full_title,
                author: author_str,
                series,
                series_index,
                description: String::new(),
                publisher,
                pub_date,
                language,
                tags,
                isbn: best_isbn,
                asin: best_asin,
                sort_title: String::new(),
                author_sort: String::new(),
                edition_note,
                cover_url,
                score: 0,
            })
        })
        .collect()
}
