//! AniList GraphQL and MangaDex REST metadata providers for manga and comics.

use crate::{
    http::{fetch_json, post_json, validate_public_https_url},
    matching::{
        collect_unique_tags, normalize_language_code, pick_localized_map_value,
        strip_html_and_collapse,
    },
    search::{MetadataCandidate, MetadataSource},
};
use kt_core::serde_util::deserialize_null_default;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use url::Url;

const ANILIST_MANGA_QUERY: &str = r#"query ($q: String) {
  Page(perPage: 5) {
    media(search: $q, type: MANGA) {
      title { romaji english }
      description(asHtml: false)
      genres
      startDate { year month day }
      coverImage { extraLarge large }
      staff(perPage: 4) { edges { role node { name { full } } } }
      format
    }
  }
}"#;

#[derive(Deserialize)]
struct AniListResponse {
    #[serde(default)]
    data: Option<AniListData>,
}

#[derive(Deserialize)]
struct AniListData {
    #[serde(rename = "Page", default)]
    page: Option<AniListPage>,
}

#[derive(Deserialize)]
struct AniListPage {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    media: Vec<AniListMedia>,
}

#[derive(Deserialize)]
struct AniListMedia {
    #[serde(default)]
    title: Option<AniListTitle>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    genres: Vec<String>,
    #[serde(rename = "startDate", default)]
    start_date: Option<AniListDate>,
    #[serde(rename = "coverImage", default)]
    cover_image: Option<AniListCoverImage>,
    #[serde(default)]
    staff: Option<AniListStaff>,
    #[serde(default)]
    format: Option<String>,
}

#[derive(Deserialize)]
struct AniListTitle {
    #[serde(default)]
    romaji: Option<String>,
    #[serde(default)]
    english: Option<String>,
}

#[derive(Deserialize)]
struct AniListDate {
    #[serde(default)]
    year: Option<i32>,
    #[serde(default)]
    month: Option<u32>,
    #[serde(default)]
    day: Option<u32>,
}

#[derive(Deserialize)]
struct AniListCoverImage {
    #[serde(rename = "extraLarge", default)]
    extra_large: Option<String>,
    #[serde(default)]
    large: Option<String>,
}

#[derive(Deserialize)]
struct AniListStaff {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    edges: Vec<AniListStaffEdge>,
}

#[derive(Deserialize)]
struct AniListStaffEdge {
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    node: Option<AniListStaffNode>,
}

#[derive(Deserialize)]
struct AniListStaffNode {
    #[serde(default)]
    name: Option<AniListStaffName>,
}

#[derive(Deserialize)]
struct AniListStaffName {
    #[serde(default)]
    full: Option<String>,
}

#[derive(Deserialize)]
struct MangaDexResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    data: Vec<MangaDexManga>,
}

#[derive(Deserialize)]
struct MangaDexManga {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    attributes: MangaDexAttributes,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    relationships: Vec<MangaDexRelationship>,
}

#[derive(Deserialize, Default)]
struct MangaDexAttributes {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    title: HashMap<String, String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    description: HashMap<String, String>,
    #[serde(default)]
    year: Option<i32>,
    #[serde(rename = "originalLanguage", default)]
    original_language: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    tags: Vec<MangaDexTag>,
}

#[derive(Deserialize)]
struct MangaDexTag {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    attributes: MangaDexTagAttributes,
}

#[derive(Deserialize, Default)]
struct MangaDexTagAttributes {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    name: HashMap<String, String>,
}

#[derive(Deserialize)]
struct MangaDexRelationship {
    #[serde(
        rename = "type",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    kind: String,
    #[serde(default)]
    attributes: Option<serde_json::Value>,
}

