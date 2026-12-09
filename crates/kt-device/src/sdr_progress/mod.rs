//! Zero-dependency pure-Rust parser for Kindle `.sdr` reading-progress sidecars.
//!
//! Supports:
//! - Kindle KRDS binary format (`0x001AB126`) used across Kindle 5.x–5.20.x for
//!   KFX (`.yjf`), MOBI/AZW3 (`.mbp1`, `.mbpV2`, `.mbs`, `.azw3r`, `.azw3f`), and PDF (`.pdr`).
//! - Legacy PalmDB `.mbp` files (`DATA` / `BKMK` / `LPR` records).
//! - Small JSON and text/binary Ion sidecar blobs.

mod json_ion;
mod krds;
mod legacy_mbp;
#[cfg(test)]
mod tests;

use json_ion::{
    ION_BVM, parse_binary_ion_progress, parse_json_or_text_ion_progress, trim_ascii_whitespace,
};
use krds::{has_krds_magic, parse_krds_progress};
use legacy_mbp::{looks_like_legacy_mbp, parse_legacy_mbp_progress};
use serde::{Deserialize, Serialize};

/// Valid Unix epoch millisecond range (~2001-09-09 through 2100-01-01).
const MIN_EPOCH_MS: i64 = 1_000_000_000_000;
const MAX_EPOCH_MS: i64 = 4_102_444_800_000;

/// Valid Unix epoch second range (~2001-09-09 through 2100-01-01).
const MIN_EPOCH_SECS: i64 = 1_000_000_000;
const MAX_EPOCH_SECS: i64 = 4_102_444_800;

const FINISHED_PERCENT_THRESHOLD: u8 = 98;
const MAX_SIDECAR_TEXT_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdrReadingProgress {
    /// Reading progress percentage `0..=100` (when total length/PIDs/pages is known).
    pub percent: Option<u8>,
    /// True when the book has reached the end (`percent >= Some(98)` or explicit finished flag).
    pub is_finished: bool,
    /// True when the user has opened/started reading (`percent >= Some(1)` or `lpr_position > 0` or `last_read_epoch_ms.is_some()`).
    pub has_opened: bool,
    /// Raw extracted LPR/FPR position (KFX PID, MOBI byte offset, or PDF page index).
    pub lpr_position: Option<i64>,
    /// Last-read timestamp in Unix epoch milliseconds (if present in `.sdr`).
    pub last_read_epoch_ms: Option<u64>,
}

/// Priority score for selecting the best reading-progress sidecar file inside a `.sdr` folder.
///
/// Higher values indicate higher priority:
/// `.yjf` > `.mbp1` / `.mbpV2` > `.pdr` > `.mbs` > `.mbp` > `.azw3r` / `.azw3f`.
/// Returns `0` for non-progress files (and hidden dotfiles such as macOS `._*` entries).
pub fn progress_sidecar_priority(name: &str) -> u8 {
    let leaf = name.rsplit(['/', '\\']).next().unwrap_or(name).trim();
    if leaf.is_empty() || leaf.starts_with('.') {
        return 0;
    }
    let Some((stem, ext)) = leaf.rsplit_once('.') else {
        return 0;
    };
    if stem.is_empty() || ext.is_empty() {
        return 0;
    }
    match ext.to_ascii_lowercase().as_str() {
        "yjf" => 60,
        "mbp1" | "mbpv2" => 50,
        "pdr" => 40,
        "mbs" => 30,
        "mbp" => 20,
        "azw3r" => 15,
        "azw3f" => 10,
        _ => 0,
    }
}

/// Returns `true` when `name` is a recognized Kindle `.sdr` reading-progress sidecar filename.
pub fn is_progress_sidecar_filename(name: &str) -> bool {
    progress_sidecar_priority(name) > 0
}

