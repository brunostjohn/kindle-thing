use super::{
    MAX_XREF_BYTES,
    dict::{PdfDictIter, parse_first_indirect_ref},
    lex::{
        find_subslice, is_pdf_whitespace, is_pdf_ws_or_delim, rfind_subslice,
        skip_pdf_ws_and_comments,
    },
};
use rustc_hash::FxHashMap;
use std::{
    fs::File,
    io::{Read as _, Seek as _, SeekFrom},
};

#[derive(Clone, Copy, Debug)]
pub(crate) enum XRefEntry {
    Uncompressed { offset: u64 },
    Compressed { objstm_num: u32 },
}

pub(crate) trait RandomAccessBytes {
    fn total_len(&self) -> u64;
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize>;
    fn read_vec(&mut self, offset: u64, max_len: usize) -> std::io::Result<Vec<u8>> {
        let avail = self.total_len().saturating_sub(offset);
        let to_read = (max_len as u64).min(avail) as usize;
        let mut buf = vec![0u8; to_read];
        let n = self.read_at(offset, &mut buf)?;
        buf.truncate(n);
        Ok(buf)
    }
}

impl RandomAccessBytes for (&mut File, u64) {
    fn total_len(&self) -> u64 {
        self.1
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        if offset >= self.1 || buf.is_empty() {
            return Ok(0);
        }
        self.0.seek(SeekFrom::Start(offset))?;
        let mut filled = 0usize;
        while filled < buf.len() {
            match self.0.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(filled)
    }
}

impl RandomAccessBytes for &[u8] {
    fn total_len(&self) -> u64 {
        self.len() as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let Ok(off) = usize::try_from(offset) else {
            return Ok(0);
        };
        if off >= self.len() || buf.is_empty() {
            return Ok(0);
        }
        let n = (self.len() - off).min(buf.len());
        buf[..n].copy_from_slice(&self[off..off + n]);
        Ok(n)
    }
}

pub(crate) fn find_startxref_in_tail(tail: &[u8]) -> Option<u64> {
    let mut end = tail.len();
    while let Some(pos) = rfind_subslice(&tail[..end], b"startxref") {
        let left_ok = pos == 0 || is_pdf_ws_or_delim(tail[pos - 1]);
        let after = pos + 9;
        let right_ok = tail.get(after).is_some_and(|&b| is_pdf_whitespace(b));
        if left_ok && right_ok {
            let num_start = skip_pdf_ws_and_comments(tail, after);
            let mut num_end = num_start;
            while num_end < tail.len() && tail[num_end].is_ascii_digit() {
                num_end += 1;
            }
            if num_end > num_start
                && let Ok(s) = std::str::from_utf8(&tail[num_start..num_end])
                && let Ok(off) = s.parse::<u64>()
            {
                return Some(off);
            }
        }
        if pos == 0 {
            break;
        }
        end = pos;
    }
    None
}

pub(crate) struct XRefCursor<'a, S: RandomAccessBytes> {
    src: &'a mut S,
    next_off: u64,
    buf: Vec<u8>,
    pub(crate) pos: usize,
    pub(crate) eof: bool,
    total_read: usize,
}

impl<'a, S: RandomAccessBytes> XRefCursor<'a, S> {
    pub(crate) fn new(src: &'a mut S, start_off: u64) -> Self {
        Self {
            src,
            next_off: start_off,
            buf: Vec::with_capacity(64 * 1024),
            pos: 0,
            eof: false,
            total_read: 0,
        }
    }

    pub(crate) fn ensure(&mut self, min_bytes: usize) -> bool {
        while self.buf.len().saturating_sub(self.pos) < min_bytes
            && !self.eof
            && self.total_read < MAX_XREF_BYTES
        {
            if self.pos > 0 {
                self.buf.drain(..self.pos);
                self.pos = 0;
            }
            let chunk_size = (64 * 1024).min(MAX_XREF_BYTES - self.total_read);
            let Ok(chunk) = self.src.read_vec(self.next_off, chunk_size) else {
                self.eof = true;
                break;
            };
            if chunk.is_empty() {
                self.eof = true;
                break;
            }
            self.next_off = self.next_off.saturating_add(chunk.len() as u64);
            self.total_read = self.total_read.saturating_add(chunk.len());
            self.buf.extend_from_slice(&chunk);
        }
        self.buf.len().saturating_sub(self.pos) >= min_bytes
    }

    pub(crate) fn rem(&self) -> &[u8] {
        &self.buf[self.pos..]
    }

    pub(crate) fn skip_ws_and_comments(&mut self) {
        loop {
            self.ensure(64);
            let bytes = &self.buf[self.pos..];
            if bytes.is_empty() {
                break;
            }
            if is_pdf_whitespace(bytes[0]) {
                let mut k = 1usize;
                while k < bytes.len() && is_pdf_whitespace(bytes[k]) {
                    k += 1;
                }
                self.pos += k;
            } else if bytes[0] == b'%' {
                let mut k = 1usize;
                while k < bytes.len() && bytes[k] != b'\n' && bytes[k] != b'\r' {
                    k += 1;
                }
                self.pos += k;
            } else {
                break;
            }
        }
    }

