use crate::engine::{
    doc_formats::{
        NormalizedBook, NormalizedChapter, NormalizedImage,
        write_normalized_book_as_staged_epub_with_progress, xml_escape,
    },
    epub_kfx::{EpubCompileOverrides, compile_epub_to_kfx_with_overrides},
    images::{MediaBlob, encode_opaque_jpeg_rgb},
    ion::{IonValue, SID_VERSION, SymbolTable},
    kfx::{
        EntityPayload, KfxContainer, KfxEntity, ValidationSummary, fragment_order,
        make_container_id,
    },
    sidecars::KindleSidecarBundle,
};
use anyhow::{Context, Result, bail};
use flate2::read::{DeflateDecoder, ZlibDecoder};
use image::{Rgb, RgbImage};
use rustc_hash::{FxHashMap, FxHashSet};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{Cursor, Read as _, Seek as _, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
};
use uuid::Uuid;

const SID_RAW_MEDIA: u32 = 417;
const SID_ENTITY_MAP: u32 = 419;
const DEFAULT_PAGE_W_PT: f64 = 612.0; // US Letter width in pt
const DEFAULT_PAGE_H_PT: f64 = 792.0; // US Letter height in pt

#[derive(Clone, Debug, PartialEq)]
pub struct PdfPageBox {
    pub width_pt: f64,
    pub height_pt: f64,
    pub rotation: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdfOutlineItem {
    pub title: String,
    pub page_index: usize,
}

#[derive(Clone, Debug)]
pub struct PdfMetadata {
    pub title: String,
    pub author: String,
    pub subject: String,
    pub page_count: usize,
    pub pages: Vec<PdfPageBox>,
    pub outlines: Vec<PdfOutlineItem>,
}

/// Alias for [`PdfMetadata`] used by single-pass [`PdfFullInspection`].
#[allow(dead_code)]
pub type PdfInfo = PdfMetadata;

/// Single-pass PDF inspection result combining structural metadata, comic/manga classification,
/// and optional cover JPEG without reading or parsing the PDF multiple times.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug)]
pub struct PdfFullInspection {
    pub info: PdfInfo,
    pub is_comic: bool,
    pub cover_jpeg: Option<Vec<u8>>,
}

/// Lightweight page node metadata shared between `pdf_kfx` and `pdf_comic` so single-pass
/// inspection only walks the PDF `/Pages` tree once.
#[derive(Clone, Debug)]
pub(crate) struct PdfPageNodeInfo {
    pub obj_num: u32,
    pub page_box: [f64; 4],
    pub rotation: i32,
    pub resources_raw: Option<Arc<str>>,
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn inspect_pdf(path: &Path, fallback_title: &str) -> Result<PdfMetadata> {
    let index = PdfFileIndex::open(path)?;
    if index.is_encrypted() {
        bail!("Encrypted or DRM-protected PDFs are not supported.");
    }
    let mut file_opt = index.open_file_if_seeking()?;
    let mut reader = index.reader(file_opt.as_mut());
    inspect_pdf_from_source(&mut reader, fallback_title)
}

/// Single-pass PDF inspection returning both structural metadata and the optional embedded cover JPEG,
/// backed by the seeking random-access [`PdfFileIndex`].
#[cfg_attr(not(test), allow(dead_code))]
pub fn inspect_pdf_with_cover(
    path: &Path,
    fallback_title: &str,
) -> Result<(PdfMetadata, Option<Vec<u8>>)> {
    let index = PdfFileIndex::open(path)?;
    if index.is_encrypted() {
        bail!("Encrypted or DRM-protected PDFs are not supported.");
    }
    let mut file_opt = index.open_file_if_seeking()?;
    let (meta, page_nodes) = {
        let mut reader = index.reader(file_opt.as_mut());
        inspect_pdf_and_nodes_from_source(&mut reader, fallback_title)?
    };
    let cover = crate::engine::pdf_comic::extract_pdf_cover_jpeg_if_raster_indexed(
        path,
        &index,
        &page_nodes,
        file_opt.as_mut(),
    )
    .or_else(|| extract_first_embedded_jpeg_from_index(path, &index, 32 * 1024 * 1024));
    Ok((meta, cover))
}

/// Single-pass PDF inspection optimized for desktop UI queueing (`books::inspect_source`):
/// returns the raw page-0 [`PdfPageOutput`] rendered at `400 px` max edge (for `280×400` UI
/// thumbnails, avoiding throwaway 960 px rasterization & JPEG encode→decode roundtrips) alongside
/// the reusable [`PdfFileIndex`], `page_nodes`, and lazy `hayro::Pdf`.
pub(crate) struct PdfUiInspection {
    pub info: PdfMetadata,
    pub is_comic: bool,
    pub cover: Option<crate::engine::pdf_comic::PdfPageOutput>,
    pub index: PdfFileIndex,
    pub page_nodes: Vec<PdfPageNodeInfo>,
    pub parsed_hayro: Option<Arc<hayro::hayro_syntax::Pdf>>,
}

pub(crate) fn inspect_pdf_for_ui(path: &Path) -> Result<PdfUiInspection> {
    let fallback_title = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .trim_end_matches(".fb2")
        .to_owned();
    let index = PdfFileIndex::open(path)?;
    if index.is_encrypted() {
        bail!("Encrypted or DRM-protected PDFs are not supported.");
    }
    let mut file_opt = index.open_file_if_seeking()?;
    let (info, page_nodes) = {
        let mut reader = index.reader(file_opt.as_mut());
        inspect_pdf_and_nodes_from_source(&mut reader, &fallback_title)?
    };
    let is_comic = crate::engine::pdf_comic::analyze_pdf_is_comic_indexed(
        &index,
        &page_nodes,
        Some(path),
        file_opt.as_mut(),
    )
    .is_comic;
    let (mut cover, parsed_hayro) =
        crate::engine::pdf_comic::extract_pdf_cover_output_if_raster_indexed_with_hayro(
            path,
            &index,
            &page_nodes,
            file_opt.as_mut(),
            400,
        );
    if cover.is_none()
        && index.file_len() <= 32 * 1024 * 1024
        && let Some(raw_jpg) =
            extract_first_embedded_jpeg_from_index(path, &index, 32 * 1024 * 1024)
    {
        cover = Some(crate::engine::pdf_comic::PdfPageOutput::RawJpeg(raw_jpg));
    }
    Ok(PdfUiInspection {
        info,
        is_comic,
        cover,
        index,
        page_nodes,
        parsed_hayro,
    })
}

pub(crate) type IndexedPdfInspection = (
    PdfFullInspection,
    PdfFileIndex,
    Vec<PdfPageNodeInfo>,
    Option<Arc<hayro::hayro_syntax::Pdf>>,
);

/// Single-pass full PDF inspection returning [`IndexedPdfInspection`].
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn inspect_pdf_full_with_index(path: &Path) -> Result<IndexedPdfInspection> {
    let fallback_title = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .trim_end_matches(".fb2")
        .to_owned();
    let index = PdfFileIndex::open(path)?;
    if index.is_encrypted() {
        bail!("Encrypted or DRM-protected PDFs are not supported.");
    }
    let mut file_opt = index.open_file_if_seeking()?;
    let (info, page_nodes) = {
        let mut reader = index.reader(file_opt.as_mut());
        inspect_pdf_and_nodes_from_source(&mut reader, &fallback_title)?
    };
    let is_comic = crate::engine::pdf_comic::analyze_pdf_is_comic_indexed(
        &index,
        &page_nodes,
        Some(path),
        file_opt.as_mut(),
    )
    .is_comic;
    let (mut cover_jpeg, parsed_hayro) =
        crate::engine::pdf_comic::extract_pdf_cover_jpeg_if_raster_indexed_with_hayro(
            path,
            &index,
            &page_nodes,
            file_opt.as_mut(),
        );
    if cover_jpeg.is_none() && index.file_len() <= 32 * 1024 * 1024 {
        cover_jpeg = extract_first_embedded_jpeg_from_index(path, &index, 32 * 1024 * 1024);
    }
    Ok((
        PdfFullInspection {
            info,
            is_comic,
            cover_jpeg,
        },
        index,
        page_nodes,
        parsed_hayro,
    ))
}

/// Single-pass full PDF inspection (metadata + comic classification + cover JPEG) backed by
/// the seeking [`PdfFileIndex`] so large 500 MB–2 GB PDFs are never read into RAM.
#[cfg_attr(not(test), allow(dead_code))]
pub fn inspect_pdf_full(path: &Path) -> Result<PdfFullInspection> {
    Ok(inspect_pdf_full_with_index(path)?.0)
}

const MAX_OBJSTM_BYTES: usize = 32 * 1024 * 1024;
const MAX_OBJSTM_ENTRIES: usize = 500_000;
const MAX_PDF_PAGES: usize = 20_000;
const MAX_PDF_OUTLINES: usize = 5_000;
const MAX_XREF_BYTES: usize = 64 * 1024 * 1024;
const MAX_XREF_ENTRIES: usize = 4_000_000;
const MAX_XREF_HOPS: usize = 64;
const MAX_SINGLE_OBJ_DICT_BYTES: usize = 4 * 1024 * 1024;
const MAX_STREAM_SCAN_BYTES: usize = 64 * 1024 * 1024;

/// Parsed PDF indirect object dictionary/value paired with its optional raw stream byte range
/// `(offset, len)` inside the source PDF file.
#[derive(Clone, Debug)]
pub(crate) struct PdfParsedObject {
    pub dict: String,
    pub stream_range: Option<(u64, u64)>,
}

#[inline]
pub(crate) fn is_pdf_whitespace(b: u8) -> bool {
    matches!(b, 0x00 | b'\t' | b'\n' | 0x0C | b'\r' | b' ')
}

#[inline]
pub(crate) fn is_pdf_delimiter(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

#[inline]
pub(crate) fn is_pdf_ws_or_delim(b: u8) -> bool {
    is_pdf_whitespace(b) || is_pdf_delimiter(b)
}

#[inline]
pub(crate) fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let (&first, rest) = needle.split_first()?;
    if needle.len() > haystack.len() {
        return None;
    }
    if rest.is_empty() {
        return haystack.iter().position(|&b| b == first);
    }
    let last_start = haystack.len() - needle.len();
    let mut pos = 0usize;
    while pos <= last_start {
        let rel = haystack[pos..=last_start]
            .iter()
            .position(|&b| b == first)?;
        let idx = pos + rel;
        if &haystack[idx + 1..idx + needle.len()] == rest {
            return Some(idx);
        }
        pos = idx + 1;
    }
    None
}

#[inline]
pub(crate) fn rfind_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let (&first, rest) = needle.split_first()?;
    if needle.len() > haystack.len() {
        return None;
    }
    if rest.is_empty() {
        return haystack.iter().rposition(|&b| b == first);
    }
    let mut end = haystack.len() - needle.len() + 1;
    while end > 0 {
        let idx = haystack[..end].iter().rposition(|&b| b == first)?;
        if &haystack[idx + 1..idx + needle.len()] == rest {
            return Some(idx);
        }
        end = idx;
    }
    None
}

fn slice_has_encrypt_marker(slice: &[u8]) -> bool {
    let mut pos = 0usize;
    while let Some(rel) = find_subslice(&slice[pos..], b"/Encrypt") {
        let after = pos + rel + 8;
        if let Some(&next) = slice.get(after)
            && (is_pdf_whitespace(next) || (next == b'<' && slice.get(after + 1) == Some(&b'<')))
        {
            let mut ws = after;
            while ws < slice.len() && is_pdf_whitespace(slice[ws]) {
                ws += 1;
            }
            if !slice[ws..].starts_with(b"null") {
                return true;
            }
        }
        pos = after;
    }
    false
}

pub(crate) fn has_encrypt_marker(data: &[u8]) -> bool {
    // Fast path for small PDFs (<= 256 KiB): scan full buffer with SIMD-accelerated search.
    if data.len() <= 256 * 1024 {
        return slice_has_encrypt_marker(data);
    }
    // On large PDFs (up to multi-GB comics), `/Encrypt` lives in the trailer / XRef stream
    // at the tail or linearized head — never scan gigabytes of compressed JPEG image streams.
    const WINDOW: usize = 64 * 1024;
    if slice_has_encrypt_marker(&data[data.len() - WINDOW..])
        || slice_has_encrypt_marker(&data[..WINDOW])
    {
        return true;
    }
    // Also check the window around `startxref` if it sits outside the head/tail 64 KiB.
    if let Some(off) = find_startxref_in_tail(&data[data.len() - WINDOW..]) {
        let base = find_subslice(&data[..1024], b"%PDF-").unwrap_or(0);
        if let Some(abs) = base.checked_add(off as usize)
            && abs < data.len()
        {
            let win_end = abs.saturating_add(WINDOW).min(data.len());
            if slice_has_encrypt_marker(&data[abs..win_end]) {
                return true;
            }
        }
    }
    false
}

pub(crate) fn find_ref_after_bytes(data: &[u8], key: &[u8]) -> Option<u32> {
    let mut end = data.len();
    while let Some(pos) = rfind_subslice(&data[..end], key) {
        let after_start = pos + key.len();
        if data
            .get(after_start)
            .is_some_and(|&b| is_pdf_ws_or_delim(b))
        {
            let after_end = (after_start + 64).min(data.len());
            let snippet = String::from_utf8_lossy(&data[after_start..after_end]);
            if let Some(obj_num) = parse_first_indirect_ref(snippet.trim_start()) {
                return Some(obj_num);
            }
        }
        if pos == 0 {
            break;
        }
        end = pos;
    }
    None
}

fn skip_pdf_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if is_pdf_whitespace(bytes[i]) {
            i += 1;
        } else if bytes[i] == b'%' {
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
        } else {
            break;
        }
    }
    i
}

fn skip_pdf_literal_string(bytes: &[u8], start: usize) -> usize {
    let mut i = start.saturating_add(1);
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        match bytes[i] {
            b'\\' => {
                i = i.saturating_add(2).min(bytes.len());
                continue;
            }
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    i
}

fn skip_pdf_hex_string(bytes: &[u8], start: usize) -> usize {
    let mut i = start.saturating_add(1);
    while i < bytes.len() && bytes[i] != b'>' {
        i += 1;
    }
    if i < bytes.len() { i + 1 } else { i }
}

pub(crate) fn scan_pdf_dict_end(bytes: &[u8], start: usize) -> Option<usize> {
    if !bytes.get(start..)?.starts_with(b"<<") {
        return None;
    }
    let mut i = start;
    let mut depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
            }
            b'(' => {
                i = skip_pdf_literal_string(bytes, i);
            }
            b'<' => {
                if bytes.get(i + 1) == Some(&b'<') {
                    depth += 1;
                    i += 2;
                } else {
                    i = skip_pdf_hex_string(bytes, i);
                }
            }
            b'>' if bytes.get(i + 1) == Some(&b'>') => {
                i += 2;
                if depth == 0 {
                    return None;
                }
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {
                i += 1;
            }
        }
    }
    None
}

fn scan_pdf_array_end(bytes: &[u8], start: usize) -> usize {
    if bytes.get(start) != Some(&b'[') {
        return start;
    }
    let mut i = start;
    let mut depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
            }
            b'(' => {
                i = skip_pdf_literal_string(bytes, i);
            }
            b'<' => {
                if bytes.get(i + 1) == Some(&b'<') {
                    i = scan_pdf_dict_end(bytes, i).unwrap_or(bytes.len());
                } else {
                    i = skip_pdf_hex_string(bytes, i);
                }
            }
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                i += 1;
                if depth <= 1 {
                    return i;
                }
                depth -= 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    bytes.len()
}

fn scan_pdf_name_end(bytes: &[u8], start: usize) -> usize {
    let mut i = start.saturating_add(1);
    while i < bytes.len() && !is_pdf_ws_or_delim(bytes[i]) {
        i += 1;
    }
    i
}

fn scan_pdf_value_end(bytes: &[u8], start: usize) -> usize {
    let i = skip_pdf_ws_and_comments(bytes, start);
    if i >= bytes.len() {
        return bytes.len();
    }
    match bytes[i] {
        b'<' if bytes.get(i + 1) == Some(&b'<') => {
            scan_pdf_dict_end(bytes, i).unwrap_or(bytes.len())
        }
        b'<' => skip_pdf_hex_string(bytes, i),
        b'(' => skip_pdf_literal_string(bytes, i),
        b'[' => scan_pdf_array_end(bytes, i),
        b'/' => scan_pdf_name_end(bytes, i),
        _ => {
            let mut end1 = i;
            while end1 < bytes.len() && !is_pdf_ws_or_delim(bytes[end1]) {
                end1 += 1;
            }
            if end1 > i && bytes[i..end1].iter().all(|b| b.is_ascii_digit()) {
                let g_start = skip_pdf_ws_and_comments(bytes, end1);
                let mut g_end = g_start;
                while g_end < bytes.len() && bytes[g_end].is_ascii_digit() {
                    g_end += 1;
                }
                if g_end > g_start && bytes.get(g_end).is_some_and(|&b| is_pdf_ws_or_delim(b)) {
                    let r_pos = skip_pdf_ws_and_comments(bytes, g_end);
                    if bytes.get(r_pos) == Some(&b'R')
                        && bytes.get(r_pos + 1).is_none_or(|&b| is_pdf_ws_or_delim(b))
                    {
                        return r_pos + 1;
                    }
                }
            }
            end1.max(i + 1)
        }
    }
}

/// Zero-allocation iterator over top-level `(key, value)` entries in a PDF dictionary string
/// (`<< ... >>` or bare body).
pub(crate) struct PdfDictIter<'a> {
    dict: &'a str,
    bytes: &'a [u8],
    i: usize,
    end: usize,
}

impl<'a> PdfDictIter<'a> {
    pub(crate) fn new(dict: &'a str) -> Self {
        let bytes = dict.as_bytes();
        let mut i = skip_pdf_ws_and_comments(bytes, 0);
        let end = if bytes.get(i..).is_some_and(|s| s.starts_with(b"<<")) {
            let dict_end = scan_pdf_dict_end(bytes, i).unwrap_or(bytes.len());
            i += 2;
            dict_end.saturating_sub(2)
        } else {
            bytes.len()
        };
        Self {
            dict,
            bytes,
            i,
            end,
        }
    }
}

impl<'a> Iterator for PdfDictIter<'a> {
    type Item = (&'a str, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        while self.i < self.end {
            self.i = skip_pdf_ws_and_comments(self.bytes, self.i);
            if self.i >= self.end {
                return None;
            }
            if self.bytes[self.i] == b'>' && self.bytes.get(self.i + 1) == Some(&b'>') {
                self.i = self.end;
                return None;
            }
            if self.bytes[self.i] != b'/' {
                let next = scan_pdf_value_end(self.bytes, self.i).min(self.end);
                self.i = if next > self.i { next } else { self.i + 1 };
                continue;
            }
            let key_start = self.i;
            let key_end = scan_pdf_name_end(self.bytes, key_start).min(self.end);
            let val_start = skip_pdf_ws_and_comments(self.bytes, key_end).min(self.end);
            if val_start >= self.end {
                self.i = self.end;
                return None;
            }
            let val_end = scan_pdf_value_end(self.bytes, val_start).min(self.end);
            self.i = if val_end > key_start {
                val_end
            } else {
                key_start + 1
            };
            if let (Some(k), Some(v)) = (
                self.dict.get(key_start..key_end),
                self.dict.get(val_start..val_end),
            ) {
                return Some((k, v.trim()));
            }
        }
        None
    }
}

/// Iterate top-level `(key, value)` entries in a PDF dictionary string (`<< ... >>` or bare body).
#[allow(dead_code)]
pub(crate) fn iter_pdf_dict_entries(dict: &str) -> Vec<(&str, &str)> {
    PdfDictIter::new(dict).collect()
}

/// Look up a top-level dictionary value by exact PDF key name (e.g., `"/Length"`).
/// Scans once with zero heap allocations, returning the last matching value per PDF override rules.
pub(crate) fn pdf_dict_get<'a>(dict: &'a str, target_key: &str) -> Option<&'a str> {
    let mut found = None;
    for (k, v) in PdfDictIter::new(dict) {
        if k == target_key {
            found = Some(v);
        }
    }
    found
}

pub(crate) fn parse_exact_indirect_ref(s: &str) -> Option<u32> {
    let mut parts = s.split_ascii_whitespace();
    let num = parts.next()?.parse::<u32>().ok()?;
    let _gen_num = parts.next()?.parse::<u32>().ok()?;
    let r = parts.next()?;
    if r == "R" && parts.next().is_none() {
        Some(num)
    } else {
        None
    }
}

#[allow(dead_code)]
pub(crate) fn resolve_pdf_value<'a>(
    val: &'a str,
    objects: &'a HashMap<u32, PdfParsedObject>,
) -> &'a str {
    let mut cur = val.trim();
    for _ in 0..8 {
        if let Some(obj_num) = parse_exact_indirect_ref(cur)
            && let Some(obj) = objects.get(&obj_num)
        {
            cur = obj.dict.trim();
        } else {
            break;
        }
    }
    cur
}

pub(crate) fn has_pdf_name_value(dict: &str, key: &str, expected_value: &str) -> bool {
    if let Some(val) = pdf_dict_get(dict, key) {
        return val == expected_value;
    }
    false
}

fn extract_direct_stream_length(dict: &str) -> Option<usize> {
    let val = pdf_dict_get(dict, "/Length")?.trim();
    if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    val.parse::<usize>().ok()
}

fn parse_stream_keyword_start(bytes: &[u8], pos: usize) -> Option<usize> {
    if !bytes.get(pos..)?.starts_with(b"stream") {
        return None;
    }
    let mut p = pos + 6;
    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    if bytes.get(p..)?.starts_with(b"\r\n") {
        Some(p + 2)
    } else if matches!(bytes.get(p), Some(b'\n' | b'\r')) {
        Some(p + 1)
    } else {
        None
    }
}

pub(crate) fn decode_flate_bytes(raw: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    let limit = max_bytes.saturating_add(1) as u64;
    let mut out = Vec::new();
    let res = ZlibDecoder::new(raw).take(limit).read_to_end(&mut out);
    if out.len() > max_bytes {
        return None;
    }
    if res.is_ok() || !out.is_empty() {
        return Some(out);
    }
    let mut raw_out = Vec::new();
    let raw_res = DeflateDecoder::new(raw)
        .take(limit)
        .read_to_end(&mut raw_out);
    if raw_out.len() > max_bytes {
        return None;
    }
    if raw_res.is_ok() || !raw_out.is_empty() {
        return Some(raw_out);
    }
    None
}

#[inline]
fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let a = a as i32;
    let b = b as i32;
    let c = c as i32;
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

/// Reverse PDF `/DecodeParms` TIFF Predictor 2 or PNG Predictors 10..=15 in-place
/// with filter branches hoisted outside the inner row loop for SIMD auto-vectorization.
pub(crate) fn apply_pdf_predictor_in_place(
    data: &mut Vec<u8>,
    predictor: u32,
    columns: usize,
    colors: usize,
    bpc: usize,
) -> Result<()> {
    if predictor <= 1 {
        return Ok(());
    }
    if !(1..=8).contains(&colors) || !matches!(bpc, 1 | 2 | 4 | 8 | 16) || columns == 0 {
        bail!("Invalid PDF predictor parameters");
    }
    let bits_per_pixel = colors
        .checked_mul(bpc)
        .context("PDF predictor bits_per_pixel overflow")?;
    let row_bits = columns
        .checked_mul(bits_per_pixel)
        .context("PDF predictor row_bits overflow")?;
    let row_bytes = row_bits.div_ceil(8);
    if row_bytes == 0 {
        bail!("PDF predictor row_bytes is zero");
    }

    if (10..=15).contains(&predictor) {
        let bpp = bits_per_pixel.div_ceil(8).max(1);
        let stride = row_bytes
            .checked_add(1)
            .context("PDF PNG predictor stride overflow")?;
        let num_rows = data.len() / stride;
        let total_out = num_rows
            .checked_mul(row_bytes)
            .context("PDF PNG predictor total_out overflow")?;

        for row_idx in 0..num_rows {
            let src_base = row_idx * stride;
            let filter = data[src_base];
            let src_payload = src_base + 1;
            let dst_base = row_idx * row_bytes;
            // `src_payload = dst_base + row_idx + 1 > dst_base` and
            // `dst_base + row_bytes < (row_idx + 1) * stride`, so shifting the row payload
            // down into `dst_base` never overlaps previously decoded rows or unread future rows.
            data.copy_within(src_payload..src_payload + row_bytes, dst_base);

            match filter {
                0 => {
                    // PNG None: already in place.
                }
                1 => {
                    // PNG Sub: cur[x] += cur[x - bpp]
                    let cur = &mut data[dst_base..dst_base + row_bytes];
                    for x in bpp..row_bytes {
                        cur[x] = cur[x].wrapping_add(cur[x - bpp]);
                    }
                }
                2 => {
                    // PNG Up: cur[x] += prev[x] (auto-vectorizes to SIMD byte add)
                    if row_idx > 0 {
                        let (before, after) = data.split_at_mut(dst_base);
                        let prev = &before[dst_base - row_bytes..dst_base];
                        let cur = &mut after[..row_bytes];
                        for (c, &p) in cur.iter_mut().zip(prev.iter()) {
                            *c = c.wrapping_add(p);
                        }
                    }
                }
                3 => {
                    // PNG Average: cur[x] += ((left + up) >> 1)
                    if row_idx == 0 {
                        let cur = &mut data[dst_base..dst_base + row_bytes];
                        for x in bpp..row_bytes {
                            cur[x] = cur[x].wrapping_add(cur[x - bpp] >> 1);
                        }
                    } else {
                        let (before, after) = data.split_at_mut(dst_base);
                        let prev = &before[dst_base - row_bytes..dst_base];
                        let cur = &mut after[..row_bytes];
                        let first_end = bpp.min(row_bytes);
                        for x in 0..first_end {
                            cur[x] = cur[x].wrapping_add(prev[x] >> 1);
                        }
                        for x in first_end..row_bytes {
                            let avg = ((u16::from(cur[x - bpp]) + u16::from(prev[x])) >> 1) as u8;
                            cur[x] = cur[x].wrapping_add(avg);
                        }
                    }
                }
                4 => {
                    // PNG Paeth: cur[x] += paeth(left, up, up_left)
                    if row_idx == 0 {
                        // When up == 0 and up_left == 0, paeth(left, 0, 0) == left.
                        let cur = &mut data[dst_base..dst_base + row_bytes];
                        for x in bpp..row_bytes {
                            cur[x] = cur[x].wrapping_add(cur[x - bpp]);
                        }
                    } else {
                        let (before, after) = data.split_at_mut(dst_base);
                        let prev = &before[dst_base - row_bytes..dst_base];
                        let cur = &mut after[..row_bytes];
                        let first_end = bpp.min(row_bytes);
                        // When left == 0 and up_left == 0, paeth(0, up, 0) == up.
                        for x in 0..first_end {
                            cur[x] = cur[x].wrapping_add(prev[x]);
                        }
                        for x in first_end..row_bytes {
                            let pred = paeth_predictor(cur[x - bpp], prev[x], prev[x - bpp]);
                            cur[x] = cur[x].wrapping_add(pred);
                        }
                    }
                }
                _ => {
                    // Unknown PNG filter byte: preserve copied bytes.
                }
            }
        }
        data.truncate(total_out);
        return Ok(());
    }

    if predictor == 2 {
        let num_rows = data.len() / row_bytes;
        let total_out = num_rows
            .checked_mul(row_bytes)
            .context("PDF TIFF predictor total_out overflow")?;
        data.truncate(total_out);
        match bpc {
            8 => {
                for row in data.chunks_exact_mut(row_bytes) {
                    for x in colors..row_bytes {
                        row[x] = row[x].wrapping_add(row[x - colors]);
                    }
                }
            }
            16 => {
                let step = colors
                    .checked_mul(2)
                    .context("PDF TIFF predictor 16-bpc step overflow")?;
                for row in data.chunks_exact_mut(row_bytes) {
                    let mut x = step;
                    while x + 1 < row_bytes {
                        let prev_val = u16::from_be_bytes([row[x - step], row[x - step + 1]]);
                        let cur_val = u16::from_be_bytes([row[x], row[x + 1]]);
                        let sum = cur_val.wrapping_add(prev_val).to_be_bytes();
                        row[x] = sum[0];
                        row[x + 1] = sum[1];
                        x += 2;
                    }
                }
            }
            1 | 2 | 4 => {
                let samples_per_byte = 8 / bpc;
                let mask = ((1u16 << bpc) - 1) as u8;
                let total_samples = columns
                    .checked_mul(colors)
                    .context("PDF TIFF predictor total_samples overflow")?;
                let mut samples = vec![0u8; total_samples];
                for row in data.chunks_exact_mut(row_bytes) {
                    for (idx, slot) in samples.iter_mut().enumerate() {
                        let byte = row[idx / samples_per_byte];
                        let shift = 8 - bpc - (idx % samples_per_byte) * bpc;
                        *slot = (byte >> shift) & mask;
                    }
                    for idx in colors..total_samples {
                        samples[idx] = samples[idx].wrapping_add(samples[idx - colors]) & mask;
                    }
                    row.fill(0);
                    for (idx, &val) in samples.iter().enumerate() {
                        let shift = 8 - bpc - (idx % samples_per_byte) * bpc;
                        row[idx / samples_per_byte] |= (val & mask) << shift;
                    }
                }
            }
            _ => bail!("Unsupported bpc {bpc} for TIFF predictor 2"),
        }
        return Ok(());
    }

    bail!("Unsupported PDF predictor {predictor}")
}

/// Reverse PDF `/DecodeParms` TIFF Predictor 2 or PNG Predictors 10..=15.
#[allow(dead_code)]
pub(crate) fn apply_pdf_predictor(
    data: &[u8],
    predictor: i64,
    colors: usize,
    bpc: usize,
    columns: usize,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    if predictor <= 1 {
        return (data.len() <= max_bytes).then(|| data.to_vec());
    }
    let pred_u32 = u32::try_from(predictor).ok()?;
    if !(1..=8).contains(&colors) || !matches!(bpc, 1 | 2 | 4 | 8 | 16) || columns == 0 {
        return None;
    }
    let bits_per_pixel = colors.checked_mul(bpc)?;
    let row_bits = columns.checked_mul(bits_per_pixel)?;
    let row_bytes = row_bits.div_ceil(8);
    if row_bytes == 0 || row_bytes > max_bytes {
        return None;
    }
    let total_out = if (10..=15).contains(&pred_u32) {
        let stride = row_bytes.checked_add(1)?;
        (data.len() / stride).checked_mul(row_bytes)?
    } else if pred_u32 == 2 {
        (data.len() / row_bytes).checked_mul(row_bytes)?
    } else {
        return None;
    };
    if total_out > max_bytes {
        return None;
    }
    let mut buf = data.to_vec();
    apply_pdf_predictor_in_place(&mut buf, pred_u32, columns, colors, bpc).ok()?;
    (buf.len() <= max_bytes).then_some(buf)
}

fn decode_flate_or_raw_stream_with_parms(
    raw_stream: &[u8],
    filter_val: Option<&str>,
    decode_parms_val: Option<&str>,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    match filter_val {
        None => (raw_stream.len() <= max_bytes).then(|| raw_stream.to_vec()),
        Some(fv) => {
            let trimmed = fv.trim();
            let is_flate = trimmed == "/FlateDecode"
                || trimmed == "/Fl"
                || (trimmed.starts_with('[')
                    && trimmed.ends_with(']')
                    && matches!(trimmed[1..trimmed.len() - 1].trim(), "/FlateDecode" | "/Fl"));
            if !is_flate {
                return None;
            }
            let mut inflated = decode_flate_bytes(raw_stream, max_bytes)?;
            if let Some(parms) = decode_parms_val {
                let parm_dict = if parms.starts_with('[') && parms.ends_with(']') {
                    parms[1..parms.len() - 1].trim()
                } else {
                    parms.trim()
                };
                if parm_dict.starts_with("<<") {
                    let mut predictor = 1i64;
                    let mut colors = 1usize;
                    let mut bpc = 8usize;
                    let mut columns = 1usize;
                    for (k, v) in PdfDictIter::new(parm_dict) {
                        match k {
                            "/Predictor" => {
                                if let Ok(p) = v.parse::<i64>() {
                                    predictor = p;
                                }
                            }
                            "/Colors" => {
                                if let Ok(c) = v.parse::<usize>() {
                                    colors = c;
                                }
                            }
                            "/BitsPerComponent" => {
                                if let Ok(b) = v.parse::<usize>() {
                                    bpc = b;
                                }
                            }
                            "/Columns" => {
                                if let Ok(c) = v.parse::<usize>() {
                                    columns = c;
                                }
                            }
                            _ => {}
                        }
                    }
                    if predictor > 1 {
                        let pred_u32 = u32::try_from(predictor).ok()?;
                        apply_pdf_predictor_in_place(&mut inflated, pred_u32, columns, colors, bpc)
                            .ok()?;
                    }
                }
            }
            (inflated.len() <= max_bytes).then_some(inflated)
        }
    }
}

fn decode_objstm_entries(dict: &str, raw_stream: &[u8]) -> Vec<(u32, String)> {
    let mut n_raw: Option<i64> = None;
    let mut first_raw: Option<i64> = None;
    let mut filter_val: Option<&str> = None;
    let mut decode_parms: Option<&str> = None;
    for (k, v) in PdfDictIter::new(dict) {
        match k {
            "/N" => n_raw = v.parse::<i64>().ok(),
            "/First" => first_raw = v.parse::<i64>().ok(),
            "/Filter" => filter_val = Some(v),
            "/DecodeParms" => decode_parms = Some(v),
            _ => {}
        }
    }
    let (Some(n_raw), Some(first_raw)) = (n_raw, first_raw) else {
        return Vec::new();
    };
    if n_raw <= 0 || first_raw < 0 {
        return Vec::new();
    }
    let n = (n_raw as usize).min(MAX_OBJSTM_ENTRIES);
    let Ok(first_usize) = usize::try_from(first_raw) else {
        return Vec::new();
    };
    let Some(decoded) = decode_flate_or_raw_stream_with_parms(
        raw_stream,
        filter_val,
        decode_parms,
        MAX_OBJSTM_BYTES,
    ) else {
        return Vec::new();
    };
    if first_usize > decoded.len() {
        return Vec::new();
    }
    let Ok(header_str) = std::str::from_utf8(&decoded[..first_usize]) else {
        return Vec::new();
    };
    let mut toks = header_str.split_ascii_whitespace();
    let mut by_off: Vec<(usize, u32)> = Vec::with_capacity(n.min(4096));
    for _ in 0..n {
        let (Some(num_s), Some(off_s)) = (toks.next(), toks.next()) else {
            break;
        };
        let (Ok(obj_num), Ok(rel_off)) = (num_s.parse::<u32>(), off_s.parse::<usize>()) else {
            break;
        };
        if let Some(abs_off) = first_usize.checked_add(rel_off)
            && abs_off < decoded.len()
        {
            by_off.push((abs_off, obj_num));
        }
    }
    by_off.sort_by_key(|&(off, _)| off);
    let mut out = Vec::with_capacity(by_off.len());
    for (idx, &(obj_start, obj_num)) in by_off.iter().enumerate() {
        let obj_end = by_off
            .get(idx + 1)
            .map(|&(next_off, _)| next_off)
            .unwrap_or(decoded.len())
            .min(decoded.len());
        if obj_end > obj_start
            && let Some(slice) = decoded.get(obj_start..obj_end)
        {
            let body = String::from_utf8_lossy(slice).trim().to_owned();
            if !body.is_empty() {
                out.push((obj_num, body));
            }
        }
    }
    out
}

