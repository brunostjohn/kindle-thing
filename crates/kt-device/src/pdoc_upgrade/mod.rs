//! Graceful on-device `PDOC → EBOK` KFX upgrader.
//!
//! Scans DRM-free `.kfx` personal documents (`PDOC`) on a connected Kindle, resolves valid
//! 10-character Kindle `B…` ASINs through a tiered confidence pipeline (embedded `B…` ASIN →
//! offline Calibre/Queue hints → Open Library edition-verified lookup), enforces volume/author/
//! duplicate-ASIN/reading-progress safety guards, and produces non-destructive `KfxMetadataPatch`
//! batches that flip `cde_content_type` to `EBOK` and refresh lockscreen thumbnails.

mod matching;
mod planner;
#[cfg(test)]
mod tests;

pub use planner::{
    build_pdoc_upgrade_plan, build_pdoc_upgrade_plan_with_base,
    build_pdoc_upgrade_plan_with_options,
};

use crate::device::RemoteBookEntry;
use kt_kfx::kfx::KfxMetadataPatch;
use kt_metadata::normalize_asin;
use matching::{is_empty_or_unknown_author, is_kfx_entry};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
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

    pub(super) fn sort_rank(self) -> u8 {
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
    /// `Some(true)` when Amazon's cover CDN returned a real JPEG/PNG (`>= 1 KB`);
    /// `Some(false)` when Amazon returned a 43-byte placeholder GIF / 404 (blank cover on MTP Kindles).
    #[serde(default)]
    pub cover_verified: Option<bool>,
    /// `true` when the matched ASIN appears to belong to a different language edition.
    #[serde(default)]
    pub language_mismatch: bool,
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
    /// `Some(false)` on modern MTP Kindles (Scribe Colorsoft / Colorsoft / PW12) where
    /// `system/thumbnails/` is hidden and `EBOK` books rely solely on Amazon's cover servers.
    #[serde(default)]
    pub supports_system_thumbnails: Option<bool>,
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

    let is_mtp_no_thumbs = plan.supports_system_thumbnails == Some(false);

    for item in &mut plan.items {
        let mut warnings: Vec<String> = Vec::new();
        let mut has_collision = false;
        let mut has_cover_blocker = false;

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
            if item.cover_verified == Some(false) {
                has_cover_blocker = true;
                warnings.push(if is_mtp_no_thumbs {
                    "Amazon returned no cover for this ASIN — on MTP Kindles, EBOK ignores embedded covers and shows blank; keep as PDOC instead".to_owned()
                } else {
                    "Amazon returned no cover image (43B placeholder) for this ASIN — verify before switching to EBOK".to_owned()
                });
                if item.confidence != PdocMatchConfidence::Manual {
                    item.confidence = PdocMatchConfidence::NeedsReview;
                }
            }
            if item.language_mismatch {
                warnings.push(
                    "Matched ASIN appears to be a different language edition — verify cover language".to_owned(),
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
                "Currently reading ({pct}%) — verify position after upgrading (in-place KFX patch keeps .sdr files)"
            ));
        }

        item.warning = (!warnings.is_empty()).then(|| warnings.join(" · "));

        if set_initial_selection {
            item.enabled = item.proposed_asin.is_some()
                && item.confidence.is_auto_selectable()
                && !has_collision
                && !has_cover_blocker
                && !item.language_mismatch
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
        item.reason = "Paste a 10-character B0… Kindle ASIN or Amazon product URL".to_owned();
        item.cover_verified = None;
        item.language_mismatch = false;
        item.enabled = false;
    } else if let Some(asin) = normalize_asin(trimmed) {
        item.proposed_asin = Some(asin);
        item.confidence = PdocMatchConfidence::Manual;
        item.source = "Manual".to_owned();
        item.reason = "Valid Kindle ASIN entered manually".to_owned();
        item.cover_verified = None;
        item.language_mismatch = false;
        item.enabled = true;
    } else {
        item.proposed_asin = None;
        item.confidence = PdocMatchConfidence::NoMatch;
        item.source = "Manual".to_owned();
        item.reason = "Not a valid Kindle ASIN — must be 10 characters starting with B0 (e.g. B00B7NPRY8) or an Amazon URL".to_owned();
        item.cover_verified = None;
        item.language_mismatch = false;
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
pub fn cmp_confidence(a: PdocMatchConfidence, b: PdocMatchConfidence) -> Ordering {
    a.sort_rank().cmp(&b.sort_rank())
}
