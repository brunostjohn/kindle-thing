//! Open Library search document matching and work edition / Kindle ASIN resolution.

use crate::{
    http::fetch_json,
    identifiers::normalize_asin,
    matching::{
        normalize_author_for_search, normalize_volume_lookup_query, pick_best_isbn,
        text_matches_exact_volume, token_overlap_score,
    },
};
use kt_core::serde_util::deserialize_null_default;
use serde::Deserialize;

#[derive(Deserialize)]
pub(crate) struct OlSearchResponse {
    #[serde(default)]
    pub(crate) docs: Vec<OlSearchDoc>,
}

#[derive(Clone, Deserialize)]
pub(crate) struct OlSearchDoc {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) key: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) title: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) alternative_title: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) author_name: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) isbn: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) id_amazon: Vec<String>,
    #[serde(default)]
    pub(crate) editions: Option<OlInlineEditions>,
}

#[derive(Clone, Default, Deserialize)]
pub(crate) struct OlInlineEditions {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) docs: Vec<OlInlineEditionDoc>,
}

#[derive(Clone, Deserialize)]
pub(crate) struct OlInlineEditionDoc {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) title: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) isbn: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) id_amazon: Vec<String>,
}

#[derive(Deserialize)]
pub(crate) struct OlEditionsResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) entries: Vec<OlEditionEntry>,
}

#[derive(Deserialize)]
pub(crate) struct OlLangRef {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) key: String,
}

#[derive(Deserialize)]
pub(crate) struct OlEditionEntry {
    #[serde(default)]
    pub(crate) physical_format: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) publishers: Vec<String>,
    #[serde(default)]
    pub(crate) identifiers: Option<OlEditionIdentifiers>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) isbn_13: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) isbn_10: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) languages: Vec<OlLangRef>,
}

fn canonical_iso639_3(lang: &str) -> Option<&'static str> {
    let raw = lang.trim().to_ascii_lowercase();
    let code = raw.rsplit('/').next().unwrap_or(&raw);
    let primary = code.split(['-', '_']).next().unwrap_or(code);
    match primary {
        "en" | "eng" => Some("eng"),
        "es" | "spa" => Some("spa"),
        "fr" | "fre" | "fra" => Some("fre"),
        "de" | "ger" | "deu" => Some("ger"),
        "pl" | "pol" => Some("pol"),
        "ja" | "jpn" => Some("jpn"),
        "it" | "ita" => Some("ita"),
        "pt" | "por" => Some("por"),
        "zh" | "chi" | "zho" => Some("chi"),
        "ko" | "kor" => Some("kor"),
        _ => None,
    }
}

/// Returns `Some(true)` if the edition explicitly matches `expected_lang`, `Some(false)` if it
/// explicitly declares a different language, or `None` if either side lacks language metadata.
fn edition_language_match(ed_langs: &[OlLangRef], expected_lang: &str) -> Option<bool> {
    let want = canonical_iso639_3(expected_lang)?;
    if ed_langs.is_empty() {
        return None;
    }
    let mut saw_known = false;
    for l in ed_langs {
        if let Some(code) = canonical_iso639_3(&l.key) {
            saw_known = true;
            if code == want {
                return Some(true);
            }
        }
    }
    saw_known.then_some(false)
}

#[derive(Deserialize)]
pub(crate) struct OlEditionIdentifiers {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) amazon: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum EditionTier {
    Disqualified = 0,
    Neutral = 1,
    Ebook = 2,
    Kindle = 3,
}

fn classify_edition(format: Option<&str>, publishers: &[String]) -> EditionTier {
    let fmt = format.unwrap_or("").to_ascii_lowercase();
    let pubs = publishers
        .iter()
        .map(|p| p.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" ");

    let is_audio = fmt == "cd"
        || fmt.contains("audio")
        || fmt.contains("audible")
        || fmt.contains("mp3")
        || fmt.contains("compact disc")
        || fmt.contains("cassette")
        || pubs.contains("audible")
        || pubs.contains("brilliance audio")
        || pubs.contains("recorded books")
        || pubs.contains("tantor")
        || pubs.contains("blackstone audio");
    if is_audio {
        return EditionTier::Disqualified;
    }

    if fmt.contains("kindle") {
        return EditionTier::Kindle;
    }
    if fmt.contains("ebook")
        || fmt.contains("e-book")
        || fmt.contains("electronic")
        || fmt.contains("digital")
    {
        return EditionTier::Ebook;
    }

    let is_print = fmt.contains("hardcover")
        || fmt.contains("paperback")
        || fmt.contains("hardback")
        || fmt.contains("mass market")
        || fmt.contains("board book")
        || fmt.contains("spiral")
        || fmt.contains("library binding")
        || fmt.contains("leather");
    if is_print {
        return EditionTier::Disqualified;
    }

    if pubs.contains("amazon digital") || pubs.contains("kindle") {
        return EditionTier::Kindle;
    }

    EditionTier::Neutral
}

