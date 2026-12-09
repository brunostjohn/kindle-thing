use super::fb2_parse::parse_fb2_bytes;
use super::xml_util::{
    attr_local, contains_ascii_ignore_case, decode_windows_1251, extract_open_tag_attr,
    find_ascii_ignore_case, node_text,
};
use crate::doc_formats::{
    InspectedDocBook, MAX_DOC_FILE_BYTES, MAX_EMBEDDED_IMAGE_BYTES, decode_base64_bytes,
    decode_text_bytes, sniff_image_mime_and_ext,
};
use anyhow::{Context, Result, bail};
use kt_metadata::{normalize_isbn, normalize_series_index};
use roxmltree::Document;
use std::{
    fs::{self, File},
    io::Read as _,
    path::Path,
};

pub(super) fn read_fb2_zip_bytes(path: &Path) -> Result<Vec<u8>> {
    let file = File::open(path).with_context(|| format!("Couldn't open {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file)
        .with_context(|| format!("Couldn't open FB2.ZIP archive {}", path.display()))?;
    let mut fb2_index = None;
    for i in 0..zip.len() {
        let entry = zip.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name()?;
        if name.len() >= 4 && name[name.len() - 4..].eq_ignore_ascii_case(".fb2") {
            fb2_index = Some(i);
            break;
        }
    }
    let idx = fb2_index
        .ok_or_else(|| anyhow::anyhow!("No .fb2 document found inside this .fb2.zip archive."))?;
    let entry = zip.by_index(idx)?;
    if entry.size() > MAX_DOC_FILE_BYTES {
        bail!("The FB2 document inside this archive exceeds the 256 MB safety limit.");
    }
    let mut bytes = Vec::with_capacity((entry.size() as usize).min(4 * 1024 * 1024));
    entry.take(MAX_DOC_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_DOC_FILE_BYTES {
        bail!("The FB2 document inside this archive exceeds the 256 MB safety limit.");
    }
    Ok(bytes)
}

/// Fast header/metadata + cover-only inspection for `.fb2` files.
pub fn inspect_fb2_file(path: &Path, fallback_title: &str) -> Result<InspectedDocBook> {
    let bytes = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    inspect_fb2_bytes(&bytes, fallback_title)
}

/// Fast header/metadata + cover-only inspection for `.fb2.zip` files.
pub fn inspect_fb2_zip_file(path: &Path, fallback_title: &str) -> Result<InspectedDocBook> {
    let bytes = read_fb2_zip_bytes(path)?;
    inspect_fb2_bytes(&bytes, fallback_title)
}

fn decode_fb2_slice(slice: &[u8], is_win1251: bool) -> String {
    if is_win1251 {
        decode_windows_1251(slice)
    } else {
        decode_text_bytes(slice)
    }
}

fn inspect_fb2_bytes(bytes: &[u8], fallback_title: &str) -> Result<InspectedDocBook> {
    let is_utf16 = bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]);
    if !is_utf16 && let Some(inspected) = try_fast_inspect_fb2_bytes(bytes, fallback_title) {
        return Ok(inspected);
    }

    let mut book = parse_fb2_bytes(bytes, fallback_title)?;
    if book.title.trim().is_empty() {
        book.title = fallback_title.to_owned();
    }
    let cover_idx = book
        .cover_href
        .as_deref()
        .and_then(|href| book.images.iter().position(|img| img.href == href))
        .or_else(|| (!book.images.is_empty()).then_some(0));
    let cover = cover_idx.and_then(|idx| {
        let img = book.images.swap_remove(idx);
        let (_, ext) = sniff_image_mime_and_ext(&img.bytes)?;
        Some((ext, img.bytes))
    });
    let isbn = book
        .isbn
        .as_deref()
        .and_then(normalize_isbn)
        .unwrap_or_default();
    Ok(InspectedDocBook {
        title: book.title,
        author: book.authors.join("; "),
        series: book.series.unwrap_or_default(),
        series_index: book.series_index.unwrap_or_default(),
        isbn,
        asin: String::new(),
        direction: if book.rtl { "rtl".into() } else { "ltr".into() },
        cover,
    })
}

fn try_fast_inspect_fb2_bytes(bytes: &[u8], fallback_title: &str) -> Option<InspectedDocBook> {
    let head = &bytes[..bytes.len().min(256)];
    let is_win1251 = contains_ascii_ignore_case(head, b"windows-1251")
        || contains_ascii_ignore_case(head, b"cp1251");

    // Locate root `<FictionBook ...>` opening tag to preserve all XML namespace declarations.
    let fb_start = find_ascii_ignore_case(bytes, b"<fictionbook")?;
    let fb_gt_rel = bytes[fb_start..].iter().position(|&b| b == b'>')?;
    let fb_open_end = fb_start + fb_gt_rel + 1;
    let fb_open = &bytes[fb_start..fb_open_end];

    // Locate `<description>...</description>` only (skipping the entire <body>).
    let mut search = fb_open_end;
    let desc_start = loop {
        let rel = find_ascii_ignore_case(&bytes[search..], b"<description")?;
        let pos = search + rel;
        let after = pos + "<description".len();
        if after < bytes.len() && (bytes[after].is_ascii_whitespace() || bytes[after] == b'>') {
            break pos;
        }
        search = after;
    };
    let desc_close_rel = find_ascii_ignore_case(&bytes[desc_start..], b"</description>")?;
    let desc_end = desc_start + desc_close_rel + "</description>".len();

    let mut mini_xml = String::with_capacity(fb_open.len() + (desc_end - desc_start) + 64);
    mini_xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>");
    mini_xml.push_str(&decode_fb2_slice(fb_open, is_win1251));
    mini_xml.push_str(&decode_fb2_slice(&bytes[desc_start..desc_end], is_win1251));
    mini_xml.push_str("</FictionBook>");

    let doc = Document::parse(&mini_xml).ok()?;
    let root = doc.root_element();
    let desc = root
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "description")?;

    let mut title = fallback_title.to_owned();
    let mut authors: Vec<String> = Vec::new();
    let mut rtl = false;
    let mut series: Option<String> = None;
    let mut series_index: Option<String> = None;
    let mut isbn: Option<String> = None;
    let mut cover_id: Option<String> = None;

    if let Some(ti) = desc
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "title-info")
    {
        for child in ti.children().filter(|n| n.is_element()) {
            match child.tag_name().name() {
                "book-title" => {
                    let t = node_text(child);
                    if !t.is_empty() {
                        title = t;
                    }
                }
                "author" => {
                    let first = child
                        .children()
                        .find(|c| c.tag_name().name() == "first-name")
                        .map(node_text)
                        .unwrap_or_default();
                    let middle = child
                        .children()
                        .find(|c| c.tag_name().name() == "middle-name")
                        .map(node_text)
                        .unwrap_or_default();
                    let last = child
                        .children()
                        .find(|c| c.tag_name().name() == "last-name")
                        .map(node_text)
                        .unwrap_or_default();
                    let nick = child
                        .children()
                        .find(|c| c.tag_name().name() == "nickname")
                        .map(node_text)
                        .unwrap_or_default();
                    let full = [first, middle, last]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ");
                    let name = if !full.is_empty() { full } else { nick };
                    if !name.is_empty() && !authors.contains(&name) {
                        authors.push(name);
                    }
                }
                "lang" => {
                    let l = node_text(child);
                    if !l.is_empty() {
                        let lower = l.to_ascii_lowercase();
                        rtl = lower.starts_with("ar")
                            || lower.starts_with("he")
                            || lower.starts_with("fa")
                            || lower.starts_with("ur");
                    }
                }
                "sequence" => {
                    if series.is_none()
                        && let Some(seq_name) = attr_local(child, "name")
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        series = Some(seq_name.to_owned());
                        if let Some(num) = attr_local(child, "number")
                            .map(normalize_series_index)
                            .filter(|s| !s.is_empty())
                        {
                            series_index = Some(num);
                        }
                    }
                }
                "coverpage" => {
                    if let Some(img_el) = child
                        .descendants()
                        .find(|n| n.is_element() && n.tag_name().name() == "image")
                        && let Some(href) = attr_local(img_el, "href")
                    {
                        let key = href.trim().trim_start_matches('#');
                        if !key.is_empty() {
                            cover_id = Some(key.to_owned());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(pi) = desc
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "publish-info")
    {
        for child in pi.children().filter(|n| n.is_element()) {
            if child.tag_name().name() == "isbn" {
                let i = node_text(child);
                if !i.is_empty() {
                    isbn = Some(i);
                }
            }
        }
    }

    // Scan `<binary ...>...</binary>` blocks and base64-decode ONLY the cover image!
    let mut cover: Option<(&'static str, Vec<u8>)> = None;
    let mut first_binary_span: Option<(usize, usize)> = None;
    let mut scan = desc_end;
    while let Some(rel) = find_ascii_ignore_case(&bytes[scan..], b"<binary") {
        let bin_start = scan + rel;
        let after = bin_start + "<binary".len();
        if after >= bytes.len() || (!bytes[after].is_ascii_whitespace() && bytes[after] != b'>') {
            scan = after;
            continue;
        }
        let Some(gt_rel) = bytes[after..].iter().position(|&b| b == b'>') else {
            break;
        };
        let body_start = after + gt_rel + 1;
        let Some(close_rel) = find_ascii_ignore_case(&bytes[body_start..], b"</binary>") else {
            break;
        };
        let body_end = body_start + close_rel;
        scan = body_end + "</binary>".len();

        let open_tag = decode_fb2_slice(&bytes[bin_start..body_start], is_win1251);
        let bin_id = extract_open_tag_attr(&open_tag, "id");
        if first_binary_span.is_none() && bin_id.as_deref().is_some_and(|s| !s.is_empty()) {
            first_binary_span = Some((body_start, body_end));
        }
        let matches_cover = match (&cover_id, &bin_id) {
            (Some(want), Some(have)) => want == have,
            (None, Some(have)) => !have.is_empty(),
            _ => false,
        };
        if matches_cover {
            let decoded = decode_base64_bytes(&bytes[body_start..body_end]);
            if !decoded.is_empty()
                && decoded.len() as u64 <= MAX_EMBEDDED_IMAGE_BYTES
                && let Some((_, ext)) = sniff_image_mime_and_ext(&decoded)
            {
                cover = Some((ext, decoded));
                break;
            }
        }
    }
    if cover.is_none()
        && cover_id.is_some()
        && let Some((bs, be)) = first_binary_span
    {
        let decoded = decode_base64_bytes(&bytes[bs..be]);
        if !decoded.is_empty()
            && decoded.len() as u64 <= MAX_EMBEDDED_IMAGE_BYTES
            && let Some((_, ext)) = sniff_image_mime_and_ext(&decoded)
        {
            cover = Some((ext, decoded));
        }
    }

    Some(InspectedDocBook {
        title,
        author: authors.join("; "),
        series: series.unwrap_or_default(),
        series_index: series_index.unwrap_or_default(),
        isbn: isbn.as_deref().and_then(normalize_isbn).unwrap_or_default(),
        asin: String::new(),
        direction: if rtl { "rtl".into() } else { "ltr".into() },
        cover,
    })
}
