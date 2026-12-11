//! Series extraction, canonical naming, and natural/numeric ordering for auto-grouping.

use crate::device::RemoteBookEntry;
use kt_core::text::clean_filename_stem;
use kt_metadata::{extract_series_from_text, normalize_series_index, parse_filename_metadata};
use regex::Regex;
use std::{cmp::Ordering, collections::HashMap, path::Path, sync::OnceLock};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DetectionSource {
    ExistingMetadata,
    Title,
    Filename,
}

pub(super) struct ExtractedCandidate<'a> {
    pub(super) entry: &'a RemoteBookEntry,
    pub(super) documents_path: String,
    pub(super) series_name: String,
    pub(super) norm_key: String,
    pub(super) index: String,
    pub(super) source: DetectionSource,
}

pub(super) fn is_kfx_entry(entry: &RemoteBookEntry) -> bool {
    if entry.format.eq_ignore_ascii_case("kfx") {
        return true;
    }
    Path::new(&entry.filename)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("kfx"))
}

fn entry_documents_path(entry: &RemoteBookEntry) -> String {
    if !entry.documents_path.trim().is_empty() {
        entry.documents_path.trim().to_owned()
    } else if !entry.relative_path.trim().is_empty() {
        entry.relative_path.trim().to_owned()
    } else {
        entry.filename.trim().to_owned()
    }
}

pub(super) fn is_empty_or_unknown_author(author: &str) -> bool {
    let trimmed = author.trim();
    if trimmed.is_empty() {
        return true;
    }
    matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "unknown" | "unknown author" | "anonymous" | "n/a" | "none" | "various"
    )
}

fn is_generic_series_noise(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.chars().filter(|c| c.is_alphanumeric()).count() < 2 {
        return true;
    }
    matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "series"
            | "vol"
            | "vol."
            | "volume"
            | "book"
            | "books"
            | "bk"
            | "bk."
            | "part"
            | "pt"
            | "pt."
            | "tome"
            | "chapter"
            | "ch"
            | "ch."
            | "no"
            | "no."
            | "issue"
            | "number"
            | "manga"
            | "comic"
            | "comics"
            | "edition"
            | "omnibus"
            | "deluxe"
            | "complete"
    )
}

fn clean_series_display(raw: &str) -> String {
    raw.replace('_', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| matches!(c, '-' | '–' | '—' | ':' | ',' | ';') || c.is_whitespace())
        .to_owned()
}

fn normalize_series_key(raw: &str) -> String {
    let cleaned = raw.replace(['\'', '\u{2019}'], "");
    let mut tokens: Vec<String> = cleaned
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .map(str::to_owned)
        .collect();

    if tokens.len() >= 2 && matches!(tokens[0].as_str(), "the" | "a" | "an") {
        tokens.remove(0);
    }

    while let Some(last) = tokens.last() {
        if matches!(
            last.as_str(),
            "series"
                | "vol"
                | "volume"
                | "book"
                | "books"
                | "bk"
                | "manga"
                | "comic"
                | "comics"
                | "tome"
                | "part"
                | "pt"
                | "no"
                | "ch"
                | "chapter"
        ) {
            tokens.pop();
        } else {
            break;
        }
    }

    let joined = tokens.concat();
    if joined.chars().count() < 2 {
        String::new()
    } else {
        joined
    }
}

fn parenthetical_volume_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(.+?)\s*[\(\[]\s*(?:book|bk\.?|vol(?:ume)?\.?|v\.?|part|pt\.?|tome|ch(?:apter)?\.?|no\.?|#)\s*0*(\d+(?:\.\d+)?)\s*[\)\]]$",
        )
        .expect("valid parenthetical volume regex")
    })
}

fn inline_volume_with_subtitle_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(.+?)(?:\s*,\s*|\s+[-–—:]\s*|\s+)(?:vol(?:ume)?\.?|book|bk\.?|part|pt\.?|tome|issue)\s*0*(\d+(?:\.\d+)?)(?:\s*[:\-–—]\s*.+|\s*)$",
        )
        .expect("valid inline volume regex")
    })
}