    pub(crate) fn read_u64_token(&mut self) -> Option<u64> {
        self.skip_ws_and_comments();
        self.ensure(32);
        let bytes = self.rem();
        let mut k = 0usize;
        while k < bytes.len() && bytes[k].is_ascii_digit() {
            k += 1;
        }
        if k == 0 {
            return None;
        }
        let val = std::str::from_utf8(&bytes[..k]).ok()?.parse::<u64>().ok()?;
        self.pos += k;
        Some(val)
    }
}

pub(crate) struct ParsedXRefTable {
    pub(crate) xref: FxHashMap<u32, XRefEntry>,
    pub(crate) root_obj: Option<u32>,
    pub(crate) info_obj: Option<u32>,
    pub(crate) is_encrypted: bool,
}

#[derive(Default)]
pub(crate) struct XRefTrailerInfo {
    pub(crate) root: Option<u32>,
    pub(crate) info: Option<u32>,
    pub(crate) is_encrypted: bool,
    pub(crate) prev: Option<u64>,
    pub(crate) xref_stm: Option<u64>,
}

pub(crate) fn parse_trailer_dict_fields(dict: &str) -> XRefTrailerInfo {
    let mut out = XRefTrailerInfo::default();
    for (k, v) in PdfDictIter::new(dict) {
        match k {
            "/Root" => out.root = parse_first_indirect_ref(v),
            "/Info" => out.info = parse_first_indirect_ref(v),
            "/Encrypt" => {
                if v != "null" {
                    out.is_encrypted = true;
                }
            }
            "/Prev" => out.prev = v.parse::<u64>().ok(),
            "/XRefStm" => out.xref_stm = v.parse::<u64>().ok(),
            _ => {}
        }
    }
    out
}

#[inline]
pub(crate) fn read_be_uint(bytes: &[u8]) -> u64 {
    let mut v = 0u64;
    for &b in bytes {
        v = (v << 8) | u64::from(b);
    }
    v
}

pub(crate) fn parse_uint_array(val: &str) -> Option<Vec<u64>> {
    let inner = val.trim().strip_prefix('[')?.strip_suffix(']')?;
    let mut out = Vec::new();
    for tok in inner.split_ascii_whitespace() {
        out.push(tok.parse::<u64>().ok()?);
    }
    Some(out)
}

/// Parse `<obj_num> <gen_num> obj` starting at `buf[p..]`, returning `(obj_num, end_index_after_obj)`.
pub(crate) fn parse_obj_header_at(buf: &[u8], p: usize) -> Option<(u32, usize)> {
    let mut j = p;
    let num_start = j;
    while j < buf.len() && buf[j].is_ascii_digit() {
        j += 1;
    }
    if j == num_start || !buf.get(j).is_some_and(|&b| is_pdf_whitespace(b)) {
        return None;
    }
    let obj_num = std::str::from_utf8(&buf[num_start..j])
        .ok()?
        .parse::<u32>()
        .ok()?;
    while j < buf.len() && is_pdf_whitespace(buf[j]) {
        j += 1;
    }
    let gen_start = j;
    while j < buf.len() && buf[j].is_ascii_digit() {
        j += 1;
    }
    if j == gen_start || !buf.get(j).is_some_and(|&b| is_pdf_whitespace(b)) {
        return None;
    }
    while j < buf.len() && is_pdf_whitespace(buf[j]) {
        j += 1;
    }
    if !buf.get(j..)?.starts_with(b"obj") || !buf.get(j + 3).is_none_or(|&b| is_pdf_ws_or_delim(b))
    {
        return None;
    }
    Some((obj_num, j + 3))
}

pub(crate) fn scan_stream_len_for_endstream<S: RandomAccessBytes>(
    src: &mut S,
    s_start_abs: u64,
    max_scan: usize,
) -> Option<u64> {
    const CHUNK: usize = 64 * 1024;
    const OVERLAP: usize = 16;
    let mut off = s_start_abs;
    let mut scanned = 0usize;
    let mut carry = Vec::new();
    while scanned < max_scan && off < src.total_len() {
        let to_read = CHUNK.min(max_scan - scanned);
        let chunk = src.read_vec(off, to_read).ok()?;
        if chunk.is_empty() {
            break;
        }
        let carry_len = carry.len();
        let mut combined = Vec::with_capacity(carry_len + chunk.len());
        combined.extend_from_slice(&carry);
        combined.extend_from_slice(&chunk);
        if let Some(rel) = find_subslice(&combined, b"endstream") {
            let es_abs = off
                .saturating_sub(carry_len as u64)
                .saturating_add(rel as u64);
            let mut d_end = es_abs;
            if rel >= 2 && &combined[rel - 2..rel] == b"\r\n" && d_end >= s_start_abs + 2 {
                d_end -= 2;
            } else if rel >= 1 && matches!(combined[rel - 1], b'\n' | b'\r') && d_end > s_start_abs
            {
                d_end -= 1;
            }
            return Some(d_end.saturating_sub(s_start_abs));
        }
        let keep = combined.len().min(OVERLAP);
        carry.clear();
        carry.extend_from_slice(&combined[combined.len() - keep..]);
        off = off.saturating_add(chunk.len() as u64);
        scanned = scanned.saturating_add(chunk.len());
    }
    None
}
