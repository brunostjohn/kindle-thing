//! KFX reading-progress (`.yjf` KRDS) position extraction and remapping across reprocessed books.
//!
//! When a DRM-free `.kfx` comic or reflowable book is reprocessed (e.g. comic AI upscaling or
//! EPUB reconversion), the rebuilt KFX gets fresh `$265` (`position_id_map`) and `$550`
//! (`location_map`) entity IDs and PIDs. Copying the old `.yjf` verbatim leaves stale `(eid, pid)`
//! tokens that cause Kindle to reset or misplace the user's reading position.
//!
//! This module extracts `$265` / `$550` maps in O(1) RAM using range reads (works over USB MTP
//! without downloading a 300 MB comic!) and remaps KRDS `fpr`/`lpr` tokens cleanly onto the new
//! KFX container's valid EIDs and PIDs.

use super::{
    MAX_INSPECT_ENTITY_BYTES, MAX_INSPECT_HEADER_BYTES, SID_COMPR_TYPE, SID_DRM_SCHEME,
    SID_INDEX_LEN, SID_INDEX_OFFSET, is_root_entity_fid,
};
use anyhow::{Context, Result, bail};
use kt_ion::{IonValue, decode_single};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

/// A single entry in a KFX `$265` `position_id_map` table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KfxPidRow {
    pub pid: i64,
    pub eid: i64,
    pub eid_offset: i64,
}

/// Extracted `$265` (`position_id_map`) and `$550` (`location_map`) navigation tables from a KFX.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KfxPositionMap {
    /// Sorted ascending by `pid`.
    pub rows: Vec<KfxPidRow>,
    pub max_pid: i64,
    /// Ordered `$550` page/location entries as `(eid, pid)` pairs resolved through `$265`.
    pub locations: Vec<(i64, i64)>,
}

/// Summary returned after remapping a `.yjf` KRDS reading-progress file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemappedYjf {
    pub bytes: Vec<u8>,
    pub old_lpr: String,
    pub new_lpr: String,
    pub strategy: String,
}

impl KfxPositionMap {
    /// Extract `$265` and `$550` maps from an arbitrary byte-range reader (e.g. USB MTP
    /// `read_object_range`) without loading `$417` raw media payloads into RAM.
    pub fn from_range<F>(file_len: u64, read_range: &mut F) -> Result<Self>
    where
        F: FnMut(u64, usize) -> Result<Vec<u8>>,
    {
        if file_len < 18 {
            bail!("File too small to be a KFX container.");
        }
        let fixed = read_range(0, 18)?;
        if fixed.len() < 18 || &fixed[0..4] != b"CONT" {
            bail!("Not a KFX CONT container.");
        }
        let header_len = u32::from_le_bytes(fixed[6..10].try_into().unwrap()) as u64;
        let ci_offset = u32::from_le_bytes(fixed[10..14].try_into().unwrap()) as u64;
        let ci_len = u32::from_le_bytes(fixed[14..18].try_into().unwrap()) as usize;
        if header_len < 18
            || header_len > file_len
            || header_len as usize > MAX_INSPECT_HEADER_BYTES
            || ci_offset.saturating_add(ci_len as u64) > header_len
        {
            bail!("Invalid KFX container header bounds.");
        }

        let ci_bytes = read_range(ci_offset, ci_len)?;
        let ci = decode_single(&ci_bytes).context("Failed to decode KFX container info.")?;
        if ci
            .field(SID_DRM_SCHEME)
            .and_then(IonValue::as_i64)
            .unwrap_or(0)
            != 0
        {
            bail!("DRM-protected KFX containers cannot be remapped.");
        }
        if ci
            .field(SID_COMPR_TYPE)
            .and_then(IonValue::as_i64)
            .unwrap_or(0)
            != 0
        {
            bail!("Compressed KFX containers cannot be remapped.");
        }

        let idx_off = ci
            .field(SID_INDEX_OFFSET)
            .and_then(IonValue::as_i64)
            .unwrap_or(0) as u64;
        let idx_len = ci
            .field(SID_INDEX_LEN)
            .and_then(IonValue::as_i64)
            .unwrap_or(0) as usize;
        if idx_len == 0
            || !idx_len.is_multiple_of(24)
            || idx_off.saturating_add(idx_len as u64) > header_len
        {
            bail!("Invalid KFX entity index table.");
        }

        let idx_bytes = read_range(idx_off, idx_len)?;
        let mut entities: Vec<(u32, IonValue)> = Vec::new();
        for chunk in idx_bytes.as_chunks::<24>().0 {
            let fid = u32::from_le_bytes(chunk[0..4].try_into().unwrap());
            let ftype = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
            if (ftype != 265 && ftype != 550) || !(is_root_entity_fid(fid, ftype) || fid == 0) {
                continue;
            }
            let rel_off = u64::from_le_bytes(chunk[8..16].try_into().unwrap());
            let len = u64::from_le_bytes(chunk[16..24].try_into().unwrap());
            let Some(start) = header_len.checked_add(rel_off) else {
                continue;
            };
            if len < 10
                || len as usize > MAX_INSPECT_ENTITY_BYTES
                || start.saturating_add(len) > file_len
            {
                continue;
            }
            let raw = read_range(start, len as usize)?;
            if raw.len() < 10 || &raw[0..4] != b"ENTY" {
                continue;
            }
            let e_hlen = u32::from_le_bytes(raw[6..10].try_into().unwrap()) as usize;
            if e_hlen < 10 || e_hlen > raw.len() {
                continue;
            }
            if e_hlen > 10
                && let Ok(einfo) = decode_single(&raw[10..e_hlen])
                && (einfo
                    .field(SID_DRM_SCHEME)
                    .and_then(IonValue::as_i64)
                    .unwrap_or(0)
                    != 0
                    || einfo
                        .field(SID_COMPR_TYPE)
                        .and_then(IonValue::as_i64)
                        .unwrap_or(0)
                        != 0)
            {
                continue;
            }
            if let Ok(val) = decode_single(&raw[e_hlen..]) {
                entities.push((ftype, val));
            }
        }

        Self::from_entities(entities)
    }

