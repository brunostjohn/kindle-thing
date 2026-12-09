//! Chapter label and volume number parsing supporting integers, decimals, letter suffixes,
//! and special/extra/prologue releases.

use super::types::ChapterKey;
use regex::Regex;
use std::sync::OnceLock;

pub(super) fn vol_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\bvol(?:ume)?\.?\s*(\d+(?:\.\d+)?)").expect("valid vol regex")
    })
}

fn leading_short_vol_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^\s*v\.?\s*(\d+(?:\.\d+)?)(?:\s|$|[:\-])").expect("valid short vol regex")
    })
}

fn chapter_num_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:\b(?:s?chapter|chap|ch|episode|ep|issue|no|number|#)\.?\s*)(\d+)(?:\.(\d+))?(?:([a-z])\b|-(\d+)\b|\s*part\s*(\d+))?",
        )
        .expect("valid chapter regex")
    })
}

fn bare_num_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^\s*(\d+)(?:\.(\d+))?(?:([a-z])\b|-(\d+)\b)?").expect("valid bare regex")
    })
}

fn any_num_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(\d+)(?:\.(\d+))?").expect("valid any num regex"))
}

fn paren_year_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\((?:19|20)\d{2}\)").expect("valid paren year regex"))
}

/// Parse a raw chapter label (e.g. `"Vol. 14 Ch. 125.5 - Omake"`, `"Group 2 Chapter 386"`,
/// `"Chapter 12a"`, `"Prologue"`, `"Extra 12.1"`) into `(Option<volume>, ChapterKey)`.
pub fn parse_chapter_label(
    raw_title: &str,
    explicit_chapter_str: Option<&str>,
    explicit_volume_str: Option<&str>,
    fallback_ordinal: usize,
) -> (Option<String>, ChapterKey) {
    let volume = explicit_volume_str
        .and_then(normalize_volume_str)
        .or_else(|| {
            vol_regex()
                .captures(raw_title)
                .or_else(|| leading_short_vol_regex().captures(raw_title))
                .and_then(|c| c.get(1))
                .and_then(|m| normalize_volume_str(m.as_str()))
        });

    let title_lower = raw_title.to_ascii_lowercase();
    let is_extra_word = title_lower.contains("omake")
        || title_lower.contains("extra")
        || title_lower.contains("special")
        || title_lower.contains("bonus")
        || title_lower.contains("interlude")
        || title_lower.contains("side story")
        || title_lower.contains("schapter");

    // 1. Explicit numeric chapter string from structured API responses.
    if let Some(ch_str) = explicit_chapter_str
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Some(key) = parse_numeric_token(ch_str, is_extra_word)
    {
        return (volume, key);
    }

    // 2. Strip leading "Group N " prefix so "Group 2 Chapter 386" parses 386, not 2.
    let cleaned_title = strip_group_prefix(raw_title);

    // 3. Explicit chapter keyword ("Chapter 125.5", "Ch. 125a", "Episode 12", "SChapter 1").
    if let Some(caps) = chapter_num_regex().captures(&cleaned_title) {
        let major: i64 = caps
            .get(1)
            .and_then(|m| m.as_str().parse().ok())
            .unwrap_or(fallback_ordinal as i64);
        let minor_milli = caps
            .get(2)
            .map(|m| parse_fractional_milli(m.as_str()))
            .unwrap_or(0);
        let sub_part = parse_sub_part(
            caps.get(3).map(|m| m.as_str()),
            caps.get(4).or_else(|| caps.get(5)).map(|m| m.as_str()),
        );
        return (
            volume,
            ChapterKey {
                major,
                minor_milli,
                sub_part,
                is_extra: is_extra_word || minor_milli > 0 || sub_part > 0,
            },
        );
    }

    // 4. Special named chapters without explicit numbers.
    if title_lower.contains("prologue") {
        return (
            volume,
            ChapterKey {
                major: 0,
                minor_milli: 0,
                sub_part: 0,
                is_extra: true,
            },
        );
    }
    if title_lower.contains("one-shot") || title_lower.contains("oneshot") {
        return (volume, ChapterKey::integer(1));
    }

    // 5. Bare leading number ("125.5 - Side Story") or any number after removing volume tag
    // and parenthesized 4-digit release years like "(2024)".
    let without_vol = vol_regex().replace_all(&cleaned_title, " ");
    let without_vol_and_year = paren_year_regex().replace_all(&without_vol, " ");
    if let Some(caps) = bare_num_regex().captures(&without_vol_and_year)
        && let Some(major) = caps.get(1).and_then(|m| m.as_str().parse::<i64>().ok())
    {
        let minor_milli = caps
            .get(2)
            .map(|m| parse_fractional_milli(m.as_str()))
            .unwrap_or(0);
        let sub_part = parse_sub_part(
            caps.get(3).map(|m| m.as_str()),
            caps.get(4).map(|m| m.as_str()),
        );
        return (
            volume,
            ChapterKey {
                major,
                minor_milli,
                sub_part,
                is_extra: is_extra_word || minor_milli > 0 || sub_part > 0,
            },
        );
    }
    if let Some(caps) = any_num_regex().captures(&without_vol_and_year)
        && let Some(major) = caps.get(1).and_then(|m| m.as_str().parse::<i64>().ok())
    {
        let minor_milli = caps
            .get(2)
            .map(|m| parse_fractional_milli(m.as_str()))
            .unwrap_or(0);
        return (
            volume,
            ChapterKey {
                major,
                minor_milli,
                sub_part: 0,
                is_extra: is_extra_word || minor_milli > 0,
            },
        );
    }

    (
        volume,
        ChapterKey {
            major: fallback_ordinal as i64,
            minor_milli: 0,
            sub_part: 0,
            is_extra: is_extra_word,
        },
    )
}

