//! KRDS (`0x001AB126`) binary parser for Kindle `.sdr` sidecars.

use super::{SdrReadingProgress, finalize_progress, is_valid_epoch_ms, parse_position_str};

const KRDS_MAGIC: [u8; 4] = [0x00, 0x1A, 0xB1, 0x26];
const MAX_KRDS_KEY_LEN: usize = 64;

pub(super) fn has_krds_magic(bytes: &[u8]) -> bool {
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

pub(super) fn parse_krds_progress(
    bytes: &[u8],
    total_units: Option<i64>,
) -> Option<SdrReadingProgress> {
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
