use crate::engine::{
    books::detect_image_ext,
    epub_kfx::{EpubCompileOverrides, compile_epub_to_kfx_with_overrides},
    kfx::ValidationSummary,
    sidecars::KindleSidecarBundle,
};
use anyhow::{Context, Result, bail};
use std::{
    borrow::Cow,
    collections::HashMap,
    fs::{self, File},
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

const MAX_MOBI_RECORD_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TOTAL_TEXT_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct ExtractedMobi {
    pub title: String,
    pub authors: Vec<String>,
    pub publisher: Option<String>,
    pub description: Option<String>,
    pub issue_date: Option<String>,
    pub language: String,
    pub chapters: Vec<(String, String)>,
    pub images: Vec<(String, Vec<u8>)>,
    pub cover_image_name: Option<String>,
}

struct TempFileGuard(Option<PathBuf>);
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fs::remove_file(p);
        }
    }
}

fn read_pdb_records(file: &mut File) -> Result<(String, Vec<(u64, u64)>)> {
    let file_len = file.metadata()?.len();
    if file_len < 78 {
        bail!("File is too short to be a MOBI/AZW3 book.");
    }
    let mut hdr = [0u8; 78];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut hdr)?;
    let pdb_name = hdr[0..32]
        .split(|&b| b == 0)
        .next()
        .map(|s| String::from_utf8_lossy(s).trim().to_owned())
        .unwrap_or_default();
    let num_records = u16::from_be_bytes([hdr[76], hdr[77]]) as usize;
    if num_records == 0 || 78 + (num_records as u64) * 8 > file_len {
        bail!("Invalid MOBI/AZW3 PalmDB record table.");
    }
    let mut table = vec![0u8; num_records * 8];
    file.read_exact(&mut table)?;
    let mut offsets = Vec::with_capacity(num_records);
    for i in 0..num_records {
        offsets.push(u32::from_be_bytes(table[i * 8..i * 8 + 4].try_into().unwrap()) as u64);
    }
    let mut spans = Vec::with_capacity(num_records);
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
        spans.push((start, end));
    }
    Ok((pdb_name, spans))
}

fn read_record_into(file: &mut File, span: (u64, u64), buf: &mut Vec<u8>) -> Result<()> {
    let len = span.1.saturating_sub(span.0);
    if len > MAX_MOBI_RECORD_BYTES {
        bail!("MOBI/AZW3 record exceeds safety limit ({len} bytes).");
    }
    buf.resize(len as usize, 0);
    file.seek(SeekFrom::Start(span.0))?;
    file.read_exact(buf)?;
    Ok(())
}

fn read_record(file: &mut File, span: (u64, u64)) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    read_record_into(file, span, &mut buf)?;
    Ok(buf)
}

/// Strip trailing MOBI extra-data entries (`extra_data_flags` bits 1..15 + bit 0 multibyte overlap).
fn strip_trailing_entries(mut data: &[u8], flags: u16) -> &[u8] {
    for bit in (1..16).rev() {
        if flags & (1 << bit) != 0 {
            if data.is_empty() {
                return data;
            }
            // Read backward-encoded big-endian 7-bit varint from the end of the slice
            let mut size = 0usize;
            let mut shift = 0u32;
            let mut pos = data.len();
            while pos > 0 && shift < 28 {
                pos -= 1;
                let b = data[pos];
                size |= ((b & 0x7F) as usize) << shift;
                shift += 7;
                if b & 0x80 != 0 {
                    break;
                }
            }
            if size > 0 && size <= data.len() {
                data = &data[..data.len() - size];
            }
        }
    }
    if flags & 1 != 0 && !data.is_empty() {
        let overlap = ((data[data.len() - 1] & 0x03) as usize) + 1;
        if overlap <= data.len() {
            data = &data[..data.len() - overlap];
        }
    }
    data
}

/// Pure-Rust PalmDOC LZ77 decompressor (compression type 2).
#[allow(dead_code)]
pub fn decompress_palmdoc(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len() * 2);
    decompress_palmdoc_into(src, &mut out);
    out
}

fn decompress_palmdoc_into(src: &[u8], out: &mut Vec<u8>) {
    out.reserve(src.len());
    let mut i = 0usize;
    while i < src.len() {
        let b = src[i];
        i += 1;
        match b {
            0x00 | 0x09..=0x7F => out.push(b),
            0x01..=0x08 => {
                let count = (b as usize).min(src.len().saturating_sub(i));
                out.extend_from_slice(&src[i..i + count]);
                i += count;
            }
            0x80..=0xBF => {
                if i >= src.len() {
                    break;
                }
                let next = src[i];
                i += 1;
                let combined = ((b as usize) << 8) | (next as usize);
                let dist = (combined >> 3) & 0x07FF;
                let len = (combined & 0x07) + 3;
                if dist > 0 && dist <= out.len() {
                    let start = out.len() - dist;
                    if dist >= len {
                        out.extend_from_within(start..start + len);
                    } else {
                        for _ in 0..len {
                            let idx = out.len() - dist;
                            out.push(out[idx]);
                        }
                    }
                }
            }
            0xC0..=0xFF => {
                out.push(b' ');
                out.push(b ^ 0x80);
            }
        }
    }
}