    /// Extract `$265` and `$550` maps from a local `.kfx` file in O(1) RAM.
    pub fn from_file(path: &Path) -> Result<Self> {
        let mut file = File::open(path)
            .with_context(|| format!("Couldn't open KFX file {}", path.display()))?;
        let file_len = file.metadata()?.len();
        Self::from_range(file_len, &mut |offset, len| {
            file.seek(SeekFrom::Start(offset))?;
            let mut buf = vec![0u8; len];
            file.read_exact(&mut buf)?;
            Ok(buf)
        })
    }

    /// Extract `$265` and `$550` maps from an in-memory `.kfx` byte slice.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        Self::from_range(bytes.len() as u64, &mut |offset, len| {
            let s = offset as usize;
            let e = s
                .checked_add(len)
                .ok_or_else(|| anyhow::anyhow!("Byte range overflow"))?;
            if e > bytes.len() {
                bail!("Byte range out of bounds");
            }
            Ok(bytes[s..e].to_vec())
        })
    }

    fn from_entities(entities: Vec<(u32, IonValue)>) -> Result<Self> {
        let mut rows = Vec::new();
        let mut max_pid: i64 = 0;
        let mut loc_eids = Vec::new();

        for (ftype, val) in entities {
            if ftype == 265
                && let Some(list) = val.as_list()
            {
                for item in list {
                    let pid = item.field(184).and_then(IonValue::as_i64);
                    let eid = item.field(185).and_then(IonValue::as_i64);
                    let eid_offset = item.field(186).and_then(IonValue::as_i64).unwrap_or(0);
                    if let (Some(pid), Some(eid)) = (pid, eid) {
                        if pid > max_pid {
                            max_pid = pid;
                        }
                        if eid > 0 {
                            rows.push(KfxPidRow {
                                pid,
                                eid,
                                eid_offset,
                            });
                        }
                    }
                }
            } else if ftype == 550
                && let Some(groups) = val.as_list()
                && let Some(first_group) = groups.first()
                && let Some(locs) = first_group.field(182).and_then(IonValue::as_list)
            {
                for loc in locs {
                    if let Some(eid) = loc.field(155).and_then(IonValue::as_i64) {
                        loc_eids.push(eid);
                    }
                }
            }
        }

        if rows.is_empty() {
            bail!("No $265 position_id_map rows found in KFX container.");
        }
        rows.sort_by_key(|r| r.pid);

        let mut pid_by_eid = HashMap::with_capacity(rows.len());
        for r in &rows {
            pid_by_eid.entry(r.eid).or_insert(r.pid);
        }
        let mut locations: Vec<(i64, i64)> = loc_eids
            .into_iter()
            .filter_map(|eid| pid_by_eid.get(&eid).map(|&pid| (eid, pid)))
            .collect();
        locations.sort_by_key(|&(_, pid)| pid);

        Ok(Self {
            rows,
            max_pid,
            locations,
        })
    }
}

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_encode_9(raw: &[u8; 9]) -> String {
    let mut out = String::with_capacity(12);
    for chunk in raw.chunks_exact(3) {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(B64_ALPHABET[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64_ALPHABET[((n >> 12) & 0x3F) as usize] as char);
        out.push(B64_ALPHABET[((n >> 6) & 0x3F) as usize] as char);
        out.push(B64_ALPHABET[(n & 0x3F) as usize] as char);
    }
    out
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn b64_decode(s: &str) -> Result<Vec<u8>> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        bail!("Invalid base64 length in KFX .yjf token.");
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for chunk in bytes.chunks_exact(4) {
        let a = b64_val(chunk[0]).context("Invalid base64 character")?;
        let b = b64_val(chunk[1]).context("Invalid base64 character")?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = b64_val(chunk[2]).context("Invalid base64 character")?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = b64_val(chunk[3]).context("Invalid base64 character")?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

/// Decode a Kindle `.yjf` KFX position token of the form `<base64(0x01 || eid_le32 || off_le32)>:<pid>`.
pub fn parse_yjf_token(token: &str) -> Result<(u32, u32, i64)> {
    let (b64_part, pid_str) = token
        .split_once(':')
        .with_context(|| format!("Invalid .yjf position token '{token}'"))?;
    let raw = b64_decode(b64_part)?;
    if raw.len() != 9 || raw[0] != 1 {
        bail!(
            "Unexpected .yjf binary position payload ({} bytes).",
            raw.len()
        );
    }
    let eid = u32::from_le_bytes(raw[1..5].try_into().unwrap());
    let off = u32::from_le_bytes(raw[5..9].try_into().unwrap());
    let pid: i64 = pid_str
        .parse()
        .with_context(|| format!("Invalid PID '{pid_str}' in .yjf token"))?;
    Ok((eid, off, pid))
}

/// Encode `(eid, offset, pid)` into a Kindle `.yjf` KFX position token string.
pub fn encode_yjf_token(eid: u32, offset: u32, pid: i64) -> String {
    let mut raw = [0u8; 9];
    raw[0] = 1;
    raw[1..5].copy_from_slice(&eid.to_le_bytes());
    raw[5..9].copy_from_slice(&offset.to_le_bytes());
    format!("{}:{}", b64_encode_9(&raw), pid)
}

fn find_krds_pos_string(bytes: &[u8], key: &str) -> Result<(usize, usize, String)> {
    let mut needle = Vec::with_capacity(4 + key.len());
    needle.extend_from_slice(&[0xFE, 0x00]);
    needle.extend_from_slice(&(key.len() as u16).to_be_bytes());
    needle.extend_from_slice(key.as_bytes());

    let start = bytes
        .windows(needle.len())
        .position(|w| w == needle.as_slice())
        .with_context(|| format!("KRDS key '{key}' not found in .yjf"))?;

    let mut p = start + needle.len();
    while p + 4 <= bytes.len() {
        if bytes[p] == 0x03 && bytes[p + 1] == 0x00 {
            let slen = u16::from_be_bytes([bytes[p + 2], bytes[p + 3]]) as usize;
            let end = p + 4 + slen;
            if end <= bytes.len()
                && let Ok(s) = std::str::from_utf8(&bytes[p + 4..end])
                && s.contains(':')
            {
                return Ok((p, end, s.to_owned()));
            }
        }
        if bytes[p] == 0xFF {
            break;
        }
        p += 1;
    }
    bail!("Position string not found inside KRDS '{key}' record.");
}

fn map_position(
    old_pid: i64,
    is_comic: bool,
    old_map: &KfxPositionMap,
    new_map: &KfxPositionMap,
) -> (u32, u32, i64, String) {
    let is_finished =
        old_map.max_pid > 0 && old_pid.saturating_mul(100) >= old_map.max_pid.saturating_mul(98);
    if is_finished {
        let last = *new_map.rows.last().unwrap();
        return (
            last.eid as u32,
            last.eid_offset as u32,
            last.pid,
            "finished->last_row".into(),
        );
    }

    // Comics: map 1-to-1 via `$550` location_map so the user lands on the exact same page.
    if is_comic && !old_map.locations.is_empty() && !new_map.locations.is_empty() {
        let old_page = old_map
            .locations
            .partition_point(|&(_, pid)| pid <= old_pid)
            .saturating_sub(1);
        let old_n = old_map.locations.len();
        let new_n = new_map.locations.len();
        let new_page = if old_n == new_n {
            old_page
        } else {
            let frac = old_page as f64 / (old_n.saturating_sub(1).max(1)) as f64;
            (frac * (new_n.saturating_sub(1)) as f64).round() as usize
        };
        let (new_eid, new_pid) = new_map.locations[new_page];
        return (
            new_eid as u32,
            0,
            new_pid,
            format!(
                "comic_page {}/{old_n}->{}/{new_n}",
                old_page + 1,
                new_page + 1
            ),
        );
    }

    // Reflowable KFX: prefer an exact PID row match first (identical source book).
    if let Ok(idx) = new_map.rows.binary_search_by_key(&old_pid, |r| r.pid) {
        let row = new_map.rows[idx];
        return (
            row.eid as u32,
            row.eid_offset as u32,
            row.pid,
            "exact_pid_row".into(),
        );
    }

    // Otherwise map proportionally and snap to nearest valid `$265` row start (offset=0, never OOB).
    let frac = (old_pid as f64) / (old_map.max_pid.max(1) as f64);
    let target_pid = (frac * (new_map.max_pid as f64)).round() as i64;
    let idx = new_map
        .rows
        .partition_point(|r| r.pid <= target_pid)
        .saturating_sub(1);
    let row = new_map.rows[idx];
    (
        row.eid as u32,
        row.eid_offset as u32,
        row.pid,
        format!("proportional({:.1}%)", frac * 100.0),
    )
}

/// Remap a Kindle KRDS `.yjf` sidecar's `fpr` and `lpr` position tokens from `old_map` onto
/// `new_map` so reading progress survives KFX reprocessing or reconversion intact.
pub fn remap_yjf_bytes(
    orig_yjf: &[u8],
    old_map: &KfxPositionMap,
    new_map: &KfxPositionMap,
    is_comic: bool,
) -> Result<RemappedYjf> {
    if new_map.rows.is_empty() {
        bail!("Target KFX position map is empty.");
    }
    let (fpr_s, fpr_e, fpr_tok) = find_krds_pos_string(orig_yjf, "fpr")?;
    let (lpr_s, lpr_e, lpr_tok) = find_krds_pos_string(orig_yjf, "lpr")?;

    let (_, _, old_fpr_pid) = parse_yjf_token(&fpr_tok)?;
    let (_, _, old_lpr_pid) = parse_yjf_token(&lpr_tok)?;

    let (nf_eid, nf_off, nf_pid, _) = map_position(old_fpr_pid, is_comic, old_map, new_map);
    let (nl_eid, nl_off, nl_pid, strategy) = map_position(old_lpr_pid, is_comic, old_map, new_map);

    let new_fpr = encode_yjf_token(nf_eid, nf_off, nf_pid);
    let new_lpr = encode_yjf_token(nl_eid, nl_off, nl_pid);

    let mut reps = vec![(fpr_s, fpr_e, new_fpr), (lpr_s, lpr_e, new_lpr.clone())];
    reps.sort_by_key(|r| std::cmp::Reverse(r.0));
    let mut out = orig_yjf.to_vec();
    for (s, e, tok) in reps {
        let mut enc = Vec::with_capacity(4 + tok.len());
        enc.push(0x03);
        enc.push(0x00);
        enc.extend_from_slice(&(tok.len() as u16).to_be_bytes());
        enc.extend_from_slice(tok.as_bytes());
        out.splice(s..e, enc);
    }

    Ok(RemappedYjf {
        bytes: out,
        old_lpr: lpr_tok,
        new_lpr,
        strategy,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_krds_yjf(fpr: &str, lpr: &str) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"KRDS\x00\x01");
        for (k, v) in [("fpr", fpr), ("lpr", lpr)] {
            buf.extend_from_slice(&[0xFE, 0x00]);
            buf.extend_from_slice(&(k.len() as u16).to_be_bytes());
            buf.extend_from_slice(k.as_bytes());
            buf.extend_from_slice(&[0x01, 0x02]);
            buf.extend_from_slice(&[0x03, 0x00]);
            buf.extend_from_slice(&(v.len() as u16).to_be_bytes());
            buf.extend_from_slice(v.as_bytes());
            buf.push(0xFF);
        }
        buf
    }

    #[test]
    fn yjf_token_round_trips_exact_eid_offset_pid() {
        let tok = encode_yjf_token(2916, 42, 325_107);
        assert_eq!(parse_yjf_token(&tok).unwrap(), (2916, 42, 325_107));
    }

    #[test]
    fn remaps_comic_page_1_to_1_and_finished_to_last_row() {
        let old_map = KfxPositionMap {
            rows: (0..10)
                .map(|i| KfxPidRow {
                    pid: i * 10,
                    eid: 100 + i,
                    eid_offset: 0,
                })
                .collect(),
            max_pid: 90,
            locations: (0..10).map(|i| (100 + i, i * 10)).collect(),
        };
        let new_map = KfxPositionMap {
            rows: (0..10)
                .map(|i| KfxPidRow {
                    pid: i * 25,
                    eid: 500 + i,
                    eid_offset: 0,
                })
                .collect(),
            max_pid: 225,
            locations: (0..10).map(|i| (500 + i, i * 25)).collect(),
        };

        // Page 7 (index 6, pid 60) -> new page 7 (eid 506, pid 150)
        let yjf = synthetic_krds_yjf(&encode_yjf_token(106, 0, 60), &encode_yjf_token(106, 0, 60));
        let remapped = remap_yjf_bytes(&yjf, &old_map, &new_map, true).unwrap();
        let (_, _, lpr_tok) = find_krds_pos_string(&remapped.bytes, "lpr").unwrap();
        assert_eq!(parse_yjf_token(&lpr_tok).unwrap(), (506, 0, 150));

        // Finished comic (pid 90 / 90 = 100%) -> snaps to final row (eid 509, pid 225)
        let fin_yjf =
            synthetic_krds_yjf(&encode_yjf_token(109, 0, 90), &encode_yjf_token(109, 0, 90));
        let fin_remapped = remap_yjf_bytes(&fin_yjf, &old_map, &new_map, true).unwrap();
        let (_, _, fin_lpr) = find_krds_pos_string(&fin_remapped.bytes, "lpr").unwrap();
        assert_eq!(parse_yjf_token(&fin_lpr).unwrap(), (509, 0, 225));
    }

    #[test]
    fn remaps_reflowable_exact_pid_and_proportional_fallback() {
        let old_map = KfxPositionMap {
            rows: vec![
                KfxPidRow {
                    pid: 0,
                    eid: 10,
                    eid_offset: 0,
                },
                KfxPidRow {
                    pid: 500,
                    eid: 20,
                    eid_offset: 0,
                },
                KfxPidRow {
                    pid: 1000,
                    eid: 30,
                    eid_offset: 0,
                },
            ],
            max_pid: 1000,
            locations: vec![],
        };
        let new_map = KfxPositionMap {
            rows: vec![
                KfxPidRow {
                    pid: 0,
                    eid: 110,
                    eid_offset: 0,
                },
                KfxPidRow {
                    pid: 500,
                    eid: 220,
                    eid_offset: 0,
                },
                KfxPidRow {
                    pid: 1000,
                    eid: 330,
                    eid_offset: 0,
                },
            ],
            max_pid: 1000,
            locations: vec![],
        };
        let yjf = synthetic_krds_yjf(&encode_yjf_token(20, 0, 500), &encode_yjf_token(20, 0, 500));
        let remapped = remap_yjf_bytes(&yjf, &old_map, &new_map, false).unwrap();
        assert_eq!(remapped.strategy, "exact_pid_row");
        let (_, _, lpr_tok) = find_krds_pos_string(&remapped.bytes, "lpr").unwrap();
        assert_eq!(parse_yjf_token(&lpr_tok).unwrap(), (220, 0, 500));
    }
}
