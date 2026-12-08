use crate::engine::doc_formats::xml_escape;
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    fs,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};
use url::{Host, Url};

const USER_AGENT: &str = concat!(
    "KindleThing/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/brunostjohn/kindle-thing)"
);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LookupResult {
    pub isbn: Option<String>,
    pub asin: Option<String>,
    pub author: Option<String>,
}

/// Returns true if `s` is a canonical 10-character Kindle/Amazon `B...` ASIN
/// (e.g. `B00B7NPRY8`). Print ISBN-10 values are intentionally rejected because
/// Kindles require a real Kindle `B...` ASIN for `EBOK` covers and Goodreads.
pub fn is_kindle_asin(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 10
        && bytes[0] == b'B'
        && bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && bytes.iter().any(u8::is_ascii_digit)
}

/// Normalize a user-provided or file-embedded Kindle ASIN (or full Amazon URL).
/// Returns `Some("B0...")` only for a valid 10-character Kindle ASIN.
pub fn normalize_asin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(found) = extract_asin_from_url(trimmed) {
        return Some(found);
    }

    let stripped = strip_scheme_prefix(
        trimmed,
        &["mobi-asin:", "urn:asin:", "amazon:", "kindle:", "asin:"],
    );
    let candidate: String = stripped
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if is_kindle_asin(&candidate) {
        Some(candidate)
    } else {
        None
    }
}

/// Extract a Kindle `B...` ASIN from an Amazon product URL (e.g. `/dp/B00B7NPRY8`,
/// `/gp/product/B00B7NPRY8`, `/gp/aw/d/B00B7NPRY8`, `/exec/obidos/ASIN/B00B7NPRY8`).
pub fn extract_asin_from_url(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    if !lower.contains("amazon.") && !lower.contains("amzn.") && !lower.contains("/dp/") {
        return None;
    }
    for marker in [
        "/dp/",
        "/ebook/dp/",
        "/gp/product/",
        "/gp/aw/d/",
        "/exec/obidos/asin/",
        "/o/asin/",
        "/product/",
        "/d/",
        "asin=",
    ] {
        if let Some(idx) = lower.find(marker) {
            let rest = &raw[idx + marker.len()..];
            let token: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .map(|c| c.to_ascii_uppercase())
                .collect();
            if is_kindle_asin(&token) {
                return Some(token);
            }
        }
    }
    None
}

/// Validate and normalize an ISBN-13 or ISBN-10 (stripping hyphens, spaces, and `urn:isbn:` prefixes).
pub fn normalize_isbn(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = strip_scheme_prefix(trimmed, &["urn:isbn:", "isbn-13:", "isbn-10:", "isbn:"]);
    let cleaned: String = stripped
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if is_valid_isbn13(&cleaned) || is_valid_isbn10(&cleaned) {
        Some(cleaned)
    } else {
        None
    }
}

pub fn is_valid_isbn13(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 13 || !bytes.iter().all(u8::is_ascii_digit) {
        return false;
    }
    if !(s.starts_with("978") || s.starts_with("979")) {
        return false;
    }
    let sum: u32 = bytes
        .iter()
        .enumerate()
        .map(|(i, &b)| {
            let d = (b - b'0') as u32;
            if i % 2 == 0 { d } else { d * 3 }
        })
        .sum();
    sum.is_multiple_of(10)
}

pub fn is_valid_isbn10(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 10 {
        return false;
    }
    let mut sum: u32 = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let val = if i == 9 && b == b'X' {
            10
        } else if b.is_ascii_digit() {
            (b - b'0') as u32
        } else {
            return false;
        };
        sum += val * (10 - i as u32);
    }
    sum.is_multiple_of(11)
}

/// Scan free text (such as an EPUB copyright page or `<dc:identifier>` content)
/// for a valid ISBN-13 or labeled ISBN-10.
pub fn extract_isbn_from_text(text: &str) -> Option<String> {
    if let Some(direct) = normalize_isbn(text) {
        return Some(direct);
    }

    let bytes = text.as_bytes();
    let mut best_isbn10: Option<String> = None;

    for (i, ch) in text.char_indices() {
        if !ch.is_ascii_digit() {
            continue;
        }
        // Avoid starting in the middle of a longer alphanumeric token
        if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
            continue;
        }

        // Try collecting up to 13 ISBN characters allowing hyphens/spaces
        let mut digits = String::with_capacity(13);
        for c in text[i..].chars() {
            if c.is_ascii_digit() || (digits.len() == 9 && (c == 'X' || c == 'x')) {
                digits.push(c.to_ascii_uppercase());
                if digits.len() == 14 {
                    break;
                }
            } else if matches!(c, '-' | ' ' | '\u{2010}' | '\u{2011}' | '\u{2013}') {
                // Allow separators between groups
            } else {
                break;
            }
        }

        if digits.len() == 13 && is_valid_isbn13(&digits) {
            return Some(digits);
        }
        if digits.len() == 10 && best_isbn10.is_none() && is_valid_isbn10(&digits) {
            // Only accept ISBN-10 in free text if "isbn" appears nearby before it
            let mut window_start = i.saturating_sub(24);
            while window_start < i && !text.is_char_boundary(window_start) {
                window_start += 1;
            }
            let prefix = &text[window_start..i];
            if prefix.to_ascii_lowercase().contains("isbn") {
                best_isbn10 = Some(digits);
            }
        }
    }

    best_isbn10
}

/// Build an Amazon Kindle Store search URL for quickly finding a book's `B0...` ASIN.
pub fn amazon_search_url(title: &str, author: &str, isbn: &str) -> String {
    let mut query_parts = Vec::new();
    let clean_title = clean_search_title(title);
    if !clean_title.is_empty() {
        query_parts.push(clean_title);
    }
    let trimmed_author = author.split(';').next().unwrap_or("").trim();
    if !trimmed_author.is_empty() {
        query_parts.push(trimmed_author.to_owned());
    }
    if query_parts.is_empty() && !isbn.trim().is_empty() {
        query_parts.push(isbn.trim().to_owned());
    }
    let query = query_parts.join(" ");
    let mut url = url::Url::parse("https://www.amazon.com/s").expect("valid static URL");
    url.query_pairs_mut()
        .append_pair("k", &query)
        .append_pair("i", "digital-text");
    url.to_string()
}

fn strip_scheme_prefix<'a>(mut s: &'a str, prefixes: &[&str]) -> &'a str {
    let mut changed = true;
    while changed {
        changed = false;
        let lower = s.to_ascii_lowercase();
        for &p in prefixes {
            if lower.starts_with(p) {
                s = s[p.len()..].trim_start();
                changed = true;
                break;
            }
        }
    }
    s
}

/// Strip bracketed/parenthetical rip tags and file extensions from titles before querying Open Library.
pub fn clean_search_title(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut depth_paren = 0usize;
    let mut depth_bracket = 0usize;
    for ch in raw.chars() {
        match ch {
            '(' => depth_paren += 1,
            ')' => depth_paren = depth_paren.saturating_sub(1),
            '[' => depth_bracket += 1,
            ']' => depth_bracket = depth_bracket.saturating_sub(1),
            _ if depth_paren == 0 && depth_bracket == 0 => {
                if ch == '_' {
                    out.push(' ');
                } else {
                    out.push(ch);
                }
            }
            _ => {}
        }
    }
    let cleaned = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        raw.trim().to_owned()
    } else {
        cleaned
    }
}

// ============================================================================
// Open Library Background Metadata Lookup
// ============================================================================

#[derive(Deserialize)]
struct OlSearchResponse {
    #[serde(default)]
    docs: Vec<OlSearchDoc>,
}

#[derive(Clone, Deserialize)]
struct OlSearchDoc {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    key: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    title: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    alternative_title: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    author_name: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    isbn: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    id_amazon: Vec<String>,
    #[serde(default)]
    editions: Option<OlInlineEditions>,
}

#[derive(Clone, Default, Deserialize)]
struct OlInlineEditions {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    docs: Vec<OlInlineEditionDoc>,
}

#[derive(Clone, Deserialize)]
struct OlInlineEditionDoc {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    title: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    isbn: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    id_amazon: Vec<String>,
}

#[derive(Deserialize)]
struct OlEditionsResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    entries: Vec<OlEditionEntry>,
}

#[derive(Deserialize)]
struct OlEditionEntry {
    #[serde(default)]
    physical_format: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    publishers: Vec<String>,
    #[serde(default)]
    identifiers: Option<OlEditionIdentifiers>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    isbn_13: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    isbn_10: Vec<String>,
}

#[derive(Deserialize)]
struct OlEditionIdentifiers {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    amazon: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum EditionTier {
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

fn pick_best_isbn(raw_isbns: &[String]) -> Option<String> {
    let mut fallback_13 = None;
    let mut fallback_10 = None;
    for raw in raw_isbns {
        if let Some(norm) = normalize_isbn(raw) {
            if norm.len() == 13 {
                // Prefer English-language registration groups (978-0, 978-1, 979-8) when a work
                // aggregates both Japanese/foreign and English ISBNs.
                if norm.starts_with("9780") || norm.starts_with("9781") || norm.starts_with("9798")
                {
                    return Some(norm);
                }
                if fallback_13.is_none() {
                    fallback_13 = Some(norm);
                }
            } else if fallback_10.is_none() {
                fallback_10 = Some(norm);
            }
        }
    }
    fallback_13.or(fallback_10)
}

#[cfg(test)]
fn pick_edition_kindle_asin(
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

pub(crate) fn normalize_tokens(s: &str) -> Vec<String> {
    s.to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(crate) fn token_overlap_score(expected: &str, candidate: &str) -> f32 {
    let a = normalize_tokens(expected);
    let b = normalize_tokens(candidate);
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let matches_in_b = a.iter().filter(|t| b.contains(t)).count();
    let matches_in_a = b.iter().filter(|t| a.contains(t)).count();
    let recall = matches_in_b as f32 / a.len() as f32;
    let precision = matches_in_a as f32 / b.len() as f32;
    if recall + precision == 0.0 {
        0.0
    } else {
        2.0 * recall * precision / (recall + precision)
    }
}

fn pick_best_search_doc<'a>(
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

/// Normalize a title like `"Fullmetal Alchemist Vol. 1"` or `"Blue Exorcist v03"` into
/// `("Fullmetal Alchemist 1", Some("1"))` for Open Library's broad `q=` search.
pub(crate) fn normalize_volume_lookup_query(title: &str) -> (String, Option<String>) {
    static VOL_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = VOL_RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)(?:,|\s|-|:)*\b(?:vol(?:ume)?\.?\s*|v\.?\s*|book\s+|tome\s+|#)\s*0*(\d+)\b",
        )
        .expect("valid volume lookup regex")
    });
    if let Some(cap) = re.captures(title)
        && let Some(m) = cap.get(0)
        && let Some(num) = cap.get(1)
    {
        let vol = num.as_str().to_owned();
        let prefix = title[..m.start()].trim();
        let suffix = title[m.end()..].trim();
        let query = if suffix.is_empty() {
            format!("{prefix} {vol}")
        } else {
            format!("{prefix} {vol} {suffix}")
        }
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
        return (query, Some(vol));
    }
    (title.trim().to_owned(), None)
}

pub(crate) fn text_matches_exact_volume(text: &str, vol: &str) -> bool {
    let bytes = text.as_bytes();
    let needle = vol.as_bytes();
    let mut i = 0usize;
    while i + needle.len() <= bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
            let after_idx = i + needle.len();
            let next_ok = after_idx == bytes.len() || !bytes[after_idx].is_ascii_digit();
            // Reject omnibus ranges like `1-3` or `1–3` when looking for single volume `1`.
            let range_after = text[after_idx..].trim_start();
            let is_range = (range_after.starts_with('-') || range_after.starts_with('–'))
                && range_after
                    .trim_start_matches(['-', '–', ' '])
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_digit());
            if prev_ok && next_ok && !is_range {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn pick_best_broad_doc(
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

fn build_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(8)))
        .timeout_connect(Some(Duration::from_secs(4)))
        .user_agent(USER_AGENT)
        .build();
    config.into()
}

fn fetch_json<T: for<'de> Deserialize<'de>>(agent: &ureq::Agent, url: &str) -> Option<T> {
    let mut response = agent.get(url).call().ok()?;
    let body = response.body_mut().read_to_string().ok()?;
    serde_json::from_str(&body).ok()
}

#[derive(Clone, Debug, Default)]
struct ResolvedWorkEditions {
    asin: Option<String>,
    isbn: Option<String>,
    publisher: Option<String>,
    edition_verified: bool,
    is_kindle_edition: bool,
}

fn resolve_work_editions_detailed(
    agent: &ureq::Agent,
    base_url: &str,
    work_key: &str,
    search_amazon_ids: &[String],
) -> ResolvedWorkEditions {
    if !work_key.starts_with("/works/") {
        return ResolvedWorkEditions::default();
    }
    let has_candidate_b_asin = search_amazon_ids
        .iter()
        .any(|id| normalize_asin(id).is_some());
    let mut all_disqualified = Vec::new();
    let mut best_overall: Option<(EditionTier, String, Option<String>)> = None;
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
                    .is_none_or(|(b_tier, _, _)| tier > *b_tier)
                {
                    let pub_name = e
                        .publishers
                        .first()
                        .map(|p| p.trim())
                        .filter(|p| !p.is_empty())
                        .map(str::to_owned);
                    best_overall = Some((tier, asin, pub_name));
                }
            }
        }
        if best_overall
            .as_ref()
            .is_some_and(|(tier, _, _)| *tier >= EditionTier::Ebook)
        {
            break;
        }
        if resp.entries.len() < limit {
            break;
        }
    }

    if let Some((tier, asin, pub_name)) = best_overall {
        return ResolvedWorkEditions {
            asin: Some(asin),
            isbn: fallback_isbn,
            publisher: pub_name.or(fallback_publisher),
            edition_verified: true,
            is_kindle_edition: tier >= EditionTier::Ebook,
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
    }
}

fn resolve_work_editions(
    agent: &ureq::Agent,
    base_url: &str,
    work_key: &str,
    search_amazon_ids: &[String],
) -> (Option<String>, Option<String>) {
    let resolved = resolve_work_editions_detailed(agent, base_url, work_key, search_amazon_ids);
    (resolved.asin, resolved.isbn)
}

/// Convert `"Last, First"` author metadata (common in Calibre / Kindle Create / manga) into
/// `"First Last"` for higher-precision Open Library queries and token matching.
pub(crate) fn normalize_author_for_search(raw: &str) -> String {
    let first = raw.split(';').next().unwrap_or("").trim();
    if first.is_empty()
        || matches!(
            first.to_ascii_lowercase().as_str(),
            "unknown"
                | "unknown author"
                | "anonymous"
                | "n/a"
                | "none"
                | "various"
                | "various authors"
        )
    {
        return String::new();
    }
    if let Some((last, rest)) = first.split_once(',') {
        let last = last.trim();
        let rest = rest.trim();
        if !last.is_empty() && !rest.is_empty() && !rest.contains(',') {
            return format!("{rest} {last}");
        }
    }
    first.to_owned()
}

/// Build an ordered, deduplicated list of progressively cleaner search title variants:
/// 1. Core book title extracted by `parse_filename_metadata` (e.g. `"Stormlight Archive 01 - The Way of Kings"` -> `"The Way of Kings"`),
/// 2. Parenthetical/bracket-cleaned title (`clean_search_title`),
/// 3. Subtitle-stripped title (before `:` or ` - ` when leading part is at least 3 chars).
fn build_search_title_variants(raw_title: &str) -> Vec<String> {
    let mut variants: Vec<String> = Vec::new();
    let push_unique = |list: &mut Vec<String>, s: &str| {
        let trimmed = s.trim();
        if trimmed.len() >= 2
            && !list
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(trimmed))
        {
            list.push(trimmed.to_owned());
        }
    };

    let clean = clean_search_title(raw_title);
    let parsed = parse_filename_metadata(raw_title);
    // Prefer the parsed core title first when the raw string looks like a series-prefixed
    // or "Author - Title" filename/plugboard title (e.g. "Stormlight Archive 01 - The Way of Kings").
    if !parsed.title.is_empty()
        && (!parsed.series.is_empty() || !parsed.author.is_empty())
        && !parsed.title.eq_ignore_ascii_case(&clean)
    {
        push_unique(&mut variants, &parsed.title);
    }
    push_unique(&mut variants, &clean);
    if !parsed.title.is_empty() {
        push_unique(&mut variants, &parsed.title);
    }

    // Add subtitle-stripped fallback (e.g. "Dune: Book One" -> "Dune")
    let seed: Vec<String> = variants.clone();
    for v in &seed {
        if let Some((head, _)) = v.split_once(':') {
            let head = head.trim();
            if head.len() >= 3 {
                push_unique(&mut variants, head);
            }
        }
    }
    if parsed.series.is_empty()
        && parsed.author.is_empty()
        && let Some((head, _)) = clean.split_once(" - ")
    {
        let head = head.trim();
        if head.len() >= 3 {
            push_unique(&mut variants, head);
        }
    }

    variants
}

/// Structured evidence returned by [`lookup_kindle_asin_match`] so callers (like the PDOC → EBOK
/// upgrader) can classify matches into high-confidence, needs-review, or no-match gracefully.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AsinLookupMatch {
    pub asin: Option<String>,
    pub matched_title: String,
    pub matched_author: String,
    pub matched_publisher: String,
    pub isbn: Option<String>,
    pub title_score: f32,
    pub author_score: Option<f32>,
    pub volume_expected: Option<String>,
    pub volume_matched: bool,
    pub edition_verified: bool,
    pub is_kindle_edition: bool,
    pub used_broad_search: bool,
    pub source: String,
}

