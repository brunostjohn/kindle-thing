//! Legacy PalmDB `.mbp` parser (`DATA` / `BKMK` / `LPR` records).

use super::{SdrReadingProgress, finalize_progress, normalize_epoch_to_ms};

const MAX_PALMDB_RECORDS: usize = 64;

pub(super) fn looks_like_legacy_mbp(bytes: &[u8]) -> bool {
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

pub(super) fn parse_legacy_mbp_progress(
    bytes: &[u8],
    total_units: Option<i64>,
) -> Option<SdrReadingProgress> {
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