fn bare_number_before_colon_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(.+?)\s+0*(\d+(?:\.\d+)?)\s*:\s+.+$")
            .expect("valid bare number before colon regex")
    })
}

fn trailing_volume_number_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(.+?)(?:\s*[-–—]\s*|\s*,\s*|\s+)#?(\d+(?:\.\d+)?)$")
            .expect("valid trailing volume number regex")
    })
}

fn extract_trailing_bare_number(text: &str) -> Option<(String, String)> {
    let normalized = text.replace('_', " ");
    let trimmed = normalized.trim();
    let caps = trailing_volume_number_regex().captures(trimmed)?;
    let raw_prefix = caps.get(1)?.as_str();
    let raw_num = caps.get(2)?.as_str();

    let norm_idx = normalize_series_index(raw_num);
    if norm_idx.is_empty() {
        return None;
    }
    let int_part = norm_idx.split('.').next().unwrap_or("");
    let int_val = int_part.parse::<u64>().ok()?;
    // Reject bare year-like or huge trailing numbers (e.g. "1984", "2024", "2099")
    if int_val > 999 {
        return None;
    }
    // Reject ISO-date suffixes like "Report 2024-05" where prefix ends in a 4-digit year.
    let prefix_tail = raw_prefix.trim().rsplit([' ', '-']).next().unwrap_or("");
    if prefix_tail.len() == 4 && prefix_tail.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    let prefix_unslugged = if !raw_prefix.contains(' ') && raw_prefix.contains('-') {
        raw_prefix.replace('-', " ")
    } else {
        raw_prefix.to_owned()
    };
    let prefix = clean_series_display(&prefix_unslugged);
    if prefix.is_empty() || is_generic_series_noise(&prefix) {
        return None;
    }
    if normalize_series_key(&prefix).is_empty() {
        return None;
    }
    Some((prefix, norm_idx))
}

fn extract_series_from_text_extended(text: &str) -> Option<(String, String)> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 1. Standalone parenthetical/bracketed volume tag, e.g. "Dune (Book 1)" or "Berserk [Vol. 2]"
    if let Some(caps) = parenthetical_volume_regex().captures(trimmed) {
        let base = clean_series_display(caps.get(1).map_or("", |m| m.as_str()));
        let idx = normalize_series_index(caps.get(2).map_or("", |m| m.as_str()));
        if !base.is_empty() && !idx.is_empty() && !is_generic_series_noise(&base) {
            return Some((base, idx));
        }
    }

    // 2. Inline volume marker with optional subtitle, e.g. "Death Note, Vol. 01: Boredom"
    if let Some(caps) = inline_volume_with_subtitle_regex().captures(trimmed) {
        let base = clean_series_display(caps.get(1).map_or("", |m| m.as_str()));
        let idx = normalize_series_index(caps.get(2).map_or("", |m| m.as_str()));
        if !base.is_empty() && !idx.is_empty() && !is_generic_series_noise(&base) {
            return Some((base, idx));
        }
    }

    // 3. Conservative metadata extractor (e.g. "(The Stormlight Archive, Book 1)", "Fullmetal Alchemist v1")
    if let Some((series, idx)) = extract_series_from_text(trimmed) {
        let clean = clean_series_display(&series);
        let norm_idx = normalize_series_index(&idx);
        if !clean.is_empty() && !is_generic_series_noise(&clean) {
            return Some((clean, norm_idx));
        }
    }

    // 4. Dash-delimited series/volume patterns via filename parser (e.g. "Stormlight Archive 01 - Way of Kings")
    let parsed = parse_filename_metadata(trimmed);
    if !parsed.series.is_empty() {
        let clean = clean_series_display(&parsed.series);
        let norm_idx = normalize_series_index(&parsed.series_index);
        if !clean.is_empty() && !is_generic_series_noise(&clean) {
            return Some((clean, norm_idx));
        }
    }

    // 5. Bare number directly before a colon subtitle, e.g. "Sword Art Online 19: Moon Cradle"
    if let Some(caps) = bare_number_before_colon_regex().captures(trimmed) {
        let base = clean_series_display(caps.get(1).map_or("", |m| m.as_str()));
        let idx = normalize_series_index(caps.get(2).map_or("", |m| m.as_str()));
        let int_ok = idx
            .split('.')
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .is_some_and(|v| v <= 999);
        if int_ok && !base.is_empty() && !idx.is_empty() && !is_generic_series_noise(&base) {
            return Some((base, idx));
        }
    }

    // 6. Bare trailing volume numbers (safe because singletons are discarded after clustering)
    extract_trailing_bare_number(trimmed)
}

