use serde::Deserialize;
use std::time::Duration;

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
        "/gp/product/",
        "/gp/aw/d/",
        "/exec/obidos/asin/",
        "/o/asin/",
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

#[derive(Deserialize)]
struct OlSearchDoc {
    #[serde(default)]
    key: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    author_name: Vec<String>,
    #[serde(default)]
    isbn: Vec<String>,
    #[serde(default)]
    id_amazon: Vec<String>,
}

#[derive(Deserialize)]
struct OlEditionsResponse {
    #[serde(default)]
    entries: Vec<OlEditionEntry>,
}

#[derive(Deserialize)]
struct OlEditionEntry {
    #[serde(default)]
    physical_format: Option<String>,
    #[serde(default)]
    publishers: Vec<String>,
    #[serde(default)]
    identifiers: Option<OlEditionIdentifiers>,
    #[serde(default)]
    isbn_13: Vec<String>,
    #[serde(default)]
    isbn_10: Vec<String>,
}

#[derive(Deserialize)]
struct OlEditionIdentifiers {
    #[serde(default)]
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
    let mut fallback_10 = None;
    for raw in raw_isbns {
        if let Some(norm) = normalize_isbn(raw) {
            if norm.len() == 13 {
                return Some(norm);
            }
            if fallback_10.is_none() {
                fallback_10 = Some(norm);
            }
        }
    }
    fallback_10
}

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

fn normalize_tokens(s: &str) -> Vec<String> {
    s.to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .map(str::to_owned)
        .collect()
}

fn token_overlap_score(expected: &str, candidate: &str) -> f32 {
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
    let primary_author = query_author.split(';').next().unwrap_or("").trim();
    let mut best: Option<(f32, &'a OlSearchDoc)> = None;

    for doc in docs {
        let title_score = token_overlap_score(query_title, &doc.title);
        if title_score < 0.65 {
            continue;
        }
        let author_bonus = if primary_author.is_empty() {
            0.0
        } else {
            let best_author = doc
                .author_name
                .iter()
                .map(|a| token_overlap_score(primary_author, a))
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

fn resolve_work_editions(
    agent: &ureq::Agent,
    base_url: &str,
    work_key: &str,
    search_amazon_ids: &[String],
) -> (Option<String>, Option<String>) {
    if !work_key.starts_with("/works/") {
        return (None, None);
    }
    let has_candidate_b_asin = search_amazon_ids
        .iter()
        .any(|id| normalize_asin(id).is_some());
    let mut all_disqualified = Vec::new();
    let mut best_overall: Option<(EditionTier, String)> = None;
    let mut fallback_isbn = None;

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
        if fallback_isbn.is_none() {
            for e in &resp.entries {
                if let Some(isbn) =
                    pick_best_isbn(&e.isbn_13).or_else(|| pick_best_isbn(&e.isbn_10))
                {
                    fallback_isbn = Some(isbn);
                    break;
                }
            }
        }
        let (found_asin, disqualified) = pick_edition_kindle_asin(&resp.entries);
        all_disqualified.extend(disqualified);
        if let Some((tier, asin)) = found_asin
            && best_overall
                .as_ref()
                .is_none_or(|(b_tier, _)| tier > *b_tier)
        {
            best_overall = Some((tier, asin));
            if tier >= EditionTier::Ebook {
                break;
            }
        }
        if resp.entries.len() < limit {
            break;
        }
    }

    if let Some((_, asin)) = best_overall {
        return (Some(asin), fallback_isbn);
    }

    // Fallback: pick a B-ASIN from the work's aggregated `id_amazon` that wasn't
    // disqualified as audio or print during the editions scan.
    let fallback_asin = search_amazon_ids
        .iter()
        .filter_map(|raw| normalize_asin(raw))
        .find(|asin| !all_disqualified.contains(asin));

    (fallback_asin, fallback_isbn)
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
        let clean_title = clean_search_title(title);
        if clean_title.len() >= 2
            && let Ok(mut url) = url::Url::parse(&format!("{base}/search.json"))
        {
            let primary_author = author.split(';').next().unwrap_or("").trim();
            {
                let mut pairs = url.query_pairs_mut();
                pairs.append_pair("title", &clean_title);
                if !primary_author.is_empty() {
                    pairs.append_pair("author", primary_author);
                }
                pairs
                    .append_pair("fields", "key,title,author_name,isbn,id_amazon")
                    .append_pair("limit", "6");
            }
            if let Some(resp) = fetch_json::<OlSearchResponse>(&agent, url.as_str())
                && let Some(best) = pick_best_search_doc(&resp.docs, &clean_title, primary_author)
            {
                matched_doc = Some(OlSearchDoc {
                    key: best.key.clone(),
                    title: best.title.clone(),
                    author_name: best.author_name.clone(),
                    isbn: best.isbn.clone(),
                    id_amazon: best.id_amazon.clone(),
                });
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
                author_name: vec!["Andy Weir".into()],
                isbn: vec![],
                id_amazon: vec![],
            },
            OlSearchDoc {
                key: "/works/OL21745884W".into(),
                title: "Project Hail Mary".into(),
                author_name: vec!["Andy Weir".into()],
                isbn: vec!["9780593135204".into()],
                id_amazon: vec!["B08FHBV4ZX".into()],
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
}