/// Search Open Library for a verified Kindle `B…` ASIN and return detailed match evidence for
/// graceful confidence scoring. Never panics; returns an empty match on network failure.
pub(crate) fn lookup_kindle_asin_match_with_base(
    base_url: &str,
    title: &str,
    author: &str,
    series: &str,
    series_index: &str,
    existing_isbn: &str,
) -> AsinLookupMatch {
    let mut out = AsinLookupMatch {
        source: "Open Library".to_owned(),
        ..Default::default()
    };

    let clean_title = clean_search_title(title);
    let norm_author = normalize_author_for_search(author);
    let raw_author = author.split(';').next().unwrap_or("").trim();
    let have_isbn = normalize_isbn(existing_isbn);

    // Derive expected volume number from explicit series_index first, else title volume marker.
    let (norm_vol_query, title_vol) = normalize_volume_lookup_query(&clean_title);
    let norm_idx = normalize_series_index(series_index);
    let expected_vol: Option<String> =
        if !norm_idx.is_empty() && norm_idx.as_bytes().iter().all(u8::is_ascii_digit) {
            Some(norm_idx)
        } else {
            title_vol
        };
    out.volume_expected = expected_vol.clone();

    // Build candidate title queries (full clean title, plus series+vol / subtitle-stripped fallback)
    let mut title_queries: Vec<String> = Vec::new();
    if clean_title.len() >= 2 {
        title_queries.push(clean_title.clone());
    }
    let clean_series = series.trim();
    if !clean_series.is_empty()
        && let Some(ref vol) = expected_vol
    {
        let sv = format!("{clean_series} Vol. {vol}");
        if !title_queries.iter().any(|q| q.eq_ignore_ascii_case(&sv)) {
            title_queries.push(sv);
        }
    }
    if let Some((before_colon, _)) = clean_title.split_once(':') {
        let stripped = before_colon.trim();
        if stripped.len() >= 3
            && !title_queries
                .iter()
                .any(|q| q.eq_ignore_ascii_case(stripped))
        {
            title_queries.push(stripped.to_owned());
        }
    }

    let agent = build_agent();
    let base = base_url.trim_end_matches('/');
    let mut matched_doc: Option<OlSearchDoc> = None;
    let mut matched_by_isbn = false;
    let mut used_broad = false;

    // 1. Exact ISBN lookup
    if let Some(ref isbn) = have_isbn
        && let Ok(mut url) = url::Url::parse(&format!("{base}/search.json"))
    {
        url.query_pairs_mut()
            .append_pair("isbn", isbn)
            .append_pair(
                "fields",
                "key,title,alternative_title,author_name,isbn,id_amazon",
            )
            .append_pair("limit", "3");
        if let Some(resp) = fetch_json::<OlSearchResponse>(&agent, url.as_str())
            && !resp.docs.is_empty()
        {
            let idx = resp
                .docs
                .iter()
                .position(|d| d.id_amazon.iter().any(|a| normalize_asin(a).is_some()))
                .unwrap_or(0);
            matched_doc = resp.docs.into_iter().nth(idx);
            matched_by_isbn = matched_doc.is_some();
        }
    }

    // 2. Title + normalized author queries (with volume guard when expected_vol is known)
    if matched_doc.is_none() {
        'title_search: for q_title in &title_queries {
            let Ok(mut url) = url::Url::parse(&format!("{base}/search.json")) else {
                continue;
            };
            {
                let mut pairs = url.query_pairs_mut();
                pairs.append_pair("title", q_title);
                if !norm_author.is_empty() {
                    pairs.append_pair("author", &norm_author);
                }
                pairs
                    .append_pair(
                        "fields",
                        "key,title,alternative_title,author_name,isbn,id_amazon",
                    )
                    .append_pair("limit", "6");
            }
            if let Some(resp) = fetch_json::<OlSearchResponse>(&agent, url.as_str()) {
                let filtered: Vec<OlSearchDoc> = if let Some(ref vol) = expected_vol {
                    resp.docs
                        .into_iter()
                        .filter(|d| {
                            text_matches_exact_volume(&d.title, vol)
                                || d.alternative_title
                                    .iter()
                                    .any(|alt| text_matches_exact_volume(alt, vol))
                        })
                        .collect()
                } else {
                    resp.docs
                };
                if let Some(best) = pick_best_search_doc(&filtered, q_title, &norm_author) {
                    matched_doc = Some(best.clone());
                    break 'title_search;
                }
            }
        }
    }

    // 3. Broad `q=` fallback for manga/series volumes and translated works
    if matched_doc.is_none() {
        let mut broad_queries: Vec<String> = Vec::new();
        if !clean_series.is_empty()
            && let Some(ref vol) = expected_vol
        {
            broad_queries.push(format!("{clean_series} {vol}"));
        }
        if norm_vol_query.len() >= 2
            && !broad_queries
                .iter()
                .any(|q| q.eq_ignore_ascii_case(&norm_vol_query))
        {
            broad_queries.push(norm_vol_query.clone());
        }
        for bq in &broad_queries {
            let Ok(mut url) = url::Url::parse(&format!("{base}/search.json")) else {
                continue;
            };
            url.query_pairs_mut()
                .append_pair("q", bq)
                .append_pair(
                    "fields",
                    "key,title,alternative_title,author_name,isbn,id_amazon,editions,editions.title,editions.isbn,editions.id_amazon",
                )
                .append_pair("limit", "8");
            if let Some(resp) = fetch_json::<OlSearchResponse>(&agent, url.as_str())
                && let Some(best) = pick_best_broad_doc(&resp.docs, bq, expected_vol.as_deref())
            {
                matched_doc = Some(best);
                used_broad = true;
                break;
            }
        }
    }

    let Some(doc) = matched_doc else {
        return out;
    };

    out.matched_title = doc.title.trim().to_owned();
    out.matched_author = doc
        .author_name
        .first()
        .map(|a| a.trim().to_owned())
        .unwrap_or_default();
    out.used_broad_search = used_broad;

    // Score title similarity across all clean query variants and doc title/alternative titles/editions
    let mut doc_titles: Vec<&str> = vec![doc.title.as_str()];
    for alt in &doc.alternative_title {
        doc_titles.push(alt.as_str());
    }
    if let Some(ref eds) = doc.editions {
        for ed in &eds.docs {
            if !ed.title.is_empty() {
                doc_titles.push(ed.title.as_str());
            }
        }
    }

    let mut best_title_score = 0.0f32;
    let mut query_variants = title_queries.clone();
    if !norm_vol_query.is_empty() {
        query_variants.push(norm_vol_query);
    }
    for qt in &query_variants {
        for dt in &doc_titles {
            let (norm_dt, _) = normalize_volume_lookup_query(dt);
            best_title_score = best_title_score
                .max(token_overlap_score(qt, dt))
                .max(token_overlap_score(qt, &norm_dt));
        }
    }
    if matched_by_isbn {
        best_title_score = best_title_score.max(0.95);
    }
    out.title_score = best_title_score;

    // Score author similarity against both raw and normalized ("First Last") query author
    if !norm_author.is_empty() || !raw_author.is_empty() {
        let mut best_author_score = 0.0f32;
        for doc_a in &doc.author_name {
            let doc_a_norm = normalize_author_for_search(doc_a);
            for qa in [norm_author.as_str(), raw_author] {
                if qa.is_empty() {
                    continue;
                }
                best_author_score = best_author_score
                    .max(token_overlap_score(qa, doc_a))
                    .max(token_overlap_score(qa, &doc_a_norm));
            }
        }
        out.author_score = Some(best_author_score);
    }

    // Verify volume number agreement if a volume was expected
    out.volume_matched = match expected_vol.as_deref() {
        None => true,
        Some(vol) => doc_titles
            .iter()
            .any(|dt| text_matches_exact_volume(dt, vol)),
    };

    let resolved = resolve_work_editions_detailed(&agent, base, &doc.key, &doc.id_amazon);
    out.asin = resolved.asin;
    out.isbn = have_isbn
        .or_else(|| pick_best_isbn(&doc.isbn))
        .or(resolved.isbn);
    out.matched_publisher = resolved.publisher.unwrap_or_default();
    out.edition_verified = resolved.edition_verified;
    out.is_kindle_edition = resolved.is_kindle_edition;

    out
}

/// Best-effort Open Library lookup for missing ISBN / Kindle ASIN / Author.
/// Always non-panicking and bounded by short network timeouts.
pub fn lookup_open_library(
    title: &str,
    author: &str,
    existing_isbn: &str,
    existing_asin: &str,
) -> LookupResult {
    lookup_open_library_with_base(
        "https://openlibrary.org",
        title,
        author,
        existing_isbn,
        existing_asin,
    )
}

fn lookup_open_library_with_base(
    base_url: &str,
    title: &str,
    author: &str,
    existing_isbn: &str,
    existing_asin: &str,
) -> LookupResult {
    let mut out = LookupResult::default();
    let have_isbn = normalize_isbn(existing_isbn);
    let have_asin = normalize_asin(existing_asin);
    if have_isbn.is_some() && have_asin.is_some() {
        return out;
    }

    let agent = build_agent();
    let base = base_url.trim_end_matches('/');
    let mut matched_doc: Option<OlSearchDoc> = None;

    // 1. Exact ISBN lookup via Open Library Search API (gives work key + aggregated `id_amazon`)
    if let Some(ref isbn) = have_isbn
        && let Ok(mut url) = url::Url::parse(&format!("{base}/search.json"))
    {
        url.query_pairs_mut()
            .append_pair("isbn", isbn)
            .append_pair("fields", "key,title,author_name,isbn,id_amazon")
            .append_pair("limit", "3");
        if let Some(resp) = fetch_json::<OlSearchResponse>(&agent, url.as_str()) {
            let idx = resp
                .docs
                .iter()
                .position(|d| d.id_amazon.iter().any(|a| normalize_asin(a).is_some()))
                .unwrap_or(0);
            matched_doc = resp.docs.into_iter().nth(idx);
        }
    }

    // 2. Fallback to title + author search when ISBN wasn't present or didn't match
    if matched_doc.is_none() {
        let variants = build_search_title_variants(title);
        let primary_author = normalize_author_for_search(author);
        for candidate_title in &variants {
            if let Ok(mut url) = url::Url::parse(&format!("{base}/search.json")) {
                {
                    let mut pairs = url.query_pairs_mut();
                    pairs.append_pair("title", candidate_title);
                    if !primary_author.is_empty() {
                        pairs.append_pair("author", &primary_author);
                    }
                    pairs
                        .append_pair(
                            "fields",
                            "key,title,alternative_title,author_name,isbn,id_amazon",
                        )
                        .append_pair("limit", "6");
                }
                if let Some(resp) = fetch_json::<OlSearchResponse>(&agent, url.as_str())
                    && let Some(best) =
                        pick_best_search_doc(&resp.docs, candidate_title, &primary_author)
                {
                    matched_doc = Some(best.clone());
                    break;
                }
            }
        }
    }

    // 3. Broad `q=` fallback for manga/comic volumes & translated works (e.g. "Fullmetal Alchemist Vol. 1"
    //    where Open Library indexes the work under its Japanese title `鋼の錬金術師 1` with English editions).
    if matched_doc.is_none() {
        let clean_title = clean_search_title(title);
        let (broad_query, expected_vol) = normalize_volume_lookup_query(&clean_title);
        if broad_query.len() >= 2
            && let Ok(mut url) = url::Url::parse(&format!("{base}/search.json"))
        {
            url.query_pairs_mut()
                .append_pair("q", &broad_query)
                .append_pair(
                    "fields",
                    "key,title,alternative_title,author_name,isbn,id_amazon,editions,editions.title,editions.isbn,editions.id_amazon",
                )
                .append_pair("limit", "8");
            if let Some(resp) = fetch_json::<OlSearchResponse>(&agent, url.as_str())
                && let Some(best) =
                    pick_best_broad_doc(&resp.docs, &broad_query, expected_vol.as_deref())
            {
                matched_doc = Some(best);
            }
        }
    }

    let Some(doc) = matched_doc else {
        return out;
    };

    if have_isbn.is_none() {
        out.isbn = pick_best_isbn(&doc.isbn);
    }
    if author.trim().is_empty()
        && let Some(first_author) = doc.author_name.first()
        && !first_author.trim().is_empty()
    {
        out.author = Some(first_author.trim().to_owned());
    }

    if have_asin.is_none() {
        let (asin, edition_isbn) = resolve_work_editions(&agent, base, &doc.key, &doc.id_amazon);
        out.asin = asin;
        if have_isbn.is_none() && out.isbn.is_none() {
            out.isbn = edition_isbn;
        }
    }

    out
}

// ============================================================================
// Smart Filename & Scanlation Parser
// ============================================================================

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedFilenameMetadata {
    pub title: String,
    pub author: String,
    pub series: String,
    pub series_index: String,
    pub year: String,
    pub sort_title: String,
    pub author_sort: String,
}

/// Compute a library sort title by moving leading English articles (`The`, `A`, `An`)
/// to the end in `"Hobbit, The"` style whenever the remainder is non-empty.
pub fn compute_sort_title(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    for prefix in ["The ", "An ", "A "] {
        if let Some(head) = trimmed.get(..prefix.len())
            && head.eq_ignore_ascii_case(prefix)
        {
            let rest = trimmed[prefix.len()..].trim();
            if !rest.is_empty() {
                let article = &trimmed[..prefix.len() - 1];
                return format!("{rest}, {article}");
            }
        }
    }
    trimmed.to_owned()
}

/// Convert author names into `"Last, First"` sort order (preserving already comma-formatted
/// names and single-word names, and handling semicolon-separated multiple authors).
pub fn compute_author_sort(author: &str) -> String {
    author
        .split(';')
        .map(str::trim)
        .filter(|seg| !seg.is_empty())
        .map(sort_single_author)
        .collect::<Vec<_>>()
        .join("; ")
}

fn sort_single_author(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains(',') {
        return trimmed.to_owned();
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.len() <= 1 {
        return trimmed.to_owned();
    }
    let last = words[words.len() - 1];
    let last_clean = last.trim_end_matches('.').to_ascii_lowercase();
    if words.len() >= 3 && matches!(last_clean.as_str(), "jr" | "sr" | "ii" | "iii" | "iv" | "v") {
        let surname = words[words.len() - 2];
        let given = words[..words.len() - 2].join(" ");
        return format!("{surname}, {given} {last}");
    }
    let given = words[..words.len() - 1].join(" ");
    format!("{last}, {given}")
}

fn year_in_tag_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:^|[^0-9A-Za-z])((?:19|20)\d{2})(?:$|[^0-9A-Za-z])")
            .expect("valid year regex")
    })
}

fn volume_suffix_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(.+?)[\s,:]+(?:vol(?:ume)?\.?\s*|v\.?\s*|#\s*|no\.?\s*|tome\.?\s+|book\.?\s+|bk\.?\s*|part\.?\s+|pt\.?\s*|ch(?:apter)?\.?\s*)(\d+(?:\.\d+)?)$",
        )
        .expect("valid volume suffix regex")
    })
}

fn book_of_series_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:book|bk\.?|vol(?:ume)?\.?|part|pt\.?|tome|#)\s*(\d+(?:\.\d+)?|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve)\s+of\s+(.+)$",
        )
        .expect("valid book-of-series regex")
    })
}

fn bare_number_suffix_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(.+?)[\s,]+(\d{1,3}(?:\.\d+)?)$").expect("valid bare number suffix regex")
    })
}

fn bare_standalone_number_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^#?(\d{1,3}(?:\.\d+)?)$").expect("valid bare standalone number regex")
    })
}

fn standalone_volume_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:vol(?:ume)?\.?\s*|v\.?\s*|#\s*|no\.?\s*|tome\.?\s*|book\.?\s*|bk\.?\s*|part\.?\s*|pt\.?\s*|ch(?:apter)?\.?\s*)(\d+(?:\.\d+)?)$",
        )
        .expect("valid standalone volume regex")
    })
}

fn dash_separator_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+[-–—]\s+").expect("valid dash separator regex"))
}

fn parse_word_or_numeric_index(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "one" => "1".to_owned(),
        "two" => "2".to_owned(),
        "three" => "3".to_owned(),
        "four" => "4".to_owned(),
        "five" => "5".to_owned(),
        "six" => "6".to_owned(),
        "seven" => "7".to_owned(),
        "eight" => "8".to_owned(),
        "nine" => "9".to_owned(),
        "ten" => "10".to_owned(),
        "eleven" => "11".to_owned(),
        "twelve" => "12".to_owned(),
        _ => normalize_series_index(raw),
    }
}

/// Normalize a series index string (`"01"` -> `"1"`, `"1.0"` -> `"1"`, `"01.50"` -> `"1.5"`,
/// `".5"` -> `"0.5"`, `"#03"` -> `"3"`), returning empty string for blank inputs and
/// preserving non-numeric markers (e.g. `"1-3"`, `"Prologue"`).
pub fn normalize_series_index(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('#').trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some((int_part, frac_part)) = trimmed.split_once('.')
        && (!int_part.is_empty() || !frac_part.is_empty())
        && int_part.bytes().all(|b| b.is_ascii_digit())
        && frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        let int_clean = int_part.trim_start_matches('0');
        let int_norm = if int_clean.is_empty() { "0" } else { int_clean };
        let frac_clean = frac_part.trim_end_matches('0');
        return if frac_clean.is_empty() {
            int_norm.to_owned()
        } else {
            format!("{int_norm}.{frac_clean}")
        };
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let clean = trimmed.trim_start_matches('0');
        return if clean.is_empty() {
            "0".to_owned()
        } else {
            clean.to_owned()
        };
    }
    trimmed.to_owned()
}

/// Format a series index as a lexicographically sortable zero-padded token so Volume 2 always
/// sorts before Volume 10 and decimals (`1.5`) sort strictly between integers (`1` and `2`).
///
/// Examples: `"1"` -> `"0001.00"`, `"2"` -> `"0002.00"`, `"1.5"` -> `"0001.50"`,
/// `"10"` -> `"0010.00"`, `""` -> `"9999.00"`.
pub fn format_series_sort_index(raw: &str) -> String {
    let norm = normalize_series_index(raw);
    if norm.is_empty() {
        return "9999.00".to_owned();
    }
    let bytes = norm.as_bytes();
    let mut int_end = 0usize;
    while int_end < bytes.len() && bytes[int_end].is_ascii_digit() {
        int_end += 1;
    }
    if int_end == 0 {
        return format!("9999.00 {norm}");
    }
    let int_part = &norm[..int_end];
    let (frac_part, rest) = if bytes.get(int_end) == Some(&b'.')
        && bytes.get(int_end + 1).is_some_and(u8::is_ascii_digit)
    {
        let mut frac_end = int_end + 1;
        while frac_end < bytes.len() && bytes[frac_end].is_ascii_digit() {
            frac_end += 1;
        }
        (&norm[int_end + 1..frac_end], &norm[frac_end..])
    } else {
        ("", &norm[int_end..])
    };
    let int_padded = if int_part.len() < 4 {
        format!("{int_part:0>4}")
    } else {
        int_part.to_owned()
    };
    let frac_padded = match frac_part.len() {
        0 => "00".to_owned(),
        1 => format!("{frac_part}0"),
        _ => frac_part.to_owned(),
    };
    format!("{int_padded}.{frac_padded}{rest}")
}

/// Format a series index for display in titles (`pad_two = true` zero-pads single-digit
/// integer parts: `"1"` -> `"01"`, `"1.5"` -> `"01.5"`, `"10"` -> `"10"`).
pub fn format_series_display_index(raw: &str, pad_two: bool) -> String {
    let norm = normalize_series_index(raw);
    if norm.is_empty() || !pad_two {
        return norm;
    }
    if norm.bytes().all(|b| b.is_ascii_digit()) {
        if norm.len() == 1 {
            return format!("0{norm}");
        }
        return norm;
    }
    if let Some((int_part, frac_part)) = norm.split_once('.')
        && int_part.bytes().all(|b| b.is_ascii_digit())
        && frac_part.bytes().all(|b| b.is_ascii_digit())
        && int_part.len() == 1
    {
        return format!("0{int_part}.{frac_part}");
    }
    norm
}

/// Format a compact UI badge like `"The Stormlight Archive #1"` or `"Dune Chronicles"`.
pub fn format_series_badge(series: &str, series_index: &str) -> Option<String> {
    let s = series.trim();
    if s.is_empty() {
        return None;
    }
    let idx = normalize_series_index(series_index);
    if idx.is_empty() {
        Some(s.to_owned())
    } else {
        Some(format!("{s} #{idx}"))
    }
}

/// Returns `true` when `sort_title` is blank or matches the automatic non-series sort title
/// derived from `title`, indicating the user has not entered a custom manual sort override.
pub fn is_default_sort_title(title: &str, sort_title: &str) -> bool {
    let st = sort_title.trim();
    if st.is_empty() {
        return true;
    }
    let t = title.trim();
    st.eq_ignore_ascii_case(t) || st.eq_ignore_ascii_case(&compute_sort_title(t))
}

fn strip_leading_article(s: &str) -> Option<&str> {
    let trimmed = s.trim();
    for prefix in ["The ", "An ", "A "] {
        if let Some(head) = trimmed.get(..prefix.len())
            && head.eq_ignore_ascii_case(prefix)
        {
            let rest = trimmed[prefix.len()..].trim();
            if rest.chars().count() >= 2 {
                return Some(rest);
            }
        }
    }
    None
}

fn strip_ci_prefix_at_boundary<'a>(haystack: &'a str, needle: &str) -> Option<&'a str> {
    let needle = needle.trim();
    if needle.is_empty() {
        return None;
    }
    let mut h_iter = haystack.char_indices();
    for n_ch in needle.chars() {
        let (_, h_ch) = h_iter.next()?;
        if !h_ch.to_lowercase().eq(n_ch.to_lowercase()) {
            return None;
        }
    }
    let rest = match h_iter.next() {
        None => "",
        Some((byte_idx, next_ch)) => {
            if next_ch.is_alphanumeric() {
                return None;
            }
            &haystack[byte_idx..]
        }
    };
    Some(rest)
}

fn strip_leading_series<'a>(title: &'a str, series: &str) -> Option<&'a str> {
    strip_ci_prefix_at_boundary(title, series).or_else(|| {
        strip_leading_article(series).and_then(|s| strip_ci_prefix_at_boundary(title, s))
    })
}

fn title_contains_series(title: &str, series: &str) -> bool {
    let check_candidate = |needle: &str| -> bool {
        let needle = needle.trim();
        if needle.chars().count() < 2 {
            return false;
        }
        let mut prev_is_alnum = false;
        for (byte_idx, ch) in title.char_indices() {
            if !prev_is_alnum && strip_ci_prefix_at_boundary(&title[byte_idx..], needle).is_some() {
                return true;
            }
            prev_is_alnum = ch.is_alphanumeric();
        }
        false
    };
    check_candidate(series) || strip_leading_article(series).is_some_and(check_candidate)
}

