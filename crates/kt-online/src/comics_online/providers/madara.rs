//! Generic WordPress manga template connector with shared HTML DOM and AJAX chapter parsing.

use super::super::{
    chapters::parse_chapter_label,
    dom::{collect_text, element_has_class},
    types::{ComicChapter, ComicSeriesResult, HiddenComicProvider, HiddenComicSourceRef},
};
use anyhow::{Result, bail};
use kt_core::{
    dom_util::{collect_elements_by_tag, dom_attr, parse_html_dom},
    text::{absolutize_url, collapse_whitespace},
};
use reqwest::{Client, header::REFERER};
use std::collections::HashSet;
use url::Url;

pub(super) async fn search_madara(
    client: &Client,
    provider: HiddenComicProvider,
    base_url: &str,
    query: &str,
) -> Result<Vec<ComicSeriesResult>> {
    let mut url = Url::parse(&format!("{}/", base_url.trim_end_matches('/')))?;
    url.query_pairs_mut()
        .append_pair("s", query)
        .append_pair("post_type", "wp-manga");
    let resp = client
        .get(url)
        .header(REFERER, provider.referer())
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Search request HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    Ok(parse_search_html(provider, base_url, &html))
}

fn parse_search_html(
    provider: HiddenComicProvider,
    base_url: &str,
    html: &str,
) -> Vec<ComicSeriesResult> {
    let dom = parse_html_dom(html);
    let mut divs = Vec::new();
    collect_elements_by_tag(&dom.document, "div", &mut divs);

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let prefix_code = match provider {
        HiddenComicProvider::MangaRead => "mr",
        HiddenComicProvider::ManhuaPlus => "mhp",
        _ => "mdr",
    };

    // Pass 1: Standard template search cards (`.c-tabs-item__content` / `.page-item-detail`).
    for card in divs {
        if !element_has_class(&card, "c-tabs-item__content")
            && !element_has_class(&card, "page-item-detail")
        {
            continue;
        }
        let mut links = Vec::new();
        collect_elements_by_tag(&card, "a", &mut links);
        let series_link = links.iter().find(|a| {
            let Some(href) = dom_attr(a, "href") else {
                return false;
            };
            is_series_href(&href)
        });
        let Some(a) = series_link else {
            continue;
        };
        let Some(href) = dom_attr(a, "href") else {
            continue;
        };
        let series_url = absolutize_url(base_url, &href);
        let slug = series_slug(&series_url);
        if slug.is_empty() || !seen.insert(slug.clone()) {
            continue;
        }

        let mut headings = Vec::new();
        collect_elements_by_tag(&card, "h3", &mut headings);
        collect_elements_by_tag(&card, "h4", &mut headings);
        let title = headings
            .iter()
            .map(|h| collapse_whitespace(&collect_text(h)))
            .find(|t| !t.is_empty())
            .or_else(|| dom_attr(a, "title").map(|s| collapse_whitespace(&s)))
            .unwrap_or_else(|| collapse_whitespace(&collect_text(a)));
        if title.is_empty() {
            continue;
        }

        let mut imgs = Vec::new();
        collect_elements_by_tag(&card, "img", &mut imgs);
        let cover_url = imgs
            .iter()
            .filter_map(|img| {
                dom_attr(img, "data-src")
                    .or_else(|| dom_attr(img, "data-lazy-src"))
                    .or_else(|| dom_attr(img, "src"))
            })
            .map(|u| u.trim().to_owned())
            .find(|u| u.starts_with("http") && !u.ends_with(".svg"));

        out.push(build_series_item(
            provider,
            prefix_code,
            slug,
            title,
            cover_url,
            series_url,
        ));
        if out.len() >= 14 {
            break;
        }
    }

    // Pass 2: Fallback for themed layouts emitting `/manga/{slug}/` links directly.
    if out.is_empty() {
        let mut links = Vec::new();
        collect_elements_by_tag(&dom.document, "a", &mut links);
        for a in links {
            let Some(href) = dom_attr(&a, "href") else {
                continue;
            };
            if !is_series_href(&href) {
                continue;
            }
            let series_url = absolutize_url(base_url, &href);
            let slug = series_slug(&series_url);
            if slug.is_empty() || !seen.insert(slug.clone()) {
                continue;
            }
            let title = dom_attr(&a, "title")
                .map(|s| collapse_whitespace(&s))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| collapse_whitespace(&collect_text(&a)));
            if title.is_empty() {
                continue;
            }
            let mut imgs = Vec::new();
            collect_elements_by_tag(&a, "img", &mut imgs);
            let cover_url = imgs
                .iter()
                .filter_map(|img| {
                    dom_attr(img, "data-src")
                        .or_else(|| dom_attr(img, "data-lazy-src"))
                        .or_else(|| dom_attr(img, "src"))
                })
                .map(|u| u.trim().to_owned())
                .find(|u| u.starts_with("http") && !u.ends_with(".svg"));
            out.push(build_series_item(
                provider,
                prefix_code,
                slug,
                title,
                cover_url,
                series_url,
            ));
            if out.len() >= 14 {
                break;
            }
        }
    }

    out
}