pub(super) fn extract_candidate_for_entry(
    entry: &RemoteBookEntry,
) -> Option<ExtractedCandidate<'_>> {
    let documents_path = entry_documents_path(entry);
    let title = entry.title.trim();
    let stem = clean_filename_stem(&entry.filename);

    // 1. Existing KFX `$490` series metadata
    let existing_series = clean_series_display(&entry.series);
    if !existing_series.is_empty() && !is_generic_series_noise(&existing_series) {
        let norm_key = normalize_series_key(&existing_series);
        if !norm_key.is_empty() {
            let mut idx = normalize_series_index(&entry.series_index);
            if idx.is_empty() {
                for src in [title, stem.as_str()] {
                    if let Some((s, found_idx)) = extract_series_from_text_extended(src)
                        && !found_idx.is_empty()
                        && normalize_series_key(&s) == norm_key
                    {
                        idx = found_idx;
                        break;
                    }
                }
            }
            return Some(ExtractedCandidate {
                entry,
                documents_path,
                series_name: existing_series,
                norm_key,
                index: idx,
                source: DetectionSource::ExistingMetadata,
            });
        }
    }

    // 2. Extract from title
    if let Some((series_name, index)) = extract_series_from_text_extended(title) {
        let norm_key = normalize_series_key(&series_name);
        if !norm_key.is_empty() {
            return Some(ExtractedCandidate {
                entry,
                documents_path,
                series_name,
                norm_key,
                index,
                source: DetectionSource::Title,
            });
        }
    }

    // 3. Fallback to cleaned filename stem
    if let Some((series_name, index)) = extract_series_from_text_extended(&stem) {
        let norm_key = normalize_series_key(&series_name);
        if !norm_key.is_empty() {
            return Some(ExtractedCandidate {
                entry,
                documents_path,
                series_name,
                norm_key,
                index,
                source: DetectionSource::Filename,
            });
        }
    }

    None
}