/// Pure-Rust HUFF/CDIC decompressor (compression type 17480).
/// Stores all CDIC dictionary entries contiguously in a single arena to avoid
/// tens of thousands of tiny per-entry heap allocations.
struct HuffCdicDecoder {
    table1: [(u8, bool, u32); 256], // (codelen, term, maxcode)
    mincode: [u32; 33],
    maxcode: [u32; 33],
    dict_arena: Vec<u8>,
    dict_entries: Vec<(u32, u32, bool)>, // (offset, len, is_terminal)
}

impl HuffCdicDecoder {
    fn load(
        file: &mut File,
        spans: &[(u64, u64)],
        huff_rec: usize,
        huff_count: usize,
    ) -> Result<Self> {
        if huff_count < 2 || huff_rec + huff_count > spans.len() {
            bail!("Invalid HUFF/CDIC record range.");
        }
        let huff = read_record(file, spans[huff_rec])?;
        if huff.len() < 24 || &huff[0..4] != b"HUFF" {
            bail!("Missing HUFF header.");
        }
        let off1 = u32::from_be_bytes(huff[16..20].try_into().unwrap()) as usize;
        let off2 = u32::from_be_bytes(huff[20..24].try_into().unwrap()) as usize;
        if off1 + 256 * 4 > huff.len() || off2 + 64 * 4 > huff.len() {
            bail!("Truncated HUFF lookup tables.");
        }
        let mut table1 = [(0u8, false, 0u32); 256];
        for (i, slot) in table1.iter_mut().enumerate() {
            let v = u32::from_be_bytes(huff[off1 + i * 4..off1 + i * 4 + 4].try_into().unwrap());
            let codelen = (v & 0x1F) as u8;
            let term = (v & 0x80) != 0;
            let maxcode = v >> 8;
            *slot = (codelen, term, maxcode);
        }
        let mut mincode = [0u32; 33];
        let mut maxcode = [0u32; 33];
        for codelen in 1..=32usize {
            let base = off2 + (codelen - 1) * 8;
            let min_v = u32::from_be_bytes(huff[base..base + 4].try_into().unwrap());
            let max_v = u32::from_be_bytes(huff[base + 4..base + 8].try_into().unwrap());
            mincode[codelen] = min_v.wrapping_shl((32 - codelen) as u32);
            maxcode[codelen] = max_v
                .wrapping_add(1)
                .wrapping_shl((32 - codelen) as u32)
                .wrapping_sub(1);
        }

        let mut dict_arena = Vec::new();
        let mut dict_entries = Vec::new();
        let mut cdic = Vec::new();
        for &span in &spans[(huff_rec + 1)..(huff_rec + huff_count)] {
            read_record_into(file, span, &mut cdic)?;
            if cdic.len() < 16 || &cdic[0..4] != b"CDIC" {
                continue;
            }
            let code_bits = u32::from_be_bytes(cdic[12..16].try_into().unwrap()).min(16);
            let n = (1usize << code_bits).min((cdic.len().saturating_sub(16)) / 2);
            dict_entries.reserve(n);
            for k in 0..n {
                let off = u16::from_be_bytes([cdic[16 + k * 2], cdic[17 + k * 2]]) as usize;
                let abs = 16 + off;
                if abs + 2 > cdic.len() {
                    break;
                }
                let blen = u16::from_be_bytes([cdic[abs], cdic[abs + 1]]);
                let slen = (blen & 0x7FFF) as usize;
                let term = (blen & 0x8000) != 0;
                if abs + 2 + slen <= cdic.len() {
                    let start = dict_arena.len() as u32;
                    dict_arena.extend_from_slice(&cdic[abs + 2..abs + 2 + slen]);
                    dict_entries.push((start, slen as u32, term));
                }
            }
        }
        Ok(Self {
            table1,
            mincode,
            maxcode,
            dict_arena,
            dict_entries,
        })
    }

    fn decompress_into(&self, data: &[u8], out: &mut Vec<u8>) {
        out.reserve(data.len());
        self.unpack(data, out, 0);
    }

