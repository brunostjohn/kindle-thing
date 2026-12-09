//! Hidden series search and JSON chapter/page connector.

use super::super::{
    chapters::{normalize_volume_str, parse_chapter_label, vol_regex},
    dom::collect_text,
    types::{ComicChapter, ComicSeriesResult, HiddenComicProvider, HiddenComicSourceRef},
};
use anyhow::{Result, bail};
use kt_core::{
    dom_util::{collect_elements_by_tag, dom_attr, parse_html_dom},
    text::{absolutize_url, collapse_whitespace},
};
use reqwest::{
    Client,
    header::{ACCEPT, REFERER},
};
use std::collections::HashSet;
use url::Url;

pub(super) async fn search_dynastyscans(
    client: &Client,
    query: &str,
) -> Result<Vec<ComicSeriesResult>> {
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
        bail!("Search request HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    Ok(parse_search_html(&html))
}

fn parse_search_html(html: &str) -> Vec<ComicSeriesResult> {
    let dom = parse_html_dom(html);
    let mut links = Vec::new();
    collect_elements_by_tag(&dom.document, "a", &mut links);

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for a in links {
        let Some(href) = dom_attr(&a, "href") else {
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
        let title = collapse_whitespace(&collect_text(&a));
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

pub(super) async fn fetch_dynastyscans_chapters(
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
        bail!("Series JSON HTTP {}", resp.status());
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

pub(super) async fn fetch_dynastyscans_chapter_pages(
    client: &Client,
    permalink: &str,
) -> Result<Vec<String>> {
    let url = format!("https://dynasty-scans.com/chapters/{permalink}.json");
    let resp = client
        .get(&url)
        .header(REFERER, "https://dynasty-scans.com/")
        .header(ACCEPT, "application/json")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Chapter JSON HTTP {}", resp.status());
    }
    let json: serde_json::Value = resp.json().await?;
    let Some(pages) = json.get("pages").and_then(serde_json::Value::as_array) else {
        bail!("Chapter had no pages.");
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