#[cfg(test)]
pub(crate) fn pick_edition_kindle_asin(
    entries: &[OlEditionEntry],
) -> (Option<(EditionTier, String)>, Vec<String>) {
    let mut best: Option<(EditionTier, String)> = None;
    let mut disqualified_asins = Vec::new();

    for entry in entries {
        let Some(ids) = &entry.identifiers else {
            continue;
        };
        let tier = classify_edition(entry.physical_format.as_deref(), &entry.publishers);
        for raw in &ids.amazon {
            let Some(asin) = normalize_asin(raw) else {
                continue;
            };
            if tier == EditionTier::Disqualified {
                disqualified_asins.push(asin);
                continue;
            }
            if best.as_ref().is_none_or(|(b_tier, _)| tier > *b_tier) {
                best = Some((tier, asin));
            }
        }
    }

    (best, disqualified_asins)
}

pub(crate) fn pick_best_search_doc<'a>(
    docs: &'a [OlSearchDoc],
    query_title: &str,
    query_author: &str,
) -> Option<&'a OlSearchDoc> {
    let primary_author = normalize_author_for_search(query_author);
    let mut best: Option<(f32, &'a OlSearchDoc)> = None;

    for doc in docs {
        let mut title_score = token_overlap_score(query_title, &doc.title);
        for alt in &doc.alternative_title {
            title_score = title_score.max(token_overlap_score(query_title, alt));
        }
        if title_score < 0.65 {
            continue;
        }
        let author_bonus = if primary_author.is_empty() {
            0.0
        } else {
            let best_author = doc
                .author_name
                .iter()
                .map(|a| {
                    let norm_a = normalize_author_for_search(a);
                    token_overlap_score(&primary_author, a)
                        .max(token_overlap_score(&primary_author, &norm_a))
                })
                .fold(0.0f32, f32::max);
            if best_author < 0.45 {
                continue;
            }
            best_author * 0.35
        };
        let amazon_bonus = if doc.id_amazon.iter().any(|a| normalize_asin(a).is_some()) {
            0.05
        } else {
            0.0
        };
        let total = title_score + author_bonus + amazon_bonus;
        if best.is_none_or(|(score, _)| total > score) {
            best = Some((total, doc));
        }
    }

    best.map(|(_, doc)| doc)
}

