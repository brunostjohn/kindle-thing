//! Hidden vertical-scroll comic search, episode API listing, and viewer page connector.

use super::super::{
    dom::{collect_text, element_has_class, find_element_by_id},
    types::{
        ChapterKey, ComicChapter, ComicSeriesResult, HiddenComicProvider, HiddenComicSourceRef,
    },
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

pub(super) async fn search_webtoons(
    client: &Client,
    query: &str,
) -> Result<Vec<ComicSeriesResult>> {
    let mut url = Url::parse("https://www.webtoons.com/en/search")?;
    url.query_pairs_mut().append_pair("keyword", query);
    let resp = client
        .get(url)
        .header(REFERER, "https://www.webtoons.com/")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Search request HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    Ok(parse_webtoons_search_html(&html))
}

pub(in super::super) fn parse_webtoons_search_html(html: &str) -> Vec<ComicSeriesResult> {
    let dom = parse_html_dom(html);
    let mut links = Vec::new();
    collect_elements_by_tag(&dom.document, "a", &mut links);

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for a in links {
        let Some(title_no) = dom_attr(&a, "data-title-no") else {
            continue;
        };
        let title_no = title_no.trim().to_owned();
        if title_no.is_empty() || !seen.insert(title_no.clone()) {
            continue;
        }
        let href = dom_attr(&a, "href").unwrap_or_default();
        let series_url = if href.is_empty() {
            format!("https://www.webtoons.com/en/episodeList?titleNo={title_no}")
        } else {
            absolutize_url("https://www.webtoons.com", &href)
        };
        let mut strongs = Vec::new();
        collect_elements_by_tag(&a, "strong", &mut strongs);
        let title = strongs
            .iter()
            .filter(|s| element_has_class(s, "title"))
            .map(|s| collapse_whitespace(&collect_text(s)))
            .find(|t| !t.is_empty())
            .unwrap_or_default();
        if title.is_empty() {
            continue;
        }
        let mut divs = Vec::new();
        collect_elements_by_tag(&a, "div", &mut divs);
        let author = divs
            .iter()
            .filter(|d| element_has_class(d, "author"))
            .map(|d| collapse_whitespace(&collect_text(d)))
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        let mut imgs = Vec::new();
        collect_elements_by_tag(&a, "img", &mut imgs);
        let cover_url = imgs
            .first()
            .and_then(|img| dom_attr(img, "src").or_else(|| dom_attr(img, "data-src")))
            .filter(|u| u.starts_with("http"));

        out.push(ComicSeriesResult {
            id: format!("comic:wt:{title_no}"),
            title,
            alt_titles: Vec::new(),
            author,
            description: String::new(),
            cover_url,
            year: String::new(),
            status: String::new(),
            media_type: "Webtoon".to_owned(),
            direction: "ltr".to_owned(),
            language: "en".to_owned(),
            tags: Vec::new(),
            sources: vec![HiddenComicSourceRef {
                provider: HiddenComicProvider::Webtoons,
                series_id: title_no,
                series_url,
            }],
            mangadex_id: None,
            expected_volume_count: None,
        });
        if out.len() >= 14 {
            break;
        }
    }
    out
}

pub(super) async fn fetch_webtoons_chapters(
    client: &Client,
    title_no: &str,
) -> Result<Vec<ComicChapter>> {
    let url = format!("https://m.webtoons.com/api/v1/webtoon/{title_no}/episodes?pageSize=99999");
    let resp = client
        .get(&url)
        .header(REFERER, "https://m.webtoons.com/")
        .header(ACCEPT, "application/json")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Episode list HTTP {}", resp.status());
    }
    let json: serde_json::Value = resp.json().await?;
    let Some(eps) = json
        .get("result")
        .and_then(|r| r.get("episodeList"))
        .and_then(serde_json::Value::as_array)
    else {
        return Ok(Vec::new());
    };

    let mut out = Vec::with_capacity(eps.len());
    for (idx, ep) in eps.iter().enumerate() {
        let ep_no = ep
            .get("episodeNo")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or((idx + 1) as i64);
        let viewer_link = ep
            .get("viewerLink")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if viewer_link.is_empty() {
            continue;
        }
        let ch_url = absolutize_url("https://www.webtoons.com", viewer_link);
        let raw_title = ep
            .get("episodeTitle")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Episode {ep_no}"));
        let key = ChapterKey::integer(ep_no);
        out.push(ComicChapter {
            provider: HiddenComicProvider::Webtoons,
            chapter_id: format!("{title_no}:{ep_no}"),
            chapter_url: ch_url,
            raw_title: raw_title.clone(),
            display_title: raw_title,
            key,
            explicit_volume: None,
            language: "en".to_owned(),
            page_count_hint: 0,
            fallback_sources: Vec::new(),
        });
    }
    Ok(out)
}

pub(super) async fn fetch_webtoons_chapter_pages(
    client: &Client,
    chapter_url: &str,
) -> Result<Vec<String>> {
    let resp = client
        .get(chapter_url)
        .header(REFERER, "https://www.webtoons.com/")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Viewer page HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    let dom = parse_html_dom(&html);
    let container = find_element_by_id(&dom.document, "_imageList").unwrap_or(dom.document);
    let mut imgs = Vec::new();
    collect_elements_by_tag(&container, "img", &mut imgs);
    let urls: Vec<String> = imgs
        .into_iter()
        .filter_map(|img| dom_attr(&img, "data-url").or_else(|| dom_attr(&img, "src")))
        .map(|u| u.trim().to_owned())
        .filter(|u| {
            u.starts_with("http")
                && u.contains("pstatic.net")
                && !u.contains("bg_transparency")
                && !u.contains("watermark")
        })
        .collect();
    if urls.is_empty() {
        bail!("No episode images found.");
    }
    Ok(urls)
}
