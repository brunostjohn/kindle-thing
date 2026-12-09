//! Hidden HTML series search, chapter listing, and page extraction connector.

use super::super::{
    chapters::{parse_chapter_label, strip_group_prefix},
    dom::collect_text,
    types::{ComicChapter, ComicSeriesResult, HiddenComicProvider, HiddenComicSourceRef},
};
use anyhow::{Result, bail};
use kt_core::{
    dom_util::{collect_elements_by_tag, dom_attr, parse_html_dom},
    text::collapse_whitespace,
};
use reqwest::{Client, header::REFERER};
use std::collections::{HashMap, HashSet};
use url::Url;

pub(super) async fn search_mangapill(
    client: &Client,
    query: &str,
) -> Result<Vec<ComicSeriesResult>> {
    let mut url = Url::parse("https://mangapill.com/search")?;
    url.query_pairs_mut().append_pair("q", query);
    let resp = client
        .get(url)
        .header(REFERER, "https://mangapill.com/")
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

    let mut by_path: HashMap<String, (String, Option<String>)> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    for a in links {
        let Some(href) = dom_attr(&a, "href") else {
            continue;
        };
        if !href.starts_with("/manga/") {
            continue;
        }
        let mut imgs = Vec::new();
        collect_elements_by_tag(&a, "img", &mut imgs);
        let img_cover = imgs
            .first()
            .and_then(|img| dom_attr(img, "data-src").or_else(|| dom_attr(img, "src")));
        let text_title = collapse_whitespace(&collect_text(&a));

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

pub(super) async fn fetch_mangapill_chapters(
    client: &Client,
    series_url: &str,
) -> Result<Vec<ComicChapter>> {
    let resp = client
        .get(series_url)
        .header(REFERER, "https://mangapill.com/")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Series request HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    let dom = parse_html_dom(&html);
    let mut links = Vec::new();
    collect_elements_by_tag(&dom.document, "a", &mut links);

    let mut raw_list: Vec<(String, String, String)> = Vec::new();
    let mut seen = HashSet::new();
    for a in links {
        let Some(href) = dom_attr(&a, "href") else {
            continue;
        };
        if !href.starts_with("/chapters/") || !seen.insert(href.clone()) {
            continue;
        }
        let label = collapse_whitespace(&collect_text(&a));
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

pub(super) async fn fetch_mangapill_chapter_pages(
    client: &Client,
    chapter_url: &str,
) -> Result<Vec<String>> {
    let resp = client
        .get(chapter_url)
        .header(REFERER, "https://mangapill.com/")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Chapter page HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    let dom = parse_html_dom(&html);
    let mut imgs = Vec::new();
    collect_elements_by_tag(&dom.document, "img", &mut imgs);
    let urls: Vec<String> = imgs
        .into_iter()
        .filter(|img| {
            dom_attr(img, "class").is_some_and(|c| c.split_whitespace().any(|tok| tok == "js-page"))
        })
        .filter_map(|img| dom_attr(&img, "data-src").or_else(|| dom_attr(&img, "src")))
        .filter(|u| u.starts_with("http"))
        .collect();
    if urls.is_empty() {
        bail!("No page images found for chapter.");
    }
    Ok(urls)
}
