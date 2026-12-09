//! Pure-Rust O(1)-RAM MOBI / AZW3 (PalmDB + MOBI + EXTH) inspector & DRM check.

use super::ParsedBookMetadata;
use anyhow::{Result, bail};
use kt_core::image_sniff::detect_image_ext;
use kt_metadata::{normalize_asin, normalize_isbn};
use std::{
    fs::File,
    io::{Read as _, Seek as _, SeekFrom},
    path::Path,
};

const MAX_MOBI_RECORD_READ: u64 = 64 * 1024 * 1024;

struct PdbHeaderInfo {
    pdb_name: String,
    records: Vec<(u64, u64)>,
}

fn read_pdb_header(file: &mut File) -> Result<PdbHeaderInfo> {
    let file_len = file.metadata()?.len();
    if file_len < 78 {
        bail!("File is too short to be a MOBI/AZW3 book.");
    }
    let mut header = [0u8; 78];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut header)?;

    let pdb_name = header[0..32]
        .split(|&b| b == 0)
        .next()
        .map(|s| String::from_utf8_lossy(s).trim().to_owned())
        .unwrap_or_default();

    let num_records = u16::from_be_bytes([header[76], header[77]]) as usize;
    let table_bytes = (num_records as u64) * 8;
    if num_records == 0 || 78 + table_bytes > file_len {
        bail!("Invalid MOBI/AZW3 PalmDB record table.");
    }

    let mut table = vec![0u8; num_records * 8];
    file.read_exact(&mut table)?;
    let mut offsets = Vec::with_capacity(num_records);
    for i in 0..num_records {
        let base = i * 8;
        let off = u32::from_be_bytes(table[base..base + 4].try_into().unwrap()) as u64;
        offsets.push(off);
    }

    let mut records = Vec::with_capacity(num_records);
    for i in 0..num_records {
        let start = offsets[i];
        let end = if i + 1 < num_records {
            offsets[i + 1]
        } else {
            file_len
        };
        if start > end || end > file_len {
            bail!("Corrupt MOBI/AZW3 record offsets.");
        }
        records.push((start, end));
    }
    Ok(PdbHeaderInfo { pdb_name, records })
}

fn read_pdb_record(file: &mut File, range: (u64, u64)) -> Result<Vec<u8>> {
    let len = range.1.saturating_sub(range.0);
    if len > MAX_MOBI_RECORD_READ {
        bail!("MOBI/AZW3 record is unexpectedly large ({len} bytes).");
    }
    let mut buf = vec![0u8; len as usize];
    file.seek(SeekFrom::Start(range.0))?;
    file.read_exact(&mut buf)?;
    Ok(buf)
}

pub(super) fn verify_drm_free_mobi_file(path: &Path) -> Result<()> {
    let mut file = File::open(path)?;
    let pdb = read_pdb_header(&mut file)?;
    let rec0 = read_pdb_record(&mut file, pdb.records[0])?;
    if rec0.len() < 32 || &rec0[16..20] != b"MOBI" {
        bail!("Invalid MOBI/AZW3 header.");
    }
    let encryption = u16::from_be_bytes([rec0[12], rec0[13]]);
    if encryption != 0 {
        bail!("DRM-protected books are not supported.");
    }
    Ok(())
}

