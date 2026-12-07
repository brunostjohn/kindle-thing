use crate::engine::{
    doc_formats::{
        InspectedDocBook, MAX_DOC_FILE_BYTES, MAX_EMBEDDED_IMAGE_BYTES, MAX_EMBEDDED_IMAGES,
        NormalizedBook, NormalizedChapter, NormalizedFootnote, NormalizedImage, decode_base64,
        decode_base64_bytes, decode_text_bytes, sniff_image_mime_and_ext, xml_escape,
        xml_escape_into,
    },
    metadata::{extract_isbn_from_text, normalize_isbn},
};
use anyhow::{Context, Result, bail};
use roxmltree::{Document, Node};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::Read as _,
    path::Path,
};

// ============================================================================
// Pure-Rust FictionBook 2 (.fb2 & .fb2.zip) Parser
// ============================================================================

/// Decode Windows-1251 (Cyrillic — standard for Russian `.fb2` ebooks) into UTF-8.
fn decode_windows_1251(bytes: &[u8]) -> String {
    const HIGH_TABLE: [char; 128] = [
        '\u{0402}', '\u{0403}', '\u{201A}', '\u{0453}', '\u{201E}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{20AC}', '\u{2030}', '\u{0409}', '\u{2039}', '\u{040A}', '\u{040C}',
        '\u{040B}', '\u{040F}', '\u{0452}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}',
        '\u{2022}', '\u{2013}', '\u{2014}', '\u{0098}', '\u{2122}', '\u{0459}', '\u{203A}',
        '\u{045A}', '\u{045C}', '\u{045B}', '\u{045F}', '\u{00A0}', '\u{040E}', '\u{045E}',
        '\u{0408}', '\u{00A4}', '\u{0490}', '\u{00A6}', '\u{00A7}', '\u{0401}', '\u{00A9}',
        '\u{0404}', '\u{00AB}', '\u{00AC}', '\u{00AD}', '\u{00AE}', '\u{0407}', '\u{00B0}',
        '\u{00B1}', '\u{0406}', '\u{0456}', '\u{0491}', '\u{00B5}', '\u{00B6}', '\u{00B7}',
        '\u{0451}', '\u{2116}', '\u{0454}', '\u{00BB}', '\u{0458}', '\u{0405}', '\u{0455}',
        '\u{0457}', '\u{0410}', '\u{0411}', '\u{0412}', '\u{0413}', '\u{0414}', '\u{0415}',
        '\u{0416}', '\u{0417}', '\u{0418}', '\u{0419}', '\u{041A}', '\u{041B}', '\u{041C}',
        '\u{041D}', '\u{041E}', '\u{041F}', '\u{0420}', '\u{0421}', '\u{0422}', '\u{0423}',
        '\u{0424}', '\u{0425}', '\u{0426}', '\u{0427}', '\u{0428}', '\u{0429}', '\u{042A}',
        '\u{042B}', '\u{042C}', '\u{042D}', '\u{042E}', '\u{042F}', '\u{0430}', '\u{0431}',
        '\u{0432}', '\u{0433}', '\u{0434}', '\u{0435}', '\u{0436}', '\u{0437}', '\u{0438}',
        '\u{0439}', '\u{043A}', '\u{043B}', '\u{043C}', '\u{043D}', '\u{043E}', '\u{043F}',
        '\u{0440}', '\u{0441}', '\u{0442}', '\u{0443}', '\u{0444}', '\u{0445}', '\u{0446}',
        '\u{0447}', '\u{0448}', '\u{0449}', '\u{044A}', '\u{044B}', '\u{044C}', '\u{044D}',
        '\u{044E}', '\u{044F}',
    ];
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        if b < 0x80 {
            out.push(b as char);
        } else {
            out.push(HIGH_TABLE[(b - 0x80) as usize]);
        }
    }
    out
}

fn find_ascii_ignore_case(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let n = needle.len();
    if n == 0 {
        return Some(0);
    }
    if haystack.len() < n {
        return None;
    }
    let first = needle[0];
    let first_upper = first.to_ascii_uppercase();
    let last_start = haystack.len() - n;
    let mut i = 0;
    if first == first_upper {
        while i <= last_start {
            let rel = haystack[i..=last_start].iter().position(|&b| b == first)?;
            let pos = i + rel;
            if haystack[pos..pos + n].eq_ignore_ascii_case(needle) {
                return Some(pos);
            }
            i = pos + 1;
        }
        return None;
    }
    while i <= last_start {
        if (haystack[i] == first || haystack[i] == first_upper)
            && haystack[i..i + n].eq_ignore_ascii_case(needle)
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn contains_ascii_ignore_case(haystack: &[u8], needle: &[u8]) -> bool {
    find_ascii_ignore_case(haystack, needle).is_some()
}

fn xml_decl_needs_rewrite(decl: &str) -> bool {
    let bytes = decl.as_bytes();
    let Some(pos) = find_ascii_ignore_case(bytes, b"encoding") else {
        return false;
    };
    let mut i = pos + "encoding".len();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'=' {
        return true;
    }
    i += 1;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || !matches!(bytes[i], b'"' | b'\'') {
        return true;
    }
    let quote = bytes[i];
    i += 1;
    let start = i;
    while i < bytes.len() && bytes[i] != quote {
        i += 1;
    }
    if i >= bytes.len() {
        return true;
    }
    !decl[start..i].trim().eq_ignore_ascii_case("utf-8")
}

fn decode_xml_bytes(bytes: &[u8]) -> String {
    let head = &bytes[..bytes.len().min(256)];
    let mut decoded = if contains_ascii_ignore_case(head, b"windows-1251")
        || contains_ascii_ignore_case(head, b"cp1251")
    {
        decode_windows_1251(bytes)
    } else {
        decode_text_bytes(bytes)
    };
    // Strip non-UTF-8 XML declaration encoding attributes (or leading whitespace before `<?xml`)
    // without cloning the entire document body.
    let trimmed_start = decoded.len() - decoded.trim_start().len();
    if decoded[trimmed_start..].starts_with("<?xml")
        && let Some(end_rel) = decoded[trimmed_start..].find("?>")
    {
        let decl_end = trimmed_start + end_rel + 2;
        if trimmed_start > 0 || xml_decl_needs_rewrite(&decoded[trimmed_start..decl_end]) {
            const UTF8_DECL_PREFIX: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"";
            const MIN_DECL_PREFIX: &str = "<?xml version=\"1.0\"";
            const DECL_SUFFIX: &str = "?>";
            if decl_end >= UTF8_DECL_PREFIX.len() + DECL_SUFFIX.len() {
                // Same-length in-place patch avoids shifting or reallocating large XML bodies.
                let pad = decl_end - UTF8_DECL_PREFIX.len() - DECL_SUFFIX.len();
                let mut patch = String::with_capacity(decl_end);
                patch.push_str(UTF8_DECL_PREFIX);
                for _ in 0..pad {
                    patch.push(' ');
                }
                patch.push_str(DECL_SUFFIX);
                decoded.replace_range(..decl_end, &patch);
            } else if decl_end >= MIN_DECL_PREFIX.len() + DECL_SUFFIX.len() {
                let pad = decl_end - MIN_DECL_PREFIX.len() - DECL_SUFFIX.len();
                let mut patch = String::with_capacity(decl_end);
                patch.push_str(MIN_DECL_PREFIX);
                for _ in 0..pad {
                    patch.push(' ');
                }
                patch.push_str(DECL_SUFFIX);
                decoded.replace_range(..decl_end, &patch);
            } else {
                decoded.replace_range(..decl_end, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>");
            }
        }
    }
    decoded
}

fn read_fb2_zip_bytes(path: &Path) -> Result<Vec<u8>> {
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

pub fn parse_fb2_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let bytes = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    parse_fb2_bytes(&bytes, fallback_title)
}

pub fn parse_fb2_zip_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let bytes = read_fb2_zip_bytes(path)?;
    parse_fb2_bytes(&bytes, fallback_title)
}

/// Fast header/metadata + cover-only inspection for `.fb2` files.
pub(crate) fn inspect_fb2_file(path: &Path, fallback_title: &str) -> Result<InspectedDocBook> {
    let bytes = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    inspect_fb2_bytes(&bytes, fallback_title)
}

/// Fast header/metadata + cover-only inspection for `.fb2.zip` files.
pub(crate) fn inspect_fb2_zip_file(path: &Path, fallback_title: &str) -> Result<InspectedDocBook> {
    let bytes = read_fb2_zip_bytes(path)?;
    inspect_fb2_bytes(&bytes, fallback_title)
}

fn extract_open_tag_attr(open_tag: &str, attr_local_name: &str) -> Option<String> {
    let bytes = open_tag.as_bytes();
    let mut i = 0usize;
    // Skip leading `<tagname`
    while i < bytes.len() && bytes[i] != b'<' {
        i += 1;
    }
    if i < bytes.len() {
        i += 1;
    }
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'>' | b'/') {
        i += 1;
    }
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || matches!(bytes[i], b'>' | b'/') {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'>' | b'/')
        {
            i += 1;
        }
        let full_name = &open_tag[name_start..i];
        let local = full_name.rsplit(':').next().unwrap_or(full_name);
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || !matches!(bytes[i], b'"' | b'\'') {
            continue;
        }
        let quote = bytes[i];
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        let val = &open_tag[val_start..i];
        if i < bytes.len() {
            i += 1;
        }
        if local.eq_ignore_ascii_case(attr_local_name) {
            return Some(val.trim().to_owned());
        }
    }
    None
}

fn decode_fb2_slice(slice: &[u8], is_win1251: bool) -> String {
    if is_win1251 {
        decode_windows_1251(slice)
    } else {
        decode_text_bytes(slice)
    }
}

