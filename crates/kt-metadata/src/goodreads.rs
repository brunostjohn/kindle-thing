//! Language-aware Goodreads KindleLink ASIN lookup.
//!
//! Open Library misses most modern manga, light novels, and recent Kindle releases. Goodreads
//! search pages embed structured Apollo/RSC book JSON (`"__typename":"Book"`) containing
//! Amazon `primaryAffiliateLink` Kindle `B0…` ASINs along with title, author, and rating counts.
//!
//! This module extracts complete balanced JSON book objects (never cross-object regexes), rejects
//! study guides / summaries / box sets, enforces strict volume matching, and guards against
//! foreign-language edition mismatches (e.g. Spanish *Cómo ganar…* for an English book, or
//! German/French translations for a Polish book).

use crate::{
    identifiers::{clean_search_title, extract_asin_from_url, normalize_asin},
    matching::{
        normalize_author_for_search, normalize_volume_lookup_query, text_matches_exact_volume,
        token_overlap_score,
    },
    open_library::AsinLookupMatch,
    series::normalize_series_index,
};
use serde_json::Value;
use std::io::Read as _;

pub const GOODREADS_BASE: &str = "https://www.goodreads.com";

const MAX_GOODREADS_HTML_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug)]
struct GoodreadsBookRecord {
    title: String,
    author: String,
    asin: String,
    ratings_count: u64,
}

fn is_junk_companion_title(title_lower: &str, query_lower: &str) -> bool {
    const JUNK_MARKERS: &[&str] = &[
        "summary of",
        "summary:",
        "study guide",
        "workbook",
        "key takeaways",
        "book summary",
        "extended summary",
        "quick read",
        "trivia",
        "coloring book",
    ];
    for marker in JUNK_MARKERS {
        if title_lower.contains(marker) && !query_lower.contains(marker) {
            return true;
        }
    }
    false
}

fn is_bundle_title(title_lower: &str, query_lower: &str) -> bool {
    const BUNDLE_MARKERS: &[&str] = &[
        "box set",
        "boxed set",
        "3-in-1",
        "2-in-1",
        "omnibus",
        "complete series",
        "complete collection",
        "volumes 1-",
        "vols. 1-",
    ];
    for marker in BUNDLE_MARKERS {
        if title_lower.contains(marker) && !query_lower.contains(marker) {
            return true;
        }
    }
    false
}

/// Detect obvious foreign-language edition titles so an English book never picks a Spanish/French/
/// German edition ASIN, and a Polish/non-English book never silently picks a mismatched translation.
pub(crate) fn title_has_language_mismatch(
    candidate_title: &str,
    expected_lang: &str,
    query_title: &str,
) -> bool {
    let lang = expected_lang.trim().to_ascii_lowercase();
    let cand_lower = candidate_title.to_ascii_lowercase();
    let query_lower = query_title.to_ascii_lowercase();

    // Detect non-Latin scripts (CJK / Cyrillic / Arabic / Korean) when querying a Latin title
    let query_has_cjk = query_title.chars().any(is_cjk_or_kana);
    let cand_has_cjk = candidate_title.chars().any(is_cjk_or_kana);
    if !query_has_cjk && cand_has_cjk && !lang.starts_with("ja") && !lang.starts_with("zh") {
        return true;
    }

    let is_english_expected = lang.starts_with("en") || (lang.is_empty() && query_title.is_ascii());
    if is_english_expected {
        // Foreign language edition cues commonly found in Goodreads / Amazon international titles
        const NON_EN_CUES: &[&str] = &[
            "edición",
            "edicion",
            "español",
            "cómo ",
            "como ganar",
            "traducción",
            "traduction",
            "édition",
            "tome ",
            "livre ",
            "band ",
            "ausgabe",
            "deutsche",
            "german edition",
            "spanish edition",
            "french edition",
            "italian edition",
            "portuguese edition",
            "polish edition",
            "edizione",
            "edição",
            "wydanie",
        ];
        for cue in NON_EN_CUES {
            if cand_lower.contains(cue) && !query_lower.contains(cue) {
                return true;
            }
        }
    } else if lang.starts_with("pl") {
        // Polish books should not accept German, French, Spanish, or English translated editions
        // as if they were Polish covers.
        const NON_PL_CUES: &[&str] = &[
            "der letzte",
            "die zeit",
            "feuertaufe",
            "le temps",
            "dernier voeu",
            "traduction",
            "livre ",
            "tome ",
            "edición",
            "spanish edition",
            "german edition",
            "french edition",
            "english edition",
        ];
        for cue in NON_PL_CUES {
            if cand_lower.contains(cue) {
                return true;
            }
        }
    }
    false
}