fn decode_objstm_into_map(
    bytes: &[u8],
    dict: &str,
    range: (u64, u64),
    map: &mut HashMap<u32, PdfParsedObject>,
) {
    let Ok(start) = usize::try_from(range.0) else {
        return;
    };
    let Ok(len) = usize::try_from(range.1) else {
        return;
    };
    let Some(end) = start.checked_add(len) else {
        return;
    };
    let Some(raw_stream) = bytes.get(start..end) else {
        return;
    };
    for (obj_num, body) in decode_objstm_entries(dict, raw_stream) {
        map.insert(
            obj_num,
            PdfParsedObject {
                dict: body,
                stream_range: None,
            },
        );
    }
}

// ============================================================================
// Seeking Random-Access PDF XRef & On-Demand `/ObjStm` Engine
// ============================================================================

#[derive(Clone, Copy, Debug)]
enum XRefEntry {
    Uncompressed { offset: u64 },
    Compressed { objstm_num: u32 },
}

trait RandomAccessBytes {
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

fn find_startxref_in_tail(tail: &[u8]) -> Option<u64> {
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

struct XRefCursor<'a, S: RandomAccessBytes> {
    src: &'a mut S,
    next_off: u64,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
    total_read: usize,
}

impl<'a, S: RandomAccessBytes> XRefCursor<'a, S> {
    fn new(src: &'a mut S, start_off: u64) -> Self {
        Self {
            src,
            next_off: start_off,
            buf: Vec::with_capacity(64 * 1024),
            pos: 0,
            eof: false,
            total_read: 0,
        }
    }

    fn ensure(&mut self, min_bytes: usize) -> bool {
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

    fn rem(&self) -> &[u8] {
        &self.buf[self.pos..]
    }

    fn skip_ws_and_comments(&mut self) {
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

    fn read_u64_token(&mut self) -> Option<u64> {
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

struct ParsedXRefTable {
    xref: FxHashMap<u32, XRefEntry>,
    root_obj: Option<u32>,
    info_obj: Option<u32>,
    is_encrypted: bool,
}

#[derive(Default)]
struct XRefTrailerInfo {
    root: Option<u32>,
    info: Option<u32>,
    is_encrypted: bool,
    prev: Option<u64>,
    xref_stm: Option<u64>,
}

fn parse_trailer_dict_fields(dict: &str) -> XRefTrailerInfo {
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
fn read_be_uint(bytes: &[u8]) -> u64 {
    let mut v = 0u64;
    for &b in bytes {
        v = (v << 8) | u64::from(b);
    }
    v
}

fn parse_uint_array(val: &str) -> Option<Vec<u64>> {
    let inner = val.trim().strip_prefix('[')?.strip_suffix(']')?;
    let mut out = Vec::new();
    for tok in inner.split_ascii_whitespace() {
        out.push(tok.parse::<u64>().ok()?);
    }
    Some(out)
}

fn parse_xref_stream_section<S: RandomAccessBytes>(
    src: &mut S,
    offset: u64,
    pdf_base_offset: u64,
    rev_entries: &mut FxHashMap<u32, Option<XRefEntry>>,
    allow_overwrite_free: bool,
) -> Option<XRefTrailerInfo> {
    let total_len = src.total_len();
    if offset >= total_len {
        return None;
    }
    let mut buf = src.read_vec(offset, 8192).ok()?;
    let p = skip_pdf_ws_and_comments(&buf, 0);
    // Expect `N G obj`
    let after_obj = parse_obj_header_at(&buf, p)?.1;
    let body_start = skip_pdf_ws_and_comments(&buf, after_obj);
    if !buf.get(body_start..)?.starts_with(b"<<") {
        return None;
    }
    let dict_end = loop {
        if let Some(end) = scan_pdf_dict_end(&buf, body_start) {
            break end;
        }
        if buf.len() >= MAX_SINGLE_OBJ_DICT_BYTES
            || offset.saturating_add(buf.len() as u64) >= total_len
        {
            return None;
        }
        let extra_len = buf.len().min(MAX_SINGLE_OBJ_DICT_BYTES - buf.len());
        let extra = src
            .read_vec(offset.saturating_add(buf.len() as u64), extra_len)
            .ok()?;
        if extra.is_empty() {
            return None;
        }
        buf.extend_from_slice(&extra);
    };
    let dict_str = String::from_utf8_lossy(&buf[body_start..dict_end]).into_owned();
    let mut is_xref = false;
    let mut size_val: Option<u64> = None;
    let mut w_raw: Option<&str> = None;
    let mut index_raw: Option<&str> = None;
    let mut len_raw: Option<u64> = None;
    let mut filter_raw: Option<&str> = None;
    let mut parms_raw: Option<&str> = None;
    let mut trailer = XRefTrailerInfo::default();
    for (k, v) in PdfDictIter::new(&dict_str) {
        match k {
            "/Type" => is_xref = v == "/XRef",
            "/Size" => size_val = v.parse::<u64>().ok(),
            "/W" => w_raw = Some(v),
            "/Index" => index_raw = Some(v),
            "/Length" => len_raw = v.parse::<u64>().ok(),
            "/Filter" => filter_raw = Some(v),
            "/DecodeParms" => parms_raw = Some(v),
            "/Root" => trailer.root = parse_first_indirect_ref(v),
            "/Info" => trailer.info = parse_first_indirect_ref(v),
            "/Encrypt" => {
                if v != "null" {
                    trailer.is_encrypted = true;
                }
            }
            "/Prev" => trailer.prev = v.parse::<u64>().ok(),
            _ => {}
        }
    }
    if !is_xref {
        return None;
    }
    if trailer.is_encrypted {
        return Some(trailer);
    }

    let w_arr = parse_uint_array(w_raw?)?;
    if w_arr.len() != 3 {
        return None;
    }
    let w0 = usize::try_from(w_arr[0]).ok()?;
    let w1 = usize::try_from(w_arr[1]).ok()?;
    let w2 = usize::try_from(w_arr[2]).ok()?;
    if w0 > 8 || w1 > 8 || w2 > 8 {
        return None;
    }
    let entry_w = w0.checked_add(w1)?.checked_add(w2)?;
    if entry_w == 0 {
        return None;
    }

    let ranges: Vec<(u32, u32)> = if let Some(idx_str) = index_raw {
        let nums = parse_uint_array(idx_str)?;
        if nums.len() < 2 || !nums.len().is_multiple_of(2) {
            return None;
        }
        let mut out = Vec::with_capacity(nums.len() / 2);
        for pair in nums.as_chunks::<2>().0 {
            out.push((u32::try_from(pair[0]).ok()?, u32::try_from(pair[1]).ok()?));
        }
        out
    } else {
        let size = u32::try_from(size_val?).ok()?;
        vec![(0, size)]
    };

    // Ensure `stream\r\n` keyword is buffered right after `dict_end`
    if dict_end + 32 > buf.len()
        && offset.saturating_add(buf.len() as u64) < total_len
        && let Ok(extra) = src.read_vec(offset.saturating_add(buf.len() as u64), 256)
    {
        buf.extend_from_slice(&extra);
    }
    let after_dict = skip_pdf_ws_and_comments(&buf, dict_end);
    let s_start_rel = parse_stream_keyword_start(&buf, after_dict)?;
    let s_start_abs = offset.checked_add(s_start_rel as u64)?;

    let stream_len = match len_raw {
        Some(l) if l as usize <= MAX_XREF_BYTES && s_start_abs.checked_add(l)? <= total_len => {
            l as usize
        }
        _ => scan_stream_len_for_endstream(src, s_start_abs, MAX_XREF_BYTES)? as usize,
    };
    let raw_stream = src.read_vec(s_start_abs, stream_len).ok()?;
    if raw_stream.len() < stream_len {
        return None;
    }

    let decoded =
        decode_flate_or_raw_stream_with_parms(&raw_stream, filter_raw, parms_raw, MAX_XREF_BYTES)?;

    let mut cursor = 0usize;
    let mut total_parsed = 0usize;
    for (first_obj, count) in ranges {
        for k in 0..count {
            if total_parsed >= MAX_XREF_ENTRIES || cursor + entry_w > decoded.len() {
                break;
            }
            let obj_num = first_obj.saturating_add(k);
            let entry_bytes = &decoded[cursor..cursor + entry_w];
            cursor += entry_w;
            total_parsed += 1;

            let f0 = if w0 == 0 {
                1
            } else {
                read_be_uint(&entry_bytes[..w0])
            };
            let f1 = read_be_uint(&entry_bytes[w0..w0 + w1]);
            let f2 = read_be_uint(&entry_bytes[w0 + w1..entry_w]);

            let parsed_entry = match f0 {
                0 => None,
                1 => {
                    let abs_off = f1.checked_add(pdf_base_offset)?;
                    (f1 > 0 && abs_off < total_len)
                        .then_some(XRefEntry::Uncompressed { offset: abs_off })
                }
                2 => {
                    let objstm_num = u32::try_from(f1).ok()?;
                    let _index = u32::try_from(f2).ok()?;
                    Some(XRefEntry::Compressed { objstm_num })
                }
                _ => continue,
            };

            if allow_overwrite_free {
                match rev_entries.get(&obj_num) {
                    Some(Some(_)) => {}
                    _ => {
                        if parsed_entry.is_some() || !rev_entries.contains_key(&obj_num) {
                            rev_entries.insert(obj_num, parsed_entry);
                        }
                    }
                }
            } else {
                rev_entries.entry(obj_num).or_insert(parsed_entry);
            }
        }
    }

    Some(trailer)
}

fn parse_classic_xref_section<S: RandomAccessBytes>(
    src: &mut S,
    offset: u64,
    pdf_base_offset: u64,
    rev_entries: &mut FxHashMap<u32, Option<XRefEntry>>,
) -> Option<XRefTrailerInfo> {
    let total_len = src.total_len();
    let mut cur = XRefCursor::new(src, offset);
    cur.skip_ws_and_comments();
    cur.ensure(16);
    if !cur.rem().starts_with(b"xref") || !cur.rem().get(4).is_some_and(|&b| is_pdf_whitespace(b)) {
        return None;
    }
    cur.pos += 4;

    let mut total_entries = 0usize;
    loop {
        cur.skip_ws_and_comments();
        cur.ensure(16);
        let rem = cur.rem();
        if rem.is_empty() {
            return None;
        }
        if rem.starts_with(b"trailer") && rem.get(7).is_none_or(|&b| is_pdf_ws_or_delim(b)) {
            cur.pos += 7;
            break;
        }
        let first_obj = u32::try_from(cur.read_u64_token()?).ok()?;
        let count = u32::try_from(cur.read_u64_token()?).ok()?;
        if total_entries.saturating_add(count as usize) > MAX_XREF_ENTRIES {
            return None;
        }
        for k in 0..count {
            cur.skip_ws_and_comments();
            cur.ensure(32);
            let rem = cur.rem();
            let (entry_off, flag) = if rem.len() >= 18
                && rem[..10].iter().all(|b| b.is_ascii_digit())
                && rem[10] == b' '
                && rem[11..16].iter().all(|b| b.is_ascii_digit())
                && rem[16] == b' '
                && matches!(rem[17], b'n' | b'f')
            {
                let mut off = 0u64;
                for &d in &rem[..10] {
                    off = off * 10 + u64::from(d - b'0');
                }
                let fl = rem[17];
                cur.pos += 18;
                (off, fl)
            } else {
                let off = cur.read_u64_token()?;
                let _gen = cur.read_u64_token()?;
                cur.skip_ws_and_comments();
                cur.ensure(4);
                let fl = *cur.rem().first()?;
                if !matches!(fl, b'n' | b'f') {
                    return None;
                }
                cur.pos += 1;
                (off, fl)
            };
            let obj_num = first_obj.saturating_add(k);
            total_entries += 1;
            if flag == b'n' {
                if let Some(abs_off) = entry_off.checked_add(pdf_base_offset)
                    && entry_off > 0
                    && abs_off < total_len
                {
                    rev_entries
                        .entry(obj_num)
                        .or_insert(Some(XRefEntry::Uncompressed { offset: abs_off }));
                }
            } else {
                rev_entries.entry(obj_num).or_insert(None);
            }
        }
    }

    // Parse trailer dictionary `<< ... >>`
    cur.skip_ws_and_comments();
    cur.ensure(16);
    if !cur.rem().starts_with(b"<<") {
        return None;
    }
    let mut target_ensure = 8192usize;
    let dict_end = loop {
        cur.ensure(target_ensure);
        if let Some(end) = scan_pdf_dict_end(cur.rem(), 0) {
            break end;
        }
        if cur.eof || target_ensure >= MAX_SINGLE_OBJ_DICT_BYTES {
            return None;
        }
        target_ensure = (target_ensure * 2).min(MAX_SINGLE_OBJ_DICT_BYTES);
    };
    let trailer_str = String::from_utf8_lossy(&cur.rem()[..dict_end]).into_owned();
    Some(parse_trailer_dict_fields(&trailer_str))
}

fn try_parse_xref_from_source<S: RandomAccessBytes>(
    src: &mut S,
    pdf_base_offset: u64,
) -> Option<ParsedXRefTable> {
    let total_len = src.total_len();
    let tail_len = total_len.min(65_536) as usize;
    let tail_off = total_len.saturating_sub(tail_len as u64);
    let tail = src.read_vec(tail_off, tail_len).ok()?;
    let first_xref_rel = find_startxref_in_tail(&tail)?;
    let mut next_offset = first_xref_rel.checked_add(pdf_base_offset)?;
    if next_offset >= total_len {
        return None;
    }

    let mut xref: FxHashMap<u32, XRefEntry> = FxHashMap::default();
    let mut seen_objs: FxHashSet<u32> = FxHashSet::default();
    let mut visited_offsets: FxHashSet<u64> = FxHashSet::default();
    let mut root_obj: Option<u32> = None;
    let mut info_obj: Option<u32> = None;
    let mut is_encrypted = false;

    for _ in 0..MAX_XREF_HOPS {
        if !visited_offsets.insert(next_offset) || next_offset >= total_len {
            break;
        }
        let probe = src.read_vec(next_offset, 64).ok()?;
        let p = skip_pdf_ws_and_comments(&probe, 0);
        let mut rev_entries: FxHashMap<u32, Option<XRefEntry>> = FxHashMap::default();

        let trailer = if probe.get(p..).is_some_and(|s| {
            s.starts_with(b"xref") && s.get(4).is_some_and(|&b| is_pdf_whitespace(b))
        }) {
            let mut tr =
                parse_classic_xref_section(src, next_offset, pdf_base_offset, &mut rev_entries)?;
            // Hybrid-reference PDF (ISO 32000-1 §7.5.8.4): supplement classic xref with `/XRefStm`
            if let Some(stm_rel) = tr.xref_stm
                && let Some(stm_abs) = stm_rel.checked_add(pdf_base_offset)
                && stm_abs < total_len
                && visited_offsets.insert(stm_abs)
                && let Some(stm_tr) =
                    parse_xref_stream_section(src, stm_abs, pdf_base_offset, &mut rev_entries, true)
            {
                if tr.root.is_none() {
                    tr.root = stm_tr.root;
                }
                if tr.info.is_none() {
                    tr.info = stm_tr.info;
                }
                tr.is_encrypted |= stm_tr.is_encrypted;
            }
            tr
        } else {
            parse_xref_stream_section(src, next_offset, pdf_base_offset, &mut rev_entries, false)?
        };

        if trailer.is_encrypted {
            is_encrypted = true;
            break;
        }
        if root_obj.is_none() {
            root_obj = trailer.root;
        }
        if info_obj.is_none() {
            info_obj = trailer.info;
        }

        // Newer revisions win over older `/Prev` revisions (including freed entries).
        for (obj_num, entry_opt) in rev_entries {
            if seen_objs.insert(obj_num)
                && let Some(entry) = entry_opt
            {
                xref.insert(obj_num, entry);
            }
        }

        let Some(prev_rel) = trailer.prev else {
            break;
        };
        let Some(prev_abs) = prev_rel.checked_add(pdf_base_offset) else {
            break;
        };
        next_offset = prev_abs;
    }

    if is_encrypted {
        return Some(ParsedXRefTable {
            xref,
            root_obj,
            info_obj,
            is_encrypted: true,
        });
    }

    if xref.is_empty() || root_obj.is_none() {
        return None;
    }

    Some(ParsedXRefTable {
        xref,
        root_obj,
        info_obj,
        is_encrypted: false,
    })
}

/// Parse `<obj_num> <gen_num> obj` starting at `buf[p..]`, returning `(obj_num, end_index_after_obj)`.
fn parse_obj_header_at(buf: &[u8], p: usize) -> Option<(u32, usize)> {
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

fn scan_stream_len_for_endstream<S: RandomAccessBytes>(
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

#[derive(Default)]
struct SeekingObjCache {
    objects: FxHashMap<u32, Arc<PdfParsedObject>>,
    decoded_objstms: FxHashSet<u32>,
    cached_bytes: usize,
}

impl SeekingObjCache {
    fn insert_object(&mut self, obj_num: u32, obj: Arc<PdfParsedObject>) {
        let cost = obj.dict.len().saturating_add(64);
        if self.cached_bytes.saturating_add(cost) > MAX_OBJSTM_BYTES {
            self.objects.clear();
            self.decoded_objstms.clear();
            self.cached_bytes = 0;
        }
        if let Some(prev) = self.objects.insert(obj_num, obj) {
            self.cached_bytes = self
                .cached_bytes
                .saturating_sub(prev.dict.len().saturating_add(64));
        }
        self.cached_bytes = self.cached_bytes.saturating_add(cost);
    }

    fn insert_objstm_entries(
        &mut self,
        objstm_num: u32,
        entries: Vec<(u32, String)>,
        xref: &FxHashMap<u32, XRefEntry>,
    ) {
        // Only cache objects whose active XRef entry still points to THIS `/ObjStm`,
        // preventing stale objects in older `/ObjStm`s from shadowing incremental updates.
        let filtered: Vec<(u32, String)> = entries
            .into_iter()
            .filter(|(num, _)| {
                matches!(
                    xref.get(num),
                    Some(XRefEntry::Compressed { objstm_num: owner }) if *owner == objstm_num
                )
            })
            .collect();
        let batch_cost: usize = filtered
            .iter()
            .map(|(_, body)| body.len().saturating_add(64))
            .sum();
        if self.cached_bytes.saturating_add(batch_cost) > MAX_OBJSTM_BYTES {
            self.objects.clear();
            self.decoded_objstms.clear();
            self.cached_bytes = 0;
        }
        for (num, body) in filtered {
            let cost = body.len().saturating_add(64);
            let arc = Arc::new(PdfParsedObject {
                dict: body,
                stream_range: None,
            });
            if let Some(prev) = self.objects.insert(num, arc) {
                self.cached_bytes = self
                    .cached_bytes
                    .saturating_sub(prev.dict.len().saturating_add(64));
            }
            self.cached_bytes = self.cached_bytes.saturating_add(cost);
        }
        self.decoded_objstms.insert(objstm_num);
    }
}

fn read_uncompressed_object_from_source<S: RandomAccessBytes>(
    src: &mut S,
    xref: &FxHashMap<u32, XRefEntry>,
    cache: Option<&RwLock<SeekingObjCache>>,
    local_cache: Option<&mut SeekingObjCache>,
    obj_num: u32,
    offset: u64,
    depth: usize,
) -> Option<PdfParsedObject> {
    let total_len = src.total_len();
    if depth > 4 || offset >= total_len {
        return None;
    }
    let mut buf = src.read_vec(offset, 4096).ok()?;
    let p = skip_pdf_ws_and_comments(&buf, 0);
    let (found_num, after_obj) = parse_obj_header_at(&buf, p)?;
    if found_num != obj_num {
        return None;
    }
    let body_start = skip_pdf_ws_and_comments(&buf, after_obj);
    if body_start >= buf.len()
        && offset.saturating_add(buf.len() as u64) < total_len
        && let Ok(extra) = src.read_vec(offset.saturating_add(buf.len() as u64), 4096)
    {
        buf.extend_from_slice(&extra);
    }
    if body_start >= buf.len() {
        return None;
    }

    if buf[body_start..].starts_with(b"<<") {
        let dict_end = loop {
            if let Some(end) = scan_pdf_dict_end(&buf, body_start) {
                break end;
            }
            if buf.len() >= MAX_SINGLE_OBJ_DICT_BYTES
                || offset.saturating_add(buf.len() as u64) >= total_len
            {
                return None;
            }
            let extra_len = buf.len().min(MAX_SINGLE_OBJ_DICT_BYTES - buf.len());
            let extra = src
                .read_vec(offset.saturating_add(buf.len() as u64), extra_len)
                .ok()?;
            if extra.is_empty() {
                return None;
            }
            buf.extend_from_slice(&extra);
        };
        let dict_str = String::from_utf8_lossy(&buf[body_start..dict_end]).into_owned();
        if dict_end + 64 > buf.len()
            && offset.saturating_add(buf.len() as u64) < total_len
            && let Ok(extra) = src.read_vec(offset.saturating_add(buf.len() as u64), 256)
        {
            buf.extend_from_slice(&extra);
        }
        let after_dict = skip_pdf_ws_and_comments(&buf, dict_end);
        let stream_range = if let Some(s_start_rel) = parse_stream_keyword_start(&buf, after_dict) {
            let s_start_abs = offset.checked_add(s_start_rel as u64)?;
            let declared_len: Option<u64> = pdf_dict_get(&dict_str, "/Length").and_then(|raw| {
                let t = raw.trim();
                if let Ok(n) = t.parse::<u64>() {
                    return Some(n);
                }
                if let Some(len_obj_num) = parse_exact_indirect_ref(t)
                    && len_obj_num != obj_num
                {
                    let len_obj = match (cache, local_cache) {
                        (Some(rw), _) => {
                            fetch_seeking_object_rw(src, xref, rw, len_obj_num, depth + 1)
                        }
                        (None, Some(lc)) => {
                            fetch_seeking_object_local(src, xref, lc, len_obj_num, depth + 1)
                        }
                        (None, None) => None,
                    }?;
                    return len_obj.dict.trim().parse::<u64>().ok();
                }
                None
            });
            let resolved_len = declared_len
                .filter(|&len| {
                    let Some(end_abs) = s_start_abs.checked_add(len) else {
                        return false;
                    };
                    if end_abs > total_len {
                        return false;
                    }
                    // If the entire stream + endstream marker already sits inside `buf`, sanity-check it.
                    if let Ok(len_usize) = usize::try_from(len)
                        && let Some(cand_end) = s_start_rel.checked_add(len_usize)
                        && cand_end + 9 <= buf.len()
                    {
                        let mut ws_end = cand_end;
                        let ws_limit = cand_end.saturating_add(64).min(buf.len());
                        while ws_end < ws_limit && is_pdf_whitespace(buf[ws_end]) {
                            ws_end += 1;
                        }
                        if ws_end + 9 <= buf.len() && !buf[ws_end..].starts_with(b"endstream") {
                            return false;
                        }
                    }
                    true
                })
                .or_else(|| scan_stream_len_for_endstream(src, s_start_abs, MAX_STREAM_SCAN_BYTES));
            resolved_len.map(|len| (s_start_abs, len))
        } else {
            None
        };
        return Some(PdfParsedObject {
            dict: dict_str,
            stream_range,
        });
    }

    // Non-dictionary indirect object (integer, array, string, name, bool).
    let end_abs = loop {
        let search_from = match buf[body_start] {
            b'(' => skip_pdf_literal_string(&buf, body_start),
            b'[' => scan_pdf_array_end(&buf, body_start),
            _ => body_start,
        };
        if search_from < buf.len()
            && let Some(rel) = find_subslice(&buf[search_from..], b"endobj")
        {
            break search_from + rel;
        }
        if buf.len() >= MAX_SINGLE_OBJ_DICT_BYTES
            || offset.saturating_add(buf.len() as u64) >= total_len
        {
            return None;
        }
        let extra_len = buf.len().min(MAX_SINGLE_OBJ_DICT_BYTES - buf.len());
        let extra = src
            .read_vec(offset.saturating_add(buf.len() as u64), extra_len)
            .ok()?;
        if extra.is_empty() {
            return None;
        }
        buf.extend_from_slice(&extra);
    };
    let body = String::from_utf8_lossy(&buf[body_start..end_abs])
        .trim()
        .to_owned();
    Some(PdfParsedObject {
        dict: body,
        stream_range: None,
    })
}

fn fetch_seeking_object_rw<S: RandomAccessBytes>(
    src: &mut S,
    xref: &FxHashMap<u32, XRefEntry>,
    cache: &RwLock<SeekingObjCache>,
    obj_num: u32,
    depth: usize,
) -> Option<Arc<PdfParsedObject>> {
    if depth > 4 {
        return None;
    }
    {
        let guard = cache.read().unwrap_or_else(|e| e.into_inner());
        if let Some(obj) = guard.objects.get(&obj_num) {
            return Some(Arc::clone(obj));
        }
    }
    let &entry = xref.get(&obj_num)?;
    match entry {
        XRefEntry::Uncompressed { offset } => {
            let parsed = read_uncompressed_object_from_source(
                src,
                xref,
                Some(cache),
                None,
                obj_num,
                offset,
                depth,
            )?;
            let arc = Arc::new(parsed);
            {
                let mut guard = cache.write().unwrap_or_else(|e| e.into_inner());
                guard.insert_object(obj_num, Arc::clone(&arc));
            }
            Some(arc)
        }
        XRefEntry::Compressed { objstm_num } => {
            if objstm_num == obj_num {
                return None;
            }
            let already_decoded = {
                let guard = cache.read().unwrap_or_else(|e| e.into_inner());
                guard.decoded_objstms.contains(&objstm_num)
            };
            if already_decoded {
                let guard = cache.read().unwrap_or_else(|e| e.into_inner());
                return guard.objects.get(&obj_num).cloned();
            }
            let objstm_obj = fetch_seeking_object_rw(src, xref, cache, objstm_num, depth + 1)?;
            let (s_off, s_len) = objstm_obj.stream_range?;
            if s_len as usize > MAX_OBJSTM_BYTES {
                return None;
            }
            let raw_stream = src.read_vec(s_off, s_len as usize).ok()?;
            let entries = decode_objstm_entries(&objstm_obj.dict, &raw_stream);
            {
                let mut guard = cache.write().unwrap_or_else(|e| e.into_inner());
                guard.insert_objstm_entries(objstm_num, entries, xref);
                guard.objects.get(&obj_num).cloned()
            }
        }
    }
}

fn fetch_seeking_object_local<S: RandomAccessBytes>(
    src: &mut S,
    xref: &FxHashMap<u32, XRefEntry>,
    cache: &mut SeekingObjCache,
    obj_num: u32,
    depth: usize,
) -> Option<Arc<PdfParsedObject>> {
    if depth > 4 {
        return None;
    }
    if let Some(obj) = cache.objects.get(&obj_num) {
        return Some(Arc::clone(obj));
    }
    let &entry = xref.get(&obj_num)?;
    match entry {
        XRefEntry::Uncompressed { offset } => {
            let parsed = read_uncompressed_object_from_source(
                src,
                xref,
                None,
                Some(cache),
                obj_num,
                offset,
                depth,
            )?;
            let arc = Arc::new(parsed);
            cache.insert_object(obj_num, Arc::clone(&arc));
            Some(arc)
        }
        XRefEntry::Compressed { objstm_num } => {
            if objstm_num == obj_num || cache.decoded_objstms.contains(&objstm_num) {
                return cache.objects.get(&obj_num).cloned();
            }
            let objstm_obj = fetch_seeking_object_local(src, xref, cache, objstm_num, depth + 1)?;
            let (s_off, s_len) = objstm_obj.stream_range?;
            if s_len as usize > MAX_OBJSTM_BYTES {
                return None;
            }
            let raw_stream = src.read_vec(s_off, s_len as usize).ok()?;
            let entries = decode_objstm_entries(&objstm_obj.dict, &raw_stream);
            cache.insert_objstm_entries(objstm_num, entries, xref);
            cache.objects.get(&obj_num).cloned()
        }
    }
}

/// Validate that a parsed XRef table resolves `/Root` (and `/Pages` if referenced) cleanly.
fn validate_parsed_xref<S: RandomAccessBytes>(
    src: &mut S,
    parsed: &ParsedXRefTable,
    cache: &mut SeekingObjCache,
) -> bool {
    if parsed.is_encrypted {
        return true;
    }
    let Some(root_num) = parsed.root_obj else {
        return false;
    };
    let Some(root_obj) = fetch_seeking_object_local(src, &parsed.xref, cache, root_num, 0) else {
        return false;
    };
    if !root_obj.dict.trim_start().starts_with("<<") {
        return false;
    }
    if let Some(pages_num) = find_ref_after(&root_obj.dict, "/Pages")
        && fetch_seeking_object_local(src, &parsed.xref, cache, pages_num, 0).is_none()
    {
        return false;
    }
    true
}

/// Trait abstracting object lookup across seeking `PdfFileIndex` and zero-copy `PdfSliceIndex`.
pub(crate) trait PdfObjectSource {
    fn is_encrypted(&self) -> bool;
    fn root_obj(&self) -> Option<u32>;
    fn info_obj(&self) -> Option<u32>;
    fn get_object(&mut self, obj_num: u32) -> Option<Arc<PdfParsedObject>>;
    fn all_object_nums(&self) -> Vec<u32>;
}

struct SeekingPdfIndex {
    path: PathBuf,
    file_len: u64,
    xref: FxHashMap<u32, XRefEntry>,
    root_obj: Option<u32>,
    info_obj: Option<u32>,
    is_encrypted: bool,
    cache: RwLock<SeekingObjCache>,
    shared_file: Mutex<Option<File>>,
}

struct InMemoryPdfIndex {
    file_len: u64,
    objects: FxHashMap<u32, Arc<PdfParsedObject>>,
    root_obj: Option<u32>,
    info_obj: Option<u32>,
    is_encrypted: bool,
    raw_bytes: Arc<Vec<u8>>,
}

enum PdfIndexBackend {
    Seeking(Box<SeekingPdfIndex>),
    InMemory(Box<InMemoryPdfIndex>),
}

/// Pure-Rust, thread-safe (`Send + Sync`), seeking random-access PDF index backed by
/// `startxref` + classic `xref` table (including hybrid `/XRefStm`) + PDF 1.5+ `/Type /XRef`
/// streams + `/Prev` incremental updates + on-demand `/ObjStm` cache (capped at 32 MiB).
/// Automatically falls back to linear scanning only when `xref` is missing or corrupt.
pub(crate) struct PdfFileIndex {
    backend: PdfIndexBackend,
}

impl PdfFileIndex {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let mut file =
            File::open(path).with_context(|| format!("Couldn't read PDF {}", path.display()))?;
        let file_len = file
            .metadata()
            .with_context(|| format!("Couldn't stat PDF {}", path.display()))?
            .len();

        let head = (&mut file, file_len)
            .read_vec(0, 1024)
            .with_context(|| format!("Couldn't read PDF header {}", path.display()))?;
        let Some(pdf_base) = find_subslice(&head, b"%PDF-") else {
            bail!("Not a valid PDF file.");
        };
        let pdf_base_offset = pdf_base as u64;

        // Fast path: seeking XRef parse without reading the full file.
        if let Some(parsed) =
            try_parse_xref_from_source(&mut (&mut file, file_len), pdf_base_offset)
        {
            let mut initial_cache = SeekingObjCache::default();
            if validate_parsed_xref(&mut (&mut file, file_len), &parsed, &mut initial_cache) {
                return Ok(Self {
                    backend: PdfIndexBackend::Seeking(Box::new(SeekingPdfIndex {
                        path: path.to_path_buf(),
                        file_len,
                        xref: parsed.xref,
                        root_obj: parsed.root_obj,
                        info_obj: parsed.info_obj,
                        is_encrypted: parsed.is_encrypted,
                        cache: RwLock::new(initial_cache),
                        shared_file: Mutex::new(Some(file)),
                    })),
                });
            }
        }

        // Fallback: missing/corrupt xref table -> read once into shared `Arc<Vec<u8>>` and scan.
        drop(file);
        let data =
            fs::read(path).with_context(|| format!("Couldn't read PDF {}", path.display()))?;
        let raw_bytes = Arc::new(data);
        if has_encrypt_marker(&raw_bytes) {
            return Ok(Self {
                backend: PdfIndexBackend::InMemory(Box::new(InMemoryPdfIndex {
                    file_len,
                    objects: FxHashMap::default(),
                    root_obj: None,
                    info_obj: None,
                    is_encrypted: true,
                    raw_bytes,
                })),
            });
        }
        let raw_map = parse_pdf_objects_with_streams(&raw_bytes);
        let objects: FxHashMap<u32, Arc<PdfParsedObject>> =
            raw_map.into_iter().map(|(k, v)| (k, Arc::new(v))).collect();
        let root_obj = find_ref_after_bytes(&raw_bytes, b"/Root").or_else(|| {
            objects
                .iter()
                .find(|(_, obj)| has_pdf_name_value(&obj.dict, "/Type", "/Catalog"))
                .map(|(&num, _)| num)
        });
        let info_obj = find_ref_after_bytes(&raw_bytes, b"/Info");
        Ok(Self {
            backend: PdfIndexBackend::InMemory(Box::new(InMemoryPdfIndex {
                file_len,
                objects,
                root_obj,
                info_obj,
                is_encrypted: false,
                raw_bytes,
            })),
        })
    }

    pub(crate) fn is_encrypted(&self) -> bool {
        match &self.backend {
            PdfIndexBackend::Seeking(s) => s.is_encrypted,
            PdfIndexBackend::InMemory(m) => m.is_encrypted,
        }
    }

    pub(crate) fn root_obj(&self) -> Option<u32> {
        match &self.backend {
            PdfIndexBackend::Seeking(s) => s.root_obj,
            PdfIndexBackend::InMemory(m) => m.root_obj,
        }
    }

    pub(crate) fn info_obj(&self) -> Option<u32> {
        match &self.backend {
            PdfIndexBackend::Seeking(s) => s.info_obj,
            PdfIndexBackend::InMemory(m) => m.info_obj,
        }
    }

    pub(crate) fn file_len(&self) -> u64 {
        match &self.backend {
            PdfIndexBackend::Seeking(s) => s.file_len,
            PdfIndexBackend::InMemory(m) => m.file_len,
        }
    }

    pub(crate) fn raw_bytes_arc(&self) -> Option<Arc<Vec<u8>>> {
        match &self.backend {
            PdfIndexBackend::Seeking(_) => None,
            PdfIndexBackend::InMemory(m) => Some(Arc::clone(&m.raw_bytes)),
        }
    }

    pub(crate) fn raw_bytes_slice(&self) -> Option<&[u8]> {
        match &self.backend {
            PdfIndexBackend::Seeking(_) => None,
            PdfIndexBackend::InMemory(m) => Some(m.raw_bytes.as_slice()),
        }
    }

    pub(crate) fn open_file_if_seeking(&self) -> Result<Option<File>> {
        match &self.backend {
            PdfIndexBackend::Seeking(s) => {
                Ok(Some(File::open(&s.path).with_context(|| {
                    format!("Couldn't open PDF {}", s.path.display())
                })?))
            }
            PdfIndexBackend::InMemory(_) => Ok(None),
        }
    }

    pub(crate) fn get_object_with_file(
        &self,
        obj_num: u32,
        file: Option<&mut File>,
    ) -> Option<Arc<PdfParsedObject>> {
        match &self.backend {
            PdfIndexBackend::InMemory(m) => m.objects.get(&obj_num).cloned(),
            PdfIndexBackend::Seeking(s) => {
                // Fast lock-free read cache hit before touching any File handle.
                {
                    let guard = s.cache.read().unwrap_or_else(|e| e.into_inner());
                    if let Some(obj) = guard.objects.get(&obj_num) {
                        return Some(Arc::clone(obj));
                    }
                }
                if let Some(f) = file {
                    fetch_seeking_object_rw(&mut (f, s.file_len), &s.xref, &s.cache, obj_num, 0)
                } else {
                    let mut guard = s.shared_file.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.is_none() {
                        *guard = File::open(&s.path).ok();
                    }
                    let f = guard.as_mut()?;
                    fetch_seeking_object_rw(&mut (f, s.file_len), &s.xref, &s.cache, obj_num, 0)
                }
            }
        }
    }

    pub(crate) fn all_object_nums(&self) -> Vec<u32> {
        match &self.backend {
            PdfIndexBackend::Seeking(s) => s.xref.keys().copied().collect(),
            PdfIndexBackend::InMemory(m) => m.objects.keys().copied().collect(),
        }
    }

    pub(crate) fn reader<'a>(&'a self, file: Option<&'a mut File>) -> PdfFileIndexReader<'a> {
        PdfFileIndexReader { index: self, file }
    }
}

pub(crate) struct PdfFileIndexReader<'a> {
    index: &'a PdfFileIndex,
    file: Option<&'a mut File>,
}

impl PdfObjectSource for PdfFileIndexReader<'_> {
    fn is_encrypted(&self) -> bool {
        self.index.is_encrypted()
    }

    fn root_obj(&self) -> Option<u32> {
        self.index.root_obj()
    }

    fn info_obj(&self) -> Option<u32> {
        self.index.info_obj()
    }

    fn get_object(&mut self, obj_num: u32) -> Option<Arc<PdfParsedObject>> {
        self.index
            .get_object_with_file(obj_num, self.file.as_deref_mut())
    }

    fn all_object_nums(&self) -> Vec<u32> {
        self.index.all_object_nums()
    }
}

enum PdfSliceBackend<'a> {
    Seeking {
        data: &'a [u8],
        xref: FxHashMap<u32, XRefEntry>,
        root_obj: Option<u32>,
        info_obj: Option<u32>,
        is_encrypted: bool,
        cache: SeekingObjCache,
    },
    Linear {
        objects: FxHashMap<u32, Arc<PdfParsedObject>>,
        root_obj: Option<u32>,
        info_obj: Option<u32>,
        is_encrypted: bool,
    },
}

/// Borrowed-slice equivalent of [`PdfFileIndex`] for zero-copy `&[u8]` entry points
/// (`parse_pdf_bytes`, `analyze_pdf_bytes_is_comic`, `extract_pdf_cover_jpeg_if_raster`).
pub(crate) struct PdfSliceIndex<'a> {
    backend: PdfSliceBackend<'a>,
}

impl<'a> PdfSliceIndex<'a> {
    pub(crate) fn from_bytes(data: &'a [u8]) -> Result<Self> {
        let head = &data[..data.len().min(1024)];
        let Some(pdf_base) = find_subslice(head, b"%PDF-") else {
            bail!("Not a valid PDF file.");
        };
        let pdf_base_offset = pdf_base as u64;

        let mut slice_src = data;
        if let Some(parsed) = try_parse_xref_from_source(&mut slice_src, pdf_base_offset) {
            let mut initial_cache = SeekingObjCache::default();
            if validate_parsed_xref(&mut slice_src, &parsed, &mut initial_cache) {
                return Ok(Self {
                    backend: PdfSliceBackend::Seeking {
                        data,
                        xref: parsed.xref,
                        root_obj: parsed.root_obj,
                        info_obj: parsed.info_obj,
                        is_encrypted: parsed.is_encrypted,
                        cache: initial_cache,
                    },
                });
            }
        }

        if has_encrypt_marker(data) {
            return Ok(Self {
                backend: PdfSliceBackend::Linear {
                    objects: FxHashMap::default(),
                    root_obj: None,
                    info_obj: None,
                    is_encrypted: true,
                },
            });
        }
        let objects: FxHashMap<u32, Arc<PdfParsedObject>> = parse_pdf_objects_with_streams(data)
            .into_iter()
            .map(|(k, v)| (k, Arc::new(v)))
            .collect();
        let root_obj = find_ref_after_bytes(data, b"/Root").or_else(|| {
            objects
                .iter()
                .find(|(_, obj)| has_pdf_name_value(&obj.dict, "/Type", "/Catalog"))
                .map(|(&num, _)| num)
        });
        let info_obj = find_ref_after_bytes(data, b"/Info");
        Ok(Self {
            backend: PdfSliceBackend::Linear {
                objects,
                root_obj,
                info_obj,
                is_encrypted: false,
            },
        })
    }
}

impl PdfObjectSource for PdfSliceIndex<'_> {
    fn is_encrypted(&self) -> bool {
        match &self.backend {
            PdfSliceBackend::Seeking { is_encrypted, .. }
            | PdfSliceBackend::Linear { is_encrypted, .. } => *is_encrypted,
        }
    }

    fn root_obj(&self) -> Option<u32> {
        match &self.backend {
            PdfSliceBackend::Seeking { root_obj, .. }
            | PdfSliceBackend::Linear { root_obj, .. } => *root_obj,
        }
    }

    fn info_obj(&self) -> Option<u32> {
        match &self.backend {
            PdfSliceBackend::Seeking { info_obj, .. }
            | PdfSliceBackend::Linear { info_obj, .. } => *info_obj,
        }
    }

    fn get_object(&mut self, obj_num: u32) -> Option<Arc<PdfParsedObject>> {
        match &mut self.backend {
            PdfSliceBackend::Linear { objects, .. } => objects.get(&obj_num).cloned(),
            PdfSliceBackend::Seeking {
                data, xref, cache, ..
            } => {
                let mut slice_src = *data;
                fetch_seeking_object_local(&mut slice_src, xref, cache, obj_num, 0)
            }
        }
    }

    fn all_object_nums(&self) -> Vec<u32> {
        match &self.backend {
            PdfSliceBackend::Seeking { xref, .. } => xref.keys().copied().collect(),
            PdfSliceBackend::Linear { objects, .. } => objects.keys().copied().collect(),
        }
    }
}

pub(crate) fn resolve_pdf_value_cow<'a>(
    val: &'a str,
    src: &mut impl PdfObjectSource,
) -> Cow<'a, str> {
    let trimmed = val.trim();
    let Some(first_ref) = parse_exact_indirect_ref(trimmed) else {
        return Cow::Borrowed(trimmed);
    };
    let Some(mut cur_obj) = src.get_object(first_ref) else {
        return Cow::Borrowed(trimmed);
    };
    for _ in 0..7 {
        let next_trimmed = cur_obj.dict.trim();
        if let Some(next_ref) = parse_exact_indirect_ref(next_trimmed)
            && let Some(next_obj) = src.get_object(next_ref)
        {
            cur_obj = next_obj;
        } else {
            break;
        }
    }
    Cow::Owned(cur_obj.dict.trim().to_owned())
}