    fn unpack(&self, data: &[u8], out: &mut Vec<u8>, depth: usize) {
        if depth > 24 || data.is_empty() {
            return;
        }
        let mut bitpos = 0usize;
        let total_bits = data.len() * 8;
        while bitpos < total_bits {
            let byte_idx = bitpos >> 3;
            let bit_off = bitpos & 7;
            let x = if byte_idx + 8 <= data.len() {
                u64::from_be_bytes(data[byte_idx..byte_idx + 8].try_into().unwrap())
            } else {
                let mut acc = 0u64;
                for k in 0..8usize {
                    acc <<= 8;
                    if byte_idx + k < data.len() {
                        acc |= data[byte_idx + k] as u64;
                    }
                }
                acc
            };
            let bits = ((x << bit_off) >> 32) as u32;
            let t1 = self.table1[(bits >> 24) as usize];
            let mut codelen = t1.0 as usize;
            let mut maxc = t1.2;
            if !t1.1 {
                while codelen < 32 && bits < self.mincode[codelen] {
                    codelen += 1;
                }
                if codelen == 0 || codelen > 32 {
                    break;
                }
                maxc = self.maxcode[codelen];
            }
            if codelen == 0 || bitpos + codelen > total_bits {
                break;
            }
            bitpos += codelen;
            let shift = 32 - codelen;
            let r = (maxc.wrapping_sub(bits)) >> shift;
            if let Some(&(start, slen, is_term)) = self.dict_entries.get(r as usize) {
                let slice = &self.dict_arena[start as usize..(start + slen) as usize];
                if is_term {
                    out.extend_from_slice(slice);
                } else {
                    self.unpack(slice, out, depth + 1);
                }
            }
        }
    }
}

fn decode_cp1252(bytes: &[u8]) -> String {
    const CP1252_EXTRA: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž',
        '\u{8F}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}',
        'ž', 'Ÿ',
    ];
    let mut s = String::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            0x00..=0x7F => s.push(b as char),
            0x80..=0x9F => s.push(CP1252_EXTRA[(b - 0x80) as usize]),
            _ => s.push(b as char),
        }
    }
    s
}

fn mobi_locale_to_lang(locale: u32) -> &'static str {
    match locale & 0xFF {
        0x09 => "en",
        0x0C => "fr",
        0x07 => "de",
        0x0A => "es",
        0x10 => "it",
        0x16 => "pt",
        0x11 => "ja",
        0x04 => "zh",
        0x12 => "ko",
        0x19 => "ru",
        0x01 => "ar",
        0x0D => "he",
        _ => "en",
    }
}

fn rewrite_recindex_images<'a>(
    html: &'a str,
    image_ext_by_recindex: &[(usize, String)],
) -> Cow<'a, str> {
    if image_ext_by_recindex.is_empty() || !html.contains("recindex=") {
        return Cow::Borrowed(html);
    }
    let map: HashMap<usize, &str> = image_ext_by_recindex
        .iter()
        .map(|(idx, fname)| (*idx, fname.as_str()))
        .collect();

    let needle = "recindex=";
    let mut out = String::with_capacity(html.len() + 64);
    let mut copied = 0usize;
    let mut search_pos = 0usize;
    let bytes = html.as_bytes();

    while let Some(rel) = html[search_pos..].find(needle) {
        let attr_start = search_pos + rel;
        let val_start = attr_start + needle.len();
        if val_start >= bytes.len() {
            break;
        }
        let matched = match bytes[val_start] {
            q @ (b'"' | b'\'') => {
                let mut end = val_start + 1;
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    end += 1;
                }
                if end > val_start + 1 && end < bytes.len() && bytes[end] == q {
                    html[val_start + 1..end]
                        .parse::<usize>()
                        .ok()
                        .and_then(|id| map.get(&id).copied())
                        .map(|fname| (end + 1, fname))
                } else {
                    None
                }
            }
            b'0'..=b'9' => {
                let end = val_start + 5;
                if end <= bytes.len() && bytes[val_start..end].iter().all(u8::is_ascii_digit) {
                    html[val_start..end]
                        .parse::<usize>()
                        .ok()
                        .and_then(|id| map.get(&id).copied())
                        .map(|fname| (end, fname))
                } else {
                    None
                }
            }
            _ => None,
        };

        if let Some((attr_end, fname)) = matched {
            out.push_str(&html[copied..attr_start]);
            out.push_str("src=\"images/");
            out.push_str(fname);
            out.push('"');
            copied = attr_end;
            search_pos = attr_end;
        } else {
            search_pos = val_start;
        }
    }

    if copied == 0 {
        return Cow::Borrowed(html);
    }
    out.push_str(&html[copied..]);
    Cow::Owned(out)
}

