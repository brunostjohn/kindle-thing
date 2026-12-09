//! Hidden HTML book-list search, chapter extraction, and inline-script page connector.

use super::super::{
    chapters::parse_chapter_label,
    dom::{collect_text, element_has_class, find_element_by_id},
    types::{ComicChapter, ComicSeriesResult, HiddenComicProvider, HiddenComicSourceRef},
};
use anyhow::{Result, bail};
use kt_core::{
    dom_util::{collect_elements_by_tag, dom_attr, parse_html_dom},
    text::{absolutize_url, collapse_whitespace},
};
use regex::Regex;
use reqwest::{Client, header::REFERER};
use std::{collections::HashSet, sync::OnceLock};
use url::Url;

pub(super) async fn search_mangakatana(
    client: &Client,
    query: &str,
) -> Result<Vec<ComicSeriesResult>> {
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
        bail!("Search request HTTP {}", resp.status());
    }
    let final_url = resp.url().clone();
    let html = resp.text().await?;
    Ok(parse_mangakatana_search_html(final_url.as_str(), &html))
}

pub(in super::super) fn parse_mangakatana_search_html(
    final_url: &str,
    html: &str,
) -> Vec<ComicSeriesResult> {
    let dom = parse_html_dom(html);

    // Exact match redirects straight to `/manga/{slug}`.
    if let Ok(parsed) = Url::parse(final_url)
        && parsed.path().starts_with("/manga/")
    {
        let slug = parsed.path().trim_matches('/').to_owned();
        let mut h1s = Vec::new();
        collect_elements_by_tag(&dom.document, "h1", &mut h1s);
        let title = h1s
            .iter()
            .map(|h| collapse_whitespace(&collect_text(h)))
            .find(|t| !t.is_empty())
            .unwrap_or_default();
        if title.is_empty() {
            return Vec::new();
        }
        let mut imgs = Vec::new();
        collect_elements_by_tag(&dom.document, "img", &mut imgs);
        let cover_url = imgs
            .iter()
            .filter_map(|img| dom_attr(img, "src").or_else(|| dom_attr(img, "data-src")))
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
        let Some(href) = dom_attr(&a, "href") else {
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
        let title = collapse_whitespace(&collect_text(&a));
        if title.is_empty() {
            continue;
        }
        let mut imgs = Vec::new();
        collect_elements_by_tag(&card, "img", &mut imgs);
        let cover_url = imgs
            .iter()
            .filter_map(|img| dom_attr(img, "src").or_else(|| dom_attr(img, "data-src")))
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

pub(super) async fn fetch_mangakatana_chapters(
    client: &Client,
    series_url: &str,
) -> Result<Vec<ComicChapter>> {
    static CH_SLUG_RE: OnceLock<Regex> = OnceLock::new();
    let slug_re = CH_SLUG_RE
        .get_or_init(|| Regex::new(r"/c(\d+(?:\.\d+)?[a-z]?)(?:[/?#]|$)").expect("ch slug re"));

    let resp = client
        .get(series_url)
        .header(REFERER, "https://mangakatana.com/")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Series request HTTP {}", resp.status());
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
        let Some(href) = dom_attr(a, "href") else {
            continue;
        };
        let full_url = absolutize_url("https://mangakatana.com", &href);
        if !full_url.starts_with(&final_series_prefix) || !seen.insert(full_url.clone()) {
            continue;
        }
        let label = collapse_whitespace(&collect_text(a));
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

pub(super) async fn fetch_mangakatana_chapter_pages(
    client: &Client,
    chapter_url: &str,
) -> Result<Vec<String>> {
    let resp = client
        .get(chapter_url)
        .header(REFERER, "https://mangakatana.com/")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Chapter page HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    let urls = parse_mangakatana_chapter_pages_html(&html);
    if urls.is_empty() {
        bail!("No page images found for chapter.");
    }
    Ok(urls)
}

pub(in super::super) fn parse_mangakatana_chapter_pages_html(html: &str) -> Vec<String> {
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