fn starts_with_volume_marker(rest: &str) -> bool {
    let trimmed = rest.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, '-' | '–' | '—' | ':' | ',' | '.')
    });
    if trimmed.is_empty() {
        return false;
    }
    if let Some(after_hash) = trimmed.strip_prefix('#') {
        return after_hash
            .trim_start()
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit());
    }
    if let Some(first_ch) = trimmed.chars().next()
        && first_ch.is_ascii_digit()
    {
        // Bare number at start (e.g. "01", "1 - Subtitle", "2.5")
        let rest_after_num = trimmed.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
        return rest_after_num.is_empty()
            || rest_after_num
                .chars()
                .next()
                .is_some_and(|c| !c.is_alphanumeric());
    }
    let lower = trimmed.to_ascii_lowercase();
    for kw in [
        "volume", "vol.", "vol ", "tome ", "book ", "book.", "bk.", "bk ", "part ", "pt.", "pt ",
        "chapter ", "ch.", "ch ", "no.", "no ", "v.",
    ] {
        if let Some(after) = lower.strip_prefix(kw) {
            return after
                .trim_start()
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit());
        }
    }
    if let Some(after_v) = lower.strip_prefix('v') {
        return after_v.chars().next().is_some_and(|c| c.is_ascii_digit());
    }
    false
}

fn strip_explicit_title_delimiter(rest: &str) -> Option<&str> {
    let trimmed = rest.trim_start();
    let first = trimmed.chars().next()?;
    if matches!(first, ':' | '-' | '–' | '—' | ',') {
        let sub = trimmed[first.len_utf8()..]
            .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '–' | '—' | ':'))
            .trim();
        if !sub.is_empty() {
            return Some(sub);
        }
    }
    None
}

/// Resolve the effective KFX `title` and `title_pronunciation` (sort title) for a book given
/// its series metadata and the configured [`crate::settings::SeriesTitleFormat`].
///
/// - Preserves any custom manual `sort_title` override.
/// - Zero-pads integer and decimal series indices so Volume 2 always sorts before Volume 10.
/// - Avoids duplicating the series name when `title` already begins with or contains `series`.
pub fn resolve_series_kfx_metadata(
    title: &str,
    sort_title: &str,
    series: &str,
    series_index: &str,
    format: crate::settings::SeriesTitleFormat,
) -> (String, Option<String>) {
    use crate::settings::SeriesTitleFormat;

    let title_trimmed = title.trim();
    let sort_trimmed = sort_title.trim();
    let series_trimmed = series.trim();

    if series_trimmed.is_empty() || format == SeriesTitleFormat::Off {
        return (
            title_trimmed.to_owned(),
            (!sort_trimmed.is_empty()).then(|| sort_trimmed.to_owned()),
        );
    }

    let idx_norm = normalize_series_index(series_index);
    let idx_sort = format_series_sort_index(&idx_norm);
    let series_sort = compute_sort_title(series_trimmed);
    let base_title_sort = compute_sort_title(title_trimmed);

    let effective_sort = if !is_default_sort_title(title_trimmed, sort_trimmed) {
        Some(sort_trimmed.to_owned())
    } else if base_title_sort.is_empty() {
        Some(format!("{series_sort} {idx_sort}"))
    } else {
        Some(format!("{series_sort} {idx_sort} - {base_title_sort}"))
    };

    let effective_title = match format {
        SeriesTitleFormat::SortOnly | SeriesTitleFormat::Off => title_trimmed.to_owned(),
        SeriesTitleFormat::PrefixSeries => {
            let idx_pad2 = format_series_display_index(&idx_norm, true);
            if let Some(rest) = strip_leading_series(title_trimmed, series_trimmed) {
                let rest_trimmed = rest.trim();
                if rest_trimmed.is_empty() {
                    if !idx_pad2.is_empty() {
                        format!("{series_trimmed} {idx_pad2}")
                    } else {
                        title_trimmed.to_owned()
                    }
                } else if starts_with_volume_marker(rest_trimmed) {
                    title_trimmed.to_owned()
                } else if let Some(subtitle) = strip_explicit_title_delimiter(rest_trimmed) {
                    if !idx_pad2.is_empty() {
                        format!("{series_trimmed} {idx_pad2} - {subtitle}")
                    } else {
                        title_trimmed.to_owned()
                    }
                } else if !idx_norm.is_empty() {
                    format!("{title_trimmed} (#{idx_norm})")
                } else {
                    title_trimmed.to_owned()
                }
            } else if title_contains_series(title_trimmed, series_trimmed) {
                title_trimmed.to_owned()
            } else if title_trimmed.is_empty() {
                if !idx_pad2.is_empty() {
                    format!("{series_trimmed} {idx_pad2}")
                } else {
                    series_trimmed.to_owned()
                }
            } else if !idx_pad2.is_empty() {
                format!("{series_trimmed} {idx_pad2} - {title_trimmed}")
            } else {
                format!("{series_trimmed} - {title_trimmed}")
            }
        }
        SeriesTitleFormat::SuffixSeries => {
            if let Some(rest) = strip_leading_series(title_trimmed, series_trimmed) {
                let rest_trimmed = rest.trim();
                if rest_trimmed.is_empty() {
                    if !idx_norm.is_empty() {
                        format!("{title_trimmed} #{idx_norm}")
                    } else {
                        title_trimmed.to_owned()
                    }
                } else if starts_with_volume_marker(rest_trimmed) {
                    title_trimmed.to_owned()
                } else if !idx_norm.is_empty() {
                    format!("{title_trimmed} (#{idx_norm})")
                } else {
                    title_trimmed.to_owned()
                }
            } else if title_contains_series(title_trimmed, series_trimmed) {
                title_trimmed.to_owned()
            } else if title_trimmed.is_empty() {
                if !idx_norm.is_empty() {
                    format!("{series_trimmed} #{idx_norm}")
                } else {
                    series_trimmed.to_owned()
                }
            } else if !idx_norm.is_empty() {
                format!("{title_trimmed} ({series_trimmed} #{idx_norm})")
            } else {
                format!("{title_trimmed} ({series_trimmed})")
            }
        }
    };

    (effective_title, effective_sort)
}

fn is_noise_tag_series_base(base: &str) -> bool {
    let trimmed = base.trim();
    if trimmed.chars().filter(|c| c.is_alphabetic()).count() < 2 {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "c2c"
            | "digital"
            | "retail"
            | "fixed"
            | "scan"
            | "scans"
            | "web"
            | "ocr"
            | "hq"
            | "hd"
            | "ver"
            | "version"
            | "rev"
            | "edition"
            | "ed"
            | "epub"
            | "cbz"
            | "cbr"
            | "pdf"
            | "mobi"
            | "azw3"
            | "kfx"
            | "rip"
            | "release"
            | "complete"
            | "omnibus"
            | "deluxe"
            | "unabridged"
            | "abridged"
            | "reprint"
            | "printing"
            | "print"
            | "page"
            | "pages"
            | "dpi"
            | "px"
            | "us"
            | "uk"
            | "en"
            | "jp"
    )
}

fn extract_series_from_tag(tag: &str) -> Option<(String, String)> {
    let trimmed = tag.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(caps) = book_of_series_regex().captures(trimmed) {
        let num = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let series = caps
            .get(2)
            .map(|m| {
                m.as_str().trim_matches(|c: char| {
                    matches!(c, ',' | '-' | '–' | '—' | ':' | ';') || c.is_whitespace()
                })
            })
            .unwrap_or("");
        let idx = parse_word_or_numeric_index(num);
        if !series.is_empty() && !idx.is_empty() && !is_noise_tag_series_base(series) {
            return Some((series.to_owned(), idx));
        }
    }
    if let Some((base, idx)) = extract_series_and_index(trimmed, false)
        && !is_noise_tag_series_base(&base)
    {
        return Some((base, idx));
    }
    if let Some((base, idx)) = extract_series_and_index(trimmed, true)
        && !is_noise_tag_series_base(&base)
    {
        return Some((base, idx));
    }
    None
}

/// Extract `(series, series_index)` from a book title or subtitle (such as
/// `"The Way of Kings (The Stormlight Archive, Book 1)"`, `"Book One of the Stormlight Archive"`,
/// or `"Berserk, Vol. 3"`). Conservative by design so standalone numeric titles like
/// `"Fahrenheit 451"` or `"1984"` are never misclassified as a series.
pub fn extract_series_from_text(text: &str) -> Option<(String, String)> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    // 1. Check parenthetical / bracketed series clauses, e.g. "(The Stormlight Archive, Book 1)"
    let mut depth_paren = 0usize;
    let mut depth_bracket = 0usize;
    let mut buf = String::new();
    for ch in trimmed.chars() {
        let in_tag = depth_paren > 0 || depth_bracket > 0;
        match ch {
            '(' => {
                if !in_tag {
                    buf.clear();
                } else {
                    buf.push(' ');
                }
                depth_paren += 1;
            }
            ')' => {
                if depth_paren > 0 {
                    depth_paren -= 1;
                    if depth_paren == 0 && depth_bracket == 0 {
                        if let Some(found) = extract_series_from_tag(&buf) {
                            return Some(found);
                        }
                        buf.clear();
                    }
                }
            }
            '[' => {
                if !in_tag {
                    buf.clear();
                } else {
                    buf.push(' ');
                }
                depth_bracket += 1;
            }
            ']' => {
                if depth_bracket > 0 {
                    depth_bracket -= 1;
                    if depth_paren == 0 && depth_bracket == 0 {
                        if let Some(found) = extract_series_from_tag(&buf) {
                            return Some(found);
                        }
                        buf.clear();
                    }
                }
            }
            _ if in_tag => buf.push(ch),
            _ => {}
        }
    }
    // 2. Check explicit "Book One of the Stormlight Archive" clauses (whole string or after `:`)
    for candidate in [
        trimmed,
        trimmed
            .split_once(':')
            .map(|(_, rhs)| rhs.trim())
            .unwrap_or(""),
    ] {
        if candidate.is_empty() {
            continue;
        }
        if let Some(caps) = book_of_series_regex().captures(candidate) {
            let num = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let series = caps
                .get(2)
                .map(|m| {
                    m.as_str().trim_matches(|c: char| {
                        matches!(c, ',' | '-' | '–' | '—' | ':' | ';') || c.is_whitespace()
                    })
                })
                .unwrap_or("");
            let idx = parse_word_or_numeric_index(num);
            if !series.is_empty() && !idx.is_empty() && !is_noise_tag_series_base(series) {
                return Some((series.to_owned(), idx));
            }
        }
    }
    // 3. Explicit volume/book marker suffix (NEVER bare trailing numbers!)
    if let Some((base, idx)) = extract_series_and_index(trimmed, false)
        && !is_noise_tag_series_base(&base)
    {
        return Some((base, idx));
    }
    None
}

fn record_year_from_tag(
    tag: &str,
    exact_year: &mut Option<String>,
    fallback_year: &mut Option<String>,
) {
    let trimmed = tag.trim();
    if exact_year.is_none()
        && trimmed.len() == 4
        && trimmed.as_bytes().iter().all(u8::is_ascii_digit)
        && (trimmed.starts_with("19") || trimmed.starts_with("20"))
    {
        *exact_year = Some(trimmed.to_owned());
        return;
    }
    if fallback_year.is_none()
        && let Some(caps) = year_in_tag_regex().captures(trimmed)
        && let Some(m) = caps.get(1)
    {
        *fallback_year = Some(m.as_str().to_owned());
    }
}

fn strip_tags_and_extract_metadata(raw: &str) -> (String, String, Option<(String, String)>) {
    let normalized = raw.replace('_', " ");
    let mut out = String::with_capacity(normalized.len());
    let mut depth_paren = 0usize;
    let mut depth_bracket = 0usize;
    let mut tag_buf = String::new();
    let mut exact_year: Option<String> = None;
    let mut fallback_year: Option<String> = None;
    let mut tag_series: Option<(String, String)> = None;

    for ch in normalized.chars() {
        let was_in_tag = depth_paren > 0 || depth_bracket > 0;
        match ch {
            '(' => {
                if !was_in_tag {
                    out.push(' ');
                    tag_buf.clear();
                } else {
                    tag_buf.push(' ');
                }
                depth_paren += 1;
            }
            ')' => {
                if depth_paren > 0 {
                    depth_paren -= 1;
                    if depth_paren == 0 && depth_bracket == 0 {
                        record_year_from_tag(&tag_buf, &mut exact_year, &mut fallback_year);
                        if tag_series.is_none() {
                            tag_series = extract_series_from_tag(&tag_buf);
                        }
                        tag_buf.clear();
                        out.push(' ');
                    }
                }
            }
            '[' => {
                if !was_in_tag {
                    out.push(' ');
                    tag_buf.clear();
                } else {
                    tag_buf.push(' ');
                }
                depth_bracket += 1;
            }
            ']' => {
                if depth_bracket > 0 {
                    depth_bracket -= 1;
                    if depth_paren == 0 && depth_bracket == 0 {
                        record_year_from_tag(&tag_buf, &mut exact_year, &mut fallback_year);
                        if tag_series.is_none() {
                            tag_series = extract_series_from_tag(&tag_buf);
                        }
                        tag_buf.clear();
                        out.push(' ');
                    }
                }
            }
            _ => {
                if was_in_tag {
                    tag_buf.push(ch);
                } else {
                    out.push(ch);
                }
            }
        }
    }
    if !tag_buf.is_empty() {
        record_year_from_tag(&tag_buf, &mut exact_year, &mut fallback_year);
        if tag_series.is_none() {
            tag_series = extract_series_from_tag(&tag_buf);
        }
    }

    let mut cleaned = out.split_whitespace().collect::<Vec<_>>().join(" ");
    cleaned = cleaned
        .trim_matches(|c: char| matches!(c, '-' | '–' | '—' | ',' | ';') || c.is_whitespace())
        .to_owned();
    if cleaned.is_empty() {
        cleaned = normalized
            .chars()
            .map(|c| {
                if matches!(c, '[' | ']' | '(' | ')') {
                    ' '
                } else {
                    c
                }
            })
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
    }

    let year = exact_year.or(fallback_year).unwrap_or_default();
    (cleaned, year, tag_series)
}

fn extract_series_and_index(segment: &str, allow_bare_number: bool) -> Option<(String, String)> {
    let trimmed = segment.trim();
    if let Some(caps) = volume_suffix_regex().captures(trimmed) {
        let base = caps
            .get(1)
            .map(|m| m.as_str().trim_end_matches([',', ':', '-', '–', '—', ' ']))
            .unwrap_or("");
        let num = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        let norm = normalize_series_index(num);
        if !base.is_empty() && !norm.is_empty() {
            return Some((base.to_owned(), norm));
        }
    }
    if allow_bare_number && let Some(caps) = bare_number_suffix_regex().captures(trimmed) {
        let base = caps
            .get(1)
            .map(|m| m.as_str().trim_end_matches([',', ':', '-', '–', '—', ' ']))
            .unwrap_or("");
        let num = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        let norm = normalize_series_index(num);
        if !base.is_empty() && !norm.is_empty() {
            return Some((base.to_owned(), norm));
        }
    }
    None
}

/// Parse scene/scanlation tags, release years, author, series, and volume/book index
/// from a raw filename stem.
pub fn parse_filename_metadata(raw_stem: &str) -> ParsedFilenameMetadata {
    if raw_stem.trim().is_empty() {
        return ParsedFilenameMetadata::default();
    }

    let (cleaned, year, tag_series) = strip_tags_and_extract_metadata(raw_stem);
    if cleaned.is_empty() {
        let (series, series_index) = tag_series.unwrap_or_default();
        return ParsedFilenameMetadata {
            year,
            series,
            series_index,
            ..Default::default()
        };
    }

    let segments: Vec<&str> = dash_separator_regex()
        .split(&cleaned)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    let title;
    let mut author = String::new();
    let mut series = String::new();
    let mut series_index = String::new();

    match segments.as_slice() {
        [] => {
            title = cleaned;
        }
        [only] => {
            title = (*only).to_owned();
            if let Some((s, idx)) = extract_series_and_index(only, false) {
                series = s;
                series_index = idx;
            }
        }
        [first, second] => {
            if let Some(caps) = standalone_volume_regex().captures(second)
                && let Some(num) = caps.get(1)
            {
                series = (*first).to_owned();
                series_index = normalize_series_index(num.as_str());
                title = format!("{first} {second}");
            } else if let Some((s, idx)) = extract_series_and_index(first, true) {
                series = s;
                series_index = idx;
                title = (*second).to_owned();
            } else {
                author = (*first).to_owned();
                title = (*second).to_owned();
                if let Some((s, idx)) = extract_series_and_index(second, false) {
                    series = s;
                    series_index = idx;
                }
            }
        }
        [first, second, third, rest @ ..]
            if !rest.is_empty()
                && (standalone_volume_regex().is_match(third)
                    || bare_standalone_number_regex().is_match(third)) =>
        {
            author = (*first).to_owned();
            series = (*second).to_owned();
            let raw_num = standalone_volume_regex()
                .captures(third)
                .or_else(|| bare_standalone_number_regex().captures(third))
                .and_then(|c| c.get(1))
                .map(|m| m.as_str())
                .unwrap_or("");
            series_index = normalize_series_index(raw_num);
            title = rest.join(" - ");
        }
        [first, second, rest @ ..] => {
            let tail = rest.join(" - ");
            if let Some((s, idx)) = extract_series_and_index(second, true) {
                author = (*first).to_owned();
                series = s;
                series_index = idx;
                title = tail;
            } else if let Some(caps) = standalone_volume_regex()
                .captures(second)
                .or_else(|| bare_standalone_number_regex().captures(second))
                && let Some(num) = caps.get(1)
            {
                series = (*first).to_owned();
                series_index = normalize_series_index(num.as_str());
                title = tail;
            } else {
                author = (*first).to_owned();
                title = segments[1..].join(" - ");
                if let Some((s, idx)) = extract_series_and_index(&title, false) {
                    series = s;
                    series_index = idx;
                }
            }
        }
    }

    if series.is_empty()
        && let Some((tag_s, tag_idx)) = tag_series
    {
        series = tag_s;
        if series_index.is_empty() {
            series_index = tag_idx;
        }
    }

    let sort_title = compute_sort_title(&title);
    let author_sort = compute_author_sort(&author);

    ParsedFilenameMetadata {
        title,
        author,
        series,
        series_index,
        year,
        sort_title,
        author_sort,
    }
}

// ============================================================================
// Multi-Source Interactive Metadata Search (Open Library, Google Books, AniList, MangaDex)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MetadataSource {
    OpenLibrary,
    AppleBooks,
    GoogleBooks,
    AniList,
    MangaDex,
}

impl MetadataSource {
    pub const fn label(self) -> &'static str {
        match self {
            Self::OpenLibrary => "Open Library",
            Self::AppleBooks => "Apple Books",
            Self::GoogleBooks => "Google Books",
            Self::AniList => "AniList",
            Self::MangaDex => "MangaDex",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CoverCandidate {
    pub source: String,
    pub url: String,
    pub label: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MetadataSearchQuery {
    pub title: String,
    pub author: String,
    pub isbn: String,
    pub is_comic: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MetadataCandidate {
    pub source: String,
    pub title: String,
    pub author: String,
    pub series: String,
    pub series_index: String,
    pub description: String,
    pub publisher: String,
    pub pub_date: String,
    pub language: String,
    pub tags: Vec<String>,
    pub isbn: String,
    pub asin: String,
    pub sort_title: String,
    pub author_sort: String,
    pub edition_note: String,
    pub cover_url: Option<String>,
    pub score: u32,
}

struct SearchEndpoints<'a> {
    open_library_base: &'a str,
    apple_books_base: &'a str,
    google_books_url: &'a str,
    anilist_url: &'a str,
    mangadex_base: &'a str,
}

const PROD_SEARCH_ENDPOINTS: SearchEndpoints<'static> = SearchEndpoints {
    open_library_base: "https://openlibrary.org",
    apple_books_base: "https://itunes.apple.com",
    google_books_url: "https://www.googleapis.com/books/v1/volumes",
    anilist_url: "https://graphql.anilist.co",
    mangadex_base: "https://api.mangadex.org",
};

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

fn deserialize_null_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Option::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Deserialize)]
struct OlRichSearchResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    docs: Vec<OlRichSearchDoc>,
}

#[derive(Deserialize)]
struct OlRichSearchDoc {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    title: String,
    #[serde(default)]
    subtitle: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    author_name: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    publisher: Vec<String>,
    #[serde(default)]
    first_publish_year: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    language: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    subject: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    isbn: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    id_amazon: Vec<String>,
    #[serde(default)]
    cover_i: Option<u64>,
    #[serde(default)]
    edition_count: Option<u32>,
}

#[derive(Deserialize)]
struct AppleBooksResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    results: Vec<AppleBooksItem>,
}