/// Parse reading progress from a Kindle `.sdr` sidecar file's raw bytes.
///
/// When `total_units` is `Some(max)` with `max > 0` (total KFX PIDs, MOBI text bytes, or PDF pages),
/// computes `percent` (`0..=100`) and sets `is_finished` when either `lpr` or `fpr` reaches `>= 98%`.
pub fn parse_sdr_progress(
    filename: &str,
    bytes: &[u8],
    total_units: Option<i64>,
) -> Option<SdrReadingProgress> {
    if bytes.is_empty() {
        return None;
    }

    if has_krds_magic(bytes) {
        return parse_krds_progress(bytes, total_units);
    }

    if bytes.len() <= MAX_SIDECAR_TEXT_BYTES {
        let trimmed = trim_ascii_whitespace(bytes);
        if trimmed.first() == Some(&b'{')
            && let Some(progress) = parse_json_or_text_ion_progress(trimmed, total_units)
        {
            return Some(progress);
        }
        if bytes.starts_with(&ION_BVM)
            && let Some(progress) = parse_binary_ion_progress(bytes, total_units)
        {
            return Some(progress);
        }
    }

    let is_mbp_name = filename
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(filename)
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("mbp"));
    if is_mbp_name || looks_like_legacy_mbp(bytes) {
        return parse_legacy_mbp_progress(bytes, total_units);
    }

    None
}

pub(super) fn is_valid_epoch_ms(val: i64) -> bool {
    (MIN_EPOCH_MS..=MAX_EPOCH_MS).contains(&val)
}

pub(super) fn normalize_epoch_to_ms(val: i64) -> Option<u64> {
    if is_valid_epoch_ms(val) {
        Some(val as u64)
    } else if (MIN_EPOCH_SECS..=MAX_EPOCH_SECS).contains(&val) {
        Some((val as u64).saturating_mul(1000))
    } else {
        None
    }
}

fn compute_percent(pos: i64, total_units: Option<i64>) -> Option<u8> {
    let max = total_units.filter(|&m| m > 0)?;
    let clamped = pos.clamp(0, max);
    let pct = ((clamped as f64 / max as f64) * 100.0).round() as u8;
    Some(pct.min(100))
}

pub(super) fn finalize_progress(
    lpr_pos: Option<i64>,
    fpr_pos: Option<i64>,
    total_units: Option<i64>,
    last_read_epoch_ms: Option<u64>,
    explicit_percent: Option<u8>,
    explicit_finished: bool,
) -> Option<SdrReadingProgress> {
    let current_pos = lpr_pos.or(fpr_pos);
    let percent = explicit_percent
        .map(|p| p.min(100))
        .or_else(|| current_pos.and_then(|pos| compute_percent(pos, total_units)));
    let fpr_percent = fpr_pos.and_then(|pos| compute_percent(pos, total_units));

    if current_pos.is_none()
        && percent.is_none()
        && last_read_epoch_ms.is_none()
        && !explicit_finished
    {
        return None;
    }

    let is_finished = explicit_finished
        || percent.is_some_and(|p| p >= FINISHED_PERCENT_THRESHOLD)
        || fpr_percent.is_some_and(|p| p >= FINISHED_PERCENT_THRESHOLD);

    let has_opened =
        current_pos.is_some() || percent.is_some() || last_read_epoch_ms.is_some() || is_finished;

    Some(SdrReadingProgress {
        percent,
        is_finished,
        has_opened,
        lpr_position: current_pos,
        last_read_epoch_ms,
    })
}

pub(super) fn parse_position_str(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.as_bytes().iter().all(u8::is_ascii_digit) {
        return trimmed.parse::<i64>().ok().filter(|&v| v >= 0);
    }
    if trimmed.contains(':') {
        let mut parts = trimmed.split(':');
        let first = parts.next()?.trim();
        let second = parts.next()?.trim();
        let third = parts.next();
        if first.is_empty() || second.is_empty() {
            return None;
        }
        let has_alpha_prefix = first.as_bytes().iter().any(u8::is_ascii_alphabetic);
        if third.is_some() && !has_alpha_prefix {
            return None;
        }
        if second.as_bytes().iter().all(u8::is_ascii_digit) {
            return second.parse::<i64>().ok().filter(|&v| v >= 0);
        }
    }
    None
}