pub(crate) fn pick_best_broad_doc(
    docs: &[OlSearchDoc],
    broad_query: &str,
    expected_vol: Option<&str>,
) -> Option<OlSearchDoc> {
    let mut best: Option<(f32, OlSearchDoc)> = None;

    for doc in docs {
        let mut candidate_titles: Vec<&str> = Vec::new();
        candidate_titles.push(&doc.title);
        for alt in &doc.alternative_title {
            candidate_titles.push(alt);
        }
        if let Some(ref eds) = doc.editions {
            for ed in &eds.docs {
                if !ed.title.is_empty() {
                    candidate_titles.push(&ed.title);
                }
            }
        }

        if let Some(vol) = expected_vol
            && !candidate_titles
                .iter()
                .any(|t| text_matches_exact_volume(t, vol))
        {
            continue;
        }

        let mut score = candidate_titles
            .iter()
            .map(|t| {
                let (norm_t, _) = normalize_volume_lookup_query(t);
                token_overlap_score(broad_query, &norm_t).max(token_overlap_score(broad_query, t))
            })
            .fold(0.0f32, f32::max);

        // Open Library sometimes indexes a work under its Japanese title (e.g. `鋼の錬金術師 1`)
        // whose English translations only appear in search indexing, not always in the first
        // inline edition snippet. Accept a top-ranked result with matching exact volume + ISBN/ASIN.
        if score < 0.45 {
            let is_non_ascii_title = !doc.title.is_ascii();
            let has_ids =
                !doc.isbn.is_empty() || doc.id_amazon.iter().any(|a| normalize_asin(a).is_some());
            if expected_vol.is_some() && is_non_ascii_title && has_ids {
                score = 0.55;
            } else {
                continue;
            }
        }

        let mut merged = doc.clone();
        if let Some(ref eds) = doc.editions {
            for ed in &eds.docs {
                merged.isbn.extend(ed.isbn.iter().cloned());
                merged.id_amazon.extend(ed.id_amazon.iter().cloned());
            }
        }
        let has_b_asin = merged.id_amazon.iter().any(|a| normalize_asin(a).is_some());
        let has_isbn = pick_best_isbn(&merged.isbn).is_some();
        let total = score + if has_b_asin { 0.12 } else { 0.0 } + if has_isbn { 0.08 } else { 0.0 };
        if best.as_ref().is_none_or(|(s, _)| total > *s) {
            best = Some((total, merged));
        }
    }

    best.map(|(_, doc)| doc)
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ResolvedWorkEditions {
    pub(crate) asin: Option<String>,
    pub(crate) isbn: Option<String>,
    pub(crate) publisher: Option<String>,
    pub(crate) edition_verified: bool,
    pub(crate) is_kindle_edition: bool,
    pub(crate) language_mismatch: bool,
}

pub(crate) fn resolve_work_editions_detailed(
    agent: &ureq::Agent,
    base_url: &str,
    work_key: &str,
    search_amazon_ids: &[String],
    expected_language: &str,
) -> ResolvedWorkEditions {
    if !work_key.starts_with("/works/") {
        return ResolvedWorkEditions::default();
    }
    let has_candidate_b_asin = search_amazon_ids
        .iter()
        .any(|id| normalize_asin(id).is_some());
    let mut all_disqualified = Vec::new();
    // Rank tuple: (lang_rank: 2=matches, 1=unknown, 0=mismatch, tier, asin, publisher, lang_mismatch)
    let mut best_overall: Option<(u8, EditionTier, String, Option<String>, bool)> = None;
    let mut fallback_isbn = None;
    let mut fallback_publisher = None;

    // Fetch up to 2 pages (200 editions) when we know the work has a B-ASIN,
    // or 1 page (50 editions) otherwise.
    let pages: &[(usize, usize)] = if has_candidate_b_asin {
        &[(0, 100), (100, 100)]
    } else {
        &[(0, 50)]
    };

    for &(offset, limit) in pages {
        let url = format!("{base_url}{work_key}/editions.json?limit={limit}&offset={offset}");
        let Some(resp) = fetch_json::<OlEditionsResponse>(agent, &url) else {
            break;
        };
        for e in &resp.entries {
            if fallback_isbn.is_none()
                && let Some(isbn) =
                    pick_best_isbn(&e.isbn_13).or_else(|| pick_best_isbn(&e.isbn_10))
            {
                fallback_isbn = Some(isbn);
            }
            if fallback_publisher.is_none()
                && let Some(pub_name) = e
                    .publishers
                    .first()
                    .map(|p| p.trim())
                    .filter(|p| !p.is_empty())
            {
                fallback_publisher = Some(pub_name.to_owned());
            }
            let Some(ids) = &e.identifiers else {
                continue;
            };
            let tier = classify_edition(e.physical_format.as_deref(), &e.publishers);
            let lang_m = edition_language_match(&e.languages, expected_language);
            let lang_rank: u8 = match lang_m {
                Some(true) => 2,
                None => 1,
                Some(false) => 0,
            };
            let is_lang_mismatch = lang_m == Some(false);
            for raw in &ids.amazon {
                let Some(asin) = normalize_asin(raw) else {
                    continue;
                };
                if tier == EditionTier::Disqualified {
                    all_disqualified.push(asin);
                    continue;
                }
                if best_overall
                    .as_ref()
                    .is_none_or(|(b_lang, b_tier, _, _, _)| (lang_rank, tier) > (*b_lang, *b_tier))
                {
                    let pub_name = e
                        .publishers
                        .first()
                        .map(|p| p.trim())
                        .filter(|p| !p.is_empty())
                        .map(str::to_owned);
                    best_overall = Some((lang_rank, tier, asin, pub_name, is_lang_mismatch));
                }
            }
        }
        if best_overall
            .as_ref()
            .is_some_and(|(lr, tier, _, _, _)| *lr >= 1 && *tier >= EditionTier::Ebook)
        {
            break;
        }
        if resp.entries.len() < limit {
            break;
        }
    }

    if let Some((_, tier, asin, pub_name, lang_mismatch)) = best_overall {
        return ResolvedWorkEditions {
            asin: Some(asin),
            isbn: fallback_isbn,
            publisher: pub_name.or(fallback_publisher),
            edition_verified: true,
            is_kindle_edition: tier >= EditionTier::Ebook,
            language_mismatch: lang_mismatch,
        };
    }

    // Fallback: pick a B-ASIN from the work's aggregated `id_amazon` that wasn't
    // disqualified as audio or print during the editions scan.
    let fallback_asin = search_amazon_ids
        .iter()
        .filter_map(|raw| normalize_asin(raw))
        .find(|asin| !all_disqualified.contains(asin));

    ResolvedWorkEditions {
        asin: fallback_asin,
        isbn: fallback_isbn,
        publisher: fallback_publisher,
        edition_verified: false,
        is_kindle_edition: false,
        language_mismatch: false,
    }
}

pub(crate) fn resolve_work_editions(
    agent: &ureq::Agent,
    base_url: &str,
    work_key: &str,
    search_amazon_ids: &[String],
) -> (Option<String>, Option<String>) {
    let resolved = resolve_work_editions_detailed(agent, base_url, work_key, search_amazon_ids, "");
    (resolved.asin, resolved.isbn)
}
