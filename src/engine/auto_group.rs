//! Smart on-device Kindle Series Auto-Grouper.
//!
//! Scans DRM-free `.kfx` books on the Kindle, detects series clusters from existing `$490`
//! metadata, titles, and filenames (including trailing volume numbers across multi-book prefixes),
//! skips already-grouped clusters, and generates in-place `KfxMetadataPatch` proposals.

use crate::engine::{
    device::RemoteBookEntry,
    kfx::KfxMetadataPatch,
    metadata::{
        extract_series_from_text, normalize_series_index, parse_filename_metadata,
        resolve_series_kfx_metadata,
    },
};
use crate::settings::SeriesTitleFormat;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    path::Path,
    sync::OnceLock,
};

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AutoGroupMember {
    pub documents_path: String,
    pub current_title: String,
    pub current_author: String,
    pub current_series: String,
    pub current_index: String,
    pub proposed_index: String,
    pub proposed_display_title: String,
    pub patch: KfxMetadataPatch,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AutoGroupProposal {
    pub id: String,
    pub series_name: String,
    pub author: String,
    pub members: Vec<AutoGroupMember>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub reason: String,
}

impl Default for AutoGroupProposal {
    fn default() -> Self {
        Self {
            id: String::new(),
            series_name: String::new(),
            author: String::new(),
            members: Vec::new(),
            enabled: true,
            reason: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AutoGroupPlan {
    pub proposals: Vec<AutoGroupProposal>,
    pub skipped_non_kfx: usize,
    pub skipped_drm: usize,
    /// Number of books in already-grouped series clusters that needed no metadata updates.
    pub already_grouped: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DetectionSource {
    ExistingMetadata,
    Title,
    Filename,
}

struct ExtractedCandidate<'a> {
    entry: &'a RemoteBookEntry,
    documents_path: String,
    series_name: String,
    norm_key: String,
    index: String,
    source: DetectionSource,
}

/// Analyze on-device books and build a non-destructive series grouping plan for DRM-free KFX files.
pub fn build_auto_group_plan(
    books: &[RemoteBookEntry],
    series_title_format: SeriesTitleFormat,
) -> AutoGroupPlan {
    let mut skipped_non_kfx = 0usize;
    let mut skipped_drm = 0usize;
    let mut already_grouped = 0usize;

    let mut clusters: HashMap<String, Vec<ExtractedCandidate<'_>>> = HashMap::new();

    for entry in books {
        if !is_kfx_entry(entry) {
            skipped_non_kfx += 1;
            continue;
        }
        if entry.is_drm_protected {
            skipped_drm += 1;
            continue;
        }
        if let Some(cand) = extract_candidate_for_entry(entry) {
            clusters
                .entry(cand.norm_key.clone())
                .or_default()
                .push(cand);
        }
    }

    let mut proposals: Vec<AutoGroupProposal> = Vec::new();

    for (norm_key, mut group) in clusters {
        // Only group clusters with >= 2 books so single standalone books with a number/year in
        // their title are never falsely grouped.
        if group.len() < 2 {
            continue;
        }

        let canonical_series = pick_canonical_series_name(&group);
        let canonical_author = pick_canonical_author(&group);

        group.sort_by(|a, b| {
            cmp_series_index(&a.index, &b.index)
                .then_with(|| natural_cmp_ci(&a.entry.filename, &b.entry.filename))
                .then_with(|| a.documents_path.cmp(&b.documents_path))
        });

        // Collect already-assigned positive integer indices so missing indices fill cleanly
        // without colliding with explicit volume numbers.
        let mut used_ints: HashSet<u64> = HashSet::new();
        for cand in &group {
            if !cand.index.is_empty()
                && cand.index.as_bytes().iter().all(u8::is_ascii_digit)
                && let Ok(n) = cand.index.parse::<u64>()
                && n > 0
            {
                used_ints.insert(n);
            }
        }
        let mut next_seq: u64 = 1;
        for cand in &mut group {
            if cand.index.is_empty() {
                while used_ints.contains(&next_seq) {
                    next_seq = next_seq.saturating_add(1);
                }
                cand.index = next_seq.to_string();
                used_ints.insert(next_seq);
                next_seq = next_seq.saturating_add(1);
            }
        }

        group.sort_by(|a, b| {
            cmp_series_index(&a.index, &b.index)
                .then_with(|| natural_cmp_ci(&a.entry.filename, &b.entry.filename))
                .then_with(|| a.documents_path.cmp(&b.documents_path))
        });

        let mut draft: Vec<(&ExtractedCandidate<'_>, String, String)> =
            Vec::with_capacity(group.len());
        for cand in &group {
            let base_title = if !cand.entry.title.trim().is_empty() {
                cand.entry.title.trim().to_owned()
            } else {
                clean_filename_stem(&cand.entry.filename)
            };
            let (proposed_display_title, _) = resolve_series_kfx_metadata(
                &base_title,
                "",
                &canonical_series,
                &cand.index,
                series_title_format,
            );
            draft.push((cand, base_title, proposed_display_title));
        }

        let all_already_grouped = draft.iter().all(|(cand, _, display_title)| {
            let cur_series = cand.entry.series.trim();
            let cur_idx = normalize_series_index(&cand.entry.series_index);
            let cur_title = cand.entry.title.trim();
            !cur_series.is_empty()
                && cur_series.eq_ignore_ascii_case(&canonical_series)
                && cur_idx == cand.index
                && cur_title == display_title.as_str()
        });
        if all_already_grouped {
            already_grouped += draft.len();
            continue;
        }

        let existing_count = group
            .iter()
            .filter(|c| c.source == DetectionSource::ExistingMetadata)
            .count();
        let filename_count = group
            .iter()
            .filter(|c| c.source == DetectionSource::Filename)
            .count();
        let count = draft.len();
        let reason = if existing_count == count {
            format!("{count} volumes in series (updating formatting)")
        } else if existing_count > 0 {
            let newly = count - existing_count;
            format!("{count} volumes ({newly} newly matched)")
        } else if filename_count == count {
            format!("{count} volumes detected from filenames")
        } else {
            format!("{count} volumes detected from titles")
        };

        let members: Vec<AutoGroupMember> = draft
            .into_iter()
            .map(|(cand, base_title, proposed_display_title)| {
                let needs_author =
                    is_empty_or_unknown_author(&cand.entry.author) && !canonical_author.is_empty();
                let needs_title = cand.entry.title.trim().is_empty();
                let patch = KfxMetadataPatch {
                    title: needs_title.then_some(base_title),
                    author: needs_author.then(|| canonical_author.clone()),
                    series: Some(canonical_series.clone()),
                    series_index: Some(cand.index.clone()),
                    series_title_format: Some(series_title_format),
                    ..KfxMetadataPatch::default()
                };
                AutoGroupMember {
                    documents_path: cand.documents_path.clone(),
                    current_title: cand.entry.title.trim().to_owned(),
                    current_author: cand.entry.author.trim().to_owned(),
                    current_series: cand.entry.series.trim().to_owned(),
                    current_index: cand.entry.series_index.trim().to_owned(),
                    proposed_index: cand.index.clone(),
                    proposed_display_title,
                    patch,
                }
            })
            .collect();

        proposals.push(AutoGroupProposal {
            id: format!("series:{norm_key}"),
            series_name: canonical_series,
            author: canonical_author,
            members,
            enabled: true,
            reason,
        });
    }

    proposals.sort_by(|a, b| {
        natural_cmp_ci(&a.series_name, &b.series_name).then_with(|| a.id.cmp(&b.id))
    });

    AutoGroupPlan {
        proposals,
        skipped_non_kfx,
        skipped_drm,
        already_grouped,
    }
}

/// Collect `(documents_path, patch)` pairs for every member inside all enabled proposals.
pub fn collect_selected_patches(plan: &AutoGroupPlan) -> Vec<(String, KfxMetadataPatch)> {
    let mut out = Vec::new();
    for proposal in &plan.proposals {
        if !proposal.enabled {
            continue;
        }
        for member in &proposal.members {
            out.push((member.documents_path.clone(), member.patch.clone()));
        }
    }
    out
}

fn is_kfx_entry(entry: &RemoteBookEntry) -> bool {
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

fn clean_filename_stem(filename: &str) -> String {
    let leaf = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    let stem = match leaf.rsplit_once('.') {
        Some((s, ext)) if !s.is_empty() && !ext.is_empty() => s,
        _ => leaf,
    };
    let without_hash = if let Some((prefix, suffix)) = stem.rsplit_once('-')
        && !prefix.is_empty()
        && suffix.len() == 16
        && suffix.bytes().all(|b| b.is_ascii_hexdigit())
    {
        prefix
    } else {
        stem
    };
    let trimmed = without_hash.trim();
    if trimmed.is_empty() {
        stem.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn is_empty_or_unknown_author(author: &str) -> bool {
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

    // 3. Dash-delimited series/volume patterns via filename parser (e.g. "Stormlight Archive 01 - Way of Kings")
    let parsed = parse_filename_metadata(trimmed);
    if !parsed.series.is_empty() {
        let clean = clean_series_display(&parsed.series);
        let norm_idx = normalize_series_index(&parsed.series_index);
        if !clean.is_empty() && !is_generic_series_noise(&clean) {
            return Some((clean, norm_idx));
        }
    }

    // 4. Bare trailing volume numbers (safe because singletons are discarded after clustering)
    extract_trailing_bare_number(trimmed)
}

fn extract_candidate_for_entry(entry: &RemoteBookEntry) -> Option<ExtractedCandidate<'_>> {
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

fn pick_canonical_series_name(group: &[ExtractedCandidate<'_>]) -> String {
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

fn pick_canonical_author(group: &[ExtractedCandidate<'_>]) -> String {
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

fn cmp_series_index(a: &str, b: &str) -> Ordering {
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

fn natural_cmp_ci(a: &str, b: &str) -> Ordering {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn make_entry(
        filename: &str,
        title: &str,
        author: &str,
        series: &str,
        series_index: &str,
        format: &str,
        is_drm_protected: bool,
    ) -> RemoteBookEntry {
        RemoteBookEntry {
            filename: filename.to_owned(),
            relative_path: filename.to_owned(),
            documents_path: format!("Kindle Thing/{filename}"),
            in_kindle_thing: true,
            title: title.to_owned(),
            author: author.to_owned(),
            series: series.to_owned(),
            series_index: series_index.to_owned(),
            format: format.to_owned(),
            is_drm_protected,
            ..RemoteBookEntry::default()
        }
    }

    #[test]
    fn groups_ungrouped_manga_volumes_sorted_naturally() {
        let books = vec![
            make_entry(
                "Death Note 07.kfx",
                "Death Note 07",
                "",
                "",
                "",
                "KFX",
                false,
            ),
            make_entry(
                "Death Note 01.kfx",
                "Death Note 01",
                "Tsugumi Ohba",
                "",
                "",
                "KFX",
                false,
            ),
            make_entry(
                "Death Note 02.kfx",
                "Death Note 02",
                "Tsugumi Ohba",
                "",
                "",
                "KFX",
                false,
            ),
        ];

        let plan = build_auto_group_plan(&books, SeriesTitleFormat::SortOnly);
        assert_eq!(plan.skipped_non_kfx, 0);
        assert_eq!(plan.skipped_drm, 0);
        assert_eq!(plan.already_grouped, 0);
        assert_eq!(plan.proposals.len(), 1);

        let prop = &plan.proposals[0];
        assert!(prop.enabled);
        assert_eq!(prop.series_name, "Death Note");
        assert_eq!(prop.author, "Tsugumi Ohba");
        let indices: Vec<&str> = prop
            .members
            .iter()
            .map(|m| m.proposed_index.as_str())
            .collect();
        assert_eq!(indices, vec!["1", "2", "7"]);
        assert_eq!(prop.members[0].patch.author, None);
        assert_eq!(prop.members[1].patch.author, None);
        assert_eq!(
            prop.members[2].patch.author.as_deref(),
            Some("Tsugumi Ohba")
        );

        let patches = collect_selected_patches(&plan);
        assert_eq!(patches.len(), 3);
        assert_eq!(patches[0].0, "Kindle Thing/Death Note 01.kfx");
        assert_eq!(patches[2].1.series_index.as_deref(), Some("7"));
    }

    #[test]
    fn skips_already_grouped_series() {
        let books = vec![
            make_entry(
                "Berserk 01.kfx",
                "Berserk 01",
                "Kentaro Miura",
                "Berserk",
                "1",
                "KFX",
                false,
            ),
            make_entry(
                "Berserk 02.kfx",
                "Berserk 02",
                "Kentaro Miura",
                "Berserk",
                "02",
                "KFX",
                false,
            ),
        ];

        let plan = build_auto_group_plan(&books, SeriesTitleFormat::PrefixSeries);
        assert!(plan.proposals.is_empty());
        assert_eq!(plan.already_grouped, 2);
    }

    #[test]
    fn skips_drm_kfx_and_non_kfx_formats() {
        let books = vec![
            make_entry(
                "Dune (Book 1).kfx",
                "Dune (Book 1)",
                "Frank Herbert",
                "",
                "",
                "KFX",
                true,
            ),
            make_entry(
                "Dune (Book 2).kfx",
                "Dune (Book 2)",
                "Frank Herbert",
                "",
                "",
                "KFX",
                false,
            ),
            make_entry(
                "Dune (Book 3).mobi",
                "Dune (Book 3)",
                "Frank Herbert",
                "",
                "",
                "MOBI",
                false,
            ),
            make_entry(
                "Dune (Book 4).epub",
                "Dune (Book 4)",
                "Frank Herbert",
                "",
                "",
                "EPUB",
                false,
            ),
        ];

        let plan = build_auto_group_plan(&books, SeriesTitleFormat::SortOnly);
        assert_eq!(plan.skipped_drm, 1);
        assert_eq!(plan.skipped_non_kfx, 2);
        assert!(plan.proposals.is_empty());
    }

    #[test]
    fn never_falsely_groups_standalone_numeric_books() {
        let books = vec![
            make_entry("1984.kfx", "1984", "George Orwell", "", "", "KFX", false),
            make_entry(
                "2001 A Space Odyssey.kfx",
                "2001 A Space Odyssey",
                "Arthur C. Clarke",
                "",
                "",
                "KFX",
                false,
            ),
            make_entry(
                "Fahrenheit 451.kfx",
                "Fahrenheit 451",
                "Ray Bradbury",
                "",
                "",
                "KFX",
                false,
            ),
        ];

        let plan = build_auto_group_plan(&books, SeriesTitleFormat::PrefixSeries);
        assert!(plan.proposals.is_empty());
        assert_eq!(plan.already_grouped, 0);
        assert_eq!(plan.skipped_drm, 0);
        assert_eq!(plan.skipped_non_kfx, 0);
    }

    #[test]
    fn handles_parenthetical_book_markers_and_disabled_proposals() {
        let books = vec![
            make_entry(
                "Dune (Book 1).kfx",
                "Dune (Book 1)",
                "Frank Herbert",
                "",
                "",
                "KFX",
                false,
            ),
            make_entry(
                "Dune (Book 2).kfx",
                "Dune (Book 2)",
                "Frank Herbert",
                "",
                "",
                "KFX",
                false,
            ),
        ];

        let mut plan = build_auto_group_plan(&books, SeriesTitleFormat::SortOnly);
        assert_eq!(plan.proposals.len(), 1);
        assert_eq!(plan.proposals[0].series_name, "Dune");
        assert_eq!(plan.proposals[0].members[0].proposed_index, "1");
        assert_eq!(plan.proposals[0].members[1].proposed_index, "2");

        plan.proposals[0].enabled = false;
        assert!(collect_selected_patches(&plan).is_empty());
    }

    #[test]
    fn groups_comma_vol_subtitle_manga_and_hyphen_slugs() {
        let books = vec![
            make_entry(
                "Chainsaw-Man-01.kfx",
                "Chainsaw Man, Vol. 01: Dog & Chainsaw",
                "Tatsuki Fujimoto",
                "",
                "",
                "KFX",
                false,
            ),
            make_entry(
                "Chainsaw-Man-02.kfx",
                "Chainsaw Man, Vol. 02: Chainsaw vs. Bat",
                "Tatsuki Fujimoto",
                "",
                "",
                "KFX",
                false,
            ),
            make_entry(
                "Chainsaw-Man-07.kfx",
                "",
                "Tatsuki Fujimoto",
                "",
                "",
                "KFX",
                false,
            ),
        ];

        let plan = build_auto_group_plan(&books, SeriesTitleFormat::PrefixSeries);
        assert_eq!(plan.proposals.len(), 1);
        assert_eq!(plan.proposals[0].series_name, "Chainsaw Man");
        let indices: Vec<&str> = plan.proposals[0]
            .members
            .iter()
            .map(|m| m.proposed_index.as_str())
            .collect();
        assert_eq!(indices, vec!["1", "2", "7"]);
    }
}