fn split_mobi_html_into_chapters(html: &str) -> Vec<(String, String)> {
    // Lowercase once and reuse the slice for both <body> extraction and <mbp:pagebreak> splitting.
    let lower = html.to_ascii_lowercase();
    let (body, bl) = if let Some(b_start) = lower.find("<body")
        && let Some(gt) = lower[b_start..].find('>')
    {
        let start = b_start + gt + 1;
        let end = lower[start..]
            .rfind("</body>")
            .map(|e| start + e)
            .unwrap_or(html.len());
        (&html[start..end], &lower[start..end])
    } else {
        (html, lower.as_str())
    };

    // Split on <mbp:pagebreak/> variants (case-insensitive)
    let mut chunks = Vec::new();
    let mut start = 0usize;
    let mut pos = 0usize;
    while let Some(rel) = bl[pos..].find("<mbp:pagebreak") {
        let tag_start = pos + rel;
        let Some(gt_rel) = bl[tag_start..].find('>') else {
            break;
        };
        let chunk = body[start..tag_start].trim();
        if !chunk.is_empty() {
            chunks.push(chunk.to_owned());
        }
        start = tag_start + gt_rel + 1;
        pos = start;
    }
    let tail = body[start..].trim();
    if !tail.is_empty() {
        chunks.push(tail.to_owned());
    }
    if chunks.is_empty() {
        chunks.push(body.trim().to_owned());
    }

    chunks
        .into_iter()
        .enumerate()
        .map(|(i, chunk)| {
            let label = format!("Section {}", i + 1);
            (label, chunk)
        })
        .collect()
}

