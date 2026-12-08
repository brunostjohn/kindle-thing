//! Zero-dependency pure-Rust parser for Kindle `.sdr` reading-progress sidecars.
//!
//! Supports:
//! - Kindle KRDS binary format (`0x001AB126`) used across Kindle 5.x–5.20.x for
//!   KFX (`.yjf`), MOBI/AZW3 (`.mbp1`, `.mbpV2`, `.mbs`, `.azw3r`, `.azw3f`), and PDF (`.pdr`).
//! - Legacy PalmDB `.mbp` files (`DATA` / `BKMK` / `LPR` records).
//! - Small JSON and text/binary Ion sidecar blobs.

use serde::{Deserialize, Serialize};

const KRDS_MAGIC: [u8; 4] = [0x00, 0x1A, 0xB1, 0x26];
const ION_BVM: [u8; 4] = [0xE0, 0x01, 0x00, 0xEA];

/// Valid Unix epoch millisecond range (~2001-09-09 through 2100-01-01).
const MIN_EPOCH_MS: i64 = 1_000_000_000_000;
const MAX_EPOCH_MS: i64 = 4_102_444_800_000;

/// Valid Unix epoch second range (~2001-09-09 through 2100-01-01).
const MIN_EPOCH_SECS: i64 = 1_000_000_000;
const MAX_EPOCH_SECS: i64 = 4_102_444_800;

const FINISHED_PERCENT_THRESHOLD: u8 = 98;
const MAX_KRDS_KEY_LEN: usize = 64;
const MAX_SIDECAR_TEXT_BYTES: usize = 256 * 1024;
const MAX_PALMDB_RECORDS: usize = 64;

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
#[cfg(test)]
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

fn is_valid_epoch_ms(val: i64) -> bool {
    (MIN_EPOCH_MS..=MAX_EPOCH_MS).contains(&val)
}

fn normalize_epoch_to_ms(val: i64) -> Option<u64> {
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

fn finalize_progress(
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

fn parse_position_str(raw: &str) -> Option<i64> {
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

// ============================================================================
// KRDS (0x001AB126) Binary Parser
// ============================================================================

fn has_krds_magic(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(16)];
    head.windows(KRDS_MAGIC.len()).any(|w| w == KRDS_MAGIC)
}

fn is_valid_krds_key(key: &[u8]) -> bool {
    if key.len() < 2 || key.len() > MAX_KRDS_KEY_LEN {
        return false;
    }
    if !key[0].is_ascii_alphabetic() {
        return false;
    }
    key.iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':' | b'/'))
}

#[derive(Default)]
struct KrdsRecordData {
    strings: Vec<String>,
    ints: Vec<i32>,
    timestamp_ms: Option<u64>,
}

fn find_next_krds_record_start(bytes: &[u8], from: usize) -> usize {
    let mut i = from;
    while i + 5 < bytes.len() {
        if bytes[i] == 0xFE && bytes[i + 1] == 0x00 {
            let key_len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
            if (2..=MAX_KRDS_KEY_LEN).contains(&key_len)
                && let Some(key_end) = i.checked_add(4).and_then(|p| p.checked_add(key_len))
                && key_end <= bytes.len()
                && is_valid_krds_key(&bytes[i + 4..key_end])
            {
                return i;
            }
        }
        i += 1;
    }
    bytes.len()
}