pub(crate) fn find_catalog_obj_num_from_source(src: &mut impl PdfObjectSource) -> Option<u32> {
    if let Some(root) = src.root_obj() {
        return Some(root);
    }
    for num in src.all_object_nums() {
        if let Some(obj) = src.get_object(num)
            && has_pdf_name_value(&obj.dict, "/Type", "/Catalog")
        {
            return Some(num);
        }
    }
    None
}

pub(crate) fn parse_pdf_rect_str(resolved: &str) -> Option<[f64; 4]> {
    let inner = resolved.trim().strip_prefix('[')?.strip_suffix(']')?;
    let mut nums = [0.0_f64; 4];
    let mut count = 0usize;
    for tok in inner.split_whitespace() {
        if let Ok(v) = tok.parse::<f64>()
            && v.is_finite()
        {
            nums[count] = v;
            count += 1;
            if count == 4 {
                break;
            }
        }
    }
    if count == 4 {
        let x0 = nums[0].min(nums[2]);
        let y0 = nums[1].min(nums[3]);
        let x1 = nums[0].max(nums[2]);
        let y1 = nums[1].max(nums[3]);
        if (x1 - x0) > 1.0 && (y1 - y0) > 1.0 {
            return Some([x0, y0, x1, y1]);
        }
    }
    None
}

pub(crate) fn extract_pdf_rect_from_raw(
    raw: &str,
    src: &mut impl PdfObjectSource,
) -> Option<[f64; 4]> {
    let resolved = resolve_pdf_value_cow(raw, src);
    parse_pdf_rect_str(&resolved)
}

pub(crate) fn parse_kids_refs_from_raw(raw: &str, src: &mut impl PdfObjectSource) -> Vec<u32> {
    let resolved = resolve_pdf_value_cow(raw, src);
    if !resolved.starts_with('[') {
        return Vec::new();
    }
    parse_indirect_ref_array(&resolved)
}

pub(crate) fn extract_pdf_string_from_raw(
    raw: &str,
    src: &mut impl PdfObjectSource,
) -> Option<String> {
    let resolved = resolve_pdf_value_cow(raw, src);
    parse_pdf_string_value(&resolved)
}

pub(crate) fn extract_pdf_string_field_from_source(
    body: &str,
    key: &str,
    src: &mut impl PdfObjectSource,
) -> Option<String> {
    let raw = pdf_dict_get(body, key)?;
    extract_pdf_string_from_raw(raw, src)
}

pub(crate) fn parse_contents_refs_from_source(
    body: &str,
    src: &mut impl PdfObjectSource,
) -> Vec<u32> {
    let Some(raw) = pdf_dict_get(body, "/Contents") else {
        return Vec::new();
    };
    let trimmed = raw.trim();
    if trimmed.starts_with('[') {
        return parse_indirect_ref_array(trimmed);
    }
    if let Some(obj_num) = parse_exact_indirect_ref(trimmed) {
        if let Some(obj) = src.get_object(obj_num)
            && obj.stream_range.is_none()
            && obj.dict.trim_start().starts_with('[')
        {
            return parse_indirect_ref_array(&obj.dict);
        }
        return vec![obj_num];
    }
    parse_first_indirect_ref(trimmed).into_iter().collect()
}

pub(crate) fn extract_pdf_outlines_from_source(
    src: &mut impl PdfObjectSource,
    catalog_num: Option<u32>,
    page_obj_to_idx: &HashMap<u32, usize>,
) -> Vec<PdfOutlineItem> {
    let mut outlines = Vec::new();
    if let Some(cat_num) = catalog_num
        && let Some(cat_obj) = src.get_object(cat_num)
        && let Some(outlines_raw) = pdf_dict_get(&cat_obj.dict, "/Outlines")
    {
        let root_dict = resolve_pdf_value_cow(outlines_raw, src);
        if let Some(first) = find_ref_after(&root_dict, "/First") {
            let mut seen = HashSet::new();
            walk_pdf_outlines_from_source(first, src, page_obj_to_idx, &mut seen, &mut outlines);
        }
    }
    outlines
}

fn walk_pdf_outlines_from_source(
    start_num: u32,
    src: &mut impl PdfObjectSource,
    page_obj_to_idx: &HashMap<u32, usize>,
    seen: &mut HashSet<u32>,
    out: &mut Vec<PdfOutlineItem>,
) {
    let mut cur = Some(start_num);
    while let Some(num) = cur {
        if out.len() >= MAX_PDF_OUTLINES || !seen.insert(num) {
            break;
        }
        let Some(obj) = src.get_object(num) else {
            break;
        };
        let body = &obj.dict;
        let mut title_raw: Option<&str> = None;
        let mut dest_raw: Option<&str> = None;
        let mut d_raw: Option<&str> = None;
        let mut a_raw: Option<&str> = None;
        let mut first_raw: Option<&str> = None;
        let mut next_raw: Option<&str> = None;
        for (k, v) in PdfDictIter::new(body) {
            match k {
                "/Title" => title_raw = Some(v),
                "/Dest" => dest_raw = Some(v),
                "/D" => d_raw = Some(v),
                "/A" => a_raw = Some(v),
                "/First" => first_raw = Some(v),
                "/Next" => next_raw = Some(v),
                _ => {}
            }
        }
        if let Some(t_raw) = title_raw
            && let Some(title) = extract_pdf_string_from_raw(t_raw, src)
        {
            let dest_page = extract_dest_page_obj_from_parts(dest_raw, d_raw, a_raw, src, 0)
                .and_then(|obj_id| page_obj_to_idx.get(&obj_id).copied());
            if let Some(page_index) = dest_page {
                out.push(PdfOutlineItem { title, page_index });
            }
        }
        if let Some(first_child) = first_raw.and_then(parse_first_indirect_ref) {
            walk_pdf_outlines_from_source(first_child, src, page_obj_to_idx, seen, out);
        }
        cur = next_raw.and_then(parse_first_indirect_ref);
    }
}

fn extract_dest_page_obj_from_parts(
    dest_raw: Option<&str>,
    d_raw: Option<&str>,
    a_raw: Option<&str>,
    src: &mut impl PdfObjectSource,
    depth: usize,
) -> Option<u32> {
    if depth >= 6 {
        return None;
    }
    if let Some(raw) = dest_raw {
        let dest = resolve_pdf_value_cow(raw, src);
        if let Some(inner) = dest.strip_prefix('[')
            && let Some(r) = parse_first_indirect_ref(inner.trim_start())
        {
            return Some(r);
        }
    }
    if let Some(raw) = d_raw {
        let d = resolve_pdf_value_cow(raw, src);
        if let Some(inner) = d.strip_prefix('[')
            && let Some(r) = parse_first_indirect_ref(inner.trim_start())
        {
            return Some(r);
        }
    }
    if let Some(raw) = a_raw {
        let action = resolve_pdf_value_cow(raw, src);
        if action.starts_with("<<") {
            let mut sub_dest = None;
            let mut sub_d = None;
            let mut sub_a = None;
            for (k, v) in PdfDictIter::new(&action) {
                match k {
                    "/Dest" => sub_dest = Some(v),
                    "/D" => sub_d = Some(v),
                    "/A" => sub_a = Some(v),
                    _ => {}
                }
            }
            return extract_dest_page_obj_from_parts(sub_dest, sub_d, sub_a, src, depth + 1);
        }
    }
    None
}

/// Scan indirect objects `N M obj ... endobj` directly from raw PDF bytes, respecting direct
/// `/Length` on binary streams, handling incremental updates in file order, and unpacking
/// PDF 1.5+ compressed Object Streams (`/Type /ObjStm`, safely capped at 32 MiB).
pub(crate) fn parse_pdf_objects_with_streams(bytes: &[u8]) -> HashMap<u32, PdfParsedObject> {
    let mut map: HashMap<u32, PdfParsedObject> = HashMap::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if bytes[i].is_ascii_digit() && (i == 0 || is_pdf_ws_or_delim(bytes[i - 1])) {
            let num_start = i;
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            let num_end = j;
            if j < bytes.len() && is_pdf_whitespace(bytes[j]) {
                while j < bytes.len() && is_pdf_whitespace(bytes[j]) {
                    j += 1;
                }
                let gen_start = j;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                let gen_end = j;
                if gen_end > gen_start && j < bytes.len() && is_pdf_whitespace(bytes[j]) {
                    while j < bytes.len() && is_pdf_whitespace(bytes[j]) {
                        j += 1;
                    }
                    if bytes[j..].starts_with(b"obj")
                        && bytes.get(j + 3).is_none_or(|&b| is_pdf_ws_or_delim(b))
                    {
                        let obj_num = std::str::from_utf8(&bytes[num_start..num_end])
                            .ok()
                            .and_then(|s| s.parse::<u32>().ok());
                        let Some(obj_num) = obj_num else {
                            i = j + 3;
                            continue;
                        };
                        let body_start = skip_pdf_ws_and_comments(bytes, j + 3);
                        if bytes
                            .get(body_start..)
                            .is_some_and(|s| s.starts_with(b"<<"))
                            && let Some(dict_end) = scan_pdf_dict_end(bytes, body_start)
                        {
                            let dict_str =
                                String::from_utf8_lossy(&bytes[body_start..dict_end]).into_owned();
                            let after_dict = skip_pdf_ws_and_comments(bytes, dict_end);
                            if let Some(s_start) = parse_stream_keyword_start(bytes, after_dict) {
                                let located = extract_direct_stream_length(&dict_str)
                                    .and_then(|len| {
                                        let cand_end = s_start.checked_add(len)?;
                                        if cand_end > bytes.len() {
                                            return None;
                                        }
                                        let mut ws_end = cand_end;
                                        let ws_limit = cand_end.saturating_add(64).min(bytes.len());
                                        while ws_end < ws_limit && is_pdf_whitespace(bytes[ws_end])
                                        {
                                            ws_end += 1;
                                        }
                                        bytes[ws_end..]
                                            .starts_with(b"endstream")
                                            .then_some((len, ws_end + 9))
                                    })
                                    .or_else(|| {
                                        let rel = find_subslice(&bytes[s_start..], b"endstream")?;
                                        let es_abs = s_start + rel;
                                        let mut d_end = es_abs;
                                        if d_end >= s_start + 2
                                            && &bytes[d_end - 2..d_end] == b"\r\n"
                                        {
                                            d_end -= 2;
                                        } else if d_end > s_start
                                            && matches!(bytes[d_end - 1], b'\n' | b'\r')
                                        {
                                            d_end -= 1;
                                        }
                                        Some((d_end - s_start, es_abs + 9))
                                    });
                                if let Some((stream_len, after_endstream)) = located {
                                    let after_es = skip_pdf_ws_and_comments(bytes, after_endstream);
                                    let next_i = if bytes[after_es..].starts_with(b"endobj") {
                                        after_es + 6
                                    } else if let Some(rel) =
                                        find_subslice(&bytes[after_es..], b"endobj")
                                    {
                                        after_es + rel + 6
                                    } else {
                                        after_es
                                    };
                                    let range = (s_start as u64, stream_len as u64);
                                    let is_objstm =
                                        has_pdf_name_value(&dict_str, "/Type", "/ObjStm");
                                    if is_objstm {
                                        decode_objstm_into_map(bytes, &dict_str, range, &mut map);
                                    }
                                    map.insert(
                                        obj_num,
                                        PdfParsedObject {
                                            dict: dict_str,
                                            stream_range: Some(range),
                                        },
                                    );
                                    i = next_i;
                                    continue;
                                }
                                i = s_start;
                                continue;
                            }
                            let next_i = if bytes[after_dict..].starts_with(b"endobj") {
                                after_dict + 6
                            } else if let Some(rel) = find_subslice(&bytes[after_dict..], b"endobj")
                            {
                                after_dict + rel + 6
                            } else {
                                after_dict
                            };
                            map.insert(
                                obj_num,
                                PdfParsedObject {
                                    dict: dict_str,
                                    stream_range: None,
                                },
                            );
                            i = next_i;
                            continue;
                        }

                        // Non-dictionary indirect object (array, integer, literal/hex string, name).
                        let search_from = if bytes.get(body_start) == Some(&b'(') {
                            skip_pdf_literal_string(bytes, body_start)
                        } else {
                            body_start
                        };
                        if let Some(end_rel) = find_subslice(&bytes[search_from..], b"endobj") {
                            let end_abs = search_from + end_rel;
                            let raw_body = &bytes[body_start..end_abs];
                            map.insert(
                                obj_num,
                                PdfParsedObject {
                                    dict: String::from_utf8_lossy(raw_body).trim().to_owned(),
                                    stream_range: None,
                                },
                            );
                            i = end_abs + 6;
                            continue;
                        }
                        i = j + 3;
                        continue;
                    }
                }
            }
            i = num_end;
            continue;
        }
        i += 1;
    }
    map
}

#[allow(dead_code)]
pub(crate) fn parse_indirect_objects_bytes(bytes: &[u8]) -> HashMap<u32, String> {
    parse_pdf_objects_with_streams(bytes)
        .into_iter()
        .map(|(k, v)| (k, v.dict))
        .collect()
}

/// Pure-Rust PDF structural parser extracting `/Info` metadata, exact page tree `/MediaBox` +
/// `/CropBox` + `/Rotate` boxes, and `/Outlines` bookmarks while rejecting encrypted PDFs.
/// Uses random-access `startxref`/`xref`/XRef-stream parsing directly on `data` with automatic
/// fallback to linear scanning when `xref` is missing or corrupt.
#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_pdf_bytes(data: &[u8], fallback_title: &str) -> Result<PdfMetadata> {
    let mut index = PdfSliceIndex::from_bytes(data)?;
    if index.is_encrypted() {
        bail!("Encrypted or DRM-protected PDFs are not supported.");
    }
    inspect_pdf_from_source(&mut index, fallback_title)
}

fn inspect_pdf_from_source(
    src: &mut impl PdfObjectSource,
    fallback_title: &str,
) -> Result<PdfMetadata> {
    let (meta, _nodes) = inspect_pdf_and_nodes_from_source(src, fallback_title)?;
    Ok(meta)
}

pub(crate) fn inspect_pdf_and_nodes_from_source(
    src: &mut impl PdfObjectSource,
    fallback_title: &str,
) -> Result<(PdfMetadata, Vec<PdfPageNodeInfo>)> {
    if src.is_encrypted() {
        bail!("Encrypted or DRM-protected PDFs are not supported.");
    }

    // Extract /Info metadata in a single dictionary pass.
    let mut title = String::new();
    let mut author = String::new();
    let mut subject = String::new();
    if let Some(info_num) = src.info_obj()
        && let Some(info_obj) = src.get_object(info_num)
    {
        let mut title_raw: Option<&str> = None;
        let mut author_raw: Option<&str> = None;
        let mut subject_raw: Option<&str> = None;
        for (k, v) in PdfDictIter::new(&info_obj.dict) {
            match k {
                "/Title" => title_raw = Some(v),
                "/Author" => author_raw = Some(v),
                "/Subject" => subject_raw = Some(v),
                _ => {}
            }
        }
        if let Some(raw) = title_raw
            && let Some(t) = extract_pdf_string_from_raw(raw, src)
        {
            title = t;
        }
        if let Some(raw) = author_raw
            && let Some(a) = extract_pdf_string_from_raw(raw, src)
        {
            author = a;
        }
        if let Some(raw) = subject_raw
            && let Some(s) = extract_pdf_string_from_raw(raw, src)
        {
            subject = s;
        }
    }
    if title.is_empty() {
        title = fallback_title.to_owned();
    }

    // Walk /Catalog -> /Pages -> /Kids preserving inherited /MediaBox, /CropBox, /Rotate, /Resources.
    let mut pages: Vec<PdfPageBox> = Vec::new();
    let mut page_nodes: Vec<PdfPageNodeInfo> = Vec::new();
    let mut page_obj_to_idx: HashMap<u32, usize> = HashMap::new();

    let catalog_num = find_catalog_obj_num_from_source(src);

    if let Some(cat_num) = catalog_num
        && let Some(cat_obj) = src.get_object(cat_num)
        && let Some(pages_root) = find_ref_after(&cat_obj.dict, "/Pages")
    {
        let mut visited = HashSet::new();
        walk_pdf_pages_tree_from_source(
            pages_root,
            src,
            [0.0, 0.0, DEFAULT_PAGE_W_PT, DEFAULT_PAGE_H_PT],
            None,
            0,
            None,
            &mut visited,
            &mut pages,
            &mut page_nodes,
            &mut page_obj_to_idx,
        );
    }

    // Fallback: scan /Type /Page objects in object-number order if tree walk found 0 pages.
    if pages.is_empty() {
        let mut obj_nums = src.all_object_nums();
        obj_nums.sort_unstable();
        for num in obj_nums {
            if pages.len() >= MAX_PDF_PAGES {
                break;
            }
            let Some(obj) = src.get_object(num) else {
                continue;
            };
            let body = &obj.dict;
            let mut node_type: Option<&str> = None;
            let mut media_raw: Option<&str> = None;
            let mut crop_raw: Option<&str> = None;
            let mut rot_raw: Option<&str> = None;
            let mut res_raw: Option<&str> = None;
            for (k, v) in PdfDictIter::new(body) {
                match k {
                    "/Type" => node_type = Some(v),
                    "/MediaBox" => media_raw = Some(v),
                    "/CropBox" => crop_raw = Some(v),
                    "/Rotate" => rot_raw = Some(v),
                    "/Resources" => res_raw = Some(v),
                    _ => {}
                }
            }
            if node_type != Some("/Page") {
                continue;
            }
            let media = media_raw
                .and_then(|r| extract_pdf_rect_from_raw(r, src))
                .unwrap_or([0.0, 0.0, DEFAULT_PAGE_W_PT, DEFAULT_PAGE_H_PT]);
            let crop = crop_raw.and_then(|r| extract_pdf_rect_from_raw(r, src));
            let rect = effective_page_rect(media, crop);
            let (w, h) = ((rect[2] - rect[0]).abs(), (rect[3] - rect[1]).abs());
            let rot = rot_raw
                .and_then(|r| r.trim().parse::<i64>().ok())
                .unwrap_or(0) as i32;
            let (ew, eh) = apply_rotation_dims(w, h, rot);
            page_obj_to_idx.insert(num, pages.len());
            pages.push(PdfPageBox {
                width_pt: ew,
                height_pt: eh,
                rotation: rot,
            });
            page_nodes.push(PdfPageNodeInfo {
                obj_num: num,
                page_box: rect,
                rotation: rot,
                resources_raw: res_raw.map(Arc::<str>::from),
            });
        }
    }

    if pages.is_empty() {
        bail!("This PDF contains no readable pages.");
    }

    let outlines = extract_pdf_outlines_from_source(src, catalog_num, &page_obj_to_idx);
    let page_count = pages.len();
    Ok((
        PdfMetadata {
            title,
            author,
            subject,
            page_count,
            pages,
            outlines,
        },
        page_nodes,
    ))
}

#[allow(clippy::too_many_arguments)]
fn walk_pdf_pages_tree_from_source(
    node_num: u32,
    src: &mut impl PdfObjectSource,
    inherited_media: [f64; 4],
    inherited_crop: Option<[f64; 4]>,
    inherited_rot: i32,
    inherited_res: Option<&Arc<str>>,
    visited: &mut HashSet<u32>,
    pages: &mut Vec<PdfPageBox>,
    page_nodes: &mut Vec<PdfPageNodeInfo>,
    page_obj_to_idx: &mut HashMap<u32, usize>,
) {
    if pages.len() >= MAX_PDF_PAGES || !visited.insert(node_num) {
        return;
    }
    let Some(obj) = src.get_object(node_num) else {
        return;
    };
    let body = &obj.dict;
    let mut node_type: Option<&str> = None;
    let mut media_raw: Option<&str> = None;
    let mut crop_raw: Option<&str> = None;
    let mut rot_raw: Option<&str> = None;
    let mut res_raw: Option<&str> = None;
    let mut kids_raw: Option<&str> = None;
    for (k, v) in PdfDictIter::new(body) {
        match k {
            "/Type" => node_type = Some(v),
            "/MediaBox" => media_raw = Some(v),
            "/CropBox" => crop_raw = Some(v),
            "/Rotate" => rot_raw = Some(v),
            "/Resources" => res_raw = Some(v),
            "/Kids" => kids_raw = Some(v),
            _ => {}
        }
    }

    let cur_media = media_raw
        .and_then(|r| extract_pdf_rect_from_raw(r, src))
        .unwrap_or(inherited_media);
    let cur_crop = crop_raw
        .and_then(|r| extract_pdf_rect_from_raw(r, src))
        .or(inherited_crop);
    let cur_rot = rot_raw
        .and_then(|r| r.trim().parse::<i64>().ok())
        .map(|v| v as i32)
        .unwrap_or(inherited_rot);
    let cur_res: Option<Arc<str>> = res_raw
        .map(Arc::<str>::from)
        .or_else(|| inherited_res.cloned());

    if node_type == Some("/Pages") {
        let kids = kids_raw
            .map(|r| parse_kids_refs_from_raw(r, src))
            .unwrap_or_default();
        for kid in kids {
            if pages.len() >= MAX_PDF_PAGES {
                break;
            }
            walk_pdf_pages_tree_from_source(
                kid,
                src,
                cur_media,
                cur_crop,
                cur_rot,
                cur_res.as_ref(),
                visited,
                pages,
                page_nodes,
                page_obj_to_idx,
            );
        }
    } else if node_type == Some("/Page") {
        let rect = effective_page_rect(cur_media, cur_crop);
        let (w, h) = ((rect[2] - rect[0]).abs(), (rect[3] - rect[1]).abs());
        let (ew, eh) = apply_rotation_dims(w, h, cur_rot);
        page_obj_to_idx.insert(node_num, pages.len());
        pages.push(PdfPageBox {
            width_pt: ew,
            height_pt: eh,
            rotation: cur_rot,
        });
        page_nodes.push(PdfPageNodeInfo {
            obj_num: node_num,
            page_box: rect,
            rotation: cur_rot,
            resources_raw: cur_res,
        });
    }
}

#[allow(dead_code)]
pub(crate) fn find_catalog_obj_num(
    data: &[u8],
    objects: &HashMap<u32, PdfParsedObject>,
) -> Option<u32> {
    find_ref_after_bytes(data, b"/Root").or_else(|| {
        objects
            .iter()
            .find(|(_, obj)| has_pdf_name_value(&obj.dict, "/Type", "/Catalog"))
            .map(|(&num, _)| num)
    })
}

#[allow(dead_code)]
pub(crate) fn is_leaf_page_object(body: &str) -> bool {
    has_pdf_name_value(body, "/Type", "/Page")
}

#[allow(dead_code)]
pub(crate) fn is_pages_node(body: &str) -> bool {
    has_pdf_name_value(body, "/Type", "/Pages")
}

pub(crate) fn find_ref_after(text: &str, key: &str) -> Option<u32> {
    if let Some(val) = pdf_dict_get(text, key)
        && let Some(r) = parse_first_indirect_ref(val)
    {
        return Some(r);
    }
    let pos = text.rfind(key)?;
    let after = text[pos + key.len()..].trim_start();
    parse_first_indirect_ref(after)
}

pub(crate) fn parse_first_indirect_ref(s: &str) -> Option<u32> {
    let mut parts = s.split_whitespace();
    let num = parts.next()?.parse::<u32>().ok()?;
    let _gen_num = parts.next()?.parse::<u32>().ok()?;
    let r = parts.next()?;
    if r == "R"
        || (r.starts_with('R') && r.as_bytes().get(1).is_some_and(|&b| is_pdf_ws_or_delim(b)))
    {
        Some(num)
    } else {
        None
    }
}

pub(crate) fn parse_indirect_ref_array(array_str: &str) -> Vec<u32> {
    let trimmed = array_str.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.rfind(']').map(|end| &s[..end]))
        .unwrap_or(trimmed);
    let tokens: Vec<&str> = inner.split_whitespace().collect();
    let mut refs = Vec::new();
    let mut i = 0usize;
    while i + 2 < tokens.len() {
        let r = tokens[i + 2];
        let is_r = r == "R"
            || (r.starts_with('R') && r.as_bytes().get(1).is_some_and(|&b| is_pdf_ws_or_delim(b)));
        if is_r
            && let Ok(num) = tokens[i].parse::<u32>()
            && tokens[i + 1].parse::<u32>().is_ok()
        {
            refs.push(num);
            i += 3;
            continue;
        }
        i += 1;
    }
    refs
}

#[allow(dead_code)]
pub(crate) fn parse_kids_refs_resolved(
    body: &str,
    objects: &HashMap<u32, PdfParsedObject>,
) -> Vec<u32> {
    let Some(raw) = pdf_dict_get(body, "/Kids") else {
        return Vec::new();
    };
    let resolved = resolve_pdf_value(raw, objects);
    if !resolved.starts_with('[') {
        return Vec::new();
    }
    parse_indirect_ref_array(resolved)
}

#[allow(dead_code)]
pub(crate) fn extract_pdf_rect_resolved(
    body: &str,
    key: &str,
    objects: &HashMap<u32, PdfParsedObject>,
) -> Option<[f64; 4]> {
    let raw = pdf_dict_get(body, key)?;
    let resolved = resolve_pdf_value(raw, objects);
    parse_pdf_rect_str(resolved)
}

pub(crate) fn effective_page_rect(media: [f64; 4], crop: Option<[f64; 4]>) -> [f64; 4] {
    if let Some(c) = crop {
        let ix0 = c[0].max(media[0]);
        let iy0 = c[1].max(media[1]);
        let ix1 = c[2].min(media[2]);
        let iy1 = c[3].min(media[3]);
        if (ix1 - ix0) > 1.0 && (iy1 - iy0) > 1.0 {
            return [ix0, iy0, ix1, iy1];
        }
        return c;
    }
    media
}

pub(crate) fn extract_pdf_int(body: &str, key: &str) -> Option<i64> {
    let val = pdf_dict_get(body, key)?.trim();
    val.parse::<i64>().ok()
}

fn parse_pdf_string_value(val: &str) -> Option<String> {
    let after = val.trim();
    if let Some(rest) = after.strip_prefix('(') {
        let mut raw_bytes: Vec<u8> = Vec::new();
        let bytes = rest.as_bytes();
        let mut i = 0usize;
        let mut depth = 1usize;
        while i < bytes.len() && depth > 0 {
            match bytes[i] {
                b'\\' if i + 1 < bytes.len() => {
                    i += 1;
                    match bytes[i] {
                        b'n' => raw_bytes.push(b'\n'),
                        b'r' => raw_bytes.push(b'\r'),
                        b't' => raw_bytes.push(b'\t'),
                        b'b' => raw_bytes.push(0x08),
                        b'f' => raw_bytes.push(0x0C),
                        b'\n' => {}
                        b'\r' => {
                            if bytes.get(i + 1) == Some(&b'\n') {
                                i += 1;
                            }
                        }
                        b'0'..=b'7' => {
                            let mut oct = (bytes[i] - b'0') as u16;
                            for _ in 0..2 {
                                if bytes.get(i + 1).is_some_and(|b| (b'0'..=b'7').contains(b)) {
                                    i += 1;
                                    oct = (oct << 3) | ((bytes[i] - b'0') as u16);
                                } else {
                                    break;
                                }
                            }
                            raw_bytes.push((oct & 0xFF) as u8);
                        }
                        other => raw_bytes.push(other),
                    }
                }
                b'(' => {
                    depth += 1;
                    raw_bytes.push(b'(');
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    raw_bytes.push(b')');
                }
                other => raw_bytes.push(other),
            }
            i += 1;
        }
        let decoded = if raw_bytes.starts_with(&[0xFE, 0xFF]) && raw_bytes.len() >= 4 {
            let units: Vec<u16> = raw_bytes[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&c| u16::from_be_bytes(c))
                .collect();
            String::from_utf16_lossy(&units)
        } else {
            String::from_utf8_lossy(&raw_bytes).into_owned()
        };
        let clean = decoded.trim().to_owned();
        (!clean.is_empty()).then_some(clean)
    } else if let Some(rest) = after.strip_prefix('<')
        && !rest.starts_with('<')
    {
        let end = rest.find('>')?;
        let hex_bytes = &rest.as_bytes()[..end];
        let mut bytes = Vec::with_capacity(hex_bytes.len().div_ceil(2));
        decode_hex_nibbles_into(hex_bytes, &mut bytes);
        let decoded = if bytes.starts_with(&[0xFE, 0xFF]) && bytes.len() >= 4 {
            let mut s = String::with_capacity((bytes.len() - 2) / 2);
            for ch in char::decode_utf16(
                bytes[2..]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&c| u16::from_be_bytes(c)),
            ) {
                s.push(ch.unwrap_or(char::REPLACEMENT_CHARACTER));
            }
            s
        } else {
            String::from_utf8_lossy(&bytes).into_owned()
        };
        let clean = decoded.trim().to_owned();
        (!clean.is_empty()).then_some(clean)
    } else {
        None
    }
}

