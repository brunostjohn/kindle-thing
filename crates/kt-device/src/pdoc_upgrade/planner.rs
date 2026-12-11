//! Plan builder orchestrating offline hints and bounded-parallel Open Library lookup.

use super::{
    PdocLocalHint, PdocMatchConfidence, PdocUpgradeCandidate, PdocUpgradePlan,
    finalize_pdoc_upgrade_plan, is_pdoc_kfx_entry,
    matching::{
        classify_online_match, entry_documents_path, is_kfx_entry, match_against_local_hints,
    },
};
use crate::device::RemoteBookEntry;
use kt_core::text::clean_filename_stem;
use kt_metadata::{
    AMAZON_COVER_CDN_BASE, AsinCoverStatus, AsinLookupEndpoints, AsinLookupMatch, GOODREADS_BASE,
    lookup_kindle_asin_match_with_endpoints, normalize_asin, normalize_isbn,
    verify_amazon_cover_asin_with_base,
};
use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering},
    },
};

/// Build a full `PDOC → EBOK` upgrade plan for all (or selected) DRM-free KFX `PDOC` books on the
/// Kindle, using offline local hints first and bounded-parallel Open Library + Goodreads + Amazon
/// cover CDN verification for the rest.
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
    build_pdoc_upgrade_plan_with_options(
        books,
        target_paths,
        local_hints,
        Some(&AsinLookupEndpoints::PROD),
        None,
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
    on_progress: F,
) -> PdocUpgradePlan
where
    F: FnMut(usize, usize, &str) + Send,
{
    let custom_endpoints = online_base_url.map(|base| {
        let is_prod = base.to_ascii_lowercase().contains("openlibrary.org");
        AsinLookupEndpoints {
            open_library_base: base,
            goodreads_base: is_prod.then_some(GOODREADS_BASE),
            amazon_cover_base: is_prod.then_some(AMAZON_COVER_CDN_BASE),
        }
    });
    build_pdoc_upgrade_plan_with_options(
        books,
        target_paths,
        local_hints,
        custom_endpoints.as_ref(),
        None,
        cancel,
        on_progress,
    )
}

/// Full-featured plan builder with explicit lookup endpoints and MTP `supports_system_thumbnails`
/// device awareness so placeholder/unlisted ASINs are never auto-upgraded into blank-cover `EBOK`s.
pub fn build_pdoc_upgrade_plan_with_options<F>(
    books: &[RemoteBookEntry],
    target_paths: Option<&[String]>,
    local_hints: &[PdocLocalHint],
    endpoints: Option<&AsinLookupEndpoints<'_>>,
    supports_system_thumbnails: Option<bool>,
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

    // Tier 2: Bounded-parallel online lookup (up to 4 concurrent workers) for remaining PDOCs,
    // plus live Amazon cover verification for local/embedded ASINs when online cover check is enabled.
    let amazon_cover_base = endpoints.and_then(|ep| ep.amazon_cover_base);
    if let Some(cover_base) = amazon_cover_base {
        let local_to_verify: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(idx, it)| !online_indices.contains(idx) && it.proposed_asin.is_some())
            .map(|(idx, _)| idx)
            .collect();
        if !local_to_verify.is_empty() {
            let agent = ureq::Agent::config_builder()
                .timeout_global(Some(std::time::Duration::from_secs(5)))
                .timeout_connect(Some(std::time::Duration::from_secs(3)))
                .user_agent(kt_metadata::USER_AGENT)
                .build()
                .into();
            for idx in local_to_verify {
                if cancel.is_some_and(|c| c.load(AtomicOrdering::Relaxed)) {
                    break;
                }
                if let Some(ref asin) = items[idx].proposed_asin {
                    match verify_amazon_cover_asin_with_base(&agent, cover_base, asin) {
                        AsinCoverStatus::LiveCover { .. } => {
                            items[idx].cover_verified = Some(true);
                        }
                        AsinCoverStatus::NoCoverPlaceholder => {
                            items[idx].cover_verified = Some(false);
                        }
                        AsinCoverStatus::Unavailable => {}
                    }
                }
            }
        }
    }

    if let Some(ep) = endpoints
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
                        let lookup = lookup_kindle_asin_match_with_endpoints(
                            ep,
                            title,
                            &entry.author,
                            &entry.series,
                            &entry.series_index,
                            &existing_isbn,
                            &entry.language,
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
                item.cover_verified = lookup.cover_verified;
                item.language_mismatch = lookup.language_mismatch;
            }
        }
    } else {
        for &idx in &online_indices {
            if items[idx].proposed_asin.is_none() {
                items[idx].confidence = PdocMatchConfidence::NoMatch;
                items[idx].reason =
                    "Offline — paste a 10-character B0… Kindle ASIN or Amazon URL below".to_owned();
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
        supports_system_thumbnails,
    };

    finalize_pdoc_upgrade_plan(&mut plan, true);
    plan
}