fn is_cjk_or_kana(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3040..=0x30FF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0x0400..=0x04FF
    )
}

/// Extract balanced JSON object slices containing `"__typename":"Book"` from a decoded JSON/HTML
/// payload string and parse out title, primary author, Kindle `B0…` ASIN, and rating count.
fn extract_books_from_text(text: &str, out: &mut Vec<GoodreadsBookRecord>) {
    let marker = r#""__typename":"Book""#;
    let bytes = text.as_bytes();
    let mut search_from = 0usize;

    while let Some(rel) = text[search_from..].find(marker) {
        let hit = search_from + rel;
        search_from = hit + marker.len();

        // Walk backward to the opening `{` of this JSON object (bounded to avoid O(n^2)).
        let back_limit = hit.saturating_sub(256);
        let Some(open_brace) = bytes[back_limit..hit].iter().rposition(|&b| b == b'{') else {
            continue;
        };
        let obj_start = back_limit + open_brace;

        // Walk forward with balanced brace & JSON string tracking to locate the matching `}`.
        let mut depth = 0i32;
        let mut in_str = false;
        let mut escaped = false;
        let mut obj_end = None;
        let scan_end = (obj_start + 16_384).min(bytes.len());
        for (i, &b) in bytes[obj_start..scan_end].iter().enumerate() {
            if in_str {
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    in_str = false;
                }
                continue;
            }
            match b {
                b'"' => in_str = true,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        obj_end = Some(obj_start + i + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = obj_end else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&text[obj_start..end]) else {
            continue;
        };

        let title = val
            .get("titleComplete")
            .or_else(|| val.get("title"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if title.is_empty() {
            continue;
        }

        // Locate Kindle ASIN in `primaryAffiliateLink`, `links`, or `details.asin`.
        let asin = extract_asin_from_book_value(&val);
        let Some(asin) = asin else {
            continue;
        };

        let author = val
            .get("primaryContributorEdge")
            .and_then(|e| e.get("node"))
            .and_then(|n| n.get("name"))
            .and_then(Value::as_str)
            .or_else(|| val.get("author").and_then(Value::as_str))
            .unwrap_or("")
            .trim()
            .to_owned();

        let ratings_count = val
            .get("stats")
            .and_then(|s| s.get("ratingsCount"))
            .and_then(Value::as_u64)
            .unwrap_or(0);

        out.push(GoodreadsBookRecord {
            title,
            author,
            asin,
            ratings_count,
        });
    }
}

fn extract_asin_from_book_value(val: &Value) -> Option<String> {
    // 1. Direct `details.asin`
    if let Some(a) = val
        .get("details")
        .and_then(|d| d.get("asin"))
        .and_then(Value::as_str)
        .and_then(normalize_asin)
    {
        return Some(a);
    }
    // 2. `links.primaryAffiliateLink.url` or `primaryAffiliateLink.url`
    for path in [
        val.get("links").and_then(|l| l.get("primaryAffiliateLink")),
        val.get("primaryAffiliateLink"),
    ] {
        if let Some(url) = path.and_then(|p| p.get("url")).and_then(Value::as_str)
            && let Some(a) = extract_asin_from_url(url)
        {
            return Some(a);
        }
    }
    // 3. Scan secondary affiliate links inside this single book object
    if let Some(arr) = val
        .get("links")
        .and_then(|l| l.get("secondaryAffiliateLinks"))
        .and_then(Value::as_array)
    {
        for link in arr {
            if let Some(url) = link.get("url").and_then(Value::as_str)
                && let Some(a) = extract_asin_from_url(url)
            {
                return Some(a);
            }
        }
    }
    None
}

/// Extract all `Book` records from a Goodreads HTML page (handling Next.js `self.__next_f.push`
/// escaped string chunks as well as unescaped embedded JSON payloads).
fn parse_goodreads_search_html(html: &str) -> Vec<GoodreadsBookRecord> {
    let mut records = Vec::new();
    // Direct unescaped JSON (e.g. `__NEXT_DATA__` or tests)
    extract_books_from_text(html, &mut records);

    // Escaped `self.__next_f.push([1,"..."])` string chunks
    let push_marker = "self.__next_f.push([";
    let bytes = html.as_bytes();
    let mut cursor = 0usize;
    while let Some(rel) = html[cursor..].find(push_marker) {
        let start = cursor + rel + push_marker.len();
        cursor = start;
        // Find the first string literal inside the array argument
        let Some(q_rel) = html[start..(start + 16).min(html.len())].find('"') else {
            continue;
        };
        let str_start = start + q_rel;
        let mut escaped = false;
        let mut str_end = None;
        for (i, &b) in bytes[str_start + 1..].iter().enumerate() {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                str_end = Some(str_start + 1 + i + 1);
                break;
            }
        }
        let Some(end) = str_end else {
            break;
        };
        cursor = end;
        if let Ok(decoded) = serde_json::from_str::<String>(&html[str_start..end])
            && decoded.contains(r#""__typename":"Book""#)
        {
            extract_books_from_text(&decoded, &mut records);
        }
    }
    records
}

/// Search Goodreads for a verified Kindle `B0…` ASIN with volume, author, and language guards.
pub fn lookup_goodreads_kindle_asin_with_base(
    agent: &ureq::Agent,
    base_url: &str,
    title: &str,
    author: &str,
    series: &str,
    series_index: &str,
    language: &str,
) -> AsinLookupMatch {
    let mut out = AsinLookupMatch {
        source: "Goodreads".to_owned(),
        ..Default::default()
    };

    let clean_title = clean_search_title(title);
    let norm_author = normalize_author_for_search(author);
    let raw_author = author.split(';').next().unwrap_or("").trim();
    let (norm_vol_query, title_vol) = normalize_volume_lookup_query(&clean_title);
    let norm_idx = normalize_series_index(series_index);
    let expected_vol: Option<String> =
        if !norm_idx.is_empty() && norm_idx.as_bytes().iter().all(u8::is_ascii_digit) {
            Some(norm_idx)
        } else {
            title_vol
        };
    out.volume_expected = expected_vol.clone();

    let clean_series = series.trim();
    let mut query_str = if !clean_series.is_empty()
        && let Some(ref vol) = expected_vol
    {
        format!("{clean_series} Vol. {vol}")
    } else if !clean_title.is_empty() {
        clean_title.clone()
    } else {
        return out;
    };
    if !norm_author.is_empty()
        && !query_str
            .to_ascii_lowercase()
            .contains(&norm_author.to_ascii_lowercase())
    {
        query_str.push(' ');
        query_str.push_str(&norm_author);
    }

    let Ok(mut url) = url::Url::parse(&format!("{}/search", base_url.trim_end_matches('/'))) else {
        return out;
    };
    url.query_pairs_mut().append_pair("q", &query_str);

    let Ok(resp) = agent
        .get(url.as_str())
        .header("Accept", "text/html,application/xhtml+xml")
        .header("Accept-Language", "en-US,en;q=0.9")
        .call()
    else {
        return out;
    };
    let mut html = String::new();
    let _ = resp
        .into_body()
        .into_reader()
        .take(MAX_GOODREADS_HTML_BYTES)
        .read_to_string(&mut html);
    if html.is_empty() {
        return out;
    }

    let records = parse_goodreads_search_html(&html);
    if records.is_empty() {
        return out;
    }

    let query_lower = clean_title.to_ascii_lowercase();
    let mut title_variants = Vec::new();
    if !clean_title.is_empty() {
        title_variants.push(clean_title.clone());
    }
    if !norm_vol_query.is_empty() {
        title_variants.push(norm_vol_query);
    }
    if !clean_series.is_empty()
        && let Some(ref vol) = expected_vol
    {
        title_variants.push(format!("{clean_series} Vol. {vol}"));
        title_variants.push(format!("{clean_series} {vol}"));
    }
    if let Some((head, _)) = clean_title.split_once(':') {
        let head = head.trim();
        if head.len() >= 3 {
            title_variants.push(head.to_owned());
        }
    }

    // Score every parsed book record and pick the highest-ranked match.
    let mut best: Option<(f64, bool, f32, Option<f32>, bool, GoodreadsBookRecord)> = None;
    for rec in records {
        let rec_lower = rec.title.to_ascii_lowercase();
        if is_junk_companion_title(&rec_lower, &query_lower)
            || is_bundle_title(&rec_lower, &query_lower)
        {
            continue;
        }
        let vol_ok = match expected_vol.as_deref() {
            None => true,
            Some(vol) => text_matches_exact_volume(&rec.title, vol),
        };
        if expected_vol.is_some() && !vol_ok {
            continue;
        }

        let (norm_rec, _) = normalize_volume_lookup_query(&rec.title);
        let mut t_score = 0.0f32;
        for qv in &title_variants {
            t_score = t_score
                .max(token_overlap_score(qv, &rec.title))
                .max(token_overlap_score(qv, &norm_rec));
            if let Some((head, _)) = rec.title.split_once(':') {
                t_score = t_score.max(token_overlap_score(qv, head.trim()));
            }
        }
        if t_score < 0.50 {
            continue;
        }

        let a_score = if !norm_author.is_empty() || !raw_author.is_empty() {
            if rec.author.is_empty() {
                None
            } else {
                let rec_a_norm = normalize_author_for_search(&rec.author);
                let mut s = 0.0f32;
                for qa in [norm_author.as_str(), raw_author] {
                    if !qa.is_empty() {
                        s = s
                            .max(token_overlap_score(qa, &rec.author))
                            .max(token_overlap_score(qa, &rec_a_norm));
                    }
                }
                if s < 0.40 {
                    continue;
                }
                Some(s)
            }
        } else {
            None
        };

        let lang_mismatch = title_has_language_mismatch(&rec.title, language, &clean_title);
        // Strong penalty for language mismatch so native-language editions always beat translations
        let lang_penalty = if lang_mismatch { -0.60 } else { 0.0 };
        let pop_bonus = ((rec.ratings_count as f64 + 1.0).log10() * 0.03).min(0.18);
        let rank =
            (t_score as f64) + (a_score.unwrap_or(0.6) as f64) * 0.35 + pop_bonus + lang_penalty;

        if best.as_ref().is_none_or(|b| rank > b.0) {
            best = Some((rank, lang_mismatch, t_score, a_score, vol_ok, rec));
        }
    }

    if let Some((_, lang_mismatch, t_score, a_score, vol_ok, rec)) = best {
        out.asin = Some(rec.asin);
        out.matched_title = rec.title;
        out.matched_author = rec.author;
        out.title_score = t_score;
        out.author_score = a_score;
        out.volume_matched = vol_ok;
        out.edition_verified = true;
        out.is_kindle_edition = true;
        out.language_mismatch = lang_mismatch;
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::build_search_agent;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn extracts_rsc_book_records_filtering_summaries_and_foreign_editions() {
        let payload = concat!(
            r#"[{"__typename":"Book","titleComplete":"Summary of How to Win Friends and Influence People","primaryContributorEdge":{"node":{"name":"Quick Read"}},"links":{"primaryAffiliateLink":{"url":"https://www.amazon.com/gp/product/B099999999"}},"stats":{"ratingsCount":50}},"#,
            r#"{"__typename":"Book","titleComplete":"Cómo ganar amigos e influir sobre las personas (Edición española)","primaryContributorEdge":{"node":{"name":"Dale Carnegie"}},"links":{"primaryAffiliateLink":{"url":"https://www.amazon.com/gp/product/B00EAXXNGG"}},"stats":{"ratingsCount":9000}},"#,
            r#"{"__typename":"Book","titleComplete":"How to Win Friends and Influence People","primaryContributorEdge":{"node":{"name":"Dale Carnegie"}},"links":{"primaryAffiliateLink":{"url":"https://www.amazon.com/gp/product/B003WEAI4E"}},"stats":{"ratingsCount":500000}}]"#,
        );
        let escaped = serde_json::to_string(payload).unwrap();
        let html = format!("<html><script>self.__next_f.push([1,{escaped}])</script></html>");

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut req = [0u8; 2048];
                let _ = s.read(&mut req);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    html.len(),
                    html
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });

        let agent = build_search_agent();
        let matched = lookup_goodreads_kindle_asin_with_base(
            &agent,
            &format!("http://{addr}"),
            "How to Win Friends and Influence People",
            "Dale Carnegie",
            "",
            "",
            "en",
        );
        assert_eq!(matched.asin.as_deref(), Some("B003WEAI4E"));
        assert!(!matched.language_mismatch);
        assert!(matched.is_kindle_edition);
    }

    #[test]
    fn flags_spanish_edition_when_only_spanish_exists_for_english_query() {
        assert!(title_has_language_mismatch(
            "Cómo ganar amigos e influir sobre las personas",
            "en",
            "How to Win Friends and Influence People"
        ));
        assert!(title_has_language_mismatch(
            "Der letzte Wunsch: The Witcher",
            "pl",
            "Ostatnie życzenie"
        ));
        assert!(!title_has_language_mismatch(
            "Blue Exorcist, Vol. 12",
            "en",
            "Blue Exorcist, Vol. 12"
        ));
    }
}