pub(crate) fn query_anilist_candidates(
    agent: &ureq::Agent,
    endpoint: &str,
    search_title: &str,
) -> Vec<MetadataCandidate> {
    if search_title.trim().is_empty() {
        return Vec::new();
    }
    let payload = serde_json::json!({
        "query": ANILIST_MANGA_QUERY,
        "variables": { "q": search_title },
    });
    let Some(resp) = post_json::<AniListResponse>(agent, endpoint, &payload) else {
        return Vec::new();
    };
    let Some(media_list) = resp.data.and_then(|d| d.page).map(|p| p.media) else {
        return Vec::new();
    };

    media_list
        .into_iter()
        .filter_map(|media| {
            let title_obj = media.title?;
            let english = title_obj
                .english
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let romaji = title_obj
                .romaji
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let title = english.or(romaji)?.to_owned();

            let description = media
                .description
                .as_deref()
                .map(strip_html_and_collapse)
                .unwrap_or_default();
            let pub_date = media
                .start_date
                .and_then(|d| {
                    let y = d.year.filter(|&y| y > 0)?;
                    Some(
                        match (
                            d.month.filter(|&m| (1..=12).contains(&m)),
                            d.day.filter(|&day| (1..=31).contains(&day)),
                        ) {
                            (Some(m), Some(day)) => format!("{y:04}-{m:02}-{day:02}"),
                            (Some(m), None) => format!("{y:04}-{m:02}"),
                            _ => format!("{y:04}"),
                        },
                    )
                })
                .unwrap_or_default();

            let mut preferred_staff: Vec<String> = Vec::new();
            let mut fallback_staff: Vec<String> = Vec::new();
            let mut seen_staff: HashSet<String> = HashSet::new();
            if let Some(staff) = media.staff {
                for edge in staff.edges {
                    let Some(name) = edge
                        .node
                        .and_then(|n| n.name)
                        .and_then(|n| n.full)
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    if !seen_staff.insert(name.to_ascii_lowercase()) {
                        continue;
                    }
                    let role = edge.role.as_deref().unwrap_or("").to_ascii_lowercase();
                    if role.contains("story") || role.contains("original") || role.contains("art") {
                        preferred_staff.push(name);
                    } else {
                        fallback_staff.push(name);
                    }
                }
            }
            let author = if !preferred_staff.is_empty() {
                preferred_staff.join("; ")
            } else {
                fallback_staff.join("; ")
            };

            let cover_url = media
                .cover_image
                .and_then(|c| c.extra_large.or(c.large))
                .and_then(|u| validate_public_https_url(&u).ok().map(String::from));
            let tags = collect_unique_tags(&media.genres, 8);
            let edition_note = match media.format.as_deref().unwrap_or("") {
                "MANGA" => "Manga".to_owned(),
                "NOVEL" => "Light Novel".to_owned(),
                "ONE_SHOT" => "One-Shot".to_owned(),
                other => other.trim().to_owned(),
            };

            Some(MetadataCandidate {
                source: MetadataSource::AniList.label().to_owned(),
                series: title.clone(),
                title,
                author,
                series_index: String::new(),
                description,
                publisher: String::new(),
                pub_date,
                language: String::new(),
                tags,
                isbn: String::new(),
                asin: String::new(),
                sort_title: String::new(),
                author_sort: String::new(),
                edition_note,
                cover_url,
                score: 0,
            })
        })
        .collect()
}

pub(crate) fn query_mangadex_candidates(
    agent: &ureq::Agent,
    base_url: &str,
    search_title: &str,
) -> Vec<MetadataCandidate> {
    if search_title.trim().is_empty() {
        return Vec::new();
    }
    let base = base_url.trim_end_matches('/');
    let Ok(mut url) = Url::parse(&format!("{base}/manga")) else {
        return Vec::new();
    };
    url.query_pairs_mut()
        .append_pair("title", search_title)
        .append_pair("limit", "5")
        .append_pair("includes[]", "author")
        .append_pair("includes[]", "cover_art");

    let Some(resp) = fetch_json::<MangaDexResponse>(agent, url.as_str()) else {
        return Vec::new();
    };

    resp.data
        .into_iter()
        .filter_map(|manga| {
            let title =
                pick_localized_map_value(&manga.attributes.title, &["en", "ja-ro", "en-us"]);
            if title.is_empty() {
                return None;
            }
            let raw_desc =
                pick_localized_map_value(&manga.attributes.description, &["en", "en-us"]);
            let description = strip_html_and_collapse(&raw_desc);
            let pub_date = manga
                .attributes
                .year
                .filter(|&y| y > 0)
                .map(|y| y.to_string())
                .unwrap_or_default();
            let language = manga
                .attributes
                .original_language
                .as_deref()
                .map(normalize_language_code)
                .unwrap_or_default();
            let tags = collect_unique_tags(
                manga
                    .attributes
                    .tags
                    .iter()
                    .map(|t| pick_localized_map_value(&t.attributes.name, &["en"])),
                8,
            );

            let mut authors = Vec::new();
            let mut seen_authors = HashSet::new();
            for rel in &manga.relationships {
                if rel.kind == "author"
                    && let Some(name) = rel
                        .attributes
                        .as_ref()
                        .and_then(|a| a.get("name"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    && seen_authors.insert(name.to_ascii_lowercase())
                {
                    authors.push(name.to_owned());
                }
            }
            let author = authors.join("; ");

            let manga_id = manga.id.trim();
            let cover_url = manga
                .relationships
                .iter()
                .find(|r| r.kind == "cover_art")
                .and_then(|r| r.attributes.as_ref())
                .and_then(|a| a.get("fileName"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|name| {
                    !manga_id.is_empty()
                        && !name.is_empty()
                        && !name.contains('/')
                        && !name.contains('\\')
                        && !name.contains("..")
                })
                .and_then(|file_name| {
                    let candidate_url = format!(
                        "https://uploads.mangadex.org/covers/{manga_id}/{file_name}.512.jpg"
                    );
                    validate_public_https_url(&candidate_url)
                        .ok()
                        .map(String::from)
                });

            let edition_note = match manga
                .attributes
                .status
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str()
            {
                "completed" => "Completed".to_owned(),
                "ongoing" => "Ongoing".to_owned(),
                "hiatus" => "Hiatus".to_owned(),
                "cancelled" => "Cancelled".to_owned(),
                _ => String::new(),
            };

            Some(MetadataCandidate {
                source: MetadataSource::MangaDex.label().to_owned(),
                series: title.clone(),
                title,
                author,
                series_index: String::new(),
                description,
                publisher: String::new(),
                pub_date,
                language,
                tags,
                isbn: String::new(),
                asin: String::new(),
                sort_title: String::new(),
                author_sort: String::new(),
                edition_note,
                cover_url,
                score: 0,
            })
        })
        .collect()
}
