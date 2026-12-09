//! Cached catalog index, chapter listing, and page connector.

use super::super::{
    chapters::parse_chapter_label,
    dom::{canonical_comic_key, collect_text},
    types::{ComicChapter, ComicSeriesResult, HiddenComicProvider, HiddenComicSourceRef},
};
use anyhow::{Result, bail};
use kt_core::{
    dom_util::{collect_elements_by_tag, dom_attr, parse_html_dom},
    text::{absolutize_url, collapse_whitespace},
};
use reqwest::{Client, header::REFERER};
use std::{
    collections::{HashMap, HashSet},
    sync::OnceLock,
    time::{Duration, Instant},
};

type ProjectsCatalogCache = tokio::sync::RwLock<Option<(Instant, Vec<ComicSeriesResult>)>>;

fn projects_catalog_cache() -> &'static ProjectsCatalogCache {
    static CACHE: OnceLock<ProjectsCatalogCache> = OnceLock::new();
    CACHE.get_or_init(|| tokio::sync::RwLock::new(None))
}

async fn load_catalog_projects(client: &Client) -> Result<Vec<ComicSeriesResult>> {
    {
        let cached = projects_catalog_cache().read().await;
        if let Some((fetched_at, list)) = cached.as_ref()
            && fetched_at.elapsed() < Duration::from_secs(600)
        {
            return Ok(list.clone());
        }
    }

    let resp = client
        .get("https://tcbonepiecechapters.com/projects")
        .header(REFERER, "https://tcbonepiecechapters.com/")
        .timeout(Duration::from_secs(6))
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Catalog HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    let parsed = parse_projects_html(&html);
    if !parsed.is_empty() {
        *projects_catalog_cache().write().await = Some((Instant::now(), parsed.clone()));
    }
    Ok(parsed)
}

/// Best-effort background pre-warm for the cached projects catalog so the user's first search
/// doesn't pay a cold catalog fetch.
pub async fn warm_tcbscans_cache(client: &Client) {
    let _ = load_catalog_projects(client).await;
}

pub(super) async fn search_tcbscans(
    client: &Client,
    query: &str,
) -> Result<Vec<ComicSeriesResult>> {
    let all_projects = load_catalog_projects(client).await?;

    let q_key = canonical_comic_key(query);
    let q_tokens: Vec<&str> = q_key.split_whitespace().collect();
    if q_tokens.is_empty() {
        return Ok(Vec::new());
    }
    Ok(all_projects
        .into_iter()
        .filter(|item| {
            let t_key = canonical_comic_key(&item.title);
            t_key.contains(&q_key) || q_tokens.iter().all(|tok| t_key.contains(tok))
        })
        .collect())
}

fn parse_projects_html(html: &str) -> Vec<ComicSeriesResult> {
    let dom = parse_html_dom(html);
    let mut links = Vec::new();
    collect_elements_by_tag(&dom.document, "a", &mut links);

    let mut by_path: HashMap<String, (String, Option<String>)> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for a in links {
        let Some(href) = dom_attr(&a, "href") else {
            continue;
        };
        if !href.starts_with("/mangas/") {
            continue;
        }
        let mut imgs = Vec::new();
        collect_elements_by_tag(&a, "img", &mut imgs);
        let cover = imgs
            .first()
            .and_then(|img| dom_attr(img, "src").or_else(|| dom_attr(img, "data-src")))
            .map(|u| absolutize_url("https://tcbonepiecechapters.com", &u));
        let text = collapse_whitespace(&collect_text(&a));
        let entry = by_path.entry(href.clone()).or_insert_with(|| {
            order.push(href.clone());
            (String::new(), None)
        });
        if entry.0.is_empty() && !text.is_empty() {
            entry.0 = text;
        }
        if entry.1.is_none() && cover.is_some() {
            entry.1 = cover;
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
                id: format!("comic:tcb:{path}"),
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
                    provider: HiddenComicProvider::TcbScans,
                    series_id: path.clone(),
                    series_url: format!("https://tcbonepiecechapters.com{path}"),
                }],
                mangadex_id: None,
                expected_volume_count: None,
            })
        })
        .collect()
}

pub(super) async fn fetch_tcbscans_chapters(
    client: &Client,
    series_url: &str,
) -> Result<Vec<ComicChapter>> {
    let resp = client
        .get(series_url)
        .header(REFERER, "https://tcbonepiecechapters.com/")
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
        let full_url = format!("https://tcbonepiecechapters.com{href}");
        raw_list.push((href, full_url, label));
    }
    raw_list.reverse();
    Ok(raw_list
        .into_iter()
        .enumerate()
        .map(|(idx, (ch_id, ch_url, label))| {
            let (explicit_volume, key) = parse_chapter_label(&label, None, None, idx + 1);
            let display_title = if label.is_empty() {
                format!("Ch. {}", key.display_number())
            } else {
                label.clone()
            };
            ComicChapter {
                provider: HiddenComicProvider::TcbScans,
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

pub(super) async fn fetch_tcbscans_chapter_pages(
    client: &Client,
    chapter_url: &str,
) -> Result<Vec<String>> {
    let resp = client
        .get(chapter_url)
        .header(REFERER, "https://tcbonepiecechapters.com/")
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
        .filter_map(|img| dom_attr(&img, "src").or_else(|| dom_attr(&img, "data-src")))
        .map(|u| u.trim().to_owned())
        .filter(|u| u.contains("cdn.onepiecechapters.com/") || u.contains("/CDN-M-A-N/"))
        .collect();
    if urls.is_empty() {
        bail!("No page images found for chapter.");
    }
    Ok(urls)
}