fn inspect_fb2_bytes(bytes: &[u8], fallback_title: &str) -> Result<InspectedDocBook> {
    // UTF-16 FB2 files are rare; fall back to full parser so BOM/wide chars are decoded cleanly.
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
                            .map(crate::engine::metadata::normalize_series_index)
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

fn node_text(node: Node<'_, '_>) -> String {
    let mut out = String::new();
    for desc in node.descendants() {
        if desc.is_text()
            && let Some(t) = desc.text()
        {
            out.push_str(t);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn attr_local<'a>(node: Node<'a, 'a>, local: &str) -> Option<&'a str> {
    node.attributes()
        .find(|a| a.name().eq_ignore_ascii_case(local))
        .map(|a| a.value())
}

fn sanitize_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 3);
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || out.as_bytes()[0].is_ascii_digit() {
        format!("id_{out}")
    } else {
        out
    }
}

fn parse_fb2_bytes(bytes: &[u8], fallback_title: &str) -> Result<NormalizedBook> {
    let xml = decode_xml_bytes(bytes);
    let doc = Document::parse(&xml).context("Couldn't parse FictionBook (FB2) XML.")?;
    let root = doc.root_element();

    let mut book = NormalizedBook {
        title: fallback_title.to_owned(),
        language: "en".into(),
        ..Default::default()
    };

    // 1. Collect all <binary> embedded images first
    let mut binary_href_map: HashMap<String, String> = HashMap::new();
    for node in root
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "binary")
    {
        if book.images.len() >= MAX_EMBEDDED_IMAGES {
            break;
        }
        let Some(id) = attr_local(node, "id")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let mut raw_b64 = String::new();
        for child in node.children() {
            if let Some(t) = child.text() {
                raw_b64.push_str(t);
            }
        }
        let img_bytes = decode_base64(&raw_b64);
        if img_bytes.is_empty() || img_bytes.len() as u64 > MAX_EMBEDDED_IMAGE_BYTES {
            continue;
        }
        let Some((mime, ext)) = sniff_image_mime_and_ext(&img_bytes) else {
            continue;
        };
        let href = format!("images/fb2_{}.{ext}", book.images.len());
        binary_href_map.insert(id.to_owned(), href.clone());
        book.images.push(NormalizedImage {
            href,
            mime: mime.to_owned(),
            bytes: img_bytes,
        });
    }

    // 2. Parse <description> metadata
    if let Some(desc) = root
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "description")
    {
        if let Some(ti) = desc
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "title-info")
        {
            for child in ti.children().filter(|n| n.is_element()) {
                match child.tag_name().name() {
                    "book-title" => {
                        let t = node_text(child);
                        if !t.is_empty() {
                            book.title = t;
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
                        if !name.is_empty() && !book.authors.contains(&name) {
                            book.authors.push(name);
                        }
                    }
                    "lang" => {
                        let l = node_text(child);
                        if !l.is_empty() {
                            let lower = l.to_ascii_lowercase();
                            book.rtl = lower.starts_with("ar")
                                || lower.starts_with("he")
                                || lower.starts_with("fa")
                                || lower.starts_with("ur");
                            book.language = l;
                        }
                    }
                    "annotation" => {
                        let a = node_text(child);
                        if !a.is_empty() {
                            book.description = Some(a);
                        }
                    }
                    "date" => {
                        let d = attr_local(child, "value")
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .unwrap_or_else(|| node_text(child));
                        if !d.is_empty() {
                            book.issue_date = Some(d);
                        }
                    }
                    "sequence" => {
                        if book.series.is_none()
                            && let Some(seq_name) = attr_local(child, "name")
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        {
                            book.series = Some(seq_name.to_owned());
                            if let Some(num) = attr_local(child, "number")
                                .map(crate::engine::metadata::normalize_series_index)
                                .filter(|s| !s.is_empty())
                            {
                                book.series_index = Some(num);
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
                            if let Some(mapped) = binary_href_map.get(key) {
                                book.cover_href = Some(mapped.clone());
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
                match child.tag_name().name() {
                    "publisher" => {
                        let p = node_text(child);
                        if !p.is_empty() {
                            book.publisher = Some(p);
                        }
                    }
                    "isbn" => {
                        let i = node_text(child);
                        if !i.is_empty() {
                            book.isbn = Some(i);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // 3. First pass: collect footnote bodies (<body name="notes"> / <body name="comments">)
    let mut note_ids: HashMap<String, String> = HashMap::new();
    let bodies: Vec<Node<'_, '_>> = root
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "body")
        .collect();

    for body in &bodies {
        let name = attr_local(*body, "name").unwrap_or("").to_ascii_lowercase();
        if name == "notes" || name == "comments" {
            for sec in body
                .descendants()
                .filter(|n| n.is_element() && n.tag_name().name() == "section")
            {
                let Some(raw_id) = attr_local(sec, "id")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let clean_id = sanitize_id(raw_id);
                note_ids.insert(raw_id.to_owned(), clean_id.clone());
            }
        }
    }

    for body in &bodies {
        let name = attr_local(*body, "name").unwrap_or("").to_ascii_lowercase();
        if name == "notes" || name == "comments" {
            for sec in body
                .descendants()
                .filter(|n| n.is_element() && n.tag_name().name() == "section")
            {
                let Some(raw_id) = attr_local(sec, "id")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let Some(clean_id) = note_ids.get(raw_id).cloned() else {
                    continue;
                };
                let mut html = String::new();
                for child in sec.children().filter(|n| n.is_element()) {
                    if child.tag_name().name() == "title" {
                        let t = node_text(child);
                        if !t.is_empty() {
                            html.push_str(&format!("<p><strong>{}</strong></p>", xml_escape(&t)));
                        }
                    } else {
                        render_fb2_block(child, &binary_href_map, &note_ids, 3, &mut html);
                    }
                }
                if !html.trim().is_empty() {
                    book.footnotes.push(NormalizedFootnote {
                        id: clean_id,
                        body_xhtml: html,
                    });
                }
            }
        }
    }

    // 4. Second pass: render main <body> sections into chapters
    for body in &bodies {
        let name = attr_local(*body, "name").unwrap_or("").to_ascii_lowercase();
        if name == "notes" || name == "comments" {
            continue;
        }
        let mut preamble_html = String::new();
        let mut sections = Vec::new();
        for child in body.children().filter(|n| n.is_element()) {
            if child.tag_name().name() == "section" {
                sections.push(child);
            } else {
                render_fb2_block(child, &binary_href_map, &note_ids, 1, &mut preamble_html);
            }
        }
        if !preamble_html.trim().is_empty() && sections.is_empty() {
            let href = format!("ch{}.xhtml", book.chapters.len());
            book.chapters.push(NormalizedChapter {
                title: book.title.clone(),
                href,
                body_xhtml: preamble_html,
            });
            continue;
        }
        for (idx, sec) in sections.into_iter().enumerate() {
            let mut html = String::new();
            if idx == 0 && !preamble_html.trim().is_empty() {
                html.push_str(&preamble_html);
            }
            let ch_title = sec
                .children()
                .find(|n| n.is_element() && n.tag_name().name() == "title")
                .map(node_text)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Chapter {}", book.chapters.len() + 1));
            render_fb2_section(sec, &binary_href_map, &note_ids, 1, &mut html);
            if !html.trim().is_empty() {
                let href = format!("ch{}.xhtml", book.chapters.len());
                book.chapters.push(NormalizedChapter {
                    title: ch_title,
                    href,
                    body_xhtml: html,
                });
            }
        }
    }

    Ok(book)
}

fn render_fb2_section(
    sec: Node<'_, '_>,
    images: &HashMap<String, String>,
    note_ids: &HashMap<String, String>,
    depth: u8,
    out: &mut String,
) {
    let mut marked_lead = false;
    for child in sec.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "section" => {
                render_fb2_section(child, images, note_ids, (depth + 1).min(6), out);
            }
            "p" if !marked_lead && depth == 1 => {
                let mut inner = String::new();
                render_fb2_inlines(child, images, note_ids, &mut inner);
                if !inner.trim().is_empty() {
                    let id_attr = attr_local(child, "id")
                        .map(|id| format!(" id=\"{}\"", xml_escape(&sanitize_id(id))))
                        .unwrap_or_default();
                    out.push_str(&format!("<p class=\"chapter-lead\"{id_attr}>{inner}</p>\n"));
                    marked_lead = true;
                }
            }
            _ => render_fb2_block(child, images, note_ids, depth, out),
        }
    }
}

fn render_fb2_block(
    node: Node<'_, '_>,
    images: &HashMap<String, String>,
    note_ids: &HashMap<String, String>,
    depth: u8,
    out: &mut String,
) {
    let id_attr = attr_local(node, "id")
        .map(|id| format!(" id=\"{}\"", xml_escape(&sanitize_id(id))))
        .unwrap_or_default();
    match node.tag_name().name() {
        "title" => {
            let htag = format!("h{}", depth.clamp(1, 6));
            let mut parts = Vec::new();
            for child in node.children().filter(|n| n.is_element()) {
                let mut inner = String::new();
                render_fb2_inlines(child, images, note_ids, &mut inner);
                if !inner.trim().is_empty() {
                    parts.push(inner);
                }
            }
            if !parts.is_empty() {
                out.push_str(&format!(
                    "<{htag}{id_attr}>{}</{htag}>\n",
                    parts.join(" — ")
                ));
            }
        }
        "subtitle" => {
            let htag = format!("h{}", (depth + 1).clamp(2, 6));
            let mut inner = String::new();
            render_fb2_inlines(node, images, note_ids, &mut inner);
            if !inner.trim().is_empty() {
                out.push_str(&format!("<{htag}{id_attr}>{inner}</{htag}>\n"));
            }
        }
        "p" | "text-author" => {
            let mut inner = String::new();
            render_fb2_inlines(node, images, note_ids, &mut inner);
            if !inner.trim().is_empty() {
                let cls = if node.tag_name().name() == "text-author" {
                    " style=\"text-align: right; font-style: italic;\""
                } else {
                    ""
                };
                out.push_str(&format!("<p{id_attr}{cls}>{inner}</p>\n"));
            }
        }
        "empty-line" => {
            out.push_str("<hr/>\n");
        }
        "epigraph" => {
            out.push_str(&format!("<blockquote class=\"epigraph\"{id_attr}>\n"));
            for child in node.children().filter(|n| n.is_element()) {
                render_fb2_block(child, images, note_ids, depth + 1, out);
            }
            out.push_str("</blockquote>\n");
        }
        "cite" => {
            out.push_str(&format!("<blockquote{id_attr}>\n"));
            for child in node.children().filter(|n| n.is_element()) {
                render_fb2_block(child, images, note_ids, depth + 1, out);
            }
            out.push_str("</blockquote>\n");
        }
        "poem" => {
            out.push_str(&format!("<div class=\"poem\"{id_attr}>\n"));
            for child in node.children().filter(|n| n.is_element()) {
                match child.tag_name().name() {
                    "stanza" => {
                        let mut lines = Vec::new();
                        for v in child.children().filter(|n| n.is_element()) {
                            let mut inner = String::new();
                            render_fb2_inlines(v, images, note_ids, &mut inner);
                            if !inner.trim().is_empty() {
                                lines.push(inner);
                            }
                        }
                        if !lines.is_empty() {
                            out.push_str(&format!(
                                "<p class=\"stanza\">{}</p>\n",
                                lines.join("<br/>")
                            ));
                        }
                    }
                    _ => render_fb2_block(child, images, note_ids, depth + 1, out),
                }
            }
            out.push_str("</div>\n");
        }
        "image" => {
            if let Some(href) = attr_local(node, "href") {
                let key = href.trim().trim_start_matches('#');
                if let Some(mapped) = images.get(key) {
                    let alt = attr_local(node, "alt").unwrap_or("");
                    out.push_str(&format!(
                        "<figure><img src=\"{}\" alt=\"{}\"/></figure>\n",
                        xml_escape(mapped),
                        xml_escape(alt)
                    ));
                }
            }
        }
        "table" => {
            out.push_str(&format!("<table{id_attr}>\n"));
            for row in node
                .children()
                .filter(|n| n.is_element() && n.tag_name().name() == "tr")
            {
                out.push_str("  <tr>");
                for cell in row.children().filter(|n| n.is_element()) {
                    let tag = if cell.tag_name().name() == "th" {
                        "th"
                    } else {
                        "td"
                    };
                    let mut attrs = String::new();
                    if let Some(cs) = attr_local(cell, "colspan")
                        && cs.parse::<u16>().is_ok_and(|v| v > 1)
                    {
                        attrs.push_str(&format!(" colspan=\"{cs}\""));
                    }
                    if let Some(rs) = attr_local(cell, "rowspan")
                        && rs.parse::<u16>().is_ok_and(|v| v > 1)
                    {
                        attrs.push_str(&format!(" rowspan=\"{rs}\""));
                    }
                    let mut inner = String::new();
                    render_fb2_inlines(cell, images, note_ids, &mut inner);
                    out.push_str(&format!("<{tag}{attrs}>{inner}</{tag}>"));
                }
                out.push_str("</tr>\n");
            }
            out.push_str("</table>\n");
        }
        _ => {
            for child in node.children().filter(|n| n.is_element()) {
                render_fb2_block(child, images, note_ids, depth, out);
            }
        }
    }
}

fn render_fb2_inlines(
    node: Node<'_, '_>,
    images: &HashMap<String, String>,
    note_ids: &HashMap<String, String>,
    out: &mut String,
) {
    for child in node.children() {
        if child.is_text() {
            if let Some(text) = child.text() {
                xml_escape_into(text, out);
            }
            continue;
        }
        if !child.is_element() {
            continue;
        }
        match child.tag_name().name() {
            "strong" => {
                out.push_str("<strong>");
                render_fb2_inlines(child, images, note_ids, out);
                out.push_str("</strong>");
            }
            "emphasis" => {
                out.push_str("<em>");
                render_fb2_inlines(child, images, note_ids, out);
                out.push_str("</em>");
            }
            "strikethrough" => {
                out.push_str("<s>");
                render_fb2_inlines(child, images, note_ids, out);
                out.push_str("</s>");
            }
            "sup" => {
                out.push_str("<sup>");
                render_fb2_inlines(child, images, note_ids, out);
                out.push_str("</sup>");
            }
            "sub" => {
                out.push_str("<sub>");
                render_fb2_inlines(child, images, note_ids, out);
                out.push_str("</sub>");
            }
            "code" => {
                out.push_str("<code>");
                render_fb2_inlines(child, images, note_ids, out);
                out.push_str("</code>");
            }
            "a" => {
                let raw_href = attr_local(child, "href").unwrap_or("").trim();
                let is_note =
                    attr_local(child, "type").is_some_and(|t| t.eq_ignore_ascii_case("note"));
                let frag = raw_href.trim_start_matches('#');
                if let Some(clean_id) = note_ids.get(frag) {
                    out.push_str(&format!(
                        "<a epub:type=\"noteref\" href=\"notes.xhtml#{}\">",
                        xml_escape(clean_id)
                    ));
                    render_fb2_inlines(child, images, note_ids, out);
                    out.push_str("</a>");
                } else if raw_href.starts_with("http://") || raw_href.starts_with("https://") {
                    out.push_str(&format!("<a href=\"{}\">", xml_escape(raw_href)));
                    render_fb2_inlines(child, images, note_ids, out);
                    out.push_str("</a>");
                } else if is_note {
                    out.push_str("<sup>");
                    render_fb2_inlines(child, images, note_ids, out);
                    out.push_str("</sup>");
                } else {
                    render_fb2_inlines(child, images, note_ids, out);
                }
            }
            "image" => {
                if let Some(href) = attr_local(child, "href") {
                    let key = href.trim().trim_start_matches('#');
                    if let Some(mapped) = images.get(key) {
                        out.push_str(&format!("<img src=\"{}\" alt=\"\"/>", xml_escape(mapped)));
                    }
                }
            }
            _ => render_fb2_inlines(child, images, note_ids, out),
        }
    }
}

// ============================================================================
// Pure-Rust Microsoft Word (.docx / OOXML) Parser
// ============================================================================

fn read_zip_text(zip: &mut zip::ZipArchive<File>, name: &str, max_bytes: u64) -> Option<String> {
    let entry = zip.by_name(name).ok()?;
    if entry.size() > max_bytes {
        return None;
    }
    let mut bytes = Vec::new();
    entry.take(max_bytes + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > max_bytes {
        return None;
    }
    Some(decode_xml_bytes(&bytes))
}

fn read_zip_bytes(zip: &mut zip::ZipArchive<File>, name: &str, max_bytes: u64) -> Option<Vec<u8>> {
    let entry = zip.by_name(name).ok()?;
    if entry.size() > max_bytes {
        return None;
    }
    let mut bytes = Vec::new();
    entry.take(max_bytes + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > max_bytes {
        return None;
    }
    Some(bytes)
}

fn normalize_docx_media_target(target: &str) -> String {
    if let Some(stripped) = target.strip_prefix('/') {
        stripped.to_owned()
    } else if target.starts_with("word/") {
        target.to_owned()
    } else {
        format!("word/{}", target.trim_start_matches("./"))
    }
}

/// Fast metadata + first-cover-only inspection for `.docx` files (skips parsing `word/document.xml`
/// and avoids decoding up to 500 embedded media entries during library import).
pub(crate) fn inspect_docx_file(path: &Path, fallback_title: &str) -> Result<InspectedDocBook> {
    let file = File::open(path).with_context(|| format!("Couldn't open {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file)
        .with_context(|| format!("Couldn't open DOCX archive {}", path.display()))?;

    // Validate required OOXML body entry exists without decompressing/parsing it.
    if zip.by_name("word/document.xml").is_err() {
        bail!("This DOCX file is missing word/document.xml.");
    }

    let mut title = fallback_title.to_owned();
    let mut authors: Vec<String> = Vec::new();
    let mut description: Option<String> = None;

    if let Some(core_xml) = read_zip_text(&mut zip, "docProps/core.xml", 2 * 1024 * 1024)
        && let Ok(core_doc) = Document::parse(&core_xml)
    {
        for node in core_doc.descendants().filter(|n| n.is_element()) {
            match node.tag_name().name() {
                "title" => {
                    let t = node_text(node);
                    if !t.is_empty() {
                        title = t;
                    }
                }
                "creator" => {
                    let a = node_text(node);
                    if !a.is_empty() && !authors.contains(&a) {
                        authors.push(a);
                    }
                }
                "description" | "subject" if description.is_none() => {
                    let d = node_text(node);
                    if !d.is_empty() {
                        description = Some(d);
                    }
                }
                _ => {}
            }
        }
    }

    let mut cover: Option<(&'static str, Vec<u8>)> = None;
    if let Some(rels_xml) = read_zip_text(&mut zip, "word/_rels/document.xml.rels", 4 * 1024 * 1024)
        && let Ok(rels_doc) = Document::parse(&rels_xml)
    {
        for rel in rels_doc
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "Relationship")
        {
            if attr_local(rel, "TargetMode").is_some_and(|m| m.eq_ignore_ascii_case("External")) {
                continue;
            }
            let Some(target) = attr_local(rel, "Target") else {
                continue;
            };
            let zip_path = normalize_docx_media_target(target);
            if zip_path.len() < "word/media/".len()
                || !zip_path[.."word/media/".len()].eq_ignore_ascii_case("word/media/")
            {
                continue;
            }
            if let Some(bytes) = read_zip_bytes(&mut zip, &zip_path, MAX_EMBEDDED_IMAGE_BYTES)
                && let Some((_, ext)) = sniff_image_mime_and_ext(&bytes)
            {
                cover = Some((ext, bytes));
                break;
            }
        }
    }

    let isbn = description
        .as_deref()
        .and_then(extract_isbn_from_text)
        .as_deref()
        .and_then(normalize_isbn)
        .unwrap_or_default();

    Ok(InspectedDocBook {
        title,
        author: authors.join("; "),
        series: String::new(),
        series_index: String::new(),
        isbn,
        asin: String::new(),
        direction: "ltr".into(),
        cover,
    })
}

pub fn parse_docx_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let file = File::open(path).with_context(|| format!("Couldn't open {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file)
        .with_context(|| format!("Couldn't open DOCX archive {}", path.display()))?;

    let mut book = NormalizedBook {
        title: fallback_title.to_owned(),
        language: "en".into(),
        ..Default::default()
    };

    // 1. Core metadata (docProps/core.xml)
    if let Some(core_xml) = read_zip_text(&mut zip, "docProps/core.xml", 2 * 1024 * 1024)
        && let Ok(core_doc) = Document::parse(&core_xml)
    {
        for node in core_doc.descendants().filter(|n| n.is_element()) {
            match node.tag_name().name() {
                "title" => {
                    let t = node_text(node);
                    if !t.is_empty() {
                        book.title = t;
                    }
                }
                "creator" => {
                    let a = node_text(node);
                    if !a.is_empty() && !book.authors.contains(&a) {
                        book.authors.push(a);
                    }
                }
                "description" | "subject" if book.description.is_none() => {
                    let d = node_text(node);
                    if !d.is_empty() {
                        book.description = Some(d);
                    }
                }
                "language" => {
                    let l = node_text(node);
                    if !l.is_empty() {
                        book.language = l;
                    }
                }
                "created" if book.issue_date.is_none() => {
                    let d = node_text(node);
                    if d.len() >= 10 {
                        book.issue_date = Some(d[..10].to_owned());
                    }
                }
                _ => {}
            }
        }
    }

    // 2. Relationships (word/_rels/document.xml.rels): rId -> (target, is_external)
    let mut rels: HashMap<String, (String, bool)> = HashMap::new();
    if let Some(rels_xml) = read_zip_text(&mut zip, "word/_rels/document.xml.rels", 4 * 1024 * 1024)
        && let Ok(rels_doc) = Document::parse(&rels_xml)
    {
        for rel in rels_doc
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "Relationship")
        {
            if let (Some(id), Some(target)) = (attr_local(rel, "Id"), attr_local(rel, "Target")) {
                let external = attr_local(rel, "TargetMode")
                    .is_some_and(|m| m.eq_ignore_ascii_case("External"));
                rels.insert(id.to_owned(), (target.to_owned(), external));
            }
        }
    }

    // Preload media referenced by rels into book.images
    let mut rid_to_img_href: HashMap<String, String> = HashMap::new();
    for (rid, (target, external)) in &rels {
        if *external || book.images.len() >= MAX_EMBEDDED_IMAGES {
            continue;
        }
        let zip_path = if let Some(stripped) = target.strip_prefix('/') {
            stripped.to_owned()
        } else if target.starts_with("word/") {
            target.clone()
        } else {
            format!("word/{}", target.trim_start_matches("./"))
        };
        if !zip_path.to_ascii_lowercase().starts_with("word/media/") {
            continue;
        }
        if let Some(bytes) = read_zip_bytes(&mut zip, &zip_path, MAX_EMBEDDED_IMAGE_BYTES)
            && let Some((mime, ext)) = sniff_image_mime_and_ext(&bytes)
        {
            let href = format!("images/docx_{}.{ext}", book.images.len());
            rid_to_img_href.insert(rid.clone(), href.clone());
            book.images.push(NormalizedImage {
                href,
                mime: mime.to_owned(),
                bytes,
            });
        }
    }

    // 3. Styles (word/styles.xml): styleId -> heading level (1..6) or blockquote/code flag
    let mut style_headings: HashMap<String, u8> = HashMap::new();
    let mut style_quotes: HashMap<String, bool> = HashMap::new();
    if let Some(styles_xml) = read_zip_text(&mut zip, "word/styles.xml", 8 * 1024 * 1024)
        && let Ok(sdoc) = Document::parse(&styles_xml)
    {
        for st in sdoc
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "style")
        {
            let Some(sid) = attr_local(st, "styleId") else {
                continue;
            };
            let name = st
                .children()
                .find(|c| c.tag_name().name() == "name")
                .and_then(|c| attr_local(c, "val"))
                .unwrap_or("")
                .to_ascii_lowercase();
            let outline = st
                .descendants()
                .find(|c| c.tag_name().name() == "outlineLvl")
                .and_then(|c| attr_local(c, "val"))
                .and_then(|v| v.parse::<u8>().ok());
            if let Some(lvl) = outline
                && lvl < 6
            {
                style_headings.insert(sid.to_owned(), lvl + 1);
            } else if let Some(lvl) =
                infer_docx_heading_level(sid).or_else(|| infer_docx_heading_level(&name))
            {
                style_headings.insert(sid.to_owned(), lvl);
            }
            if name.contains("quote") || sid.to_ascii_lowercase().contains("quote") {
                style_quotes.insert(sid.to_owned(), true);
            }
        }
    }

    // 4. Numbering (word/numbering.xml): numId -> is_ordered
    let mut num_ordered: HashMap<String, bool> = HashMap::new();
    if let Some(num_xml) = read_zip_text(&mut zip, "word/numbering.xml", 4 * 1024 * 1024)
        && let Ok(ndoc) = Document::parse(&num_xml)
    {
        let mut abs_ordered: HashMap<String, bool> = HashMap::new();
        for abs in ndoc
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "abstractNum")
        {
            if let Some(aid) = attr_local(abs, "abstractNumId") {
                let fmt = abs
                    .descendants()
                    .find(|n| n.tag_name().name() == "numFmt")
                    .and_then(|n| attr_local(n, "val"))
                    .unwrap_or("bullet");
                abs_ordered.insert(aid.to_owned(), !fmt.eq_ignore_ascii_case("bullet"));
            }
        }
        for num in ndoc
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "num")
        {
            if let Some(nid) = attr_local(num, "numId")
                && let Some(aid) = num
                    .children()
                    .find(|n| n.tag_name().name() == "abstractNumId")
                    .and_then(|n| attr_local(n, "val"))
            {
                num_ordered.insert(
                    nid.to_owned(),
                    abs_ordered.get(aid).copied().unwrap_or(false),
                );
            }
        }
    }

    // 5. Footnotes & Endnotes (word/footnotes.xml, word/endnotes.xml)
    let mut footnote_ids: HashMap<String, String> = HashMap::new();
    let mut endnote_ids: HashMap<String, String> = HashMap::new();
    for (part_path, prefix, id_map) in [
        ("word/footnotes.xml", "fn", &mut footnote_ids),
        ("word/endnotes.xml", "en", &mut endnote_ids),
    ] {
        if let Some(xml) = read_zip_text(&mut zip, part_path, 8 * 1024 * 1024)
            && let Ok(ndoc) = Document::parse(&xml)
        {
            for note in ndoc
                .descendants()
                .filter(|n| n.is_element() && matches!(n.tag_name().name(), "footnote" | "endnote"))
            {
                let ntype = attr_local(note, "type").unwrap_or("");
                if matches!(
                    ntype,
                    "separator" | "continuationSeparator" | "continuationNotice"
                ) {
                    continue;
                }
                let Some(raw_id) = attr_local(note, "id") else {
                    continue;
                };
                if raw_id.starts_with('-') {
                    continue;
                }
                let clean_id = sanitize_id(&format!("{prefix}_{raw_id}"));
                let mut html = String::new();
                for p in note
                    .children()
                    .filter(|c| c.is_element() && c.tag_name().name() == "p")
                {
                    let inner = render_docx_p_inlines(
                        p,
                        &rels,
                        &rid_to_img_href,
                        &HashMap::new(),
                        &HashMap::new(),
                    );
                    if !inner.trim().is_empty() {
                        html.push_str(&format!("<p>{inner}</p>"));
                    }
                }
                if !html.trim().is_empty() {
                    id_map.insert(raw_id.to_owned(), clean_id.clone());
                    book.footnotes.push(NormalizedFootnote {
                        id: clean_id,
                        body_xhtml: html,
                    });
                }
            }
        }
    }

    // 6. Main document body (word/document.xml)
    let doc_xml = read_zip_text(&mut zip, "word/document.xml", MAX_DOC_FILE_BYTES)
        .ok_or_else(|| anyhow::anyhow!("This DOCX file is missing word/document.xml."))?;
    let ddoc = Document::parse(&doc_xml).context("Couldn't parse DOCX word/document.xml.")?;
    let body = ddoc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "body")
        .ok_or_else(|| anyhow::anyhow!("This DOCX file has no document body."))?;

    let mut cur_title = book.title.clone();
    let mut cur_html = String::new();
    let mut open_list: Option<bool> = None; // Some(true) = <ol>, Some(false) = <ul>
    let mut chapter_has_lead = false;

    let close_list = |open_list: &mut Option<bool>, out: &mut String| {
        if let Some(ordered) = open_list.take() {
            out.push_str(if ordered { "</ol>\n" } else { "</ul>\n" });
        }
    };

    for child in body.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "p" => {
                let ppr = child
                    .children()
                    .find(|c| c.is_element() && c.tag_name().name() == "pPr");
                let style_id = ppr
                    .and_then(|p| p.children().find(|c| c.tag_name().name() == "pStyle"))
                    .and_then(|s| attr_local(s, "val"));
                let heading_lvl = style_id.and_then(|sid| {
                    style_headings
                        .get(sid)
                        .copied()
                        .or_else(|| infer_docx_heading_level(sid))
                });
                let is_quote = style_id.is_some_and(|sid| {
                    style_quotes.get(sid).copied().unwrap_or(false)
                        || sid.to_ascii_lowercase().contains("quote")
                });
                let list_num_id = ppr
                    .and_then(|p| p.children().find(|c| c.tag_name().name() == "numPr"))
                    .and_then(|np| np.children().find(|c| c.tag_name().name() == "numId"))
                    .and_then(|n| attr_local(n, "val"));
                let align_css = ppr
                    .and_then(|p| p.children().find(|c| c.tag_name().name() == "jc"))
                    .and_then(|jc| attr_local(jc, "val"))
                    .and_then(|v| match v {
                        "center" => Some(" style=\"text-align: center;\""),
                        "right" | "end" => Some(" style=\"text-align: right;\""),
                        "both" => Some(" style=\"text-align: justify;\""),
                        _ => None,
                    })
                    .unwrap_or("");

                let inner = render_docx_p_inlines(
                    child,
                    &rels,
                    &rid_to_img_href,
                    &footnote_ids,
                    &endnote_ids,
                );
                if inner.trim().is_empty() {
                    continue;
                }

                if let Some(lvl) = heading_lvl {
                    close_list(&mut open_list, &mut cur_html);
                    let plain = node_text(child);
                    if lvl == 1 && !cur_html.trim().is_empty() {
                        let href = format!("ch{}.xhtml", book.chapters.len());
                        book.chapters.push(NormalizedChapter {
                            title: cur_title.clone(),
                            href,
                            body_xhtml: std::mem::take(&mut cur_html),
                        });
                        chapter_has_lead = false;
                    }
                    if lvl == 1 && !plain.is_empty() {
                        cur_title = plain;
                    }
                    cur_html.push_str(&format!("<h{lvl}{align_css}>{inner}</h{lvl}>\n"));
                    continue;
                }

                if let Some(nid) = list_num_id {
                    let ordered = num_ordered.get(nid).copied().unwrap_or(false);
                    if open_list != Some(ordered) {
                        close_list(&mut open_list, &mut cur_html);
                        cur_html.push_str(if ordered { "<ol>\n" } else { "<ul>\n" });
                        open_list = Some(ordered);
                    }
                    cur_html.push_str(&format!("  <li>{inner}</li>\n"));
                    continue;
                }

                close_list(&mut open_list, &mut cur_html);
                if is_quote {
                    cur_html.push_str(&format!(
                        "<blockquote><p{align_css}>{inner}</p></blockquote>\n"
                    ));
                } else {
                    let plain_text = node_text(child);
                    let plain_trimmed = plain_text.trim();
                    let is_centered_or_right =
                        align_css.contains("center") || align_css.contains("right");
                    let unsuitable_lead = inner.starts_with("<img ")
                        || is_centered_or_right
                        || plain_trimmed.ends_with(':')
                        || plain_trimmed.starts_with("Figure ")
                        || plain_trimmed.starts_with("Fig. ")
                        || plain_trimmed.starts_with("Table ");
                    if !chapter_has_lead && !unsuitable_lead {
                        cur_html.push_str(&format!(
                            "<p class=\"chapter-lead\"{align_css}>{inner}</p>\n"
                        ));
                        chapter_has_lead = true;
                    } else {
                        cur_html.push_str(&format!("<p{align_css}>{inner}</p>\n"));
                    }
                }
            }
            "tbl" => {
                close_list(&mut open_list, &mut cur_html);
                render_docx_table(
                    child,
                    &rels,
                    &rid_to_img_href,
                    &footnote_ids,
                    &endnote_ids,
                    &mut cur_html,
                );
            }
            _ => {}
        }
    }

    close_list(&mut open_list, &mut cur_html);
    if !cur_html.trim().is_empty() {
        let href = format!("ch{}.xhtml", book.chapters.len());
        book.chapters.push(NormalizedChapter {
            title: cur_title,
            href,
            body_xhtml: cur_html,
        });
    }

    Ok(book)
}

fn infer_docx_heading_level(s: &str) -> Option<u8> {
    let lower = s.trim().to_ascii_lowercase();
    if lower == "title" {
        return Some(1);
    }
    let rest = lower
        .strip_prefix("heading")
        .or_else(|| lower.strip_prefix("titre"))
        .or_else(|| lower.strip_prefix("überschrift"))?
        .trim();
    let n = rest.parse::<u8>().ok()?;
    (1..=6).contains(&n).then_some(n)
}

fn render_docx_p_inlines(
    p: Node<'_, '_>,
    rels: &HashMap<String, (String, bool)>,
    rid_to_img: &HashMap<String, String>,
    footnote_ids: &HashMap<String, String>,
    endnote_ids: &HashMap<String, String>,
) -> String {
    let mut out = String::new();
    for child in p.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "r" => render_docx_run(child, rid_to_img, footnote_ids, endnote_ids, &mut out),
            "hyperlink" => {
                let target = attr_local(child, "id")
                    .and_then(|rid| rels.get(rid))
                    .filter(|(t, ext)| {
                        *ext && (t.starts_with("http://")
                            || t.starts_with("https://")
                            || t.starts_with("mailto:"))
                    })
                    .map(|(t, _)| t.as_str());
                if let Some(url) = target {
                    out.push_str(&format!("<a href=\"{}\">", xml_escape(url)));
                    for r in child
                        .children()
                        .filter(|n| n.is_element() && n.tag_name().name() == "r")
                    {
                        render_docx_run(r, rid_to_img, footnote_ids, endnote_ids, &mut out);
                    }
                    out.push_str("</a>");
                } else {
                    for r in child
                        .children()
                        .filter(|n| n.is_element() && n.tag_name().name() == "r")
                    {
                        render_docx_run(r, rid_to_img, footnote_ids, endnote_ids, &mut out);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn render_docx_run(
    run: Node<'_, '_>,
    rid_to_img: &HashMap<String, String>,
    footnote_ids: &HashMap<String, String>,
    endnote_ids: &HashMap<String, String>,
    out: &mut String,
) {
    let mut bold = false;
    let mut italic = false;
    let mut underline = false;
    let mut strike = false;
    let mut small_caps = false;
    let mut vert: Option<&str> = None;
    let mut is_mono = false;

    if let Some(rpr) = run
        .children()
        .find(|c| c.is_element() && c.tag_name().name() == "rPr")
    {
        let flag_on = |el: Node<'_, '_>| {
            !matches!(
                attr_local(el, "val").unwrap_or("true"),
                "0" | "false" | "none"
            )
        };
        let mut seen_b = false;
        let mut seen_i = false;
        let mut seen_u = false;
        let mut seen_strike = false;
        let mut seen_dstrike = false;
        let mut seen_small_caps = false;
        let mut seen_vert = false;
        let mut seen_fonts = false;
        for c in rpr.children().filter(|c| c.is_element()) {
            match c.tag_name().name() {
                "b" if !seen_b => {
                    seen_b = true;
                    bold = flag_on(c);
                }
                "i" if !seen_i => {
                    seen_i = true;
                    italic = flag_on(c);
                }
                "u" if !seen_u => {
                    seen_u = true;
                    underline = flag_on(c);
                }
                "strike" if !seen_strike => {
                    seen_strike = true;
                    if flag_on(c) {
                        strike = true;
                    }
                }
                "dstrike" if !seen_dstrike => {
                    seen_dstrike = true;
                    if flag_on(c) {
                        strike = true;
                    }
                }
                "smallCaps" if !seen_small_caps => {
                    seen_small_caps = true;
                    small_caps = flag_on(c);
                }
                "vertAlign" if !seen_vert => {
                    seen_vert = true;
                    vert = attr_local(c, "val");
                }
                "rFonts" if !seen_fonts => {
                    seen_fonts = true;
                    if let Some(f) = attr_local(c, "ascii").or_else(|| attr_local(c, "hAnsi")) {
                        let fb = f.as_bytes();
                        is_mono = contains_ascii_ignore_case(fb, b"courier")
                            || contains_ascii_ignore_case(fb, b"consolas")
                            || contains_ascii_ignore_case(fb, b"mono")
                            || contains_ascii_ignore_case(fb, b"menlo");
                    }
                }
                _ => {}
            }
        }
    }

    let mut has_text_children = false;
    for child in run.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "t" | "delText" => {
                if child.text().is_some_and(|t| !t.is_empty()) {
                    has_text_children = true;
                }
            }
            "tab" | "br" | "cr" => has_text_children = true,
            "footnoteReference" => {
                if let Some(fid) = attr_local(child, "id")
                    && let Some(clean_id) = footnote_ids.get(fid)
                {
                    out.push_str("<a epub:type=\"noteref\" href=\"notes.xhtml#");
                    xml_escape_into(clean_id, out);
                    out.push_str("\"><sup>");
                    xml_escape_into(fid, out);
                    out.push_str("</sup></a>");
                }
            }
            "endnoteReference" => {
                if let Some(eid) = attr_local(child, "id")
                    && let Some(clean_id) = endnote_ids.get(eid)
                {
                    out.push_str("<a epub:type=\"noteref\" href=\"notes.xhtml#");
                    xml_escape_into(clean_id, out);
                    out.push_str("\"><sup>");
                    xml_escape_into(eid, out);
                    out.push_str("</sup></a>");
                }
            }
            "drawing" | "pict" => {
                for desc in child.descendants().filter(|n| n.is_element()) {
                    let rid = match desc.tag_name().name() {
                        "blip" => attr_local(desc, "embed"),
                        "imagedata" => attr_local(desc, "id"),
                        _ => None,
                    };
                    if let Some(rid) = rid
                        && let Some(href) = rid_to_img.get(rid)
                    {
                        out.push_str("<img src=\"");
                        xml_escape_into(href, out);
                        out.push_str("\" alt=\"\"/>");
                        break;
                    }
                }
            }
            _ => {}
        }
    }

    if !has_text_children {
        return;
    }

    let start_len = out.len();
    match vert {
        Some("superscript") => out.push_str("<sup>"),
        Some("subscript") => out.push_str("<sub>"),
        _ => {}
    }
    if bold {
        out.push_str("<strong>");
    }
    if italic {
        out.push_str("<em>");
    }
    if strike {
        out.push_str("<s>");
    }
    if underline {
        out.push_str("<u>");
    }
    if small_caps {
        out.push_str("<span class=\"scaps\">");
    }
    if is_mono {
        out.push_str("<code>");
    }

    let body_start = out.len();
    for child in run.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "t" | "delText" => {
                if let Some(t) = child.text() {
                    xml_escape_into(t, out);
                }
            }
            "tab" => out.push(' '),
            "br" | "cr" => out.push_str("<br/>"),
            _ => {}
        }
    }
    if out.len() == body_start {
        out.truncate(start_len);
        return;
    }

    if is_mono {
        out.push_str("</code>");
    }
    if small_caps {
        out.push_str("</span>");
    }
    if underline {
        out.push_str("</u>");
    }
    if strike {
        out.push_str("</s>");
    }
    if italic {
        out.push_str("</em>");
    }
    if bold {
        out.push_str("</strong>");
    }
    match vert {
        Some("superscript") => out.push_str("</sup>"),
        Some("subscript") => out.push_str("</sub>"),
        _ => {}
    }
}

fn render_docx_table(
    tbl: Node<'_, '_>,
    rels: &HashMap<String, (String, bool)>,
    rid_to_img: &HashMap<String, String>,
    footnote_ids: &HashMap<String, String>,
    endnote_ids: &HashMap<String, String>,
    out: &mut String,
) {
    struct DocxCell {
        cell_tag: &'static str,
        colspan: u16,
        rowspan: u16,
        html: String,
    }
    let mut grid_rows: Vec<Vec<DocxCell>> = Vec::new();
    // Map logical column index -> (origin_row_idx, origin_cell_idx_in_row)
    let mut active_vmerge: HashMap<usize, (usize, usize)> = HashMap::new();

    for (r_idx, tr) in tbl
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "tr")
        .enumerate()
    {
        let is_header = tr
            .children()
            .find(|c| c.tag_name().name() == "trPr")
            .is_some_and(|p| p.children().any(|c| c.tag_name().name() == "tblHeader"))
            || r_idx == 0;
        let cell_tag = if is_header { "th" } else { "td" };
        let mut row_cells: Vec<DocxCell> = Vec::new();
        let mut col_cursor = 0usize;

        for tc in tr
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "tc")
        {
            let tc_pr = tc.children().find(|c| c.tag_name().name() == "tcPr");
            let colspan = tc_pr
                .and_then(|p| p.children().find(|c| c.tag_name().name() == "gridSpan"))
                .and_then(|g| attr_local(g, "val"))
                .and_then(|v| v.parse::<u16>().ok())
                .unwrap_or(1)
                .max(1);
            let vmerge_node =
                tc_pr.and_then(|p| p.children().find(|c| c.tag_name().name() == "vMerge"));
            let vmerge_val = vmerge_node.map(|vm| attr_local(vm, "val").unwrap_or("continue"));
            let span_width = colspan as usize;

            if matches!(vmerge_val, Some(v) if !v.eq_ignore_ascii_case("restart")) {
                // Continuation of an active vertical merge above: extend origin cell's rowspan
                if let Some(&(orig_r, orig_c)) = active_vmerge.get(&col_cursor)
                    && let Some(orig_cell) =
                        grid_rows.get_mut(orig_r).and_then(|r| r.get_mut(orig_c))
                {
                    orig_cell.rowspan = orig_cell.rowspan.saturating_add(1);
                }
                col_cursor += span_width;
                continue;
            }

            let mut cell_parts = Vec::new();
            for p in tc
                .children()
                .filter(|n| n.is_element() && n.tag_name().name() == "p")
            {
                let inner = render_docx_p_inlines(p, rels, rid_to_img, footnote_ids, endnote_ids);
                if !inner.trim().is_empty() {
                    cell_parts.push(inner);
                }
            }
            let cell_idx = row_cells.len();
            row_cells.push(DocxCell {
                cell_tag,
                colspan,
                rowspan: 1,
                html: cell_parts.join("<br/>"),
            });
            if matches!(vmerge_val, Some(v) if v.eq_ignore_ascii_case("restart")) {
                for c in col_cursor..col_cursor + span_width {
                    active_vmerge.insert(c, (r_idx, cell_idx));
                }
            } else {
                for c in col_cursor..col_cursor + span_width {
                    active_vmerge.remove(&c);
                }
            }
            col_cursor += span_width;
        }
        grid_rows.push(row_cells);
    }

    out.push_str("<table>\n");
    for row in grid_rows {
        out.push_str("  <tr>");
        for cell in row {
            let cs_attr = if cell.colspan > 1 {
                format!(" colspan=\"{}\"", cell.colspan)
            } else {
                String::new()
            };
            let rs_attr = if cell.rowspan > 1 {
                format!(" rowspan=\"{}\"", cell.rowspan)
            } else {
                String::new()
            };
            out.push_str(&format!(
                "<{tag}{cs_attr}{rs_attr}>{}</{tag}>",
                cell.html,
                tag = cell.cell_tag
            ));
        }
        out.push_str("</tr>\n");
    }
    out.push_str("</table>\n");
}

// ============================================================================
// Pure-Rust OpenDocument Text (.odt) Parser
// ============================================================================

#[derive(Clone, Debug, Default)]
struct OdtStyle {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    sup: bool,
    sub: bool,
    mono: bool,
    align: Option<&'static str>,
}

/// Fast metadata + first-cover-only inspection for `.odt` files (skips parsing `content.xml`
/// and avoids reading up to 500 embedded picture entries during library import).
pub(crate) fn inspect_odt_file(path: &Path, fallback_title: &str) -> Result<InspectedDocBook> {
    let file = File::open(path).with_context(|| format!("Couldn't open {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file)
        .with_context(|| format!("Couldn't open ODT archive {}", path.display()))?;

    if zip.by_name("content.xml").is_err() {
        bail!("This ODT file is missing content.xml.");
    }

    let mut title = fallback_title.to_owned();
    let mut authors: Vec<String> = Vec::new();
    let mut description: Option<String> = None;

    if let Some(meta_xml) = read_zip_text(&mut zip, "meta.xml", 2 * 1024 * 1024)
        && let Ok(mdoc) = Document::parse(&meta_xml)
    {
        for node in mdoc.descendants().filter(|n| n.is_element()) {
            match node.tag_name().name() {
                "title" => {
                    let t = node_text(node);
                    if !t.is_empty() {
                        title = t;
                    }
                }
                "creator" | "initial-creator" => {
                    let a = node_text(node);
                    if !a.is_empty() && !authors.contains(&a) {
                        authors.push(a);
                    }
                }
                "description" | "subject" if description.is_none() => {
                    let d = node_text(node);
                    if !d.is_empty() {
                        description = Some(d);
                    }
                }
                _ => {}
            }
        }
    }

    let mut cover: Option<(&'static str, Vec<u8>)> = None;
    for i in 0..zip.len() {
        let Ok(entry) = zip.by_index(i) else {
            continue;
        };
        if entry.is_dir() || entry.size() > MAX_EMBEDDED_IMAGE_BYTES {
            continue;
        }
        let Ok(name) = entry.name() else {
            continue;
        };
        if !name.starts_with("Pictures/") && !name.starts_with("media/") {
            continue;
        }
        let mut bytes = Vec::with_capacity((entry.size() as usize).min(4 * 1024 * 1024));
        if entry
            .take(MAX_EMBEDDED_IMAGE_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_ok()
            && bytes.len() as u64 <= MAX_EMBEDDED_IMAGE_BYTES
            && let Some((_, ext)) = sniff_image_mime_and_ext(&bytes)
        {
            cover = Some((ext, bytes));
            break;
        }
    }

    let isbn = description
        .as_deref()
        .and_then(extract_isbn_from_text)
        .as_deref()
        .and_then(normalize_isbn)
        .unwrap_or_default();

    Ok(InspectedDocBook {
        title,
        author: authors.join("; "),
        series: String::new(),
        series_index: String::new(),
        isbn,
        asin: String::new(),
        direction: "ltr".into(),
        cover,
    })
}

pub fn parse_odt_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let file = File::open(path).with_context(|| format!("Couldn't open {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file)
        .with_context(|| format!("Couldn't open ODT archive {}", path.display()))?;

    let mut book = NormalizedBook {
        title: fallback_title.to_owned(),
        language: "en".into(),
        ..Default::default()
    };

    // 1. Metadata (meta.xml)
    if let Some(meta_xml) = read_zip_text(&mut zip, "meta.xml", 2 * 1024 * 1024)
        && let Ok(mdoc) = Document::parse(&meta_xml)
    {
        for node in mdoc.descendants().filter(|n| n.is_element()) {
            match node.tag_name().name() {
                "title" => {
                    let t = node_text(node);
                    if !t.is_empty() {
                        book.title = t;
                    }
                }
                "creator" | "initial-creator" => {
                    let a = node_text(node);
                    if !a.is_empty() && !book.authors.contains(&a) {
                        book.authors.push(a);
                    }
                }
                "description" | "subject" if book.description.is_none() => {
                    let d = node_text(node);
                    if !d.is_empty() {
                        book.description = Some(d);
                    }
                }
                "language" => {
                    let l = node_text(node);
                    if !l.is_empty() {
                        book.language = l;
                    }
                }
                "creation-date" | "date" if book.issue_date.is_none() => {
                    let d = node_text(node);
                    if d.len() >= 10 {
                        book.issue_date = Some(d[..10].to_owned());
                    }
                }
                _ => {}
            }
        }
    }

    // 2. Load embedded images from Pictures/*
    let mut pic_hrefs: HashMap<String, String> = HashMap::new();
    let entry_names: Vec<String> = (0..zip.len())
        .filter_map(|i| {
            zip.by_index(i)
                .ok()
                .and_then(|e| e.name().ok().map(|s| s.into_owned()))
        })
        .collect();
    for entry_name in entry_names {
        if book.images.len() >= MAX_EMBEDDED_IMAGES {
            break;
        }
        if !entry_name.starts_with("Pictures/") && !entry_name.starts_with("media/") {
            continue;
        }
        if let Some(bytes) = read_zip_bytes(&mut zip, &entry_name, MAX_EMBEDDED_IMAGE_BYTES)
            && let Some((mime, ext)) = sniff_image_mime_and_ext(&bytes)
        {
            let href = format!("images/odt_{}.{ext}", book.images.len());
            pic_hrefs.insert(entry_name.clone(), href.clone());
            book.images.push(NormalizedImage {
                href,
                mime: mime.to_owned(),
                bytes,
            });
        }
    }

    // 3. Parse content.xml
    let content_xml = read_zip_text(&mut zip, "content.xml", MAX_DOC_FILE_BYTES)
        .ok_or_else(|| anyhow::anyhow!("This ODT file is missing content.xml."))?;
    let cdoc = Document::parse(&content_xml).context("Couldn't parse ODT content.xml.")?;

    // Automatic styles map
    let mut styles: HashMap<String, OdtStyle> = HashMap::new();
    for st in cdoc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "style")
    {
        let Some(name) = attr_local(st, "name") else {
            continue;
        };
        let mut s = OdtStyle::default();
        for prop in st.children().filter(|c| c.is_element()) {
            match prop.tag_name().name() {
                "text-properties" => {
                    if let Some(fw) = attr_local(prop, "font-weight")
                        && (fw == "bold" || fw.parse::<u16>().is_ok_and(|w| w >= 600))
                    {
                        s.bold = true;
                    }
                    if attr_local(prop, "font-style")
                        .is_some_and(|v| v == "italic" || v == "oblique")
                    {
                        s.italic = true;
                    }
                    if attr_local(prop, "text-underline-style").is_some_and(|v| v != "none") {
                        s.underline = true;
                    }
                    if attr_local(prop, "text-line-through-style").is_some_and(|v| v != "none") {
                        s.strike = true;
                    }
                    if let Some(pos) = attr_local(prop, "text-position") {
                        let low = pos.to_ascii_lowercase();
                        if low.starts_with("super") {
                            s.sup = true;
                        } else if low.starts_with("sub") {
                            s.sub = true;
                        }
                    }
                    if let Some(fnm) =
                        attr_local(prop, "font-name").or_else(|| attr_local(prop, "font-family"))
                    {
                        let l = fnm.to_ascii_lowercase();
                        if l.contains("mono") || l.contains("courier") || l.contains("consolas") {
                            s.mono = true;
                        }
                    }
                }
                "paragraph-properties" => {
                    if let Some(al) = attr_local(prop, "text-align") {
                        s.align = match al {
                            "center" => Some("center"),
                            "right" | "end" => Some("right"),
                            "justify" => Some("justify"),
                            _ => None,
                        };
                    }
                }
                _ => {}
            }
        }
        styles.insert(name.to_owned(), s);
    }

    let office_text = cdoc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "text")
        .ok_or_else(|| anyhow::anyhow!("This ODT file has no <office:text> body."))?;

    let mut cur_title = book.title.clone();
    let mut cur_html = String::new();
    let mut chapter_has_lead = false;

    for child in office_text.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "h" => {
                let lvl = attr_local(child, "outline-level")
                    .and_then(|v| v.parse::<u8>().ok())
                    .unwrap_or(1)
                    .clamp(1, 6);
                let inner = render_odt_inlines(child, &styles, &pic_hrefs, &mut book.footnotes);
                if inner.trim().is_empty() {
                    continue;
                }
                let plain = node_text(child);
                if lvl == 1 && !cur_html.trim().is_empty() {
                    let href = format!("ch{}.xhtml", book.chapters.len());
                    book.chapters.push(NormalizedChapter {
                        title: cur_title.clone(),
                        href,
                        body_xhtml: std::mem::take(&mut cur_html),
                    });
                    chapter_has_lead = false;
                }
                if lvl == 1 && !plain.is_empty() {
                    cur_title = plain;
                }
                cur_html.push_str(&format!("<h{lvl}>{inner}</h{lvl}>\n"));
            }
            "p" => {
                let st = attr_local(child, "style-name").and_then(|s| styles.get(s));
                let align_css = st
                    .and_then(|s| s.align)
                    .map(|a| format!(" style=\"text-align: {a};\""))
                    .unwrap_or_default();
                let inner = render_odt_inlines(child, &styles, &pic_hrefs, &mut book.footnotes);
                if inner.trim().is_empty() {
                    continue;
                }
                let wrapped = apply_odt_style(inner, st);
                let is_caption_or_styled = st.is_some_and(|s| {
                    s.italic || s.bold || matches!(s.align, Some("center" | "right"))
                }) || wrapped.starts_with("<img ")
                    || wrapped.starts_with("Figure ")
                    || wrapped.starts_with("Fig. ")
                    || wrapped.starts_with("Table ");
                if !chapter_has_lead && !is_caption_or_styled {
                    cur_html.push_str(&format!(
                        "<p class=\"chapter-lead\"{align_css}>{wrapped}</p>\n"
                    ));
                    chapter_has_lead = true;
                } else {
                    cur_html.push_str(&format!("<p{align_css}>{wrapped}</p>\n"));
                }
            }
            "list" => {
                render_odt_list(
                    child,
                    &styles,
                    &pic_hrefs,
                    &mut book.footnotes,
                    &mut cur_html,
                );
            }
            "table" => {
                render_odt_table(
                    child,
                    &styles,
                    &pic_hrefs,
                    &mut book.footnotes,
                    &mut cur_html,
                );
            }
            _ => {}
        }
    }

    if !cur_html.trim().is_empty() {
        let href = format!("ch{}.xhtml", book.chapters.len());
        book.chapters.push(NormalizedChapter {
            title: cur_title,
            href,
            body_xhtml: cur_html,
        });
    }

    Ok(book)
}

fn apply_odt_style(mut html: String, st: Option<&OdtStyle>) -> String {
    let Some(s) = st else {
        return html;
    };
    if s.mono {
        html = format!("<code>{html}</code>");
    }
    if s.underline {
        html = format!("<u>{html}</u>");
    }
    if s.strike {
        html = format!("<s>{html}</s>");
    }
    if s.italic {
        html = format!("<em>{html}</em>");
    }
    if s.bold {
        html = format!("<strong>{html}</strong>");
    }
    if s.sup {
        html = format!("<sup>{html}</sup>");
    } else if s.sub {
        html = format!("<sub>{html}</sub>");
    }
    html
}

fn render_odt_inlines(
    node: Node<'_, '_>,
    styles: &HashMap<String, OdtStyle>,
    pics: &HashMap<String, String>,
    footnotes: &mut Vec<NormalizedFootnote>,
) -> String {
    let mut out = String::new();
    for child in node.children() {
        if child.is_text() {
            if let Some(t) = child.text() {
                xml_escape_into(t, &mut out);
            }
            continue;
        }
        if !child.is_element() {
            continue;
        }
        match child.tag_name().name() {
            "span" => {
                let st = attr_local(child, "style-name").and_then(|s| styles.get(s));
                let inner = render_odt_inlines(child, styles, pics, footnotes);
                out.push_str(&apply_odt_style(inner, st));
            }
            "s" => {
                let cnt = attr_local(child, "c")
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(1)
                    .min(16);
                for _ in 0..cnt {
                    out.push(' ');
                }
            }
            "tab" => out.push(' '),
            "line-break" => out.push_str("<br/>"),
            "a" => {
                let href = attr_local(child, "href").unwrap_or("").trim();
                let inner = render_odt_inlines(child, styles, pics, footnotes);
                if href.starts_with("http://")
                    || href.starts_with("https://")
                    || href.starts_with("mailto:")
                {
                    out.push_str(&format!("<a href=\"{}\">{inner}</a>", xml_escape(href)));
                } else {
                    out.push_str(&inner);
                }
            }
            "note" => {
                let raw_id = attr_local(child, "id").unwrap_or("");
                let fn_id = if raw_id.is_empty() {
                    format!("odt_fn_{}", footnotes.len() + 1)
                } else {
                    sanitize_id(raw_id)
                };
                let citation = child
                    .children()
                    .find(|c| c.tag_name().name() == "note-citation")
                    .map(node_text)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| (footnotes.len() + 1).to_string());
                let mut note_html = String::new();
                if let Some(body) = child
                    .children()
                    .find(|c| c.tag_name().name() == "note-body")
                {
                    for p in body
                        .children()
                        .filter(|c| c.is_element() && c.tag_name().name() == "p")
                    {
                        let mut dummy = Vec::new();
                        let inner = render_odt_inlines(p, styles, pics, &mut dummy);
                        if !inner.trim().is_empty() {
                            note_html.push_str(&format!("<p>{inner}</p>"));
                        }
                    }
                }
                if !note_html.trim().is_empty() {
                    footnotes.push(NormalizedFootnote {
                        id: fn_id.clone(),
                        body_xhtml: note_html,
                    });
                    out.push_str(&format!(
                        "<a epub:type=\"noteref\" href=\"notes.xhtml#{}\"><sup>{}</sup></a>",
                        xml_escape(&fn_id),
                        xml_escape(&citation)
                    ));
                }
            }
            "frame" => {
                if let Some(img) = child
                    .descendants()
                    .find(|n| n.is_element() && n.tag_name().name() == "image")
                    && let Some(href) = attr_local(img, "href")
                {
                    let key = href.trim().trim_start_matches("./");
                    if let Some(mapped) = pics.get(key) {
                        out.push_str(&format!("<img src=\"{}\" alt=\"\"/>", xml_escape(mapped)));
                    }
                }
            }
            _ => out.push_str(&render_odt_inlines(child, styles, pics, footnotes)),
        }
    }
    out
}

fn render_odt_list(
    list: Node<'_, '_>,
    styles: &HashMap<String, OdtStyle>,
    pics: &HashMap<String, String>,
    footnotes: &mut Vec<NormalizedFootnote>,
    out: &mut String,
) {
    out.push_str("<ul>\n");
    for item in list
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "list-item")
    {
        let mut parts = Vec::new();
        for ch in item.children().filter(|n| n.is_element()) {
            match ch.tag_name().name() {
                "p" | "h" => {
                    let inner = render_odt_inlines(ch, styles, pics, footnotes);
                    if !inner.trim().is_empty() {
                        parts.push(inner);
                    }
                }
                "list" => {
                    let mut nested = String::new();
                    render_odt_list(ch, styles, pics, footnotes, &mut nested);
                    parts.push(nested);
                }
                _ => {}
            }
        }
        if !parts.is_empty() {
            out.push_str(&format!("  <li>{}</li>\n", parts.join(" ")));
        }
    }
    out.push_str("</ul>\n");
}

fn render_odt_table(
    tbl: Node<'_, '_>,
    styles: &HashMap<String, OdtStyle>,
    pics: &HashMap<String, String>,
    footnotes: &mut Vec<NormalizedFootnote>,
    out: &mut String,
) {
    out.push_str("<table>\n");
    let mut emit_row = |tr: Node<'_, '_>, is_header: bool| {
        let cell_tag = if is_header { "th" } else { "td" };
        out.push_str("  <tr>");
        for tc in tr
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "table-cell")
        {
            let mut attrs = String::new();
            if let Some(cs) = attr_local(tc, "number-columns-spanned")
                && cs.parse::<u16>().is_ok_and(|v| v > 1)
            {
                attrs.push_str(&format!(" colspan=\"{cs}\""));
            }
            if let Some(rs) = attr_local(tc, "number-rows-spanned")
                && rs.parse::<u16>().is_ok_and(|v| v > 1)
            {
                attrs.push_str(&format!(" rowspan=\"{rs}\""));
            }
            let mut parts = Vec::new();
            for p in tc
                .children()
                .filter(|n| n.is_element() && matches!(n.tag_name().name(), "p" | "h"))
            {
                let inner = render_odt_inlines(p, styles, pics, footnotes);
                if !inner.trim().is_empty() {
                    parts.push(inner);
                }
            }
            out.push_str(&format!(
                "<{cell_tag}{attrs}>{}</{cell_tag}>",
                parts.join("<br/>")
            ));
        }
        out.push_str("</tr>\n");
    };

    let mut row_idx = 0usize;
    for child in tbl.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "table-header-rows" => {
                for tr in child
                    .children()
                    .filter(|n| n.is_element() && n.tag_name().name() == "table-row")
                {
                    emit_row(tr, true);
                    row_idx += 1;
                }
            }
            "table-row" => {
                emit_row(child, row_idx == 0);
                row_idx += 1;
            }
            _ => {}
        }
    }
    out.push_str("</table>\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::images::encode_opaque_jpeg_rgb;
    use image::{Rgb, RgbImage};
    use std::io::Write as _;
    use uuid::Uuid;

    fn sample_jpeg_b64() -> (Vec<u8>, String) {
        let img = RgbImage::from_pixel(40, 60, Rgb([40, 90, 180]));
        let jpg = encode_opaque_jpeg_rgb(&img, 80).unwrap();
        // Minimal base64 encoder for tests
        const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in jpg.chunks(3) {
            let b0 = chunk[0] as u32;
            let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
            let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
            let n = (b0 << 16) | (b1 << 8) | b2;
            out.push(CHARS[((n >> 18) & 63) as usize] as char);
            out.push(CHARS[((n >> 12) & 63) as usize] as char);
            out.push(if chunk.len() > 1 {
                CHARS[((n >> 6) & 63) as usize] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                CHARS[(n & 63) as usize] as char
            } else {
                '='
            });
        }
        (jpg, out)
    }

    #[test]
    fn parses_fb2_with_cover_sequence_poem_and_popup_footnotes() {
        let dir = std::env::temp_dir().join(format!("kindle-fb2-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let (_, b64) = sample_jpeg_b64();
        let fb2 = format!(
            r##"<?xml version="1.0" encoding="UTF-8"?>
<FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0" xmlns:l="http://www.w3.org/1999/xlink">
  <description>
    <title-info>
      <author><first-name>Leo</first-name><last-name>Tolstoy</last-name></author>
      <book-title>War and Peace</book-title>
      <lang>en</lang>
      <sequence name="Russian Classics" number="1"/>
      <coverpage><image l:href="#cover.jpg"/></coverpage>
    </title-info>
    <publish-info><publisher>Classic Press</publisher><isbn>978-0-14-044793-4</isbn></publish-info>
  </description>
  <body>
    <section>
      <title><p>Book One</p></title>
      <epigraph><p>All happy families.</p></epigraph>
      <p>Prince Andrei spoke<a l:href="#n1" type="note">[1]</a> softly.</p>
      <poem><stanza><v>Line one</v><v>Line two</v></stanza></poem>
    </section>
  </body>
  <body name="notes">
    <section id="n1"><p>Historical footnote text.</p></section>
  </body>
  <binary id="cover.jpg" content-type="image/jpeg">{b64}</binary>
</FictionBook>"##
        );
        let p = dir.join("war.fb2");
        fs::write(&p, fb2.as_bytes()).unwrap();
        let book = parse_fb2_file(&p, "Fallback").unwrap();
        assert_eq!(book.title, "War and Peace");
        assert_eq!(book.authors, vec!["Leo Tolstoy"]);
        assert_eq!(book.series.as_deref(), Some("Russian Classics"));
        assert_eq!(book.series_index.as_deref(), Some("1"));
        assert!(book.cover_href.is_some());
        assert_eq!(book.footnotes.len(), 1);
        assert!(
            book.chapters[0]
                .body_xhtml
                .contains("epub:type=\"noteref\"")
        );
        assert!(book.chapters[0].body_xhtml.contains("notes.xhtml#n1"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parses_docx_with_headings_footnotes_images_and_colspan_tables() {
        let dir = std::env::temp_dir().join(format!("kindle-docx-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let docx_path = dir.join("spec.docx");
        let (jpg, _) = sample_jpeg_b64();
        {
            let f = File::create(&docx_path).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opt = zip::write::SimpleFileOptions::default();
            z.start_file("docProps/core.xml", opt).unwrap();
            z.write_all(br#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Design Doc</dc:title><dc:creator>Ada</dc:creator></cp:coreProperties>"#).unwrap();
            z.start_file("word/_rels/document.xml.rels", opt).unwrap();
            z.write_all(br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rImg1" Target="media/fig1.jpg"/></Relationships>"#).unwrap();
            z.start_file("word/media/fig1.jpg", opt).unwrap();
            z.write_all(&jpg).unwrap();
            z.start_file("word/footnotes.xml", opt).unwrap();
            z.write_all(br#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:footnote w:id="1"><w:p><w:r><w:t>Foot note body.</w:t></w:r></w:p></w:footnote></w:footnotes>"#).unwrap();
            z.start_file("word/document.xml", opt).unwrap();
            z.write_all(br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Chapter One</w:t></w:r></w:p><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Hello</w:t></w:r><w:r><w:footnoteReference w:id="1"/></w:r></w:p><w:p><w:r><w:drawing><a:blip r:embed="rImg1"/></w:drawing></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>Col1</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Wide Header</w:t></w:r></w:p></w:tc></w:tr><w:tr><w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>Rowspan Cell</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>R1C2</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>R1C3</w:t></w:r></w:p></w:tc></w:tr><w:tr><w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc><w:tc><w:p><w:r><w:t>R2C2</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>R2C3</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:body></w:document>"#).unwrap();
            z.finish().unwrap();
        }
        let book = parse_docx_file(&docx_path, "Fallback").unwrap();
        assert_eq!(book.title, "Design Doc");
        assert_eq!(book.authors, vec!["Ada"]);
        assert_eq!(book.images.len(), 1);
        assert_eq!(book.footnotes.len(), 1);
        assert!(book.chapters[0].body_xhtml.contains("colspan=\"2\""));
        assert!(
            book.chapters[0]
                .body_xhtml
                .contains("<td rowspan=\"2\">Rowspan Cell</td>")
        );
        assert!(
            !book.chapters[0]
                .body_xhtml
                .contains("<tr><td></td><td>R2C2")
        );
        assert!(book.chapters[0].body_xhtml.contains("notes.xhtml#fn_1"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parses_odt_with_styles_notes_and_spanned_table() {
        let dir = std::env::temp_dir().join(format!("kindle-odt-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let odt_path = dir.join("memo.odt");
        {
            let f = File::create(&odt_path).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opt = zip::write::SimpleFileOptions::default();
            z.start_file("meta.xml", opt).unwrap();
            z.write_all(br#"<office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/"><office:meta><dc:title>ODT Memo</dc:title><dc:creator>Grace</dc:creator></office:meta></office:document-meta>"#).unwrap();
            z.start_file("content.xml", opt).unwrap();
            z.write_all(br#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"><office:automatic-styles><style:style style:name="T1"><style:text-properties fo:font-weight="bold"/></style:style></office:automatic-styles><office:body><office:text><text:h text:outline-level="1">Overview</text:h><text:p><text:span text:style-name="T1">Bold</text:span> text<text:note text:id="ftn1"><text:note-citation>1</text:note-citation><text:note-body><text:p>ODT note!</text:p></text:note-body></text:note></text:p><table:table><table:table-row><table:table-cell table:number-columns-spanned="2"><text:p>Merged</text:p></table:table-cell></table:table-row></table:table></office:text></office:body></office:document-content>"#).unwrap();
            z.finish().unwrap();
        }
        let book = parse_odt_file(&odt_path, "Fallback").unwrap();
        assert_eq!(book.title, "ODT Memo");
        assert_eq!(book.authors, vec!["Grace"]);
        assert_eq!(book.footnotes.len(), 1);
        assert!(
            book.chapters[0]
                .body_xhtml
                .contains("<strong>Bold</strong>")
        );
        assert!(book.chapters[0].body_xhtml.contains("colspan=\"2\""));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn fast_inspect_fb2_docx_odt_extracts_metadata_and_cover_only() {
        let dir = std::env::temp_dir().join(format!("kindle-fast-inspect-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let (jpg, b64) = sample_jpeg_b64();

        // 1. FB2 with intentionally invalid <body> XML (proves body wasn't parsed!) and 2 binaries
        let fb2 = format!(
            r##"<?xml version="1.0" encoding="windows-1251"?>
<FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0" xmlns:l="http://www.w3.org/1999/xlink">
  <description>
    <title-info>
      <author><first-name>Fyodor</first-name><last-name>Dostoevsky</last-name></author>
      <book-title>Crime and Punishment</book-title>
      <lang>en</lang>
      <sequence name="Classics" number="2"/>
      <coverpage><image l:href="#cov.jpg"/></coverpage>
    </title-info>
    <publish-info><isbn>978-0-14-044913-6</isbn></publish-info>
  </description>
  <body><section><p>Body text</p></section></body>
  <binary id="other.jpg" content-type="image/jpeg">NOT_EVEN_AN_IMAGE</binary>
  <binary id="cov.jpg" content-type="image/jpeg">{b64}</binary>
</FictionBook>"##
        );
        let fb2_path = dir.join("crime.fb2");
        fs::write(&fb2_path, fb2.as_bytes()).unwrap();
        let fb2_meta = inspect_fb2_file(&fb2_path, "Fallback").unwrap();
        assert_eq!(fb2_meta.title, "Crime and Punishment");
        assert_eq!(fb2_meta.author, "Fyodor Dostoevsky");
        assert_eq!(fb2_meta.series, "Classics");
        assert_eq!(fb2_meta.series_index, "2");
        assert_eq!(fb2_meta.isbn, "9780140449136");
        assert_eq!(fb2_meta.cover.as_ref().map(|(ext, _)| *ext), Some("jpg"));
        assert_eq!(fb2_meta.cover.unwrap().1, jpg);

        // 2. DOCX with core.xml + cover image and huge/unparsed document.xml
        let docx_path = dir.join("fast.docx");
        {
            let f = File::create(&docx_path).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opt = zip::write::SimpleFileOptions::default();
            z.start_file("docProps/core.xml", opt).unwrap();
            z.write_all(br#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Fast DOCX</dc:title><dc:creator>Alan Turing</dc:creator></cp:coreProperties>"#).unwrap();
            z.start_file("word/_rels/document.xml.rels", opt).unwrap();
            z.write_all(br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rImg1" Target="media/cover.jpg"/></Relationships>"#).unwrap();
            z.start_file("word/media/cover.jpg", opt).unwrap();
            z.write_all(&jpg).unwrap();
            z.start_file("word/document.xml", opt).unwrap();
            z.write_all(b"<w:document/>").unwrap();
            z.finish().unwrap();
        }
        let docx_meta = inspect_docx_file(&docx_path, "Fallback").unwrap();
        assert_eq!(docx_meta.title, "Fast DOCX");
        assert_eq!(docx_meta.author, "Alan Turing");
        assert_eq!(docx_meta.cover.as_ref().map(|(ext, _)| *ext), Some("jpg"));

        // 3. ODT with meta.xml + Pictures/cover.jpg
        let odt_path = dir.join("fast.odt");
        {
            let f = File::create(&odt_path).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opt = zip::write::SimpleFileOptions::default();
            z.start_file("meta.xml", opt).unwrap();
            z.write_all(br#"<office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/"><office:meta><dc:title>Fast ODT</dc:title><dc:creator>Ada</dc:creator></office:meta></office:document-meta>"#).unwrap();
            z.start_file("Pictures/cover.jpg", opt).unwrap();
            z.write_all(&jpg).unwrap();
            z.start_file("content.xml", opt).unwrap();
            z.write_all(b"<office:document-content/>").unwrap();
            z.finish().unwrap();
        }
        let odt_meta = inspect_odt_file(&odt_path, "Fallback").unwrap();
        assert_eq!(odt_meta.title, "Fast ODT");
        assert_eq!(odt_meta.author, "Ada");
        assert_eq!(odt_meta.cover.as_ref().map(|(ext, _)| *ext), Some("jpg"));

        // 4. decode_xml_bytes keeps UTF-8 decl untouched and patches non-UTF-8 decl cleanly
        let utf8_xml = r#"<?xml version="1.0" encoding="UTF-8"?><root/>"#;
        assert_eq!(decode_xml_bytes(utf8_xml.as_bytes()), utf8_xml);
        let patched = decode_xml_bytes(br#"<?xml version="1.0" encoding="windows-1251"?><root/>"#);
        assert!(Document::parse(&patched).is_ok());

        let _ = fs::remove_dir_all(dir);
    }
}
