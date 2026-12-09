//! Small JSON, text Ion, and binary Ion sidecar progress parsers.

use super::{SdrReadingProgress, finalize_progress, normalize_epoch_to_ms, parse_position_str};

pub(super) const ION_BVM: [u8; 4] = [0xE0, 0x01, 0x00, 0xEA];

pub(super) fn trim_ascii_whitespace(bytes: &[u8]) -> &[u8] {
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

pub(super) fn parse_json_or_text_ion_progress(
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

pub(super) fn parse_binary_ion_progress(
    bytes: &[u8],
    total_units: Option<i64>,
) -> Option<SdrReadingProgress> {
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