#[inline]
fn decode_hex_nibbles_into(hex_bytes: &[u8], dst: &mut Vec<u8>) {
    dst.clear();
    let mut hi: Option<u8> = None;
    for &b in hex_bytes {
        let nibble = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => continue,
        };
        if let Some(h) = hi.take() {
            dst.push((h << 4) | nibble);
        } else {
            hi = Some(nibble);
        }
    }
    if let Some(h) = hi {
        dst.push(h << 4);
    }
}

#[allow(dead_code)]
pub(crate) fn extract_pdf_string_field_resolved(
    body: &str,
    key: &str,
    objects: &HashMap<u32, PdfParsedObject>,
) -> Option<String> {
    let raw = pdf_dict_get(body, key)?;
    let resolved = resolve_pdf_value(raw, objects);
    parse_pdf_string_value(resolved)
}

pub(crate) fn apply_rotation_dims(w: f64, h: f64, rot: i32) -> (f64, f64) {
    let r = rot.rem_euclid(360);
    if r == 90 || r == 270 { (h, w) } else { (w, h) }
}

#[allow(dead_code)]
pub(crate) fn extract_pdf_outlines_from_objects(
    objects: &HashMap<u32, PdfParsedObject>,
    catalog_num: Option<u32>,
    page_obj_to_idx: &HashMap<u32, usize>,
) -> Vec<PdfOutlineItem> {
    let mut outlines = Vec::new();
    if let Some(cat_num) = catalog_num
        && let Some(cat_obj) = objects.get(&cat_num)
        && let Some(outlines_raw) = pdf_dict_get(&cat_obj.dict, "/Outlines")
    {
        let root_dict = resolve_pdf_value(outlines_raw, objects);
        if let Some(first) = find_ref_after(root_dict, "/First") {
            let mut seen = std::collections::HashSet::new();
            walk_pdf_outlines(first, objects, page_obj_to_idx, &mut seen, &mut outlines);
        }
    }
    outlines
}

#[allow(dead_code)]
fn walk_pdf_outlines(
    start_num: u32,
    objects: &HashMap<u32, PdfParsedObject>,
    page_obj_to_idx: &HashMap<u32, usize>,
    seen: &mut std::collections::HashSet<u32>,
    out: &mut Vec<PdfOutlineItem>,
) {
    let mut cur = Some(start_num);
    while let Some(num) = cur {
        if out.len() >= MAX_PDF_OUTLINES || !seen.insert(num) {
            break;
        }
        let Some(obj) = objects.get(&num) else {
            break;
        };
        let body = &obj.dict;
        if let Some(title) = extract_pdf_string_field_resolved(body, "/Title", objects) {
            let dest_page = extract_dest_page_obj_resolved(body, objects, 0)
                .and_then(|obj_id| page_obj_to_idx.get(&obj_id).copied());
            if let Some(page_index) = dest_page {
                out.push(PdfOutlineItem { title, page_index });
            }
        }
        if let Some(first_child) = find_ref_after(body, "/First") {
            walk_pdf_outlines(first_child, objects, page_obj_to_idx, seen, out);
        }
        cur = find_ref_after(body, "/Next");
    }
}

#[allow(dead_code)]
fn extract_dest_page_obj_resolved(
    body: &str,
    objects: &HashMap<u32, PdfParsedObject>,
    depth: usize,
) -> Option<u32> {
    if depth >= 6 {
        return None;
    }
    if let Some(dest_raw) = pdf_dict_get(body, "/Dest") {
        let dest = resolve_pdf_value(dest_raw, objects);
        if let Some(inner) = dest.strip_prefix('[')
            && let Some(r) = parse_first_indirect_ref(inner.trim_start())
        {
            return Some(r);
        }
    }
    if let Some(d_raw) = pdf_dict_get(body, "/D") {
        let d = resolve_pdf_value(d_raw, objects);
        if let Some(inner) = d.strip_prefix('[')
            && let Some(r) = parse_first_indirect_ref(inner.trim_start())
        {
            return Some(r);
        }
    }
    if let Some(a_raw) = pdf_dict_get(body, "/A") {
        let action = resolve_pdf_value(a_raw, objects);
        if action.starts_with("<<") {
            return extract_dest_page_obj_resolved(action, objects, depth + 1);
        }
    }
    None
}

/// Generate a crisp placeholder cover JPEG for Kindle library thumbnails when wrapping a PDF.
fn make_pdf_cover_jpeg() -> Result<Vec<u8>> {
    let mut img = RgbImage::from_pixel(300, 420, Rgb([246, 244, 238]));
    for y in 24..396 {
        for x in 24..276 {
            let border = !(28..272).contains(&x) || !(28..392).contains(&y);
            if border {
                img.put_pixel(x, y, Rgb([45, 55, 72]));
            }
        }
    }
    for y in 120..136 {
        for x in 56..244 {
            img.put_pixel(x, y, Rgb([45, 55, 72]));
        }
    }
    for y in 156..164 {
        for x in 80..220 {
            img.put_pixel(x, y, Rgb([120, 130, 145]));
        }
    }
    encode_opaque_jpeg_rgb(&img, 85)
}

fn page_output_to_thumb_jpeg(
    output: crate::engine::pdf_comic::PdfPageOutput,
) -> Option<(Vec<u8>, u32, u32)> {
    let rgb = match output {
        crate::engine::pdf_comic::PdfPageOutput::Rgb(rgb) => rgb,
        crate::engine::pdf_comic::PdfPageOutput::RawJpeg(bytes) => {
            crate::engine::images::decode_cover_to_rgb(&bytes).ok()?
        }
    };
    let (blob, tw, th) = crate::engine::kfx_comic::generate_page_thumbnail_from_rgb(&rgb, None)?;
    match blob {
        MediaBlob::Memory(bytes) if !bytes.is_empty() && tw > 0 && th > 0 => Some((bytes, tw, th)),
        _ => None,
    }
}

/// Render crisp low-DPI JPEG page thumbnails (max 160x240, baseline q75) for every page of a
type PageThumb = (Vec<u8>, u32, u32);

/// Print Replica PDF reusing an already-open [`PdfComicDocument`], parallelizing from `count >= 2`
/// across up to 16 workers with work-stealing, and optionally extracting page-0 cover concurrently.
fn render_print_replica_thumbnails_and_cover<F>(
    pdf_path: &Path,
    doc: &crate::engine::pdf_comic::PdfComicDocument,
    total_pages: usize,
    extract_cover: bool,
    progress: &mut F,
) -> (Vec<Option<PageThumb>>, Option<Vec<u8>>)
where
    F: FnMut(&str, f32),
{
    const THUMB_RENDER_EDGE: u32 = 240;
    let mut extracted_cover: Option<Vec<u8>> = None;
    if total_pages == 0 {
        if extract_cover {
            extracted_cover = doc.extract_cover_jpeg_if_raster().or_else(|| {
                extract_first_embedded_jpeg_from_index(pdf_path, doc.file_index(), 32 * 1024 * 1024)
            });
        }
        return (Vec::new(), extracted_cover);
    }

    let count = total_pages.min(doc.page_count());
    let mut out: Vec<Option<PageThumb>> = vec![None; total_pages];

    if count >= 2 || extract_cover {
        progress(
            &format!("Rendering Print Replica thumbnails · page 1 of {count}"),
            0.08,
        );
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 16)
            .min(count)
            .max(1);
        let next_idx = std::sync::atomic::AtomicUsize::new(0);
        let total_tasks = count + usize::from(extract_cover);
        let total_workers = workers + usize::from(extract_cover);
        let parallel_progress =
            crate::engine::progress::ParallelProgress::new(total_tasks, total_workers);
        let slots: Vec<std::sync::Mutex<Option<PageThumb>>> =
            (0..count).map(|_| std::sync::Mutex::new(None)).collect();

        std::thread::scope(|s| {
            let next_ref = &next_idx;
            let prog_ref = &parallel_progress;
            let slots_ref = &slots;
            let cover_handle = extract_cover.then(|| {
                s.spawn(move || {
                    let _g = prog_ref.worker_guard();
                    let cov = doc.extract_cover_jpeg_if_raster().or_else(|| {
                        extract_first_embedded_jpeg_from_index(
                            pdf_path,
                            doc.file_index(),
                            32 * 1024 * 1024,
                        )
                    });
                    prog_ref.inc();
                    cov
                })
            });

            let mut handles = Vec::with_capacity(workers);
            for _ in 0..workers {
                handles.push(s.spawn(move || {
                    let _g = prog_ref.worker_guard();
                    let Ok(mut session) = doc.new_worker_session() else {
                        return;
                    };
                    loop {
                        let i = next_ref.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if i >= count {
                            break;
                        }
                        if let Ok(page_out) =
                            doc.extract_page_output(i, THUMB_RENDER_EDGE, &mut session)
                            && let Some(thumb) = page_output_to_thumb_jpeg(page_out)
                        {
                            *slots_ref[i].lock().unwrap() = Some(thumb);
                        }
                        prog_ref.inc();
                    }
                }));
            }

            parallel_progress.wait_and_report(
                None,
                crate::engine::progress::DEFAULT_PROGRESS_INTERVAL,
                |done, tot| {
                    let shown_page = done.min(count).max(1);
                    progress(
                        &format!(
                            "Rendering Print Replica thumbnails · page {shown_page} of {count}"
                        ),
                        0.08 + 0.47 * (done as f32 / tot as f32),
                    );
                },
            );

            for h in handles {
                let _ = h.join();
            }
            if let Some(h) = cover_handle {
                extracted_cover = h.join().ok().flatten();
            }
        });

        for (dst, slot) in out[..count].iter_mut().zip(slots) {
            *dst = slot.into_inner().ok().flatten();
        }
    } else if let Ok(mut session) = doc.new_worker_session() {
        for (i, slot) in out.iter_mut().enumerate().take(count) {
            if let Ok(page_out) = doc.extract_page_output(i, THUMB_RENDER_EDGE, &mut session) {
                *slot = page_output_to_thumb_jpeg(page_out);
            }
            progress(
                &format!(
                    "Rendering Print Replica thumbnail · page {} of {total_pages}",
                    i + 1
                ),
                0.08 + 0.47 * ((i + 1) as f32 / count.max(1) as f32),
            );
        }
    }
    (out, extracted_cover)
}

fn jpeg_has_rst_marker(bytes: &[u8]) -> bool {
    crate::engine::images::jpeg_scan_has_restart_marker(bytes)
        || bytes
            .windows(2)
            .any(|w| w[0] == 0xFF && (0xD0..=0xD7).contains(&w[1]))
}

fn pdf_resource_dim_ion(dim_pt: f64) -> IonValue {
    let clamped = dim_pt.max(100.0);
    if (clamped - clamped.round()).abs() < 0.005 {
        IonValue::dec_int(clamped.round() as i128)
    } else {
        IonValue::dec_from_f64(clamped)
    }
}

/// Compile a DRM-free PDF directly into a native Kindle **Print Replica KFX**
/// (`$565 pdf`, `$564 page_index`, `yj_fixed_layout: 2`, `yj_pdf_support: 1`, `yj_textbook: 1`).
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub fn compile_pdf_to_kfx<F>(
    pdf_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    progress: F,
) -> Result<ValidationSummary>
where
    F: FnMut(&str, f32),
{
    compile_pdf_to_kfx_with_overrides(
        pdf_path,
        output,
        title,
        author,
        identity,
        asin,
        &crate::engine::epub_kfx::EpubCompileOverrides::default(),
        progress,
    )
}

#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub fn compile_pdf_to_kfx_with_overrides<F>(
    pdf_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    overrides: &crate::engine::epub_kfx::EpubCompileOverrides<'_>,
    progress: F,
) -> Result<ValidationSummary>
where
    F: FnMut(&str, f32),
{
    Ok(compile_pdf_to_kfx_with_overrides_and_cover(
        pdf_path, output, title, author, identity, asin, overrides, false, progress,
    )?
    .0)
}

/// Single-open Print Replica KFX compiler: parses `PdfFileIndex` and `/Pages` once, then renders
/// all page thumbnails AND optionally extracts the embedded/raster PDF cover concurrently using the
/// same [`crate::engine::pdf_comic::PdfComicDocument`] (eliminating 2 redundant PDF opens and 1
/// redundant `hayro::Pdf` parse). Returns `(summary, extracted_cover_jpeg)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_pdf_to_kfx_with_overrides_and_cover<F>(
    pdf_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    overrides: &crate::engine::epub_kfx::EpubCompileOverrides<'_>,
    extract_cover_when_missing: bool,
    mut progress: F,
) -> Result<(ValidationSummary, Option<Vec<u8>>)>
where
    F: FnMut(&str, f32),
{
    progress("Opening PDF index & page tree…", 0.02);
    let pdf_len = fs::metadata(pdf_path)
        .with_context(|| format!("Couldn't stat PDF {}", pdf_path.display()))?
        .len();
    let index = PdfFileIndex::open(pdf_path)?;
    if index.is_encrypted() {
        bail!("Encrypted or DRM-protected PDFs are not supported.");
    }
    let (meta, page_nodes) = {
        let mut file_opt = index.open_file_if_seeking()?;
        let mut reader = index.reader(file_opt.as_mut());
        inspect_pdf_and_nodes_from_source(&mut reader, title)?
    };
    let total_pages = meta.page_count;
    progress(
        &format!(
            "Inspecting PDF structure & page boxes ({total_pages} {})",
            if total_pages == 1 { "page" } else { "pages" }
        ),
        0.06,
    );
    let need_extract_cover = extract_cover_when_missing && overrides.custom_cover_jpeg.is_none();

    // Render crisp per-page JPEG thumbnails (160x240 max) and optional cover concurrently on ONE doc.
    let (mut page_thumbs, mut extracted_pdf_cov) = if let Ok(doc) =
        crate::engine::pdf_comic::PdfComicDocument::from_indexed(
            pdf_path,
            index,
            &page_nodes,
            HashMap::new(),
            None,
        ) {
        render_print_replica_thumbnails_and_cover(
            pdf_path,
            &doc,
            total_pages,
            need_extract_cover,
            &mut progress,
        )
    } else {
        (vec![None; total_pages], None)
    };
    if need_extract_cover
        && extracted_pdf_cov.is_none()
        && overrides.auto_generate_cover
        && let Ok(generated) =
            crate::engine::covers::generate_typographic_cover_jpeg(title, author, overrides.series)
    {
        extracted_pdf_cov = Some(generated);
    }
    let has_thumbnails = page_thumbs.iter().any(Option::is_some);

    let id_uuid = Uuid::parse_str(identity).context("Invalid PDF book identity")?;
    let synthetic_id = id_uuid.simple().to_string().to_uppercase();
    let real_asin = asin.and_then(crate::engine::metadata::normalize_asin);
    let (effective_id, cde_content_type) = match real_asin {
        Some(real) => (real, "EBOK"),
        None => (synthetic_id, "PDOC"),
    };
    let container_id = make_container_id(&format!("pdf:{identity}"));

    let mut symtab = SymbolTable::new();
    let pdf_raw_sid = symtab.intern("resource/book.pdf");
    let cover_res_sid = symtab.intern("e_cover");
    let cover_raw_sid = symtab.intern("resource/cover.jpg");
    let nav_landmarks_sid = symtab.intern("nav_landmarks");
    let nav_pagelist_sid = symtab.intern("nav_page_list");
    let nav_toc_sid = (!meta.outlines.is_empty()).then(|| symtab.intern("nav_toc"));
    let nav_thumbs_sid = has_thumbnails.then(|| symtab.intern("nav_thumbnails"));
    let nav_scrubbers_sid = has_thumbnails.then(|| symtab.intern("nav_scrubbers"));

    let mut entities: Vec<KfxEntity> = Vec::new();
    let mut section_sids: Vec<u32> = Vec::with_capacity(total_pages);
    let mut positions: Vec<IonValue> = Vec::with_capacity(total_pages);
    let mut offsets: Vec<IonValue> = Vec::with_capacity(total_pages * 3 + 1);
    let mut contains: Vec<IonValue> = Vec::with_capacity(total_pages * 5 + 4);
    let mut dependencies: Vec<IonValue> = Vec::with_capacity(total_pages * 3 + 2);
    let mut page_eids: Vec<i64> = Vec::with_capacity(total_pages);
    let mut thumb_res_sids: Vec<Option<u32>> = Vec::with_capacity(total_pages);

    // Stream single shared PDF raw payload directly from disk + library cover JPEG
    entities.push(KfxEntity {
        ftype: SID_RAW_MEDIA,
        fid: Some(pdf_raw_sid),
        payload: EntityPayload::RawBlob(MediaBlob::Spool {
            path: pdf_path.to_path_buf(),
            offset: 0,
            len: pdf_len,
        }),
    });
    contains.push(IonValue::Symbol(pdf_raw_sid));

    let effective_custom_cover: Option<&[u8]> = overrides
        .custom_cover_jpeg
        .filter(|b| !b.is_empty())
        .or_else(|| extracted_pdf_cov.as_deref().filter(|b| !b.is_empty()));
    let (cover_jpg, cover_w, cover_h) = if let Some(custom) = effective_custom_cover
        && let Some((w, h)) = image::ImageReader::new(std::io::Cursor::new(custom))
            .with_guessed_format()
            .ok()
            .and_then(|r| r.into_dimensions().ok())
        && w > 0
        && h > 0
    {
        (custom.to_vec(), w as i128, h as i128)
    } else if overrides.auto_generate_cover {
        let gen_title = if title.trim().is_empty() {
            &meta.title
        } else {
            title
        };
        let gen_author = if author.trim().is_empty() {
            &meta.author
        } else {
            author
        };
        let badge = overrides.series.map(|s| {
            if let Some(pos) = overrides.series_index.filter(|p| !p.trim().is_empty()) {
                format!("{s} · #{pos}")
            } else {
                s.to_owned()
            }
        });
        if let Ok(generated) = crate::engine::covers::generate_typographic_cover_jpeg(
            gen_title,
            gen_author,
            badge.as_deref(),
        ) && let Some((w, h)) = image::ImageReader::new(std::io::Cursor::new(&generated))
            .with_guessed_format()
            .ok()
            .and_then(|r| r.into_dimensions().ok())
            && w > 0
            && h > 0
        {
            (generated, w as i128, h as i128)
        } else {
            (make_pdf_cover_jpeg()?, 300, 420)
        }
    } else {
        (make_pdf_cover_jpeg()?, 300, 420)
    };
    let mut has_jpg_rst_marker = jpeg_has_rst_marker(&cover_jpg);
    entities.push(KfxEntity {
        ftype: 164,
        fid: Some(cover_res_sid),
        payload: EntityPayload::Ion(IonValue::Struct(vec![
            (161, IonValue::Symbol(285)),
            (162, IonValue::String("image/jpg".into())),
            (165, IonValue::String("resource/cover.jpg".into())),
            (422, IonValue::dec_int(cover_w)),
            (423, IonValue::dec_int(cover_h)),
            (175, IonValue::Symbol(cover_res_sid)),
        ])),
    });
    entities.push(KfxEntity {
        ftype: SID_RAW_MEDIA,
        fid: Some(cover_raw_sid),
        payload: EntityPayload::Raw(cover_jpg),
    });
    contains.push(IonValue::Symbol(cover_res_sid));
    contains.push(IonValue::Symbol(cover_raw_sid));
    dependencies.push(IonValue::Struct(vec![
        (155, IonValue::Symbol(cover_res_sid)),
        (254, IonValue::List(vec![IonValue::Symbol(cover_raw_sid)])),
    ]));

    // Deduplicated `$157` styles for Print Replica pure-white page backdrop (`s_page_white`) and
    // centered PDF placement (`s_pdf_pos_N`) when narrow portrait PDFs (`w/h < 3:4`) are padded
    // horizontally to Kindle's 3:4 aspect ratio so side letterbox margins are crisp white instead
    // of the Print Replica viewer's dark-gray viewport bezel.
    let mut white_bg_style_sid: Option<u32> = None;
    let mut pdf_pos_styles: FxHashMap<(i128, i128, i128), u32> = FxHashMap::default();
    let px_dim = |v: i128| {
        IonValue::Struct(vec![
            (307, IonValue::dec_int(v)),
            (306, IonValue::Symbol(319)),
        ])
    };

    let mut cur_pid = 0i64;
    let mut page_throttler = crate::engine::progress::ProgressThrottler::default_cadence();
    for (i, page_box) in meta.pages.iter().enumerate() {
        let sec_sid = symtab.intern(&format!("c{i}"));
        let story_sid = symtab.intern(&format!("l{i}"));
        let res_sid = symtab.intern(&format!("e{i}"));
        section_sids.push(sec_sid);

        // Keep exact PDF point dimensions on `$164` (`$422/$423`) to match kfxlib PDF validation,
        // while scaling `$260` (`$66/$67`) and `$259` (`$56/$57`) by an exact integer factor so
        // Kindle Scribe renders vector PDFs & scans at crisp 300-PPI sharpness with zero rounding
        // aspect-ratio drift against the PDF page box.
        let w_pt = page_box.width_pt.max(100.0);
        let h_pt = page_box.height_pt.max(100.0);
        let int_scale = (2400.0 / w_pt.max(h_pt)).ceil().clamp(3.0, 5.0);
        let canvas_w = (w_pt * int_scale).round().max(100.0) as i128;
        let canvas_h = (h_pt * int_scale).round().max(100.0) as i128;
        // For narrow portrait PDFs (e.g., 500x700, A4 595x842, 6x9 trade), pad the white
        // `$260`/`$259` frame symmetrically to 3:4 (`0.75`) so Kindle displays white side bars
        // instead of Print Replica's dark-gray viewport matte, while keeping the PDF node at its
        // exact undistorted `canvas_w x canvas_h` geometry.
        let aspect = w_pt / h_pt;
        let (frame_w, left_pad) = if (0.55..0.748).contains(&aspect) {
            let target_w = ((canvas_h as f64) * 0.75).round() as i128;
            if target_w > canvas_w + 1 {
                let pad = (target_w - canvas_w) / 2;
                (canvas_w + pad * 2, pad)
            } else {
                (canvas_w, 0)
            }
        } else {
            (canvas_w, 0)
        };
        let white_sid = if left_pad > 0 {
            Some(*white_bg_style_sid.get_or_insert_with(|| {
                let sid = symtab.intern("s_page_white");
                entities.push(KfxEntity {
                    ftype: 157,
                    fid: Some(sid),
                    payload: EntityPayload::Ion(IonValue::Struct(vec![
                        (173, IonValue::Symbol(sid)),
                        (70, IonValue::Int(0xFFFF_FFFFi128)),
                    ])),
                });
                contains.push(IonValue::Symbol(sid));
                sid
            }))
        } else {
            None
        };
        let pdf_pos_sid = if left_pad > 0 {
            let key = (left_pad, canvas_w, canvas_h);
            let idx = pdf_pos_styles.len();
            Some(*pdf_pos_styles.entry(key).or_insert_with(|| {
                let sid = symtab.intern(&format!("s_pdf_pos_{idx}"));
                entities.push(KfxEntity {
                    ftype: 157,
                    fid: Some(sid),
                    payload: EntityPayload::Ion(IonValue::Struct(vec![
                        (173, IonValue::Symbol(sid)),
                        (183, IonValue::Symbol(324)),
                        (58, px_dim(0)),
                        (59, px_dim(left_pad)),
                        (56, px_dim(canvas_w)),
                        (57, px_dim(canvas_h)),
                    ])),
                });
                contains.push(IonValue::Symbol(sid));
                sid
            }))
        } else {
            None
        };
        let eid = 1000 + (i as i64) * 3;
        page_eids.push(eid);

        // Optional rendered JPEG page thumbnail (`$164 e{i}_thumb` + `$417 resource/rsrc{i}_thumb.jpg`)
        let mut thumb_res_sid: Option<u32> = None;
        if let Some((thumb_jpg, tw, th)) = page_thumbs.get_mut(i).and_then(Option::take) {
            if !has_jpg_rst_marker && jpeg_has_rst_marker(&thumb_jpg) {
                has_jpg_rst_marker = true;
            }
            let t_res = symtab.intern(&format!("e{i}_thumb"));
            let t_loc = format!("resource/rsrc{i}_thumb.jpg");
            let t_raw = symtab.intern(&t_loc);
            entities.push(KfxEntity {
                ftype: 164,
                fid: Some(t_res),
                payload: EntityPayload::Ion(IonValue::Struct(vec![
                    (161, IonValue::Symbol(285)),
                    (162, IonValue::String("image/jpg".into())),
                    (165, IonValue::String(t_loc)),
                    (422, IonValue::dec_int(tw as i128)),
                    (423, IonValue::dec_int(th as i128)),
                    (175, IonValue::Symbol(t_res)),
                ])),
            });
            entities.push(KfxEntity {
                ftype: SID_RAW_MEDIA,
                fid: Some(t_raw),
                payload: EntityPayload::Raw(thumb_jpg),
            });
            contains.push(IonValue::Symbol(t_res));
            contains.push(IonValue::Symbol(t_raw));
            dependencies.push(IonValue::Struct(vec![
                (155, IonValue::Symbol(t_res)),
                (254, IonValue::List(vec![IonValue::Symbol(t_raw)])),
            ]));
            thumb_res_sid = Some(t_res);
        }
        thumb_res_sids.push(thumb_res_sid);

        // $164 PDF page resource ($161: $565 pdf, $564 page_index: i, optional $214 thumbnail)
        let mut res_fields = vec![
            (161, IonValue::Symbol(565)), // pdf
            (162, IonValue::String("application/pdf".into())),
            (165, IonValue::String("resource/book.pdf".into())),
            (564, IonValue::Int(i as i128)), // 0-based PDF page_index
            (422, pdf_resource_dim_ion(w_pt)),
            (423, pdf_resource_dim_ion(h_pt)),
            (175, IonValue::Symbol(res_sid)),
        ];
        if let Some(t_res) = thumb_res_sid {
            res_fields.push((
                214,
                IonValue::Annotated(vec![164], Box::new(IonValue::Symbol(t_res))),
            ));
        }
        entities.push(KfxEntity {
            ftype: 164,
            fid: Some(res_sid),
            payload: EntityPayload::Ion(IonValue::Struct(res_fields)),
        });

        // $260 section
        let mut tpl_fields = vec![
            (155, IonValue::Int(eid as i128)),
            (176, IonValue::Symbol(story_sid)),
            (66, IonValue::Int(frame_w)),
            (67, IonValue::Int(canvas_h)),
            (156, IonValue::Symbol(326)), // scale_fit
            (140, IonValue::Symbol(320)), // center
            (159, IonValue::Symbol(270)), // container
        ];
        if let Some(wsid) = white_sid {
            tpl_fields.push((157, IonValue::Symbol(wsid)));
        }
        entities.push(KfxEntity {
            ftype: 260,
            fid: Some(sec_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (174, IonValue::Symbol(sec_sid)),
                (141, IonValue::List(vec![IonValue::Struct(tpl_fields)])),
            ])),
        });

        // $259 storyline
        let pdf_node = if let Some(psid) = pdf_pos_sid {
            IonValue::Struct(vec![
                (155, IonValue::Int((eid + 2) as i128)),
                (175, IonValue::Symbol(res_sid)),
                (546, IonValue::Symbol(377)),
                (159, IonValue::Symbol(271)),
                (157, IonValue::Symbol(psid)),
            ])
        } else {
            IonValue::Struct(vec![
                (155, IonValue::Int((eid + 2) as i128)),
                (56, IonValue::Int(canvas_w)),
                (57, IonValue::Int(canvas_h)),
                (175, IonValue::Symbol(res_sid)),
                (546, IonValue::Symbol(377)),
                (159, IonValue::Symbol(271)),
                (183, IonValue::Symbol(324)),
            ])
        };
        let mut outer_box_fields = vec![
            (155, IonValue::Int((eid + 1) as i128)),
            (56, IonValue::Int(frame_w)),
            (57, IonValue::Int(canvas_h)),
            (546, IonValue::Symbol(377)),
            (156, IonValue::Symbol(323)),
            (159, IonValue::Symbol(270)),
        ];
        if let Some(wsid) = white_sid {
            outer_box_fields.push((157, IonValue::Symbol(wsid)));
        }
        outer_box_fields.push((146, IonValue::List(vec![pdf_node])));
        entities.push(KfxEntity {
            ftype: 259,
            fid: Some(story_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (176, IonValue::Symbol(story_sid)),
                (
                    146,
                    IonValue::List(vec![IonValue::Struct(outer_box_fields)]),
                ),
            ])),
        });

        contains.extend([
            IonValue::Symbol(sec_sid),
            IonValue::Symbol(story_sid),
            IonValue::Symbol(res_sid),
        ]);
        let mut sec_deps = vec![IonValue::Symbol(res_sid)];
        if let Some(t_res) = thumb_res_sid {
            sec_deps.push(IonValue::Symbol(t_res));
        }
        dependencies.push(IonValue::Struct(vec![
            (155, IonValue::Symbol(sec_sid)),
            (254, IonValue::List(sec_deps)),
        ]));
        dependencies.push(IonValue::Struct(vec![
            (155, IonValue::Symbol(res_sid)),
            (254, IonValue::List(vec![IonValue::Symbol(pdf_raw_sid)])),
        ]));

        positions.push(IonValue::Struct(vec![
            (
                181,
                IonValue::List(vec![
                    IonValue::Int(eid as i128),
                    IonValue::Int((eid + 1) as i128),
                    IonValue::Int((eid + 2) as i128),
                ]),
            ),
            (174, IonValue::Symbol(sec_sid)),
        ]));
        for off in 0..3i64 {
            offsets.push(IonValue::Struct(vec![
                (184, IonValue::Int(cur_pid as i128)),
                (185, IonValue::Int((eid + off) as i128)),
            ]));
            cur_pid += 1;
        }

        let done_pages = i + 1;
        if page_throttler.should_emit_strided(done_pages, total_pages, 4) {
            progress(
                &format!("Building Print Replica PDF · page {done_pages} of {total_pages}"),
                0.56 + 0.22 * (done_pages as f32 / total_pages.max(1) as f32),
            );
        }
    }
    offsets.push(IonValue::Struct(vec![
        (184, IonValue::Int(cur_pid as i128)),
        (185, IonValue::Int(0)),
    ]));

    let reading_order = IonValue::List(vec![IonValue::Struct(vec![
        (178, IonValue::Symbol(351)),
        (
            170,
            IonValue::List(section_sids.into_iter().map(IonValue::Symbol).collect()),
        ),
    ])]);

    // $585 content_features
    let feat = |ns: &str, name: &str, maj: i128| {
        IonValue::Struct(vec![
            (586, IonValue::String(ns.into())),
            (492, IonValue::String(name.into())),
            (
                589,
                IonValue::Struct(vec![(
                    SID_VERSION,
                    IonValue::Struct(vec![(587, IonValue::Int(maj)), (588, IonValue::Int(0))]),
                )]),
            ),
        ])
    };
    let mut features = vec![
        feat("com.amazon.yjconversion", "yj_fixed_layout", 1),
        feat("com.amazon.yjconversion", "yj_pdf_support", 1),
        feat("com.amazon.yjconversion", "yj_textbook", 1),
        feat("com.amazon.yjconversion", "yj_graphical_highlights", 1),
    ];
    if has_thumbnails {
        features.push(feat("com.amazon.yjconversion", "yj_thumbnails_present", 1));
    }
    if has_jpg_rst_marker {
        features.push(feat(
            "com.amazon.yjconversion",
            "yj_jpg_rst_marker_present",
            1,
        ));
    }
    features.push(feat("SDK.Marker", "CanonicalFormat", 1));
    entities.push(KfxEntity {
        ftype: 585,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(590, IonValue::List(features))])),
    });

    // $490 book_metadata
    let kv =
        |k: &str, v: IonValue| IonValue::Struct(vec![(492, IonValue::String(k.into())), (307, v)]);
    let effective_title = if title.trim().is_empty() {
        &meta.title
    } else {
        title
    };
    let effective_author = if author.trim().is_empty() {
        &meta.author
    } else {
        author
    };
    let effective_lang = overrides
        .language
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("en");
    let mut title_entries = vec![
        kv("ASIN", IonValue::String(effective_id.clone())),
        kv("asset_id", IonValue::String(container_id.clone())),
        kv("book_id", IonValue::String(identity.into())),
        kv(
            "cde_content_type",
            IonValue::String(cde_content_type.into()),
        ),
        kv("content_id", IonValue::String(effective_id)),
        kv("cover_image", IonValue::String("e_cover".into())),
        kv("is_sample", IonValue::Bool(false)),
        kv("language", IonValue::String(effective_lang.into())),
        kv("override_kindle_font", IonValue::Bool(false)),
        kv("title", IonValue::String(effective_title.into())),
    ];
    for name in effective_author
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        title_entries.push(kv("author", IonValue::String(name.into())));
    }
    let effective_desc = overrides
        .description
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| (!meta.subject.trim().is_empty()).then_some(meta.subject.trim()));
    if let Some(desc) = effective_desc {
        title_entries.push(kv("description", IonValue::String(desc.into())));
    }
    if let Some(pub_name) = overrides.publisher.map(str::trim).filter(|s| !s.is_empty()) {
        title_entries.push(kv("publisher", IonValue::String(pub_name.into())));
    }
    if let Some(pub_date) = overrides.pub_date.map(str::trim).filter(|s| !s.is_empty()) {
        title_entries.push(kv("issue_date", IonValue::String(pub_date.into())));
    }
    if let Some(ts) = overrides
        .sort_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        title_entries.push(kv("title_pronunciation", IonValue::String(ts.into())));
    }
    if let Some(asort) = overrides
        .author_sort
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        title_entries.push(kv("author_pronunciation", IonValue::String(asort.into())));
    }

    entities.push(KfxEntity {
        ftype: 490,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(
            491,
            IonValue::List(vec![
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_capability_metadata".into())),
                    (
                        258,
                        IonValue::List(vec![
                            kv("yj_fixed_layout", IonValue::Int(2)),
                            kv("yj_textbook", IonValue::Int(1)),
                            kv("graphical_highlights", IonValue::Int(1)),
                        ]),
                    ),
                ]),
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_title_metadata".into())),
                    (258, IonValue::List(title_entries)),
                ]),
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_ebook_metadata".into())),
                    (
                        258,
                        IonValue::List(vec![
                            kv("selection", IonValue::String("enabled".into())),
                            kv(
                                "user_visible_labeling",
                                IonValue::String("page_exclusive".into()),
                            ),
                            kv("book_orientation_lock", IonValue::String("none".into())),
                        ]),
                    ),
                ]),
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_audit_metadata".into())),
                    (
                        258,
                        IonValue::List(vec![
                            kv("file_creator", IonValue::String("Kindle Thing".into())),
                            kv(
                                "creator_version",
                                IonValue::String(env!("CARGO_PKG_VERSION").into()),
                            ),
                        ]),
                    ),
                ]),
            ]),
        )])),
    });

    entities.push(KfxEntity {
        ftype: 258,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(169, reading_order.clone())])),
    });
    entities.push(KfxEntity {
        ftype: 538,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![
            (16, IonValue::dec_int(16)),
            (560, IonValue::Symbol(557)),
            (8, IonValue::Int(1000 + (total_pages as i128) * 3)),
            (192, IonValue::Symbol(376)),
            (581, IonValue::Symbol(441)),
            (169, reading_order),
        ])),
    });

    // $389 book_navigation: TOC (from PDF /Outlines) + real page_list + thumbnails/scrubbers + landmarks
    let mut nav_containers = Vec::new();
    if let Some(toc_sid) = nav_toc_sid {
        let units: Vec<IonValue> = meta
            .outlines
            .iter()
            .filter_map(|item| {
                let &eid = page_eids.get(item.page_index)?;
                Some(IonValue::Annotated(
                    vec![393],
                    Box::new(IonValue::Struct(vec![
                        (
                            241,
                            IonValue::Struct(vec![(244, IonValue::String(item.title.clone()))]),
                        ),
                        (
                            246,
                            IonValue::Struct(vec![
                                (155, IonValue::Int(eid as i128)),
                                (143, IonValue::Int(0)),
                            ]),
                        ),
                    ])),
                ))
            })
            .collect();
        if !units.is_empty() {
            nav_containers.push(IonValue::Annotated(
                vec![391],
                Box::new(IonValue::Struct(vec![
                    (235, IonValue::Symbol(212)),
                    (239, IonValue::Symbol(toc_sid)),
                    (247, IonValue::List(units)),
                ])),
            ));
        }
    }
    let page_units: Vec<IonValue> = page_eids
        .iter()
        .enumerate()
        .map(|(i, &eid)| {
            IonValue::Annotated(
                vec![393],
                Box::new(IonValue::Struct(vec![
                    (
                        241,
                        IonValue::Struct(vec![(244, IonValue::String(format!("{}", i + 1)))]),
                    ),
                    (
                        246,
                        IonValue::Struct(vec![
                            (155, IonValue::Int(eid as i128)),
                            (143, IonValue::Int(0)),
                        ]),
                    ),
                ])),
            )
        })
        .collect();
    nav_containers.push(IonValue::Annotated(
        vec![391],
        Box::new(IonValue::Struct(vec![
            (235, IonValue::Symbol(237)), // page_list
            (239, IonValue::Symbol(nav_pagelist_sid)),
            (247, IonValue::List(page_units)),
        ])),
    ));
    if let Some(th_nav_sid) = nav_thumbs_sid {
        let thumb_units: Vec<IonValue> = page_eids
            .iter()
            .enumerate()
            .filter_map(|(i, &eid)| {
                let t_res = thumb_res_sids.get(i).copied().flatten()?;
                Some(IonValue::Annotated(
                    vec![393],
                    Box::new(IonValue::Struct(vec![
                        (
                            241,
                            IonValue::Struct(vec![
                                (244, IonValue::String(format!("Page {}", i + 1))),
                                (245, IonValue::Symbol(t_res)),
                            ]),
                        ),
                        (
                            246,
                            IonValue::Struct(vec![
                                (155, IonValue::Int(eid as i128)),
                                (143, IonValue::Int(0)),
                            ]),
                        ),
                    ])),
                ))
            })
            .collect();
        if !thumb_units.is_empty() {
            nav_containers.push(IonValue::Annotated(
                vec![391],
                Box::new(IonValue::Struct(vec![
                    (235, IonValue::Symbol(214)), // thumbnails
                    (239, IonValue::Symbol(th_nav_sid)),
                    (247, IonValue::List(thumb_units)),
                ])),
            ));
        }
    }
    if let Some(sc_nav_sid) = nav_scrubbers_sid {
        let scrubber_units: Vec<IonValue> = page_eids
            .iter()
            .enumerate()
            .map(|(i, &eid)| {
                let mut rep_fields = vec![(244, IonValue::String(format!("{}", i + 1)))];
                if let Some(t_res) = thumb_res_sids.get(i).copied().flatten() {
                    rep_fields.push((245, IonValue::Symbol(t_res)));
                }
                IonValue::Annotated(
                    vec![393],
                    Box::new(IonValue::Struct(vec![
                        (241, IonValue::Struct(rep_fields)),
                        (
                            246,
                            IonValue::Struct(vec![
                                (155, IonValue::Int(eid as i128)),
                                (143, IonValue::Int(0)),
                            ]),
                        ),
                    ])),
                )
            })
            .collect();
        if !scrubber_units.is_empty() {
            nav_containers.push(IonValue::Annotated(
                vec![391],
                Box::new(IonValue::Struct(vec![
                    (235, IonValue::Symbol(213)), // scrubbers
                    (239, IonValue::Symbol(sc_nav_sid)),
                    (247, IonValue::List(scrubber_units)),
                ])),
            ));
        }
    }
    nav_containers.push(IonValue::Annotated(
        vec![391],
        Box::new(IonValue::Struct(vec![
            (235, IonValue::Symbol(236)),
            (239, IonValue::Symbol(nav_landmarks_sid)),
            (
                247,
                IonValue::List(vec![
                    IonValue::Annotated(
                        vec![393],
                        Box::new(IonValue::Struct(vec![
                            (238, IonValue::Symbol(233)),
                            (
                                241,
                                IonValue::Struct(vec![(
                                    244,
                                    IonValue::String("cover-nav-unit".into()),
                                )]),
                            ),
                            (
                                246,
                                IonValue::Struct(vec![
                                    (155, IonValue::Int(page_eids[0] as i128)),
                                    (143, IonValue::Int(0)),
                                ]),
                            ),
                        ])),
                    ),
                    IonValue::Annotated(
                        vec![393],
                        Box::new(IonValue::Struct(vec![
                            (238, IonValue::Symbol(396)),
                            (
                                241,
                                IonValue::Struct(vec![(
                                    244,
                                    IonValue::String("Start of Content".into()),
                                )]),
                            ),
                            (
                                246,
                                IonValue::Struct(vec![
                                    (155, IonValue::Int(page_eids[0] as i128)),
                                    (143, IonValue::Int(0)),
                                ]),
                            ),
                        ])),
                    ),
                ]),
            ),
        ])),
    ));

    entities.push(KfxEntity {
        ftype: 389,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(vec![IonValue::Struct(vec![
            (178, IonValue::Symbol(351)),
            (392, IonValue::List(nav_containers)),
        ])])),
    });
    entities.push(KfxEntity {
        ftype: 264,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(positions)),
    });
    entities.push(KfxEntity {
        ftype: 265,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(offsets)),
    });
    entities.push(KfxEntity {
        ftype: 395,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(247, IonValue::List(Vec::new()))])),
    });
    entities.push(KfxEntity {
        ftype: SID_ENTITY_MAP,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![
            (
                252,
                IonValue::List(vec![IonValue::Struct(vec![
                    (155, IonValue::String(container_id.clone())),
                    (181, IonValue::List(contains)),
                ])]),
            ),
            (253, IonValue::List(dependencies)),
        ])),
    });

    entities.sort_by_key(|e| (fragment_order(e.ftype), e.fid.unwrap_or(0)));
    progress("Streaming Print Replica KFX to disk", 0.80);
    let mut container = KfxContainer {
        container_id,
        creator_app: "Kindle Thing".into(),
        creator_version: env!("CARGO_PKG_VERSION").into(),
        symtab,
        format_capabilities: IonValue::List(Vec::new()),
        entities,
    };
    let (bytes, content_hash) =
        container.write_to_file_with_progress(output, |written, total| {
            let frac = if total > 0 {
                (written as f32 / total as f32).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let label = crate::engine::progress::format_bytes_progress(
                "Streaming Print Replica KFX to disk",
                written,
                total,
            );
            progress(&label, 0.80 + 0.19 * frac);
        })?;
    progress("Print Replica PDF ready", 1.0);
    Ok((
        ValidationSummary {
            content_hash,
            bytes,
            pages: total_pages,
        },
        extracted_pdf_cov,
    ))
}