#[derive(Deserialize)]
struct AppleBooksItem {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    kind: String,
    #[serde(
        rename = "trackName",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    track_name: String,
    #[serde(
        rename = "artistName",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    artist_name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(rename = "releaseDate", default)]
    release_date: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    genres: Vec<String>,
    #[serde(rename = "artworkUrl100", default)]
    artwork_url_100: Option<String>,
    #[serde(rename = "artworkUrl60", default)]
    artwork_url_60: Option<String>,
}

#[derive(Deserialize)]
struct GbSearchResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    items: Vec<GbVolume>,
}

#[derive(Deserialize)]
struct GbVolume {
    #[serde(
        rename = "volumeInfo",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    volume_info: GbVolumeInfo,
}

#[derive(Deserialize, Default)]
struct GbVolumeInfo {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    title: String,
    #[serde(default)]
    subtitle: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    authors: Vec<String>,
    #[serde(default)]
    publisher: Option<String>,
    #[serde(rename = "publishedDate", default)]
    published_date: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    categories: Vec<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(
        rename = "industryIdentifiers",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    industry_identifiers: Vec<GbIndustryIdentifier>,
    #[serde(rename = "imageLinks", default)]
    image_links: Option<GbImageLinks>,
    #[serde(rename = "pageCount", default)]
    page_count: Option<u32>,
    #[serde(rename = "seriesInfo", default)]
    series_info: Option<GbSeriesInfo>,
}

#[derive(Deserialize, Default)]
struct GbSeriesInfo {
    #[serde(rename = "bookDisplayNumber", default)]
    book_display_number: Option<String>,
}

#[derive(Deserialize)]
struct GbIndustryIdentifier {
    #[serde(
        rename = "type",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    kind: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    identifier: String,
}

#[derive(Deserialize, Default)]
struct GbImageLinks {
    #[serde(default)]
    thumbnail: Option<String>,
    #[serde(rename = "smallThumbnail", default)]
    small_thumbnail: Option<String>,
}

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

fn build_search_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(6)))
        .timeout_connect(Some(Duration::from_secs(4)))
        .user_agent(USER_AGENT)
        .build();
    config.into()
}

fn post_json<T: for<'de> Deserialize<'de>>(
    agent: &ureq::Agent,
    url: &str,
    payload: &serde_json::Value,
) -> Option<T> {
    let serialized = serde_json::to_string(payload).ok()?;
    let mut response = agent
        .post(url)
        .content_type("application/json")
        .header("Accept", "application/json")
        .send(serialized.as_str())
        .ok()?;
    let body = response.body_mut().read_to_string().ok()?;
    serde_json::from_str(&body).ok()
}

fn decode_basic_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';').filter(|&idx| idx <= 10) {
            let entity = &after[..semi];
            let decoded = match entity {
                "amp" => Some("&"),
                "lt" => Some("<"),
                "gt" => Some(">"),
                "quot" => Some("\""),
                "apos" | "#39" | "#x27" | "#X27" => Some("'"),
                "nbsp" | "#160" => Some(" "),
                "mdash" | "#8212" => Some("—"),
                "ndash" | "#8211" => Some("–"),
                "hellip" | "#8230" => Some("…"),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push_str(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn strip_html_and_collapse(raw: &str) -> String {
    let mut stripped = String::with_capacity(raw.len());
    let mut in_tag = false;
    let mut tag_buf = String::new();
    for ch in raw.chars() {
        match ch {
            '<' => {
                if in_tag {
                    stripped.push('<');
                    stripped.push_str(&tag_buf);
                    tag_buf.clear();
                }
                in_tag = true;
            }
            '>' if in_tag => {
                in_tag = false;
                let tag = tag_buf
                    .trim_start_matches('/')
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_end_matches('/')
                    .to_ascii_lowercase();
                if matches!(
                    tag.as_str(),
                    "br" | "p" | "div" | "li" | "tr" | "td" | "th" | "h1" | "h2" | "h3"
                ) && !stripped.is_empty()
                    && !stripped.ends_with(' ')
                {
                    stripped.push(' ');
                }
                tag_buf.clear();
            }
            c if in_tag => tag_buf.push(c),
            c => stripped.push(c),
        }
    }
    if in_tag {
        // Unclosed `<` (e.g., "x < 5") is literal prose, not an HTML tag.
        stripped.push('<');
        stripped.push_str(&tag_buf);
    }
    let decoded = decode_basic_html_entities(&stripped);
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalize_language_code(raw: &str) -> String {
    let clean = raw.trim().to_ascii_lowercase();
    match clean.as_str() {
        "eng" => "en".to_owned(),
        "jpn" => "ja".to_owned(),
        "fre" | "fra" => "fr".to_owned(),
        "ger" | "deu" => "de".to_owned(),
        "spa" => "es".to_owned(),
        "ita" => "it".to_owned(),
        "por" => "pt".to_owned(),
        "rus" => "ru".to_owned(),
        "chi" | "zho" => "zh".to_owned(),
        "kor" => "ko".to_owned(),
        "ara" => "ar".to_owned(),
        "heb" => "he".to_owned(),
        "dut" | "nld" => "nl".to_owned(),
        "pol" => "pl".to_owned(),
        "swe" => "sv".to_owned(),
        _ => clean,
    }
}

fn combine_title_and_subtitle(title: &str, subtitle: Option<&str>) -> String {
    let main = title.trim();
    if main.is_empty() {
        return String::new();
    }
    if let Some(sub) = subtitle.map(str::trim).filter(|s| !s.is_empty())
        && !main
            .to_ascii_lowercase()
            .contains(&sub.to_ascii_lowercase())
    {
        return format!("{main}: {sub}");
    }
    main.to_owned()
}

fn upgrade_google_books_cover_url(raw: &str) -> Option<String> {
    let mut parsed = Url::parse(raw.trim()).ok()?;
    if parsed.scheme() == "http" {
        let _ = parsed.set_scheme("https");
    }
    if parsed.scheme() != "https" {
        return None;
    }
    let mut pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("edge"))
        .map(|(k, v)| {
            if k.eq_ignore_ascii_case("zoom") {
                (k.into_owned(), "2".to_owned())
            } else {
                (k.into_owned(), v.into_owned())
            }
        })
        .collect();
    if !pairs.iter().any(|(k, _)| k.eq_ignore_ascii_case("zoom")) {
        pairs.push(("zoom".to_owned(), "2".to_owned()));
    }
    {
        let mut qp = parsed.query_pairs_mut();
        qp.clear();
        for (k, v) in &pairs {
            qp.append_pair(k, v);
        }
    }
    validate_public_https_url(parsed.as_str())
        .ok()
        .map(String::from)
}

fn pick_localized_map_value(map: &HashMap<String, String>, preferred_keys: &[&str]) -> String {
    for &key in preferred_keys {
        if let Some(val) = map.get(key).map(String::as_str).map(str::trim)
            && !val.is_empty()
        {
            return val.to_owned();
        }
    }
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    for key in keys {
        if let Some(val) = map.get(key).map(String::as_str).map(str::trim)
            && !val.is_empty()
        {
            return val.to_owned();
        }
    }
    String::new()
}

fn collect_unique_tags<I, S>(iter: I, max_count: usize) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in iter {
        let trimmed = item.as_ref().trim();
        if trimmed.is_empty() || trimmed.len() > 48 {
            continue;
        }
        if seen.insert(trimmed.to_ascii_lowercase()) {
            out.push(trimmed.to_owned());
            if out.len() >= max_count {
                break;
            }
        }
    }
    out
}

fn query_open_library_candidates(
    agent: &ureq::Agent,
    base_url: &str,
    title_variants: &[String],
    author: &str,
    isbn: Option<&str>,
) -> Vec<MetadataCandidate> {
    let base = base_url.trim_end_matches('/');
    const FIELDS: &str = "key,title,subtitle,author_name,publisher,first_publish_year,language,subject,isbn,id_amazon,cover_i,edition_count";
    let norm_author = normalize_author_for_search(author);
    let primary_title = title_variants.first().map(String::as_str).unwrap_or("");

    let mut docs = Vec::new();
    let mut http_ok = true;

    let run_query = |pairs: &[(&str, &str)]| -> Option<Vec<OlRichSearchDoc>> {
        let mut url = Url::parse(&format!("{base}/search.json")).ok()?;
        {
            let mut q = url.query_pairs_mut();
            for &(k, v) in pairs {
                q.append_pair(k, v);
            }
            q.append_pair("fields", FIELDS).append_pair("limit", "8");
        }
        fetch_json::<OlRichSearchResponse>(agent, url.as_str()).map(|r| r.docs)
    };

    if let Some(clean_isbn) = isbn {
        match run_query(&[("isbn", clean_isbn)]) {
            Some(found) => docs = found,
            None => http_ok = false,
        }
    }

    // 1. Structured title + author across progressively cleaner title variants
    if http_ok && docs.is_empty() && (!title_variants.is_empty() || !norm_author.is_empty()) {
        if title_variants.is_empty() {
            if let Some(found) = run_query(&[("author", &norm_author)]) {
                docs = found;
            } else {
                http_ok = false;
            }
        } else {
            for variant in title_variants.iter().take(3) {
                let res = if norm_author.is_empty() {
                    run_query(&[("title", variant.as_str())])
                } else {
                    run_query(&[("title", variant.as_str()), ("author", &norm_author)])
                };
                match res {
                    Some(found) if !found.is_empty() => {
                        docs = found;
                        break;
                    }
                    Some(_) => {}
                    None => {
                        http_ok = false;
                        break;
                    }
                }
            }
        }
    }

    // 2. Broad full-text `q=` fallback (handles typos, volume numbers, translated titles)
    if http_ok && docs.is_empty() && !primary_title.is_empty() {
        let (vol_title, _) = normalize_volume_lookup_query(primary_title);
        let broad = if norm_author.is_empty() {
            vol_title
        } else {
            format!("{vol_title} {norm_author}")
        };
        match run_query(&[("q", &broad)]) {
            Some(found) => docs = found,
            None => http_ok = false,
        }
    }

    // 3. Title-only retry when author metadata on the file was misspelled/mismatched
    if http_ok && docs.is_empty() && !primary_title.is_empty() && !norm_author.is_empty() {
        if let Some(found) = run_query(&[("title", primary_title)]) {
            docs = found;
        } else {
            http_ok = false;
        }
        if http_ok
            && docs.is_empty()
            && let Some(found) = run_query(&[("q", primary_title)])
        {
            docs = found;
        }
    }

    docs.into_iter()
        .filter_map(|doc| {
            let full_title = combine_title_and_subtitle(&doc.title, doc.subtitle.as_deref());
            if full_title.is_empty() {
                return None;
            }
            let authors: Vec<&str> = doc
                .author_name
                .iter()
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .take(3)
                .collect();
            let author_str = authors.join("; ");
            let publisher = doc
                .publisher
                .iter()
                .map(String::as_str)
                .map(str::trim)
                .find(|s| !s.is_empty())
                .unwrap_or("")
                .to_owned();
            let pub_date = doc
                .first_publish_year
                .filter(|&y| y > 0)
                .map(|y| y.to_string())
                .unwrap_or_default();
            let language = doc
                .language
                .first()
                .map(String::as_str)
                .map(normalize_language_code)
                .unwrap_or_default();
            let tags = collect_unique_tags(&doc.subject, 8);
            let best_isbn = pick_best_isbn(&doc.isbn).unwrap_or_default();
            let best_asin = doc
                .id_amazon
                .iter()
                .find_map(|a| normalize_asin(a))
                .unwrap_or_default();
            let cover_url = doc
                .cover_i
                .filter(|&id| id > 0)
                .map(|id| format!("https://covers.openlibrary.org/b/id/{id}-L.jpg"));
            let edition_note = doc
                .edition_count
                .filter(|&n| n > 1)
                .map(|n| format!("{n} editions"))
                .unwrap_or_default();

            let (series, series_index) = doc
                .subtitle
                .as_deref()
                .and_then(extract_series_from_text)
                .or_else(|| extract_series_from_text(&doc.title))
                .or_else(|| extract_series_from_text(&full_title))
                .unwrap_or_default();

            Some(MetadataCandidate {
                source: MetadataSource::OpenLibrary.label().to_owned(),
                title: full_title,
                author: author_str,
                series,
                series_index,
                description: String::new(),
                publisher,
                pub_date,
                language,
                tags,
                isbn: best_isbn,
                asin: best_asin,
                sort_title: String::new(),
                author_sort: String::new(),
                edition_note,
                cover_url,
                score: 0,
            })
        })
        .collect()
}

fn upgrade_apple_books_cover_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let upgraded = if let Some((prefix, _)) = trimmed.rsplit_once('/')
        && (trimmed.ends_with("100x100bb.jpg")
            || trimmed.ends_with("60x60bb.jpg")
            || trimmed.ends_with("100x100bb.png")
            || trimmed.ends_with("60x60bb.png"))
    {
        format!("{prefix}/1000x1000bb.jpg")
    } else {
        trimmed.to_owned()
    };
    validate_public_https_url(&upgraded).ok().map(String::from)
}

fn extract_isbn_from_apple_artwork_url(url: &str) -> String {
    for seg in url.split('/') {
        let stem = seg.split('.').next().unwrap_or(seg);
        if stem.len() == 13
            && (stem.starts_with("978") || stem.starts_with("979"))
            && let Some(isbn) = normalize_isbn(stem)
        {
            return isbn;
        }
    }
    String::new()
}

fn query_apple_books_candidates(
    agent: &ureq::Agent,
    base_url: &str,
    title_variants: &[String],
    author: &str,
    isbn: Option<&str>,
) -> Vec<MetadataCandidate> {
    let base = base_url.trim_end_matches('/');
    let norm_author = normalize_author_for_search(author);
    let primary_title = title_variants.first().map(String::as_str).unwrap_or("");

    let mut items = Vec::new();
    let mut http_ok = true;

    if let Some(clean_isbn) = isbn
        && let Ok(mut url) = Url::parse(&format!("{base}/lookup"))
    {
        url.query_pairs_mut().append_pair("isbn", clean_isbn);
        match fetch_json::<AppleBooksResponse>(agent, url.as_str()) {
            Some(resp) => items = resp.results,
            None => http_ok = false,
        }
    }

    let run_search = |term: &str| -> Option<Vec<AppleBooksItem>> {
        let mut url = Url::parse(&format!("{base}/search")).ok()?;
        url.query_pairs_mut()
            .append_pair("term", term)
            .append_pair("media", "ebook")
            .append_pair("entity", "ebook")
            .append_pair("limit", "8");
        fetch_json::<AppleBooksResponse>(agent, url.as_str()).map(|r| r.results)
    };

    if http_ok && items.is_empty() && (!primary_title.is_empty() || !norm_author.is_empty()) {
        let term = match (primary_title.is_empty(), norm_author.is_empty()) {
            (false, false) => format!("{primary_title} {norm_author}"),
            (false, true) => primary_title.to_owned(),
            (true, false) => norm_author.clone(),
            (true, true) => String::new(),
        };
        if !term.is_empty() {
            match run_search(&term) {
                Some(found) => items = found,
                None => http_ok = false,
            }
        }
        // Title-only fallback if author string was misspelled or mismatched
        if http_ok && items.is_empty() && !primary_title.is_empty() && !norm_author.is_empty() {
            match run_search(primary_title) {
                Some(found) => items = found,
                None => http_ok = false,
            }
        }
        // Fallback to shorter subtitle-stripped variant if available
        if http_ok
            && items.is_empty()
            && let Some(alt) = title_variants.get(1)
            && let Some(found) = run_search(alt)
        {
            items = found;
        }
    }

    items
        .into_iter()
        .filter(|it| it.kind.is_empty() || it.kind.eq_ignore_ascii_case("ebook"))
        .filter_map(|it| {
            let title = it.track_name.trim().to_owned();
            if title.is_empty() {
                return None;
            }
            let author_str = it.artist_name.trim().to_owned();
            let description = it
                .description
                .as_deref()
                .map(strip_html_and_collapse)
                .unwrap_or_default();
            let pub_date = it
                .release_date
                .as_deref()
                .and_then(|raw| raw.split('T').next())
                .map(str::trim)
                .unwrap_or("")
                .to_owned();
            let tags = collect_unique_tags(
                it.genres
                    .iter()
                    .map(String::as_str)
                    .filter(|g| !g.eq_ignore_ascii_case("Books")),
                8,
            );
            let raw_art = it
                .artwork_url_100
                .as_deref()
                .or(it.artwork_url_60.as_deref())
                .unwrap_or("");
            let cover_url = upgrade_apple_books_cover_url(raw_art);
            let extracted_isbn = extract_isbn_from_apple_artwork_url(raw_art);
            let best_isbn = if !extracted_isbn.is_empty() {
                extracted_isbn
            } else {
                isbn.unwrap_or("").to_owned()
            };
            let (series, series_index) = extract_series_from_text(&title).unwrap_or_default();

            Some(MetadataCandidate {
                source: MetadataSource::AppleBooks.label().to_owned(),
                title,
                author: author_str,
                series,
                series_index,
                description,
                publisher: String::new(),
                pub_date,
                language: String::new(),
                tags,
                isbn: best_isbn,
                asin: String::new(),
                sort_title: String::new(),
                author_sort: String::new(),
                edition_note: "eBook".to_owned(),
                cover_url,
                score: 0,
            })
        })
        .collect()
}

fn query_google_books_candidates(
    agent: &ureq::Agent,
    endpoint: &str,
    title: &str,
    author: &str,
    isbn: Option<&str>,
) -> Vec<MetadataCandidate> {
    let norm_author = normalize_author_for_search(author);
    let mut items = Vec::new();
    let mut http_ok = true;
    if let Some(clean_isbn) = isbn
        && let Ok(mut url) = Url::parse(endpoint)
    {
        url.query_pairs_mut()
            .append_pair("q", &format!("isbn:{clean_isbn}"))
            .append_pair("maxResults", "6");
        match fetch_json::<GbSearchResponse>(agent, url.as_str()) {
            Some(resp) => items = resp.items,
            None => http_ok = false,
        }
    }

    if http_ok && items.is_empty() {
        let q = match (title.is_empty(), norm_author.is_empty()) {
            (false, false) => format!("{title} {norm_author}"),
            (false, true) => title.to_owned(),
            (true, false) => format!("inauthor:{norm_author}"),
            (true, true) => String::new(),
        };
        if !q.is_empty()
            && let Ok(mut url) = Url::parse(endpoint)
        {
            url.query_pairs_mut()
                .append_pair("q", &q)
                .append_pair("maxResults", "6");
            if let Some(resp) = fetch_json::<GbSearchResponse>(agent, url.as_str()) {
                items = resp.items;
            }
        }
    }

    items
        .into_iter()
        .filter_map(|vol| {
            let info = vol.volume_info;
            let full_title = combine_title_and_subtitle(&info.title, info.subtitle.as_deref());
            if full_title.is_empty() {
                return None;
            }
            let author_str = info
                .authors
                .iter()
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .take(4)
                .collect::<Vec<_>>()
                .join("; ");
            let description = info
                .description
                .as_deref()
                .map(strip_html_and_collapse)
                .unwrap_or_default();
            let publisher = info
                .publisher
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .to_owned();
            let pub_date = info
                .published_date
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .to_owned();
            let language = info
                .language
                .as_deref()
                .map(normalize_language_code)
                .unwrap_or_default();
            let tags = collect_unique_tags(
                info.categories
                    .iter()
                    .flat_map(|c| c.split('/'))
                    .map(str::trim),
                8,
            );

            let mut isbn13: Option<String> = None;
            let mut isbn10: Option<String> = None;
            for ident in &info.industry_identifiers {
                if let Some(norm) = normalize_isbn(&ident.identifier) {
                    if ident.kind.eq_ignore_ascii_case("ISBN_13") || norm.len() == 13 {
                        isbn13.get_or_insert(norm);
                    } else {
                        isbn10.get_or_insert(norm);
                    }
                }
            }
            let best_isbn = isbn13.or(isbn10).unwrap_or_default();

            let cover_url = info
                .image_links
                .and_then(|links| links.thumbnail.or(links.small_thumbnail))
                .and_then(|u| upgrade_google_books_cover_url(&u));
            let edition_note = info
                .page_count
                .filter(|&p| p > 0)
                .map(|p| format!("{p} pp."))
                .unwrap_or_default();

            let (series, mut series_index) = info
                .subtitle
                .as_deref()
                .and_then(extract_series_from_text)
                .or_else(|| extract_series_from_text(&info.title))
                .or_else(|| extract_series_from_text(&full_title))
                .unwrap_or_default();
            if series_index.is_empty()
                && let Some(num) = info
                    .series_info
                    .as_ref()
                    .and_then(|s| s.book_display_number.as_deref())
            {
                series_index = normalize_series_index(num);
            }

            Some(MetadataCandidate {
                source: MetadataSource::GoogleBooks.label().to_owned(),
                title: full_title,
                author: author_str,
                series,
                series_index,
                description,
                publisher,
                pub_date,
                language,
                tags,
                isbn: best_isbn,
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

fn query_anilist_candidates(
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

fn query_mangadex_candidates(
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

fn canonical_dedupe_key(s: &str) -> String {
    normalize_tokens(s).join(" ")
}

struct CandidateRelevance {
    score: u32,
    title_sim: f32,
    author_sim: f32,
    isbn_matched: bool,
    is_comic_source: bool,
}

fn score_candidate(
    cand: &MetadataCandidate,
    query: &MetadataSearchQuery,
    title_variants: &[String],
    alt_title: &str,
    primary_author: &str,
    clean_isbn: Option<&str>,
) -> CandidateRelevance {
    let mut score: u32 = 0;

    let isbn_matched = clean_isbn
        .is_some_and(|q_isbn| !cand.isbn.is_empty() && cand.isbn.eq_ignore_ascii_case(q_isbn));
    if isbn_matched {
        score += 48;
    }

    let mut title_sim = 0.0f32;
    let mut exact_title = false;
    for q_t in title_variants
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(alt_title))
    {
        if q_t.is_empty() {
            continue;
        }
        title_sim = title_sim.max(token_overlap_score(q_t, &cand.title));
        if let Some((head, _)) = cand.title.split_once(':') {
            let head = head.trim();
            if head.len() >= 3 {
                title_sim = title_sim.max(token_overlap_score(q_t, head));
                if head.eq_ignore_ascii_case(q_t) {
                    exact_title = true;
                }
            }
        }
        if !cand.series.is_empty() {
            title_sim = title_sim.max(token_overlap_score(q_t, &cand.series));
        }
        if cand.title.eq_ignore_ascii_case(q_t) {
            exact_title = true;
        }
    }
    let title_weight = if primary_author.is_empty() && !isbn_matched {
        60.0
    } else {
        44.0
    };
    score += (title_sim * title_weight).round() as u32;

    if exact_title {
        score += 8;
    }

    let mut author_sim = 0.0f32;
    if !primary_author.is_empty() && !cand.author.is_empty() {
        author_sim = cand
            .author
            .split(';')
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(|a| {
                let norm_a = normalize_author_for_search(a);
                token_overlap_score(primary_author, a)
                    .max(token_overlap_score(primary_author, &norm_a))
            })
            .fold(0.0f32, f32::max);
        score += (author_sim * 22.0).round() as u32;
    }

    let is_comic_source = cand.source == MetadataSource::AniList.label()
        || cand.source == MetadataSource::MangaDex.label();
    if query.is_comic {
        score += if is_comic_source { 15 } else { 3 };
    } else if !is_comic_source {
        score += 15;
    }

    if cand.cover_url.is_some() {
        score += 4;
    }
    if !cand.description.is_empty() {
        score += 3;
    }
    if !cand.isbn.is_empty() || !cand.asin.is_empty() {
        score += 3;
    }
    if !cand.publisher.is_empty() || !cand.pub_date.is_empty() {
        score += 2;
    }

    CandidateRelevance {
        score: score.min(100),
        title_sim,
        author_sim,
        isbn_matched,
        is_comic_source,
    }
}

fn backfill_candidate_fields(dst: &mut MetadataCandidate, src: MetadataCandidate) {
    if dst.author.is_empty() && !src.author.is_empty() {
        dst.author = src.author;
        dst.author_sort = compute_author_sort(&dst.author);
    }
    if dst.series.is_empty() && !src.series.is_empty() {
        dst.series = src.series;
    }
    if dst.series_index.is_empty() && !src.series_index.is_empty() {
        dst.series_index = src.series_index;
    }
    if dst.description.is_empty() && !src.description.is_empty() {
        dst.description = src.description;
    }
    if dst.publisher.is_empty() && !src.publisher.is_empty() {
        dst.publisher = src.publisher;
    }
    if dst.pub_date.is_empty() && !src.pub_date.is_empty() {
        dst.pub_date = src.pub_date;
    }
    if dst.language.is_empty() && !src.language.is_empty() {
        dst.language = src.language;
    }
    if dst.tags.is_empty() && !src.tags.is_empty() {
        dst.tags = src.tags;
    }
    if dst.isbn.is_empty() && !src.isbn.is_empty() {
        dst.isbn = src.isbn;
    }
    if dst.asin.is_empty() && !src.asin.is_empty() {
        dst.asin = src.asin;
    }
    if dst.cover_url.is_none() && src.cover_url.is_some() {
        dst.cover_url = src.cover_url;
    }
    if dst.edition_note.is_empty() && !src.edition_note.is_empty() {
        dst.edition_note = src.edition_note;
    }
}

fn finalize_and_rank_candidates(
    raw: Vec<MetadataCandidate>,
    query: &MetadataSearchQuery,
    title_variants: &[String],
    alt_title: &str,
    primary_author: &str,
    clean_isbn: Option<&str>,
) -> Vec<MetadataCandidate> {
    let has_title_query = !title_variants.is_empty() || !alt_title.is_empty();
    let mut scored: Vec<MetadataCandidate> = Vec::with_capacity(raw.len());
    for mut cand in raw {
        cand.title = cand.title.trim().to_owned();
        cand.author = cand.author.trim().to_owned();
        if cand.title.is_empty() {
            continue;
        }
        cand.sort_title = compute_sort_title(&cand.title);
        cand.author_sort = compute_author_sort(&cand.author);
        let rel = score_candidate(
            &cand,
            query,
            title_variants,
            alt_title,
            primary_author,
            clean_isbn,
        );
        // Drop clearly unrelated noise when a title was searched and ISBN didn't match.
        if has_title_query && !rel.isbn_matched && rel.title_sim < 0.20 {
            continue;
        }
        // Prevent AniList/MangaDex from hijacking regular non-comic novel searches unless
        // the match genuinely agrees on title (and author when provided).
        if !query.is_comic && rel.is_comic_source {
            let author_ok = primary_author.is_empty() || rel.author_sim >= 0.45;
            if rel.title_sim < 0.70 || !author_ok {
                continue;
            }
        }
        cand.score = rel.score;
        scored.push(cand);
    }

    scored.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.source.cmp(&b.source))
    });

    let mut deduped: Vec<MetadataCandidate> = Vec::with_capacity(scored.len().min(12));
    let mut by_source_title: HashMap<(String, String, String), usize> = HashMap::new();
    let mut by_source_isbn: HashMap<(String, String), usize> = HashMap::new();

    for cand in scored {
        let src_key = cand.source.to_ascii_lowercase();
        let title_key = canonical_dedupe_key(&cand.title);
        let author_key = canonical_dedupe_key(cand.author.split(';').next().unwrap_or(""));
        let st_key = (src_key.clone(), title_key, author_key);

        if let Some(&idx) = by_source_title.get(&st_key) {
            backfill_candidate_fields(&mut deduped[idx], cand);
            continue;
        }
        if !cand.isbn.is_empty() {
            let isbn_key = (src_key, cand.isbn.to_ascii_uppercase());
            if let Some(&idx) = by_source_isbn.get(&isbn_key) {
                backfill_candidate_fields(&mut deduped[idx], cand);
                continue;
            }
            let new_idx = deduped.len();
            by_source_isbn.insert(isbn_key, new_idx);
            by_source_title.insert(st_key, new_idx);
            deduped.push(cand);
        } else {
            let new_idx = deduped.len();
            by_source_title.insert(st_key, new_idx);
            deduped.push(cand);
        }
    }

    deduped.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.source.cmp(&b.source))
    });
    deduped.truncate(12);
    deduped
}

fn search_metadata_candidates_with_endpoints(
    query: &MetadataSearchQuery,
    endpoints: &SearchEndpoints<'_>,
) -> Vec<MetadataCandidate> {
    let title_variants = build_search_title_variants(&query.title);
    let primary_title = title_variants.first().cloned().unwrap_or_default();
    let parsed_title = parse_filename_metadata(&query.title);
    let manga_title = if query.is_comic && !parsed_title.series.is_empty() {
        parsed_title.series
    } else if !primary_title.is_empty() {
        primary_title.clone()
    } else if !parsed_title.title.is_empty() {
        parsed_title.title
    } else {
        clean_search_title(&query.title)
    };
    let primary_author = normalize_author_for_search(&query.author);
    let clean_isbn = normalize_isbn(&query.isbn);

    if title_variants.is_empty() && primary_author.is_empty() && clean_isbn.is_none() {
        return Vec::new();
    }

    let query_comic_sources =
        !manga_title.is_empty() && (query.is_comic || !primary_title.is_empty());

    let agent = build_search_agent();
    let (ol, ab, gb, al, md) = std::thread::scope(|scope| {
        let ol_handle = scope.spawn(|| {
            query_open_library_candidates(
                &agent,
                endpoints.open_library_base,
                &title_variants,
                &primary_author,
                clean_isbn.as_deref(),
            )
        });
        let ab_handle = scope.spawn(|| {
            query_apple_books_candidates(
                &agent,
                endpoints.apple_books_base,
                &title_variants,
                &primary_author,
                clean_isbn.as_deref(),
            )
        });
        let gb_handle = scope.spawn(|| {
            query_google_books_candidates(
                &agent,
                endpoints.google_books_url,
                &primary_title,
                &primary_author,
                clean_isbn.as_deref(),
            )
        });
        let al_handle = scope.spawn(|| {
            if !query_comic_sources {
                Vec::new()
            } else {
                query_anilist_candidates(&agent, endpoints.anilist_url, &manga_title)
            }
        });
        let md_handle = scope.spawn(|| {
            if !query_comic_sources {
                Vec::new()
            } else {
                query_mangadex_candidates(&agent, endpoints.mangadex_base, &manga_title)
            }
        });

        (
            ol_handle.join().unwrap_or_default(),
            ab_handle.join().unwrap_or_default(),
            gb_handle.join().unwrap_or_default(),
            al_handle.join().unwrap_or_default(),
            md_handle.join().unwrap_or_default(),
        )
    });

    let mut all = Vec::with_capacity(ol.len() + ab.len() + gb.len() + al.len() + md.len());
    all.extend(ol);
    all.extend(ab);
    all.extend(gb);
    all.extend(al);
    all.extend(md);

    finalize_and_rank_candidates(
        all,
        query,
        &title_variants,
        &manga_title,
        &primary_author,
        clean_isbn.as_deref(),
    )
}

/// Query Open Library, Apple Books, Google Books, AniList, and MangaDex in parallel, deduplicate,
/// score relevance (`0..=100`), and return up to 12 ranked metadata candidates.
/// Always non-panicking; provider timeouts or network failures simply omit that provider.
pub fn search_metadata_candidates(query: &MetadataSearchQuery) -> Vec<MetadataCandidate> {
    search_metadata_candidates_with_endpoints(query, &PROD_SEARCH_ENDPOINTS)
}

// ============================================================================
// Cover Gallery Fetcher & Safe Downloader
// ============================================================================

const MAX_COVER_DOWNLOAD_BYTES: u64 = 16 * 1024 * 1024;
const MAX_COVER_REDIRECTS: usize = 5;

fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            let is_this_network = octets[0] == 0;
            let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
            let is_benchmark = octets[0] == 198 && (octets[1] == 18 || octets[1] == 19);
            let is_reserved = octets[0] >= 240;
            is_this_network
                || v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || is_cgnat
                || is_benchmark
                || is_reserved
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_forbidden_ip(IpAddr::V4(v4));
            }
            let segs = v6.segments();
            // Deprecated IPv4-compatible IPv6 (::a.b.c.d)
            if segs[0..6] == [0, 0, 0, 0, 0, 0] && !(segs[6] == 0 && segs[7] <= 1) {
                let v4 = std::net::Ipv4Addr::new(
                    (segs[6] >> 8) as u8,
                    (segs[6] & 0xff) as u8,
                    (segs[7] >> 8) as u8,
                    (segs[7] & 0xff) as u8,
                );
                return is_forbidden_ip(IpAddr::V4(v4));
            }
            // NAT64 well-known prefix 64:ff9b::/96 (RFC 6052) and local-use 64:ff9b:1::/48
            if segs[0] == 0x0064 && segs[1] == 0xff9b {
                if segs[2..6] == [0, 0, 0, 0] {
                    let v4 = std::net::Ipv4Addr::new(
                        (segs[6] >> 8) as u8,
                        (segs[6] & 0xff) as u8,
                        (segs[7] >> 8) as u8,
                        (segs[7] & 0xff) as u8,
                    );
                    if is_forbidden_ip(IpAddr::V4(v4)) {
                        return true;
                    }
                } else if segs[2] == 0x0001 {
                    return true;
                }
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (segs[0] & 0xfe00) == 0xfc00
                || (segs[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Custom DNS resolver for cover image fetches that blocks any resolved private, loopback,
/// link-local, or reserved IP address (defeating wildcard DNS and DNS rebinding SSRF).
#[derive(Debug, Default)]
struct PublicIpResolver;

impl ureq::unversioned::resolver::Resolver for PublicIpResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> std::result::Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let addrs = ureq::unversioned::resolver::DefaultResolver::default()
            .resolve(uri, config, timeout)?;
        if addrs.is_empty() {
            return Err(ureq::Error::HostNotFound);
        }
        for addr in addrs.iter() {
            if is_forbidden_ip(addr.ip()) {
                return Err(ureq::Error::Io(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "Resolved IP address is private or loopback",
                )));
            }
        }
        Ok(addrs)
    }
}

