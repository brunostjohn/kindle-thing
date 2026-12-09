//! Z-Library EAPI JSON book parsing, MARC description cleanup, and series/volume normalization.

use super::types::ZlibBook;
use kt_core::{
    fs_util::human_bytes,
    text::{absolutize_url, collapse_whitespace},
};
use kt_metadata::{
    extract_isbn_from_text, normalize_asin, normalize_isbn, parse_filename_metadata,
};
use std::{collections::HashSet, sync::OnceLock};

pub(super) fn parse_eapi_book(domain: &str, val: &serde_json::Value) -> Option<ZlibBook> {
    let title = json_scalar_string(val.get("title"))?.trim().to_owned();
    if title.is_empty() {
        return None;
    }

    let id = json_scalar_string(val.get("id")).unwrap_or_default();
    let hash = json_scalar_string(val.get("hash")).unwrap_or_default();
    let mut author = json_scalar_string(val.get("author"))
        .unwrap_or_default()
        .trim()
        .to_owned();
    if author.eq_ignore_ascii_case(&title)
        || author.eq_ignore_ascii_case("unknown")
        || author.eq_ignore_ascii_case("unknown author")
    {
        author.clear();
    }
    let mut series = json_scalar_string(val.get("series")).unwrap_or_default();
    let mut volume = json_scalar_string(val.get("volume")).unwrap_or_default();
    if series.is_empty() {
        let parsed = parse_filename_metadata(&title);
        if !parsed.series.is_empty() {
            series = parsed.series;
            if volume.is_empty() {
                volume = parsed.series_index;
            }
        }
    }
    let year = json_scalar_string(val.get("year"))
        .filter(|y| y != "0")
        .unwrap_or_default();
    let edition = json_scalar_string(val.get("edition")).unwrap_or_default();
    let publisher = json_scalar_string(val.get("publisher")).unwrap_or_default();
    let language = json_scalar_string(val.get("language")).unwrap_or_default();
    let pages = json_u32(val.get("pages")).filter(|&p| p > 0);
    let extension = json_scalar_string(val.get("extension"))
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let filesize_bytes = val
        .get("filesize")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        })
        .unwrap_or(0);
    let filesize_label = json_scalar_string(val.get("filesizeString"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if filesize_bytes > 0 {
                human_bytes(filesize_bytes)
            } else {
                String::new()
            }
        });

    let cover_url = json_scalar_string(val.get("cover"))
        .map(|u| u.trim().to_owned())
        .filter(|u| {
            let lower = u.to_ascii_lowercase();
            !u.is_empty()
                && !lower.contains("cover-not-exists")
                && !lower.contains("no-cover")
                && !lower.contains("nocover")
        })
        .map(|u| absolutize_url(domain, &u));

    let raw_desc = json_scalar_string(val.get("description")).unwrap_or_default();
    let description = clean_zlib_description(&raw_desc);

    let (isbn, asin) = extract_identifiers(val);
    let categories = extract_categories(val.get("categories").or_else(|| val.get("category")));

    let rating = json_scalar_string(val.get("interestScore"))
        .filter(|s| s != "0" && s != "0.0")
        .unwrap_or_default();
    let quality = json_scalar_string(val.get("qualityScore"))
        .filter(|s| s != "0" && s != "0.0")
        .unwrap_or_default();
    let dl_path = json_scalar_string(val.get("dl")).unwrap_or_default();
    let href = json_scalar_string(val.get("href"))
        .map(|h| absolutize_url(domain, &h))
        .unwrap_or_default();

    Some(ZlibBook {
        id,
        hash,
        title,
        author,
        series,
        volume,
        year,
        edition,
        publisher,
        isbn,
        asin,
        language,
        pages,
        cover_url,
        extension,
        filesize_bytes,
        filesize_label,
        description,
        categories,
        rating,
        quality,
        dl_path,
        href,
    })
}