// ============================================================================
// Pure-Rust PDF Cover Extractor & Reflowable Text-Stream Compiler
// ============================================================================

struct PdfTempGuard(Option<PathBuf>);
impl Drop for PdfTempGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fs::remove_file(p);
        }
    }
}

/// Descend ONLY the leftmost branch of `/Pages` in `O(depth)` to fetch page 0's node info
/// (for standalone cover extraction without walking thousands of interior pages).
#[allow(dead_code)]
fn collect_first_page_node_from_source(src: &mut impl PdfObjectSource) -> Option<PdfPageNodeInfo> {
    let catalog_num = find_catalog_obj_num_from_source(src)?;
    let catalog_obj = src.get_object(catalog_num)?;
    let mut node_num = find_ref_after(&catalog_obj.dict, "/Pages")?;
    let mut cur_media = [0.0, 0.0, DEFAULT_PAGE_W_PT, DEFAULT_PAGE_H_PT];
    let mut cur_crop: Option<[f64; 4]> = None;
    let mut cur_rot: i32 = 0;
    let mut cur_res: Option<Arc<str>> = None;
    let mut visited = HashSet::new();

    for _ in 0..128 {
        if !visited.insert(node_num) {
            return None;
        }
        let obj = src.get_object(node_num)?;
        let body = &obj.dict;
        let mut node_type: Option<&str> = None;
        let mut media_raw: Option<&str> = None;
        let mut crop_raw: Option<&str> = None;
        let mut rot_raw: Option<&str> = None;
        let mut res_raw: Option<&str> = None;
        let mut kids_raw: Option<&str> = None;
        for (k, v) in PdfDictIter::new(body) {
            match k {
                "/Type" => node_type = Some(v),
                "/MediaBox" => media_raw = Some(v),
                "/CropBox" => crop_raw = Some(v),
                "/Rotate" => rot_raw = Some(v),
                "/Resources" => res_raw = Some(v),
                "/Kids" => kids_raw = Some(v),
                _ => {}
            }
        }
        if let Some(r) = media_raw.and_then(|r| extract_pdf_rect_from_raw(r, src)) {
            cur_media = r;
        }
        if let Some(r) = crop_raw.and_then(|r| extract_pdf_rect_from_raw(r, src)) {
            cur_crop = Some(r);
        }
        if let Some(r) = rot_raw.and_then(|r| r.trim().parse::<i64>().ok()) {
            cur_rot = r as i32;
        }
        if let Some(r) = res_raw {
            cur_res = Some(Arc::<str>::from(r));
        }

        if node_type == Some("/Page") {
            return Some(PdfPageNodeInfo {
                obj_num: node_num,
                page_box: effective_page_rect(cur_media, cur_crop),
                rotation: cur_rot,
                resources_raw: cur_res,
            });
        } else if node_type == Some("/Pages") {
            let kids = kids_raw
                .map(|r| parse_kids_refs_from_raw(r, src))
                .unwrap_or_default();
            node_num = *kids.first()?;
        } else {
            return None;
        }
    }
    None
}

/// Extract the cover image from a PDF (preferring page-0 raster cover extraction, with fallback
/// to the first full-size embedded JPEG stream) for library thumbnails and Kindle cover sidecars.
#[allow(dead_code)]
pub fn extract_pdf_cover_jpeg(pdf_path: &Path) -> Option<Vec<u8>> {
    let index = PdfFileIndex::open(pdf_path).ok()?;
    if index.is_encrypted() {
        return None;
    }
    let mut file_opt = index.open_file_if_seeking().ok()?;
    let first_node = {
        let mut reader = index.reader(file_opt.as_mut());
        collect_first_page_node_from_source(&mut reader)
    };
    let page_nodes: Vec<PdfPageNodeInfo> = match first_node {
        Some(n) => vec![n],
        None => {
            let mut reader = index.reader(file_opt.as_mut());
            let (_meta, nodes) = inspect_pdf_and_nodes_from_source(&mut reader, "").ok()?;
            nodes
        }
    };
    crate::engine::pdf_comic::extract_pdf_cover_jpeg_if_raster_indexed(
        pdf_path,
        &index,
        &page_nodes,
        file_opt.as_mut(),
    )
    .or_else(|| extract_first_embedded_jpeg_from_index(pdf_path, &index, 32 * 1024 * 1024))
}

fn extract_first_embedded_jpeg_from_index(
    pdf_path: &Path,
    index: &PdfFileIndex,
    max_scan_bytes: usize,
) -> Option<Vec<u8>> {
    if let Some(slice) = index.raw_bytes_slice() {
        return extract_first_embedded_jpeg(&slice[..slice.len().min(max_scan_bytes)]);
    }
    // Streaming chunked scan so huge multi-GB PDFs are never read into RAM.
    let mut file = File::open(pdf_path).ok()?;
    let file_len = index.file_len().min(max_scan_bytes as u64) as usize;
    if file_len < 512 {
        return None;
    }
    // For moderate files (<= 4 MiB), a single bounded read avoids overlap bookkeeping.
    if file_len <= 4 * 1024 * 1024 {
        let mut buf = vec![0u8; file_len];
        file.read_exact(&mut buf).ok()?;
        return extract_first_embedded_jpeg(&buf);
    }
    const CHUNK: usize = 256 * 1024;
    let mut off = 0usize;
    let mut scanned_candidates = 0usize;
    let mut chunk = vec![0u8; CHUNK + 2];
    let mut carry = [0u8; 2];
    let mut carry_len = 0usize;
    while off < file_len && scanned_candidates < 24 {
        let to_read = CHUNK.min(file_len - off);
        chunk[..carry_len].copy_from_slice(&carry[..carry_len]);
        file.seek(SeekFrom::Start(off as u64)).ok()?;
        let n = (&mut file, file_len as u64)
            .read_at(off as u64, &mut chunk[carry_len..carry_len + to_read])
            .ok()?;
        if n == 0 {
            break;
        }
        let valid = &chunk[..carry_len + n];
        let mut search_pos = 0usize;
        while let Some(rel) = find_subslice(&valid[search_pos..], &[0xFF, 0xD8, 0xFF]) {
            let abs_start = (off - carry_len) + search_pos + rel;
            scanned_candidates += 1;
            let cand_max =
                (16 * 1024 * 1024).min(index.file_len().saturating_sub(abs_start as u64) as usize);
            if cand_max >= 512 {
                // Probe 64 KiB header first to reject icons/false SOI hits without allocating 16 MiB.
                let hdr_len = cand_max.min(64 * 1024);
                let mut hdr = vec![0u8; hdr_len];
                if let Ok(hdr_n) = (&mut file, index.file_len()).read_at(abs_start as u64, &mut hdr)
                {
                    hdr.truncate(hdr_n);
                    let dim_ok = image::ImageReader::new(Cursor::new(&hdr))
                        .with_guessed_format()
                        .ok()
                        .and_then(|r| r.into_dimensions().ok())
                        .is_some_and(|(w, h)| w >= 120 && h >= 160);
                    if dim_ok {
                        if let Some((found, _)) = check_jpeg_candidate_at_start(&hdr) {
                            return Some(found);
                        }
                        if cand_max > hdr_len {
                            let mut probe = vec![0u8; cand_max];
                            if let Ok(read_n) =
                                (&mut file, index.file_len()).read_at(abs_start as u64, &mut probe)
                            {
                                probe.truncate(read_n);
                                if let Some((found, _)) = check_jpeg_candidate_at_start(&probe) {
                                    return Some(found);
                                }
                            }
                        }
                    }
                }
            }
            search_pos += rel + 3;
            if scanned_candidates >= 24 {
                break;
            }
        }
        carry_len = valid.len().min(2);
        carry[..carry_len].copy_from_slice(&valid[valid.len() - carry_len..]);
        off += n;
    }
    None
}

fn check_jpeg_candidate_at_start(search_slice: &[u8]) -> Option<(Vec<u8>, usize)> {
    let end_rel = find_subslice(search_slice, b"endstream")
        .and_then(|es| rfind_subslice(&search_slice[..es], &[0xFF, 0xD9]).map(|eoi| eoi + 2))
        .or_else(|| find_subslice(search_slice, &[0xFF, 0xD9]).map(|eoi| eoi + 2))?;
    if end_rel < 512 {
        return None;
    }
    let candidate = &search_slice[..end_rel];
    if let Ok(reader) = image::ImageReader::new(Cursor::new(candidate)).with_guessed_format()
        && let Ok((w, h)) = reader.into_dimensions()
        && w >= 120
        && h >= 160
    {
        return Some((candidate.to_vec(), end_rel));
    }
    None
}

fn extract_first_embedded_jpeg(data: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 0usize;
    let mut scanned = 0usize;
    while pos + 3 < data.len() && scanned < 24 {
        let Some(rel) = find_subslice(&data[pos..], &[0xFF, 0xD8, 0xFF]) else {
            break;
        };
        let start = pos + rel;
        scanned += 1;
        // Look for matching EOI (FF D9) or `endstream` within a 16 MiB window
        let max_end = (start + 16 * 1024 * 1024).min(data.len());
        let search_slice = &data[start..max_end];
        let end_rel = find_subslice(search_slice, b"endstream")
            .and_then(|es| rfind_subslice(&search_slice[..es], &[0xFF, 0xD9]).map(|eoi| eoi + 2))
            .or_else(|| find_subslice(search_slice, &[0xFF, 0xD9]).map(|eoi| eoi + 2));
        if let Some(len) = end_rel
            && len >= 512
        {
            let candidate = &data[start..start + len];
            if let Ok(reader) =
                image::ImageReader::new(Cursor::new(candidate)).with_guessed_format()
                && let Ok((w, h)) = reader.into_dimensions()
                && w >= 120
                && h >= 160
            {
                return Some(candidate.to_vec());
            }
            pos = start + len;
        } else {
            pos = start + 3;
        }
    }
    None
}

fn read_stream_range_into<'a>(
    index: &'a PdfFileIndex,
    file: Option<&mut File>,
    offset: u64,
    len: u64,
    max_bytes: usize,
    scratch: &'a mut Vec<u8>,
) -> Option<&'a [u8]> {
    let size = usize::try_from(len).ok()?;
    if size > max_bytes {
        return None;
    }
    if let Some(raw) = index.raw_bytes_slice() {
        return slice_pdf_stream_range(raw, offset, len);
    }
    let f = file?;
    scratch.resize(size, 0);
    let n = (f, index.file_len()).read_at(offset, scratch).ok()?;
    if n < size {
        return None;
    }
    Some(scratch.as_slice())
}

#[derive(Clone, Copy, Debug, Default)]
struct PdfFontStyle {
    is_bold: bool,
    is_italic: bool,
}

#[derive(Clone, Debug)]
struct PdfTextSpan {
    x: f64,
    y: f64,
    end_x: f64,
    font_size: f64,
    is_bold: bool,
    is_italic: bool,
    text: String,
}

#[derive(Clone, Debug)]
struct PdfPlacedImage {
    xobj_name: String,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

#[derive(Clone, Debug)]
struct PdfVisualLine {
    x: f64,
    y: f64,
    font_size: f64,
    is_bold: bool,
    is_italic: bool,
    text: String,
    column: u8,
}

#[derive(Clone, Debug)]
struct PdfExtractedFigure {
    y_top: f64,
    y_bottom: f64,
    jpeg_bytes: Vec<u8>,
}

#[derive(Clone, Debug, Default)]
struct PdfPageLayout {
    height_pt: f64,
    lines: Vec<PdfVisualLine>,
    figures: Vec<PdfExtractedFigure>,
}

#[derive(Clone, Debug)]
enum PdfBlock {
    Heading {
        level: u8,
        text: String,
    },
    Paragraph {
        text: String,
        indented: bool,
        is_italic_only: bool,
    },
    Caption {
        text: String,
    },
    Figure {
        href: String,
        alt: String,
        caption: Option<String>,
    },
}

#[inline]
fn mul_pdf_matrix(m1: [f64; 6], m2: [f64; 6]) -> [f64; 6] {
    [
        m1[0] * m2[0] + m1[1] * m2[2],
        m1[0] * m2[1] + m1[1] * m2[3],
        m1[2] * m2[0] + m1[3] * m2[2],
        m1[2] * m2[1] + m1[3] * m2[3],
        m1[4] * m2[0] + m1[5] * m2[2] + m2[4],
        m1[4] * m2[1] + m1[5] * m2[3] + m2[5],
    ]
}

#[inline]
fn transform_point_to_upright(x: f64, y: f64, page_box: [f64; 4], rotation: i32) -> (f64, f64) {
    let bx0 = page_box[0].min(page_box[2]);
    let by0 = page_box[1].min(page_box[3]);
    let rw = (page_box[2] - page_box[0]).abs().max(1.0);
    let rh = (page_box[3] - page_box[1]).abs().max(1.0);
    let lx = x - bx0;
    let ly = y - by0;
    match rotation.rem_euclid(360) {
        90 => (ly, rw - lx),
        180 => (rw - lx, rh - ly),
        270 => (rh - ly, lx),
        _ => (lx, ly),
    }
}

fn classify_pdf_basefont(basefont: &str) -> PdfFontStyle {
    let lower = basefont.to_ascii_lowercase();
    let is_bold = lower.contains("bold")
        || lower.contains("black")
        || lower.contains("heavy")
        || lower.contains("demi")
        || lower.contains("medi")
        || lower.contains("semi")
        || lower.contains("cmbx")
        || lower.contains("cmmib")
        || lower.contains("sfbx")
        || lower.ends_with("-b")
        || lower.ends_with(",b");
    let is_italic = lower.contains("italic")
        || lower.contains("oblique")
        || lower.contains("slant")
        || lower.contains("cmti")
        || lower.contains("cmsl")
        || lower.contains("sfti");
    PdfFontStyle { is_bold, is_italic }
}

fn parse_page_resources_fonts_and_xobjects(
    reader: &mut PdfFileIndexReader<'_>,
    page_dict: &str,
    inherited_resources: Option<&str>,
) -> (HashMap<String, PdfFontStyle>, HashMap<String, u32>) {
    let mut fonts: HashMap<String, PdfFontStyle> = HashMap::new();
    let mut xobjects: HashMap<String, u32> = HashMap::new();

    let res_raw = pdf_dict_get(page_dict, "/Resources").or(inherited_resources);
    let Some(res_raw) = res_raw else {
        return (fonts, xobjects);
    };
    let res_dict = resolve_pdf_value_cow(res_raw, reader);

    if let Some(font_raw) = pdf_dict_get(res_dict.as_ref(), "/Font") {
        let font_dict = resolve_pdf_value_cow(font_raw, reader);
        for (fkey, fval) in PdfDictIter::new(font_dict.as_ref()) {
            let fobj = resolve_pdf_value_cow(fval, reader);
            let style = pdf_dict_get(fobj.as_ref(), "/BaseFont")
                .map(classify_pdf_basefont)
                .unwrap_or_default();
            fonts.insert(fkey.to_owned(), style);
        }
    }

    if let Some(xobj_raw) = pdf_dict_get(res_dict.as_ref(), "/XObject") {
        let xobj_dict = resolve_pdf_value_cow(xobj_raw, reader);
        for (xkey, xval) in PdfDictIter::new(xobj_dict.as_ref()) {
            if let Some(obj_num) =
                parse_exact_indirect_ref(xval).or_else(|| parse_first_indirect_ref(xval))
            {
                xobjects.insert(xkey.to_owned(), obj_num);
            }
        }
    }

    (fonts, xobjects)
}

fn jpeg_sof_component_count(data: &[u8]) -> Option<u8> {
    if data.len() < 16 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 3 < data.len() {
        while i < data.len() && data[i] != 0xFF {
            i += 1;
        }
        while i < data.len() && data[i] == 0xFF {
            i += 1;
        }
        if i >= data.len() {
            break;
        }
        let marker = data[i];
        i += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if matches!(marker, 0x01 | 0xD0..=0xD8) {
            continue;
        }
        if i + 2 > data.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > data.len() {
            break;
        }
        if matches!(
            marker,
            0xC0 | 0xC1
                | 0xC2
                | 0xC3
                | 0xC5
                | 0xC6
                | 0xC7
                | 0xC9
                | 0xCA
                | 0xCB
                | 0xCD
                | 0xCE
                | 0xCF
        ) && seg_len >= 8
        {
            return Some(data[i + 7]);
        }
        i += seg_len;
    }
    None
}

fn parse_pdf_image_colorspace_components(
    dict: &str,
    index: &PdfFileIndex,
    file: &mut Option<&mut File>,
) -> Option<usize> {
    let cs_raw = pdf_dict_get(dict, "/ColorSpace")?;
    let mut reader = index.reader(file.as_deref_mut());
    let cs = resolve_pdf_value_cow(cs_raw, &mut reader);
    let trimmed = cs.trim();
    if trimmed.contains("/DeviceRGB") || trimmed == "/RGB" || trimmed.contains("/CalRGB") {
        return Some(3);
    }
    if trimmed.contains("/DeviceGray") || trimmed == "/G" || trimmed.contains("/CalGray") {
        return Some(1);
    }
    if trimmed.contains("/ICCBased")
        && let Some(icc_num) = parse_first_indirect_ref(trimmed)
        && let Some(icc_obj) = reader.get_object(icc_num)
        && let Some(n) = extract_pdf_int(&icc_obj.dict, "/N")
        && matches!(n, 1 | 3)
    {
        return Some(n as usize);
    }
    None
}

fn extract_page_figures(
    index: &PdfFileIndex,
    file: &mut Option<&mut File>,
    xobjects: &HashMap<String, u32>,
    placed: &[PdfPlacedImage],
    page_w: f64,
    page_h: f64,
    raw_buf: &mut Vec<u8>,
) -> Vec<PdfExtractedFigure> {
    if placed.is_empty() || xobjects.is_empty() {
        return Vec::new();
    }
    let page_area = (page_w * page_h).max(1.0);
    let mut figures: Vec<PdfExtractedFigure> = Vec::new();
    let mut seen: HashSet<(u32, i32)> = HashSet::new();

    for draw in placed {
        let w_pt = (draw.x1 - draw.x0).abs();
        let h_pt = (draw.y1 - draw.y0).abs();
        let area_ratio = (w_pt * h_pt) / page_area;
        // Skip tiny icons/rules (< 2% page area) and full-page scan backgrounds (> 65% page area).
        if w_pt < 36.0 || h_pt < 36.0 || !(0.02..=0.65).contains(&area_ratio) {
            continue;
        }
        let Some(&obj_num) = xobjects.get(&draw.xobj_name) else {
            continue;
        };
        let y_top = draw.y0.max(draw.y1);
        let y_bottom = draw.y0.min(draw.y1);
        if !seen.insert((obj_num, y_bottom.round() as i32)) {
            continue;
        }

        let Some(img_obj) = index.get_object_with_file(obj_num, file.as_deref_mut()) else {
            continue;
        };
        if !has_pdf_name_value(&img_obj.dict, "/Subtype", "/Image") {
            continue;
        }
        if pdf_dict_get(&img_obj.dict, "/ImageMask")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
        {
            continue;
        }
        let Some(w_i64) = extract_pdf_int(&img_obj.dict, "/Width") else {
            continue;
        };
        let Some(h_i64) = extract_pdf_int(&img_obj.dict, "/Height") else {
            continue;
        };
        if !(64..=8192).contains(&w_i64) || !(64..=8192).contains(&h_i64) {
            continue;
        }
        let w_px = w_i64 as u32;
        let h_px = h_i64 as u32;

        let Some((offset, len)) = img_obj.stream_range else {
            continue;
        };
        let Some(stream_bytes) = read_stream_range_into(
            index,
            file.as_deref_mut(),
            offset,
            len,
            16 * 1024 * 1024,
            raw_buf,
        ) else {
            continue;
        };
        // Copy stream bytes out so `raw_buf` can be reused and `file` borrow is released.
        let owned_stream = stream_bytes.to_vec();

        let filter_raw = pdf_dict_get(&img_obj.dict, "/Filter").unwrap_or("");
        let has_dct = filter_raw.contains("/DCTDecode") || filter_raw.contains("/DCT");
        let has_flate = filter_raw.contains("/FlateDecode")
            || filter_raw.contains("/Fl ")
            || filter_raw.ends_with("/Fl")
            || filter_raw.contains("/Fl]")
            || filter_raw.contains("/Fl/");

        let jpeg_opt: Option<(Vec<u8>, u32, u32)> = if has_dct {
            let candidate_cow: Cow<'_, [u8]> = if has_flate {
                match decode_flate_bytes(&owned_stream, 16 * 1024 * 1024) {
                    Some(v) if !v.is_empty() => Cow::Owned(v),
                    _ => continue,
                }
            } else {
                Cow::Borrowed(&owned_stream)
            };
            let candidate = candidate_cow.as_ref();
            let Some(soi) = find_subslice(candidate, &[0xFF, 0xD8]) else {
                continue;
            };
            let trimmed = if let Some(eoi) = rfind_subslice(&candidate[soi..], &[0xFF, 0xD9]) {
                &candidate[soi..soi + eoi + 2]
            } else {
                &candidate[soi..]
            };
            let comps = jpeg_sof_component_count(trimmed);
            if matches!(comps, Some(1 | 3))
                && crate::engine::images::is_baseline_jpeg(trimmed)
                && let Ok(reader) =
                    image::ImageReader::new(Cursor::new(trimmed)).with_guessed_format()
                && let Ok((dw, dh)) = reader.into_dimensions()
                && dw >= 64
                && dh >= 64
            {
                Some((trimmed.to_vec(), dw, dh))
            } else if let Ok(rgb) = crate::engine::images::decode_cover_to_rgb(trimmed)
                && let Ok(encoded) = encode_opaque_jpeg_rgb(&rgb, 88)
            {
                Some((encoded, rgb.width(), rgb.height()))
            } else {
                None
            }
        } else if has_flate || filter_raw.trim().is_empty() {
            let Some(comps) = parse_pdf_image_colorspace_components(&img_obj.dict, index, file)
            else {
                continue;
            };
            let bpc = extract_pdf_int(&img_obj.dict, "/BitsPerComponent")
                .unwrap_or(8)
                .clamp(1, 16) as usize;
            if !matches!(bpc, 1 | 8) || (bpc == 1 && comps != 1) {
                continue;
            }
            let mut decoded = if has_flate {
                let Some(v) = decode_flate_bytes(&owned_stream, 32 * 1024 * 1024) else {
                    continue;
                };
                v
            } else {
                owned_stream
            };
            if let Some(dp_raw) = pdf_dict_get(&img_obj.dict, "/DecodeParms") {
                let dp = {
                    let mut reader = index.reader(file.as_deref_mut());
                    resolve_pdf_value_cow(dp_raw, &mut reader).into_owned()
                };
                let predictor = extract_pdf_int(&dp, "/Predictor").unwrap_or(1) as u32;
                if predictor > 1 {
                    let p_colors = extract_pdf_int(&dp, "/Colors").unwrap_or(comps as i64) as usize;
                    let p_bpc =
                        extract_pdf_int(&dp, "/BitsPerComponent").unwrap_or(bpc as i64) as usize;
                    let p_cols = extract_pdf_int(&dp, "/Columns").unwrap_or(w_i64) as usize;
                    if apply_pdf_predictor_in_place(
                        &mut decoded,
                        predictor,
                        p_cols,
                        p_colors,
                        p_bpc,
                    )
                    .is_err()
                    {
                        continue;
                    }
                }
            }
            let invert_gray = pdf_dict_get(&img_obj.dict, "/Decode")
                .is_some_and(|d| d.trim().starts_with("[1") || d.trim().starts_with("[ 1"));
            let pixel_count = (w_px as usize).saturating_mul(h_px as usize);
            let rgb_bytes = if comps == 3 && bpc == 8 {
                let need = pixel_count.saturating_mul(3);
                if decoded.len() < need {
                    continue;
                }
                decoded.truncate(need);
                decoded
            } else if comps == 1 && bpc == 8 {
                if decoded.len() < pixel_count {
                    continue;
                }
                let mut rgb = Vec::with_capacity(pixel_count * 3);
                for &g in &decoded[..pixel_count] {
                    let v = if invert_gray { 255 - g } else { g };
                    rgb.extend_from_slice(&[v, v, v]);
                }
                rgb
            } else {
                // 1-bit grayscale
                let row_bytes = (w_px as usize).div_ceil(8);
                if decoded.len() < row_bytes.saturating_mul(h_px as usize) {
                    continue;
                }
                let mut rgb = Vec::with_capacity(pixel_count * 3);
                for row in 0..h_px as usize {
                    let row_slice = &decoded[row * row_bytes..(row + 1) * row_bytes];
                    for x in 0..w_px as usize {
                        let bit = (row_slice[x / 8] >> (7 - (x % 8))) & 1;
                        let is_white = if invert_gray { bit == 0 } else { bit != 0 };
                        let v = if is_white { 255u8 } else { 0u8 };
                        rgb.extend_from_slice(&[v, v, v]);
                    }
                }
                rgb
            };
            if let Some(rgb_img) = RgbImage::from_raw(w_px, h_px, rgb_bytes)
                && let Ok(encoded) = encode_opaque_jpeg_rgb(&rgb_img, 88)
            {
                Some((encoded, w_px, h_px))
            } else {
                None
            }
        } else {
            None
        };

        if let Some((jpeg_bytes, _width_px, _height_px)) = jpeg_opt {
            figures.push(PdfExtractedFigure {
                y_top,
                y_bottom,
                jpeg_bytes,
            });
        }
    }

    figures.sort_by(|a, b| b.y_top.total_cmp(&a.y_top));
    figures
}