fn scan_krds_fallback(slice: &[u8], out: &mut KrdsRecordData) {
    let mut i = 0usize;
    while i < slice.len() {
        match slice[i] {
            0x03 if i + 4 <= slice.len() && slice[i + 1] == 0x00 => {
                let slen = u16::from_be_bytes([slice[i + 2], slice[i + 3]]) as usize;
                if slen > 0
                    && slen <= 256
                    && let Some(end) = i.checked_add(4).and_then(|p| p.checked_add(slen))
                    && end <= slice.len()
                    && let Ok(s) = std::str::from_utf8(&slice[i + 4..end])
                    && parse_position_str(s).is_some()
                {
                    out.strings.push(s.to_owned());
                    i = end;
                    continue;
                }
            }
            0x02 if i + 9 <= slice.len() => {
                let val = i64::from_be_bytes([
                    slice[i + 1],
                    slice[i + 2],
                    slice[i + 3],
                    slice[i + 4],
                    slice[i + 5],
                    slice[i + 6],
                    slice[i + 7],
                    slice[i + 8],
                ]);
                if is_valid_epoch_ms(val) {
                    out.timestamp_ms = Some(val as u64);
                    i += 9;
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }
}

fn parse_krds_record_payload(slice: &[u8]) -> KrdsRecordData {
    let mut out = KrdsRecordData::default();
    let mut pos = 0usize;

    while pos < slice.len() {
        match slice[pos] {
            0xFF => break,
            0x00 | 0x07 => {
                if pos + 2 > slice.len() {
                    break;
                }
                pos += 2;
            }
            0x01 => {
                if pos + 5 > slice.len() {
                    break;
                }
                let val = i32::from_be_bytes([
                    slice[pos + 1],
                    slice[pos + 2],
                    slice[pos + 3],
                    slice[pos + 4],
                ]);
                out.ints.push(val);
                pos += 5;
            }
            0x02 => {
                if pos + 9 > slice.len() {
                    break;
                }
                let val = i64::from_be_bytes([
                    slice[pos + 1],
                    slice[pos + 2],
                    slice[pos + 3],
                    slice[pos + 4],
                    slice[pos + 5],
                    slice[pos + 6],
                    slice[pos + 7],
                    slice[pos + 8],
                ]);
                if is_valid_epoch_ms(val) {
                    out.timestamp_ms = Some(val as u64);
                }
                pos += 9;
            }
            0x03 => {
                if pos + 2 > slice.len() {
                    break;
                }
                match slice[pos + 1] {
                    0x00 => {
                        if pos + 4 > slice.len() {
                            break;
                        }
                        let slen = u16::from_be_bytes([slice[pos + 2], slice[pos + 3]]) as usize;
                        let Some(end) = pos.checked_add(4).and_then(|p| p.checked_add(slen)) else {
                            break;
                        };
                        if end > slice.len() {
                            break;
                        }
                        if let Ok(text) = std::str::from_utf8(&slice[pos + 4..end]) {
                            out.strings.push(text.to_owned());
                        }
                        pos = end;
                    }
                    0x01 => {
                        pos += 2;
                    }
                    0x02 => {
                        if pos + 4 > slice.len() {
                            break;
                        }
                        let units = u16::from_be_bytes([slice[pos + 2], slice[pos + 3]]) as usize;
                        let Some(byte_len) = units.checked_mul(2) else {
                            break;
                        };
                        let Some(end) = pos.checked_add(4).and_then(|p| p.checked_add(byte_len))
                        else {
                            break;
                        };
                        if end > slice.len() {
                            break;
                        }
                        let utf16: Vec<u16> = slice[pos + 4..end]
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|&c| u16::from_be_bytes(c))
                            .collect();
                        out.strings.push(String::from_utf16_lossy(&utf16));
                        pos = end;
                    }
                    _ => {
                        scan_krds_fallback(&slice[pos..], &mut out);
                        break;
                    }
                }
            }
            0x04 => {
                if pos + 5 > slice.len() {
                    break;
                }
                pos += 5;
            }
            0x05 => {
                if pos + 9 > slice.len() {
                    break;
                }
                pos += 9;
            }
            0x08 | 0x09 => {
                if pos + 3 > slice.len() {
                    break;
                }
                pos += 3;
            }
            _ => {
                scan_krds_fallback(&slice[pos..], &mut out);
                break;
            }
        }
    }

    out
}

fn extract_position_from_krds_record(rec: &KrdsRecordData) -> Option<i64> {
    for s in &rec.strings {
        if let Some(pos) = parse_position_str(s) {
            return Some(pos);
        }
    }
    for &v in &rec.ints {
        if v >= 0 {
            return Some(i64::from(v));
        }
    }
    None
}

fn parse_krds_progress(bytes: &[u8], total_units: Option<i64>) -> Option<SdrReadingProgress> {
    let magic_pos = bytes
        .windows(KRDS_MAGIC.len())
        .position(|w| w == KRDS_MAGIC)?;
    let mut i = magic_pos + KRDS_MAGIC.len();

    let mut lpr_pos: Option<i64> = None;
    let mut lpr_ts: Option<u64> = None;
    let mut fpr_pos: Option<i64> = None;
    let mut fpr_ts: Option<u64> = None;
    let mut prl_pos: Option<i64> = None;
    let mut prl_ts: Option<u64> = None;
    let mut info_ts: Option<u64> = None;

    while i + 5 < bytes.len() {
        if bytes[i] == 0xFE && bytes[i + 1] == 0x00 {
            let key_len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
            if (2..=MAX_KRDS_KEY_LEN).contains(&key_len)
                && let Some(key_end) = i.checked_add(4).and_then(|p| p.checked_add(key_len))
                && key_end <= bytes.len()
                && is_valid_krds_key(&bytes[i + 4..key_end])
            {
                let key = std::str::from_utf8(&bytes[i + 4..key_end]).unwrap_or("");
                let next_record = find_next_krds_record_start(bytes, key_end);
                let payload = &bytes[key_end..next_record];

                if key.eq_ignore_ascii_case("lpr") {
                    let rec = parse_krds_record_payload(payload);
                    if let Some(pos) = extract_position_from_krds_record(&rec) {
                        lpr_pos = Some(pos);
                    }
                    if let Some(ts) = rec.timestamp_ms {
                        lpr_ts = Some(ts);
                    }
                } else if key.eq_ignore_ascii_case("fpr") {
                    let rec = parse_krds_record_payload(payload);
                    if let Some(pos) = extract_position_from_krds_record(&rec) {
                        fpr_pos = Some(pos);
                    }
                    if let Some(ts) = rec.timestamp_ms {
                        fpr_ts = Some(ts);
                    }
                } else if key.eq_ignore_ascii_case("prl") {
                    let rec = parse_krds_record_payload(payload);
                    if let Some(pos) = extract_position_from_krds_record(&rec) {
                        prl_pos = Some(pos);
                    }
                    if let Some(ts) = rec.timestamp_ms {
                        prl_ts = Some(ts);
                    }
                } else if key.eq_ignore_ascii_case("book.info.store") {
                    let rec = parse_krds_record_payload(payload);
                    if let Some(ts) = rec.timestamp_ms {
                        info_ts = Some(ts);
                    }
                }

                i = next_record;
                continue;
            }
        }
        i += 1;
    }

    let effective_lpr = lpr_pos.or(prl_pos);
    let has_pos = effective_lpr.is_some() || fpr_pos.is_some();
    let last_read_epoch_ms = lpr_ts
        .or(fpr_ts)
        .or(prl_ts)
        .or(if has_pos { info_ts } else { None });

    finalize_progress(
        effective_lpr,
        fpr_pos,
        total_units,
        last_read_epoch_ms,
        None,
        false,
    )
}

// ============================================================================
// Legacy PalmDB `.mbp` Parser (DATA / BKMK / LPR)
// ============================================================================

fn looks_like_legacy_mbp(bytes: &[u8]) -> bool {
    if bytes.starts_with(b"DATA") || bytes.starts_with(b"BKMK") || bytes.starts_with(b"LPR") {
        return true;
    }
    if bytes.len() >= 78 {
        let db_type = &bytes[60..64];
        let creator = &bytes[64..68];
        return db_type == b"BPDB"
            || db_type == b"MBP "
            || (db_type == b"BOOK" && creator == b"MOBI");
    }
    false
}

fn parse_mbp_record_bytes(rec: &[u8]) -> (Option<i64>, Option<u64>) {
    let mut pos: Option<i64> = None;
    let mut ts_ms: Option<u64> = None;

    if rec.starts_with(b"DATA") && rec.len() >= 8 {
        let field_04 = u32::from_be_bytes([rec[4], rec[5], rec[6], rec[7]]);
        if rec.len() >= 0x28 && matches!(field_04, 0x44 | 0x54) && (field_04 as usize) <= rec.len()
        {
            let bpos = u32::from_be_bytes([rec[0x24], rec[0x25], rec[0x26], rec[0x27]]);
            if bpos != u32::MAX {
                pos = Some(i64::from(bpos));
            }
            for off in [0x1Cusize, 0x20usize] {
                let raw_ts =
                    u32::from_be_bytes([rec[off], rec[off + 1], rec[off + 2], rec[off + 3]]);
                if let Some(ms) = normalize_epoch_to_ms(i64::from(raw_ts)) {
                    ts_ms = Some(ms);
                    break;
                }
            }
        } else if field_04 != u32::MAX {
            pos = Some(i64::from(field_04));
        }
    } else if rec.starts_with(b"BKMK") && rec.len() >= 8 {
        let offset = u32::from_be_bytes([rec[4], rec[5], rec[6], rec[7]]);
        if offset != u32::MAX {
            pos = Some(i64::from(offset));
        }
    }

    if pos.is_none()
        && let Some(idx) = rec.windows(4).position(|w| w == b"LPR\0" || w == b"LPR ")
        && idx + 8 <= rec.len()
    {
        let offset = u32::from_be_bytes([rec[idx + 4], rec[idx + 5], rec[idx + 6], rec[idx + 7]]);
        if offset != u32::MAX {
            pos = Some(i64::from(offset));
        }
    }

    if pos.is_none()
        && let Some(idx) = rec.windows(4).position(|w| w == b"LPR:")
    {
        let rest = &rec[idx + 4..];
        let digits_len = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits_len > 0
            && let Ok(s) = std::str::from_utf8(&rest[..digits_len])
            && let Ok(val) = s.parse::<i64>()
            && val >= 0
        {
            pos = Some(val);
        }
    }

    (pos, ts_ms)
}

fn parse_legacy_mbp_progress(bytes: &[u8], total_units: Option<i64>) -> Option<SdrReadingProgress> {
    if bytes.len() >= 86 && matches!(&bytes[60..64], b"BPDB" | b"MBP " | b"BOOK") {
        let num_records = usize::from(u16::from_be_bytes([bytes[76], bytes[77]]));
        if num_records > 0 {
            let count = num_records.min(MAX_PALMDB_RECORDS);
            let table_end = 78usize.saturating_add(count.saturating_mul(8));
            if table_end <= bytes.len() {
                let mut offsets = Vec::with_capacity(count);
                for r in 0..count {
                    let base = 78 + r * 8;
                    let off = u32::from_be_bytes([
                        bytes[base],
                        bytes[base + 1],
                        bytes[base + 2],
                        bytes[base + 3],
                    ]) as usize;
                    offsets.push(off);
                }

                let mut best_pos: Option<i64> = None;
                let mut best_ts: Option<u64> = None;
                for (idx, &start) in offsets.iter().enumerate() {
                    let end = offsets
                        .get(idx + 1)
                        .copied()
                        .unwrap_or(bytes.len())
                        .min(bytes.len());
                    if start >= end || start >= bytes.len() {
                        continue;
                    }
                    let (pos, ts) = parse_mbp_record_bytes(&bytes[start..end]);
                    if best_pos.is_none() && pos.is_some() {
                        best_pos = pos;
                    }
                    if best_ts.is_none() && ts.is_some() {
                        best_ts = ts;
                    }
                }
                if best_pos.is_some() || best_ts.is_some() {
                    return finalize_progress(best_pos, None, total_units, best_ts, None, false);
                }
            }
        }
    }

    let (pos, ts) = parse_mbp_record_bytes(bytes);
    finalize_progress(pos, None, total_units, ts, None, false)
}

// ============================================================================
// Small JSON & Ion Sidecar Parser
// ============================================================================

fn trim_ascii_whitespace(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |i| i + 1);
    &bytes[start..end]
}

fn json_value_to_pos(val: &serde_json::Value) -> Option<i64> {
    match val {
        serde_json::Value::Number(n) => n.as_i64().filter(|&v| v >= 0),
        serde_json::Value::String(s) => parse_position_str(s),
        _ => None,
    }
}

fn json_value_to_epoch_ms(val: &serde_json::Value) -> Option<u64> {
    match val {
        serde_json::Value::Number(n) => n.as_i64().and_then(normalize_epoch_to_ms),
        serde_json::Value::String(s) => {
            s.trim().parse::<i64>().ok().and_then(normalize_epoch_to_ms)
        }
        _ => None,
    }
}

fn parse_json_or_text_ion_progress(
    bytes: &[u8],
    total_units: Option<i64>,
) -> Option<SdrReadingProgress> {
    if let Ok(serde_json::Value::Object(map)) = serde_json::from_slice::<serde_json::Value>(bytes) {
        let mut lpr_pos: Option<i64> = None;
        let mut fpr_pos: Option<i64> = None;
        let mut inferred_total = total_units;
        let mut last_read_ms: Option<u64> = None;
        let mut explicit_pct: Option<u8> = None;
        let mut explicit_finished = false;

        for (k, v) in &map {
            match k.to_ascii_lowercase().as_str() {
                "lpr" | "lpr_position" | "position" | "last_position" | "page" => {
                    if lpr_pos.is_none() {
                        lpr_pos = json_value_to_pos(v);
                    }
                }
                "fpr" | "fpr_position" | "furthest_position" | "max_position" => {
                    if fpr_pos.is_none() {
                        fpr_pos = json_value_to_pos(v);
                    }
                }
                "total" | "total_units" | "total_pages" | "length" => {
                    if inferred_total.is_none()
                        && let Some(t) = v.as_i64().filter(|&x| x > 0)
                    {
                        inferred_total = Some(t);
                    }
                }
                "last_read_epoch_ms" | "last_read" | "lastread" | "timestamp" => {
                    if last_read_ms.is_none() {
                        last_read_ms = json_value_to_epoch_ms(v);
                    }
                }
                "percent" | "percent_complete" | "reading_progress" => {
                    if explicit_pct.is_none()
                        && let Some(num) = v.as_f64()
                        && num.is_finite()
                        && num >= 0.0
                    {
                        let scaled = if num <= 1.0 && k.eq_ignore_ascii_case("reading_progress") {
                            num * 100.0
                        } else {
                            num
                        };
                        explicit_pct = Some(scaled.round().clamp(0.0, 100.0) as u8);
                    }
                }
                "is_finished" | "finished" | "completed" if v.as_bool() == Some(true) => {
                    explicit_finished = true;
                }
                _ => {}
            }
        }

        return finalize_progress(
            lpr_pos,
            fpr_pos,
            inferred_total,
            last_read_ms,
            explicit_pct,
            explicit_finished,
        );
    }

    let text = std::str::from_utf8(bytes).ok()?;
    let inner = text.trim().strip_prefix('{')?.strip_suffix('}')?;
    let mut lpr_pos: Option<i64> = None;
    let mut fpr_pos: Option<i64> = None;
    let mut last_read_ms: Option<u64> = None;
    let mut explicit_finished = false;

    for pair in inner.split(',') {
        let Some((raw_k, raw_v)) = pair.split_once(':') else {
            continue;
        };
        let key = raw_k.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
        let val = raw_v.trim().trim_matches(['"', '\'']);
        match key.as_str() {
            "lpr" | "lpr_position" | "position" => {
                lpr_pos = lpr_pos.or_else(|| parse_position_str(val));
            }
            "fpr" | "fpr_position" => {
                fpr_pos = fpr_pos.or_else(|| parse_position_str(val));
            }
            "timestamp" | "last_read" | "last_read_epoch_ms" => {
                last_read_ms = last_read_ms
                    .or_else(|| val.parse::<i64>().ok().and_then(normalize_epoch_to_ms));
            }
            "is_finished" | "finished" if val.eq_ignore_ascii_case("true") => {
                explicit_finished = true;
            }
            _ => {}
        }
    }

    finalize_progress(
        lpr_pos,
        fpr_pos,
        total_units,
        last_read_ms,
        None,
        explicit_finished,
    )
}

fn parse_binary_ion_progress(bytes: &[u8], total_units: Option<i64>) -> Option<SdrReadingProgress> {
    let mut found_pos: Option<i64> = None;
    let mut i = ION_BVM.len();
    while i < bytes.len() {
        let b = bytes[i];
        let type_code = b >> 4;
        let len_nibble = b & 0x0F;
        if type_code == 0x08 && (1..=13).contains(&len_nibble) {
            let slen = usize::from(len_nibble);
            let start = i + 1;
            if start + slen <= bytes.len()
                && let Ok(s) = std::str::from_utf8(&bytes[start..start + slen])
                && s.contains(':')
                && let Some(pos) = parse_position_str(s)
            {
                found_pos = Some(pos);
                i = start + slen;
                continue;
            }
        } else if type_code == 0x08 && len_nibble == 0x0E && i + 2 < bytes.len() {
            let (slen, hdr) = if bytes[i + 1] & 0x80 != 0 {
                (usize::from(bytes[i + 1] & 0x7F), 2usize)
            } else if i + 3 < bytes.len() && bytes[i + 2] & 0x80 != 0 {
                (
                    (usize::from(bytes[i + 1] & 0x7F) << 7) | usize::from(bytes[i + 2] & 0x7F),
                    3usize,
                )
            } else {
                (0, 0)
            };
            if hdr > 0
                && (3..=64).contains(&slen)
                && let Some(end) = i.checked_add(hdr).and_then(|p| p.checked_add(slen))
                && end <= bytes.len()
                && let Ok(s) = std::str::from_utf8(&bytes[i + hdr..end])
                && s.contains(':')
                && let Some(pos) = parse_position_str(s)
            {
                found_pos = Some(pos);
                i = end;
                continue;
            }
        }
        i += 1;
    }

    finalize_progress(found_pos, None, total_units, None, None, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_kindle_520_yjf(fpr_pos: &str, lpr_pos: &str, lpr_epoch_ms: Option<i64>) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&[
            0x00, 0x00, 0x00, 0x00, 0x00, 0x1A, 0xB1, 0x26, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x05,
        ]);
        out.extend_from_slice(&[0xFE, 0x00, 0x00, 0x0B]);
        out.extend_from_slice(b"timer.model");
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0x00, 0x00, 0xFF]);

        out.extend_from_slice(&[0xFE, 0x00, 0x00, 0x03]);
        out.extend_from_slice(b"fpr");
        out.extend_from_slice(&[0x03, 0x00]);
        out.extend_from_slice(&(fpr_pos.len() as u16).to_be_bytes());
        out.extend_from_slice(fpr_pos.as_bytes());
        out.push(0x02);
        out.extend_from_slice(&(-1i64).to_be_bytes());
        out.push(0x02);
        out.extend_from_slice(&(-1i64).to_be_bytes());
        out.extend_from_slice(&[0x03, 0x01, 0x03, 0x01, 0xFF]);

        out.extend_from_slice(&[0xFE, 0x00, 0x00, 0x03]);
        out.extend_from_slice(b"lpr");
        out.extend_from_slice(&[0x07, 0x02, 0x03, 0x00]);
        out.extend_from_slice(&(lpr_pos.len() as u16).to_be_bytes());
        out.extend_from_slice(lpr_pos.as_bytes());
        if let Some(ts) = lpr_epoch_ms {
            out.push(0x02);
            out.extend_from_slice(&ts.to_be_bytes());
        }
        out.push(0xFF);

        out
    }

    #[test]
    fn sidecar_filename_matching_and_priority() {
        assert!(is_progress_sidecar_filename("Dune.yjf"));
        assert!(is_progress_sidecar_filename("Dune.mbp1"));
        assert!(is_progress_sidecar_filename("Dune.mbpV2"));
        assert!(is_progress_sidecar_filename("Dune.pdr"));
        assert!(is_progress_sidecar_filename("Dune.mbs"));
        assert!(is_progress_sidecar_filename("Dune.mbp"));
        assert!(is_progress_sidecar_filename("Dune.azw3r"));
        assert!(is_progress_sidecar_filename("Dune.azw3f"));
        assert!(!is_progress_sidecar_filename("Dune.apnx"));
        assert!(!is_progress_sidecar_filename("._Dune.yjf"));
        assert!(!is_progress_sidecar_filename(".yjf"));
        assert!(!is_progress_sidecar_filename("XRAY.entities.asc"));

        assert!(progress_sidecar_priority("a.yjf") > progress_sidecar_priority("a.mbp1"));
        assert!(progress_sidecar_priority("a.yjf") > progress_sidecar_priority("a.mbpV2"));
        assert!(progress_sidecar_priority("a.mbp1") > progress_sidecar_priority("a.pdr"));
        assert!(progress_sidecar_priority("a.mbpV2") > progress_sidecar_priority("a.pdr"));
        assert!(progress_sidecar_priority("a.pdr") > progress_sidecar_priority("a.mbs"));
        assert!(progress_sidecar_priority("a.mbs") > progress_sidecar_priority("a.mbp"));
        assert!(progress_sidecar_priority("a.mbp") > progress_sidecar_priority("a.azw3r"));
        assert_eq!(progress_sidecar_priority("notes.txt"), 0);
    }

    #[test]
    fn parses_real_kindle_520_yjf_initial_page_turn_and_finished() {
        let initial = build_kindle_520_yjf("AX0DAAAAAAAA:0", "AX0DAAAAAAAA:0", None);
        let p0 = parse_sdr_progress("Book.yjf", &initial, Some(5)).expect("parse initial yjf");
        assert_eq!(p0.percent, Some(0));
        assert!(p0.has_opened);
        assert!(!p0.is_finished);
        assert_eq!(p0.lpr_position, Some(0));
        assert_eq!(p0.last_read_epoch_ms, None);

        let exact_hexdump: Vec<u8> = vec![
            0x00, 0x00, 0x00, 0x00, 0x00, 0x1A, 0xB1, 0x26, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x05, 0xFE, 0x00, 0x00, 0x0B, b't', b'i',
            b'm', b'e', b'r', b'.', b'm', b'o', b'd', b'e', b'l', 0xFF, 0xFE, 0x00, 0x00, 0x03,
            0x66, 0x70, 0x72, 0x03, 0x00, 0x00, 0x0E, 0x41, 0x57, 0x34, 0x44, 0x41, 0x41, 0x41,
            0x41, 0x41, 0x41, 0x41, 0x41, 0x3A, 0x31, 0x02, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
            0xFF, 0xFF, 0x02, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x03, 0x01, 0x03,
            0x01, 0xFF, 0xFE, 0x00, 0x00, 0x03, 0x6C, 0x70, 0x72, 0x07, 0x02, 0x03, 0x00, 0x00,
            0x0E, 0x41, 0x57, 0x34, 0x44, 0x41, 0x41, 0x41, 0x41, 0x41, 0x41, 0x41, 0x41, 0x3A,
            0x31, 0x02, 0x00, 0x00, 0x01, 0xA2, 0x55, 0xB2, 0x11, 0x4B, 0xFF,
        ];
        let p1 = parse_sdr_progress("Book.yjf", &exact_hexdump, Some(5)).expect("parse page 1 yjf");
        assert_eq!(p1.percent, Some(20));
        assert!(p1.has_opened);
        assert!(!p1.is_finished);
        assert_eq!(p1.lpr_position, Some(1));
        assert_eq!(p1.last_read_epoch_ms, Some(1_796_734_062_923));

        let with_ts =
            build_kindle_520_yjf("AW4DAAAAAAAA:1", "AW4DAAAAAAAA:1", Some(1_796_734_095_691));
        let p_ts = parse_sdr_progress("Book.yjf", &with_ts, Some(5)).expect("parse ts yjf");
        assert_eq!(p_ts.percent, Some(20));
        assert_eq!(p_ts.last_read_epoch_ms, Some(1_796_734_095_691));

        let finished =
            build_kindle_520_yjf("AW4DAAAAAAAA:5", "AW4DAAAAAAAA:5", Some(1_796_734_095_691));
        let pf = parse_sdr_progress("Book.yjf", &finished, Some(5)).expect("parse finished yjf");
        assert_eq!(pf.percent, Some(100));
        assert!(pf.has_opened);
        assert!(pf.is_finished);
        assert_eq!(pf.lpr_position, Some(5));

        let flipped_back =
            build_kindle_520_yjf("AW4DAAAAAAAA:5", "AW4DAAAAAAAA:1", Some(1_796_734_095_691));
        let pb =
            parse_sdr_progress("Book.yjf", &flipped_back, Some(5)).expect("parse flipped-back yjf");
        assert_eq!(pb.lpr_position, Some(1));
        assert_eq!(pb.percent, Some(20));
        assert!(pb.is_finished);
        assert!(pb.has_opened);
    }

    #[test]
    fn parses_mobi_mbp1_and_pdf_pdr_krds_records() {
        let mut mbp1 = vec![0x00, 0x00, 0x00, 0x00, 0x00, 0x1A, 0xB1, 0x26, 0x02];
        mbp1.extend_from_slice(&[0xFE, 0x00, 0x00, 0x03, b'l', b'p', b'r']);
        mbp1.extend_from_slice(&[0x07, 0x02, 0x01]);
        mbp1.extend_from_slice(&250_000i32.to_be_bytes());
        mbp1.push(0x02);
        mbp1.extend_from_slice(&1_750_000_000_000i64.to_be_bytes());
        mbp1.push(0xFF);

        let mobi_prog =
            parse_sdr_progress("Novel.mbp1", &mbp1, Some(500_000)).expect("parse mbp1 progress");
        assert_eq!(mobi_prog.lpr_position, Some(250_000));
        assert_eq!(mobi_prog.percent, Some(50));
        assert!(mobi_prog.has_opened);
        assert!(!mobi_prog.is_finished);
        assert_eq!(mobi_prog.last_read_epoch_ms, Some(1_750_000_000_000));

        let mut pdr = vec![0x00, 0x00, 0x00, 0x00, 0x00, 0x1A, 0xB1, 0x26, 0x02];
        pdr.extend_from_slice(&[0xFE, 0x00, 0x00, 0x03, b'l', b'p', b'r']);
        pdr.extend_from_slice(&[0x07, 0x02, 0x03, 0x00, 0x00, 0x04, b'p', b':', b'4', b'9']);
        pdr.push(0x02);
        pdr.extend_from_slice(&1_760_000_000_000i64.to_be_bytes());
        pdr.push(0xFF);

        let pdf_prog = parse_sdr_progress("Paper.pdr", &pdr, Some(50)).expect("parse pdr progress");
        assert_eq!(pdf_prog.lpr_position, Some(49));
        assert_eq!(pdf_prog.percent, Some(98));
        assert!(pdf_prog.has_opened);
        assert!(pdf_prog.is_finished);
        assert_eq!(pdf_prog.last_read_epoch_ms, Some(1_760_000_000_000));
    }

    #[test]
    fn parses_legacy_mbp_json_and_rejects_corrupt_inputs() {
        let mut pdb = vec![0u8; 86];
        pdb[60..64].copy_from_slice(b"BPDB");
        pdb[64..68].copy_from_slice(b"MOBI");
        pdb[76..78].copy_from_slice(&1u16.to_be_bytes());
        pdb[78..82].copy_from_slice(&86u32.to_be_bytes());
        let mut data_rec = vec![0u8; 0x44];
        data_rec[0..4].copy_from_slice(b"DATA");
        data_rec[4..8].copy_from_slice(&0x44u32.to_be_bytes());
        data_rec[0x20..0x24].copy_from_slice(&1_700_000_000u32.to_be_bytes());
        data_rec[0x24..0x28].copy_from_slice(&12_000u32.to_be_bytes());
        pdb.extend_from_slice(&data_rec);

        let legacy =
            parse_sdr_progress("Old.mbp", &pdb, Some(40_000)).expect("parse legacy palmdb mbp");
        assert_eq!(legacy.lpr_position, Some(12_000));
        assert_eq!(legacy.percent, Some(30));
        assert_eq!(legacy.last_read_epoch_ms, Some(1_700_000_000_000));

        let json =
            br#"{"lpr":"AW4DAAAAAAAA:4","total_units":10,"last_read_epoch_ms":1796734095691}"#;
        let parsed_json = parse_sdr_progress("Book.yjf", json, None).expect("parse json sidecar");
        assert_eq!(parsed_json.lpr_position, Some(4));
        assert_eq!(parsed_json.percent, Some(40));
        assert_eq!(parsed_json.last_read_epoch_ms, Some(1_796_734_095_691));

        assert_eq!(parse_sdr_progress("Empty.yjf", &[], Some(10)), None);
        assert_eq!(
            parse_sdr_progress("Garbage.yjf", &[0x01, 0x02, 0x03, 0x04], Some(10)),
            None
        );
        let trunc = [
            0x00, 0x00, 0x00, 0x00, 0x00, 0x1A, 0xB1, 0x26, 0xFE, 0x00, 0x00, 0x03, b'l', b'p',
            b'r', 0x03, 0x00, 0xFF, 0xFF,
        ];
        assert_eq!(parse_sdr_progress("Trunc.yjf", &trunc, Some(10)), None);
    }

    #[test]
    fn parses_real_kindle_5203_yjf_lpr_with_tag_0x07_and_timestamp() {
        // Exact byte layout emitted by stock Kindle 5.20.3 firmware for a KFX comic after flipping
        // to PID 17 of 588 (KRDS header + `fpr` + `lpr` with 0x07 0x02 tag + base64:PID + epoch ms).
        let yjf: &[u8] = &[
            0x00, 0x00, 0x00, 0x00, 0x00, 0x1A, 0xB1, 0x26, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x02, // fpr
            0xFE, 0x00, 0x00, 0x03, b'f', b'p', b'r', 0x03, 0x00, 0x00, 0x0F, b'A', b'f', b'k',
            b'D', b'A', b'A', b'A', b'A', b'A', b'A', b'A', b'A', b':', b'1', b'7', 0x02, 0xFF,
            0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, // lpr
            0xFE, 0x00, 0x00, 0x03, b'l', b'p', b'r', 0x07, 0x02, 0x03, 0x00, 0x00, 0x0F, b'A',
            b'f', b'k', b'D', b'A', b'A', b'A', b'A', b'A', b'A', b'A', b'A', b':', b'1', b'7',
            0x02, 0x00, 0x00, 0x01, 0xA2, 0x56, 0x03, 0xD8, 0xF5, 0xFF,
        ];
        let parsed = parse_sdr_progress("Sample.yjf", yjf, Some(588)).expect("parse 5.20.3 yjf");
        assert_eq!(parsed.lpr_position, Some(17));
        assert_eq!(parsed.percent, Some(3));
        assert!(parsed.has_opened);
        assert!(!parsed.is_finished);
        assert_eq!(parsed.last_read_epoch_ms, Some(0x0000_01A2_5603_D8F5));
    }
}
