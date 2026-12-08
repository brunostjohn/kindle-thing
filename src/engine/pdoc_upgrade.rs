//! Graceful on-device `PDOC → EBOK` KFX upgrader.
//!
//! Scans DRM-free `.kfx` personal documents (`PDOC`) on a connected Kindle, resolves valid
//! 10-character Kindle `B…` ASINs through a tiered confidence pipeline (embedded `B…` ASIN →
//! offline Calibre/Queue hints → Open Library edition-verified lookup), enforces volume/author/
//! duplicate-ASIN/reading-progress safety guards, and produces non-destructive `KfxMetadataPatch`
//! batches that flip `cde_content_type` to `EBOK` and refresh lockscreen thumbnails.

use crate::engine::{
    device::RemoteBookEntry,
    kfx::KfxMetadataPatch,
    metadata::{
        AsinLookupMatch, clean_search_title, extract_series_from_text,
        lookup_kindle_asin_match_with_base, normalize_asin, normalize_author_for_search,
        normalize_isbn, normalize_series_index, normalize_volume_lookup_query,
        text_matches_exact_volume, token_overlap_score,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering},
    },
};

/// Offline hint collected from the user's Queue or Calibre library (already having a real `B…` ASIN).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PdocLocalHint {
    pub title: String,
    pub author: String,
    pub series: String,
    pub series_index: String,
    pub asin: String,
    pub isbn: String,
    pub publisher: String,
    pub source_label: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum PdocMatchConfidence {
    /// Manually entered/pasted valid `B…` ASIN (always explicit user intent).
    Manual,
    /// Embedded `B…` ASIN already inside a `PDOC` KFX, or exact offline Calibre/Queue match.
    Exact,
    /// High-confidence edition-verified online match with strong title + author + volume agreement.
    High,
    /// Candidate found, but requires explicit user verification (unchecked by default).
    NeedsReview,
    /// No trustworthy Kindle `B…` ASIN matched (user can paste one inline or skip).
    #[default]
    NoMatch,
}