fn extract_single_page_layout(
    index: &PdfFileIndex,
    node: &PdfPageNodeInfo,
    mut file: Option<&mut File>,
    raw_buf: &mut Vec<u8>,
) -> PdfPageLayout {
    let raw_w = (node.page_box[2] - node.page_box[0]).abs().max(1.0);
    let raw_h = (node.page_box[3] - node.page_box[1]).abs().max(1.0);
    let (width_pt, height_pt) = apply_rotation_dims(raw_w, raw_h, node.rotation);

    let (content_refs, font_styles, xobjects) = {
        let mut reader = index.reader(file.as_deref_mut());
        let Some(page_obj) = reader.get_object(node.obj_num) else {
            return PdfPageLayout {
                height_pt,
                ..Default::default()
            };
        };
        let crefs = parse_contents_refs_from_source(&page_obj.dict, &mut reader);
        let (fonts, xobjs) = parse_page_resources_fonts_and_xobjects(
            &mut reader,
            &page_obj.dict,
            node.resources_raw.as_deref(),
        );
        (crefs, fonts, xobjs)
    };

    // Concatenate decoded page content streams (PDF ISO 32000-1 §7.7.3.3 treats `/Contents` array
    // as one logical byte stream separated by whitespace).
    const MAX_COMBINED_STREAM: usize = 16 * 1024 * 1024;
    let mut combined: Vec<u8> = Vec::new();
    for cref in content_refs {
        if combined.len() >= MAX_COMBINED_STREAM {
            break;
        }
        if let Some(stream_obj) = index.get_object_with_file(cref, file.as_deref_mut())
            && let Some((offset, len)) = stream_obj.stream_range
            && let Some(stream_bytes) = read_stream_range_into(
                index,
                file.as_deref_mut(),
                offset,
                len,
                MAX_COMBINED_STREAM,
                raw_buf,
            )
        {
            let decoded = decode_pdf_stream(&stream_obj.dict, stream_bytes);
            if !combined.is_empty() {
                combined.push(b'\n');
            }
            let avail = MAX_COMBINED_STREAM.saturating_sub(combined.len());
            let take = decoded.len().min(avail);
            combined.extend_from_slice(&decoded[..take]);
        }
    }

    if combined.is_empty() {
        return PdfPageLayout {
            height_pt,
            ..Default::default()
        };
    }

    let (spans, placed_images) = extract_positioned_items_from_pdf_stream(
        &combined,
        node.page_box,
        node.rotation,
        &font_styles,
    );
    let lines = build_visual_lines(spans, width_pt, height_pt);
    let figures = extract_page_figures(
        index,
        &mut file,
        &xobjects,
        &placed_images,
        width_pt,
        height_pt,
        raw_buf,
    );

    PdfPageLayout {
        height_pt,
        lines,
        figures,
    }
}

fn group_spans_into_lines(mut spans: Vec<PdfTextSpan>, column: u8) -> Vec<PdfVisualLine> {
    if spans.is_empty() {
        return Vec::new();
    }
    // Sort top-to-bottom (`y` descending), then left-to-right (`x` ascending).
    spans.sort_by(|a, b| b.y.total_cmp(&a.y).then_with(|| a.x.total_cmp(&b.x)));

    let mut groups: Vec<Vec<PdfTextSpan>> = Vec::new();
    let mut group_ys: Vec<(f64, f64)> = Vec::new(); // (anchor_y, max_fs)
    for span in spans {
        let mut matched_idx: Option<usize> = None;
        for idx in (0..groups.len()).rev() {
            let (gy, gfs) = group_ys[idx];
            let tol = 0.35 * gfs.max(span.font_size);
            if (span.y - gy).abs() <= tol {
                matched_idx = Some(idx);
                break;
            }
            if gy - span.y > 4.0 * gfs.max(span.font_size) {
                break;
            }
        }
        if let Some(idx) = matched_idx {
            let (gy, gfs) = &mut group_ys[idx];
            *gfs = gfs.max(span.font_size);
            let n = groups[idx].len() as f64;
            *gy = (*gy * n + span.y) / (n + 1.0);
            groups[idx].push(span);
        } else {
            group_ys.push((span.y, span.font_size));
            groups.push(vec![span]);
        }
    }

    let mut lines: Vec<PdfVisualLine> = Vec::with_capacity(groups.len());
    for (mut grp, (anchor_y, _)) in groups.into_iter().zip(group_ys) {
        grp.sort_by(|a, b| a.x.total_cmp(&b.x));
        let mut text = String::new();
        let mut prev_end_x = 0.0_f64;
        let mut prev_fs = 11.0_f64;
        let mut total_chars = 0usize;
        let mut bold_chars = 0usize;
        let mut italic_chars = 0usize;
        let mut weighted_fs = 0.0_f64;
        let mut min_x = f64::INFINITY;

        for (si, sp) in grp.into_iter().enumerate() {
            let trimmed_start = sp.text.trim_start_matches(['\r', '\n']);
            let trimmed_end = trimmed_start.trim_end_matches(['\r', '\n']);
            if trimmed_end.is_empty() {
                continue;
            }
            if si > 0 && !text.is_empty() {
                let gap = sp.x - prev_end_x;
                let fs_ref = prev_fs.min(sp.font_size).max(4.0);
                let space_thresh = 0.20 * fs_ref;
                if gap > space_thresh
                    && !text.ends_with(char::is_whitespace)
                    && !trimmed_end.starts_with(char::is_whitespace)
                {
                    text.push(' ');
                    text.push_str(trimmed_end);
                } else if text.ends_with(char::is_whitespace)
                    && trimmed_end.starts_with(char::is_whitespace)
                {
                    text.push_str(trimmed_end.trim_start());
                } else {
                    text.push_str(trimmed_end);
                }
            } else {
                text.push_str(trimmed_end);
            }
            let non_ws = trimmed_end.chars().filter(|c| !c.is_whitespace()).count();
            total_chars += non_ws;
            if sp.is_bold {
                bold_chars += non_ws;
            }
            if sp.is_italic {
                italic_chars += non_ws;
            }
            weighted_fs += sp.font_size * (non_ws.max(1) as f64);
            min_x = min_x.min(sp.x);
            prev_end_x = sp.end_x;
            prev_fs = sp.font_size;
        }

        let cleaned: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if cleaned.is_empty() {
            continue;
        }
        let avg_fs = if total_chars > 0 {
            weighted_fs / (total_chars as f64)
        } else {
            prev_fs
        };
        lines.push(PdfVisualLine {
            x: if min_x.is_finite() { min_x } else { 0.0 },
            y: anchor_y,
            font_size: avg_fs,
            is_bold: total_chars > 0 && bold_chars * 2 >= total_chars,
            is_italic: total_chars > 0 && italic_chars * 2 >= total_chars,
            text: cleaned,
            column,
        });
    }

    lines.sort_by(|a, b| b.y.total_cmp(&a.y).then_with(|| a.x.total_cmp(&b.x)));
    lines
}

fn build_visual_lines(spans: Vec<PdfTextSpan>, page_w: f64, page_h: f64) -> Vec<PdfVisualLine> {
    if spans.is_empty() {
        return Vec::new();
    }

    // Detect clean two-column academic page layout by testing candidate vertical gutters
    // in the central 42%..58% band of the page.
    let top_band = page_h * 0.88;
    let bot_band = page_h * 0.12;
    let mut best_gutter: Option<(f64, usize)> = None;
    for step in 0..=16 {
        let mid = page_w * (0.42 + (step as f64) * 0.01);
        let mut left_cnt = 0usize;
        let mut right_cnt = 0usize;
        let mut crossing_cnt = 0usize;
        for sp in &spans {
            if sp.y >= top_band || sp.y <= bot_band {
                continue;
            }
            let w = (sp.end_x - sp.x).max(0.0);
            if w > page_w * 0.56 {
                continue;
            }
            if sp.end_x <= mid + 4.0 {
                left_cnt += 1;
            } else if sp.x >= mid - 4.0 {
                right_cnt += 1;
            } else {
                crossing_cnt += 1;
            }
        }
        let body_total = left_cnt + right_cnt + crossing_cnt;
        if left_cnt >= 5
            && right_cnt >= 5
            && body_total >= 10
            && crossing_cnt * 100 <= body_total * 12
            && best_gutter.is_none_or(|(_, prev_cross)| crossing_cnt < prev_cross)
        {
            best_gutter = Some((mid, crossing_cnt));
        }
    }

    if let Some((mid, _)) = best_gutter {
        let mut top_spans = Vec::new();
        let mut left_spans = Vec::new();
        let mut right_spans = Vec::new();
        let mut bot_spans = Vec::new();

        // Find the vertical range of the two-column body region.
        let mut col_top_y = f64::NEG_INFINITY;
        let mut col_bot_y = f64::INFINITY;
        for sp in &spans {
            if sp.y >= top_band || sp.y <= bot_band {
                continue;
            }
            let w = (sp.end_x - sp.x).max(0.0);
            if w <= page_w * 0.52 && (sp.end_x <= mid + 4.0 || sp.x >= mid - 4.0) {
                col_top_y = col_top_y.max(sp.y);
                col_bot_y = col_bot_y.min(sp.y);
            }
        }

        for sp in spans {
            let crosses = sp.x < mid - 4.0 && sp.end_x > mid + 4.0;
            if sp.y > col_top_y + 4.0 || (crosses && sp.y >= (col_top_y + col_bot_y) * 0.5) {
                top_spans.push(sp);
            } else if sp.y < col_bot_y - 4.0 || crosses {
                bot_spans.push(sp);
            } else if sp.x < mid {
                left_spans.push(sp);
            } else {
                right_spans.push(sp);
            }
        }

        let mut lines = group_spans_into_lines(top_spans, 0);
        lines.extend(group_spans_into_lines(left_spans, 0));
        lines.extend(group_spans_into_lines(right_spans, 1));
        lines.extend(group_spans_into_lines(bot_spans, 0));
        return lines;
    }

    group_spans_into_lines(spans, 0)
}

fn normalize_margin_signature(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphabetic())
        .flat_map(char::to_lowercase)
        .collect()
}

fn is_roman_numeral_token(s: &str) -> bool {
    if s.is_empty() || s.len() > 7 {
        return false;
    }
    s.bytes().all(|b| {
        matches!(
            b.to_ascii_lowercase(),
            b'i' | b'v' | b'x' | b'l' | b'c' | b'd' | b'm'
        )
    })
}

fn is_folio_line(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 28 {
        return false;
    }
    let stripped = trimmed
        .trim_matches(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '-' | '–' | '—' | '•' | '·' | '|' | '[' | ']' | '(' | ')' | '/' | '.' | '*'
                )
        })
        .trim();
    if stripped.is_empty() {
        return false;
    }
    if stripped.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if is_roman_numeral_token(stripped) {
        return true;
    }
    let lower = stripped.to_ascii_lowercase();
    for prefix in ["page ", "p. ", "pp. ", "pg. ", "p "] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let r = rest.trim();
            if r.bytes().all(|b| b.is_ascii_digit()) || is_roman_numeral_token(r) {
                return true;
            }
            if let Some((a, b)) = r.split_once(" of ").or_else(|| r.split_once('/'))
                && !a.trim().is_empty()
                && !b.trim().is_empty()
                && a.trim().bytes().all(|c| c.is_ascii_digit())
                && b.trim().bytes().all(|c| c.is_ascii_digit())
            {
                return true;
            }
        }
    }
    if let Some((a, b)) = lower
        .split_once(" / ")
        .or_else(|| lower.split_once('/'))
        .or_else(|| lower.split_once(" of "))
        && !a.trim().is_empty()
        && !b.trim().is_empty()
        && a.trim().bytes().all(|c| c.is_ascii_digit())
        && b.trim().bytes().all(|c| c.is_ascii_digit())
    {
        return true;
    }
    false
}

fn top_margin_indices(page: &PdfPageLayout) -> Vec<usize> {
    let min_y = page.height_pt * 0.88;
    let mut cands: Vec<(usize, f64)> = page
        .lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.y >= min_y)
        .map(|(idx, l)| (idx, l.y))
        .collect();
    cands.sort_by(|a, b| b.1.total_cmp(&a.1));
    cands.truncate(2);
    cands.into_iter().map(|(idx, _)| idx).collect()
}

fn bottom_margin_indices(page: &PdfPageLayout) -> Vec<usize> {
    let max_y = page.height_pt * 0.12;
    let mut cands: Vec<(usize, f64)> = page
        .lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.y <= max_y)
        .map(|(idx, l)| (idx, l.y))
        .collect();
    cands.sort_by(|a, b| a.1.total_cmp(&b.1));
    cands.truncate(2);
    cands.into_iter().map(|(idx, _)| idx).collect()
}

fn strip_running_headers_and_folios(pages: &mut [PdfPageLayout]) {
    let eligible_pages = pages.iter().filter(|p| p.lines.len() >= 3).count();
    let mut top_sig_pages: HashMap<String, usize> = HashMap::new();
    let mut bot_sig_pages: HashMap<String, usize> = HashMap::new();

    if eligible_pages >= 2 {
        for page in pages.iter() {
            if page.lines.len() < 3 {
                continue;
            }
            let mut seen_top: HashSet<String> = HashSet::new();
            for idx in top_margin_indices(page) {
                let sig = normalize_margin_signature(&page.lines[idx].text);
                if sig.len() >= 3 && seen_top.insert(sig.clone()) {
                    *top_sig_pages.entry(sig).or_insert(0) += 1;
                }
            }
            let mut seen_bot: HashSet<String> = HashSet::new();
            for idx in bottom_margin_indices(page) {
                let sig = normalize_margin_signature(&page.lines[idx].text);
                if sig.len() >= 3 && seen_bot.insert(sig.clone()) {
                    *bot_sig_pages.entry(sig).or_insert(0) += 1;
                }
            }
        }
    }

    let is_repeating = |count: usize| -> bool {
        if eligible_pages < 2 || count < 2 {
            return false;
        }
        if eligible_pages <= 4 {
            true
        } else {
            // 30% threshold catches both identical headers (100%) and alternating recto/verso (50%).
            count * 100 >= eligible_pages * 30
        }
    };

    for page in pages.iter_mut() {
        if page.lines.len() < 2 {
            continue;
        }
        let allow_repeating = page.lines.len() >= 3;
        let top_idxs: HashSet<usize> = top_margin_indices(page).into_iter().collect();
        let bot_idxs: HashSet<usize> = bottom_margin_indices(page).into_iter().collect();

        let mut keep = vec![true; page.lines.len()];
        for (idx, line) in page.lines.iter().enumerate() {
            let in_top = top_idxs.contains(&idx);
            let in_bot = bot_idxs.contains(&idx);
            if !in_top && !in_bot {
                continue;
            }
            if is_folio_line(&line.text) {
                keep[idx] = false;
                continue;
            }
            if allow_repeating {
                let sig = normalize_margin_signature(&line.text);
                if in_top && top_sig_pages.get(&sig).copied().is_some_and(is_repeating) {
                    keep[idx] = false;
                    continue;
                }
                if in_bot && bot_sig_pages.get(&sig).copied().is_some_and(is_repeating) {
                    keep[idx] = false;
                }
            }
        }

        // Never strip every line on a page.
        if keep.iter().any(|&k| k) {
            let mut idx = 0usize;
            page.lines.retain(|_| {
                let k = keep[idx];
                idx += 1;
                k
            });
        }
    }
}

fn compute_doc_typography_stats(pages: &[PdfPageLayout]) -> (f64, f64) {
    // Character-weighted median font size for body prose.
    let mut fs_buckets: Vec<(f64, usize)> = Vec::new();
    let mut total_weight = 0usize;
    for page in pages {
        for line in &page.lines {
            let w = line.text.chars().count().max(1);
            fs_buckets.push((line.font_size, w));
            total_weight += w;
        }
    }
    let body_fs = if fs_buckets.is_empty() {
        11.0
    } else {
        fs_buckets.sort_by(|a, b| a.0.total_cmp(&b.0));
        let half = total_weight / 2;
        let mut acc = 0usize;
        let mut med = fs_buckets[fs_buckets.len() / 2].0;
        for (fs, w) in fs_buckets {
            acc += w;
            if acc >= half {
                med = fs;
                break;
            }
        }
        med.clamp(6.0, 48.0)
    };

    // Median consecutive line baseline delta `dy` for body-sized lines in the same column.
    let mut dys: Vec<f64> = Vec::new();
    for page in pages {
        for pair in page.lines.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if a.column != b.column {
                continue;
            }
            if (a.font_size - body_fs).abs() > body_fs * 0.16
                || (b.font_size - body_fs).abs() > body_fs * 0.16
            {
                continue;
            }
            let dy = a.y - b.y;
            if dy > body_fs * 0.5 && dy < body_fs * 3.0 {
                dys.push(dy);
            }
        }
    }
    let median_dy = if dys.is_empty() {
        body_fs * 1.35
    } else {
        dys.sort_by(f64::total_cmp);
        dys[dys.len() / 2]
    };

    (body_fs, median_dy)
}

fn is_caption_line(text: &str) -> bool {
    let trimmed = text.trim();
    let lower = trimmed.to_ascii_lowercase();
    for prefix in [
        "figure ", "fig. ", "fig ", "table ", "tab. ", "plate ", "chart ", "diagram ", "listing ",
    ] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let r = rest.trim_start();
            if r.starts_with(|c: char| c.is_ascii_digit()) {
                return true;
            }
        }
    }
    lower.starts_with("figure:") || lower.starts_with("table:")
}

fn numbered_heading_level(text: &str) -> Option<u8> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().count() >= 110 {
        return None;
    }
    if trimmed.ends_with('.') || trimmed.ends_with(',') || trimmed.ends_with(';') {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    let mut parts = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i - start > 3 {
            return None;
        }
        parts += 1;
        if i < bytes.len() && bytes[i] == b'.' {
            i += 1;
        } else {
            break;
        }
    }
    if parts >= 2 && i < bytes.len() && bytes[i].is_ascii_whitespace() {
        let rest = trimmed[i..].trim_start();
        if rest.chars().next().is_some_and(char::is_uppercase) && rest.len() >= 3 {
            return Some(if parts >= 3 { 3 } else { 2 });
        }
    }
    let lower = trimmed.to_ascii_lowercase();
    for kw in ["chapter ", "section ", "part ", "appendix "] {
        if let Some(rest) = lower.strip_prefix(kw) {
            let r = rest.trim_start();
            if r.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) {
                return Some(2);
            }
        }
    }
    None
}

fn classify_heading_level(
    line: &PdfVisualLine,
    gap_above: Option<f64>,
    body_fs: f64,
    median_dy: f64,
) -> Option<u8> {
    let trimmed = line.text.trim();
    let char_len = trimmed.chars().count();
    if !(2..=120).contains(&char_len) || is_caption_line(trimmed) {
        return None;
    }
    let ends_sentence_like =
        trimmed.ends_with('.') || trimmed.ends_with(',') || trimmed.ends_with(';');
    if trimmed.starts_with('[') || trimmed.starts_with('•') {
        return None;
    }

    if line.font_size >= body_fs * 1.16 && !ends_sentence_like {
        if line.font_size >= body_fs * 1.45 {
            return Some(1);
        }
        if let Some(lvl) = numbered_heading_level(trimmed) {
            return Some(lvl);
        }
        return Some(2);
    }

    if let Some(lvl) = numbered_heading_level(trimmed)
        && (line.is_bold || gap_above.is_none_or(|g| g > median_dy * 1.15))
    {
        return Some(lvl);
    }

    if line.is_bold
        && char_len < 90
        && !ends_sentence_like
        && !trimmed.ends_with(':')
        && gap_above.is_none_or(|g| g > median_dy * 1.35)
    {
        return Some(2);
    }

    None
}

fn ends_with_terminal_punctuation(text: &str) -> bool {
    let trimmed = text.trim_end();
    if trimmed.is_empty() {
        return false;
    }
    let stripped = trimmed.trim_end_matches(['"', '\'', '”', '’', ')', ']']);
    stripped.ends_with(['.', '!', '?', ':', '…'])
}