/// Extract full text chapters, embedded images, and rich EXTH metadata from a DRM-free
/// `.mobi` or `.azw3` (KF8 / combo) file.
pub fn extract_mobi_content(path: &Path) -> Result<ExtractedMobi> {
    let mut file = File::open(path)
        .with_context(|| format!("Couldn't open MOBI/AZW3 file {}", path.display()))?;
    let (pdb_name, spans) = read_pdb_records(&mut file)?;
    let mut hdr_rec_idx = 0usize;
    let mut rec0 = read_record(&mut file, spans[0])?;
    if rec0.len() < 32 || &rec0[16..20] != b"MOBI" {
        bail!("Invalid MOBI/AZW3 header.");
    }
    if u16::from_be_bytes([rec0[12], rec0[13]]) != 0 {
        bail!("DRM-protected books are not supported.");
    }

    // Check EXTH 121 (kf8_boundary) for dual MOBI+KF8 combo files — prefer KF8 if valid!
    let parse_exth = |rec: &[u8]| -> Vec<(u32, Vec<u8>)> {
        let mut out = Vec::new();
        if rec.len() < 132 {
            return out;
        }
        let mobi_hdr_len = u32::from_be_bytes(rec[20..24].try_into().unwrap()) as usize;
        let exth_flags = u32::from_be_bytes(rec[128..132].try_into().unwrap());
        let exth_start = 16usize.saturating_add(mobi_hdr_len);
        if exth_flags & 0x40 == 0
            || exth_start + 12 > rec.len()
            || &rec[exth_start..exth_start + 4] != b"EXTH"
        {
            return out;
        }
        let count =
            u32::from_be_bytes(rec[exth_start + 8..exth_start + 12].try_into().unwrap()) as usize;
        let mut pos = exth_start + 12;
        for _ in 0..count {
            if pos + 8 > rec.len() {
                break;
            }
            let rtype = u32::from_be_bytes(rec[pos..pos + 4].try_into().unwrap());
            let rlen = u32::from_be_bytes(rec[pos + 4..pos + 8].try_into().unwrap()) as usize;
            if rlen < 8 || pos + rlen > rec.len() {
                break;
            }
            out.push((rtype, rec[pos + 8..pos + rlen].to_vec()));
            pos += rlen;
        }
        out
    };

    let mut exth = parse_exth(&rec0);
    if let Some((_, bnd_bytes)) = exth.iter().find(|(t, _)| *t == 121)
        && bnd_bytes.len() >= 4
    {
        let kf8_idx = u32::from_be_bytes(bnd_bytes[0..4].try_into().unwrap()) as usize;
        if kf8_idx > 0
            && kf8_idx < spans.len()
            && let Ok(kf8_rec0) = read_record(&mut file, spans[kf8_idx])
            && kf8_rec0.len() >= 32
            && &kf8_rec0[16..20] == b"MOBI"
            && u16::from_be_bytes([kf8_rec0[12], kf8_rec0[13]]) == 0
        {
            hdr_rec_idx = kf8_idx;
            rec0 = kf8_rec0;
            exth = parse_exth(&rec0);
        }
    }

    let compression = u16::from_be_bytes([rec0[0], rec0[1]]);
    let text_record_count = u16::from_be_bytes([rec0[8], rec0[9]]) as usize;
    let encoding = if rec0.len() >= 32 {
        u32::from_be_bytes(rec0[28..32].try_into().unwrap())
    } else {
        65001
    };
    let locale = if rec0.len() >= 96 {
        u32::from_be_bytes(rec0[92..96].try_into().unwrap())
    } else {
        9
    };
    let first_image_index = if rec0.len() >= 112 {
        u32::from_be_bytes(rec0[108..112].try_into().unwrap()) as usize
    } else {
        usize::MAX
    };
    let huff_rec = if rec0.len() >= 116 {
        u32::from_be_bytes(rec0[112..116].try_into().unwrap()) as usize
    } else {
        0
    };
    let huff_count = if rec0.len() >= 120 {
        u32::from_be_bytes(rec0[116..120].try_into().unwrap()) as usize
    } else {
        0
    };
    let extra_data_flags = if rec0.len() >= 244 {
        u16::from_be_bytes([rec0[242], rec0[243]])
    } else {
        0
    };

    let mut title = String::new();
    if rec0.len() >= 92 {
        let off = u32::from_be_bytes(rec0[84..88].try_into().unwrap()) as usize;
        let len = u32::from_be_bytes(rec0[88..92].try_into().unwrap()) as usize;
        if len > 0 && off + len <= rec0.len() {
            title = String::from_utf8_lossy(&rec0[off..off + len])
                .trim()
                .to_owned();
        }
    }

    let mut authors = Vec::new();
    let mut publisher = None;
    let mut description = None;
    let mut issue_date = None;
    let mut language = mobi_locale_to_lang(locale).to_owned();
    let mut cover_offset: Option<usize> = None;

    for (rtype, payload) in &exth {
        let s = String::from_utf8_lossy(payload).trim().to_owned();
        match *rtype {
            100 if !s.is_empty() => authors.push(s),
            101 if !s.is_empty() && publisher.is_none() => publisher = Some(s),
            103 if !s.is_empty() && description.is_none() => description = Some(s),
            106 if !s.is_empty() && issue_date.is_none() => issue_date = Some(s),
            201 if payload.len() >= 4 => {
                cover_offset = Some(u32::from_be_bytes(payload[0..4].try_into().unwrap()) as usize);
            }
            503 if !s.is_empty() => title = s,
            524 if !s.is_empty() => language = s,
            _ => {}
        }
    }
    if title.is_empty() {
        title = pdb_name;
    }

    // Decompress all text records
    let huff_decoder = if compression == 17480 {
        Some(HuffCdicDecoder::load(
            &mut file,
            &spans,
            hdr_rec_idx + huff_rec,
            huff_count,
        )?)
    } else {
        None
    };

    let first_text = hdr_rec_idx + 1;
    let end_text = (first_text + text_record_count).min(spans.len());
    let est_text_bytes: usize = spans[first_text..end_text]
        .iter()
        .map(|(s, e)| e.saturating_sub(*s) as usize)
        .sum::<usize>()
        .saturating_mul(if compression == 1 { 1 } else { 2 })
        .min(MAX_TOTAL_TEXT_BYTES);
    let mut raw_html = Vec::with_capacity(est_text_bytes);
    let mut rec_bytes = Vec::new();
    for &span in &spans[first_text..end_text] {
        read_record_into(&mut file, span, &mut rec_bytes)?;
        let trimmed = strip_trailing_entries(&rec_bytes, extra_data_flags);
        let prev_len = raw_html.len();
        match compression {
            1 => raw_html.extend_from_slice(trimmed),
            2 => decompress_palmdoc_into(trimmed, &mut raw_html),
            17480 => {
                if let Some(d) = huff_decoder.as_ref() {
                    d.decompress_into(trimmed, &mut raw_html);
                }
            }
            other => bail!("Unsupported MOBI/AZW3 compression type {other}."),
        }
        if raw_html.len() > MAX_TOTAL_TEXT_BYTES {
            raw_html.truncate(prev_len);
            break;
        }
    }
    drop(rec_bytes);
    drop(huff_decoder);

    let html_str = if encoding == 1252 {
        decode_cp1252(&raw_html)
    } else {
        match String::from_utf8(raw_html) {
            Ok(s) => s,
            Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        }
    };

    // Extract embedded images starting at first_image_index
    let mut images = Vec::new();
    let mut recindex_map = Vec::new();
    let mut cover_image_name = None;
    let img_start = first_image_index;
    if img_start < spans.len() {
        for (offset, rec_i) in (img_start..spans.len()).enumerate() {
            let Ok(bytes) = read_record(&mut file, spans[rec_i]) else {
                continue;
            };
            if bytes.len() < 16 {
                continue;
            }
            let is_img = bytes.starts_with(&[0xFF, 0xD8, 0xFF])
                || bytes.starts_with(b"\x89PNG\r\n\x1a\n")
                || bytes.starts_with(b"GIF8")
                || (bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP");
            if !is_img {
                continue;
            }
            let ext = detect_image_ext(&bytes);
            let recindex_1based = offset + 1;
            let filename = format!("img_{recindex_1based:05}.{ext}");
            if cover_offset == Some(offset) {
                cover_image_name = Some(filename.clone());
            }
            recindex_map.push((recindex_1based, filename.clone()));
            images.push((filename, bytes));
        }
    }

    let rewritten = rewrite_recindex_images(&html_str, &recindex_map);
    let chapters = split_mobi_html_into_chapters(&rewritten);
    drop(rewritten);
    drop(html_str);

    Ok(ExtractedMobi {
        title,
        authors,
        publisher,
        description,
        issue_date,
        language,
        chapters,
        images,
        cover_image_name,
    })
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Package an `ExtractedMobi` into a clean EPUB 3 archive so our full EPUB→KFX compiler
/// automatically grants every `.mobi`/`.azw3` book Enhanced Typesetting, Drop Caps, Tables,
/// Landmarks, X-Ray, Word Wise, and `EBOK` support.
#[allow(dead_code)]
pub fn write_extracted_mobi_as_epub(
    mobi: &ExtractedMobi,
    epub_dest: &Path,
    title_override: &str,
    author_override: &str,
) -> Result<()> {
    write_extracted_mobi_as_epub_inner(mobi, epub_dest, title_override, author_override, true)
}

fn write_extracted_mobi_as_epub_inner(
    mobi: &ExtractedMobi,
    epub_dest: &Path,
    title_override: &str,
    author_override: &str,
    compress_text: bool,
) -> Result<()> {
    let file = BufWriter::with_capacity(256 * 1024, File::create(epub_dest)?);
    let mut zip = zip::ZipWriter::new(file);
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let text_opts = if compress_text {
        zip::write::SimpleFileOptions::default()
    } else {
        stored
    };

    zip.start_file("mimetype", stored)?;
    zip.write_all(b"application/epub+zip")?;

    zip.start_file("META-INF/container.xml", text_opts)?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
    )?;

    let title = if title_override.trim().is_empty() {
        &mobi.title
    } else {
        title_override
    };
    let authors_str = if author_override.trim().is_empty() {
        mobi.authors.join("; ")
    } else {
        author_override.to_owned()
    };

    let mut manifest = String::new();
    let mut spine = String::new();
    let mut nav_items = String::new();

    manifest.push_str(
        "    <item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>\n",
    );

    for (i, (label, html_body)) in mobi.chapters.iter().enumerate() {
        let ch_name = format!("ch{i:04}.xhtml");
        manifest.push_str(&format!(
            "    <item id=\"ch{i}\" href=\"{ch_name}\" media-type=\"application/xhtml+xml\"/>\n"
        ));
        spine.push_str(&format!("    <itemref idref=\"ch{i}\"/>\n"));
        nav_items.push_str(&format!(
            "      <li><a href=\"{ch_name}\">{}</a></li>\n",
            xml_escape(label)
        ));

        let xhtml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<html xmlns=\"http://www.w3.org/1999/xhtml\"><head><title>{}</title></head><body>\n{html_body}\n</body></html>",
            xml_escape(label)
        );
        zip.start_file(format!("OEBPS/{ch_name}"), text_opts)?;
        zip.write_all(xhtml.as_bytes())?;
    }

    for (i, (fname, bytes)) in mobi.images.iter().enumerate() {
        let media = if fname.ends_with(".png") {
            "image/png"
        } else if fname.ends_with(".gif") {
            "image/gif"
        } else if fname.ends_with(".webp") {
            "image/webp"
        } else {
            "image/jpeg"
        };
        let props = if mobi.cover_image_name.as_deref() == Some(fname.as_str()) {
            " properties=\"cover-image\""
        } else {
            ""
        };
        manifest.push_str(&format!(
            "    <item id=\"img{i}\" href=\"images/{fname}\" media-type=\"{media}\"{props}/>\n"
        ));
        zip.start_file(format!("OEBPS/images/{fname}"), stored)?;
        zip.write_all(bytes)?;
    }

    let mut extra_meta = String::new();
    for a in authors_str
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        extra_meta.push_str(&format!("    <dc:creator>{}</dc:creator>\n", xml_escape(a)));
    }
    if let Some(ref p) = mobi.publisher {
        extra_meta.push_str(&format!(
            "    <dc:publisher>{}</dc:publisher>\n",
            xml_escape(p)
        ));
    }
    if let Some(ref d) = mobi.description {
        extra_meta.push_str(&format!(
            "    <dc:description>{}</dc:description>\n",
            xml_escape(d)
        ));
    }
    if let Some(ref dt) = mobi.issue_date {
        extra_meta.push_str(&format!("    <dc:date>{}</dc:date>\n", xml_escape(dt)));
    }

    let opf = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<package xmlns=\"http://www.idpf.org/2007/opf\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" version=\"3.0\">\n  <metadata>\n    <dc:title>{}</dc:title>\n    <dc:language>{}</dc:language>\n{extra_meta}  </metadata>\n  <manifest>\n{manifest}  </manifest>\n  <spine>\n{spine}  </spine>\n</package>",
        xml_escape(title),
        xml_escape(&mobi.language),
    );
    zip.start_file("OEBPS/content.opf", text_opts)?;
    zip.write_all(opf.as_bytes())?;

    let nav = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\"><body><nav epub:type=\"toc\"><ol>\n{nav_items}    </ol></nav></body></html>"
    );
    zip.start_file("OEBPS/nav.xhtml", text_opts)?;
    zip.write_all(nav.as_bytes())?;

    zip.finish()?;
    Ok(())
}