fn extract_identifiers(val: &serde_json::Value) -> (String, String) {
    let mut isbn13: Option<String> = None;
    let mut isbn10: Option<String> = None;
    let mut asin: Option<String> = None;

    for key in ["isbn13", "isbn10", "identifier", "isbn"] {
        let Some(raw) = json_scalar_string(val.get(key)) else {
            continue;
        };
        for token in raw.split([',', ';', '|', '\n']) {
            let trimmed = token.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(norm) = normalize_isbn(trimmed) {
                if norm.len() == 13 && isbn13.is_none() {
                    isbn13 = Some(norm);
                } else if norm.len() == 10 && isbn10.is_none() {
                    isbn10 = Some(norm);
                }
            } else if asin.is_none()
                && let Some(a) = normalize_asin(trimmed)
            {
                asin = Some(a);
            }
        }
        if isbn13.is_none()
            && isbn10.is_none()
            && let Some(found) = extract_isbn_from_text(&raw)
        {
            if found.len() == 13 {
                isbn13 = Some(found);
            } else {
                isbn10 = Some(found);
            }
        }
    }

    (
        isbn13.or(isbn10).unwrap_or_default(),
        asin.unwrap_or_default(),
    )
}

fn extract_categories(val: Option<&serde_json::Value>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    fn push_cat(s: &str, out: &mut Vec<String>, seen: &mut HashSet<String>) {
        for part in s.split(['-', ',', ';']) {
            let clean = part.trim();
            if clean.len() >= 2
                && clean.len() <= 48
                && !clean.eq_ignore_ascii_case("other")
                && seen.insert(clean.to_ascii_lowercase())
            {
                out.push(clean.to_owned());
            }
        }
    }
    match val {
        Some(serde_json::Value::String(s)) => push_cat(s, &mut out, &mut seen),
        Some(serde_json::Value::Array(arr)) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    push_cat(s, &mut out, &mut seen);
                } else if let Some(obj) = item.as_object() {
                    for k in ["name", "title"] {
                        if let Some(s) = obj.get(k).and_then(serde_json::Value::as_str) {
                            push_cat(s, &mut out, &mut seen);
                        }
                    }
                }
            }
        }
        Some(serde_json::Value::Object(map)) => {
            for v in map.values() {
                if let Some(s) = v.as_str() {
                    push_cat(s, &mut out, &mut seen);
                }
            }
        }
        _ => {}
    }
    out.truncate(6);
    out
}