fn validate_public_https_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw.trim()).context("Invalid cover image URL.")?;
    if url.scheme() != "https" {
        bail!("Cover image URLs must use https://.");
    }
    let Some(host) = url.host() else {
        bail!("Cover image URL is missing a host name.");
    };
    match host {
        Host::Ipv4(v4) => {
            if is_forbidden_ip(IpAddr::V4(v4)) {
                bail!("Private or loopback cover image URLs are not allowed.");
            }
        }
        Host::Ipv6(v6) => {
            if is_forbidden_ip(IpAddr::V6(v6)) {
                bail!("Private or loopback cover image URLs are not allowed.");
            }
        }
        Host::Domain(domain) => {
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            if lower.is_empty()
                || lower == "localhost"
                || lower.ends_with(".localhost")
                || lower.ends_with(".local")
                || lower.ends_with(".internal")
                || lower.ends_with(".home.arpa")
            {
                bail!("Private or local cover image hostnames are not allowed.");
            }
            if let Ok(ip) = lower.parse::<IpAddr>()
                && is_forbidden_ip(ip)
            {
                bail!("Private or loopback cover image URLs are not allowed.");
            }
        }
    }
    Ok(url)
}

fn validate_downloaded_cover_bytes(bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() {
        bail!("Downloaded cover image was empty.");
    }
    if bytes.len() as u64 > MAX_COVER_DOWNLOAD_BYTES {
        bail!("Cover image exceeds the 16 MiB size limit.");
    }
    let fmt = image::guess_format(bytes).context("Downloaded data is not a valid image.")?;
    if !matches!(
        fmt,
        image::ImageFormat::Jpeg
            | image::ImageFormat::Png
            | image::ImageFormat::WebP
            | image::ImageFormat::Gif
    ) {
        bail!("Unsupported cover image format: {fmt:?}.");
    }
    Ok(())
}

fn collect_cover_candidates(candidates: &[MetadataCandidate], isbn: &str) -> Vec<CoverCandidate> {
    let mut out: Vec<CoverCandidate> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut push_if_valid = |source: String, url: String, label: String| {
        if out.len() >= 12 {
            return;
        }
        if validate_public_https_url(&url).is_ok() && seen.insert(url.clone()) {
            out.push(CoverCandidate { source, url, label });
        }
    };

    if let Some(clean_isbn) = normalize_isbn(isbn) {
        let url = format!("https://covers.openlibrary.org/b/isbn/{clean_isbn}-L.jpg?default=false");
        push_if_valid(
            MetadataSource::OpenLibrary.label().to_owned(),
            url,
            format!("Open Library (ISBN {clean_isbn})"),
        );
    }

    for cand in candidates {
        if let Some(cover_url) = &cand.cover_url {
            let label = if cand.pub_date.is_empty() {
                cand.title.clone()
            } else {
                format!("{} ({})", cand.title, cand.pub_date)
            };
            push_if_valid(cand.source.clone(), cover_url.clone(), label);
        }
    }

    for cand in candidates {
        if let Some(cand_isbn) = normalize_isbn(&cand.isbn) {
            let url =
                format!("https://covers.openlibrary.org/b/isbn/{cand_isbn}-L.jpg?default=false");
            push_if_valid(
                MetadataSource::OpenLibrary.label().to_owned(),
                url,
                format!("{} (ISBN {cand_isbn})", cand.title),
            );
        }
    }

    out
}

/// Gather up to 12 unique public HTTPS cover candidates across Open Library, Google Books,
/// AniList, and MangaDex (plus an Open Library ISBN cover URL when `isbn` is valid).
pub fn fetch_cover_candidates(
    title: &str,
    author: &str,
    isbn: &str,
    is_comic: bool,
) -> Vec<CoverCandidate> {
    let query = MetadataSearchQuery {
        title: title.to_owned(),
        author: author.to_owned(),
        isbn: isbn.to_owned(),
        is_comic,
    };
    let candidates = search_metadata_candidates(&query);
    collect_cover_candidates(&candidates, isbn)
}

/// Safely download a cover image from a public `https://` URL, capping the response at
/// 16 MiB and verifying the bytes sniff as JPEG, PNG, WebP, or GIF.
pub fn download_cover_image(url: &str) -> Result<Vec<u8>> {
    use std::io::Read as _;

    let mut current = validate_public_https_url(url)?;
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(12)))
        .timeout_connect(Some(Duration::from_secs(5)))
        .https_only(true)
        .max_redirects(0)
        .user_agent(USER_AGENT)
        .build();
    let agent = ureq::Agent::with_parts(
        config,
        ureq::unversioned::transport::DefaultConnector::default(),
        PublicIpResolver,
    );

    for hop in 0..=MAX_COVER_REDIRECTS {
        let mut response = agent
            .get(current.as_str())
            .call()
            .with_context(|| format!("Couldn't download cover from {current}"))?;

        if response.status().is_redirection() {
            if hop == MAX_COVER_REDIRECTS {
                bail!("Too many redirects while downloading cover image.");
            }
            let loc = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| anyhow::anyhow!("Redirect response missing Location header."))?;
            let next = current
                .join(loc)
                .context("Invalid redirect URL while downloading cover image.")?;
            current = validate_public_https_url(next.as_str())?;
            continue;
        }

        let mut bytes = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(MAX_COVER_DOWNLOAD_BYTES + 1)
            .read_to_end(&mut bytes)
            .context("Failed reading cover image response.")?;
        validate_downloaded_cover_bytes(&bytes)?;
        return Ok(bytes);
    }

    bail!("Too many redirects while downloading cover image.")
}

// ============================================================================
// Sidecar Metadata Writer (ComicInfo.xml & metadata.opf)
// ============================================================================

#[derive(Clone, Debug, Default)]
pub struct SidecarMetadata {
    pub title: String,
    pub author: String,
    pub series: String,
    pub series_index: String,
    pub isbn: String,
    pub asin: String,
    pub description: String,
    pub publisher: String,
    pub pub_date: String,
    pub language: String,
    pub tags: Vec<String>,
    pub sort_title: String,
    pub author_sort: String,
    pub direction: String,
}

fn parse_pub_date_parts(raw: &str) -> (Option<u32>, Option<u32>, Option<u32>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (None, None, None);
    }
    let date_only = trimmed.split(['T', ' ']).next().unwrap_or(trimmed);
    let mut parts = date_only.split(['-', '/']);
    let year = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&y| (1000..=9999).contains(&y));
    let Some(y) = year else {
        let fallback_year = year_in_tag_regex()
            .captures(trimmed)
            .and_then(|c| c.get(1))
            .and_then(|m| m.as_str().parse::<u32>().ok());
        return (fallback_year, None, None);
    };
    let month = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&m| (1..=12).contains(&m));
    let day = if month.is_some() {
        parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|&d| (1..=31).contains(&d))
    } else {
        None
    };
    (Some(y), month, day)
}

