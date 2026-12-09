//! Token matching, query normalization, and shared provider text-cleaning helpers.

use crate::{
    filename_parser::parse_filename_metadata,
    identifiers::{clean_search_title, normalize_isbn},
};
use kt_core::text::collapse_whitespace;
use regex::Regex;
use std::{
    collections::{HashMap, HashSet},
    sync::OnceLock,
};

pub fn normalize_tokens(s: &str) -> Vec<String> {
    s.to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn token_overlap_score(expected: &str, candidate: &str) -> f32 {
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

/// Normalize a title like `"Fullmetal Alchemist Vol. 1"` or `"Blue Exorcist v03"` into
/// `("Fullmetal Alchemist 1", Some("1"))` for Open Library's broad `q=` search.
pub fn normalize_volume_lookup_query(title: &str) -> (String, Option<String>) {
    static VOL_RE: OnceLock<Regex> = OnceLock::new();
    let re = VOL_RE.get_or_init(|| {
        Regex::new(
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
        let raw = if suffix.is_empty() {
            format!("{prefix} {vol}")
        } else {
            format!("{prefix} {vol} {suffix}")
        };
        return (collapse_whitespace(&raw), Some(vol));
    }
    (title.trim().to_owned(), None)
}

pub fn text_matches_exact_volume(text: &str, vol: &str) -> bool {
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

/// Convert `"Last, First"` author metadata (common in Calibre / Kindle Create / manga) into
/// `"First Last"` for higher-precision Open Library queries and token matching.
pub fn normalize_author_for_search(raw: &str) -> String {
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
/// 1. Core book title extracted by `parse_filename_metadata`
///    (e.g. `"Stormlight Archive 01 - The Way of Kings"` -> `"The Way of Kings"`),
/// 2. Parenthetical/bracket-cleaned title (`clean_search_title`),
/// 3. Subtitle-stripped title (before `:` or ` - ` when leading part is at least 3 chars).
pub(crate) fn build_search_title_variants(raw_title: &str) -> Vec<String> {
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

pub(crate) fn pick_best_isbn(raw_isbns: &[String]) -> Option<String> {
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

pub(crate) fn strip_html_and_collapse(raw: &str) -> String {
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
    collapse_whitespace(&decoded)
}

pub(crate) fn normalize_language_code(raw: &str) -> String {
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

pub(crate) fn combine_title_and_subtitle(title: &str, subtitle: Option<&str>) -> String {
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

pub(crate) fn pick_localized_map_value(
    map: &HashMap<String, String>,
    preferred_keys: &[&str],
) -> String {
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

pub(crate) fn collect_unique_tags<I, S>(iter: I, max_count: usize) -> Vec<String>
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