fn build_series_item(
    provider: HiddenComicProvider,
    prefix_code: &str,
    slug: String,
    title: String,
    cover_url: Option<String>,
    series_url: String,
) -> ComicSeriesResult {
    let is_manhua = provider == HiddenComicProvider::ManhuaPlus;
    ComicSeriesResult {
        id: format!("comic:{prefix_code}:{slug}"),
        title,
        alt_titles: Vec::new(),
        author: String::new(),
        description: String::new(),
        cover_url,
        year: String::new(),
        status: String::new(),
        media_type: if is_manhua {
            "Manhua".to_owned()
        } else {
            "Manga".to_owned()
        },
        direction: if is_manhua {
            "ltr".to_owned()
        } else {
            "rtl".to_owned()
        },
        language: "en".to_owned(),
        tags: Vec::new(),
        sources: vec![HiddenComicSourceRef {
            provider,
            series_id: slug,
            series_url,
        }],
        mangadex_id: None,
        expected_volume_count: None,
    }
}

fn is_series_href(href: &str) -> bool {
    let lower = href.to_ascii_lowercase();
    if lower.contains("/feed") || lower.contains("/chapter-") || lower.contains("?s=") {
        return false;
    }
    let path = Url::parse(href)
        .ok()
        .map(|u| u.path().to_owned())
        .unwrap_or_else(|| href.to_owned());
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    segs.len() == 2 && matches!(segs[0], "manga" | "comic" | "webtoon" | "series")
}

fn series_slug(series_url: &str) -> String {
    Url::parse(series_url)
        .ok()
        .and_then(|u| {
            u.path()
                .split('/')
                .filter(|s| !s.is_empty())
                .nth(1)
                .map(str::to_owned)
        })
        .unwrap_or_default()
}

pub(super) async fn fetch_madara_chapters(
    client: &Client,
    provider: HiddenComicProvider,
    base_url: &str,
    series_url: &str,
) -> Result<Vec<ComicChapter>> {
    let resp = client
        .get(series_url)
        .header(REFERER, provider.referer())
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Series request HTTP {}", resp.status());
    }
    let series_prefix = format!("{}/", resp.url().as_str().trim_end_matches('/'));
    let html = resp.text().await?;
    let mut chapters = parse_chapters_html(provider, base_url, &series_prefix, &html);

    // Standard AJAX chapter endpoint fallback (`POST {series_url}/ajax/chapters/`).
    if chapters.is_empty() {
        let ajax_url = format!("{}/ajax/chapters/", series_url.trim_end_matches('/'));
        if let Ok(ajax_resp) = client
            .post(&ajax_url)
            .header(REFERER, series_url)
            .header("X-Requested-With", "XMLHttpRequest")
            .send()
            .await
            && ajax_resp.status().is_success()
            && let Ok(ajax_html) = ajax_resp.text().await
        {
            chapters = parse_chapters_html(provider, base_url, &series_prefix, &ajax_html);
        }
    }
    Ok(chapters)
}

fn parse_chapters_html(
    provider: HiddenComicProvider,
    base_url: &str,
    series_prefix: &str,
    html: &str,
) -> Vec<ComicChapter> {
    let dom = parse_html_dom(html);
    let mut lis = Vec::new();
    collect_elements_by_tag(&dom.document, "li", &mut lis);

    let mut raw_list: Vec<(String, String, String)> = Vec::new();
    let mut seen = HashSet::new();
    for li in lis {
        if !element_has_class(&li, "wp-manga-chapter") {
            continue;
        }
        let mut links = Vec::new();
        collect_elements_by_tag(&li, "a", &mut links);
        let Some(a) = links.first() else {
            continue;
        };
        let Some(href) = dom_attr(a, "href") else {
            continue;
        };
        let full_url = absolutize_url(base_url, href.trim());
        if !full_url.starts_with(series_prefix) || !seen.insert(full_url.clone()) {
            continue;
        }
        let label = collapse_whitespace(&collect_text(a));
        raw_list.push((full_url.clone(), full_url, label));
    }

    raw_list.reverse();
    raw_list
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
                provider,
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
        .collect()
}

pub(super) async fn fetch_madara_chapter_pages(
    client: &Client,
    provider: HiddenComicProvider,
    chapter_url: &str,
) -> Result<Vec<String>> {
    let resp = client
        .get(chapter_url)
        .header(REFERER, provider.referer())
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Chapter page HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    let urls = parse_madara_chapter_pages_html(&html);
    if urls.is_empty() {
        bail!("No page images found for chapter.");
    }
    Ok(urls)
}

pub(in super::super) fn parse_madara_chapter_pages_html(html: &str) -> Vec<String> {
    let dom = parse_html_dom(html);
    let mut divs = Vec::new();
    collect_elements_by_tag(&dom.document, "div", &mut divs);

    let mut urls = Vec::new();
    for d in divs {
        if !element_has_class(&d, "reading-content") {
            continue;
        }
        let mut imgs = Vec::new();
        collect_elements_by_tag(&d, "img", &mut imgs);
        for img in imgs {
            let src = dom_attr(&img, "data-src")
                .or_else(|| dom_attr(&img, "data-lazy-src"))
                .or_else(|| dom_attr(&img, "src"))
                .map(|s| s.trim().to_owned());
            if let Some(u) = src
                && u.starts_with("http")
                && !u.contains("data:image")
            {
                urls.push(u);
            }
        }
        if !urls.is_empty() {
            break;
        }
    }
    urls
}
