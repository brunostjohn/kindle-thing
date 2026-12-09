//! Hidden HTML series search, metadata, chapter list, and long-strip page connector.

use super::super::{
    chapters::parse_chapter_label,
    dom::collect_text,
    types::{ComicChapter, ComicSeriesResult, HiddenComicProvider, HiddenComicSourceRef},
};
use anyhow::{Result, bail};
use kt_core::{
    dom_util::{collect_elements_by_tag, dom_attr, parse_html_dom},
    text::collapse_whitespace,
};
use reqwest::{Client, header::REFERER};
use std::collections::HashSet;
use url::Url;

pub(super) async fn search_weebcentral(
    client: &Client,
    query: &str,
) -> Result<Vec<ComicSeriesResult>> {
    let mut url = Url::parse("https://weebcentral.com/search/data")?;
    url.query_pairs_mut()
        .append_pair("text", query)
        .append_pair("display_mode", "Full Display")
        .append_pair("limit", "20");

    let resp = client.get(url).send().await?;
    if !resp.status().is_success() {
        bail!("Search request HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    Ok(parse_search_html(&html))
}

fn parse_search_html(html: &str) -> Vec<ComicSeriesResult> {
    let dom = parse_html_dom(html);
    let mut articles = Vec::new();
    collect_elements_by_tag(&dom.document, "article", &mut articles);

    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();

    for art in articles {
        let mut links = Vec::new();
        collect_elements_by_tag(&art, "a", &mut links);
        let Some(series_href) = links
            .iter()
            .filter_map(|a| dom_attr(a, "href"))
            .find(|h| h.contains("/series/"))
        else {
            continue;
        };

        let Some(series_id) = extract_series_id(&series_href) else {
            continue;
        };
        if !seen_ids.insert(series_id.clone()) {
            continue;
        }
        let series_url = if series_href.starts_with("http") {
            series_href
        } else {
            format!("https://weebcentral.com{series_href}")
        };

        let mut title = links
            .iter()
            .filter(|a| dom_attr(a, "href").is_some_and(|h| h.contains("/series/")))
            .map(collect_text)
            .map(|t| collapse_whitespace(&t))
            .find(|t| !t.is_empty() && !t.eq_ignore_ascii_case("official"))
            .unwrap_or_default();

        let mut imgs = Vec::new();
        collect_elements_by_tag(&art, "img", &mut imgs);
        let cover_url = imgs
            .iter()
            .filter_map(|img| {
                let src = dom_attr(img, "src")?;
                if src.contains("/cover/") || src.starts_with("http") {
                    Some(src)
                } else {
                    None
                }
            })
            .next();

        if title.is_empty() {
            title = imgs
                .iter()
                .filter_map(|img| dom_attr(img, "alt"))
                .map(|alt| alt.trim_end_matches(" cover").trim().to_owned())
                .find(|s| !s.is_empty())
                .unwrap_or_default();
        }
        if title.is_empty() {
            continue;
        }

        let full_text = collapse_whitespace(&collect_text(&art));
        let (media_type, direction) = if full_text.contains("Manhwa") {
            ("Manhwa".to_owned(), "ltr".to_owned())
        } else if full_text.contains("Manhua") {
            ("Manhua".to_owned(), "ltr".to_owned())
        } else if full_text.contains("OEL") {
            ("Comic".to_owned(), "ltr".to_owned())
        } else {
            ("Manga".to_owned(), "rtl".to_owned())
        };

        let status = if full_text.contains("Complete") {
            "Completed".to_owned()
        } else if full_text.contains("Ongoing") {
            "Ongoing".to_owned()
        } else if full_text.contains("Hiatus") {
            "Hiatus".to_owned()
        } else {
            String::new()
        };

        let mut author = String::new();
        for a in &links {
            if let Some(href) = dom_attr(a, "href")
                && href.contains("author=")
            {
                let name = collapse_whitespace(&collect_text(a));
                if !name.is_empty() {
                    if !author.is_empty() {
                        author.push_str("; ");
                    }
                    author.push_str(&name);
                }
            }
        }

        out.push(ComicSeriesResult {
            id: format!("comic:wc:{series_id}"),
            title,
            alt_titles: Vec::new(),
            author,
            description: String::new(),
            cover_url,
            year: String::new(),
            status,
            media_type,
            direction,
            language: "en".to_owned(),
            tags: Vec::new(),
            sources: vec![HiddenComicSourceRef {
                provider: HiddenComicProvider::WeebCentral,
                series_id,
                series_url,
            }],
            mangadex_id: None,
            expected_volume_count: None,
        });
    }
    out
}

fn extract_series_id(href: &str) -> Option<String> {
    let idx = href.find("/series/")?;
    let rest = &href[idx + "/series/".len()..];
    let id = rest.split('/').next()?.trim();
    (!id.is_empty()).then(|| id.to_owned())
}

#[derive(Default)]
pub(in super::super) struct PrimarySeriesMeta {
    pub author: String,
    pub description: String,
    pub year: String,
    pub status: String,
    pub media_type: String,
    pub tags: Vec<String>,
    pub cover_url: Option<String>,
}

pub(in super::super) async fn fetch_weebcentral_series_meta(
    client: &Client,
    series_url: &str,
) -> Result<PrimarySeriesMeta> {
    let resp = client.get(series_url).send().await?;
    if !resp.status().is_success() {
        bail!("Series request HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    let dom = parse_html_dom(&html);
    let mut meta = PrimarySeriesMeta::default();

    let mut lis = Vec::new();
    collect_elements_by_tag(&dom.document, "li", &mut lis);
    for li in lis {
        let mut strongs = Vec::new();
        collect_elements_by_tag(&li, "strong", &mut strongs);
        let label = strongs
            .first()
            .map(|s| collapse_whitespace(&collect_text(s)).to_ascii_lowercase())
            .unwrap_or_default();
        if label.starts_with("author") {
            let mut links = Vec::new();
            collect_elements_by_tag(&li, "a", &mut links);
            let names: Vec<String> = links
                .iter()
                .map(|a| collapse_whitespace(&collect_text(a)))
                .filter(|s| !s.is_empty())
                .collect();
            if !names.is_empty() {
                meta.author = names.join("; ");
            }
        } else if label.starts_with("tag") {
            let mut links = Vec::new();
            collect_elements_by_tag(&li, "a", &mut links);
            meta.tags = links
                .iter()
                .map(|a| collapse_whitespace(&collect_text(a)))
                .filter(|s| !s.is_empty())
                .take(8)
                .collect();
        } else if label.starts_with("type") {
            let mut links = Vec::new();
            collect_elements_by_tag(&li, "a", &mut links);
            if let Some(t) = links.first().map(|a| collapse_whitespace(&collect_text(a))) {
                meta.media_type = t;
            }
        } else if label.starts_with("status") {
            let mut links = Vec::new();
            collect_elements_by_tag(&li, "a", &mut links);
            if let Some(s) = links.first().map(|a| collapse_whitespace(&collect_text(a))) {
                meta.status = s;
            }
        } else if label.starts_with("released") {
            let text = collapse_whitespace(&collect_text(&li));
            if let Some(y) = text
                .split_whitespace()
                .find(|w| w.len() == 4 && w.chars().all(|c| c.is_ascii_digit()))
            {
                meta.year = y.to_owned();
            }
        } else if label.starts_with("description") {
            let mut ps = Vec::new();
            collect_elements_by_tag(&li, "p", &mut ps);
            if let Some(p) = ps.first() {
                meta.description = collapse_whitespace(&collect_text(p));
            }
        }
    }

    if meta.description.is_empty() {
        let mut metas = Vec::new();
        collect_elements_by_tag(&dom.document, "meta", &mut metas);
        for m in metas {
            let is_desc = dom_attr(&m, "property").as_deref() == Some("og:description")
                || dom_attr(&m, "name").as_deref() == Some("description");
            if is_desc && let Some(content) = dom_attr(&m, "content") {
                let clean = collapse_whitespace(&content);
                if clean.len() > 20 {
                    meta.description = clean;
                    break;
                }
            }
        }
    }

    Ok(meta)
}

pub(super) async fn fetch_weebcentral_chapters(
    client: &Client,
    series_id: &str,
) -> Result<Vec<ComicChapter>> {
    let url = format!("https://weebcentral.com/series/{series_id}/full-chapter-list");
    let resp = client.get(&url).send().await?;
    if !resp.status().is_success() {
        bail!("Chapter list HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    Ok(parse_chapters_html(&html))
}

fn parse_chapters_html(html: &str) -> Vec<ComicChapter> {
    let dom = parse_html_dom(html);
    let mut links = Vec::new();
    collect_elements_by_tag(&dom.document, "a", &mut links);

    let mut raw_list: Vec<(String, String, String)> = Vec::new();
    let mut seen = HashSet::new();
    for a in links {
        let Some(href) = dom_attr(&a, "href") else {
            continue;
        };
        if !href.contains("/chapters/") {
            continue;
        }
        let ch_id = href
            .split("/chapters/")
            .nth(1)
            .unwrap_or("")
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("")
            .trim()
            .to_owned();
        if ch_id.is_empty() || !seen.insert(ch_id.clone()) {
            continue;
        }
        let mut spans = Vec::new();
        collect_elements_by_tag(&a, "span", &mut spans);
        let label = spans
            .iter()
            .map(|s| collapse_whitespace(&collect_text(s)))
            .find(|t| {
                !t.is_empty() && !t.eq_ignore_ascii_case("last read") && !t.contains("Last Read")
            })
            .unwrap_or_else(|| collapse_whitespace(&collect_text(&a)));
        let ch_url = if href.starts_with("http") {
            href
        } else {
            format!("https://weebcentral.com{href}")
        };
        raw_list.push((ch_id, ch_url, label));
    }

    // Newest chapters appear first; reverse so fallback ordinals match reading order.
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
                provider: HiddenComicProvider::WeebCentral,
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

pub(super) async fn fetch_weebcentral_chapter_pages(
    client: &Client,
    chapter_id: &str,
) -> Result<Vec<String>> {
    let url = format!(
        "https://weebcentral.com/chapters/{chapter_id}/images?is_prev=False&current_page=1&reading_style=long_strip"
    );
    let resp = client
        .get(&url)
        .header(
            REFERER,
            format!("https://weebcentral.com/chapters/{chapter_id}"),
        )
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Chapter images HTTP {}", resp.status());
    }
    let html = resp.text().await?;
    let dom = parse_html_dom(&html);
    let mut imgs = Vec::new();
    collect_elements_by_tag(&dom.document, "img", &mut imgs);
    let urls: Vec<String> = imgs
        .into_iter()
        .filter_map(|img| {
            let src = dom_attr(&img, "src")?;
            if src.contains("/static/images/") || src.trim().is_empty() {
                return None;
            }
            Some(if src.starts_with("http") {
                src
            } else {
                format!("https://weebcentral.com{src}")
            })
        })
        .collect();
    if urls.is_empty() {
        bail!("No page images found for chapter.");
    }
    Ok(urls)
}