fn build_comic_info_xml(meta: &SidecarMetadata) -> String {
    let mut xml = String::with_capacity(1024);
    xml.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    xml.push_str(
        "<ComicInfo xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\n",
    );

    let title = meta.title.trim();
    if !title.is_empty() {
        let esc = xml_escape(title);
        let _ = writeln!(xml, "  <Title>{esc}</Title>");
    }

    let series = meta.series.trim();
    if !series.is_empty() {
        let esc = xml_escape(series);
        let _ = writeln!(xml, "  <Series>{esc}</Series>");
    }

    let series_index = meta.series_index.trim();
    if !series_index.is_empty() {
        let esc = xml_escape(series_index);
        let _ = writeln!(xml, "  <Number>{esc}</Number>");
    }

    let author = meta.author.trim();
    if !author.is_empty() {
        let esc = xml_escape(author);
        let _ = writeln!(xml, "  <Writer>{esc}</Writer>");
    }

    let description = meta.description.trim();
    if !description.is_empty() {
        let esc = xml_escape(description);
        let _ = writeln!(xml, "  <Summary>{esc}</Summary>");
    }

    let publisher = meta.publisher.trim();
    if !publisher.is_empty() {
        let esc = xml_escape(publisher);
        let _ = writeln!(xml, "  <Publisher>{esc}</Publisher>");
    }

    let (year, month, day) = parse_pub_date_parts(&meta.pub_date);
    if let Some(y) = year {
        let _ = writeln!(xml, "  <Year>{y}</Year>");
    }
    if let Some(m) = month {
        let _ = writeln!(xml, "  <Month>{m}</Month>");
    }
    if let Some(d) = day {
        let _ = writeln!(xml, "  <Day>{d}</Day>");
    }

    let language = meta.language.trim();
    if !language.is_empty() {
        let esc = xml_escape(language);
        let _ = writeln!(xml, "  <LanguageISO>{esc}</LanguageISO>");
    }

    let mut clean_tags: Vec<&str> = Vec::new();
    let mut seen_tags = HashSet::new();
    for tag in &meta.tags {
        let t = tag.trim();
        if !t.is_empty() && seen_tags.insert(t.to_ascii_lowercase()) {
            clean_tags.push(t);
        }
    }
    if !clean_tags.is_empty() {
        let genres = xml_escape(
            &clean_tags
                .iter()
                .copied()
                .take(3)
                .collect::<Vec<_>>()
                .join(", "),
        );
        let all_tags = xml_escape(&clean_tags.join(", "));
        let _ = writeln!(xml, "  <Genre>{genres}</Genre>");
        let _ = writeln!(xml, "  <Tags>{all_tags}</Tags>");
    }

    let dir = meta.direction.trim();
    if dir.eq_ignore_ascii_case("rtl") {
        xml.push_str("  <Manga>YesAndRightToLeft</Manga>\n");
    } else if dir.eq_ignore_ascii_case("ltr") {
        xml.push_str("  <Manga>No</Manga>\n");
    }

    let isbn = normalize_isbn(&meta.isbn).unwrap_or_else(|| meta.isbn.trim().to_owned());
    let asin = normalize_asin(&meta.asin).unwrap_or_else(|| meta.asin.trim().to_owned());
    if !isbn.is_empty() {
        let esc = xml_escape(&isbn);
        let _ = writeln!(xml, "  <GTIN>{esc}</GTIN>");
    }

    let mut notes = Vec::new();
    if !isbn.is_empty() {
        notes.push(format!("ISBN: {isbn}"));
    }
    if !asin.is_empty() {
        notes.push(format!("ASIN: {asin}"));
    }
    if !notes.is_empty() {
        let esc = xml_escape(&notes.join("; "));
        let _ = writeln!(xml, "  <Notes>{esc}</Notes>");
    }

    xml.push_str("</ComicInfo>\n");
    xml
}