fn starts_list_or_ref_marker(text: &str) -> bool {
    let trimmed = text.trim_start();
    if trimmed.starts_with(['•', '◦', '▪', '‣', '–', '—']) {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix('[')
        && let Some(close) = rest.find(']')
        && (1..=4).contains(&close)
        && rest[..close].bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    false
}

fn join_wrapped_lines(acc: &mut String, next: &str) {
    let next_trimmed = next.trim();
    if next_trimmed.is_empty() {
        return;
    }
    if acc.is_empty() {
        acc.push_str(next_trimmed);
        return;
    }
    // Strip Unicode soft hyphen unconditionally when joining lines.
    if acc.ends_with('\u{00AD}') {
        acc.pop();
        acc.push_str(next_trimmed);
        return;
    }
    // Dehyphenate ASCII line-wrap hyphens (`col-` + `umn` -> `column`, `occu-` + `pying` -> `occupying`).
    if acc.ends_with('-') && !acc.ends_with("--") {
        let before = acc[..acc.len() - 1].chars().next_back();
        let next_first = next_trimmed.chars().next();
        if before.is_some_and(|c| c.is_ascii_alphabetic())
            && next_first.is_some_and(|c| c.is_ascii_lowercase())
        {
            acc.pop();
            acc.push_str(next_trimmed);
            return;
        }
    }
    if !acc.ends_with(char::is_whitespace) {
        acc.push(' ');
    }
    acc.push_str(next_trimmed);
}

fn continues_across_page_boundary(prev_text: &str, next_text: &str) -> bool {
    let prev = prev_text.trim_end();
    let next = next_text.trim_start();
    if prev.is_empty() || next.is_empty() {
        return false;
    }
    if ends_with_terminal_punctuation(prev) {
        return false;
    }
    if starts_list_or_ref_marker(next) {
        return false;
    }
    if prev.ends_with('-') || prev.ends_with('\u{00AD}') {
        return next.chars().next().is_some_and(char::is_lowercase);
    }
    next.chars()
        .next()
        .is_some_and(|c| c.is_lowercase() || matches!(c, ',' | ';' | ')' | ']'))
}

fn normalize_heading_cmp(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.chars() {
        if ch == '&' {
            if !prev_space {
                out.push(' ');
            }
            out.push_str("and");
            prev_space = false;
        } else if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_owned()
}

fn headings_match_for_dedup(outline_title: &str, page_heading: &str) -> bool {
    let norm_out = normalize_heading_cmp(outline_title);
    let norm_page = normalize_heading_cmp(page_heading);
    if norm_out.is_empty() || norm_page.is_empty() {
        return false;
    }
    norm_page == norm_out || norm_page.starts_with(&norm_out) || norm_out.starts_with(&norm_page)
}

fn reconstruct_page_blocks(
    page: &PdfPageLayout,
    page_idx: usize,
    body_fs: f64,
    median_dy: f64,
    book_images: &mut Vec<NormalizedImage>,
) -> Vec<PdfBlock> {
    // Per-column body left margin (25th percentile) and normal line char length (75th percentile).
    let mut col_stats: HashMap<u8, (f64, f64)> = HashMap::new();
    for col in [0u8, 1u8] {
        let mut xs: Vec<f64> = Vec::new();
        let mut lens: Vec<usize> = Vec::new();
        for l in &page.lines {
            if l.column == col && (l.font_size - body_fs).abs() <= body_fs * 0.16 {
                xs.push(l.x);
                lens.push(l.text.chars().count());
            }
        }
        if !xs.is_empty() {
            xs.sort_by(f64::total_cmp);
            lens.sort_unstable();
            let left_margin = xs[xs.len() / 4];
            let normal_len = lens[(lens.len() * 3) / 4] as f64;
            col_stats.insert(col, (left_margin, normal_len));
        }
    }

    // Register extracted figures as book images and keep them sorted by y_bottom descending.
    let mut pending_figs: Vec<(f64, f64, String)> = Vec::with_capacity(page.figures.len());
    for (fig_idx, fig) in page.figures.iter().enumerate() {
        let href = format!("images/pdf_fig_{page_idx}_{fig_idx}.jpg");
        book_images.push(NormalizedImage {
            href: href.clone(),
            mime: "image/jpeg".into(),
            bytes: fig.jpeg_bytes.clone(),
        });
        pending_figs.push((fig.y_top, fig.y_bottom, href));
    }
    pending_figs.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut next_fig = 0usize;

    let mut raw_blocks: Vec<PdfBlock> = Vec::new();
    let mut prev_line: Option<&PdfVisualLine> = None;

    for line in &page.lines {
        // Insert any extracted figures positioned above this text line.
        let mut inserted_fig_before = false;
        while next_fig < pending_figs.len() && pending_figs[next_fig].1 >= line.y - 4.0 {
            let href = pending_figs[next_fig].2.clone();
            raw_blocks.push(PdfBlock::Figure {
                href,
                alt: "Figure".into(),
                caption: None,
            });
            next_fig += 1;
            inserted_fig_before = true;
        }

        let gap_above = prev_line
            .filter(|p| p.column == line.column && !inserted_fig_before)
            .map(|p| p.y - line.y);

        // 1. Caption line (`Figure N:`, `Table N:`, etc.) — never merge into surrounding prose.
        if is_caption_line(&line.text) {
            raw_blocks.push(PdfBlock::Caption {
                text: line.text.clone(),
            });
            prev_line = Some(line);
            continue;
        }

        // Check if this line continues an immediately preceding Caption (same smaller/italic style & tight dy).
        if let Some(PdfBlock::Caption { text: cap_text }) = raw_blocks.last_mut()
            && let Some(prev) = prev_line
            && !inserted_fig_before
            && prev.column == line.column
            && let Some(dy) = gap_above
            && dy > 0.0
            && dy <= median_dy * 1.25
            && (line.font_size - prev.font_size).abs() <= 0.8
            && line.font_size < body_fs * 0.96
        {
            join_wrapped_lines(cap_text, &line.text);
            prev_line = Some(line);
            continue;
        }

        // 2. Heading classification (`<h1>`, `<h2>`, `<h3>`).
        if let Some(level) = classify_heading_level(line, gap_above, body_fs, median_dy) {
            // Merge wrapped multi-line heading when consecutive lines share same heading style & tight dy.
            if let Some(PdfBlock::Heading {
                level: prev_lvl,
                text: prev_h,
            }) = raw_blocks.last_mut()
                && *prev_lvl == level
                && let Some(prev) = prev_line
                && !inserted_fig_before
                && prev.column == line.column
                && (prev.font_size - line.font_size).abs() <= 0.8
                && let Some(dy) = gap_above
                && dy > 0.0
                && dy <= line.font_size * 1.45
            {
                join_wrapped_lines(prev_h, &line.text);
                prev_line = Some(line);
                continue;
            }
            raw_blocks.push(PdfBlock::Heading {
                level,
                text: line.text.clone(),
            });
            prev_line = Some(line);
            continue;
        }

        // 3. Body prose line: decide whether to merge with preceding Paragraph or start a new one.
        let (left_margin, normal_len) = col_stats
            .get(&line.column)
            .copied()
            .unwrap_or((line.x, 70.0));
        let indented = line.x > left_margin + body_fs * 0.75;

        let mut should_break = true;
        if let Some(PdfBlock::Paragraph {
            text: cur_para,
            is_italic_only,
            ..
        }) = raw_blocks.last_mut()
            && let Some(prev) = prev_line
            && !inserted_fig_before
        {
            let same_col = prev.column == line.column;
            if same_col {
                let dy = prev.y - line.y;
                let gap_break = dy > median_dy * 1.38 || dy < -body_fs * 0.5;
                let fs_break = (line.font_size - prev.font_size).abs() > body_fs * 0.12;
                let prev_len = prev.text.chars().count() as f64;
                let short_sentence_break = normal_len >= 35.0
                    && prev_len < normal_len * 0.72
                    && ends_with_terminal_punctuation(&prev.text);
                let list_break = starts_list_or_ref_marker(&line.text)
                    && (ends_with_terminal_punctuation(&prev.text)
                        || (normal_len >= 35.0 && prev_len < normal_len * 0.85));
                // Treat an indent as a paragraph break only when the line is not just centered caption/byline
                // and previous line was body prose.
                let indent_break = indented;

                if !gap_break && !fs_break && !short_sentence_break && !indent_break && !list_break
                {
                    join_wrapped_lines(cur_para, &line.text);
                    if !line.is_italic {
                        *is_italic_only = false;
                    }
                    should_break = false;
                }
            } else if !indented && continues_across_page_boundary(cur_para, &line.text) {
                // Seamless column-0 -> column-1 mid-sentence continuation.
                join_wrapped_lines(cur_para, &line.text);
                if !line.is_italic {
                    *is_italic_only = false;
                }
                should_break = false;
            }
        }

        if should_break {
            raw_blocks.push(PdfBlock::Paragraph {
                text: line.text.clone(),
                indented,
                is_italic_only: line.is_italic,
            });
        }
        prev_line = Some(line);
    }

    // Flush any remaining figures below the last text line on the page.
    while next_fig < pending_figs.len() {
        let href = pending_figs[next_fig].2.clone();
        raw_blocks.push(PdfBlock::Figure {
            href,
            alt: "Figure".into(),
            caption: None,
        });
        next_fig += 1;
    }

    // Pair adjacent Figure + Caption blocks into a single semantic `<figure><img/><figcaption/></figure>`.
    let mut blocks: Vec<PdfBlock> = Vec::with_capacity(raw_blocks.len());
    let mut iter = raw_blocks.into_iter().peekable();
    while let Some(blk) = iter.next() {
        match blk {
            PdfBlock::Figure {
                href,
                alt,
                caption: None,
            } => {
                if matches!(iter.peek(), Some(PdfBlock::Caption { .. }))
                    && let Some(PdfBlock::Caption { text: cap }) = iter.next()
                {
                    blocks.push(PdfBlock::Figure {
                        href,
                        alt: cap.clone(),
                        caption: Some(cap),
                    });
                    continue;
                }
                blocks.push(PdfBlock::Figure {
                    href,
                    alt,
                    caption: None,
                });
            }
            PdfBlock::Caption { text: cap } => {
                if matches!(iter.peek(), Some(PdfBlock::Figure { caption: None, .. }))
                    && let Some(PdfBlock::Figure { href, .. }) = iter.next()
                {
                    blocks.push(PdfBlock::Figure {
                        href,
                        alt: cap.clone(),
                        caption: Some(cap),
                    });
                    continue;
                }
                blocks.push(PdfBlock::Caption { text: cap });
            }
            other => blocks.push(other),
        }
    }

    blocks
}

/// Extract positioned text streams (including `/FlateDecode` zlib streams) and embedded figures
/// from a text-based PDF into a clean reflowable `NormalizedBook` with running-header/folio
/// stripping, heuristic paragraph merging, dehyphenation, heading hierarchy, and cross-page
/// sentence continuation — ready for Enhanced Typesetting KFX + X-Ray + Word Wise!
#[allow(dead_code)]
pub fn extract_pdf_text_as_book(pdf_path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    extract_pdf_text_as_book_with_progress(pdf_path, fallback_title, |_, _| {})
}

fn extract_pdf_text_as_book_with_progress<F>(
    pdf_path: &Path,
    fallback_title: &str,
    mut progress: F,
) -> Result<NormalizedBook>
where
    F: FnMut(&str, f32),
{
    progress("Opening PDF structure & outlines…", 0.02);
    let index = PdfFileIndex::open(pdf_path)?;
    if index.is_encrypted() {
        bail!("Encrypted or DRM-protected PDFs are not supported.");
    }
    let mut file_opt = index.open_file_if_seeking()?;

    // Single pass: extract metadata, outlines, and ordered page nodes together.
    let (meta, page_nodes) = {
        let mut reader = index.reader(file_opt.as_mut());
        inspect_pdf_and_nodes_from_source(&mut reader, fallback_title)?
    };
    let total_pages = page_nodes.len().max(1);
    progress(
        &format!("Extracting PDF text · page 1 of {total_pages}"),
        0.05,
    );

    let mut page_layouts: Vec<PdfPageLayout> = if page_nodes.len() >= 4 {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 16)
            .min(page_nodes.len())
            .max(1);
        let chunk_size = page_nodes.len().div_ceil(workers);
        let actual_chunks = page_nodes.len().div_ceil(chunk_size);
        let parallel_progress =
            crate::engine::progress::ParallelProgress::new(page_nodes.len(), actual_chunks);
        let mut out = vec![PdfPageLayout::default(); page_nodes.len()];
        std::thread::scope(|s| {
            let mut handles = Vec::with_capacity(actual_chunks);
            for (nodes_chunk, out_chunk) in page_nodes
                .chunks(chunk_size)
                .zip(out.chunks_mut(chunk_size))
            {
                let index_ref = &index;
                let prog_ref = &parallel_progress;
                handles.push(s.spawn(move || {
                    let _g = prog_ref.worker_guard();
                    let mut worker_file = index_ref.open_file_if_seeking().ok().flatten();
                    let mut raw_buf = Vec::new();
                    for (node, slot) in nodes_chunk.iter().zip(out_chunk.iter_mut()) {
                        *slot = extract_single_page_layout(
                            index_ref,
                            node,
                            worker_file.as_mut(),
                            &mut raw_buf,
                        );
                        prog_ref.inc();
                    }
                }));
            }
            parallel_progress.wait_and_report(
                None,
                crate::engine::progress::DEFAULT_PROGRESS_INTERVAL,
                |done, tot| {
                    progress(
                        &format!("Extracting PDF text · page {done} of {tot}"),
                        0.05 + 0.09 * (done as f32 / tot as f32),
                    );
                },
            );
            for h in handles {
                let _ = h.join();
            }
        });
        out
    } else {
        let mut raw_buf = Vec::new();
        let mut throttler = crate::engine::progress::ProgressThrottler::default_cadence();
        page_nodes
            .iter()
            .enumerate()
            .map(|(i, node)| {
                let layout =
                    extract_single_page_layout(&index, node, file_opt.as_mut(), &mut raw_buf);
                let done = i + 1;
                if throttler.should_emit(done, total_pages) {
                    progress(
                        &format!("Extracting PDF text · page {done} of {total_pages}"),
                        0.05 + 0.09 * (done as f32 / total_pages as f32),
                    );
                }
                layout
            })
            .collect()
    };

    // Fallback: if /Contents traversal missed streams (e.g. XRef stream PDFs), extract from all text streams
    if page_layouts.iter().all(|p| p.lines.is_empty()) {
        progress("Scanning fallback PDF text streams…", 0.14);
        let mut nums = index.all_object_nums();
        nums.sort_unstable();
        let mut raw_buf = Vec::new();
        let empty_fonts = HashMap::new();
        let default_box = [0.0, 0.0, DEFAULT_PAGE_W_PT, DEFAULT_PAGE_H_PT];
        let mut fallback_pages = Vec::new();
        let total_objs = nums.len().max(1);
        let mut obj_throttler = crate::engine::progress::ProgressThrottler::default_cadence();
        for (oi, num) in nums.into_iter().enumerate() {
            let done_objs = oi + 1;
            if obj_throttler.should_emit_strided(done_objs, total_objs, 32) {
                progress(
                    &format!("Scanning PDF text objects · {done_objs} of {total_objs}"),
                    0.14 + 0.01 * (done_objs as f32 / total_objs as f32),
                );
            }
            let Some(stream_obj) = index.get_object_with_file(num, file_opt.as_mut()) else {
                continue;
            };
            let Some((offset, len)) = stream_obj.stream_range else {
                continue;
            };
            if has_pdf_name_value(&stream_obj.dict, "/Subtype", "/Image")
                || has_pdf_name_value(&stream_obj.dict, "/Type", "/ObjStm")
                || has_pdf_name_value(&stream_obj.dict, "/Type", "/XRef")
            {
                continue;
            }
            if let Some(stream_bytes) = read_stream_range_into(
                &index,
                file_opt.as_mut(),
                offset,
                len,
                16 * 1024 * 1024,
                &mut raw_buf,
            ) {
                let decoded = decode_pdf_stream(&stream_obj.dict, stream_bytes);
                let (spans, _) = extract_positioned_items_from_pdf_stream(
                    &decoded,
                    default_box,
                    0,
                    &empty_fonts,
                );
                let lines = build_visual_lines(spans, DEFAULT_PAGE_W_PT, DEFAULT_PAGE_H_PT);
                let char_total: usize = lines.iter().map(|l| l.text.len()).sum();
                if char_total >= 10 {
                    fallback_pages.push(PdfPageLayout {
                        height_pt: DEFAULT_PAGE_H_PT,
                        lines,
                        figures: Vec::new(),
                    });
                }
            }
        }
        if !fallback_pages.is_empty() {
            page_layouts = fallback_pages;
        }
    }

    if page_layouts.iter().all(|p| p.lines.is_empty()) {
        bail!(
            "No extractable text layer found in this PDF (it may be scanned images). Turn off Reflowable PDF to use Print Replica mode instead."
        );
    }

    // Cross-page running header, running footer, and folio/page-number stripping.
    progress("Reconstructing PDF paragraphs, headings & chapters…", 0.15);
    strip_running_headers_and_folios(&mut page_layouts);
    let (body_fs, median_dy) = compute_doc_typography_stats(&page_layouts);

    let mut book = NormalizedBook {
        title: meta.title.clone(),
        authors: if meta.author.trim().is_empty() {
            Vec::new()
        } else {
            vec![meta.author.clone()]
        },
        language: "en".into(),
        description: (!meta.subject.trim().is_empty()).then_some(meta.subject.clone()),
        extra_css: concat!(
            "figure { margin: 1em 0; text-align: center; page-break-inside: avoid; }\n",
            "figure img { max-width: 100%; height: auto; }\n",
            "figcaption, p.pdf-caption { font-size: 0.9em; font-style: italic; margin-top: 0.4em; margin-bottom: 0.8em; text-align: center; }\n",
            "p.pdf-byline { font-style: italic; margin-top: 0.2em; margin-bottom: 1em; }\n",
        )
        .into(),
        ..Default::default()
    };

    // Only extract a cover when page 0 actually IS a raster cover (never steal an interior Figure!).
    if let Some(cov_jpg) = crate::engine::pdf_comic::extract_pdf_cover_jpeg_if_raster_indexed(
        pdf_path,
        &index,
        &page_nodes,
        file_opt.as_mut(),
    ) {
        book.cover_href = Some("images/pdf_cover.jpg".into());
        book.images.push(NormalizedImage {
            href: "images/pdf_cover.jpg".into(),
            mime: "image/jpeg".into(),
            bytes: cov_jpg,
        });
    }

    // Reconstruct structured blocks (headings, merged paragraphs, captions, embedded figures) per page.
    let mut page_blocks: Vec<Vec<PdfBlock>> = Vec::with_capacity(page_layouts.len());
    for (p_idx, layout) in page_layouts.iter().enumerate() {
        page_blocks.push(reconstruct_page_blocks(
            layout,
            p_idx,
            body_fs,
            median_dy,
            &mut book.images,
        ));
    }

    // Partition extracted pages by PDF /Outlines bookmarks (or ~10-page sections).
    let mut chapter_starts: Vec<(usize, String)> = Vec::new();
    for item in &meta.outlines {
        if item.page_index < page_blocks.len()
            && !chapter_starts
                .iter()
                .any(|(idx, _)| *idx == item.page_index)
        {
            chapter_starts.push((item.page_index, item.title.clone()));
        }
    }
    chapter_starts.sort_by_key(|(idx, _)| *idx);
    if chapter_starts.is_empty() {
        let chunk = 10usize;
        for start in (0..page_blocks.len()).step_by(chunk) {
            let label = if page_blocks.len() <= chunk {
                meta.title.clone()
            } else {
                format!(
                    "Pages {}–{}",
                    start + 1,
                    (start + chunk).min(page_blocks.len())
                )
            };
            chapter_starts.push((start, label));
        }
    } else if chapter_starts[0].0 > 0 {
        chapter_starts.insert(0, (0, meta.title.clone()));
    }

    for (ci, (start_idx, ch_title)) in chapter_starts.iter().enumerate() {
        let end_idx = chapter_starts
            .get(ci + 1)
            .map(|(next, _)| *next)
            .unwrap_or(page_blocks.len());

        // Merge pages within this chapter, seamlessly continuing mid-sentence paragraphs across pages.
        let mut blocks: Vec<PdfBlock> = Vec::new();
        for p_slot in &mut page_blocks[*start_idx..end_idx] {
            let mut p_blks = std::mem::take(p_slot).into_iter();
            if let Some(first_blk) = p_blks.next() {
                if let (
                    Some(PdfBlock::Paragraph {
                        text: prev_text,
                        is_italic_only: prev_italic,
                        ..
                    }),
                    PdfBlock::Paragraph {
                        text: next_text,
                        indented: false,
                        is_italic_only: next_italic,
                    },
                ) = (blocks.last_mut(), &first_blk)
                    && continues_across_page_boundary(prev_text, next_text)
                {
                    join_wrapped_lines(prev_text, next_text);
                    if !*next_italic {
                        *prev_italic = false;
                    }
                } else {
                    blocks.push(first_blk);
                }
            }
            blocks.extend(p_blks);
        }

        if blocks.is_empty() {
            continue;
        }

        // Deduplicate outline `<h1>` vs first page heading (and handle paper front-matter on chapter 0).
        let mut effective_h1 = ch_title.clone();
        let mut byline_until_idx: Option<usize> = None;

        let front_matter_outline_idx = if ci == 0
            && matches!(blocks.first(), Some(PdfBlock::Heading { level: 1, .. }))
        {
            blocks
                .iter()
                .enumerate()
                .skip(1)
                .take(3)
                .find_map(|(idx, b)| match b {
                    PdfBlock::Heading { text, .. } if headings_match_for_dedup(ch_title, text) => {
                        Some(idx)
                    }
                    _ => None,
                })
        } else {
            None
        };

        if let Some(sec_idx) = front_matter_outline_idx {
            if let PdfBlock::Heading { text, .. } = blocks.remove(0) {
                effective_h1 = text;
            }
            // Any short author/affiliation paragraph between the paper title and Abstract heading
            // is rendered as a byline (never drop-capped!).
            byline_until_idx = Some(sec_idx.saturating_sub(1));
        } else if let Some(first_blk) = blocks.first() {
            let matches_outline = match first_blk {
                PdfBlock::Heading { text, .. } => headings_match_for_dedup(ch_title, text),
                PdfBlock::Paragraph { text, .. }
                    if text.chars().count() < 110 && !ends_with_terminal_punctuation(text) =>
                {
                    headings_match_for_dedup(ch_title, text)
                }
                _ => false,
            };
            if matches_outline {
                let removed = blocks.remove(0);
                let first_text = match removed {
                    PdfBlock::Heading { text, .. } | PdfBlock::Paragraph { text, .. } => text,
                    _ => String::new(),
                };
                if first_text.len() >= ch_title.len() {
                    effective_h1 = first_text;
                }
            }
        }

        let mut body = format!("<h1>{}</h1>\n", xml_escape(&effective_h1));
        let mut emitted_chapter_lead = false;
        let mut has_body_content = false;

        for (b_idx, blk) in blocks.into_iter().enumerate() {
            match blk {
                PdfBlock::Heading { level, text } => {
                    let tag = if level >= 3 { "h3" } else { "h2" };
                    body.push_str(&format!("<{tag}>{}</{tag}>\n", xml_escape(&text)));
                    has_body_content = true;
                }
                PdfBlock::Caption { text } => {
                    body.push_str(&format!(
                        "<p class=\"pdf-caption\">{}</p>\n",
                        xml_escape(&text)
                    ));
                    has_body_content = true;
                }
                PdfBlock::Figure { href, alt, caption } => {
                    body.push_str("<figure><img src=\"");
                    body.push_str(&xml_escape(&href));
                    body.push_str("\" alt=\"");
                    body.push_str(&xml_escape(&alt));
                    body.push_str("\"/>");
                    if let Some(cap) = caption {
                        body.push_str("<figcaption>");
                        body.push_str(&xml_escape(&cap));
                        body.push_str("</figcaption>");
                    }
                    body.push_str("</figure>\n");
                    has_body_content = true;
                }
                PdfBlock::Paragraph {
                    text,
                    is_italic_only,
                    ..
                } => {
                    let is_byline = byline_until_idx.is_some_and(|lim| b_idx < lim);
                    if is_byline {
                        body.push_str(&format!(
                            "<p class=\"pdf-byline\">{}</p>\n",
                            xml_escape(&text)
                        ));
                    } else if !emitted_chapter_lead
                        && !is_italic_only
                        && text.chars().count() >= 30
                        && !starts_list_or_ref_marker(&text)
                        && text.chars().next().is_some_and(char::is_alphabetic)
                    {
                        body.push_str(&format!(
                            "<p class=\"chapter-lead\">{}</p>\n",
                            xml_escape(&text)
                        ));
                        emitted_chapter_lead = true;
                    } else {
                        body.push_str(&format!("<p>{}</p>\n", xml_escape(&text)));
                    }
                    has_body_content = true;
                }
            }
        }

        if has_body_content {
            let nav_title = if ci == 0 && front_matter_outline_idx.is_some() {
                ch_title.clone()
            } else {
                effective_h1
            };
            book.chapters.push(NormalizedChapter {
                title: nav_title,
                href: format!("ch{}.xhtml", book.chapters.len()),
                body_xhtml: body,
            });
        }
    }

    if book.chapters.is_empty() {
        bail!("Couldn't extract readable reflowable text from this PDF.");
    }
    Ok(book)
}

/// Compile a text-based PDF into full Enhanced-Typesetting Reflowable KFX + X-Ray + Word Wise + Cover!
#[allow(dead_code, clippy::too_many_arguments)]
pub fn compile_pdf_reflow_to_kfx_with_sidecars<F>(
    pdf_path: &Path,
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
    compile_pdf_reflow_to_kfx_with_overrides(
        pdf_path,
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
pub fn compile_pdf_reflow_to_kfx_with_overrides<F>(
    pdf_path: &Path,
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
    let fallback = pdf_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Document");
    let mut book = extract_pdf_text_as_book_with_progress(pdf_path, fallback, |msg, frac| {
        progress(msg, frac);
    })?;
    let staged_epub = output.with_extension("pdf-reflow.epub");
    let _guard = PdfTempGuard(Some(staged_epub.clone()));
    let ch_count = book.chapters.len();
    progress(
        &format!(
            "Staging {ch_count} reflowable PDF {}…",
            if ch_count == 1 { "chapter" } else { "chapters" }
        ),
        0.17,
    );
    write_normalized_book_as_staged_epub_with_progress(
        &book,
        &staged_epub,
        title,
        author,
        |msg, frac| progress(msg, 0.17 + 0.03 * frac.clamp(0.0, 1.0)),
    )?;
    let eff_title = if title.trim().is_empty() {
        std::mem::take(&mut book.title)
    } else {
        title.to_owned()
    };
    drop(book);
    compile_epub_to_kfx_with_overrides(
        &staged_epub,
        output,
        &eff_title,
        author,
        identity,
        asin,
        overrides,
        |msg, frac| progress(msg, 0.20 + 0.80 * frac.clamp(0.0, 1.0)),
    )
}

pub(crate) fn slice_pdf_stream_range(raw: &[u8], offset: u64, len: u64) -> Option<&[u8]> {
    let start = usize::try_from(offset).ok()?;
    let size = usize::try_from(len).ok()?;
    let end = start.checked_add(size)?;
    raw.get(start..end)
}

#[allow(dead_code)]
pub(crate) fn parse_contents_refs_resolved(
    body: &str,
    objects: &HashMap<u32, PdfParsedObject>,
) -> Vec<u32> {
    let Some(raw) = pdf_dict_get(body, "/Contents") else {
        return Vec::new();
    };
    let trimmed = raw.trim();
    if trimmed.starts_with('[') {
        return parse_indirect_ref_array(trimmed);
    }
    if let Some(obj_num) = parse_exact_indirect_ref(trimmed) {
        if let Some(obj) = objects.get(&obj_num)
            && obj.stream_range.is_none()
            && obj.dict.trim_start().starts_with('[')
        {
            return parse_indirect_ref_array(&obj.dict);
        }
        return vec![obj_num];
    }
    parse_first_indirect_ref(trimmed).into_iter().collect()
}

fn decode_pdf_stream<'a>(dict: &str, bytes: &'a [u8]) -> Cow<'a, [u8]> {
    if (dict.contains("/FlateDecode") || has_pdf_name_value(dict, "/Filter", "/Fl"))
        && let Some(out) = decode_flate_bytes(bytes, 16 * 1024 * 1024)
        && !out.is_empty()
    {
        return Cow::Owned(out);
    }
    Cow::Borrowed(bytes)
}

fn skip_pdf_inline_image(stream: &[u8], mut i: usize) -> usize {
    // Advance past `ID` followed by whitespace and find `EI` preceded by whitespace.
    while i + 2 < stream.len() {
        if stream[i] == b'I' && stream[i + 1] == b'D' && is_pdf_whitespace(stream[i + 2]) {
            i += 3;
            while i + 2 < stream.len() {
                if is_pdf_whitespace(stream[i])
                    && stream[i + 1] == b'E'
                    && stream[i + 2] == b'I'
                    && stream.get(i + 3).is_none_or(|&c| is_pdf_ws_or_delim(c))
                {
                    return i + 3;
                }
                i += 1;
            }
            return stream.len();
        }
        i += 1;
    }
    stream.len()
}

fn extract_positioned_items_from_pdf_stream(
    stream: &[u8],
    page_box: [f64; 4],
    rotation: i32,
    font_styles: &HashMap<String, PdfFontStyle>,
) -> (Vec<PdfTextSpan>, Vec<PdfPlacedImage>) {
    const IDENTITY: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut spans: Vec<PdfTextSpan> = Vec::new();
    let mut placed_images: Vec<PdfPlacedImage> = Vec::new();

    let mut ctm = IDENTITY;
    let mut ctm_stack: Vec<[f64; 6]> = Vec::new();
    let mut in_text = false;
    let mut tm = IDENTITY;
    let mut tlm = IDENTITY;
    let mut cur_font_size = 12.0_f64;
    let mut cur_font_style = PdfFontStyle::default();
    let mut text_leading = 0.0_f64;
    let mut horiz_scale = 1.0_f64;

    let mut nums: Vec<f64> = Vec::with_capacity(8);
    let mut last_name: Option<String> = None;
    let mut pending_text = String::new();
    let mut pending_tj_kern = 0.0_f64;
    let mut hex_scratch: Vec<u8> = Vec::new();

    let mut i = 0usize;
    while i < stream.len() {
        let b = stream[i];
        if is_pdf_whitespace(b) {
            i += 1;
            continue;
        }
        if b == b'%' {
            while i < stream.len() && stream[i] != b'\n' && stream[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if b == b'/' {
            let start = i;
            i += 1;
            while i < stream.len() && !is_pdf_ws_or_delim(stream[i]) {
                i += 1;
            }
            if let Ok(name) = std::str::from_utf8(&stream[start..i]) {
                last_name = Some(name.to_owned());
            }
            continue;
        }
        if b == b'(' {
            i = parse_pdf_literal_into(stream, i, &mut pending_text);
            continue;
        }
        if b == b'<' {
            if stream.get(i + 1) == Some(&b'<') {
                i += 2;
                continue;
            }
            if let Some(close) = stream[i + 1..].iter().position(|&c| c == b'>') {
                decode_pdf_hex_into(
                    &stream[i + 1..i + 1 + close],
                    &mut hex_scratch,
                    &mut pending_text,
                );
                i = i + 2 + close;
                continue;
            }
            i += 1;
            continue;
        }
        if b == b'>' {
            i += if stream.get(i + 1) == Some(&b'>') {
                2
            } else {
                1
            };
            continue;
        }
        if b == b'[' {
            // Collect strings + kerning adjustments inside TJ array directly into `pending_text`.
            let arr_start = pending_text.len();
            i += 1;
            while i < stream.len() && stream[i] != b']' {
                if stream[i] == b'(' {
                    i = parse_pdf_literal_into(stream, i, &mut pending_text);
                } else if stream[i] == b'<' && stream.get(i + 1) != Some(&b'<') {
                    if let Some(close) = stream[i + 1..].iter().position(|&c| c == b'>') {
                        decode_pdf_hex_into(
                            &stream[i + 1..i + 1 + close],
                            &mut hex_scratch,
                            &mut pending_text,
                        );
                        i = i + 2 + close;
                    } else {
                        i += 1;
                    }
                } else if stream[i] == b'-'
                    || stream[i] == b'+'
                    || stream[i] == b'.'
                    || stream[i].is_ascii_digit()
                {
                    let start = i;
                    i += 1;
                    while i < stream.len() && (stream[i].is_ascii_digit() || stream[i] == b'.') {
                        i += 1;
                    }
                    if let Ok(kern) = std::str::from_utf8(&stream[start..i])
                        .unwrap_or("")
                        .parse::<f64>()
                    {
                        pending_tj_kern += -kern / 1000.0;
                        if kern < -180.0 && !pending_text[arr_start..].ends_with(' ') {
                            pending_text.push(' ');
                        }
                    }
                } else {
                    i += 1;
                }
            }
            if i < stream.len() && stream[i] == b']' {
                i += 1;
            }
            continue;
        }
        if b == b'-' || b == b'+' || b == b'.' || b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < stream.len() && (stream[i].is_ascii_digit() || stream[i] == b'.') {
                i += 1;
            }
            if let Ok(n) = std::str::from_utf8(&stream[start..i])
                .unwrap_or("")
                .parse::<f64>()
            {
                if nums.len() >= 16 {
                    nums.remove(0);
                }
                nums.push(n);
            }
            continue;
        }
        if b == b'\'' || b == b'"' || b.is_ascii_alphabetic() {
            let start = i;
            if b == b'\'' || b == b'"' {
                i += 1;
            } else {
                i += 1;
                while i < stream.len()
                    && (stream[i].is_ascii_alphanumeric() || matches!(stream[i], b'*' | b'\''))
                {
                    i += 1;
                }
            }
            let op = std::str::from_utf8(&stream[start..i]).unwrap_or("");
            match op {
                "BI" => {
                    i = skip_pdf_inline_image(stream, i);
                }
                "q" => {
                    if ctm_stack.len() < 64 {
                        ctm_stack.push(ctm);
                    }
                }
                "Q" => {
                    if let Some(prev) = ctm_stack.pop() {
                        ctm = prev;
                    }
                }
                "cm" if nums.len() >= 6 => {
                    let s = nums.len() - 6;
                    let m = [
                        nums[s],
                        nums[s + 1],
                        nums[s + 2],
                        nums[s + 3],
                        nums[s + 4],
                        nums[s + 5],
                    ];
                    ctm = mul_pdf_matrix(m, ctm);
                }
                "Do" => {
                    if let Some(ref name) = last_name {
                        let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];
                        let mut x0 = f64::INFINITY;
                        let mut y0 = f64::INFINITY;
                        let mut x1 = f64::NEG_INFINITY;
                        let mut y1 = f64::NEG_INFINITY;
                        for (cx, cy) in corners {
                            let px = cx * ctm[0] + cy * ctm[2] + ctm[4];
                            let py = cx * ctm[1] + cy * ctm[3] + ctm[5];
                            let (ux, uy) = transform_point_to_upright(px, py, page_box, rotation);
                            x0 = x0.min(ux);
                            y0 = y0.min(uy);
                            x1 = x1.max(ux);
                            y1 = y1.max(uy);
                        }
                        if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
                            placed_images.push(PdfPlacedImage {
                                xobj_name: name.clone(),
                                x0,
                                y0,
                                x1,
                                y1,
                            });
                        }
                    }
                }
                "BT" => {
                    in_text = true;
                    tm = IDENTITY;
                    tlm = IDENTITY;
                }
                "ET" => {
                    in_text = false;
                }
                "Tf" => {
                    if let Some(&sz) = nums.last()
                        && sz.is_finite()
                        && sz.abs() > 0.01
                    {
                        cur_font_size = sz.abs();
                    }
                    if let Some(ref name) = last_name {
                        cur_font_style = font_styles.get(name).copied().unwrap_or_default();
                    }
                }
                "TL" => {
                    if let Some(&lead) = nums.last()
                        && lead.is_finite()
                    {
                        text_leading = lead;
                    }
                }
                "Tz" => {
                    if let Some(&sc) = nums.last()
                        && sc.is_finite()
                        && sc.abs() > 0.1
                    {
                        horiz_scale = (sc.abs() / 100.0).clamp(0.1, 10.0);
                    }
                }
                "Tm" if in_text && nums.len() >= 6 => {
                    let s = nums.len() - 6;
                    tm = [
                        nums[s],
                        nums[s + 1],
                        nums[s + 2],
                        nums[s + 3],
                        nums[s + 4],
                        nums[s + 5],
                    ];
                    tlm = tm;
                }
                "Td" if in_text && nums.len() >= 2 => {
                    let tx = nums[nums.len() - 2];
                    let ty = nums[nums.len() - 1];
                    tlm = mul_pdf_matrix([1.0, 0.0, 0.0, 1.0, tx, ty], tlm);
                    tm = tlm;
                }
                "TD" if in_text && nums.len() >= 2 => {
                    let tx = nums[nums.len() - 2];
                    let ty = nums[nums.len() - 1];
                    text_leading = -ty;
                    tlm = mul_pdf_matrix([1.0, 0.0, 0.0, 1.0, tx, ty], tlm);
                    tm = tlm;
                }
                "T*" if in_text => {
                    tlm = mul_pdf_matrix([1.0, 0.0, 0.0, 1.0, 0.0, -text_leading], tlm);
                    tm = tlm;
                }
                "Tj" | "TJ" | "'" | "\"" if in_text => {
                    if matches!(op, "'" | "\"") {
                        tlm = mul_pdf_matrix([1.0, 0.0, 0.0, 1.0, 0.0, -text_leading], tlm);
                        tm = tlm;
                    }
                    let m = mul_pdf_matrix(tm, ctm);
                    let (x, y) = transform_point_to_upright(m[4], m[5], page_box, rotation);
                    let v_scale = m[2].hypot(m[3]).max(0.01);
                    let h_scale = m[0].hypot(m[1]).max(0.01);
                    let eff_fs = (cur_font_size * v_scale).clamp(2.0, 144.0);
                    let char_count = pending_text.chars().count();
                    let est_text_w = (char_count as f64 * 0.50 + pending_tj_kern.max(0.0))
                        * cur_font_size
                        * horiz_scale;
                    let est_vis_w = est_text_w * h_scale;
                    tm = mul_pdf_matrix([1.0, 0.0, 0.0, 1.0, est_text_w, 0.0], tm);

                    if !pending_text.trim().is_empty() {
                        spans.push(PdfTextSpan {
                            x,
                            y,
                            end_x: x + est_vis_w,
                            font_size: eff_fs,
                            is_bold: cur_font_style.is_bold,
                            is_italic: cur_font_style.is_italic,
                            text: std::mem::take(&mut pending_text),
                        });
                    }
                }
                _ => {}
            }
            nums.clear();
            last_name = None;
            pending_text.clear();
            pending_tj_kern = 0.0;
            continue;
        }
        i += 1;
    }

    (spans, placed_images)
}

fn parse_pdf_literal_into(stream: &[u8], start: usize, out: &mut String) -> usize {
    let mut i = start + 1;
    let mut depth = 1usize;
    while i < stream.len() && depth > 0 {
        let b = stream[i];
        match b {
            b'\\' if i + 1 < stream.len() => {
                i += 1;
                let esc = stream[i];
                match esc {
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'b' | b'f' => {}
                    b'0'..=b'7' => {
                        let mut oct = (esc - b'0') as u32;
                        for _ in 0..2 {
                            if i + 1 < stream.len() && (b'0'..=b'7').contains(&stream[i + 1]) {
                                i += 1;
                                oct = (oct << 3) | ((stream[i] - b'0') as u32);
                            } else {
                                break;
                            }
                        }
                        if let Some(ch) = char::from_u32(oct) {
                            out.push(ch);
                        }
                    }
                    b'\n' => {}
                    b'\r' => {
                        if stream.get(i + 1) == Some(&b'\n') {
                            i += 1;
                        }
                    }
                    other => out.push(other as char),
                }
            }
            b'(' => {
                depth += 1;
                out.push('(');
            }
            b')' => {
                depth -= 1;
                if depth > 0 {
                    out.push(')');
                }
            }
            other => {
                out.push(crate::engine::doc_formats::win1252_byte_to_char(other));
            }
        }
        i += 1;
    }
    i
}