/// Re-compile a DRM-free `.mobi`, `.azw3`, `.azw`, or `.prc` file into native
/// Enhanced-Typesetting KFX + X-Ray, Word Wise, and Lockscreen Cover sidecars!
#[allow(dead_code, clippy::too_many_arguments)]
pub fn compile_mobi_to_kfx_with_sidecars<F>(
    mobi_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    progress: F,
) -> Result<(ValidationSummary, KindleSidecarBundle)>
where
    F: FnMut(&str, f32),
{
    compile_mobi_to_kfx_with_overrides(
        mobi_path,
        output,
        title,
        author,
        identity,
        asin,
        &EpubCompileOverrides {
            auto_generate_cover: true,
            ..Default::default()
        },
        progress,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn compile_mobi_to_kfx_with_overrides<F>(
    mobi_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    overrides: &EpubCompileOverrides<'_>,
    mut progress: F,
) -> Result<(ValidationSummary, KindleSidecarBundle)>
where
    F: FnMut(&str, f32),
{
    progress("Extracting MOBI/AZW3 text & images", 0.05);
    let mut extracted = extract_mobi_content(mobi_path)?;
    let staged_epub = output.with_extension("mobi-stage.epub");
    let _guard = TempFileGuard(Some(staged_epub.clone()));
    progress("Preparing Enhanced Typesetting KFX pipeline", 0.15);
    // Stage with Stored entries (no wasted Deflate+Inflate round-trip on a temp file)
    // and release extracted chapter/image buffers before compiling KFX.
    write_extracted_mobi_as_epub_inner(&extracted, &staged_epub, title, author, false)?;
    let eff_title = if title.trim().is_empty() {
        std::mem::take(&mut extracted.title)
    } else {
        title.to_owned()
    };
    drop(extracted);
    compile_epub_to_kfx_with_overrides(
        &staged_epub,
        output,
        &eff_title,
        author,
        identity,
        asin,
        overrides,
        |msg, frac| progress(msg, 0.18 + 0.82 * frac.clamp(0.0, 1.0)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::images::encode_opaque_jpeg_rgb;
    use image::{Rgb, RgbImage};
    use uuid::Uuid;

    fn build_synthetic_palmdoc_mobi(html: &str, img_bytes: &[u8]) -> Vec<u8> {
        // Simple PalmDOC compression: emit literal runs of up to 8 bytes
        let mut compressed = Vec::new();
        for chunk in html.as_bytes().chunks(8) {
            compressed.push(chunk.len() as u8);
            compressed.extend_from_slice(chunk);
        }

        // Build EXTH header with author (100), publisher (101), description (103), cover offset (201), title (503)
        let mut exth_body = Vec::new();
        let mut push_exth = |rtype: u32, val: &[u8]| {
            exth_body.extend_from_slice(&rtype.to_be_bytes());
            exth_body.extend_from_slice(&((8 + val.len()) as u32).to_be_bytes());
            exth_body.extend_from_slice(val);
        };
        push_exth(100, b"Jules Verne");
        push_exth(101, b"Hetzel Press");
        push_exth(103, b"Classic voyage.");
        push_exth(201, &0u32.to_be_bytes());
        push_exth(503, b"Twenty Thousand Leagues");
        let mut exth = Vec::new();
        exth.extend_from_slice(b"EXTH");
        exth.extend_from_slice(&((12 + exth_body.len()) as u32).to_be_bytes());
        exth.extend_from_slice(&5u32.to_be_bytes());
        exth.extend_from_slice(&exth_body);

        // Record 0: 16-byte PalmDOC + 232-byte MOBI header + EXTH
        let mut rec0 = vec![0u8; 16 + 232];
        rec0[0..2].copy_from_slice(&2u16.to_be_bytes()); // PalmDOC compression
        rec0[4..8].copy_from_slice(&(html.len() as u32).to_be_bytes());
        rec0[8..10].copy_from_slice(&1u16.to_be_bytes()); // 1 text record
        rec0[10..12].copy_from_slice(&4096u16.to_be_bytes());
        rec0[12..14].copy_from_slice(&0u16.to_be_bytes()); // unencrypted
        rec0[16..20].copy_from_slice(b"MOBI");
        rec0[20..24].copy_from_slice(&232u32.to_be_bytes());
        rec0[28..32].copy_from_slice(&65001u32.to_be_bytes()); // UTF-8
        rec0[108..112].copy_from_slice(&2u32.to_be_bytes()); // first_image_index = record 2
        rec0[128..132].copy_from_slice(&0x40u32.to_be_bytes()); // EXTH flag
        rec0.extend_from_slice(&exth);

        let records: [&[u8]; 3] = [&rec0, &compressed, img_bytes];
        let mut pdb = vec![0u8; 78 + records.len() * 8];
        pdb[0..9].copy_from_slice(b"TestMobi\0");
        pdb[76..78].copy_from_slice(&(records.len() as u16).to_be_bytes());
        let mut offset = pdb.len() as u32;
        for (i, rec) in records.iter().enumerate() {
            let base = 78 + i * 8;
            pdb[base..base + 4].copy_from_slice(&offset.to_be_bytes());
            offset += rec.len() as u32;
        }
        for rec in records {
            pdb.extend_from_slice(rec);
        }
        pdb
    }

    #[test]
    fn decompresses_palmdoc_and_extracts_mobi_to_epub() {
        let dir = std::env::temp_dir().join(format!("kindle-mobi-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let mobi_path = dir.join("voyage.mobi");
        let epub_path = dir.join("voyage.epub");

        let img = RgbImage::from_pixel(120, 180, Rgb([20, 90, 160]));
        let jpg = encode_opaque_jpeg_rgb(&img, 85).unwrap();
        let html = "<html><body><h1>Chapter 1</h1><p>Under the sea.</p><img recindex=\"00001\"/><mbp:pagebreak/><h1>Chapter 2</h1><p>The Nautilus.</p></body></html>";
        fs::write(&mobi_path, build_synthetic_palmdoc_mobi(html, &jpg)).unwrap();

        let extracted = extract_mobi_content(&mobi_path).unwrap();
        assert_eq!(extracted.title, "Twenty Thousand Leagues");
        assert_eq!(extracted.authors, vec!["Jules Verne"]);
        assert_eq!(extracted.publisher.as_deref(), Some("Hetzel Press"));
        assert_eq!(extracted.chapters.len(), 2);
        assert!(
            extracted.chapters[0]
                .1
                .contains("src=\"images/img_00001.jpg\"")
        );
        assert_eq!(extracted.cover_image_name.as_deref(), Some("img_00001.jpg"));

        write_extracted_mobi_as_epub(&extracted, &epub_path, "", "").unwrap();
        assert!(epub_path.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rewrite_recindex_handles_all_quote_and_padding_forms() {
        let map = vec![
            (1usize, "img_00001.jpg".to_owned()),
            (12usize, "img_00012.png".to_owned()),
        ];
        let html = concat!(
            "<img recindex=\"00001\"/>",
            "<img recindex='00001'/>",
            "<img recindex=\"1\"/>",
            "<img recindex='12'/>",
            "<img recindex=00012>",
            "<img recindex=\"999\"/>"
        );
        let rewritten = rewrite_recindex_images(html, &map);
        assert!(matches!(rewritten, Cow::Owned(_)));
        assert_eq!(
            rewritten.as_ref(),
            concat!(
                "<img src=\"images/img_00001.jpg\"/>",
                "<img src=\"images/img_00001.jpg\"/>",
                "<img src=\"images/img_00001.jpg\"/>",
                "<img src=\"images/img_00012.png\"/>",
                "<img src=\"images/img_00012.png\">",
                "<img recindex=\"999\"/>"
            )
        );

        let untouched = rewrite_recindex_images("<p>No images here</p>", &map);
        assert!(matches!(untouched, Cow::Borrowed(_)));
    }
}