pub(super) fn inspect_mobi(path: &Path, fallback_title: &str) -> Result<ParsedBookMetadata> {
    let mut file = File::open(path)?;
    let pdb = read_pdb_header(&mut file)?;
    let rec0 = read_pdb_record(&mut file, pdb.records[0])?;
    if rec0.len() < 32 || &rec0[16..20] != b"MOBI" {
        bail!("Invalid MOBI/AZW3 header.");
    }
    let encryption = u16::from_be_bytes([rec0[12], rec0[13]]);
    if encryption != 0 {
        bail!("DRM-protected books are not supported.");
    }

    let mobi_hdr_len = u32::from_be_bytes(rec0[20..24].try_into().unwrap()) as usize;
    let mut title = String::new();
    let mut authors = Vec::new();
    let mut publisher = String::new();
    let mut description = String::new();
    let mut pub_date = String::new();
    let mut language = String::new();
    let mut tags: Vec<String> = Vec::new();
    let mut isbn = String::new();
    let mut asin = String::new();
    let mut cover_offset: Option<u32> = None;

    if rec0.len() >= 92 {
        let fn_off = u32::from_be_bytes(rec0[84..88].try_into().unwrap()) as usize;
        let fn_len = u32::from_be_bytes(rec0[88..92].try_into().unwrap()) as usize;
        if fn_len > 0 && fn_off.saturating_add(fn_len) <= rec0.len() {
            title = String::from_utf8_lossy(&rec0[fn_off..fn_off + fn_len])
                .trim()
                .to_owned();
        }
    }

    let first_image_index = if rec0.len() >= 112 {
        u32::from_be_bytes(rec0[108..112].try_into().unwrap())
    } else {
        u32::MAX
    };

    // Parse EXTH header if flag bit 0x40 is set (at offset 128)
    let exth_flags = if rec0.len() >= 132 {
        u32::from_be_bytes(rec0[128..132].try_into().unwrap())
    } else {
        0
    };
    let exth_start = 16usize.saturating_add(mobi_hdr_len);
    if exth_flags & 0x40 != 0
        && exth_start.saturating_add(12) <= rec0.len()
        && &rec0[exth_start..exth_start + 4] == b"EXTH"
    {
        let count =
            u32::from_be_bytes(rec0[exth_start + 8..exth_start + 12].try_into().unwrap()) as usize;
        let mut pos = exth_start + 12;
        for _ in 0..count {
            if pos + 8 > rec0.len() {
                break;
            }
            let rtype = u32::from_be_bytes(rec0[pos..pos + 4].try_into().unwrap());
            let rlen = u32::from_be_bytes(rec0[pos + 4..pos + 8].try_into().unwrap()) as usize;
            if rlen < 8 || pos.saturating_add(rlen) > rec0.len() {
                break;
            }
            let payload = &rec0[pos + 8..pos + rlen];
            match rtype {
                100 => {
                    let a = String::from_utf8_lossy(payload).trim().to_owned();
                    if !a.is_empty() {
                        authors.push(a);
                    }
                }
                101 if publisher.is_empty() => {
                    let p = String::from_utf8_lossy(payload).trim().to_owned();
                    if !p.is_empty() {
                        publisher = p;
                    }
                }
                103 if description.is_empty() => {
                    let d = String::from_utf8_lossy(payload).trim().to_owned();
                    if !d.is_empty() {
                        description = d;
                    }
                }
                104 if isbn.is_empty() => {
                    let raw = String::from_utf8_lossy(payload);
                    if let Some(found) = normalize_isbn(&raw) {
                        isbn = found;
                    }
                }
                105 => {
                    let raw = String::from_utf8_lossy(payload);
                    for part in raw.split([';', ',']) {
                        let tag = part.trim();
                        if !tag.is_empty()
                            && !tags
                                .iter()
                                .any(|existing| existing.eq_ignore_ascii_case(tag))
                        {
                            tags.push(tag.to_owned());
                        }
                    }
                }
                106 if pub_date.is_empty() => {
                    let dt = String::from_utf8_lossy(payload).trim().to_owned();
                    if !dt.is_empty() {
                        pub_date = dt;
                    }
                }
                113 | 504 if asin.is_empty() => {
                    let raw = String::from_utf8_lossy(payload);
                    if let Some(found) = normalize_asin(&raw) {
                        asin = found;
                    }
                }
                201 if payload.len() >= 4 => {
                    cover_offset = Some(u32::from_be_bytes(payload[0..4].try_into().unwrap()));
                }
                503 => {
                    let t = String::from_utf8_lossy(payload).trim().to_owned();
                    if !t.is_empty() {
                        title = t;
                    }
                }
                524 if language.is_empty() => {
                    let lang = String::from_utf8_lossy(payload).trim().to_owned();
                    if !lang.is_empty() {
                        language = lang;
                    }
                }
                _ => {}
            }
            pos += rlen;
        }
    }

    if title.is_empty() {
        title = if pdb.pdb_name.is_empty() {
            fallback_title.to_owned()
        } else {
            pdb.pdb_name
        };
    }

    let cover = cover_offset.and_then(|off| {
        let rec_idx = first_image_index.checked_add(off)? as usize;
        let &range = pdb.records.get(rec_idx)?;
        let bytes = read_pdb_record(&mut file, range).ok()?;
        if bytes.len() > 16 {
            Some((detect_image_ext(&bytes), bytes))
        } else {
            None
        }
    });

    Ok(ParsedBookMetadata {
        title,
        author: authors.join("; "),
        series: String::new(),
        series_index: String::new(),
        isbn,
        asin,
        description,
        publisher,
        pub_date,
        language,
        tags,
        sort_title: String::new(),
        author_sort: String::new(),
        direction: "ltr".into(),
        cover,
    })
}
