//! Smart filename and scanlation parser for titles, authors, series, volume indices, and years.

mod series_extract;

pub use series_extract::extract_series_from_text;

use crate::series::{compute_author_sort, compute_sort_title, normalize_series_index};
use kt_core::text::collapse_whitespace;
use regex::Regex;
use series_extract::{extract_series_and_index, extract_series_from_tag};
use std::sync::OnceLock;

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

pub(crate) fn year_in_tag_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:^|[^0-9A-Za-z])((?:19|20)\d{2})(?:$|[^0-9A-Za-z])")
            .expect("valid year regex")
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

    let mut cleaned = collapse_whitespace(&out);
    cleaned = cleaned
        .trim_matches(|c: char| matches!(c, '-' | '–' | '—' | ',' | ';') || c.is_whitespace())
        .to_owned();
    if cleaned.is_empty() {
        let stripped: String = normalized
            .chars()
            .map(|c| {
                if matches!(c, '[' | ']' | '(' | ')') {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        cleaned = collapse_whitespace(&stripped);
    }

    let year = exact_year.or(fallback_year).unwrap_or_default();
    (cleaned, year, tag_series)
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