pub(super) fn pick_canonical_series_name(group: &[ExtractedCandidate<'_>]) -> String {
    let mut counts: HashMap<String, (usize, usize)> = HashMap::new();
    for cand in group {
        let name = cand.series_name.trim();
        if name.is_empty() {
            continue;
        }
        let entry = counts.entry(name.to_owned()).or_insert((0, 0));
        if cand.source == DetectionSource::ExistingMetadata {
            entry.0 += 1;
        }
        entry.1 += 1;
    }

    counts
        .into_iter()
        .max_by(|(name_a, (ex_a, tot_a)), (name_b, (ex_b, tot_b))| {
            let mixed_a =
                name_a.chars().any(char::is_uppercase) && name_a.chars().any(char::is_lowercase);
            let mixed_b =
                name_b.chars().any(char::is_uppercase) && name_b.chars().any(char::is_lowercase);
            ex_a.cmp(ex_b)
                .then_with(|| tot_a.cmp(tot_b))
                .then_with(|| mixed_a.cmp(&mixed_b))
                .then_with(|| name_a.len().cmp(&name_b.len()))
                .then_with(|| name_b.cmp(name_a))
        })
        .map(|(name, _)| name)
        .unwrap_or_default()
}

pub(super) fn pick_canonical_author(group: &[ExtractedCandidate<'_>]) -> String {
    // lowercase_key -> (total_count, exact_casing_counts)
    let mut buckets: HashMap<String, (usize, HashMap<String, usize>)> = HashMap::new();
    for cand in group {
        let raw = cand.entry.author.trim();
        if is_empty_or_unknown_author(raw) {
            continue;
        }
        let key = raw.to_ascii_lowercase();
        let entry = buckets.entry(key).or_insert_with(|| (0, HashMap::new()));
        entry.0 += 1;
        *entry.1.entry(raw.to_owned()).or_insert(0) += 1;
    }

    let Some((_, (_, variants))) = buckets
        .into_iter()
        .max_by(|(ka, (ca, _)), (kb, (cb, _))| ca.cmp(cb).then_with(|| kb.cmp(ka)))
    else {
        return String::new();
    };

    variants
        .into_iter()
        .max_by(|(na, ca), (nb, cb)| ca.cmp(cb).then_with(|| nb.cmp(na)))
        .map(|(name, _)| name)
        .unwrap_or_default()
}

fn parse_numeric_index_key(raw: &str) -> Option<(u64, u64)> {
    let norm = normalize_series_index(raw);
    if norm.is_empty() {
        return None;
    }
    if let Some((int_s, frac_s)) = norm.split_once('.') {
        if int_s.as_bytes().iter().all(u8::is_ascii_digit)
            && frac_s.as_bytes().iter().all(u8::is_ascii_digit)
            && !int_s.is_empty()
            && !frac_s.is_empty()
        {
            let int_val = int_s.parse::<u64>().ok()?;
            let mut frac_val = 0u64;
            let mut scale = 100_000u64;
            for &b in frac_s.as_bytes().iter().take(6) {
                frac_val += u64::from(b - b'0') * scale;
                scale /= 10;
            }
            return Some((int_val, frac_val));
        }
        return None;
    }
    if norm.as_bytes().iter().all(u8::is_ascii_digit) {
        return norm.parse::<u64>().ok().map(|v| (v, 0));
    }
    None
}

pub(super) fn cmp_series_index(a: &str, b: &str) -> Ordering {
    let a_empty = a.trim().is_empty();
    let b_empty = b.trim().is_empty();
    match (a_empty, b_empty) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => match (parse_numeric_index_key(a), parse_numeric_index_key(b)) {
            (Some(ka), Some(kb)) => ka.cmp(&kb),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => natural_cmp_ci(a, b),
        },
    }
}

pub(super) fn natural_cmp_ci(a: &str, b: &str) -> Ordering {
    let mut ia = a.chars().peekable();
    let mut ib = b.chars().peekable();

    loop {
        match (ia.peek().copied(), ib.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) if ca.is_ascii_digit() && cb.is_ascii_digit() => {
                let mut na = String::new();
                while let Some(&c) = ia.peek() {
                    if c.is_ascii_digit() {
                        na.push(c);
                        ia.next();
                    } else {
                        break;
                    }
                }
                let mut nb = String::new();
                while let Some(&c) = ib.peek() {
                    if c.is_ascii_digit() {
                        nb.push(c);
                        ib.next();
                    } else {
                        break;
                    }
                }
                let ta = na.trim_start_matches('0');
                let tb = nb.trim_start_matches('0');
                let ord = ta
                    .len()
                    .cmp(&tb.len())
                    .then_with(|| ta.cmp(tb))
                    .then_with(|| na.len().cmp(&nb.len()));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(_), Some(_)) => {
                let ca = ia.next().unwrap_or('\0').to_ascii_lowercase();
                let cb = ib.next().unwrap_or('\0').to_ascii_lowercase();
                let ord = ca.cmp(&cb);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}
