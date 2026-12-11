//! Offline local-hint matching and online Open Library confidence classification for PDOC upgrades.

use super::{PdocLocalHint, PdocMatchConfidence};
use crate::device::RemoteBookEntry;
use kt_metadata::{
    AsinLookupMatch, clean_search_title, extract_series_from_text, normalize_asin,
    normalize_author_for_search, normalize_series_index, normalize_volume_lookup_query,
    text_matches_exact_volume, token_overlap_score,
};
use std::path::Path;

pub(super) fn is_kfx_entry(entry: &RemoteBookEntry) -> bool {
    if entry.format.eq_ignore_ascii_case("kfx") {
        return true;
    }
    Path::new(&entry.filename)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("kfx"))
}

pub(super) fn entry_documents_path(entry: &RemoteBookEntry) -> String {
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

fn extract_expected_volume(title: &str, series_index: &str) -> Option<String> {
    let norm_idx = normalize_series_index(series_index);
    if !norm_idx.is_empty() && norm_idx.as_bytes().iter().all(u8::is_ascii_digit) {
        return Some(norm_idx);
    }
    let clean = clean_search_title(title);
    let (_, vol) = normalize_volume_lookup_query(&clean);
    if vol.is_some() {
        return vol;
    }
    if let Some((_, idx)) = extract_series_from_text(&clean) {
        let n = normalize_series_index(&idx);
        if !n.is_empty() && n.as_bytes().iter().all(u8::is_ascii_digit) {
            return Some(n);
        }
    }
    None
}

fn strip_subtitle(title: &str) -> &str {
    title
        .split_once(':')
        .map(|(head, _)| head.trim())
        .filter(|h| h.len() >= 3)
        .unwrap_or(title.trim())
}

fn best_author_overlap(a: &str, b: &str) -> f32 {
    let a_raw = a.split(';').next().unwrap_or("").trim();
    let b_raw = b.split(';').next().unwrap_or("").trim();
    if a_raw.is_empty() || b_raw.is_empty() {
        return 0.0;
    }
    let a_norm = normalize_author_for_search(a_raw);
    let b_norm = normalize_author_for_search(b_raw);
    token_overlap_score(a_raw, b_raw)
        .max(token_overlap_score(&a_norm, &b_norm))
        .max(token_overlap_score(&a_norm, b_raw))
        .max(token_overlap_score(a_raw, &b_norm))
}

/// Match a PDOC book offline against local hints (Calibre library / Queue).
pub(super) fn match_against_local_hints(
    entry: &RemoteBookEntry,
    display_title: &str,
    local_hints: &[PdocLocalHint],
) -> Option<(String, PdocMatchConfidence, String, String, String, String)> {
    let clean_title = clean_search_title(display_title);
    let stripped_title = strip_subtitle(&clean_title);
    let entry_vol = extract_expected_volume(display_title, &entry.series_index);
    let entry_has_author = !is_empty_or_unknown_author(&entry.author);

    let mut entry_variants: Vec<String> = Vec::new();
    if !clean_title.is_empty() {
        entry_variants.push(clean_title.clone());
    }
    if stripped_title != clean_title && !stripped_title.is_empty() {
        entry_variants.push(stripped_title.to_owned());
    }
    if !entry.series.trim().is_empty()
        && let Some(ref vol) = entry_vol
    {
        entry_variants.push(format!("{} {vol}", entry.series.trim()));
    }
    let (norm_q, _) = normalize_volume_lookup_query(&clean_title);
    if !norm_q.is_empty()
        && !entry_variants
            .iter()
            .any(|v| v.eq_ignore_ascii_case(&norm_q))
    {
        entry_variants.push(norm_q);
    }

    let mut best: Option<(f32, PdocMatchConfidence, &PdocLocalHint, String)> = None;

    for hint in local_hints {
        let Some(asin) = normalize_asin(&hint.asin) else {
            continue;
        };
        let hint_clean = clean_search_title(&hint.title);
        if hint_clean.is_empty() {
            continue;
        }
        let hint_vol = extract_expected_volume(&hint.title, &hint.series_index);

        // Strict volume guard: never cross-match Vol. 1 with Vol. 2 or an unnumbered omnibus!
        if let Some(ref ev) = entry_vol {
            match hint_vol.as_deref() {
                Some(hv) if hv == ev => {}
                Some(_) => continue,
                None => {
                    if !text_matches_exact_volume(&hint.title, ev) {
                        continue;
                    }
                }
            }
        } else if hint_vol.is_some() {
            // Unnumbered book shouldn't grab a specific volume's ASIN unless titles are almost identical
            if token_overlap_score(&clean_title, &hint_clean) < 0.92 {
                continue;
            }
        }

        let mut hint_variants = vec![hint_clean.clone()];
        let hint_stripped = strip_subtitle(&hint_clean);
        if hint_stripped != hint_clean && !hint_stripped.is_empty() {
            hint_variants.push(hint_stripped.to_owned());
        }
        let (hint_norm_vol, _) = normalize_volume_lookup_query(&hint_clean);
        if !hint_norm_vol.is_empty() {
            hint_variants.push(hint_norm_vol);
        }
        if !hint.series.trim().is_empty()
            && let Some(ref hv) = hint_vol
        {
            hint_variants.push(format!("{} {hv}", hint.series.trim()));
        }

        let mut title_sim = 0.0f32;
        for ev in &entry_variants {
            for hv in &hint_variants {
                title_sim = title_sim.max(token_overlap_score(ev, hv));
            }
        }
        if title_sim < 0.72 {
            continue;
        }

        let hint_has_author = !is_empty_or_unknown_author(&hint.author);
        let author_sim = if entry_has_author && hint_has_author {
            let s = best_author_overlap(&entry.author, &hint.author);
            if s < 0.45 {
                continue;
            }
            Some(s)
        } else {
            None
        };

        let confidence = if title_sim >= 0.85 && author_sim.is_none_or(|a| a >= 0.60) {
            PdocMatchConfidence::Exact
        } else {
            PdocMatchConfidence::NeedsReview
        };

        let combined = title_sim + author_sim.unwrap_or(0.5) * 0.25;
        if best.as_ref().is_none_or(|(s, _, _, _)| combined > *s) {
            best = Some((combined, confidence, hint, asin));
        }
    }

    best.map(|(_, conf, hint, asin)| {
        let src = if hint.source_label.trim().is_empty() {
            "Local library".to_owned()
        } else {
            hint.source_label.clone()
        };
        let reason = match conf {
            PdocMatchConfidence::Exact => format!("Matched in {src}"),
            _ => format!(
                "Partial match in {src} (\"{}\") — please verify",
                hint.title
            ),
        };
        (
            asin,
            conf,
            src,
            reason,
            hint.title.clone(),
            hint.author.clone(),
        )
    })
}

/// Classify an online [`AsinLookupMatch`] into graceful confidence tiers with clear reasons.
pub(super) fn classify_online_match(
    entry: &RemoteBookEntry,
    m: &AsinLookupMatch,
) -> (Option<String>, PdocMatchConfidence, String) {
    let Some(ref raw_asin) = m.asin else {
        return (
            None,
            PdocMatchConfidence::NoMatch,
            "No Kindle ASIN found on Open Library — paste an ASIN or Amazon URL below".to_owned(),
        );
    };
    let Some(asin) = normalize_asin(raw_asin) else {
        return (
            None,
            PdocMatchConfidence::NoMatch,
            "Open Library had no valid Kindle B… ASIN — paste one manually".to_owned(),
        );
    };

    // Strict volume mismatch rejection
    if let Some(ref expected_vol) = m.volume_expected
        && !m.volume_matched
    {
        return (
            None,
            PdocMatchConfidence::NoMatch,
            format!(
                "Open Library result \"{}\" did not match volume #{expected_vol}",
                m.matched_title
            ),
        );
    }

    // Strict floor on title & author similarity to avoid garbage candidates
    if m.title_score < 0.50 {
        return (
            None,
            PdocMatchConfidence::NoMatch,
            "Only low-similarity Open Library matches found — paste ASIN manually".to_owned(),
        );
    }
    let query_has_author = !is_empty_or_unknown_author(&entry.author);
    if query_has_author
        && let Some(a_score) = m.author_score
        && a_score < 0.40
    {
        return (
            None,
            PdocMatchConfidence::NoMatch,
            format!(
                "Author mismatch on Open Library (\"{}\") — paste ASIN manually",
                m.matched_author
            ),
        );
    }

    let mut review_reasons: Vec<String> = Vec::new();
    if m.title_score < 0.75 {
        review_reasons.push(format!("title differs (\"{}\")", m.matched_title));
    }
    if query_has_author {
        if let Some(a_score) = m.author_score {
            if a_score < 0.55 {
                review_reasons.push(format!("author differs (\"{}\")", m.matched_author));
            }
        } else {
            review_reasons.push("author missing on Open Library".to_owned());
        }
    } else if m.title_score < 0.88 {
        review_reasons.push("no author on Kindle to cross-check".to_owned());
    }
    let strong_title_author = m.title_score >= 0.90 && m.author_score.is_some_and(|a| a >= 0.75);
    if !m.edition_verified && !strong_title_author {
        review_reasons.push("work-level Amazon ID (edition unverified)".to_owned());
    }
    if m.used_broad_search && m.volume_expected.is_none() && m.title_score < 0.85 {
        review_reasons.push("broad search fallback".to_owned());
    }

    if review_reasons.is_empty() {
        let src = if m.source.trim().is_empty() {
            "Open Library"
        } else {
            m.source.trim()
        };
        let reason = match (m.cover_verified, m.is_kindle_edition, m.edition_verified) {
            (Some(true), true, _) => {
                format!("Kindle edition + live Amazon cover verified via {src}")
            }
            (Some(true), false, _) => format!("Live Amazon cover verified via {src}"),
            (_, true, _) => format!("Kindle/eBook edition verified on {src}"),
            (_, false, true) => format!("Edition ASIN matched on {src}"),
            (_, false, false) => format!("Exact title & author match on {src}"),
        };
        (Some(asin), PdocMatchConfidence::High, reason)
    } else {
        (
            Some(asin),
            PdocMatchConfidence::NeedsReview,
            format!("Needs review: {}", review_reasons.join("; ")),
        )
    }
}