impl PdocMatchConfidence {
    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::Manual => "Manual ASIN",
            Self::Exact => "Exact match",
            Self::High => "High match",
            Self::NeedsReview => "Needs review",
            Self::NoMatch => "No match",
        }
    }

    pub const fn is_auto_selectable(self) -> bool {
        matches!(self, Self::Manual | Self::Exact | Self::High)
    }

    fn sort_rank(self) -> u8 {
        match self {
            Self::Exact => 0,
            Self::High => 1,
            Self::Manual => 2,
            Self::NeedsReview => 3,
            Self::NoMatch => 4,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct PdocUpgradeCandidate {
    pub documents_path: String,
    pub filename: String,
    pub title: String,
    pub author: String,
    pub series: String,
    pub series_index: String,
    pub current_asin: String,
    pub current_cde: String,
    pub is_comic: bool,
    pub reading_progress_pct: Option<u8>,
    pub is_finished: bool,
    pub has_opened: bool,
    /// Validated 10-character Kindle `B…` ASIN ready to apply.
    pub proposed_asin: Option<String>,
    pub matched_title: String,
    pub matched_author: String,
    pub matched_publisher: String,
    pub source: String,
    pub confidence: PdocMatchConfidence,
    pub reason: String,
    pub warning: Option<String>,
    pub enabled: bool,
}

impl PdocUpgradeCandidate {
    /// Returns `true` when the user is mid-book (opened, progress between 1% and 97%, not finished),
    /// where switching `PDOC → EBOK` would reset Kindle's tracked reading position.
    pub fn has_active_reading_progress(&self) -> bool {
        self.has_opened
            && !self.is_finished
            && self.reading_progress_pct.is_some_and(|p| p > 0 && p < 98)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct PdocUpgradePlan {
    pub items: Vec<PdocUpgradeCandidate>,
    pub skipped_already_ebok: usize,
    pub skipped_non_kfx: usize,
    pub skipped_drm: usize,
    /// Existing normalized `B…` ASINs already present on other `EBOK` books on this Kindle,
    /// retained so live manual overrides in the modal can detect conflicts immediately.
    pub existing_device_eboks: Vec<String>,
    /// When true, also fills missing `author` / `publisher` on Kindle from the matched record.
    pub fill_missing_metadata: bool,
}

impl PdocUpgradePlan {
    pub fn selected_count(&self) -> usize {
        self.items
            .iter()
            .filter(|it| it.enabled && it.proposed_asin.is_some())
            .count()
    }

    pub fn ready_count(&self) -> usize {
        self.items
            .iter()
            .filter(|it| {
                it.proposed_asin.is_some()
                    && matches!(
                        it.confidence,
                        PdocMatchConfidence::Exact
                            | PdocMatchConfidence::High
                            | PdocMatchConfidence::Manual
                    )
            })
            .count()
    }

    pub fn review_count(&self) -> usize {
        self.items
            .iter()
            .filter(|it| it.confidence == PdocMatchConfidence::NeedsReview)
            .count()
    }

    pub fn no_match_count(&self) -> usize {
        self.items
            .iter()
            .filter(|it| it.confidence == PdocMatchConfidence::NoMatch)
            .count()
    }
}

/// Returns `true` when `entry` is a DRM-free `.kfx` file that is currently a `PDOC`
/// (either explicitly marked `PDOC`, or lacking a valid 10-character Kindle `B…` ASIN).
pub fn is_pdoc_kfx_entry(entry: &RemoteBookEntry) -> bool {
    if !is_kfx_entry(entry) || entry.is_drm_protected {
        return false;
    }
    let cde = entry.cde_content_type.trim();
    if cde.eq_ignore_ascii_case("PDOC") {
        return true;
    }
    if cde.eq_ignore_ascii_case("EBOK") || cde.eq_ignore_ascii_case("MAGZ") {
        return entry.asin.as_deref().and_then(normalize_asin).is_none();
    }
    // Unknown/legacy cache entry without explicit CDE type: treat as PDOC unless it already has a B-ASIN.
    entry.asin.as_deref().and_then(normalize_asin).is_none()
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
fn match_against_local_hints(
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
fn classify_online_match(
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
        let reason = if m.is_kindle_edition {
            "Kindle/eBook edition verified on Open Library".to_owned()
        } else if m.edition_verified {
            "Edition ASIN matched on Open Library".to_owned()
        } else {
            "Exact title & author match on Open Library".to_owned()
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

/// Build a full `PDOC → EBOK` upgrade plan for all (or selected) DRM-free KFX `PDOC` books on the
/// Kindle, using offline local hints first and bounded-parallel Open Library lookup for the rest.
pub fn build_pdoc_upgrade_plan<F>(
    books: &[RemoteBookEntry],
    target_paths: Option<&[String]>,
    local_hints: &[PdocLocalHint],
    cancel: Option<&AtomicBool>,
    on_progress: F,
) -> PdocUpgradePlan
where
    F: FnMut(usize, usize, &str) + Send,
{
    build_pdoc_upgrade_plan_with_base(
        books,
        target_paths,
        local_hints,
        Some("https://openlibrary.org"),
        cancel,
        on_progress,
    )
}

/// Testable variant allowing a custom Open Library `base_url` (or `None` for purely offline matching).
pub fn build_pdoc_upgrade_plan_with_base<F>(
    books: &[RemoteBookEntry],
    target_paths: Option<&[String]>,
    local_hints: &[PdocLocalHint],
    online_base_url: Option<&str>,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> PdocUpgradePlan
where
    F: FnMut(usize, usize, &str) + Send,
{
    let mut skipped_already_ebok = 0usize;
    let mut skipped_non_kfx = 0usize;
    let mut skipped_drm = 0usize;

    // Collect every B-ASIN already used by an EBOK book on this Kindle for collision checks.
    let mut existing_ebok_set: HashSet<String> = HashSet::new();
    for entry in books {
        if is_kfx_entry(entry)
            && !is_pdoc_kfx_entry(entry)
            && let Some(asin) = entry.asin.as_deref().and_then(normalize_asin)
        {
            existing_ebok_set.insert(asin);
        }
    }

    let target_filter: Option<HashSet<String>> = target_paths.map(|paths| {
        paths
            .iter()
            .map(|p| p.replace('\\', "/").trim_matches('/').to_ascii_lowercase())
            .collect()
    });

    let mut targets: Vec<&RemoteBookEntry> = Vec::new();
    for entry in books {
        let doc_path = entry_documents_path(entry);
        if let Some(ref filter) = target_filter {
            let norm_doc = doc_path
                .replace('\\', "/")
                .trim_matches('/')
                .to_ascii_lowercase();
            let norm_rel = entry
                .relative_path
                .replace('\\', "/")
                .trim_matches('/')
                .to_ascii_lowercase();
            let norm_fn = entry.filename.to_ascii_lowercase();
            if !filter.contains(&norm_doc)
                && !filter.contains(&norm_rel)
                && !filter.contains(&norm_fn)
            {
                continue;
            }
        }
        if !is_kfx_entry(entry) {
            skipped_non_kfx += 1;
            continue;
        }
        if entry.is_drm_protected {
            skipped_drm += 1;
            continue;
        }
        if !is_pdoc_kfx_entry(entry) {
            skipped_already_ebok += 1;
            continue;
        }
        targets.push(entry);
    }

    let total = targets.len();
    let mut items: Vec<PdocUpgradeCandidate> = Vec::with_capacity(total);
    let mut online_indices: Vec<usize> = Vec::new();
    let mut local_matched_done = 0usize;

    // Tier 1: Instant offline checks (embedded B-ASIN on PDOC, then Calibre/Queue local hints)
    for entry in &targets {
        let documents_path = entry_documents_path(entry);
        let display_title = if !entry.title.trim().is_empty() {
            entry.title.trim().to_owned()
        } else {
            clean_filename_stem(&entry.filename)
        };
        let current_asin = entry.asin.clone().unwrap_or_default();
        let current_cde = if entry.cde_content_type.trim().is_empty() {
            "PDOC".to_owned()
        } else {
            entry.cde_content_type.trim().to_ascii_uppercase()
        };

        let mut cand = PdocUpgradeCandidate {
            documents_path,
            filename: entry.filename.clone(),
            title: display_title.clone(),
            author: entry.author.trim().to_owned(),
            series: entry.series.trim().to_owned(),
            series_index: entry.series_index.trim().to_owned(),
            current_asin: current_asin.clone(),
            current_cde,
            is_comic: entry.is_comic,
            reading_progress_pct: entry.reading_progress_pct,
            is_finished: entry.is_finished,
            has_opened: entry.has_opened,
            ..Default::default()
        };

        // 1a. KFX already has a valid 10-char Kindle B-ASIN, just stamped as PDOC!
        if let Some(existing_b) = normalize_asin(&current_asin) {
            cand.proposed_asin = Some(existing_b);
            cand.matched_title = display_title.clone();
            cand.matched_author = entry.author.trim().to_owned();
            cand.source = "Embedded in KFX".to_owned();
            cand.confidence = PdocMatchConfidence::Exact;
            cand.reason = "Valid Kindle ASIN already inside this PDOC file".to_owned();
            local_matched_done += 1;
            on_progress(local_matched_done, total, &display_title);
            items.push(cand);
            continue;
        }

        // 1b. Match offline against Calibre library / Queue hints
        if let Some((asin, conf, src, reason, m_title, m_author)) =
            match_against_local_hints(entry, &display_title, local_hints)
        {
            cand.proposed_asin = Some(asin);
            cand.source = src;
            cand.confidence = conf;
            cand.reason = reason;
            cand.matched_title = m_title;
            cand.matched_author = m_author;
            // If exact local match, skip online lookup; if partial NeedsReview, let online try to beat it!
            if conf == PdocMatchConfidence::Exact {
                local_matched_done += 1;
                on_progress(local_matched_done, total, &display_title);
                items.push(cand);
                continue;
            }
        }

        let idx = items.len();
        items.push(cand);
        online_indices.push(idx);
    }

    // Tier 2: Bounded-parallel online lookup (up to 4 concurrent workers) for remaining PDOCs
    if let Some(base_url) = online_base_url
        && !online_indices.is_empty()
    {
        let worker_count = online_indices.len().min(4);
        let next_job = AtomicUsize::new(0);
        let completed = AtomicUsize::new(local_matched_done);
        let progress_lock = Arc::new(Mutex::new(&mut on_progress));
        let results: Mutex<Vec<(usize, AsinLookupMatch)>> =
            Mutex::new(Vec::with_capacity(online_indices.len()));

        std::thread::scope(|scope| {
            for _ in 0..worker_count {
                let next_job_ref = &next_job;
                let completed_ref = &completed;
                let progress_ref = Arc::clone(&progress_lock);
                let results_ref = &results;
                let targets_ref = &targets;
                let items_ref = &items;
                let online_ref = &online_indices;

                scope.spawn(move || {
                    loop {
                        if cancel.is_some_and(|c| c.load(AtomicOrdering::Relaxed)) {
                            break;
                        }
                        let slot = next_job_ref.fetch_add(1, AtomicOrdering::Relaxed);
                        if slot >= online_ref.len() {
                            break;
                        }
                        let item_idx = online_ref[slot];
                        let entry = targets_ref[item_idx];
                        let title = &items_ref[item_idx].title;
                        let existing_isbn = normalize_isbn(&entry.description).unwrap_or_default();
                        let lookup = lookup_kindle_asin_match_with_base(
                            base_url,
                            title,
                            &entry.author,
                            &entry.series,
                            &entry.series_index,
                            &existing_isbn,
                        );
                        results_ref.lock().unwrap().push((item_idx, lookup));
                        let done = completed_ref.fetch_add(1, AtomicOrdering::Relaxed) + 1;
                        if let Ok(mut cb) = progress_ref.lock() {
                            cb(done, total, title);
                        }
                    }
                });
            }
        });

        for (item_idx, lookup) in results.into_inner().unwrap() {
            let entry = targets[item_idx];
            let (asin_opt, conf, reason) = classify_online_match(entry, &lookup);
            let item = &mut items[item_idx];
            // Only replace an existing partial local match if online produced an equal-or-better confidence!
            let online_wins = item.proposed_asin.is_none()
                || (asin_opt.is_some() && conf.sort_rank() <= item.confidence.sort_rank());
            if online_wins {
                item.proposed_asin = asin_opt;
                item.confidence = conf;
                item.reason = reason;
                item.source = lookup.source;
                item.matched_title = lookup.matched_title;
                item.matched_author = lookup.matched_author;
                item.matched_publisher = lookup.matched_publisher;
            }
        }
    } else {
        for &idx in &online_indices {
            if items[idx].proposed_asin.is_none() {
                items[idx].confidence = PdocMatchConfidence::NoMatch;
                items[idx].reason =
                    "Offline — paste a 10-character B… Kindle ASIN or Amazon URL below".to_owned();
            }
        }
    }

    let mut existing_device_eboks: Vec<String> = existing_ebok_set.into_iter().collect();
    existing_device_eboks.sort();

    let mut plan = PdocUpgradePlan {
        items,
        skipped_already_ebok,
        skipped_non_kfx,
        skipped_drm,
        existing_device_eboks,
        fill_missing_metadata: false,
    };

    finalize_pdoc_upgrade_plan(&mut plan, true);
    plan
}

/// Apply safety guards (intra-batch duplicate ASIN collisions, conflicts with existing EBOK books on
/// the Kindle, and active mid-book reading progress warnings) and optionally compute initial default
/// checkbox selections & sort order.
pub fn finalize_pdoc_upgrade_plan(plan: &mut PdocUpgradePlan, set_initial_selection: bool) {
    let existing_eboks: HashSet<String> = plan
        .existing_device_eboks
        .iter()
        .map(|s| s.to_ascii_uppercase())
        .collect();

    // Count proposed ASIN frequency across the plan to detect multi-volume collisions!
    let mut asin_counts: HashMap<String, usize> = HashMap::new();
    for item in &plan.items {
        if let Some(ref asin) = item.proposed_asin {
            *asin_counts.entry(asin.to_ascii_uppercase()).or_insert(0) += 1;
        }
    }

    for item in &mut plan.items {
        let mut warnings: Vec<String> = Vec::new();
        let mut has_collision = false;

        if let Some(ref asin) = item.proposed_asin {
            let upper = asin.to_ascii_uppercase();
            if asin_counts.get(&upper).copied().unwrap_or(0) > 1 {
                has_collision = true;
                warnings.push(
                    "Same ASIN matched multiple PDOC books — verify each volume's ASIN".to_owned(),
                );
                if item.confidence != PdocMatchConfidence::Manual {
                    item.confidence = PdocMatchConfidence::NeedsReview;
                }
            }
            if existing_eboks.contains(&upper) {
                has_collision = true;
                warnings.push(
                    "This ASIN is already used by another EBOK book on your Kindle".to_owned(),
                );
                if item.confidence != PdocMatchConfidence::Manual {
                    item.confidence = PdocMatchConfidence::NeedsReview;
                }
            }
        }

        let mid_read = item.has_active_reading_progress();
        if mid_read {
            let pct = item.reading_progress_pct.unwrap_or(0);
            warnings.push(format!(
                "Currently reading ({pct}%) — switching PDOC → EBOK resets Kindle progress"
            ));
        }

        item.warning = (!warnings.is_empty()).then(|| warnings.join(" · "));

        if set_initial_selection {
            item.enabled = item.proposed_asin.is_some()
                && item.confidence.is_auto_selectable()
                && !has_collision
                && !mid_read;
        } else if item.proposed_asin.is_none() || has_collision {
            item.enabled = false;
        }
    }

    if set_initial_selection {
        plan.items.sort_by(|a, b| {
            a.confidence
                .sort_rank()
                .cmp(&b.confidence.sort_rank())
                .then_with(|| {
                    a.title
                        .to_ascii_lowercase()
                        .cmp(&b.title.to_ascii_lowercase())
                })
                .then_with(|| a.documents_path.cmp(&b.documents_path))
        });
    }
}

/// Apply a live manual ASIN or Amazon URL edit from the modal for row `idx`, re-checking collisions
/// across the whole plan without reordering rows under the user's cursor.
pub fn apply_manual_asin_override(plan: &mut PdocUpgradePlan, idx: usize, raw_input: &str) {
    let Some(item) = plan.items.get_mut(idx) else {
        return;
    };
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        item.proposed_asin = None;
        item.confidence = PdocMatchConfidence::NoMatch;
        item.source = String::new();
        item.reason = "Paste a 10-character B… Kindle ASIN or Amazon product URL".to_owned();
        item.enabled = false;
    } else if let Some(asin) = normalize_asin(trimmed) {
        item.proposed_asin = Some(asin);
        item.confidence = PdocMatchConfidence::Manual;
        item.source = "Manual".to_owned();
        item.reason = "Valid Kindle ASIN entered manually".to_owned();
        item.enabled = true;
    } else {
        item.proposed_asin = None;
        item.confidence = PdocMatchConfidence::NoMatch;
        item.source = "Manual".to_owned();
        item.reason = "Not a valid Kindle ASIN — must be 10 characters starting with B (e.g. B00B7NPRY8) or an Amazon URL".to_owned();
        item.enabled = false;
    }
    finalize_pdoc_upgrade_plan(plan, false);
}

/// Build minimal, non-destructive `(documents_path, KfxMetadataPatch)` pairs for all selected rows.
/// Always preserves existing titles, series, tags, and layout; only writes `asin` (which flips
/// `cde_content_type` to `EBOK`) plus optional missing `author` / `publisher` when opted in.
pub fn collect_selected_pdoc_patches(plan: &PdocUpgradePlan) -> Vec<(String, KfxMetadataPatch)> {
    let mut out = Vec::new();
    for item in &plan.items {
        if !item.enabled {
            continue;
        }
        let Some(asin) = item.proposed_asin.as_deref().and_then(normalize_asin) else {
            continue;
        };
        let fill_author = plan.fill_missing_metadata
            && is_empty_or_unknown_author(&item.author)
            && !is_empty_or_unknown_author(&item.matched_author);
        let fill_publisher =
            plan.fill_missing_metadata && !item.matched_publisher.trim().is_empty();
        let patch = KfxMetadataPatch {
            asin: Some(asin),
            author: fill_author.then(|| item.matched_author.clone()),
            publisher: fill_publisher.then(|| item.matched_publisher.clone()),
            ..KfxMetadataPatch::default()
        };
        out.push((item.documents_path.clone(), patch));
    }
    out
}

/// Helper to compare two confidence levels for UI sorting/summaries.
#[allow(dead_code)]
pub fn cmp_confidence(a: PdocMatchConfidence, b: PdocMatchConfidence) -> Ordering {
    a.sort_rank().cmp(&b.sort_rank())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn make_remote(
        filename: &str,
        title: &str,
        author: &str,
        asin: Option<&str>,
        cde: &str,
    ) -> RemoteBookEntry {
        RemoteBookEntry {
            filename: filename.to_owned(),
            relative_path: filename.to_owned(),
            documents_path: format!("Kindle Thing/{filename}"),
            in_kindle_thing: true,
            title: title.to_owned(),
            author: author.to_owned(),
            format: "KFX".to_owned(),
            asin: asin.map(str::to_owned),
            cde_content_type: cde.to_owned(),
            ..Default::default()
        }
    }

    fn spawn_mock_ol_server(
        routes: Vec<(String, String)>,
    ) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            listener
                .set_nonblocking(false)
                .expect("blocking mock listener");
            for _ in 0..routes.len().max(1) * 4 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(500)));
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                if path == "/__shutdown" {
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                    break;
                }
                let body = routes
                    .iter()
                    .find(|(needle, _)| path.contains(needle.as_str()))
                    .map(|(_, b)| b.as_str())
                    .unwrap_or(r#"{"docs":[],"entries":[]}"#);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn offline_pdoc_upgrade_uses_embedded_b_asin_and_local_hints_with_volume_guard() {
        let mut pdoc_with_b = make_remote(
            "Dune.kfx",
            "Dune",
            "Frank Herbert",
            Some("B00B7NPRY8"),
            "PDOC",
        );
        pdoc_with_b.is_finished = true;

        let already_ebok = make_remote(
            "Foundation.kfx",
            "Foundation",
            "Isaac Asimov",
            Some("B000FC1PWQ"),
            "EBOK",
        );

        let mut vol1 = make_remote(
            "Death-Note-01.kfx",
            "Death Note, Vol. 01: Boredom",
            "Ohba, Tsugumi",
            Some("X29CAADMF8H0CZO0NF1PI9QERM58XQIL"),
            "PDOC",
        );
        vol1.series = "Death Note".into();
        vol1.series_index = "1".into();

        let mut vol2 = make_remote(
            "Death-Note-02.kfx",
            "Death Note, Vol. 02: Confluence",
            "Ohba, Tsugumi",
            Some("CEUO9IKLML8I4G65ALKE9VACRASMVZ33"),
            "PDOC",
        );
        vol2.series = "Death Note".into();
        vol2.series_index = "2".into();

        // Only Vol. 1 exists in Calibre — Vol. 2 MUST NOT steal Vol. 1's ASIN!
        let hints = vec![PdocLocalHint {
            title: "Death Note, Vol. 1".into(),
            author: "Tsugumi Ohba".into(),
            series: "Death Note".into(),
            series_index: "1".into(),
            asin: "B00F3HF11A".into(),
            isbn: String::new(),
            publisher: "VIZ Media".into(),
            source_label: "Calibre Library".into(),
        }];

        let plan = build_pdoc_upgrade_plan_with_base(
            &[pdoc_with_b, already_ebok, vol1, vol2],
            None,
            &hints,
            None,
            None,
            |_, _, _| {},
        );

        assert_eq!(plan.skipped_already_ebok, 1);
        assert_eq!(plan.items.len(), 3);

        let dune = plan
            .items
            .iter()
            .find(|i| i.filename == "Dune.kfx")
            .unwrap();
        assert_eq!(dune.confidence, PdocMatchConfidence::Exact);
        assert_eq!(dune.proposed_asin.as_deref(), Some("B00B7NPRY8"));
        assert_eq!(dune.source, "Embedded in KFX");
        assert!(dune.enabled);

        let dn1 = plan
            .items
            .iter()
            .find(|i| i.filename == "Death-Note-01.kfx")
            .unwrap();
        assert_eq!(dn1.confidence, PdocMatchConfidence::Exact);
        assert_eq!(dn1.proposed_asin.as_deref(), Some("B00F3HF11A"));
        assert_eq!(dn1.source, "Calibre Library");
        assert!(dn1.enabled);

        let dn2 = plan
            .items
            .iter()
            .find(|i| i.filename == "Death-Note-02.kfx")
            .unwrap();
        assert_eq!(dn2.confidence, PdocMatchConfidence::NoMatch);
        assert_eq!(dn2.proposed_asin, None);
        assert!(!dn2.enabled);
    }

    #[test]
    fn online_match_detects_collisions_active_progress_and_manual_overrides() {
        let (base_url, handle) = spawn_mock_ol_server(vec![
            (
                "title=Project+Hail+Mary".into(),
                r#"{"docs":[{"key":"/works/OL1W","title":"Project Hail Mary","author_name":["Andy Weir"],"isbn":["9780593135204"],"id_amazon":["B08FHBV4ZX"]}]}"#.into(),
            ),
            (
                "/works/OL1W/editions.json".into(),
                r#"{"entries":[{"physical_format":"Kindle Edition","publishers":["Ballantine Books"],"identifiers":{"amazon":["B08FHBV4ZX"]}}]}"#.into(),
            ),
            (
                "title=Berserk".into(),
                r#"{"docs":[{"key":"/works/OL2W","title":"Berserk Vol. 1","author_name":["Kentaro Miura"],"id_amazon":["B073ZJV2VG"]}]}"#.into(),
            ),
            (
                "/works/OL2W/editions.json".into(),
                r#"{"entries":[{"physical_format":"Kindle Edition","publishers":["Dark Horse"],"identifiers":{"amazon":["B073ZJV2VG"]}}]}"#.into(),
            ),
        ]);

        // 1. Mid-read novel (45%) -> High match, but unchecked by default with progress warning!
        let mut phm = make_remote(
            "Project Hail Mary.kfx",
            "Project Hail Mary",
            "Weir, Andy",
            None,
            "PDOC",
        );
        phm.has_opened = true;
        phm.reading_progress_pct = Some(45);

        // 2. Two PDOC copies that accidentally collide on the same ASIN -> BOTH downgraded to NeedsReview!
        let b1 = make_remote(
            "Berserk Vol. 1 (copy A).kfx",
            "Berserk Vol. 1",
            "Kentaro Miura",
            None,
            "PDOC",
        );
        let b2 = make_remote(
            "Berserk Vol. 1 (copy B).kfx",
            "Berserk Vol. 1",
            "Kentaro Miura",
            None,
            "PDOC",
        );

        let mut plan = build_pdoc_upgrade_plan_with_base(
            &[phm, b1, b2],
            None,
            &[],
            Some(&base_url),
            None,
            |_, _, _| {},
        );
        let _ = ureq::get(&format!("{base_url}/__shutdown")).call();
        let _ = handle.join();

        let phm_item = plan
            .items
            .iter()
            .find(|i| i.filename == "Project Hail Mary.kfx")
            .unwrap();
        assert_eq!(phm_item.confidence, PdocMatchConfidence::High);
        assert_eq!(phm_item.proposed_asin.as_deref(), Some("B08FHBV4ZX"));
        assert!(
            !phm_item.enabled,
            "mid-read book must require explicit opt-in"
        );
        assert!(
            phm_item
                .warning
                .as_deref()
                .is_some_and(|w| w.contains("45%"))
        );

        let b1_idx = plan
            .items
            .iter()
            .position(|i| i.filename == "Berserk Vol. 1 (copy A).kfx")
            .unwrap();
        let b2_idx = plan
            .items
            .iter()
            .position(|i| i.filename == "Berserk Vol. 1 (copy B).kfx")
            .unwrap();
        assert_eq!(
            plan.items[b1_idx].confidence,
            PdocMatchConfidence::NeedsReview
        );
        assert_eq!(
            plan.items[b2_idx].confidence,
            PdocMatchConfidence::NeedsReview
        );
        assert!(!plan.items[b1_idx].enabled);
        assert!(!plan.items[b2_idx].enabled);
        assert!(
            plan.items[b1_idx]
                .warning
                .as_deref()
                .is_some_and(|w| w.contains("Same ASIN"))
        );

        // Manually override copy B with a distinct Amazon URL -> clears collision on BOTH!
        apply_manual_asin_override(
            &mut plan,
            b2_idx,
            "https://www.amazon.com/dp/B073ZKH123/ref=sr_1_1",
        );
        assert_eq!(
            plan.items[b2_idx].proposed_asin.as_deref(),
            Some("B073ZKH123")
        );
        assert_eq!(plan.items[b2_idx].confidence, PdocMatchConfidence::Manual);
        assert!(plan.items[b2_idx].enabled);
        assert!(plan.items[b1_idx].warning.is_none());

        let patches = collect_selected_pdoc_patches(&plan);
        assert_eq!(patches.len(), 1);
        assert_eq!(patches[0].1.asin.as_deref(), Some("B073ZKH123"));
        assert!(patches[0].1.title.is_none(), "must preserve existing title");
        assert!(
            patches[0].1.author.is_none(),
            "must preserve existing author by default"
        );
    }
}
