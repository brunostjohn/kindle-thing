//! Series and volume-index extraction from titles, subtitles, and bracketed tags.

use crate::series::normalize_series_index;
use regex::Regex;
use std::sync::OnceLock;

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

pub(crate) fn extract_series_and_index(
    segment: &str,
    allow_bare_number: bool,
) -> Option<(String, String)> {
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

pub(crate) fn extract_series_from_tag(tag: &str) -> Option<(String, String)> {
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