pub(super) fn json_scalar_string(val: Option<&serde_json::Value>) -> Option<String> {
    match val? {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

pub(super) fn json_u32(val: Option<&serde_json::Value>) -> Option<u32> {
    match val? {
        serde_json::Value::Number(n) => n.as_u64().and_then(|v| u32::try_from(v).ok()),
        serde_json::Value::String(s) => s.trim().parse::<u32>().ok(),
        _ => None,
    }
}

fn strip_basic_html(raw: &str) -> String {
    if !raw.contains('<') && !raw.contains('&') {
        return collapse_whitespace(raw);
    }
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    let mut tag_buf = String::new();
    for ch in raw.chars() {
        match ch {
            '<' => {
                in_tag = true;
                tag_buf.clear();
            }
            '>' if in_tag => {
                in_tag = false;
                let tag_name = tag_buf
                    .trim_start_matches('/')
                    .split(|c: char| c.is_whitespace() || c == '/')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(
                    tag_name.as_str(),
                    "p" | "br"
                        | "div"
                        | "li"
                        | "tr"
                        | "td"
                        | "th"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                        | "blockquote"
                        | "hr"
                        | "section"
                        | "article"
                        | "ul"
                        | "ol"
                ) && !out.ends_with(' ')
                    && !out.is_empty()
                {
                    out.push(' ');
                }
            }
            _ if in_tag => {
                if tag_buf.len() < 24 {
                    tag_buf.push(ch);
                }
            }
            _ => out.push(ch),
        }
    }
    let decoded = out
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&mdash;", "—")
        .replace("&ndash;", "–")
        .replace("&hellip;", "…");
    collapse_whitespace(&decoded)
}

/// Clean a Z-Library description: decode HTML, unescape double-escaped JSON/database quotes
/// (`\"`, `\'`, `\n`, `\t`), and strip MARC/WorldCat physical library collation prefixes such as
/// `"195 p. : 19 cm, "` or `"1 v. (unpaged) : 20 cm"`.
pub(super) fn clean_zlib_description(raw: &str) -> String {
    let stripped = strip_basic_html(raw);
    if stripped.is_empty() {
        return String::new();
    }
    let unescaped = unescape_backslash_sequences(&stripped);

    static MARC_PREFIX_RE: OnceLock<regex::Regex> = OnceLock::new();
    let marc_re = MARC_PREFIX_RE.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)^\s*(?:[ivxlcdm]+,\s*)?(?:\d+(?:\s*,\s*\[\d+\])?|\[\d+\])\s*(?:p\.|pages?|v\.|vol(?:s)?\.|volumes?)(?:\s*\([^)]{0,40}\))?(?:\s*[:;,]\s*(?:[^.;]{0,80}?))?(?:\s*[:;,]\s*)?\d+(?:\.\d+)?\s*(?:cm|mm|in)\.?(?:\s*[,;:.–—-]+\s*|\s*$)"#,
        )
        .expect("valid marc regex")
    });
    let mut cleaned = marc_re.replace(&unescaped, "").trim().to_owned();

    static MARC_SUFFIX_RE: OnceLock<regex::Regex> = OnceLock::new();
    let suffix_re = MARC_SUFFIX_RE.get_or_init(|| {
        regex::Regex::new(r#"(?i)\s*--+\s*(?:p\.\s*\[?\d+\]?\s*of\s*cover|back\s*cover|page\s*\d+\s*of\s*cover|cover|container|publisher(?:'s)?\s*description)\.?\s*$"#)
            .expect("valid marc suffix regex")
    });
    cleaned = suffix_re.replace(&cleaned, "").trim().to_owned();

    if cleaned.len() >= 2 && cleaned.starts_with('"') && cleaned.ends_with('"') {
        cleaned = cleaned[1..cleaned.len() - 1].trim().to_owned();
    }
    collapse_whitespace(&cleaned)
}

fn unescape_backslash_sequences(s: &str) -> String {
    if !s.contains('\\') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(&next) = chars.peek()
        {
            match next {
                '"' => {
                    chars.next();
                    out.push('"');
                    continue;
                }
                '\'' => {
                    chars.next();
                    out.push('\'');
                    continue;
                }
                'n' | 't' => {
                    chars.next();
                    out.push(' ');
                    continue;
                }
                'r' => {
                    chars.next();
                    continue;
                }
                '\\' => {
                    chars.next();
                    out.push('\\');
                    continue;
                }
                _ => {}
            }
        }
        out.push(ch);
    }
    out
}

pub(super) fn url_path_segment(raw: &str) -> String {
    url::form_urlencoded::byte_serialize(raw.trim().as_bytes()).collect()
}

pub(super) fn normalize_series_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut s = trimmed.to_owned();
    if let Some((head, tail)) = s.rsplit_once('#')
        && tail.trim().chars().all(|c| c.is_ascii_digit() || c == '.')
    {
        s = head.trim().to_owned();
    }
    s.trim_matches(|c: char| matches!(c, ',' | ';' | '-' | '–' | '—') || c.is_whitespace())
        .to_owned()
}

pub(super) fn normalize_book_volume(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let digits: String = trimmed
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if digits.is_empty() {
        return None;
    }
    let parsed: f64 = digits.parse().ok()?;
    if parsed.fract() == 0.0 {
        Some(format!("{}", parsed as i64))
    } else {
        Some(
            digits
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_owned(),
        )
    }
}

pub(super) fn canonical_alpha_key(raw: &str) -> String {
    let mapped: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect();
    collapse_whitespace(&mapped)
}