fn decode_pdf_hex_into(hex_bytes: &[u8], scratch: &mut Vec<u8>, dst: &mut String) {
    decode_hex_nibbles_into(hex_bytes, scratch);
    if scratch.starts_with(&[0xFE, 0xFF]) {
        for ch in char::decode_utf16(
            scratch[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&c| u16::from_be_bytes(c)),
        ) {
            dst.push(ch.unwrap_or(char::REPLACEMENT_CHARACTER));
        }
        return;
    }
    for &b in scratch.iter() {
        dst.push(crate::engine::doc_formats::win1252_byte_to_char(b));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_pdf() -> Vec<u8> {
        let raw = concat!(
            "%PDF-1.4\n",
            "1 0 obj << /Type /Catalog /Pages 2 0 R /Outlines 7 0 R >> endobj\n",
            "2 0 obj << /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /MediaBox [0 0 612 792] >> endobj\n",
            "3 0 obj << /Type /Page /Parent 2 0 R >> endobj\n",
            "4 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 500 700] /Rotate 90 >> endobj\n",
            "5 0 obj << /Type /Page /Parent 2 0 R /CropBox [10 10 410 610] >> endobj\n",
            "6 0 obj << /Title (Linear Algebra Notes) /Author (Ada Lovelace) /Subject (Math textbook) >> endobj\n",
            "7 0 obj << /Type /Outlines /First 8 0 R >> endobj\n",
            "8 0 obj << /Title (Chapter 1) /Dest [3 0 R /Fit] /Next 9 0 R >> endobj\n",
            "9 0 obj << /Title (Chapter 2) /Dest [5 0 R /Fit] >> endobj\n",
            "trailer << /Root 1 0 R /Info 6 0 R >>\n%%EOF\n"
        );
        raw.as_bytes().to_vec()
    }

    #[test]
    fn parses_pdf_and_compiles_print_replica_kfx() {
        let dir = std::env::temp_dir().join(format!("kindle-pdf-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("notes.pdf");
        let kfx_path = dir.join("notes.kfx");
        fs::write(&pdf_path, sample_pdf()).unwrap();

        let meta = inspect_pdf(&pdf_path, "Fallback").unwrap();
        assert_eq!(meta.title, "Linear Algebra Notes");
        assert_eq!(meta.author, "Ada Lovelace");
        assert_eq!(meta.page_count, 3);
        // Page 2 rotated 90 degrees swaps 500x700 -> 700x500
        assert_eq!(meta.pages[1].width_pt, 700.0);
        assert_eq!(meta.pages[1].height_pt, 500.0);
        assert_eq!(meta.outlines.len(), 2);
        assert_eq!(meta.outlines[1].page_index, 2);

        let id = Uuid::new_v4().to_string();
        let summary =
            compile_pdf_to_kfx(&pdf_path, &kfx_path, "", "", &id, None, |_, _| {}).unwrap();
        assert_eq!(summary.pages, 3);

        let c = KfxContainer::deserialize(&fs::read(&kfx_path).unwrap()).unwrap();
        let e2_sid = c.symtab.lookup("e2").unwrap();
        let e2 = c.entity_ion(164, e2_sid).unwrap();
        assert_eq!(e2.field(161).and_then(IonValue::as_symbol), Some(565));
        assert_eq!(e2.field(564).and_then(IonValue::as_i64), Some(2));

        // C4: Print Replica (yj_fixed_layout: 2) must not emit yj_pdf_backed_fixed_layout v2.0
        let feat_names: Vec<&str> = c
            .root_ion(585)
            .unwrap()
            .field(590)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .filter_map(|f| f.field(492).and_then(IonValue::as_str))
            .collect();
        assert!(feat_names.contains(&"yj_fixed_layout"));
        assert!(feat_names.contains(&"yj_pdf_support"));
        assert!(feat_names.contains(&"yj_textbook"));
        assert!(!feat_names.contains(&"yj_pdf_backed_fixed_layout"));

        // M6: $490 must not emit synthetic book_navigation category
        let cats = c
            .root_ion(490)
            .unwrap()
            .field(491)
            .unwrap()
            .as_list()
            .unwrap();
        assert!(
            !cats
                .iter()
                .any(|cat| cat.field(495).and_then(IonValue::as_str) == Some("book_navigation"))
        );

        // M7: $490 kindle_title_metadata must omit non-standard keys even when overrides set them
        let kfx_ov_path = dir.join("notes-overrides.kfx");
        let ov_tags = vec!["Mathematics".to_owned()];
        let ov = EpubCompileOverrides {
            publisher: Some("Kindle Press"),
            pub_date: Some("2026-06-01"),
            sort_title: Some("Linear Algebra Notes"),
            author_sort: Some("Lovelace, Ada"),
            series: Some("Math Series"),
            series_index: Some("1"),
            tags: &ov_tags,
            ..Default::default()
        };
        compile_pdf_to_kfx_with_overrides(
            &pdf_path,
            &kfx_ov_path,
            "",
            "",
            &id,
            None,
            &ov,
            |_, _| {},
        )
        .unwrap();
        let c_ov = KfxContainer::deserialize(&fs::read(&kfx_ov_path).unwrap()).unwrap();
        let title_keys: Vec<&str> = c_ov
            .root_ion(490)
            .unwrap()
            .field(491)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .find(|cat| cat.field(495).and_then(IonValue::as_str) == Some("kindle_title_metadata"))
            .unwrap()
            .field(258)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .filter_map(|e| e.field(492).and_then(IonValue::as_str))
            .collect();
        assert!(title_keys.contains(&"title_pronunciation"));
        assert!(title_keys.contains(&"author_pronunciation"));
        for bad in [
            "title_sort",
            "author_sort",
            "series_name",
            "series_position",
            "subject",
        ] {
            assert!(
                !title_keys.contains(&bad),
                "unexpected non-standard $490 key: {bad}"
            );
        }

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn handles_nested_pages_tree_and_rejects_corrupt_or_encrypted_pdf() {
        let dir = std::env::temp_dir().join(format!("kindle-pdf-edge-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        // Nested /Pages tree where leaf pages inherit /MediaBox from intermediate /Pages node
        let nested_path = dir.join("nested.pdf");
        let nested_pdf = concat!(
            "%PDF-1.7\n",
            "1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n",
            "2 0 obj << /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >> endobj\n",
            "3 0 obj << /Type /Pages /Parent 2 0 R /Kids [5 0 R] /Count 1 /MediaBox [0 0 420 595] >> endobj\n",
            "4 0 obj << /Type /Pages /Parent 2 0 R /Kids [6 0 R] /Count 1 /MediaBox [0 0 612 792] >> endobj\n",
            "5 0 obj << /Type /Page /Parent 3 0 R >> endobj\n",
            "6 0 obj << /Type /Page /Parent 4 0 R /Rotate 270 >> endobj\n",
            "trailer << /Root 1 0 R >>\n%%EOF\n"
        );
        fs::write(&nested_path, nested_pdf.as_bytes()).unwrap();
        let meta = inspect_pdf(&nested_path, "Fallback").unwrap();
        assert_eq!(meta.page_count, 2);
        assert_eq!(
            (meta.pages[0].width_pt, meta.pages[0].height_pt),
            (420.0, 595.0)
        );
        assert_eq!(
            (meta.pages[1].width_pt, meta.pages[1].height_pt),
            (792.0, 612.0)
        );

        // Encrypted PDF (even with a valid page tree) must be rejected specifically for encryption
        let enc_path = dir.join("encrypted.pdf");
        fs::write(
            &enc_path,
            concat!(
                "%PDF-1.5\n",
                "1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n",
                "2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n",
                "3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >> endobj\n",
                "trailer << /Root 1 0 R /Encrypt 9 0 R >>\n%%EOF\n"
            )
            .as_bytes(),
        )
        .unwrap();
        let enc_err = inspect_pdf(&enc_path, "Enc").unwrap_err().to_string();
        assert!(
            enc_err.contains("Encrypted") || enc_err.contains("DRM"),
            "expected encryption error, got: {enc_err}"
        );

        // Garbage/truncated file must fail cleanly without panic
        let bad_path = dir.join("corrupt.pdf");
        fs::write(&bad_path, b"not a pdf at all").unwrap();
        assert!(inspect_pdf(&bad_path, "Bad").is_err());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn pdf_dict_iter_handles_nested_structures_and_last_key_wins() {
        let dict = "<< /Type /Page /MediaBox [0 0 612 792] /Title (Hello \\(World\\)) /Nested << /Type /Font /Sub [1 2 3] >> /Ref 12 0 R /Type /Pages >>";
        let entries: Vec<(&str, &str)> = PdfDictIter::new(dict).collect();
        assert_eq!(entries.len(), 6);
        assert_eq!(entries[0], ("/Type", "/Page"));
        assert_eq!(entries[1], ("/MediaBox", "[0 0 612 792]"));
        assert_eq!(entries[2], ("/Title", "(Hello \\(World\\))"));
        assert_eq!(entries[4], ("/Ref", "12 0 R"));
        assert_eq!(entries[5], ("/Type", "/Pages"));
        assert_eq!(pdf_dict_get(dict, "/Type"), Some("/Pages"));
        assert_eq!(pdf_dict_get(dict, "/Ref"), Some("12 0 R"));
        assert_eq!(pdf_dict_get(dict, "/Missing"), None);
    }

    #[test]
    fn find_and_rfind_subslice_handle_edge_cases() {
        assert_eq!(find_subslice(b"aaab", b"aab"), Some(1));
        assert_eq!(rfind_subslice(b"aaab", b"aab"), Some(1));
        assert_eq!(find_subslice(b"ababa", b"aba"), Some(0));
        assert_eq!(rfind_subslice(b"ababa", b"aba"), Some(2));
        assert_eq!(find_subslice(b"hello", b"h"), Some(0));
        assert_eq!(rfind_subslice(b"hello", b"l"), Some(3));
        assert_eq!(find_subslice(b"abc", b"abcd"), None);
        assert_eq!(rfind_subslice(b"abc", b"abcd"), None);
        assert_eq!(find_subslice(b"abc", b""), None);
        assert_eq!(rfind_subslice(b"abc", b""), None);
    }

    #[test]
    fn apply_pdf_predictor_in_place_reverses_all_png_filters_and_tiff2() {
        let cols = 7usize;
        let colors = 3usize;
        let bpc = 8usize;
        let row_bytes = cols * colors;
        let rows = 5usize;
        let mut original = Vec::with_capacity(row_bytes * rows);
        for r in 0..rows {
            for x in 0..row_bytes {
                original.push(((r * 53 + x * 17 + 11) & 0xFF) as u8);
            }
        }

        // Encode rows with filters 0 (None), 1 (Sub), 2 (Up), 3 (Average), 4 (Paeth)
        let mut encoded = Vec::with_capacity((row_bytes + 1) * rows);
        for r in 0..rows {
            let filter = r as u8;
            encoded.push(filter);
            let cur = &original[r * row_bytes..(r + 1) * row_bytes];
            let prev = if r > 0 {
                &original[(r - 1) * row_bytes..r * row_bytes]
            } else {
                &[]
            };
            for x in 0..row_bytes {
                let left = if x >= colors { cur[x - colors] } else { 0 };
                let up = if r > 0 { prev[x] } else { 0 };
                let up_left = if r > 0 && x >= colors {
                    prev[x - colors]
                } else {
                    0
                };
                let pred = match filter {
                    0 => 0,
                    1 => left,
                    2 => up,
                    3 => ((u16::from(left) + u16::from(up)) >> 1) as u8,
                    4 => paeth_predictor(left, up, up_left),
                    _ => 0,
                };
                encoded.push(cur[x].wrapping_sub(pred));
            }
        }

        let via_copy = apply_pdf_predictor(&encoded, 15, colors, bpc, cols, 64 * 1024).unwrap();
        assert_eq!(via_copy, original);
        apply_pdf_predictor_in_place(&mut encoded, 15, cols, colors, bpc).unwrap();
        assert_eq!(encoded, original);

        // Also test row 0 with Average (3) and Paeth (4) explicitly
        for f0 in [3u8, 4u8] {
            let mut single = Vec::with_capacity(row_bytes + 1);
            single.push(f0);
            let cur = &original[..row_bytes];
            for x in 0..row_bytes {
                let left = if x >= colors { cur[x - colors] } else { 0 };
                let pred = if f0 == 3 {
                    left >> 1
                } else {
                    paeth_predictor(left, 0, 0)
                };
                single.push(cur[x].wrapping_sub(pred));
            }
            apply_pdf_predictor_in_place(&mut single, 15, cols, colors, bpc).unwrap();
            assert_eq!(single, cur, "row-0 PNG filter {f0} mismatch");
        }

        // Test TIFF Predictor 2 (8-bpc RGB)
        let mut tiff8 = original.clone();
        for r in 0..rows {
            let row = &mut tiff8[r * row_bytes..(r + 1) * row_bytes];
            for x in (colors..row_bytes).rev() {
                row[x] = row[x].wrapping_sub(row[x - colors]);
            }
        }
        apply_pdf_predictor_in_place(&mut tiff8, 2, cols, colors, 8).unwrap();
        assert_eq!(tiff8, original);
    }

    #[test]
    fn seeking_xref_stream_with_png_up_predictor_objstm_and_prev_update() {
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write as _;

        fn zlib(data: &[u8]) -> Vec<u8> {
            let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
            enc.write_all(data).unwrap();
            enc.finish().unwrap()
        }

        fn png_up_encode(raw: &[u8], cols: usize) -> Vec<u8> {
            let rows = raw.len() / cols;
            let mut out = Vec::with_capacity((cols + 1) * rows);
            for r in 0..rows {
                out.push(2u8); // PNG Up filter
                let cur = &raw[r * cols..(r + 1) * cols];
                if r == 0 {
                    out.extend_from_slice(cur);
                } else {
                    let prev = &raw[(r - 1) * cols..r * cols];
                    for (c, p) in cur.iter().zip(prev.iter()) {
                        out.push(c.wrapping_sub(*p));
                    }
                }
            }
            out
        }

        fn encode_xref_entry(t: u8, f1: u32, f2: u8) -> [u8; 5] {
            let b = f1.to_be_bytes();
            [t, b[1], b[2], b[3], f2]
        }

        let dir = std::env::temp_dir().join(format!("kindle-pdf-xref15-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("xref15_incremental.pdf");

        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n");

        // Revision 1: pack Catalog (1), Pages (2), Info (6), Page1 (10), Page2 (11) in /ObjStm 50
        let embedded = [
            (1u32, "<< /Type /Catalog /Pages 2 0 R >>"),
            (
                2u32,
                "<< /Type /Pages /Kids [10 0 R 11 0 R] /Count 2 /MediaBox [0 0 600 800] >>",
            ),
            (6u32, "<< /Title (Draft Title) /Author (Original Author) >>"),
            (10u32, "<< /Type /Page /Parent 2 0 R >>"),
            (11u32, "<< /Type /Page /Parent 2 0 R /Rotate 90 >>"),
        ];
        let mut hdr = String::new();
        let mut body = Vec::new();
        for (num, txt) in embedded {
            let rel = body.len();
            hdr.push_str(&format!("{num} {rel} "));
            body.extend_from_slice(txt.as_bytes());
            body.push(b'\n');
        }
        let first = hdr.len();
        let mut objstm_plain = hdr.into_bytes();
        objstm_plain.extend_from_slice(&body);
        let objstm_comp = zlib(&objstm_plain);

        let obj50_off = pdf.len() as u32;
        pdf.extend_from_slice(
            format!(
                "50 0 obj\n<< /Type /ObjStm /N {} /First {first} /Filter /FlateDecode /Length {} >>\nstream\n",
                embedded.len(),
                objstm_comp.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&objstm_comp);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");

        // Revision 1 /Type /XRef stream (obj 60) with PNG Up predictor (/Predictor 12 /Columns 5)
        let xref1_off = pdf.len() as u32;
        let mut xref1_raw = Vec::new();
        // /Index [1 2 6 1 10 2 50 1 60 1]
        xref1_raw.extend_from_slice(&encode_xref_entry(2, 50, 0)); // obj 1 in ObjStm 50
        xref1_raw.extend_from_slice(&encode_xref_entry(2, 50, 1)); // obj 2 in ObjStm 50
        xref1_raw.extend_from_slice(&encode_xref_entry(2, 50, 2)); // obj 6 in ObjStm 50
        xref1_raw.extend_from_slice(&encode_xref_entry(2, 50, 3)); // obj 10 in ObjStm 50
        xref1_raw.extend_from_slice(&encode_xref_entry(2, 50, 4)); // obj 11 in ObjStm 50
        xref1_raw.extend_from_slice(&encode_xref_entry(1, obj50_off, 0)); // obj 50 uncompressed
        xref1_raw.extend_from_slice(&encode_xref_entry(1, xref1_off, 0)); // obj 60 uncompressed
        let xref1_comp = zlib(&png_up_encode(&xref1_raw, 5));

        pdf.extend_from_slice(
            format!(
                "60 0 obj\n<< /Type /XRef /Size 61 /W [1 3 1] /Index [1 2 6 1 10 2 50 1 60 1] /Root 1 0 R /Info 6 0 R /Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 5 >> /Length {} >>\nstream\n",
                xref1_comp.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&xref1_comp);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");
        pdf.extend_from_slice(format!("startxref\n{xref1_off}\n%%EOF\n").as_bytes());

        // Revision 2 (incremental update): update Pages (2) to 3 kids, update Info (6), add Page3 (12)
        let obj2_rev2_off = pdf.len() as u32;
        pdf.extend_from_slice(
            b"2 0 obj\n<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R] /Count 3 /MediaBox [0 0 600 800] >>\nendobj\n",
        );
        let obj6_rev2_off = pdf.len() as u32;
        pdf.extend_from_slice(
            b"6 0 obj\n<< /Title (Final Revised Title) /Author (Updated Author) >>\nendobj\n",
        );
        let obj12_rev2_off = pdf.len() as u32;
        pdf.extend_from_slice(
            b"12 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 700] >>\nendobj\n",
        );

        let xref2_off = pdf.len() as u32;
        let mut xref2_raw = Vec::new();
        // /Index [2 1 6 1 12 1 61 1]
        xref2_raw.extend_from_slice(&encode_xref_entry(1, obj2_rev2_off, 0));
        xref2_raw.extend_from_slice(&encode_xref_entry(1, obj6_rev2_off, 0));
        xref2_raw.extend_from_slice(&encode_xref_entry(1, obj12_rev2_off, 0));
        xref2_raw.extend_from_slice(&encode_xref_entry(1, xref2_off, 0));
        let xref2_comp = zlib(&png_up_encode(&xref2_raw, 5));
        pdf.extend_from_slice(
            format!(
                "61 0 obj\n<< /Type /XRef /Size 62 /W [1 3 1] /Index [2 1 6 1 12 1 61 1] /Prev {xref1_off} /Root 1 0 R /Info 6 0 R /Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 5 >> /Length {} >>\nstream\n",
                xref2_comp.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&xref2_comp);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");
        pdf.extend_from_slice(format!("startxref\n{xref2_off}\n%%EOF\n").as_bytes());

        fs::write(&pdf_path, &pdf).unwrap();

        // Must use the fast Seeking backend (NOT InMemory fallback)!
        let index = PdfFileIndex::open(&pdf_path).unwrap();
        assert!(
            matches!(index.backend, PdfIndexBackend::Seeking(_)),
            "spec-compliant PDF 1.5 XRef stream must use Seeking backend"
        );
        assert!(!index.is_encrypted());

        let meta = inspect_pdf(&pdf_path, "Fallback").unwrap();
        assert_eq!(meta.title, "Final Revised Title");
        assert_eq!(meta.author, "Updated Author");
        assert_eq!(meta.page_count, 3);
        assert_eq!(
            (meta.pages[0].width_pt, meta.pages[0].height_pt),
            (600.0, 800.0)
        );
        assert_eq!(
            (meta.pages[1].width_pt, meta.pages[1].height_pt),
            (800.0, 600.0)
        );
        assert_eq!(
            (meta.pages[2].width_pt, meta.pages[2].height_pt),
            (500.0, 700.0)
        );

        let byte_meta = parse_pdf_bytes(&pdf, "Fallback").unwrap();
        assert_eq!(byte_meta.title, meta.title);
        assert_eq!(byte_meta.pages, meta.pages);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parallel_reflow_extraction_preserves_order_over_twenty_four_pages() {
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write as _;

        let dir = std::env::temp_dir().join(format!("kindle-pdf-par-reflow-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("parallel_reflow.pdf");

        let total_pages = 24u32;
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets: HashMap<u32, usize> = HashMap::new();

        let mut push_obj = |pdf: &mut Vec<u8>, num: u32, body: &[u8]| {
            offsets.insert(num, pdf.len());
            pdf.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
            pdf.extend_from_slice(body);
            pdf.extend_from_slice(b"\nendobj\n");
        };

        push_obj(&mut pdf, 1, b"<< /Type /Catalog /Pages 2 0 R >>");
        let kids: String = (0..total_pages)
            .map(|i| format!("{} 0 R", 10 + i))
            .collect::<Vec<_>>()
            .join(" ");
        push_obj(
            &mut pdf,
            2,
            format!(
                "<< /Type /Pages /Kids [{kids}] /Count {total_pages} /MediaBox [0 0 612 792] >>"
            )
            .as_bytes(),
        );
        push_obj(
            &mut pdf,
            3,
            b"<< /Title (Parallel Book) /Author (Test Author) >>",
        );

        for i in 0..total_pages {
            let page_obj = 10 + i;
            let content_obj = 100 + i;
            push_obj(
                &mut pdf,
                page_obj,
                format!("<< /Type /Page /Parent 2 0 R /Contents {content_obj} 0 R >>").as_bytes(),
            );
            // Alternate uncompressed literal, Flate literal, and hex TJ streams
            let raw_cs = if i % 3 == 2 {
                // UTF-16BE hex string for "Marker" + literal index
                format!(
                    "BT /F1 12 Tf 72 720 Td [<FEFF0050006100670065> -250 ({:02} narrative text.)] TJ ET",
                    i + 1
                )
            } else {
                format!(
                    "BT /F1 12 Tf 72 720 Td (Page {:02} narrative text for parallel extraction.) Tj ET",
                    i + 1
                )
            };
            if i % 2 == 0 {
                let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
                enc.write_all(raw_cs.as_bytes()).unwrap();
                let comp = enc.finish().unwrap();
                let mut stream_body = format!(
                    "<< /Filter /FlateDecode /Length {} >>\nstream\n",
                    comp.len()
                )
                .into_bytes();
                stream_body.extend_from_slice(&comp);
                stream_body.extend_from_slice(b"\nendstream");
                push_obj(&mut pdf, content_obj, &stream_body);
            } else {
                let mut stream_body =
                    format!("<< /Length {} >>\nstream\n", raw_cs.len()).into_bytes();
                stream_body.extend_from_slice(raw_cs.as_bytes());
                stream_body.extend_from_slice(b"\nendstream");
                push_obj(&mut pdf, content_obj, &stream_body);
            }
        }

        let max_num = 100 + total_pages - 1;
        let xref_off = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n", max_num + 1).as_bytes());
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for num in 1..=max_num {
            if let Some(&off) = offsets.get(&num) {
                pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
            } else {
                pdf.extend_from_slice(b"0000000000 65535 f \n");
            }
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R /Info 3 0 R >>\nstartxref\n{xref_off}\n%%EOF\n",
                max_num + 1
            )
            .as_bytes(),
        );
        fs::write(&pdf_path, &pdf).unwrap();

        let book = extract_pdf_text_as_book(&pdf_path, "Fallback").unwrap();
        assert_eq!(book.title, "Parallel Book");
        assert_eq!(book.chapters.len(), 3); // 24 pages in 10-page chunks: 1-10, 11-20, 21-24
        let combined: String = book
            .chapters
            .iter()
            .map(|c| c.body_xhtml.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let mut last_pos = 0usize;
        for i in 1..=total_pages {
            let needle = format!("Page {i:02}");
            let pos = combined[last_pos..]
                .find(&needle)
                .unwrap_or_else(|| panic!("missing {needle} in exact order"));
            last_pos += pos + needle.len();
        }

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn reflow_reconstructs_paragraphs_strips_headers_folios_dehyphenates_and_embeds_figures() {
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write as _;

        fn zlib(data: &[u8]) -> Vec<u8> {
            let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
            enc.write_all(data).unwrap();
            enc.finish().unwrap()
        }

        let dir = std::env::temp_dir().join(format!("kindle-pdf-reflow-hw6-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("academic_torture.pdf");

        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets: HashMap<u32, usize> = HashMap::new();
        let mut push_obj = |pdf: &mut Vec<u8>, num: u32, body: &[u8]| {
            offsets.insert(num, pdf.len());
            pdf.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
            pdf.extend_from_slice(body);
            pdf.extend_from_slice(b"\nendobj\n");
        };

        push_obj(
            &mut pdf,
            1,
            b"<< /Type /Catalog /Pages 2 0 R /Outlines 30 0 R >>",
        );
        push_obj(
            &mut pdf,
            2,
            b"<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R] /Count 4 /MediaBox [0 0 612 792] >>",
        );
        push_obj(
            &mut pdf,
            3,
            b"<< /Title (Reflow Torture Monograph) /Author (Dr. Elena Vance) >>",
        );
        push_obj(
            &mut pdf,
            4,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman >>",
        );
        push_obj(
            &mut pdf,
            5,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Times-Bold >>",
        );
        push_obj(
            &mut pdf,
            6,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Times-Italic >>",
        );

        // Embedded 120x90 Flate RGB figure XObject (obj 7)
        let mut rgb_raw = vec![0u8; 120 * 90 * 3];
        for (idx, px) in rgb_raw.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            px[0] = (idx % 251) as u8;
            px[1] = 120;
            px[2] = 200;
        }
        let img_comp = zlib(&rgb_raw);
        let mut img_obj = format!(
            "<< /Type /XObject /Subtype /Image /Width 120 /Height 90 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
            img_comp.len()
        )
        .into_bytes();
        img_obj.extend_from_slice(&img_comp);
        img_obj.extend_from_slice(b"\nendstream");
        push_obj(&mut pdf, 7, &img_obj);

        // Page 1 (obj 10, contents 20): running header, outline-deduped heading, wrapped + hyphenated
        // prose, embedded figure + Figure 1 caption, mid-sentence break at bottom of page, folio "- 1 -"
        let p1 = concat!(
            "BT /F3 9 Tf 72 756 Td (Vance & Sterling - Reflow Torture Monograph) Tj ET\n",
            "BT /F2 14 Tf 72 716 Td (2. Hierarchical Layout Trees and Figure Placement) Tj ET\n",
            "BT /F1 11 Tf 72 692 Td (Structured containers decode multi-col-) Tj ET\n",
            "BT /F1 11 Tf 72 677 Td (umn text occu-) Tj ET\n",
            "BT /F1 11 Tf 72 662 Td (pying Re-) Tj ET\n",
            "BT /F1 11 Tf 72 647 Td (flowable pages cleanly.) Tj ET\n",
            "q 240 0 0 180 186 450 cm /Im0 Do Q\n",
            "BT /F3 9.5 Tf 150 432 Td (Figure 1: Four-stage layout pipeline.) Tj ET\n",
            "BT /F1 11 Tf 72 404 Td (Running headers and folio numerals) Tj ET\n",
            "BT /F1 10 Tf 296 42 Td (- 1 -) Tj ET\n",
        );

        // Page 2 (obj 11, contents 21): cross-page continuation, subheadings 2.1 & 2.1.1, indent break, folio "- 2 -"
        let p2 = concat!(
            "BT /F3 9 Tf 72 756 Td (Vance & Sterling - Reflow Torture Monograph) Tj ET\n",
            "BT /F1 11 Tf 72 716 Td (are stripped seamlessly across page boundaries.) Tj ET\n",
            "BT /F2 14 Tf 72 680 Td (2.1 Table Preservation and Mathematical Typesetting) Tj ET\n",
            "BT /F1 11 Tf 72 656 Td (First paragraph under subheading with normal margin and long line width to test indent breaks.) Tj ET\n",
            "BT /F1 11 Tf 96 641 Td (Second paragraph signaled strictly by first-line indent.) Tj ET\n",
            "BT /F2 12 Tf 72 612 Td (2.1.1 Nested Subsection Heading) Tj ET\n",
            "BT /F1 11 Tf 72 590 Td (Body prose inside nested subsection.) Tj ET\n",
            "BT /F1 10 Tf 296 42 Td (- 2 -) Tj ET\n",
        );

        // Page 3 (obj 12, contents 22): two-column layout + "Page 3 of 4" folio
        let p3 = concat!(
            "BT /F3 9 Tf 72 756 Td (Vance & Sterling - Reflow Torture Monograph) Tj ET\n",
            "BT /F2 14 Tf 54 716 Td (3. Two-Column Layout) Tj ET\n",
            "BT /F1 11 Tf 54 680 Td (LEFT_ONE alpha beta gamma) Tj ET\n",
            "BT /F1 11 Tf 54 665 Td (LEFT_TWO delta epsilon zeta) Tj ET\n",
            "BT /F1 11 Tf 54 650 Td (LEFT_THREE eta theta iota) Tj ET\n",
            "BT /F1 11 Tf 54 635 Td (LEFT_FOUR kappa lambda mu) Tj ET\n",
            "BT /F1 11 Tf 54 620 Td (LEFT_FIVE nu xi omicron) Tj ET\n",
            "BT /F1 11 Tf 54 605 Td (LEFT_SIX pi rho sigma.) Tj ET\n",
            "BT /F1 11 Tf 330 680 Td (RIGHT_ONE tau upsilon phi) Tj ET\n",
            "BT /F1 11 Tf 330 665 Td (RIGHT_TWO chi psi omega) Tj ET\n",
            "BT /F1 11 Tf 330 650 Td (RIGHT_THREE first second) Tj ET\n",
            "BT /F1 11 Tf 330 635 Td (RIGHT_FOUR third fourth) Tj ET\n",
            "BT /F1 11 Tf 330 620 Td (RIGHT_FIVE fifth sixth) Tj ET\n",
            "BT /F1 11 Tf 330 605 Td (RIGHT_SIX seventh eighth.) Tj ET\n",
            "BT /F1 10 Tf 280 42 Td (Page 3 of 4) Tj ET\n",
        );

        // Page 4 (obj 13, contents 23): Roman numeral folio "iv" + multi-span same-baseline Tj joining
        let p4 = concat!(
            "BT /F3 9 Tf 72 756 Td (Vance & Sterling - Reflow Torture Monograph) Tj ET\n",
            "BT /F1 11 Tf 72 716 Td (Closing remarks on page four.) Tj ET\n",
            "BT /F1 11 Tf 72 701 Td (Still part) Tj 60 0 Td (of the closing) Tj 80 0 Td (remarks paragraph.) Tj ET\n",
            "BT /F1 10 Tf 296 42 Td (iv) Tj ET\n",
        );

        for (idx, content) in [p1, p2, p3, p4].iter().enumerate() {
            let page_obj = 10 + idx as u32;
            let cs_obj = 20 + idx as u32;
            let res = if idx == 0 {
                "<< /Font << /F1 4 0 R /F2 5 0 R /F3 6 0 R >> /XObject << /Im0 7 0 R >> >>"
            } else {
                "<< /Font << /F1 4 0 R /F2 5 0 R /F3 6 0 R >> >>"
            };
            push_obj(
                &mut pdf,
                page_obj,
                format!("<< /Type /Page /Parent 2 0 R /Resources {res} /Contents {cs_obj} 0 R >>")
                    .as_bytes(),
            );
            let comp = zlib(content.as_bytes());
            let mut body = format!(
                "<< /Filter /FlateDecode /Length {} >>\nstream\n",
                comp.len()
            )
            .into_bytes();
            body.extend_from_slice(&comp);
            body.extend_from_slice(b"\nendstream");
            push_obj(&mut pdf, cs_obj, &body);
        }

        // /Outlines: Ch 1 points to Page 1 with shortened title; Ch 2 points to Page 3
        push_obj(
            &mut pdf,
            30,
            b"<< /Type /Outlines /First 31 0 R /Last 32 0 R /Count 2 >>",
        );
        push_obj(
            &mut pdf,
            31,
            b"<< /Title (2. Hierarchical Layout Trees) /Parent 30 0 R /Next 32 0 R /Dest [10 0 R /Fit] >>",
        );
        push_obj(
            &mut pdf,
            32,
            b"<< /Title (3. Two-Column Layout) /Parent 30 0 R /Prev 31 0 R /Dest [12 0 R /Fit] >>",
        );

        let max_num = 32u32;
        let xref_off = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n", max_num + 1).as_bytes());
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for num in 1..=max_num {
            if let Some(&off) = offsets.get(&num) {
                pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
            } else {
                pdf.extend_from_slice(b"0000000000 65535 f \n");
            }
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R /Info 3 0 R >>\nstartxref\n{xref_off}\n%%EOF\n",
                max_num + 1
            )
            .as_bytes(),
        );
        fs::write(&pdf_path, &pdf).unwrap();

        let book = extract_pdf_text_as_book(&pdf_path, "Fallback").unwrap();
        assert_eq!(book.chapters.len(), 2);

        let ch1 = &book.chapters[0].body_xhtml;
        let ch2 = &book.chapters[1].body_xhtml;
        let all_xhtml = format!("{ch1}\n{ch2}");

        // 1. Running headers and all folio formats must be completely stripped
        assert!(
            !all_xhtml.contains("Vance &amp; Sterling"),
            "running header leaked:\n{all_xhtml}"
        );
        assert!(!all_xhtml.contains("- 1 -"), "folio 1 leaked:\n{all_xhtml}");
        assert!(!all_xhtml.contains("- 2 -"), "folio 2 leaked:\n{all_xhtml}");
        assert!(
            !all_xhtml.contains("Page 3 of 4"),
            "folio 3 leaked:\n{all_xhtml}"
        );
        assert!(
            !all_xhtml.contains("<p>iv</p>"),
            "roman folio leaked:\n{all_xhtml}"
        );

        // 2. Outline heading deduplicated into a single promoted <h1>
        assert!(
            ch1.contains("<h1>2. Hierarchical Layout Trees and Figure Placement</h1>"),
            "expected promoted fuller <h1>:\n{ch1}"
        );
        assert_eq!(
            ch1.matches("Hierarchical Layout Trees").count(),
            1,
            "chapter heading must not be duplicated:\n{ch1}"
        );

        // 3. Dehyphenated wrapped lines merged into a single chapter-lead paragraph
        assert!(
            ch1.contains("<p class=\"chapter-lead\">Structured containers decode multi-column text occupying Reflowable pages cleanly.</p>"),
            "expected dehyphenated merged paragraph:\n{ch1}"
        );

        // 4. Embedded Flate RGB figure paired with Figure 1 caption
        assert!(
            ch1.contains("<figure><img src=\"images/pdf_fig_0_0.jpg\" alt=\"Figure 1: Four-stage layout pipeline.\"/><figcaption>Figure 1: Four-stage layout pipeline.</figcaption></figure>"),
            "expected embedded <figure> with <figcaption>:\n{ch1}"
        );
        assert!(
            book.images
                .iter()
                .any(|img| img.href == "images/pdf_fig_0_0.jpg" && !img.bytes.is_empty()),
            "missing extracted figure bytes in book.images"
        );
        assert!(
            book.cover_href.is_none(),
            "interior figure must not be stolen as book cover"
        );

        // 5. Cross-page sentence continuation merged seamlessly
        assert!(
            ch1.contains("<p>Running headers and folio numerals are stripped seamlessly across page boundaries.</p>"),
            "expected cross-page merged sentence:\n{ch1}"
        );

        // 6. Subheadings emitted as <h2> and <h3>, indent paragraph break preserved
        assert!(
            ch1.contains("<h2>2.1 Table Preservation and Mathematical Typesetting</h2>"),
            "expected <h2> subheading:\n{ch1}"
        );
        assert!(
            ch1.contains("<p>Second paragraph signaled strictly by first-line indent.</p>"),
            "expected indent paragraph break:\n{ch1}"
        );
        assert!(
            ch1.contains("<h3>2.1.1 Nested Subsection Heading</h3>"),
            "expected <h3> sub-subheading:\n{ch1}"
        );

        // 7. Two-column reading order: LEFT_SIX precedes RIGHT_ONE, and multi-span same-line Tj joins cleanly
        let left_end = ch2.find("LEFT_SIX").expect("missing LEFT_SIX");
        let right_start = ch2.find("RIGHT_ONE").expect("missing RIGHT_ONE");
        assert!(
            left_end < right_start,
            "two-column layout must read left column before right column:\n{ch2}"
        );
        assert!(
            ch2.contains("Still part of the closing remarks paragraph."),
            "same-baseline multi-span Tj calls must join with spaces:\n{ch2}"
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn adversarial_pdf_fixtures_reflow_and_print_replica_end_to_end() {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let academic_pdf = manifest_dir
            .join("adversarial-fixtures/01-pdf-comics/05-pdf-academic-paper-NOT-comic.pdf");
        let ocr_pdf = manifest_dir
            .join("adversarial-fixtures/01-pdf-comics/06-pdf-scanned-ocr-book-NOT-comic.pdf");
        let onebit_pdf = manifest_dir
            .join("adversarial-fixtures/05-kfx-complete-features/36-pdf-1bit-scanned-book.pdf");
        if !academic_pdf.exists() || !ocr_pdf.exists() {
            return;
        }

        let dir = std::env::temp_dir().join(format!("kindle-pdf-adv-hw6-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        // --- Part 1: Reflowable PDF reconstruction on 05-pdf-academic-paper-NOT-comic.pdf ---
        let book = extract_pdf_text_as_book(&academic_pdf, "Academic").unwrap();
        assert_eq!(book.chapters.len(), 5, "expected 5 outline chapters");
        let full_xhtml: String = book
            .chapters
            .iter()
            .map(|c| c.body_xhtml.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !full_xhtml.contains("Vance &amp; Sterling — Digital E-Ink"),
            "running header leaked into reflow output"
        );
        for n in 1..=8 {
            let folio = format!("- {n} -");
            assert!(
                !full_xhtml.contains(&folio),
                "folio '{folio}' leaked into reflow output"
            );
        }
        let ch2 = &book.chapters[2].body_xhtml;
        assert!(
            ch2.contains("<h1>2. Hierarchical Layout Trees and Figure Placement</h1>"),
            "expected deduped fuller <h1> in ch2:\n{ch2}"
        );
        assert_eq!(
            ch2.matches("2. Hierarchical Layout Trees").count(),
            1,
            "duplicate chapter title in ch2:\n{ch2}"
        );
        assert!(
            ch2.contains("<p class=\"chapter-lead\">Structured e-book containers encode reading order independently of physical pagination. Below, Figure 1 illustrates the four-stage transformation pipeline from raw input sources through optical cleanup, structural analysis, and binary container packaging.</p>"),
            "expected cleanly merged opening paragraph in ch2:\n{ch2}"
        );
        assert!(
            ch2.contains("<figure><img src=\"images/pdf_fig_2_0.jpg\""),
            "expected embedded Figure 1 in ch2:\n{ch2}"
        );
        assert!(
            ch2.contains("<figcaption>Figure 1: Four-stage E-Ink document pipeline"),
            "expected Figure 1 figcaption in ch2:\n{ch2}"
        );
        assert!(
            ch2.contains("<h2>2.1 Table Preservation and Mathematical Typesetting</h2>"),
            "expected <h2> subheading in ch2:\n{ch2}"
        );
        assert!(
            book.cover_href.is_none(),
            "Figure 1 from page 3 must not be stolen as book cover"
        );

        let reflow_kfx = dir.join("05b-reflow.kfx");
        let id_reflow = Uuid::new_v4().to_string();
        compile_pdf_reflow_to_kfx_with_sidecars(
            &academic_pdf,
            &reflow_kfx,
            "",
            "",
            &id_reflow,
            None,
            |_, _| {},
        )
        .unwrap();
        assert!(fs::metadata(&reflow_kfx).unwrap().len() > 10_000);

        // --- Part 2: Print Replica KFX high-DPI exact-integer canvas + white 3:4 side bars + thumbnails ---
        let mut cases: Vec<(&Path, i64, i64, i64, i64, i64, i64)> = vec![
            (academic_pdf.as_path(), 612, 792, 2448, 3168, 2448, 0),
            (ocr_pdf.as_path(), 500, 700, 2000, 2800, 2100, 50),
        ];
        if onebit_pdf.exists() {
            cases.push((onebit_pdf.as_path(), 600, 750, 2400, 3000, 2400, 0));
        }

        for (idx, (path, exp_pt_w, exp_pt_h, exp_cw, exp_ch, exp_fw, exp_pad)) in
            cases.into_iter().enumerate()
        {
            let out_kfx = dir.join(format!("print_replica_{idx}.kfx"));
            let id = Uuid::new_v4().to_string();
            let summary = compile_pdf_to_kfx(path, &out_kfx, "", "", &id, None, |_, _| {}).unwrap();
            assert!(summary.pages >= 6);

            let c = KfxContainer::deserialize(&fs::read(&out_kfx).unwrap()).unwrap();
            // No $550 location_map on Print Replica
            assert!(c.root_ion(550).is_none());

            // $585 includes yj_thumbnails_present v1.0
            let feats: Vec<&str> = c
                .root_ion(585)
                .unwrap()
                .field(590)
                .unwrap()
                .as_list()
                .unwrap()
                .iter()
                .filter_map(|f| f.field(492).and_then(IonValue::as_str))
                .collect();
            assert!(
                feats.contains(&"yj_thumbnails_present"),
                "missing yj_thumbnails_present in {feats:?}"
            );

            // $490 kindle_ebook_metadata includes user_visible_labeling = page_exclusive
            let ebook_cat = c
                .root_ion(490)
                .unwrap()
                .field(491)
                .unwrap()
                .as_list()
                .unwrap()
                .iter()
                .find(|cat| {
                    cat.field(495).and_then(IonValue::as_str) == Some("kindle_ebook_metadata")
                })
                .unwrap()
                .field(258)
                .unwrap()
                .as_list()
                .unwrap();
            assert!(ebook_cat.iter().any(|kv| {
                kv.field(492).and_then(IonValue::as_str) == Some("user_visible_labeling")
                    && kv.field(307).and_then(IonValue::as_str) == Some("page_exclusive")
            }));

            // Check page 0 resource ($164 e0), thumbnail ($214 e0_thumb), section ($260 c0), storyline ($259 l0)
            let e0_sid = c.symtab.lookup("e0").unwrap();
            let e0 = c.entity_ion(164, e0_sid).unwrap();
            assert_eq!(e0.field(422).and_then(IonValue::as_i64), Some(exp_pt_w));
            assert_eq!(e0.field(423).and_then(IonValue::as_i64), Some(exp_pt_h));
            let thumb_ref = e0.field(214).expect("e0 must carry $214 thumbnail");
            let t0_sid = match thumb_ref {
                IonValue::Annotated(ann, inner) => {
                    assert_eq!(ann.as_slice(), &[164]);
                    inner.as_symbol().unwrap()
                }
                _ => panic!("$214 must be $164-annotated symbol"),
            };
            let t0 = c.entity_ion(164, t0_sid).unwrap();
            let tw = t0.field(422).and_then(IonValue::as_i64).unwrap();
            let th = t0.field(423).and_then(IonValue::as_i64).unwrap();
            assert!((1..=160).contains(&tw) && (1..=240).contains(&th));

            let c0_sid = c.symtab.lookup("c0").unwrap();
            let tpl0 = &c
                .entity_ion(260, c0_sid)
                .unwrap()
                .field(141)
                .unwrap()
                .as_list()
                .unwrap()[0];
            assert_eq!(tpl0.field(66).and_then(IonValue::as_i64), Some(exp_fw));
            assert_eq!(tpl0.field(67).and_then(IonValue::as_i64), Some(exp_ch));
            assert!(
                tpl0.field(434).is_none(),
                "Print Replica must not emit comic virtual_panel ($434)"
            );

            let l0_sid = c.symtab.lookup("l0").unwrap();
            let box0 = &c
                .entity_ion(259, l0_sid)
                .unwrap()
                .field(146)
                .unwrap()
                .as_list()
                .unwrap()[0];
            assert_eq!(box0.field(56).and_then(IonValue::as_i64), Some(exp_fw));
            assert_eq!(box0.field(57).and_then(IonValue::as_i64), Some(exp_ch));
            let img0 = &box0.field(146).unwrap().as_list().unwrap()[0];
            if exp_pad > 0 {
                let bg_sid = box0.field(157).and_then(IonValue::as_symbol).unwrap();
                let bg_st = c.entity_ion(157, bg_sid).unwrap();
                assert_eq!(
                    bg_st.field(70).and_then(IonValue::as_i64),
                    Some(0xFFFF_FFFF)
                );
                let pos_sid = img0.field(157).and_then(IonValue::as_symbol).unwrap();
                let pos_st = c.entity_ion(157, pos_sid).unwrap();
                assert_eq!(
                    pos_st
                        .field(59)
                        .and_then(|v| v.field(307))
                        .and_then(IonValue::as_i64),
                    Some(exp_pad)
                );
                assert_eq!(
                    pos_st
                        .field(56)
                        .and_then(|v| v.field(307))
                        .and_then(IonValue::as_i64),
                    Some(exp_cw)
                );
                assert_eq!(
                    pos_st
                        .field(57)
                        .and_then(|v| v.field(307))
                        .and_then(IonValue::as_i64),
                    Some(exp_ch)
                );
            } else {
                assert_eq!(img0.field(56).and_then(IonValue::as_i64), Some(exp_cw));
                assert_eq!(img0.field(57).and_then(IonValue::as_i64), Some(exp_ch));
            }
        }

        let _ = fs::remove_dir_all(dir);
    }
}
