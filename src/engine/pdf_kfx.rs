use crate::engine::{
    doc_formats::{
        NormalizedBook, NormalizedChapter, NormalizedImage, write_normalized_book_as_staged_epub,
        xml_escape,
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
use flate2::read::ZlibDecoder;
use image::{Rgb, RgbImage};
use std::{
    collections::HashMap,
    fs,
    io::{Cursor, Read as _},
    path::{Path, PathBuf},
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

#[cfg_attr(not(test), allow(dead_code))]
pub fn inspect_pdf(path: &Path, fallback_title: &str) -> Result<PdfMetadata> {
    let data = fs::read(path).with_context(|| format!("Couldn't read PDF {}", path.display()))?;
    parse_pdf_bytes(&data, fallback_title)
}

/// Single-read PDF inspection returning both structural metadata and the optional embedded cover JPEG.
pub fn inspect_pdf_with_cover(
    path: &Path,
    fallback_title: &str,
) -> Result<(PdfMetadata, Option<Vec<u8>>)> {
    let data = fs::read(path).with_context(|| format!("Couldn't read PDF {}", path.display()))?;
    let meta = parse_pdf_bytes(&data, fallback_title)?;
    let cover = extract_first_embedded_jpeg(&data);
    Ok((meta, cover))
}

#[inline]
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    let first = needle[0];
    let mut i = 0usize;
    let last = haystack.len() - needle.len();
    while i <= last {
        if haystack[i] == first && &haystack[i..i + needle.len()] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[inline]
fn rfind_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    let first = needle[0];
    let mut i = haystack.len() - needle.len();
    loop {
        if haystack[i] == first && &haystack[i..i + needle.len()] == needle {
            return Some(i);
        }
        if i == 0 {
            return None;
        }
        i -= 1;
    }
}

fn has_encrypt_marker(data: &[u8]) -> bool {
    let mut pos = 0usize;
    while let Some(rel) = find_subslice(&data[pos..], b"/Encrypt") {
        let after = pos + rel + 8;
        if let Some(&next) = data.get(after)
            && (next == b' '
                || next == b'\n'
                || next == b'\r'
                || (next == b'<' && data.get(after + 1) == Some(&b'<')))
        {
            return true;
        }
        pos = after;
    }
    false
}

fn find_ref_after_bytes(data: &[u8], key: &[u8]) -> Option<u32> {
    let pos = rfind_subslice(data, key)?;
    let after_start = pos + key.len();
    let after_end = (after_start + 64).min(data.len());
    let snippet = String::from_utf8_lossy(&data[after_start..after_end]);
    parse_first_indirect_ref(snippet.trim_start())
}

/// Pure-Rust PDF structural parser extracting `/Info` metadata, exact page tree `/MediaBox` +
/// `/CropBox` + `/Rotate` boxes, and `/Outlines` bookmarks while rejecting encrypted PDFs.
/// Scans raw `&[u8]` directly without converting binary streams to a giant UTF-8 String.
pub fn parse_pdf_bytes(data: &[u8], fallback_title: &str) -> Result<PdfMetadata> {
    if !data.windows(5).take(1024).any(|w| w == b"%PDF-") {
        bail!("Not a valid PDF file.");
    }
    // Reject encrypted PDFs cleanly
    if has_encrypt_marker(data) {
        bail!("Encrypted or DRM-protected PDFs are not supported.");
    }

    // Index indirect objects `N M obj ... endobj` directly from raw bytes (stripping binary streams)
    let objects = parse_indirect_objects_bytes(data);

    // Extract /Info metadata
    let mut title = String::new();
    let mut author = String::new();
    let mut subject = String::new();
    if let Some(info_num) = find_ref_after_bytes(data, b"/Info")
        && let Some(info_body) = objects.get(&info_num)
    {
        if let Some(t) = extract_pdf_string_field(info_body, "/Title") {
            title = t;
        }
        if let Some(a) = extract_pdf_string_field(info_body, "/Author") {
            author = a;
        }
        if let Some(s) = extract_pdf_string_field(info_body, "/Subject") {
            subject = s;
        }
    }
    if title.is_empty() {
        title = fallback_title.to_owned();
    }

    // Walk /Catalog -> /Pages -> /Kids preserving inherited /MediaBox and /Rotate
    let mut pages: Vec<PdfPageBox> = Vec::new();
    let mut page_obj_to_idx: HashMap<u32, usize> = HashMap::new();

    let catalog_num = find_ref_after_bytes(data, b"/Root").or_else(|| {
        objects
            .iter()
            .find(|(_, body)| body.contains("/Type") && body.contains("/Catalog"))
            .map(|(&num, _)| num)
    });

    if let Some(cat_num) = catalog_num
        && let Some(cat_body) = objects.get(&cat_num)
        && let Some(pages_root) = find_ref_after(cat_body, "/Pages")
    {
        let mut visited = std::collections::HashSet::new();
        walk_pdf_pages_tree(
            pages_root,
            &objects,
            (DEFAULT_PAGE_W_PT, DEFAULT_PAGE_H_PT),
            0,
            &mut visited,
            &mut pages,
            &mut page_obj_to_idx,
        );
    }

    // Fallback: scan /Type /Page objects in object-number order if tree walk found 0 pages
    if pages.is_empty() {
        let mut page_nums: Vec<u32> = objects
            .iter()
            .filter(|(_, body)| is_leaf_page_object(body))
            .map(|(&num, _)| num)
            .collect();
        page_nums.sort_unstable();
        for num in page_nums {
            let body = &objects[&num];
            let (w, h) = extract_pdf_box(body, "/CropBox")
                .or_else(|| extract_pdf_box(body, "/MediaBox"))
                .unwrap_or((DEFAULT_PAGE_W_PT, DEFAULT_PAGE_H_PT));
            let rot = extract_pdf_int(body, "/Rotate").unwrap_or(0) as i32;
            let (ew, eh) = apply_rotation_dims(w, h, rot);
            page_obj_to_idx.insert(num, pages.len());
            pages.push(PdfPageBox {
                width_pt: ew,
                height_pt: eh,
                rotation: rot,
            });
        }
    }

    if pages.is_empty() {
        bail!("This PDF contains no readable pages.");
    }

    // Parse /Outlines bookmarks
    let mut outlines = Vec::new();
    if let Some(cat_num) = catalog_num
        && let Some(cat_body) = objects.get(&cat_num)
        && let Some(outlines_root) = find_ref_after(cat_body, "/Outlines")
        && let Some(root_body) = objects.get(&outlines_root)
        && let Some(first) = find_ref_after(root_body, "/First")
    {
        let mut seen = std::collections::HashSet::new();
        walk_pdf_outlines(first, &objects, &page_obj_to_idx, &mut seen, &mut outlines);
    }

    let page_count = pages.len();
    Ok(PdfMetadata {
        title,
        author,
        subject,
        page_count,
        pages,
        outlines,
    })
}

fn parse_indirect_objects_bytes(bytes: &[u8]) -> HashMap<u32, String> {
    let mut map = HashMap::new();
    let mut i = 0usize;
    while i < bytes.len() {
        // Scan for digits + space + digits + space + "obj"
        if bytes[i].is_ascii_digit()
            && (i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b'\n')
        {
            let num_start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let num_end = i;
            if i < bytes.len() && bytes[i].is_ascii_whitespace() {
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                let gen_start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                let gen_end = i;
                if gen_end > gen_start && i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    if bytes[i..].starts_with(b"obj")
                        && bytes
                            .get(i + 3)
                            .is_none_or(|b| b.is_ascii_whitespace() || *b == b'<' || *b == b'[')
                    {
                        let body_start = i + 3;
                        if let Some(end_rel) = find_subslice(&bytes[body_start..], b"endobj") {
                            if let Ok(num_str) = std::str::from_utf8(&bytes[num_start..num_end])
                                && let Ok(obj_num) = num_str.parse::<u32>()
                            {
                                // Exclude raw binary stream payloads before UTF-8 conversion
                                let raw_body = &bytes[body_start..body_start + end_rel];
                                let dict_only =
                                    if let Some(spos) = find_subslice(raw_body, b"stream") {
                                        &raw_body[..spos]
                                    } else {
                                        raw_body
                                    };
                                map.insert(
                                    obj_num,
                                    String::from_utf8_lossy(dict_only).into_owned(),
                                );
                            }
                            i = body_start + end_rel + 6;
                            continue;
                        }
                    }
                }
            }
        }
        i += 1;
    }
    map
}

fn is_leaf_page_object(body: &str) -> bool {
    let mut rest = body;
    while let Some(pos) = rest.find("/Type") {
        let after = rest[pos + 5..].trim_start();
        if let Some(rem) = after.strip_prefix("/Page")
            && !rem.starts_with('s')
            && rem
                .as_bytes()
                .first()
                .is_none_or(|b| !b.is_ascii_alphabetic())
        {
            return true;
        }
        rest = &rest[pos + 5..];
    }
    false
}

fn is_pages_node(body: &str) -> bool {
    let mut rest = body;
    while let Some(pos) = rest.find("/Type") {
        let after = rest[pos + 5..].trim_start();
        if let Some(rem) = after.strip_prefix("/Pages")
            && rem
                .as_bytes()
                .first()
                .is_none_or(|b| !b.is_ascii_alphabetic())
        {
            return true;
        }
        rest = &rest[pos + 5..];
    }
    false
}

fn find_ref_after(text: &str, key: &str) -> Option<u32> {
    let pos = text.rfind(key)?;
    let after = text[pos + key.len()..].trim_start();
    parse_first_indirect_ref(after)
}

fn parse_first_indirect_ref(s: &str) -> Option<u32> {
    let mut parts = s.split_whitespace();
    let num = parts.next()?.parse::<u32>().ok()?;
    let _gen = parts.next()?.parse::<u32>().ok()?;
    let r = parts.next()?;
    if r == "R" || r.starts_with("R/") || r.starts_with("R>") || r.starts_with("R]") {
        Some(num)
    } else {
        None
    }
}

fn parse_kids_refs(body: &str) -> Vec<u32> {
    let Some(pos) = body.find("/Kids") else {
        return Vec::new();
    };
    let after = &body[pos + 5..];
    let Some(open) = after.find('[') else {
        return Vec::new();
    };
    let Some(close) = after[open + 1..].find(']') else {
        return Vec::new();
    };
    let inner = &after[open + 1..open + 1 + close];
    let tokens: Vec<&str> = inner.split_whitespace().collect();
    let mut refs = Vec::new();
    let mut i = 0usize;
    while i + 2 < tokens.len() {
        if tokens[i + 2] == "R"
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

fn extract_pdf_box(body: &str, key: &str) -> Option<(f64, f64)> {
    let pos = body.find(key)?;
    let after = &body[pos + key.len()..];
    let open = after.find('[')?;
    let close = after[open + 1..].find(']')?;
    let nums: Vec<f64> = after[open + 1..open + 1 + close]
        .split_whitespace()
        .filter_map(|t| t.parse::<f64>().ok())
        .collect();
    if nums.len() >= 4 {
        let w = (nums[2] - nums[0]).abs();
        let h = (nums[3] - nums[1]).abs();
        if w > 1.0 && h > 1.0 {
            return Some((w, h));
        }
    }
    None
}

fn extract_pdf_int(body: &str, key: &str) -> Option<i64> {
    let pos = body.find(key)?;
    let after = body[pos + key.len()..].trim_start();
    let tok: String = after
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    tok.parse::<i64>().ok()
}

fn extract_pdf_string_field(body: &str, key: &str) -> Option<String> {
    let pos = body.find(key)?;
    let after = body[pos + key.len()..].trim_start();
    if let Some(rest) = after.strip_prefix('(') {
        let mut out = String::new();
        let mut chars = rest.chars();
        let mut depth = 1usize;
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => {
                    if let Some(esc) = chars.next() {
                        match esc {
                            'n' => out.push('\n'),
                            'r' => out.push('\r'),
                            't' => out.push('\t'),
                            c => out.push(c),
                        }
                    }
                }
                '(' => {
                    depth += 1;
                    out.push('(');
                }
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    out.push(')');
                }
                c => out.push(c),
            }
        }
        let clean = out.trim().to_owned();
        (!clean.is_empty()).then_some(clean)
    } else if let Some(rest) = after.strip_prefix('<') {
        let end = rest.find('>')?;
        let hex_clean: String = rest[..end].chars().filter(|c| !c.is_whitespace()).collect();
        let bytes = hex::decode(hex_clean).ok()?;
        let decoded = if bytes.starts_with(&[0xFE, 0xFF]) && bytes.len() >= 4 {
            let units: Vec<u16> = bytes[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&c| u16::from_be_bytes(c))
                .collect();
            String::from_utf16_lossy(&units)
        } else {
            String::from_utf8_lossy(&bytes).into_owned()
        };
        let clean = decoded.trim().to_owned();
        (!clean.is_empty()).then_some(clean)
    } else {
        None
    }
}

fn apply_rotation_dims(w: f64, h: f64, rot: i32) -> (f64, f64) {
    let r = rot.rem_euclid(360);
    if r == 90 || r == 270 { (h, w) } else { (w, h) }
}

fn walk_pdf_pages_tree(
    node_num: u32,
    objects: &HashMap<u32, String>,
    inherited_box: (f64, f64),
    inherited_rot: i32,
    visited: &mut std::collections::HashSet<u32>,
    pages: &mut Vec<PdfPageBox>,
    page_obj_to_idx: &mut HashMap<u32, usize>,
) {
    if !visited.insert(node_num) {
        return;
    }
    let Some(body) = objects.get(&node_num) else {
        return;
    };
    let cur_box = extract_pdf_box(body, "/CropBox")
        .or_else(|| extract_pdf_box(body, "/MediaBox"))
        .unwrap_or(inherited_box);
    let cur_rot = extract_pdf_int(body, "/Rotate")
        .map(|v| v as i32)
        .unwrap_or(inherited_rot);

    if is_pages_node(body) {
        for kid in parse_kids_refs(body) {
            walk_pdf_pages_tree(
                kid,
                objects,
                cur_box,
                cur_rot,
                visited,
                pages,
                page_obj_to_idx,
            );
        }
    } else if is_leaf_page_object(body) {
        let (ew, eh) = apply_rotation_dims(cur_box.0, cur_box.1, cur_rot);
        page_obj_to_idx.insert(node_num, pages.len());
        pages.push(PdfPageBox {
            width_pt: ew,
            height_pt: eh,
            rotation: cur_rot,
        });
    }
}

fn walk_pdf_outlines(
    start_num: u32,
    objects: &HashMap<u32, String>,
    page_obj_to_idx: &HashMap<u32, usize>,
    seen: &mut std::collections::HashSet<u32>,
    out: &mut Vec<PdfOutlineItem>,
) {
    let mut cur = Some(start_num);
    while let Some(num) = cur {
        if !seen.insert(num) {
            break;
        }
        let Some(body) = objects.get(&num) else {
            break;
        };
        if let Some(title) = extract_pdf_string_field(body, "/Title") {
            let dest_page = extract_dest_page_obj(body, objects)
                .and_then(|obj| page_obj_to_idx.get(&obj).copied());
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

fn extract_dest_page_obj(body: &str, objects: &HashMap<u32, String>) -> Option<u32> {
    if let Some(pos) = body.find("/Dest") {
        let after = &body[pos + 5..];
        if let Some(open) = after.find('[')
            && let Some(r) = parse_first_indirect_ref(after[open + 1..].trim_start())
        {
            return Some(r);
        }
    }
    if let Some(pos) = body.find("/D") {
        let after = &body[pos + 2..];
        if let Some(open) = after.find('[')
            && let Some(r) = parse_first_indirect_ref(after[open + 1..].trim_start())
        {
            return Some(r);
        }
    }
    if let Some(action_ref) = find_ref_after(body, "/A")
        && let Some(action_body) = objects.get(&action_ref)
    {
        return extract_dest_page_obj(action_body, objects);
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

/// Compile a DRM-free PDF directly into a native Kindle **Print Replica PDF-backed KFX**
/// (`$565 pdf`, `$564 page_index`, `yj_fixed_layout: 2`, `yj_pdf_backed_fixed_layout` v2.0).
#[allow(clippy::too_many_arguments)]
pub fn compile_pdf_to_kfx<F>(
    pdf_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    mut progress: F,
) -> Result<ValidationSummary>
where
    F: FnMut(&str, f32),
{
    progress("Inspecting PDF structure & page boxes", 0.05);
    let pdf_bytes =
        fs::read(pdf_path).with_context(|| format!("Couldn't read PDF {}", pdf_path.display()))?;
    let pdf_len = pdf_bytes.len() as u64;
    let meta = parse_pdf_bytes(&pdf_bytes, title)?;
    // Free the full PDF buffer immediately; KfxContainer streams it directly from disk in 256 KiB chunks.
    drop(pdf_bytes);
    let total_pages = meta.page_count;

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

    let mut entities: Vec<KfxEntity> = Vec::new();
    let mut section_sids: Vec<u32> = Vec::with_capacity(total_pages);
    let mut positions: Vec<IonValue> = Vec::with_capacity(total_pages);
    let mut offsets: Vec<IonValue> = Vec::with_capacity(total_pages * 3 + 1);
    let mut contains: Vec<IonValue> = Vec::with_capacity(total_pages * 3 + 4);
    let mut dependencies: Vec<IonValue> = Vec::with_capacity(total_pages * 2 + 2);
    let mut page_eids: Vec<i64> = Vec::with_capacity(total_pages);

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

    let cover_jpg = make_pdf_cover_jpeg()?;
    entities.push(KfxEntity {
        ftype: 164,
        fid: Some(cover_res_sid),
        payload: EntityPayload::Ion(IonValue::Struct(vec![
            (161, IonValue::Symbol(285)),
            (162, IonValue::String("image/jpg".into())),
            (165, IonValue::String("resource/cover.jpg".into())),
            (422, IonValue::Int(300)),
            (423, IonValue::Int(420)),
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

    let mut cur_pid = 0i64;
    for (i, page_box) in meta.pages.iter().enumerate() {
        let sec_sid = symtab.intern(&format!("c{i}"));
        let story_sid = symtab.intern(&format!("l{i}"));
        let res_sid = symtab.intern(&format!("e{i}"));
        section_sids.push(sec_sid);

        let w_px = page_box.width_pt.round().max(100.0) as i128;
        let h_px = page_box.height_pt.round().max(100.0) as i128;
        let eid = 1000 + (i as i64) * 3;
        page_eids.push(eid);

        // $164 PDF page resource ($161: $565 pdf, $564 page_index: i)
        entities.push(KfxEntity {
            ftype: 164,
            fid: Some(res_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (161, IonValue::Symbol(565)), // pdf
                (162, IonValue::String("application/pdf".into())),
                (165, IonValue::String("resource/book.pdf".into())),
                (564, IonValue::Int(i as i128)), // 0-based PDF page_index
                (422, IonValue::Int(w_px)),
                (423, IonValue::Int(h_px)),
                (175, IonValue::Symbol(res_sid)),
            ])),
        });

        // $260 section
        entities.push(KfxEntity {
            ftype: 260,
            fid: Some(sec_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (174, IonValue::Symbol(sec_sid)),
                (
                    141,
                    IonValue::List(vec![IonValue::Struct(vec![
                        (155, IonValue::Int(eid as i128)),
                        (176, IonValue::Symbol(story_sid)),
                        (66, IonValue::Int(w_px)),
                        (67, IonValue::Int(h_px)),
                        (156, IonValue::Symbol(326)),
                        (140, IonValue::Symbol(320)),
                        (159, IonValue::Symbol(270)),
                    ])]),
                ),
            ])),
        });

        // $259 storyline
        entities.push(KfxEntity {
            ftype: 259,
            fid: Some(story_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (176, IonValue::Symbol(story_sid)),
                (
                    146,
                    IonValue::List(vec![IonValue::Struct(vec![
                        (155, IonValue::Int((eid + 1) as i128)),
                        (56, IonValue::Int(w_px)),
                        (57, IonValue::Int(h_px)),
                        (546, IonValue::Symbol(377)),
                        (156, IonValue::Symbol(323)),
                        (159, IonValue::Symbol(270)),
                        (
                            146,
                            IonValue::List(vec![IonValue::Struct(vec![
                                (155, IonValue::Int((eid + 2) as i128)),
                                (56, IonValue::Int(w_px)),
                                (57, IonValue::Int(h_px)),
                                (175, IonValue::Symbol(res_sid)),
                                (546, IonValue::Symbol(377)),
                                (159, IonValue::Symbol(271)),
                                (183, IonValue::Symbol(324)),
                            ])]),
                        ),
                    ])]),
                ),
            ])),
        });

        contains.extend([
            IonValue::Symbol(sec_sid),
            IonValue::Symbol(story_sid),
            IonValue::Symbol(res_sid),
        ]);
        dependencies.push(IonValue::Struct(vec![
            (155, IonValue::Symbol(sec_sid)),
            (254, IonValue::List(vec![IonValue::Symbol(res_sid)])),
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

        if i == 0 || (i + 1) == total_pages || i % 25 == 0 {
            progress(
                &format!(
                    "Building Print Replica PDF · page {} of {total_pages}",
                    i + 1
                ),
                0.15 + 0.55 * ((i + 1) as f32 / total_pages as f32),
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
    entities.push(KfxEntity {
        ftype: 585,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(
            590,
            IonValue::List(vec![
                feat("com.amazon.yjconversion", "yj_fixed_layout", 1),
                feat("com.amazon.yjconversion", "yj_pdf_support", 1),
                feat("com.amazon.yjconversion", "yj_pdf_backed_fixed_layout", 2),
                feat("com.amazon.yjconversion", "yj_textbook", 1),
                feat("com.amazon.yjconversion", "yj_graphical_highlights", 1),
                feat("SDK.Marker", "CanonicalFormat", 1),
            ]),
        )])),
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
        kv("language", IonValue::String("en".into())),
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
    if !meta.subject.is_empty() {
        title_entries.push(kv("description", IonValue::String(meta.subject.clone())));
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
                    (495, IonValue::String("book_navigation".into())),
                    (
                        258,
                        IonValue::List(vec![kv("pages", IonValue::Int(total_pages as i128))]),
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

    // $389 book_navigation: TOC (from PDF /Outlines) + real page_list + landmarks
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
    progress("Streaming Print Replica KFX to disk", 0.85);
    let mut container = KfxContainer {
        container_id,
        creator_app: "Kindle Thing".into(),
        creator_version: env!("CARGO_PKG_VERSION").into(),
        symtab,
        format_capabilities: IonValue::List(Vec::new()),
        entities,
    };
    let (bytes, content_hash) = container.write_to_file(output)?;
    progress("Print Replica PDF ready", 1.0);
    Ok(ValidationSummary {
        content_hash,
        bytes,
        pages: total_pages,
    })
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

/// Extract the first full-size embedded JPEG cover image (`/Filter /DCTDecode` stream) from a PDF,
/// if present, for library UI thumbnails and Kindle lockscreen cover sidecars.
pub fn extract_pdf_cover_jpeg(pdf_path: &Path) -> Option<Vec<u8>> {
    let data = fs::read(pdf_path).ok()?;
    extract_first_embedded_jpeg(&data)
}

fn extract_first_embedded_jpeg(data: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 0usize;
    let mut scanned = 0usize;
    while pos + 3 < data.len() && scanned < 24 {
        let Some(rel) = data[pos..].windows(3).position(|w| w == [0xFF, 0xD8, 0xFF]) else {
            break;
        };
        let start = pos + rel;
        scanned += 1;
        // Look for matching EOI (FF D9) or `endstream` within a 16 MiB window
        let max_end = (start + 16 * 1024 * 1024).min(data.len());
        let search_slice = &data[start..max_end];
        let end_rel = search_slice
            .windows(9)
            .position(|w| w == b"endstream")
            .and_then(|es| {
                search_slice[..es]
                    .windows(2)
                    .rposition(|w| w == [0xFF, 0xD9])
                    .map(|eoi| eoi + 2)
            })
            .or_else(|| {
                search_slice
                    .windows(2)
                    .position(|w| w == [0xFF, 0xD9])
                    .map(|eoi| eoi + 2)
            });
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

/// Extract text streams (including `/FlateDecode` zlib streams) from a text-based PDF into a
/// `NormalizedBook` so it can compile into full Enhanced-Typesetting Reflowable KFX + X-Ray + Word Wise!
pub fn extract_pdf_text_as_book(pdf_path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let raw =
        fs::read(pdf_path).with_context(|| format!("Couldn't read PDF {}", pdf_path.display()))?;
    let meta = parse_pdf_bytes(&raw, fallback_title)?;

    // Parse all indirect objects with their stream byte slices directly from raw bytes (no full-file UTF-8 copy)
    let stream_objs = parse_pdf_streams(&raw);
    let dict_objs = parse_indirect_objects_bytes(&raw);

    // Collect ordered leaf page object numbers
    let page_nums = collect_ordered_page_obj_nums(&raw, &dict_objs);
    let mut page_texts: Vec<String> = Vec::with_capacity(page_nums.len());

    for page_num in &page_nums {
        let Some(body) = dict_objs.get(page_num) else {
            continue;
        };
        let content_refs = parse_contents_refs(body);
        let mut page_text = String::new();
        for cref in content_refs {
            if let Some((dict_str, stream_bytes)) = stream_objs.get(&cref) {
                let decoded = decode_pdf_stream(dict_str, stream_bytes);
                let extracted = extract_text_from_pdf_content_stream(&decoded);
                if !extracted.trim().is_empty() {
                    if !page_text.is_empty() {
                        page_text.push('\n');
                    }
                    page_text.push_str(&extracted);
                }
            }
        }
        page_texts.push(page_text);
    }

    // Fallback: if /Contents traversal missed streams (e.g. XRef stream PDFs), extract from all text streams
    if page_texts.iter().all(|t| t.trim().is_empty()) {
        let mut nums: Vec<u32> = stream_objs.keys().copied().collect();
        nums.sort_unstable();
        for num in nums {
            let (dict_str, stream_bytes) = &stream_objs[&num];
            if dict_str.contains("/Subtype /Image") || dict_str.contains("/Subtype/Image") {
                continue;
            }
            let decoded = decode_pdf_stream(dict_str, stream_bytes);
            let extracted = extract_text_from_pdf_content_stream(&decoded);
            if extracted.trim().len() >= 10 {
                page_texts.push(extracted);
            }
        }
    }

    if page_texts.iter().all(|t| t.trim().is_empty()) {
        bail!(
            "No extractable text layer found in this PDF (it may be scanned images). Turn off Reflowable PDF to use Print Replica mode instead."
        );
    }

    let mut book = NormalizedBook {
        title: meta.title.clone(),
        authors: if meta.author.trim().is_empty() {
            Vec::new()
        } else {
            vec![meta.author.clone()]
        },
        language: "en".into(),
        description: (!meta.subject.trim().is_empty()).then_some(meta.subject.clone()),
        ..Default::default()
    };

    if let Some(cov_jpg) = extract_first_embedded_jpeg(&raw) {
        book.cover_href = Some("images/pdf_cover.jpg".into());
        book.images.push(NormalizedImage {
            href: "images/pdf_cover.jpg".into(),
            mime: "image/jpeg".into(),
            bytes: cov_jpg,
        });
    }

    // Partition extracted page texts by PDF /Outlines bookmarks (or ~10-page sections)
    let mut chapter_starts: Vec<(usize, String)> = Vec::new();
    for item in &meta.outlines {
        if item.page_index < page_texts.len()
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
        for start in (0..page_texts.len()).step_by(chunk) {
            let label = if page_texts.len() <= chunk {
                meta.title.clone()
            } else {
                format!(
                    "Pages {}–{}",
                    start + 1,
                    (start + chunk).min(page_texts.len())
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
            .unwrap_or(page_texts.len());
        let mut body = format!("<h1>{}</h1>\n", xml_escape(ch_title));
        let mut first_para = true;
        for pt in &page_texts[*start_idx..end_idx] {
            for para in pt.split("\n\n") {
                let cleaned: String = para
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                if cleaned.is_empty() {
                    continue;
                }
                if first_para {
                    body.push_str(&format!(
                        "<p class=\"chapter-lead\">{}</p>\n",
                        xml_escape(&cleaned)
                    ));
                    first_para = false;
                } else {
                    body.push_str(&format!("<p>{}</p>\n", xml_escape(&cleaned)));
                }
            }
        }
        if !first_para {
            book.chapters.push(NormalizedChapter {
                title: ch_title.clone(),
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
    progress("Extracting reflowable text from PDF…", 0.05);
    let fallback = pdf_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Document");
    let mut book = extract_pdf_text_as_book(pdf_path, fallback)?;
    let staged_epub = output.with_extension("pdf-reflow.epub");
    let _guard = PdfTempGuard(Some(staged_epub.clone()));
    progress("Staging reflowable PDF chapters…", 0.16);
    write_normalized_book_as_staged_epub(&book, &staged_epub, title, author)?;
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

fn collect_ordered_page_obj_nums(raw: &[u8], objects: &HashMap<u32, String>) -> Vec<u32> {
    let mut out = Vec::new();
    let catalog_num = find_ref_after_bytes(raw, b"/Root").or_else(|| {
        objects
            .iter()
            .find(|(_, body)| body.contains("/Type") && body.contains("/Catalog"))
            .map(|(&num, _)| num)
    });
    if let Some(cat_num) = catalog_num
        && let Some(cat_body) = objects.get(&cat_num)
        && let Some(pages_root) = find_ref_after(cat_body, "/Pages")
    {
        let mut visited = std::collections::HashSet::new();
        walk_page_nums(pages_root, objects, &mut visited, &mut out);
    }
    if out.is_empty() {
        out = objects
            .iter()
            .filter(|(_, body)| is_leaf_page_object(body))
            .map(|(&num, _)| num)
            .collect();
        out.sort_unstable();
    }
    out
}

fn walk_page_nums(
    obj_num: u32,
    objects: &HashMap<u32, String>,
    visited: &mut std::collections::HashSet<u32>,
    out: &mut Vec<u32>,
) {
    if !visited.insert(obj_num) {
        return;
    }
    let Some(body) = objects.get(&obj_num) else {
        return;
    };
    if is_pages_node(body) {
        for kid in parse_kids_refs(body) {
            walk_page_nums(kid, objects, visited, out);
        }
    } else if is_leaf_page_object(body) {
        out.push(obj_num);
    }
}

fn parse_contents_refs(body: &str) -> Vec<u32> {
    let Some(pos) = body.find("/Contents") else {
        return Vec::new();
    };
    let after = body[pos + 9..].trim_start();
    if let Some(rest) = after.strip_prefix('[') {
        let Some(close) = rest.find(']') else {
            return Vec::new();
        };
        let tokens: Vec<&str> = rest[..close].split_whitespace().collect();
        let mut refs = Vec::new();
        let mut i = 0;
        while i + 2 < tokens.len() {
            if tokens[i + 2] == "R"
                && let Ok(num) = tokens[i].parse::<u32>()
                && tokens[i + 1].parse::<u32>().is_ok()
            {
                refs.push(num);
                i += 3;
                continue;
            }
            i += 1;
        }
        return refs;
    }
    parse_first_indirect_ref(after).into_iter().collect()
}

fn parse_pdf_streams(raw: &[u8]) -> HashMap<u32, (String, Vec<u8>)> {
    let mut map = HashMap::new();
    let mut i = 0usize;
    while i < raw.len() {
        if raw[i].is_ascii_digit()
            && (i == 0 || raw[i - 1].is_ascii_whitespace() || raw[i - 1] == b'\n')
        {
            let num_start = i;
            while i < raw.len() && raw[i].is_ascii_digit() {
                i += 1;
            }
            let num_end = i;
            while i < raw.len() && raw[i].is_ascii_whitespace() {
                i += 1;
            }
            let gen_start = i;
            while i < raw.len() && raw[i].is_ascii_digit() {
                i += 1;
            }
            if i > gen_start {
                while i < raw.len() && raw[i].is_ascii_whitespace() {
                    i += 1;
                }
                if raw[i..].starts_with(b"obj")
                    && raw
                        .get(i + 3)
                        .is_none_or(|b| b.is_ascii_whitespace() || *b == b'<' || *b == b'[')
                {
                    let body_start = i + 3;
                    if let Some(end_rel) = raw[body_start..].windows(6).position(|w| w == b"endobj")
                    {
                        let obj_slice = &raw[body_start..body_start + end_rel];
                        if let Some(st_rel) = obj_slice.windows(6).position(|w| w == b"stream")
                            && let Some(es_rel) = obj_slice[st_rel + 6..]
                                .windows(9)
                                .position(|w| w == b"endstream")
                            && let Ok(obj_num) = std::str::from_utf8(&raw[num_start..num_end])
                                .unwrap_or("")
                                .parse::<u32>()
                        {
                            let dict = String::from_utf8_lossy(&obj_slice[..st_rel]).into_owned();
                            let mut sdata = &obj_slice[st_rel + 6..st_rel + 6 + es_rel];
                            if let Some(r) = sdata.strip_prefix(b"\r\n") {
                                sdata = r;
                            } else if let Some(r) = sdata.strip_prefix(b"\n") {
                                sdata = r;
                            }
                            if let Some(r) = sdata.strip_suffix(b"\r\n") {
                                sdata = r;
                            } else if let Some(r) = sdata.strip_suffix(b"\n") {
                                sdata = r;
                            }
                            if sdata.len() <= 32 * 1024 * 1024 {
                                map.insert(obj_num, (dict, sdata.to_vec()));
                            }
                        }
                        i = body_start + end_rel + 6;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    map
}

fn decode_pdf_stream(dict: &str, bytes: &[u8]) -> Vec<u8> {
    if dict.contains("/FlateDecode") {
        let decoder = ZlibDecoder::new(bytes);
        let mut out = Vec::new();
        if decoder.take(16 * 1024 * 1024).read_to_end(&mut out).is_ok() && !out.is_empty() {
            return out;
        }
    }
    bytes.to_vec()
}

fn extract_text_from_pdf_content_stream(stream: &[u8]) -> String {
    let mut out = String::new();
    let mut in_text = false;
    let mut i = 0usize;
    let mut pending_strings: Vec<String> = Vec::new();
    let mut pending_nums: Vec<f64> = Vec::new();

    while i < stream.len() {
        let b = stream[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'%' {
            while i < stream.len() && stream[i] != b'\n' && stream[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if b == b'(' {
            let (s, next) = parse_pdf_literal_bytes(stream, i);
            pending_strings.push(s);
            i = next;
            continue;
        }
        if b == b'<'
            && stream.get(i + 1) != Some(&b'<')
            && let Some(close) = stream[i + 1..].iter().position(|&c| c == b'>')
        {
            let hex_str = std::str::from_utf8(&stream[i + 1..i + 1 + close]).unwrap_or("");
            pending_strings.push(decode_pdf_hex_string(hex_str));
            i = i + 2 + close;
            continue;
        }
        if b == b'[' {
            // Collect strings + kerning adjustments inside TJ array
            let mut combined = String::new();
            i += 1;
            while i < stream.len() && stream[i] != b']' {
                if stream[i] == b'(' {
                    let (s, next) = parse_pdf_literal_bytes(stream, i);
                    combined.push_str(&s);
                    i = next;
                } else if stream[i] == b'<' && stream.get(i + 1) != Some(&b'<') {
                    if let Some(close) = stream[i + 1..].iter().position(|&c| c == b'>') {
                        let hex_str =
                            std::str::from_utf8(&stream[i + 1..i + 1 + close]).unwrap_or("");
                        combined.push_str(&decode_pdf_hex_string(hex_str));
                        i = i + 2 + close;
                    } else {
                        i += 1;
                    }
                } else if stream[i] == b'-' || stream[i].is_ascii_digit() {
                    let start = i;
                    i += 1;
                    while i < stream.len() && (stream[i].is_ascii_digit() || stream[i] == b'.') {
                        i += 1;
                    }
                    if let Ok(kern) = std::str::from_utf8(&stream[start..i])
                        .unwrap_or("")
                        .parse::<f64>()
                        && kern < -180.0
                        && !combined.ends_with(' ')
                    {
                        combined.push(' ');
                    }
                } else {
                    i += 1;
                }
            }
            if i < stream.len() && stream[i] == b']' {
                i += 1;
            }
            pending_strings.push(combined);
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
                pending_nums.push(n);
            }
            continue;
        }
        if b.is_ascii_alphabetic() || matches!(b, b'\'' | b'"' | b'*') {
            let start = i;
            i += 1;
            while i < stream.len()
                && (stream[i].is_ascii_alphanumeric() || matches!(stream[i], b'*' | b'\''))
            {
                i += 1;
            }
            let op = std::str::from_utf8(&stream[start..i]).unwrap_or("");
            match op {
                "BT" => in_text = true,
                "ET" => {
                    in_text = false;
                    if !out.is_empty() && !out.ends_with("\n\n") {
                        out.push_str("\n\n");
                    }
                }
                "Tj" | "TJ" if in_text => {
                    for s in pending_strings.drain(..) {
                        out.push_str(&s);
                    }
                }
                "'" | "\"" if in_text => {
                    out.push('\n');
                    for s in pending_strings.drain(..) {
                        out.push_str(&s);
                    }
                }
                "T*" if in_text => {
                    out.push('\n');
                }
                "Td" | "TD" if in_text => {
                    let dy = pending_nums.last().copied().unwrap_or(0.0);
                    if dy.abs() > 22.0 {
                        out.push_str("\n\n");
                    } else if dy.abs() > 2.0 {
                        out.push('\n');
                    } else if !out.ends_with(' ') && !out.ends_with('\n') {
                        out.push(' ');
                    }
                }
                "Tm" if in_text && !out.is_empty() && !out.ends_with('\n') => {
                    out.push('\n');
                }
                _ => {}
            }
            pending_strings.clear();
            pending_nums.clear();
            continue;
        }
        i += 1;
    }
    out
}

fn parse_pdf_literal_bytes(stream: &[u8], start: usize) -> (String, usize) {
    let mut out = String::new();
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
    (out, i)
}

fn decode_pdf_hex_string(hex_str: &str) -> String {
    let nibbles: Vec<u8> = hex_str
        .bytes()
        .filter_map(|b| match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        })
        .collect();
    let mut bytes = Vec::with_capacity(nibbles.len().div_ceil(2));
    let mut idx = 0;
    while idx < nibbles.len() {
        let hi = nibbles[idx];
        let lo = nibbles.get(idx + 1).copied().unwrap_or(0);
        bytes.push((hi << 4) | lo);
        idx += 2;
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_be_bytes(c))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    bytes
        .into_iter()
        .map(crate::engine::doc_formats::win1252_byte_to_char)
        .collect()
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
}
