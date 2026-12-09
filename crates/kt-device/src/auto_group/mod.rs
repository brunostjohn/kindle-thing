//! Smart on-device Kindle Series Auto-Grouper.
//!
//! Scans DRM-free `.kfx` books on the Kindle, detects series clusters from existing `$490`
//! metadata, titles, and filenames (including trailing volume numbers across multi-book prefixes),
//! skips already-grouped clusters, and generates in-place `KfxMetadataPatch` proposals.

mod extract;
#[cfg(test)]
mod tests;

use crate::device::RemoteBookEntry;
use extract::{
    DetectionSource, ExtractedCandidate, cmp_series_index, extract_candidate_for_entry,
    is_empty_or_unknown_author, is_kfx_entry, natural_cmp_ci, pick_canonical_author,
    pick_canonical_series_name,
};
use kt_core::{serde_util::default_true, settings::SeriesTitleFormat, text::clean_filename_stem};
use kt_kfx::kfx::KfxMetadataPatch;
use kt_metadata::{normalize_series_index, resolve_series_kfx_metadata};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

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
