//! Structured JSON chapter feed pagination and image manifest lookup.

use super::super::{
    chapters::parse_chapter_label,
    types::{API_APP_USER_AGENT, ComicChapter, HiddenComicProvider},
};
use anyhow::{Result, bail};
use reqwest::{
    Client,
    header::{ACCEPT, USER_AGENT},
};
use url::Url;

pub(super) async fn fetch_mangadex_chapters(
    client: &Client,
    manga_id: &str,
) -> Result<Vec<ComicChapter>> {
    let mut chapters = fetch_chapters_for_lang(client, manga_id, Some("en")).await?;
    if chapters.is_empty() {
        chapters = fetch_chapters_for_lang(client, manga_id, None).await?;
    }
    Ok(chapters)
}

async fn fetch_chapters_for_lang(
    client: &Client,
    manga_id: &str,
    lang: Option<&str>,
) -> Result<Vec<ComicChapter>> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    const LIMIT: usize = 500;

    for _page in 0..8 {
        let mut url = Url::parse(&format!("https://api.mangadex.org/manga/{manga_id}/feed"))?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("limit", &LIMIT.to_string())
                .append_pair("offset", &offset.to_string())
                .append_pair("order[chapter]", "asc")
                .append_pair("includeExternalUrl", "0")
                .append_pair("contentRating[]", "safe")
                .append_pair("contentRating[]", "suggestive")
                .append_pair("contentRating[]", "erotica")
                .append_pair("contentRating[]", "pornographic");
            if let Some(l) = lang {
                qp.append_pair("translatedLanguage[]", l);
            }
        }
        let resp = client
            .get(url)
            .header(USER_AGENT, API_APP_USER_AGENT)
            .header(ACCEPT, "application/json")
            .send()
            .await?;
        if !resp.status().is_success() {
            break;
        }
        let json: serde_json::Value = resp.json().await?;
        let Some(arr) = json.get("data").and_then(serde_json::Value::as_array) else {
            break;
        };
        let batch_len = arr.len();
        for (idx, item) in arr.iter().enumerate() {
            let Some(ch_id) = item.get("id").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let attrs = item.get("attributes").unwrap_or(&serde_json::Value::Null);
            let pages = attrs
                .get("pages")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0) as usize;
            let has_external = attrs
                .get("externalUrl")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if pages == 0 || has_external {
                continue;
            }
            let vol_str = attrs.get("volume").and_then(serde_json::Value::as_str);
            let ch_str = attrs.get("chapter").and_then(serde_json::Value::as_str);
            let title_str = attrs
                .get("title")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let ch_lang = attrs
                .get("translatedLanguage")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("en")
                .to_owned();

            let raw_title = match (ch_str.filter(|s| !s.is_empty()), title_str.is_empty()) {
                (Some(c), false) => format!("Ch. {c} - {title_str}"),
                (Some(c), true) => format!("Ch. {c}"),
                (None, false) => title_str.to_owned(),
                (None, true) => format!("Chapter {}", offset + idx + 1),
            };
            let (explicit_volume, key) =
                parse_chapter_label(&raw_title, ch_str, vol_str, offset + idx + 1);
            let display_title = if title_str.is_empty() {
                format!("Ch. {}", key.display_number())
            } else {
                format!("Ch. {} - {title_str}", key.display_number())
            };

            out.push(ComicChapter {
                provider: HiddenComicProvider::MangaDex,
                chapter_id: ch_id.to_owned(),
                chapter_url: format!("https://mangadex.org/chapter/{ch_id}"),
                raw_title,
                display_title,
                key,
                explicit_volume,
                language: ch_lang,
                page_count_hint: pages,
                fallback_sources: Vec::new(),
            });
        }

        let total = json
            .get("total")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as usize;
        offset += batch_len;
        if batch_len < LIMIT || offset >= total {
            break;
        }
    }

    Ok(out)
}

pub(super) async fn fetch_mangadex_chapter_pages(
    client: &Client,
    chapter_id: &str,
) -> Result<Vec<String>> {
    let url = format!("https://api.mangadex.org/at-home/server/{chapter_id}");
    let resp = client
        .get(&url)
        .header(USER_AGENT, API_APP_USER_AGENT)
        .header(ACCEPT, "application/json")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Page server returned HTTP {}", resp.status());
    }
    let json: serde_json::Value = resp.json().await?;
    let base_url = json
        .get("baseUrl")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("Missing page server baseUrl"))?
        .trim_end_matches('/');
    let ch = json
        .get("chapter")
        .ok_or_else(|| anyhow::anyhow!("Missing chapter image manifest"))?;
    let hash = ch
        .get("hash")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("Missing chapter hash"))?;

    let (mode, files) = if let Some(arr) = ch
        .get("data")
        .and_then(serde_json::Value::as_array)
        .filter(|a| !a.is_empty())
    {
        ("data", arr)
    } else if let Some(arr) = ch
        .get("dataSaver")
        .and_then(serde_json::Value::as_array)
        .filter(|a| !a.is_empty())
    {
        ("data-saver", arr)
    } else {
        bail!("Chapter contains no downloadable images.");
    };

    let urls: Vec<String> = files
        .iter()
        .filter_map(|v| v.as_str())
        .map(|f| format!("{base_url}/{mode}/{hash}/{f}"))
        .collect();
    Ok(urls)
}
