use anyhow::{Result, bail};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
};

const MAX_MOBI_RECORD_BYTES: u64 = 64 * 1024 * 1024;

pub(super) fn read_pdb_records(file: &mut File) -> Result<(String, Vec<(u64, u64)>)> {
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

pub(super) fn read_record_into(file: &mut File, span: (u64, u64), buf: &mut Vec<u8>) -> Result<()> {
    let len = span.1.saturating_sub(span.0);
    if len > MAX_MOBI_RECORD_BYTES {
        bail!("MOBI/AZW3 record exceeds safety limit ({len} bytes).");
    }
    buf.resize(len as usize, 0);
    file.seek(SeekFrom::Start(span.0))?;
    file.read_exact(buf)?;
    Ok(())
}

pub(super) fn read_record(file: &mut File, span: (u64, u64)) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    read_record_into(file, span, &mut buf)?;
    Ok(buf)
}

/// Strip trailing MOBI extra-data entries (`extra_data_flags` bits 1..15 + bit 0 multibyte overlap).
pub(super) fn strip_trailing_entries(mut data: &[u8], flags: u16) -> &[u8] {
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

pub(super) fn decompress_palmdoc_into(src: &[u8], out: &mut Vec<u8>) {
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
pub(super) struct HuffCdicDecoder {
    table1: [(u8, bool, u32); 256], // (codelen, term, maxcode)
    mincode: [u32; 33],
    maxcode: [u32; 33],
    dict_arena: Vec<u8>,
    dict_entries: Vec<(u32, u32, bool)>, // (offset, len, is_terminal)
}

impl HuffCdicDecoder {
    pub(super) fn load(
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

    pub(super) fn decompress_into(&self, data: &[u8], out: &mut Vec<u8>) {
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