/// Build an OPF 2.0 metadata sidecar, preserving existing Calibre metadata elements
/// (`uuid_id`, `calibre_id`, `calibre:timestamp`, `calibre:rating`, custom columns, `<guide>`)
/// when updating an existing `metadata.opf` file in place.
fn build_metadata_opf_merging(meta: &SidecarMetadata, existing_xml: Option<&str>) -> String {
    let mut existing_uuid: Option<String> = None;
    let mut preserved_identifiers: Vec<String> = Vec::new();
    let mut preserved_metas: Vec<String> = Vec::new();
    let mut preserved_guide: Option<String> = None;

    if let Some(raw) = existing_xml
        && let Ok(doc) = roxmltree::Document::parse(raw)
    {
        if let Some(meta_node) = doc
            .descendants()
            .find(|n| n.is_element() && n.tag_name().name() == "metadata")
        {
            for child in meta_node.children().filter(|c| c.is_element()) {
                match child.tag_name().name() {
                    "identifier" => {
                        let id_attr = child.attribute("id").unwrap_or("");
                        let scheme = child
                            .attributes()
                            .find(|a| a.name() == "scheme")
                            .map(|a| a.value())
                            .unwrap_or("");
                        if id_attr == "uuid_id" || scheme.eq_ignore_ascii_case("uuid") {
                            if let Some(txt) = child.text().map(str::trim).filter(|s| !s.is_empty())
                            {
                                existing_uuid = Some(txt.to_owned());
                            }
                        } else if !scheme.eq_ignore_ascii_case("ISBN")
                            && !scheme.eq_ignore_ascii_case("AMAZON")
                        {
                            let r = child.range();
                            preserved_identifiers.push(raw[r].trim().to_owned());
                        }
                    }
                    "meta" => {
                        let name = child.attribute("name").unwrap_or("").trim();
                        let prop = child.attribute("property").unwrap_or("").trim();
                        let is_managed_series_or_sort = name
                            .eq_ignore_ascii_case("calibre:title_sort")
                            || name.eq_ignore_ascii_case("calibre:series")
                            || name.eq_ignore_ascii_case("calibre:series_index")
                            || prop.eq_ignore_ascii_case("belongs-to-collection")
                            || prop.eq_ignore_ascii_case("collection-type")
                            || prop.eq_ignore_ascii_case("group-position");
                        if !is_managed_series_or_sort {
                            let r = child.range();
                            preserved_metas.push(raw[r].trim().to_owned());
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some(guide_node) = doc
            .descendants()
            .find(|n| n.is_element() && n.tag_name().name() == "guide")
        {
            let r = guide_node.range();
            preserved_guide = Some(raw[r].trim().to_owned());
        }
    }

    let uuid_val = existing_uuid.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let mut xml = String::with_capacity(1024);
    xml.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    xml.push_str(
        "<package xmlns=\"http://www.idpf.org/2007/opf\" unique-identifier=\"uuid_id\" version=\"2.0\">\n",
    );
    xml.push_str(
        "  <metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:opf=\"http://www.idpf.org/2007/opf\">\n",
    );
    let esc_uuid = xml_escape(&uuid_val);
    let _ = writeln!(
        xml,
        "    <dc:identifier opf:scheme=\"uuid\" id=\"uuid_id\">{esc_uuid}</dc:identifier>"
    );
    for id_elem in &preserved_identifiers {
        let _ = writeln!(xml, "    {id_elem}");
    }

    let title = meta.title.trim();
    if !title.is_empty() {
        let esc = xml_escape(title);
        let _ = writeln!(xml, "    <dc:title>{esc}</dc:title>");
    }

    let authors: Vec<&str> = meta
        .author
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let author_sorts: Vec<&str> = meta
        .author_sort
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    for (idx, author) in authors.iter().enumerate() {
        let file_as = author_sorts
            .get(idx)
            .copied()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| compute_author_sort(author));
        let esc_author = xml_escape(author);
        let esc_sort = xml_escape(&file_as);
        let _ = writeln!(
            xml,
            "    <dc:creator opf:role=\"aut\" opf:file-as=\"{esc_sort}\">{esc_author}</dc:creator>"
        );
    }

    let description = meta.description.trim();
    if !description.is_empty() {
        let esc = xml_escape(description);
        let _ = writeln!(xml, "    <dc:description>{esc}</dc:description>");
    }

    let publisher = meta.publisher.trim();
    if !publisher.is_empty() {
        let esc = xml_escape(publisher);
        let _ = writeln!(xml, "    <dc:publisher>{esc}</dc:publisher>");
    }

    let pub_date = meta.pub_date.trim();
    if !pub_date.is_empty() {
        let esc = xml_escape(pub_date);
        let _ = writeln!(xml, "    <dc:date>{esc}</dc:date>");
    }

    let language = meta.language.trim();
    if !language.is_empty() {
        let esc = xml_escape(language);
        let _ = writeln!(xml, "    <dc:language>{esc}</dc:language>");
    }

    let mut seen_tags = HashSet::new();
    for tag in &meta.tags {
        let clean = tag.trim();
        if !clean.is_empty() && seen_tags.insert(clean.to_ascii_lowercase()) {
            let esc = xml_escape(clean);
            let _ = writeln!(xml, "    <dc:subject>{esc}</dc:subject>");
        }
    }

    let isbn = normalize_isbn(&meta.isbn).unwrap_or_else(|| meta.isbn.trim().to_owned());
    if !isbn.is_empty() {
        let esc = xml_escape(&isbn);
        let _ = writeln!(
            xml,
            "    <dc:identifier opf:scheme=\"ISBN\">{esc}</dc:identifier>"
        );
    }

    let asin = normalize_asin(&meta.asin).unwrap_or_else(|| meta.asin.trim().to_owned());
    if !asin.is_empty() {
        let esc = xml_escape(&asin);
        let _ = writeln!(
            xml,
            "    <dc:identifier opf:scheme=\"AMAZON\">{esc}</dc:identifier>"
        );
    }

    let sort_title = if !meta.sort_title.trim().is_empty() {
        meta.sort_title.trim().to_owned()
    } else if !title.is_empty() {
        compute_sort_title(title)
    } else {
        String::new()
    };
    if !sort_title.is_empty() {
        let esc = xml_escape(&sort_title);
        let _ = writeln!(
            xml,
            "    <meta name=\"calibre:title_sort\" content=\"{esc}\"/>"
        );
    }

    let series = meta.series.trim();
    if !series.is_empty() {
        let esc = xml_escape(series);
        let _ = writeln!(xml, "    <meta name=\"calibre:series\" content=\"{esc}\"/>");
    }

    let series_index = meta.series_index.trim();
    if !series_index.is_empty() {
        let esc = xml_escape(series_index);
        let _ = writeln!(
            xml,
            "    <meta name=\"calibre:series_index\" content=\"{esc}\"/>"
        );
    }

    for meta_elem in &preserved_metas {
        let _ = writeln!(xml, "    {meta_elem}");
    }

    xml.push_str("  </metadata>\n");
    if let Some(guide_elem) = preserved_guide {
        let _ = writeln!(xml, "  {guide_elem}");
    }
    xml.push_str("</package>\n");
    xml
}

/// Write a `ComicInfo.xml` (for comics/manga) or Calibre-compatible `metadata.opf` / `{stem}.opf`
/// sidecar next to or inside `source`, atomically via temp file + `crate::platform::replace_file`.
pub fn write_metadata_sidecar(
    source: &Path,
    is_comic: bool,
    meta: &SidecarMetadata,
) -> Result<PathBuf> {
    let target = if source.is_dir() {
        source.join(if is_comic {
            "ComicInfo.xml"
        } else {
            "metadata.opf"
        })
    } else {
        let parent = source
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let stem = source
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("book");
        if is_comic {
            parent.join(format!("{stem}.ComicInfo.xml"))
        } else {
            parent.join(format!("{stem}.opf"))
        }
    };

    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("Couldn't create directory {}", parent.display()))?;
    }

    let xml = if is_comic {
        build_comic_info_xml(meta)
    } else {
        let existing = fs::read_to_string(&target).ok();
        build_metadata_opf_merging(meta, existing.as_deref())
    };

    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sidecar");
    let tmp_path = target.with_file_name(format!(
        ".{file_name}.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));

    if let Err(err) = fs::write(&tmp_path, xml.as_bytes()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err)
            .with_context(|| format!("Couldn't write temporary sidecar {}", tmp_path.display()));
    }
    if let Err(err) = crate::platform::replace_file(&tmp_path, &target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err)
            .with_context(|| format!("Couldn't save metadata sidecar {}", target.display()));
    }

    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_normalizes_isbn13_and_isbn10() {
        assert_eq!(
            normalize_isbn("978-0-441-17271-9").as_deref(),
            Some("9780441172719")
        );
        assert_eq!(
            normalize_isbn("urn:isbn:0-441-17271-7").as_deref(),
            Some("0441172717")
        );
        assert_eq!(
            normalize_isbn("ISBN-10: 044100749x").as_deref(),
            Some("044100749X")
        );
        // Invalid checksum
        assert_eq!(normalize_isbn("978-0-441-17271-0"), None);
        assert_eq!(normalize_isbn("0441172718"), None);
    }

    #[test]
    fn validates_kindle_asin_and_extracts_from_amazon_urls() {
        assert_eq!(normalize_asin("b00b7npry8").as_deref(), Some("B00B7NPRY8"));
        assert_eq!(
            normalize_asin("amazon:B08FHBV4ZX").as_deref(),
            Some("B08FHBV4ZX")
        );
        assert_eq!(
            normalize_asin("mobi-asin:B00B7NPRY8").as_deref(),
            Some("B00B7NPRY8")
        );
        assert_eq!(
            normalize_asin(
                "https://www.amazon.com/Dune-Frank-Herbert-ebook/dp/B00B7NPRY8/ref=sr_1_1"
            )
            .as_deref(),
            Some("B00B7NPRY8")
        );
        assert_eq!(
            normalize_asin("https://www.amazon.co.jp/gp/product/B09ABC1234?tag=foo").as_deref(),
            Some("B09ABC1234")
        );
        // Print ISBN-10 and synthetic 32-char UUIDs must NOT be accepted as Kindle ASINs
        assert_eq!(normalize_asin("0441172717"), None);
        assert_eq!(normalize_asin("9F1C3A2B4D5E6F708192A3B4C5D6E7F8"), None);
    }

    #[test]
    fn extracts_isbn_from_copyright_page_text() {
        let page = "Copyright © 1965 by Frank Herbert.\nPublished by Ace Books.\nISBN 978-0-441-17271-9 (e-book)\nPrinted in the USA.";
        assert_eq!(
            extract_isbn_from_text(page).as_deref(),
            Some("9780441172719")
        );
        let page10 = "First Edition. ISBN: 0-441-17271-7.";
        assert_eq!(
            extract_isbn_from_text(page10).as_deref(),
            Some("0441172717")
        );
    }

    #[test]
    fn prefers_ebook_over_audible_and_print_editions() {
        let entries = vec![
            OlEditionEntry {
                physical_format: Some("paperback".into()),
                publishers: vec!["Suma".into()],
                identifiers: Some(OlEditionIdentifiers {
                    amazon: vec!["855651121X".into()],
                }),
                isbn_13: vec![],
                isbn_10: vec![],
            },
            OlEditionEntry {
                physical_format: Some("Audible eAudiobook".into()),
                publishers: vec!["Audible Studios".into()],
                identifiers: Some(OlEditionIdentifiers {
                    amazon: vec!["B08GB58KD5".into()],
                }),
                isbn_13: vec![],
                isbn_10: vec![],
            },
            OlEditionEntry {
                physical_format: Some("eBook".into()),
                publishers: vec!["Ballantine Books".into()],
                identifiers: Some(OlEditionIdentifiers {
                    amazon: vec!["B08FHBV4ZX".into()],
                }),
                isbn_13: vec![],
                isbn_10: vec![],
            },
        ];

        let (best, disqualified) = pick_edition_kindle_asin(&entries);
        assert_eq!(best.map(|(_, a)| a).as_deref(), Some("B08FHBV4ZX"));
        assert_eq!(disqualified, vec!["B08GB58KD5".to_owned()]);

        // Amazon Digital Services with missing physical_format beats generic Neutral editions
        let publisher_entries = vec![
            OlEditionEntry {
                physical_format: None,
                publishers: vec!["Unknown".into()],
                identifiers: Some(OlEditionIdentifiers {
                    amazon: vec!["B000000001".into()],
                }),
                isbn_13: vec![],
                isbn_10: vec![],
            },
            OlEditionEntry {
                physical_format: None,
                publishers: vec!["Amazon Digital Services".into()],
                identifiers: Some(OlEditionIdentifiers {
                    amazon: vec!["B00B7NPRY8".into()],
                }),
                isbn_13: vec![],
                isbn_10: vec![],
            },
        ];
        let (best_pub, _) = pick_edition_kindle_asin(&publisher_entries);
        assert_eq!(best_pub.map(|(_, a)| a).as_deref(), Some("B00B7NPRY8"));
    }

    #[test]
    fn matches_search_doc_strictly_by_title_and_author() {
        let docs = vec![
            OlSearchDoc {
                key: "/works/OL36735881W".into(),
                title: "The Martian / Artemis / Project Hail Mary".into(),
                alternative_title: vec![],
                author_name: vec!["Andy Weir".into()],
                isbn: vec![],
                id_amazon: vec![],
                editions: None,
            },
            OlSearchDoc {
                key: "/works/OL21745884W".into(),
                title: "Project Hail Mary".into(),
                alternative_title: vec![],
                author_name: vec!["Andy Weir".into()],
                isbn: vec!["9780593135204".into()],
                id_amazon: vec!["B08FHBV4ZX".into()],
                editions: None,
            },
        ];
        let matched = pick_best_search_doc(&docs, "Project Hail Mary", "Andy Weir").unwrap();
        assert_eq!(matched.key, "/works/OL21745884W");
        assert!(pick_best_search_doc(&docs, "Completely Unrelated Book", "Andy Weir").is_none());
    }

    #[test]
    fn cleans_search_titles_and_builds_amazon_url() {
        assert_eq!(clean_search_title("Dune_(2020)_[Digital]"), "Dune");
        let url = amazon_search_url("Project Hail Mary", "Andy Weir", "");
        assert!(url.starts_with("https://www.amazon.com/s?"));
        assert!(url.contains("i=digital-text"));
        assert!(url.contains("Project+Hail+Mary+Andy+Weir"));
    }

    #[test]
    fn open_library_lookup_resolves_kindle_asin_and_skips_when_complete() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        // Short-circuits offline without any HTTP request when both ISBN and Kindle ASIN exist
        assert_eq!(
            lookup_open_library("Dune", "Frank Herbert", "9780441172719", "B00B7NPRY8"),
            LookupResult::default()
        );

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let body = if path.starts_with("/search.json") {
                    r#"{"docs":[{"key":"/works/OL21745884W","title":"Project Hail Mary","author_name":["Andy Weir"],"isbn":["9780593135204"],"id_amazon":["B08GB58KD5","B08FHBV4ZX"]}]}"#
                } else if path.starts_with("/works/OL21745884W/editions.json") {
                    r#"{"entries":[{"physical_format":"Audible eAudiobook","publishers":["Audible Studios"],"identifiers":{"amazon":["B08GB58KD5"]}},{"physical_format":"eBook","publishers":["Ballantine Books"],"isbn_13":["9780593135204"],"identifiers":{"amazon":["B08FHBV4ZX"]}}]}"#
                } else {
                    "{}"
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let res = lookup_open_library_with_base(
            &format!("http://{addr}"),
            "Project Hail Mary",
            "",
            "",
            "",
        );
        server.join().unwrap();
        assert_eq!(res.isbn.as_deref(), Some("9780593135204"));
        assert_eq!(res.asin.as_deref(), Some("B08FHBV4ZX"));
        assert_eq!(res.author.as_deref(), Some("Andy Weir"));
    }

    #[test]
    fn computes_sort_title_and_author_sort() {
        assert_eq!(compute_sort_title("The Hobbit"), "Hobbit, The");
        assert_eq!(
            compute_sort_title("A Game of Thrones"),
            "Game of Thrones, A"
        );
        assert_eq!(
            compute_sort_title("An American Tragedy"),
            "American Tragedy, An"
        );
        assert_eq!(compute_sort_title("the great gatsby"), "great gatsby, the");
        assert_eq!(compute_sort_title("The"), "The");
        assert_eq!(compute_sort_title("A "), "A");
        assert_eq!(compute_sort_title("Theology"), "Theology");
        assert_eq!(compute_sort_title("日本語"), "日本語");
        assert_eq!(compute_sort_title("   "), "");

        assert_eq!(compute_author_sort("Frank Herbert"), "Herbert, Frank");
        assert_eq!(compute_author_sort("Herbert, Frank"), "Herbert, Frank");
        assert_eq!(compute_author_sort("Plato"), "Plato");
        assert_eq!(
            compute_author_sort("Frank Herbert; Brian Herbert"),
            "Herbert, Frank; Herbert, Brian"
        );
        assert_eq!(compute_author_sort("J. R. R. Tolkien"), "Tolkien, J. R. R.");
        assert_eq!(
            compute_author_sort("Walter M. Miller Jr."),
            "Miller, Walter M. Jr."
        );
    }

    #[test]
    fn parses_filename_metadata_for_books_and_scanlations() {
        let p1 = parse_filename_metadata(
            "Frank Herbert - Dune Chronicles #03 - Children of Dune (1976) [Digital]",
        );
        assert_eq!(p1.author, "Frank Herbert");
        assert_eq!(p1.author_sort, "Herbert, Frank");
        assert_eq!(p1.series, "Dune Chronicles");
        assert_eq!(p1.series_index, "3");
        assert_eq!(p1.title, "Children of Dune");
        assert_eq!(p1.sort_title, "Children of Dune");
        assert_eq!(p1.year, "1976");

        let p2 = parse_filename_metadata(
            "J._R._R._Tolkien_-_The_Lord_of_the_Rings_02_-_The_Two_Towers_(1954)_[Retail]",
        );
        assert_eq!(p2.author, "J. R. R. Tolkien");
        assert_eq!(p2.author_sort, "Tolkien, J. R. R.");
        assert_eq!(p2.series, "The Lord of the Rings");
        assert_eq!(p2.series_index, "2");
        assert_eq!(p2.title, "The Two Towers");
        assert_eq!(p2.sort_title, "Two Towers, The");
        assert_eq!(p2.year, "1954");

        let p3 = parse_filename_metadata("Frank Herbert - Dune (1965)");
        assert_eq!(p3.author, "Frank Herbert");
        assert_eq!(p3.title, "Dune");
        assert_eq!(p3.series, "");
        assert_eq!(p3.series_index, "");
        assert_eq!(p3.year, "1965");

        let p4 = parse_filename_metadata(
            "[danke-Empire] Berserk v03 (2019) (Digital) [1r0n] (c2c) (v2) (Fixed)",
        );
        assert_eq!(p4.title, "Berserk v03");
        assert_eq!(p4.series, "Berserk");
        assert_eq!(p4.series_index, "3");
        assert_eq!(p4.year, "2019");
        assert_eq!(p4.author, "");

        for (raw, exp_series, exp_idx) in [
            ("One Piece Vol. 12 [1r0n]", "One Piece", "12"),
            ("Chainsaw Man Vol 3 (Retail)", "Chainsaw Man", "3"),
            ("Chainsaw Man #04 (2020)", "Chainsaw Man", "4"),
            ("Vinland Saga Tome 5", "Vinland Saga", "5"),
            ("Mistborn Book 2", "Mistborn", "2"),
            ("Made in Abyss v1.5 [Digital]", "Made in Abyss", "1.5"),
            ("Berserk - Vol. 07", "Berserk", "7"),
        ] {
            let parsed = parse_filename_metadata(raw);
            assert_eq!(parsed.series, exp_series, "series mismatch for {raw}");
            assert_eq!(parsed.series_index, exp_idx, "index mismatch for {raw}");
            assert!(!parsed.title.is_empty(), "empty title for {raw}");
        }

        // Numeric titles must not be misparsed as years or series numbers
        let orwell = parse_filename_metadata("George Orwell - 1984");
        assert_eq!(orwell.author, "George Orwell");
        assert_eq!(orwell.title, "1984");
        assert_eq!(orwell.year, "");
        assert_eq!(orwell.series, "");

        let bradbury = parse_filename_metadata("Fahrenheit 451");
        assert_eq!(bradbury.title, "Fahrenheit 451");
        assert_eq!(bradbury.series, "");
        assert_eq!(bradbury.series_index, "");
    }

    #[test]
    fn searches_all_five_providers_in_parallel_dedupes_and_scores_by_comic_mode() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        assert_eq!(MetadataSource::OpenLibrary.label(), "Open Library");
        assert_eq!(MetadataSource::AppleBooks.label(), "Apple Books");
        assert_eq!(MetadataSource::GoogleBooks.label(), "Google Books");
        assert_eq!(MetadataSource::AniList.label(), "AniList");
        assert_eq!(MetadataSource::MangaDex.label(), "MangaDex");

        // Empty query returns empty without hitting any endpoint
        assert!(search_metadata_candidates(&MetadataSearchQuery::default()).is_empty());

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = std::thread::spawn(move || {
            for _ in 0..10 {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                let mut raw_req = Vec::new();
                let mut tmp = [0u8; 4096];
                while let Ok(n) = stream.read(&mut tmp) {
                    if n == 0 {
                        break;
                    }
                    raw_req.extend_from_slice(&tmp[..n]);
                    if let Some(hdr_end) = raw_req.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers_str = String::from_utf8_lossy(&raw_req[..hdr_end]);
                        let content_len: usize = headers_str
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.trim()
                                    .eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        if raw_req.len() >= hdr_end + 4 + content_len {
                            break;
                        }
                    }
                }
                let req = String::from_utf8_lossy(&raw_req);
                let first_line = req.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let path = parts.next().unwrap_or("/");

                let body = if path.starts_with("/search.json") {
                    r#"{"docs":[{"title":"Berserk","author_name":["Kentaro Miura"],"publisher":["Dark Horse"],"first_publish_year":1990,"language":["eng"],"subject":["Dark Fantasy","Action"],"isbn":["9781593070205"],"id_amazon":["B073ZJV2VG"],"cover_i":98765,"edition_count":14}]}"#
                } else if path.starts_with("/search?") {
                    r#"{"resultCount":1,"results":[{"kind":"ebook","trackName":"Berserk","artistName":"Kentaro Miura","description":"<b>Guts</b> fights apostles.","releaseDate":"2003-11-04T08:00:00Z","genres":["Books","Manga","Dark Fantasy"],"artworkUrl100":"https://is1-ssl.mzstatic.com/image/thumb/Publication/9781593070205.jpg/100x100bb.jpg"}]}"#
                } else if path.starts_with("/volumes") {
                    r#"{"items":[{"volumeInfo":{"title":"Berserk","authors":["Kentaro Miura"],"publisher":"Dark Horse","publishedDate":"2003-10-22","description":"<p>Guts seeks vengeance.</p>","categories":["Comics & Graphic Novels / Manga"],"language":"en","industryIdentifiers":[{"type":"ISBN_13","identifier":"9781593070205"}],"imageLinks":{"thumbnail":"http://books.google.com/books/content?id=abc&printsec=frontcover&img=1&zoom=1&edge=curl"}}},{"volumeInfo":{"title":"Berserk","authors":["Kentaro Miura"],"publisher":"Dark Horse","publishedDate":"2003-10-22","industryIdentifiers":[{"type":"ISBN_13","identifier":"9781593070205"}]}}]}"#
                } else if path.starts_with("/graphql")
                    && method == "POST"
                    && req.contains("type: MANGA")
                {
                    r#"{"data":{"Page":{"media":[{"title":{"romaji":"Berserk","english":"Berserk"},"description":"<i>Guts</i>, the &quot;Black Swordsman&quot; &amp; mercenary.<br><br>Dark fantasy classic.","genres":["Action","Dark Fantasy"],"startDate":{"year":1989,"month":8,"day":25},"coverImage":{"extraLarge":"https://s4.anilist.co/file/anilistcdn/media/manga/cover/large/bx30002.jpg","large":"https://s4.anilist.co/file/anilistcdn/media/manga/cover/medium/bx30002.jpg"},"staff":{"edges":[{"role":"Story & Art","node":{"name":{"full":"Kentaro Miura"}}}]},"format":"MANGA"}]}}}"#
                } else if path.starts_with("/manga") {
                    r#"{"data":[{"id":"801513ba-a712-498c-8f57-cae55b38cc92","attributes":{"title":{"en":"Berserk"},"description":{"en":"Guts wanders a medieval world."},"year":1989,"originalLanguage":"ja","status":"ongoing","tags":[{"attributes":{"name":{"en":"Action"}}},{"attributes":{"name":{"en":"Fantasy"}}}]},"relationships":[{"type":"author","attributes":{"name":"Kentaro Miura"}},{"type":"cover_art","attributes":{"fileName":"cover01.jpg"}}]}]}"#
                } else {
                    "{}"
                };

                let body_len = body.len();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {body_len}\r\nConnection: close\r\n\r\n{body}"
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let ol_base = format!("http://{addr}");
        let ab_base = format!("http://{addr}");
        let gb_url = format!("http://{addr}/volumes");
        let al_url = format!("http://{addr}/graphql");
        let md_base = format!("http://{addr}");
        let endpoints = SearchEndpoints {
            open_library_base: &ol_base,
            apple_books_base: &ab_base,
            google_books_url: &gb_url,
            anilist_url: &al_url,
            mangadex_base: &md_base,
        };

        // 1. Book mode: boosts Apple Books / Google Books / Open Library, deduplicates Google Books duplicate
        let book_results = search_metadata_candidates_with_endpoints(
            &MetadataSearchQuery {
                title: "Berserk".into(),
                author: "Kentaro Miura".into(),
                isbn: String::new(),
                is_comic: false,
            },
            &endpoints,
        );
        assert_eq!(book_results.len(), 5);
        assert!(book_results.iter().all(|c| c.score <= 100));
        assert!(matches!(
            book_results[0].source.as_str(),
            "Apple Books" | "Google Books" | "Open Library"
        ));
        let ab = book_results
            .iter()
            .find(|c| c.source == "Apple Books")
            .unwrap();
        assert_eq!(ab.isbn, "9781593070205");
        assert_eq!(ab.description, "Guts fights apostles.");
        assert_eq!(ab.pub_date, "2003-11-04");
        assert_eq!(ab.tags, vec!["Manga", "Dark Fantasy"]);
        assert_eq!(
            ab.cover_url.as_deref(),
            Some(
                "https://is1-ssl.mzstatic.com/image/thumb/Publication/9781593070205.jpg/1000x1000bb.jpg"
            )
        );

        let gb = book_results
            .iter()
            .find(|c| c.source == "Google Books")
            .unwrap();
        assert_eq!(gb.isbn, "9781593070205");
        assert_eq!(gb.description, "Guts seeks vengeance.");
        let gb_cov = gb.cover_url.as_deref().unwrap();
        assert!(gb_cov.starts_with("https://books.google.com/"));
        assert!(gb_cov.contains("zoom=2"));
        assert!(!gb_cov.contains("edge=curl"));

        let al = book_results.iter().find(|c| c.source == "AniList").unwrap();
        assert_eq!(
            al.description,
            "Guts, the \"Black Swordsman\" & mercenary. Dark fantasy classic."
        );
        assert_eq!(al.pub_date, "1989-08-25");
        assert_eq!(al.author, "Kentaro Miura");
        assert_eq!(al.author_sort, "Miura, Kentaro");

        let md = book_results
            .iter()
            .find(|c| c.source == "MangaDex")
            .unwrap();
        assert_eq!(
            md.cover_url.as_deref(),
            Some(
                "https://uploads.mangadex.org/covers/801513ba-a712-498c-8f57-cae55b38cc92/cover01.jpg.512.jpg"
            )
        );
        assert_eq!(md.author, "Kentaro Miura");

        // 2. Comic mode: boosts AniList & MangaDex to the top
        let comic_results = search_metadata_candidates_with_endpoints(
            &MetadataSearchQuery {
                title: "Berserk v03".into(),
                author: String::new(),
                isbn: String::new(),
                is_comic: true,
            },
            &endpoints,
        );
        assert_eq!(comic_results.len(), 5);
        assert!(comic_results[0].source == "AniList" || comic_results[0].source == "MangaDex");
        assert!(comic_results[1].source == "AniList" || comic_results[1].source == "MangaDex");

        server.join().unwrap();
    }

    #[test]
    fn meta_search_recovers_from_google_429_messy_titles_and_filters_unrelated_manga() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(false).unwrap();
        let addr = listener.local_addr().unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let done_srv = Arc::clone(&done);

        let server = std::thread::spawn(move || {
            let _ = listener.set_nonblocking(true);
            while !done_srv.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                let mut raw_req = Vec::new();
                let mut tmp = [0u8; 4096];
                while let Ok(n) = stream.read(&mut tmp) {
                    if n == 0 {
                        break;
                    }
                    raw_req.extend_from_slice(&tmp[..n]);
                    if let Some(hdr_end) = raw_req.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers_str = String::from_utf8_lossy(&raw_req[..hdr_end]);
                        let content_len: usize = headers_str
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.trim()
                                    .eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        if raw_req.len() >= hdr_end + 4 + content_len {
                            break;
                        }
                    }
                }
                let req = String::from_utf8_lossy(&raw_req);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");

                let (status, body) = if path.starts_with("/volumes") {
                    (
                        "429 Too Many Requests",
                        r#"{"error":{"code":429,"message":"Quota exceeded"}}"#,
                    )
                } else if path.starts_with("/search.json") {
                    // Simulate Open Library matching cleaned core title + normalized "Brandon Sanderson"
                    if path.contains("title=The+Way+of+Kings")
                        && path.contains("author=Brandon+Sanderson")
                    {
                        (
                            "200 OK",
                            r#"{"docs":[{"title":"The Way of Kings","author_name":["Brandon Sanderson"],"publisher":["Tor Books"],"first_publish_year":2010,"isbn":["9780765326355"],"id_amazon":["B003P2WO5E"],"cover_i":123456}]}"#,
                        )
                    } else {
                        ("200 OK", r#"{"docs":[]}"#)
                    }
                } else if path.starts_with("/search?") {
                    (
                        "200 OK",
                        r#"{"resultCount":1,"results":[{"kind":"ebook","trackName":"The Way of Kings","artistName":"Brandon Sanderson","description":"Epic fantasy on Roshar.","releaseDate":"2010-08-31T07:00:00Z","genres":["Books","Epic Fantasy"],"artworkUrl100":"https://is1-ssl.mzstatic.com/image/thumb/Publication/9781429992800.jpg/100x100bb.jpg"}]}"#,
                    )
                } else if path.starts_with("/graphql") {
                    // Unrelated manga that previously polluted book searches!
                    (
                        "200 OK",
                        r#"{"data":{"Page":{"media":[{"title":{"romaji":"Ou no Michi","english":"Road of the King"},"description":"Unrelated manga.","genres":["Action"],"staff":{"edges":[{"role":"Story","node":{"name":{"full":"Taro Yamada"}}}]},"format":"MANGA"}]}}}"#,
                    )
                } else if path.starts_with("/manga") {
                    (
                        "200 OK",
                        r#"{"data":[{"id":"1111","attributes":{"title":{"en":"Way of the Househusband"},"description":{"en":"Comedy manga."},"tags":[]},"relationships":[{"type":"author","attributes":{"name":"Kousuke Oono"}}]}]}"#,
                    )
                } else {
                    ("200 OK", "{}")
                };

                let body_len = body.len();
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {body_len}\r\nConnection: close\r\n\r\n{body}"
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let base = format!("http://{addr}");
        let gb_url = format!("http://{addr}/volumes");
        let al_url = format!("http://{addr}/graphql");
        let endpoints = SearchEndpoints {
            open_library_base: &base,
            apple_books_base: &base,
            google_books_url: &gb_url,
            anilist_url: &al_url,
            mangadex_base: &base,
        };

        let results = search_metadata_candidates_with_endpoints(
            &MetadataSearchQuery {
                title: "The Stormlight Archive 01 - The Way of Kings".into(),
                author: "Sanderson, Brandon".into(),
                isbn: String::new(),
                is_comic: false,
            },
            &endpoints,
        );
        done.store(true, Ordering::Relaxed);
        server.join().unwrap();

        assert_eq!(results.len(), 2, "got: {results:?}");
        assert!(
            results
                .iter()
                .any(|c| c.source == "Apple Books" && c.title == "The Way of Kings")
        );
        assert!(
            results
                .iter()
                .any(|c| c.source == "Open Library" && c.asin == "B003P2WO5E")
        );
        // Neither unrelated manga from AniList nor MangaDex should pollute novel search results!
        assert!(
            results
                .iter()
                .all(|c| c.source != "AniList" && c.source != "MangaDex"),
            "unrelated comic sources leaked into book search: {results:?}"
        );
    }

    #[test]
    fn collects_cover_candidates_and_enforces_safe_https_download_validation() {
        let candidates = vec![
            MetadataCandidate {
                source: "Google Books".into(),
                title: "Dune".into(),
                pub_date: "1965".into(),
                isbn: "9780441172719".into(),
                cover_url: Some("https://books.google.com/books/content?id=1&zoom=2".into()),
                ..Default::default()
            },
            MetadataCandidate {
                source: "Google Books".into(),
                title: "Dune (Dup)".into(),
                cover_url: Some("https://books.google.com/books/content?id=1&zoom=2".into()),
                ..Default::default()
            },
            MetadataCandidate {
                source: "Unsafe".into(),
                title: "Local".into(),
                cover_url: Some("http://example.com/cover.jpg".into()),
                ..Default::default()
            },
            MetadataCandidate {
                source: "AniList".into(),
                title: "Dune Manga".into(),
                cover_url: Some("https://s4.anilist.co/cover.jpg".into()),
                ..Default::default()
            },
        ];

        let covers = collect_cover_candidates(&candidates, "978-0-441-17271-9");
        assert_eq!(covers.len(), 3);
        assert_eq!(
            covers[0].url,
            "https://covers.openlibrary.org/b/isbn/9780441172719-L.jpg?default=false"
        );
        assert_eq!(
            covers[1].url,
            "https://books.google.com/books/content?id=1&zoom=2"
        );
        assert_eq!(covers[1].label, "Dune (1965)");
        assert_eq!(covers[2].url, "https://s4.anilist.co/cover.jpg");

        // SSRF & non-HTTPS rejection in download_cover_image
        for bad_url in [
            "http://covers.openlibrary.org/b/id/1-L.jpg",
            "file:///etc/passwd",
            "ftp://example.com/cover.jpg",
            "https://localhost/cover.jpg",
            "https://foo.localhost/cover.jpg",
            "https://printer.local/cover.jpg",
            "https://metadata.internal/cover.jpg",
            "https://127.0.0.1/cover.jpg",
            "https://10.0.0.2/cover.jpg",
            "https://192.168.1.10/cover.jpg",
            "https://169.254.169.254/latest/meta-data/",
            "https://[::1]/cover.jpg",
            "https://[::ffff:127.0.0.1]/cover.jpg",
        ] {
            assert!(
                download_cover_image(bad_url).is_err(),
                "expected rejection for {bad_url}"
            );
        }

        // Byte sniffing validation
        let mut png_bytes = Vec::new();
        let img = image::RgbImage::from_pixel(4, 4, image::Rgb([10, 20, 30]));
        img.write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
        assert!(validate_downloaded_cover_bytes(&png_bytes).is_ok());
        assert!(validate_downloaded_cover_bytes(b"").is_err());
        assert!(validate_downloaded_cover_bytes(b"<html>not an image</html>").is_err());
    }

    #[test]
    fn writes_valid_xml_escaped_comicinfo_and_opf_sidecars_atomically() {
        let dir = std::env::temp_dir().join(format!("kt-sidecar-{}", uuid::Uuid::new_v4()));
        let comic_dir = dir.join("Berserk_v03");
        let book_dir = dir.join("Dune_Calibre");
        fs::create_dir_all(&comic_dir).unwrap();
        fs::create_dir_all(&book_dir).unwrap();

        let comic_meta = SidecarMetadata {
            title: "Berserk <Deluxe> & More".into(),
            author: "Kentaro Miura".into(),
            series: "Berserk".into(),
            series_index: "3".into(),
            isbn: "978-1-59307-020-5".into(),
            asin: "b073zjv2vg".into(),
            description: "Guts \"The Black Swordsman\" & Puck.".into(),
            publisher: "Dark Horse".into(),
            pub_date: "2003-10-22".into(),
            language: "en".into(),
            tags: vec![
                "Dark Fantasy".into(),
                "Action".into(),
                "Seinen".into(),
                "Horror".into(),
            ],
            sort_title: String::new(),
            author_sort: String::new(),
            direction: "rtl".into(),
        };

        // 1. Comic folder -> {folder}/ComicInfo.xml
        let ci_path = write_metadata_sidecar(&comic_dir, true, &comic_meta).unwrap();
        assert_eq!(ci_path, comic_dir.join("ComicInfo.xml"));
        let ci_xml = fs::read_to_string(&ci_path).unwrap();
        let ci_doc = roxmltree::Document::parse(&ci_xml).unwrap();
        let find_tag = |doc: &roxmltree::Document<'_>, name: &str| {
            doc.descendants()
                .find(|n| n.is_element() && n.tag_name().name() == name)
                .and_then(|n| n.text())
                .map(str::to_owned)
        };
        assert_eq!(
            find_tag(&ci_doc, "Title").as_deref(),
            Some("Berserk <Deluxe> & More")
        );
        assert_eq!(find_tag(&ci_doc, "Series").as_deref(), Some("Berserk"));
        assert_eq!(find_tag(&ci_doc, "Number").as_deref(), Some("3"));
        assert_eq!(
            find_tag(&ci_doc, "Writer").as_deref(),
            Some("Kentaro Miura")
        );
        assert_eq!(find_tag(&ci_doc, "Year").as_deref(), Some("2003"));
        assert_eq!(find_tag(&ci_doc, "Month").as_deref(), Some("10"));
        assert_eq!(find_tag(&ci_doc, "Day").as_deref(), Some("22"));
        assert_eq!(find_tag(&ci_doc, "LanguageISO").as_deref(), Some("en"));
        assert_eq!(
            find_tag(&ci_doc, "Manga").as_deref(),
            Some("YesAndRightToLeft")
        );
        assert_eq!(
            find_tag(&ci_doc, "Genre").as_deref(),
            Some("Dark Fantasy, Action, Seinen")
        );
        assert_eq!(
            find_tag(&ci_doc, "Tags").as_deref(),
            Some("Dark Fantasy, Action, Seinen, Horror")
        );
        let notes = find_tag(&ci_doc, "Notes").unwrap();
        assert!(notes.contains("ISBN: 9781593070205"));
        assert!(notes.contains("ASIN: B073ZJV2VG"));

        // 2. Comic archive file -> sibling {stem}.ComicInfo.xml
        let cbz_path = dir.join("Berserk v03.cbz");
        fs::write(&cbz_path, b"fake").unwrap();
        let cbz_ci = write_metadata_sidecar(&cbz_path, true, &comic_meta).unwrap();
        assert_eq!(cbz_ci, dir.join("Berserk v03.ComicInfo.xml"));
        assert!(cbz_ci.is_file());

        // 3. Book file -> sibling {stem}.opf
        let book_meta = SidecarMetadata {
            title: "The Hobbit & There Again".into(),
            author: "J. R. R. Tolkien; Christopher Tolkien".into(),
            series: "Middle-earth".into(),
            series_index: "1".into(),
            isbn: "978-0-547-92822-7".into(),
            asin: "B0079KT81G".into(),
            description: "In a hole in the ground there lived a hobbit.".into(),
            publisher: "Houghton Mifflin".into(),
            pub_date: "1937-09-21".into(),
            language: "en".into(),
            tags: vec!["Fantasy".into(), "Classics".into()],
            sort_title: String::new(),
            author_sort: String::new(),
            direction: "ltr".into(),
        };
        let epub_path = dir.join("The Hobbit.epub");
        fs::write(&epub_path, b"fake").unwrap();
        let opf_path = write_metadata_sidecar(&epub_path, false, &book_meta).unwrap();
        assert_eq!(opf_path, dir.join("The Hobbit.opf"));
        let opf_xml = fs::read_to_string(&opf_path).unwrap();
        let opf_doc = roxmltree::Document::parse(&opf_xml).unwrap();
        assert_eq!(
            find_tag(&opf_doc, "title").as_deref(),
            Some("The Hobbit & There Again")
        );
        let creators: Vec<(String, Option<String>)> = opf_doc
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "creator")
            .map(|n| {
                let file_as = n
                    .attributes()
                    .find(|a| a.name() == "file-as")
                    .map(|a| a.value().to_owned());
                (n.text().unwrap_or("").to_owned(), file_as)
            })
            .collect();
        assert_eq!(
            creators,
            vec![
                ("J. R. R. Tolkien".into(), Some("Tolkien, J. R. R.".into())),
                (
                    "Christopher Tolkien".into(),
                    Some("Tolkien, Christopher".into())
                ),
            ]
        );
        let meta_content = |name: &str| {
            opf_doc
                .descendants()
                .find(|n| {
                    n.is_element()
                        && n.tag_name().name() == "meta"
                        && n.attribute("name") == Some(name)
                })
                .and_then(|n| n.attribute("content"))
                .map(str::to_owned)
        };
        assert_eq!(
            meta_content("calibre:title_sort").as_deref(),
            Some("Hobbit & There Again, The")
        );
        assert_eq!(
            meta_content("calibre:series").as_deref(),
            Some("Middle-earth")
        );
        assert_eq!(meta_content("calibre:series_index").as_deref(), Some("1"));
        assert!(opf_xml.contains("opf:scheme=\"ISBN\">9780547928227<"));
        assert!(opf_xml.contains("opf:scheme=\"AMAZON\">B0079KT81G<"));

        // 4. Book directory -> {dir}/metadata.opf + atomic overwrite
        let dir_opf = write_metadata_sidecar(&book_dir, false, &book_meta).unwrap();
        assert_eq!(dir_opf, book_dir.join("metadata.opf"));
        let dir_opf2 = write_metadata_sidecar(&book_dir, false, &book_meta).unwrap();
        assert_eq!(dir_opf2, dir_opf);

        // Ensure no temporary files leaked
        let leftovers: Vec<_> = fs::read_dir(&book_dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn sidecar_merge_preserves_calibre_metadata_and_ssrf_blocks_special_ips() {
        let existing_opf = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" unique-identifier="uuid_id" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
    <dc:identifier opf:scheme="calibre" id="calibre_id">42</dc:identifier>
    <dc:identifier opf:scheme="uuid" id="uuid_id">11111111-2222-3333-4444-555555555555</dc:identifier>
    <dc:title>Old Title</dc:title>
    <meta name="calibre:timestamp" content="2024-01-01T00:00:00+00:00" />
    <meta name="calibre:user_metadata:#shelf" content="{&quot;#value#&quot;: &quot;Sci-Fi&quot;}" />
  </metadata>
  <guide>
    <reference type="cover" title="Cover" href="cover.jpg" />
  </guide>
</package>"#;

        let meta = SidecarMetadata {
            title: "New Title".into(),
            author: "Frank Herbert".into(),
            series: "Dune".into(),
            series_index: "1".into(),
            ..Default::default()
        };
        let merged = build_metadata_opf_merging(&meta, Some(existing_opf));
        assert!(
            merged.contains("<dc:title>New Title</dc:title>"),
            "{merged}"
        );
        assert!(merged.contains("id=\"calibre_id\">42<"), "{merged}");
        assert!(
            merged.contains("11111111-2222-3333-4444-555555555555"),
            "{merged}"
        );
        assert!(merged.contains("calibre:timestamp"), "{merged}");
        assert!(merged.contains("calibre:user_metadata:#shelf"), "{merged}");
        assert!(merged.contains("<guide>"), "{merged}");

        // Fresh OPF without existing XML must still emit a valid `uuid_id` identifier
        let fresh = build_metadata_opf_merging(&meta, None);
        assert!(fresh.contains("id=\"uuid_id\""), "{fresh}");

        // SSRF IP filter coverage for 0.0.0.0/8, IPv4-compatible IPv6, and NAT64
        assert!(is_forbidden_ip("0.0.0.0".parse().unwrap()));
        assert!(is_forbidden_ip("0.1.2.3".parse().unwrap()));
        assert!(is_forbidden_ip("::127.0.0.1".parse().unwrap()));
        assert!(is_forbidden_ip("64:ff9b::127.0.0.1".parse().unwrap()));
        assert!(is_forbidden_ip("64:ff9b::10.0.0.1".parse().unwrap()));
        assert!(!is_forbidden_ip("93.184.216.34".parse().unwrap()));
    }

    #[test]
    fn normalizes_and_formats_series_indices_for_sorting_and_display() {
        assert_eq!(normalize_series_index(""), "");
        assert_eq!(normalize_series_index("   "), "");
        assert_eq!(normalize_series_index("#"), "");
        assert_eq!(normalize_series_index("0"), "0");
        assert_eq!(normalize_series_index("00"), "0");
        assert_eq!(normalize_series_index("01"), "1");
        assert_eq!(normalize_series_index("#03"), "3");
        assert_eq!(normalize_series_index("1.0"), "1");
        assert_eq!(normalize_series_index("01.50"), "1.5");
        assert_eq!(normalize_series_index(".5"), "0.5");
        assert_eq!(normalize_series_index("10.25"), "10.25");
        assert_eq!(normalize_series_index("1-3"), "1-3");
        assert_eq!(normalize_series_index("Prologue"), "Prologue");

        assert_eq!(format_series_sort_index(""), "9999.00");
        assert_eq!(format_series_sort_index("0"), "0000.00");
        assert_eq!(format_series_sort_index("0.5"), "0000.50");
        assert_eq!(format_series_sort_index("1"), "0001.00");
        assert_eq!(format_series_sort_index("01.0"), "0001.00");
        assert_eq!(format_series_sort_index("1.5"), "0001.50");
        assert_eq!(format_series_sort_index("2"), "0002.00");
        assert_eq!(format_series_sort_index("10"), "0010.00");
        assert_eq!(format_series_sort_index("100"), "0100.00");
        assert_eq!(format_series_sort_index("1-3"), "0001.00-3");
        assert_eq!(format_series_sort_index("Prologue"), "9999.00 Prologue");

        // Strict lexicographic ordering across integers, decimals, and unnumbered entries
        let ordered = [
            "0", "0.5", "1", "1.05", "1.5", "2", "9", "10", "10.5", "100", "",
        ];
        let keys: Vec<String> = ordered
            .iter()
            .map(|idx| format_series_sort_index(idx))
            .collect();
        for pair in keys.windows(2) {
            assert!(pair[0] < pair[1], "expected {} < {}", pair[0], pair[1]);
        }

        assert_eq!(format_series_display_index("1", true), "01");
        assert_eq!(format_series_display_index("1.5", true), "01.5");
        assert_eq!(format_series_display_index("10", true), "10");
        assert_eq!(format_series_display_index("1", false), "1");
        assert_eq!(format_series_display_index("", true), "");

        assert_eq!(
            format_series_badge("The Stormlight Archive", "01.0").as_deref(),
            Some("The Stormlight Archive #1")
        );
        assert_eq!(format_series_badge("Dune", "").as_deref(), Some("Dune"));
        assert_eq!(format_series_badge("   ", "1"), None);
    }

    #[test]
    fn resolves_series_kfx_title_and_sort_plugboard_without_duplication() {
        use crate::settings::SeriesTitleFormat;

        // SortOnly: clean title + zero-padded series sort key
        let (t, s) = resolve_series_kfx_metadata(
            "The Way of Kings",
            "Way of Kings, The",
            "The Stormlight Archive",
            "1",
            SeriesTitleFormat::SortOnly,
        );
        assert_eq!(t, "The Way of Kings");
        assert_eq!(
            s.as_deref(),
            Some("Stormlight Archive, The 0001.00 - Way of Kings, The")
        );

        // PrefixSeries: prefixes both display title and sort key
        let (t_pre, s_pre) = resolve_series_kfx_metadata(
            "The Way of Kings",
            "Way of Kings, The",
            "The Stormlight Archive",
            "1",
            SeriesTitleFormat::PrefixSeries,
        );
        assert_eq!(t_pre, "The Stormlight Archive 01 - The Way of Kings");
        assert_eq!(
            s_pre.as_deref(),
            Some("Stormlight Archive, The 0001.00 - Way of Kings, The")
        );

        // SuffixSeries: appends (Series #N) + series sort key
        let (t_suf, s_suf) = resolve_series_kfx_metadata(
            "Edgedancer",
            "Edgedancer",
            "The Stormlight Archive",
            "2.5",
            SeriesTitleFormat::SuffixSeries,
        );
        assert_eq!(t_suf, "Edgedancer (The Stormlight Archive #2.5)");
        assert_eq!(
            s_suf.as_deref(),
            Some("Stormlight Archive, The 0002.50 - Edgedancer")
        );

        // Off: leaves title and sort_title untouched
        let (t_off, s_off) = resolve_series_kfx_metadata(
            "The Way of Kings",
            "Way of Kings, The",
            "The Stormlight Archive",
            "1",
            SeriesTitleFormat::Off,
        );
        assert_eq!(t_off, "The Way of Kings");
        assert_eq!(s_off.as_deref(), Some("Way of Kings, The"));

        // Manual sort_title override must never be clobbered
        let (t_man, s_man) = resolve_series_kfx_metadata(
            "The Way of Kings",
            "Cosmere 001",
            "The Stormlight Archive",
            "1",
            SeriesTitleFormat::PrefixSeries,
        );
        assert_eq!(t_man, "The Stormlight Archive 01 - The Way of Kings");
        assert_eq!(s_man.as_deref(), Some("Cosmere 001"));

        // Duplicate-series avoidance: "Akira Vol. 1" must NOT become "Akira 01 - Akira Vol. 1"
        for fmt in [
            SeriesTitleFormat::SortOnly,
            SeriesTitleFormat::PrefixSeries,
            SeriesTitleFormat::SuffixSeries,
        ] {
            let (ak_t, ak_s) =
                resolve_series_kfx_metadata("Akira Vol. 1", "Akira Vol. 1", "Akira", "1", fmt);
            assert_eq!(ak_t, "Akira Vol. 1", "duplication for {fmt:?}");
            assert_eq!(ak_s.as_deref(), Some("Akira 0001.00 - Akira Vol. 1"));
        }
        let (_, ak2_s) = resolve_series_kfx_metadata(
            "Akira Vol. 2",
            "Akira Vol. 2",
            "Akira",
            "2",
            SeriesTitleFormat::SortOnly,
        );
        let (_, ak10_s) = resolve_series_kfx_metadata(
            "Akira Vol. 10",
            "Akira Vol. 10",
            "Akira",
            "10",
            SeriesTitleFormat::SortOnly,
        );
        assert!(ak2_s < ak10_s);

        // Title equal to series name (e.g. after AniList lookup)
        let (eq_pre, _) =
            resolve_series_kfx_metadata("Akira", "", "Akira", "3", SeriesTitleFormat::PrefixSeries);
        assert_eq!(eq_pre, "Akira 03");
        let (eq_suf, _) =
            resolve_series_kfx_metadata("Akira", "", "Akira", "3", SeriesTitleFormat::SuffixSeries);
        assert_eq!(eq_suf, "Akira #3");

        // Title starting with "Series: Subtitle"
        let (sub_pre, _) = resolve_series_kfx_metadata(
            "Mistborn: The Final Empire",
            "",
            "Mistborn",
            "1",
            SeriesTitleFormat::PrefixSeries,
        );
        assert_eq!(sub_pre, "Mistborn 01 - The Final Empire");
        let (sub_suf, _) = resolve_series_kfx_metadata(
            "Mistborn: The Final Empire",
            "",
            "Mistborn",
            "1",
            SeriesTitleFormat::SuffixSeries,
        );
        assert_eq!(sub_suf, "Mistborn: The Final Empire (#1)");

        // Phrase title starting with series name (no delimiter) avoids repeating series name
        let (hp_pre, _) = resolve_series_kfx_metadata(
            "Harry Potter and the Chamber of Secrets",
            "",
            "Harry Potter",
            "2",
            SeriesTitleFormat::PrefixSeries,
        );
        assert_eq!(hp_pre, "Harry Potter and the Chamber of Secrets (#2)");

        // Already-suffixed title must not double-suffix
        let (dup_suf, _) = resolve_series_kfx_metadata(
            "The Way of Kings (The Stormlight Archive #1)",
            "",
            "The Stormlight Archive",
            "1",
            SeriesTitleFormat::SuffixSeries,
        );
        assert_eq!(dup_suf, "The Way of Kings (The Stormlight Archive #1)");

        // Unnumbered series entry
        let (un_pre, un_s) = resolve_series_kfx_metadata(
            "Dawnshard",
            "",
            "The Stormlight Archive",
            "",
            SeriesTitleFormat::PrefixSeries,
        );
        assert_eq!(un_pre, "The Stormlight Archive - Dawnshard");
        assert_eq!(
            un_s.as_deref(),
            Some("Stormlight Archive, The 9999.00 - Dawnshard")
        );
    }

    #[test]
    fn parses_parenthetical_bracket_and_multi_segment_series_filenames() {
        let cases = [
            (
                "The Way of Kings (The Stormlight Archive, Book 1)",
                "The Way of Kings",
                "",
                "The Stormlight Archive",
                "1",
            ),
            (
                "Words of Radiance (The Stormlight Archive #2)",
                "Words of Radiance",
                "",
                "The Stormlight Archive",
                "2",
            ),
            (
                "Edgedancer (The Stormlight Archive #2.5)",
                "Edgedancer",
                "",
                "The Stormlight Archive",
                "2.5",
            ),
            (
                "Brandon Sanderson - Oathbringer (The Stormlight Archive, Book 3) [Retail]",
                "Oathbringer",
                "Brandon Sanderson",
                "The Stormlight Archive",
                "3",
            ),
            (
                "The Final Empire [Mistborn 01] (2006)",
                "The Final Empire",
                "",
                "Mistborn",
                "1",
            ),
            (
                "Dune Chronicles - 02 - Dune Messiah",
                "Dune Messiah",
                "",
                "Dune Chronicles",
                "2",
            ),
            (
                "Frank Herbert - Dune Chronicles - Book 3 - Children of Dune",
                "Children of Dune",
                "Frank Herbert",
                "Dune Chronicles",
                "3",
            ),
            (
                "Mistborn 01 - The Final Empire",
                "The Final Empire",
                "",
                "Mistborn",
                "1",
            ),
            (
                "The Way of Kings (Book One of The Stormlight Archive)",
                "The Way of Kings",
                "",
                "The Stormlight Archive",
                "1",
            ),
        ];
        for (raw, exp_title, exp_author, exp_series, exp_idx) in cases {
            let parsed = parse_filename_metadata(raw);
            assert_eq!(parsed.title, exp_title, "title for {raw}");
            assert_eq!(parsed.author, exp_author, "author for {raw}");
            assert_eq!(parsed.series, exp_series, "series for {raw}");
            assert_eq!(parsed.series_index, exp_idx, "index for {raw}");
        }

        assert_eq!(
            extract_series_from_text("The Way of Kings: Book One of the Stormlight Archive"),
            Some(("the Stormlight Archive".into(), "1".into()))
        );
        assert_eq!(
            extract_series_from_text("The Stormlight Archive: Book 1"),
            Some(("The Stormlight Archive".into(), "1".into()))
        );
        assert_eq!(extract_series_from_text("Fahrenheit 451"), None);
        assert_eq!(extract_series_from_text("1984"), None);
    }

    #[test]
    fn sidecar_merge_drops_stale_epub3_collection_tags() {
        let existing = r##"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Book</dc:title>
    <meta property="belongs-to-collection" id="c1">Old Series</meta>
    <meta refines="#c1" property="collection-type">series</meta>
    <meta refines="#c1" property="group-position">2</meta>
    <meta name="calibre:rating" content="8"/>
  </metadata>
</package>"##;
        let cleared = SidecarMetadata {
            title: "Book".into(),
            ..Default::default()
        };
        let merged = build_metadata_opf_merging(&cleared, Some(existing));
        assert!(!merged.contains("belongs-to-collection"), "{merged}");
        assert!(!merged.contains("group-position"), "{merged}");
        assert!(!merged.contains("collection-type"), "{merged}");
        assert!(merged.contains("calibre:rating"), "{merged}");
    }

    #[test]
    fn broad_manga_volume_matching_prefers_english_isbn_and_rejects_omnibus() {
        assert_eq!(
            normalize_volume_lookup_query("Fullmetal Alchemist Vol. 1"),
            ("Fullmetal Alchemist 1".to_owned(), Some("1".to_owned()))
        );
        assert!(text_matches_exact_volume("鋼の錬金術師 1", "1"));
        assert!(text_matches_exact_volume(
            "Fullmetal Alchemist, Vol. 1",
            "1"
        ));
        assert!(!text_matches_exact_volume("Fullmetal Alchemist 1-3", "1"));
        assert!(!text_matches_exact_volume(
            "Fullmetal Alchemist Vol. 10",
            "1"
        ));

        let isbns = vec!["9784757506206".to_owned(), "9781421519777".to_owned()];
        assert_eq!(pick_best_isbn(&isbns).as_deref(), Some("9781421519777"));
    }
}
