//! Book identifier (ASIN, ISBN) and Windows reserved filename helpers.

use crate::text::clean_search_title;

/// Returns true if `s` is a canonical 10-character Amazon Kindle `B0...` ASIN
/// (e.g. `B00B7NPRY8`). Print ISBN-10 values and synthetic non-`B0` identifiers
/// (such as `B9KT...`) are intentionally rejected because modern MTP Kindles
/// ignore embedded covers for `EBOK` books and show blank covers unless the ASIN
/// is a real Amazon `B0...` Kindle Store identifier.
pub fn is_kindle_asin(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 10
        && bytes[0] == b'B'
        && bytes[1] == b'0'
        && bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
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
        if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
            continue;
        }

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

pub fn strip_scheme_prefix<'a>(mut s: &'a str, prefixes: &[&str]) -> &'a str {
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

/// Returns `true` if `name` matches a Windows reserved device name (e.g. `CON`, `NUL`, `COM1`, `LPT1.txt`).
pub fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end_matches([' ', '.']);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}