pub(super) fn parse_numeric_token(token: &str, is_extra_word: bool) -> Option<ChapterKey> {
    let caps = bare_num_regex().captures(token.trim())?;
    let major: i64 = caps.get(1)?.as_str().parse().ok()?;
    let minor_milli = caps
        .get(2)
        .map(|m| parse_fractional_milli(m.as_str()))
        .unwrap_or(0);
    let sub_part = parse_sub_part(
        caps.get(3).map(|m| m.as_str()),
        caps.get(4).map(|m| m.as_str()),
    );
    Some(ChapterKey {
        major,
        minor_milli,
        sub_part,
        is_extra: is_extra_word || minor_milli > 0 || sub_part > 0,
    })
}

pub(super) fn parse_fractional_milli(frac_digits: &str) -> u32 {
    let digits: String = frac_digits
        .chars()
        .filter(char::is_ascii_digit)
        .take(3)
        .collect();
    if digits.is_empty() {
        return 0;
    }
    let val: u32 = digits.parse().unwrap_or(0);
    match digits.len() {
        1 => val * 100,
        2 => val * 10,
        _ => val,
    }
}

fn parse_sub_part(letter: Option<&str>, num: Option<&str>) -> u16 {
    if let Some(l) = letter.and_then(|s| s.bytes().next()) {
        let lower = l.to_ascii_lowercase();
        if lower.is_ascii_lowercase() {
            return u16::from(lower - b'a' + 1);
        }
    }
    if let Some(n) = num.and_then(|s| s.parse::<u16>().ok()) {
        return n.min(26);
    }
    0
}

pub(super) fn strip_group_prefix(raw: &str) -> String {
    static GROUP_RE: OnceLock<Regex> = OnceLock::new();
    let re = GROUP_RE.get_or_init(|| Regex::new(r"(?i)^\s*group\s+\d+\s+").expect("group regex"));
    re.replace(raw, "").into_owned()
}

pub(super) fn normalize_volume_str(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") || trimmed == "0" {
        return None;
    }
    if let Ok(n) = trimmed.parse::<u32>() {
        return (n > 0).then(|| n.to_string());
    }
    if let Ok(f) = trimmed.parse::<f64>()
        && f > 0.0
    {
        if f.fract() == 0.0 {
            return Some(format!("{}", f as u32));
        }
        return Some(
            trimmed
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_owned(),
        );
    }
    None
}

pub(super) fn parse_volume_sort_key(vol: &str) -> (u32, u32) {
    if let Some((a, b)) = vol.split_once('.') {
        (
            a.parse::<u32>().unwrap_or(u32::MAX),
            parse_fractional_milli(b),
        )
    } else {
        (vol.parse::<u32>().unwrap_or(u32::MAX), 0)
    }
}
