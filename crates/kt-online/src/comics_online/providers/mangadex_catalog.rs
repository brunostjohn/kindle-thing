//! Structured JSON catalog search, official volume mapping, and per-volume cover lookup.

use super::super::{
    chapters::{normalize_volume_str, parse_numeric_token},
    dom::capitalize_word,
    types::{API_APP_USER_AGENT, ComicSeriesResult, HiddenComicProvider, HiddenComicSourceRef},
};
use anyhow::{Result, bail};
use reqwest::{
    Client,
    header::{ACCEPT, USER_AGENT},
};
use std::collections::HashMap;
use url::Url;

pub(in super::super) async fn search_mangadex(
    client: &Client,
    query: &str,
) -> Result<Vec<ComicSeriesResult>> {
    let mut url = Url::parse("https://api.mangadex.org/manga")?;
    url.query_pairs_mut()
        .append_pair("title", query)
        .append_pair("limit", "16")
        .append_pair("includes[]", "cover_art")
        .append_pair("includes[]", "author")
        .append_pair("includes[]", "artist")
        .append_pair("order[followedCount]", "desc");

    let resp = client
        .get(url)
        .header(USER_AGENT, API_APP_USER_AGENT)
        .header(ACCEPT, "application/json")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("Catalog search HTTP {}", resp.status());
    }
    let json: serde_json::Value = resp.json().await?;
    let Some(items) = json.get("data").and_then(serde_json::Value::as_array) else {
        return Ok(Vec::new());
    };

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(id) = item.get("id").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let attrs = item.get("attributes").unwrap_or(&serde_json::Value::Null);
        let title_map = attrs.get("title").and_then(serde_json::Value::as_object);
        let title = pick_localized(title_map, &["en", "ja-ro", "en-us"]);
        if title.is_empty() {
            continue;
        }
        let mut alt_titles = Vec::new();
        if let Some(alts) = attrs.get("altTitles").and_then(serde_json::Value::as_array) {
            for a in alts {
                if let Some(obj) = a.as_object() {
                    for k in ["en", "ja-ro", "en-us"] {
                        if let Some(t) = obj.get(k).and_then(serde_json::Value::as_str) {
                            let clean = t.trim();
                            if !clean.is_empty() && !alt_titles.iter().any(|x| x == clean) {
                                alt_titles.push(clean.to_owned());
                            }
                        }
                    }
                }
            }
        }

        let desc_map = attrs
            .get("description")
            .and_then(serde_json::Value::as_object);
        let description = pick_localized(desc_map, &["en", "en-us"]);
        let year = attrs
            .get("year")
            .and_then(serde_json::Value::as_i64)
            .filter(|&y| y > 0)
            .map(|y| y.to_string())
            .unwrap_or_default();
        let expected_volume_count = attrs
            .get("lastVolume")
            .and_then(serde_json::Value::as_str)
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|&v| v > 0);
        let status = attrs
            .get("status")
            .and_then(serde_json::Value::as_str)
            .map(capitalize_word)
            .unwrap_or_default();
        let orig_lang = attrs
            .get("originalLanguage")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("ja");
        let (media_type, direction) = match orig_lang {
            "ko" => ("Manhwa".to_owned(), "ltr".to_owned()),
            "zh" | "zh-hk" => ("Manhua".to_owned(), "ltr".to_owned()),
            "en" => ("Comic".to_owned(), "ltr".to_owned()),
            _ => ("Manga".to_owned(), "rtl".to_owned()),
        };

        let mut tags = Vec::new();
        if let Some(tag_arr) = attrs.get("tags").and_then(serde_json::Value::as_array) {
            for t in tag_arr {
                let name = pick_localized(
                    t.get("attributes")
                        .and_then(|a| a.get("name"))
                        .and_then(serde_json::Value::as_object),
                    &["en"],
                );
                if !name.is_empty() && !tags.iter().any(|x: &String| x.eq_ignore_ascii_case(&name))
                {
                    tags.push(name);
                }
            }
        }
        tags.truncate(8);

        let mut authors = Vec::new();
        let mut cover_url = None;
        if let Some(rels) = item
            .get("relationships")
            .and_then(serde_json::Value::as_array)
        {
            for rel in rels {
                let kind = rel
                    .get("type")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                if (kind == "author" || kind == "artist")
                    && let Some(name) = rel
                        .get("attributes")
                        .and_then(|a| a.get("name"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    && !authors
                        .iter()
                        .any(|a: &String| a.eq_ignore_ascii_case(name))
                {
                    authors.push(name.to_owned());
                } else if kind == "cover_art"
                    && cover_url.is_none()
                    && let Some(fname) = rel
                        .get("attributes")
                        .and_then(|a| a.get("fileName"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains(".."))
                {
                    cover_url = Some(format!(
                        "https://uploads.mangadex.org/covers/{id}/{fname}.512.jpg"
                    ));
                }
            }
        }

        out.push(ComicSeriesResult {
            id: format!("comic:{id}"),
            title,
            alt_titles,
            author: authors.join("; "),
            description,
            cover_url,
            year,
            status,
            media_type,
            direction,
            language: "en".to_owned(),
            tags,
            sources: vec![HiddenComicSourceRef {
                provider: HiddenComicProvider::MangaDex,
                series_id: id.to_owned(),
                series_url: format!("https://mangadex.org/title/{id}"),
            }],
            mangadex_id: Some(id.to_owned()),
            expected_volume_count,
        });
    }
    Ok(out)
}

pub(in super::super) async fn fetch_mangadex_volume_map(
    client: &Client,
    manga_id: &str,
) -> Result<HashMap<String, String>> {
    // Query English and all-language aggregates concurrently so official volume boundaries
    // resolve in a single round-trip even when English chapter feeds are sparse.
    let (en_res, all_res) = tokio::join!(
        fetch_volume_map_for_lang(client, manga_id, Some("en")),
        fetch_volume_map_for_lang(client, manga_id, None),
    );
    let mut map = en_res.unwrap_or_default();
    if let Ok(all_lang_map) = all_res {
        for (ch, vol) in all_lang_map {
            map.entry(ch).or_insert(vol);
        }
    }
    Ok(map)
}

async fn fetch_volume_map_for_lang(
    client: &Client,
    manga_id: &str,
    lang: Option<&str>,
) -> Result<HashMap<String, String>> {
    let mut url = Url::parse(&format!(
        "https://api.mangadex.org/manga/{manga_id}/aggregate"
    ))?;
    if let Some(l) = lang {
        url.query_pairs_mut().append_pair("translatedLanguage[]", l);
    }

    let resp = client
        .get(url)
        .header(USER_AGENT, API_APP_USER_AGENT)
        .header(ACCEPT, "application/json")
        .send()
        .await?;
    if !resp.status().is_success() {
        return Ok(HashMap::new());
    }
    let json: serde_json::Value = resp.json().await?;
    let mut map = HashMap::new();
    let Some(vols) = json.get("volumes").and_then(serde_json::Value::as_object) else {
        return Ok(map);
    };

    for (vol_key, vol_obj) in vols {
        let Some(norm_vol) = normalize_volume_str(vol_key) else {
            continue;
        };
        let Some(chapters) = vol_obj
            .get("chapters")
            .and_then(serde_json::Value::as_object)
        else {
            continue;
        };
        for ch_key in chapters.keys() {
            if let Some(parsed) = parse_numeric_token(ch_key, false) {
                map.entry(parsed.canonical_lookup_key())
                    .or_insert_with(|| norm_vol.clone());
            }
        }
    }
    Ok(map)
}

pub(in super::super) async fn fetch_mangadex_volume_covers(
    client: &Client,
    manga_id: &str,
) -> Result<HashMap<String, String>> {
    const LIMIT: usize = 100;
    const MAX_PAGES: usize = 5;
    let mut ranked: HashMap<String, (u8, String)> = HashMap::new();
    let mut offset = 0usize;

    for _ in 0..MAX_PAGES {
        let mut url = Url::parse("https://api.mangadex.org/cover")?;
        url.query_pairs_mut()
            .append_pair("manga[]", manga_id)
            .append_pair("limit", &LIMIT.to_string())
            .append_pair("offset", &offset.to_string())
            .append_pair("order[volume]", "asc");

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
        let Some(data) = json.get("data").and_then(serde_json::Value::as_array) else {
            break;
        };
        let batch_len = data.len();
        if batch_len == 0 {
            break;
        }

        for item in data {
            let attrs = item.get("attributes").unwrap_or(&serde_json::Value::Null);
            let Some(vol) = attrs
                .get("volume")
                .and_then(serde_json::Value::as_str)
                .and_then(normalize_volume_str)
            else {
                continue;
            };
            let Some(fname) = attrs
                .get("fileName")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains(".."))
            else {
                continue;
            };
            let locale = attrs
                .get("locale")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let rank = match locale {
                "en" => 0,
                "ja" => 1,
                _ => 2,
            };
            let cover_url =
                format!("https://uploads.mangadex.org/covers/{manga_id}/{fname}.512.jpg");
            ranked
                .entry(vol)
                .and_modify(|cur| {
                    if rank < cur.0 {
                        *cur = (rank, cover_url.clone());
                    }
                })
                .or_insert((rank, cover_url));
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

    Ok(ranked.into_iter().map(|(k, (_, v))| (k, v)).collect())
}

fn pick_localized(
    map: Option<&serde_json::Map<String, serde_json::Value>>,
    preferred: &[&str],
) -> String {
    let Some(map) = map else {
        return String::new();
    };
    for &k in preferred {
        if let Some(s) = map.get(k).and_then(serde_json::Value::as_str) {
            let clean = s.trim();
            if !clean.is_empty() {
                return clean.to_owned();
            }
        }
    }
    for v in map.values() {
        if let Some(s) = v.as_str() {
            let clean = s.trim();
            if !clean.is_empty() {
                return clean.to_owned();
            }
        }
    }
    String::new()
}
