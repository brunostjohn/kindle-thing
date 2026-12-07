use crate::engine::{
    doc_tech::{parse_asciidoc_file, parse_latex_file, parse_org_file},
    doc_text::{parse_html_file, parse_markdown_file, parse_rtf_file, parse_txt_file},
    doc_xml::{
        inspect_docx_file, inspect_fb2_file, inspect_fb2_zip_file, inspect_odt_file,
        parse_docx_file, parse_fb2_file, parse_fb2_zip_file, parse_odt_file,
    },
    epub_kfx::{EpubCompileOverrides, compile_epub_to_kfx_with_overrides},
    kfx::ValidationSummary,
    metadata::{extract_isbn_from_text, normalize_asin, normalize_isbn},
    sidecars::KindleSidecarBundle,
};
use anyhow::{Context, Result, bail};
use std::{
    fs::{self, File},
    io::{BufWriter, Write as _},
    path::{Component, Path, PathBuf},
};

pub const MAX_DOC_FILE_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_EMBEDDED_IMAGE_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_EMBEDDED_IMAGES: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocFormat {
    Fb2,
    Fb2Zip,
    Docx,
    Odt,
    Markdown,
    Html,
    Rtf,
    Txt,
    Latex,
    Org,
    AsciiDoc,
}

impl DocFormat {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fb2 | Self::Fb2Zip => "FictionBook (FB2)",
            Self::Docx => "Word (DOCX)",
            Self::Odt => "OpenDocument (ODT)",
            Self::Markdown => "Markdown",
            Self::Html => "HTML",
            Self::Rtf => "Rich Text (RTF)",
            Self::Txt => "Plain Text",
            Self::Latex => "LaTeX",
            Self::Org => "Org-mode",
            Self::AsciiDoc => "AsciiDoc",
        }
    }
}

#[derive(Clone, Debug)]
pub struct NormalizedImage {
    /// Relative path inside EPUB `OEBPS/`, e.g. `"images/img0.jpg"`.
    pub href: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct NormalizedChapter {
    pub title: String,
    /// Relative filename inside `OEBPS/`, e.g. `"ch0.xhtml"`.
    pub href: String,
    /// Valid XHTML body fragment placed inside `<body>...</body>`.
    pub body_xhtml: String,
}

#[derive(Clone, Debug)]
pub struct NormalizedFootnote {
    pub id: String,
    /// Safe XHTML content rendered inside `<aside id="{id}" epub:type="footnote">`.
    pub body_xhtml: String,
}

#[derive(Clone, Debug, Default)]
pub struct NormalizedBook {
    pub title: String,
    pub authors: Vec<String>,
    pub language: String,
    pub rtl: bool,
    pub series: Option<String>,
    pub series_index: Option<String>,
    pub publisher: Option<String>,
    pub description: Option<String>,
    pub issue_date: Option<String>,
    pub isbn: Option<String>,
    pub asin: Option<String>,
    pub extra_css: String,
    /// Optional cover image href (matching one entry in `images`).
    pub cover_href: Option<String>,
    pub images: Vec<NormalizedImage>,
    pub chapters: Vec<NormalizedChapter>,
    pub footnotes: Vec<NormalizedFootnote>,
}

#[derive(Clone, Debug)]
pub struct InspectedDocBook {
    pub title: String,
    pub author: String,
    pub series: String,
    pub series_index: String,
    pub isbn: String,
    pub asin: String,
    pub direction: String,
    pub cover: Option<(&'static str, Vec<u8>)>,
}

struct TempFileGuard(Option<PathBuf>);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fs::remove_file(p);
        }
    }
}

/// Detect whether `path` is a supported non-EPUB rich document or ebook format
/// (`.fb2`, `.fb2.zip`, `.docx`, `.odt`, `.md`, `.markdown`, `.html`, `.htm`, `.xhtml`, `.rtf`, `.txt`).
pub fn detect_doc_format(path: &Path) -> Option<DocFormat> {
    if !path.is_file() {
        return None;
    }
    let fname = path.file_name()?.to_str()?.to_ascii_lowercase();
    if fname.ends_with(".fb2.zip") {
        return Some(DocFormat::Fb2Zip);
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "fb2" => Some(DocFormat::Fb2),
        "docx" => Some(DocFormat::Docx),
        "odt" => Some(DocFormat::Odt),
        "md" | "markdown" => Some(DocFormat::Markdown),
        "html" | "htm" | "xhtml" => Some(DocFormat::Html),
        "rtf" => Some(DocFormat::Rtf),
        "txt" => Some(DocFormat::Txt),
        "tex" => Some(DocFormat::Latex),
        "org" => Some(DocFormat::Org),
        "adoc" | "asciidoc" => Some(DocFormat::AsciiDoc),
        _ => None,
    }
}

pub(crate) fn xml_escape_into(s: &str, out: &mut String) {
    let mut last = 0usize;
    for (i, ch) in s.char_indices() {
        let rep = match ch {
            '&' => Some("&amp;"),
            '<' => Some("&lt;"),
            '>' => Some("&gt;"),
            '"' => Some("&quot;"),
            '\'' => Some("&#39;"),
            c if c.is_control() && !matches!(c, '\n' | '\r' | '\t') => Some(""),
            _ => None,
        };
        if let Some(r) = rep {
            if i > last {
                out.push_str(&s[last..i]);
            }
            out.push_str(r);
            last = i + ch.len_utf8();
        }
    }
    if last < s.len() {
        out.push_str(&s[last..]);
    }
}

pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    xml_escape_into(s, &mut out);
    out
}

/// Pure-Rust base64 decoder operating directly on raw ASCII bytes (ignoring ASCII whitespace).
pub(crate) fn decode_base64_bytes(input: &[u8]) -> Vec<u8> {
    const B64_LUT: [u8; 256] = {
        let mut t = [0xFFu8; 256];
        let mut i = b'A';
        while i <= b'Z' {
            t[i as usize] = i - b'A';
            i += 1;
        }
        let mut i = b'a';
        while i <= b'z' {
            t[i as usize] = i - b'a' + 26;
            i += 1;
        }
        let mut i = b'0';
        while i <= b'9' {
            t[i as usize] = i - b'0' + 52;
            i += 1;
        }
        t[b'+' as usize] = 62;
        t[b'-' as usize] = 62;
        t[b'/' as usize] = 63;
        t[b'_' as usize] = 63;
        t[b'=' as usize] = 0xFE;
        t
    };

    let mut out = Vec::with_capacity((input.len() * 3) / 4);
    let mut acc = 0u32;
    let mut bits = 0u8;
    for &b in input {
        let val = B64_LUT[b as usize];
        if val < 64 {
            acc = (acc << 6) | (val as u32);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push(((acc >> bits) & 0xFF) as u8);
            }
        } else if val == 0xFE {
            break;
        }
    }
    out
}

/// Pure-Rust base64 decoder ignoring ASCII whitespace (for FB2 `<binary>` & HTML `data:` URIs).
pub fn decode_base64(input: &str) -> Vec<u8> {
    decode_base64_bytes(input.as_bytes())
}

/// Decode UTF-8 (with or without BOM), UTF-16 LE/BE (with BOM), or Windows-1252 bytes into UTF-8.
pub fn decode_text_bytes(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return decode_utf8_or_win1252(rest);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_be_bytes(c))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    decode_utf8_or_win1252(bytes)
}

fn decode_utf8_or_win1252(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_owned();
    }
    let mut out = String::with_capacity(bytes.len() + bytes.len() / 8);
    for &b in bytes {
        out.push(win1252_byte_to_char(b));
    }
    out
}

pub fn win1252_byte_to_char(b: u8) -> char {
    match b {
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        other => other as char,
    }
}

/// Sniff image MIME type and canonical extension from raw bytes.
pub fn sniff_image_mime_and_ext(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return Some(("image/jpeg", "jpg"));
    }
    if bytes.len() >= 8 && bytes[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        return Some(("image/png", "png"));
    }
    if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        return Some(("image/gif", "gif"));
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(("image/webp", "webp"));
    }
    None
}

/// Safely read a relative asset (image or CSS) inside `base_dir`, blocking `..` traversal,
/// absolute paths, drive prefixes, and symlinks escaping `base_dir`.
pub fn safe_read_local_asset(base_dir: &Path, raw_rel: &str, max_bytes: u64) -> Option<Vec<u8>> {
    let trimmed = raw_rel.trim().split(['?', '#']).next().unwrap_or("").trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.contains("://")
        || trimmed.starts_with("data:")
        || trimmed.contains('\0')
    {
        return None;
    }
    let decoded = crate::engine::books::percent_decode(trimmed);
    let mut clean = PathBuf::new();
    for seg in decoded.replace('\\', "/").split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." || seg.contains(':') {
            return None;
        }
        clean.push(seg);
    }
    if clean.as_os_str().is_empty()
        || clean
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return None;
    }
    let canon_base = base_dir.canonicalize().ok()?;
    let candidate = canon_base.join(&clean);
    let canon_target = candidate.canonicalize().ok()?;
    if !canon_target.starts_with(&canon_base) {
        return None;
    }
    let meta = fs::metadata(&canon_target).ok()?;
    if !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    fs::read(&canon_target).ok()
}

/// Decode a `data:image/...;base64,...` URI into raw image bytes.
pub fn decode_data_image_uri(uri: &str) -> Option<Vec<u8>> {
    let rest = uri.trim().strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    if !meta.to_ascii_lowercase().contains(";base64") {
        return None;
    }
    let bytes = decode_base64(payload);
    if bytes.is_empty() || bytes.len() as u64 > MAX_EMBEDDED_IMAGE_BYTES {
        return None;
    }
    sniff_image_mime_and_ext(&bytes)?;
    Some(bytes)
}

/// Parse any supported non-EPUB document/ebook format into our `NormalizedBook` model.
pub fn parse_doc_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let format = detect_doc_format(path)
        .ok_or_else(|| anyhow::anyhow!("Unsupported document format: {}", path.display()))?;
    let len = fs::metadata(path)
        .with_context(|| format!("Couldn't inspect {}", path.display()))?
        .len();
    if len > MAX_DOC_FILE_BYTES {
        bail!("This document is larger than 256 MB and cannot be converted.");
    }

    let mut book = match format {
        DocFormat::Fb2 => parse_fb2_file(path, fallback_title)?,
        DocFormat::Fb2Zip => parse_fb2_zip_file(path, fallback_title)?,
        DocFormat::Docx => parse_docx_file(path, fallback_title)?,
        DocFormat::Odt => parse_odt_file(path, fallback_title)?,
        DocFormat::Markdown => parse_markdown_file(path, fallback_title)?,
        DocFormat::Html => parse_html_file(path, fallback_title)?,
        DocFormat::Rtf => parse_rtf_file(path, fallback_title)?,
        DocFormat::Txt => parse_txt_file(path, fallback_title)?,
        DocFormat::Latex => parse_latex_file(path, fallback_title)?,
        DocFormat::Org => parse_org_file(path, fallback_title)?,
        DocFormat::AsciiDoc => parse_asciidoc_file(path, fallback_title)?,
    };

    if book.title.trim().is_empty() {
        book.title = fallback_title.to_owned();
    }
    if book.language.trim().is_empty() {
        book.language = "en".into();
    }
    if book.chapters.is_empty() {
        bail!(
            "This {} file contains no readable text or images.",
            format.label()
        );
    }
    // Extract ISBN from opening chapters if metadata didn't explicitly provide one
    if book.isbn.is_none() {
        let mut sample = String::new();
        for ch in book.chapters.iter().take(3) {
            sample.push_str(&ch.body_xhtml);
            sample.push('\n');
            if sample.len() > 24_000 {
                break;
            }
        }
        if let Some(found) = extract_isbn_from_text(&sample) {
            book.isbn = Some(found);
        }
    }
    // Normalize ISBN/ASIN if provided
    book.isbn = book.isbn.as_deref().and_then(normalize_isbn);
    book.asin = book.asin.as_deref().and_then(normalize_asin);
    Ok(book)
}

/// Fast metadata + cover inspection for `.fb2`, `.fb2.zip`, `.docx`, `.odt`, `.md`, `.html`, `.rtf`, `.txt`.
pub fn inspect_doc_file(path: &Path, fallback_title: &str) -> Result<InspectedDocBook> {
    let format = detect_doc_format(path)
        .ok_or_else(|| anyhow::anyhow!("Unsupported document format: {}", path.display()))?;
    let len = fs::metadata(path)
        .with_context(|| format!("Couldn't inspect {}", path.display()))?
        .len();
    if len > MAX_DOC_FILE_BYTES {
        bail!("This document is larger than 256 MB and cannot be converted.");
    }
    match format {
        DocFormat::Docx => return inspect_docx_file(path, fallback_title),
        DocFormat::Odt => return inspect_odt_file(path, fallback_title),
        DocFormat::Fb2 => return inspect_fb2_file(path, fallback_title),
        DocFormat::Fb2Zip => return inspect_fb2_zip_file(path, fallback_title),
        _ => {}
    }

    let mut book = parse_doc_file(path, fallback_title)?;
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
    Ok(InspectedDocBook {
        title: book.title,
        author: book.authors.join("; "),
        series: book.series.unwrap_or_default(),
        series_index: book.series_index.unwrap_or_default(),
        isbn: book.isbn.unwrap_or_default(),
        asin: book.asin.unwrap_or_default(),
        direction: if book.rtl { "rtl".into() } else { "ltr".into() },
        cover,
    })
}

/// Package a `NormalizedBook` into a clean, standards-compliant EPUB 3 archive ready for
/// `compile_epub_to_kfx_with_sidecars` (unlocking ALL KFX features + X-Ray + Word Wise + cover sidecars!).
pub fn write_normalized_book_as_epub(
    book: &NormalizedBook,
    epub_path: &Path,
    title_override: &str,
    author_override: &str,
) -> Result<()> {
    write_normalized_book_as_epub_inner(
        book,
        epub_path,
        title_override,
        author_override,
        true,
        &mut |_, _| {},
    )
}

/// Package a `NormalizedBook` into a fast, uncompressed temporary EPUB 3 archive
/// intended solely for immediate consumption by `compile_epub_to_kfx_with_overrides`.
#[allow(dead_code)]
pub(crate) fn write_normalized_book_as_staged_epub(
    book: &NormalizedBook,
    epub_path: &Path,
    title_override: &str,
    author_override: &str,
) -> Result<()> {
    write_normalized_book_as_staged_epub_with_progress(
        book,
        epub_path,
        title_override,
        author_override,
        |_, _| {},
    )
}

pub(crate) fn write_normalized_book_as_staged_epub_with_progress<F>(
    book: &NormalizedBook,
    epub_path: &Path,
    title_override: &str,
    author_override: &str,
    mut on_progress: F,
) -> Result<()>
where
    F: FnMut(&str, f32),
{
    write_normalized_book_as_epub_inner(
        book,
        epub_path,
        title_override,
        author_override,
        false,
        &mut on_progress,
    )
}

fn write_normalized_book_as_epub_inner(
    book: &NormalizedBook,
    epub_path: &Path,
    title_override: &str,
    author_override: &str,
    compress_text: bool,
    on_progress: &mut dyn FnMut(&str, f32),
) -> Result<()> {
    let file = BufWriter::with_capacity(256 * 1024, File::create(epub_path)?);
    let mut zip = zip::ZipWriter::new(file);
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let deflated = if compress_text {
        zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
    } else {
        stored
    };

    zip.start_file("mimetype", stored)?;
    zip.write_all(b"application/epub+zip")?;

    zip.start_file("META-INF/container.xml", deflated)?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
    )?;

    // Shared Kindle-polished book stylesheet
    let base_css = format!(
        r#"
body {{ line-height: 1.45; }}
h1 {{ font-size: 1.5em; margin-top: 1.2em; margin-bottom: 0.6em; page-break-after: avoid; }}
h2 {{ font-size: 1.25em; margin-top: 1em; margin-bottom: 0.5em; page-break-after: avoid; }}
h3 {{ font-size: 1.1em; margin-top: 0.8em; margin-bottom: 0.4em; page-break-after: avoid; }}
p.chapter-lead::first-letter {{ float: left; font-size: 2.8em; }}
blockquote {{ margin-left: 1.5em; margin-right: 1em; font-style: italic; }}
.epigraph {{ margin-left: 2em; font-style: italic; }}
.poem {{ margin-left: 1.5em; margin-top: 0.6em; margin-bottom: 0.6em; }}
.stanza {{ margin-bottom: 0.6em; }}
pre {{ font-family: monospace; white-space: pre; padding: 6pt 8pt; border: 0.75pt solid #cccccc; border-radius: 3pt; }}
code {{ font-family: monospace; }}
table {{ border-collapse: collapse; margin-top: 0.6em; margin-bottom: 0.6em; }}
th, td {{ border: 0.5pt solid #888888; padding: 4pt 6pt; }}
th {{ font-weight: bold; }}
hr {{ margin-top: 1em; margin-bottom: 1em; }}
.scaps {{ font-variant: small-caps; }}
{}
"#,
        book.extra_css
    );
    zip.start_file("OEBPS/style.css", deflated)?;
    zip.write_all(base_css.as_bytes())?;

    let mut manifest = String::from(
        "    <item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>\n    <item id=\"css\" href=\"style.css\" media-type=\"text/css\"/>\n",
    );
    let mut spine = String::new();
    let mut nav_toc = String::new();

    // Embed images (and mark cover image if present)
    let effective_cover = book
        .cover_href
        .as_deref()
        .filter(|h| book.images.iter().any(|i| i.href == *h))
        .map(str::to_owned);

    let img_total = book.images.len();
    let mut img_throttler = crate::engine::progress::ProgressThrottler::default_cadence();
    for (idx, img) in book.images.iter().enumerate() {
        let props = if effective_cover.as_deref() == Some(img.href.as_str()) {
            " properties=\"cover-image\""
        } else {
            ""
        };
        manifest.push_str(&format!(
            "    <item id=\"img{idx}\" href=\"{}\" media-type=\"{}\"{props}/>\n",
            xml_escape(&img.href),
            xml_escape(&img.mime)
        ));
        zip.start_file(format!("OEBPS/{}", img.href), stored)?;
        zip.write_all(&img.bytes)?;
        let done = idx + 1;
        if img_total > 1 && img_throttler.should_emit(done, img_total) {
            on_progress(
                &format!("Staging embedded media · {done} of {img_total}"),
                0.5 * (done as f32 / img_total as f32),
            );
        }
    }

    let first_chapter_href = book
        .chapters
        .first()
        .map(|c| c.href.clone())
        .unwrap_or_else(|| "ch0.xhtml".into());

    let dir_attr = if book.rtl { " dir=\"rtl\"" } else { "" };
    let ch_total = book.chapters.len();
    let mut ch_throttler = crate::engine::progress::ProgressThrottler::default_cadence();
    for (idx, ch) in book.chapters.iter().enumerate() {
        manifest.push_str(&format!(
            "    <item id=\"ch{idx}\" href=\"{}\" media-type=\"application/xhtml+xml\"/>\n",
            xml_escape(&ch.href)
        ));
        spine.push_str(&format!("    <itemref idref=\"ch{idx}\"/>\n"));
        nav_toc.push_str(&format!(
            "      <li><a href=\"{}\">{}</a></li>\n",
            xml_escape(&ch.href),
            xml_escape(&ch.title)
        ));

        let xhtml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" lang=\"{}\"{dir_attr}>\n\
<head><title>{}</title><link rel=\"stylesheet\" type=\"text/css\" href=\"style.css\"/></head>\n\
<body>\n{}\n</body>\n</html>",
            xml_escape(&book.language),
            xml_escape(&ch.title),
            ch.body_xhtml
        );
        zip.start_file(format!("OEBPS/{}", ch.href), deflated)?;
        zip.write_all(xhtml.as_bytes())?;
        let done = idx + 1;
        if ch_total > 1 && ch_throttler.should_emit(done, ch_total) {
            on_progress(
                &format!("Staging chapters · {done} of {ch_total}"),
                0.5 + 0.5 * (done as f32 / ch_total as f32),
            );
        }
    }

    // Dedicated notes chapter for native Kindle popup footnotes ($615:$281 + $183:$455)
    if !book.footnotes.is_empty() {
        manifest.push_str(
            "    <item id=\"notes\" href=\"notes.xhtml\" media-type=\"application/xhtml+xml\"/>\n",
        );
        spine.push_str("    <itemref idref=\"notes\"/>\n");
        let mut notes_body = String::from("<h2>Notes</h2>\n");
        for note in &book.footnotes {
            notes_body.push_str(&format!(
                "<aside id=\"{}\" epub:type=\"footnote\">{}</aside>\n",
                xml_escape(&note.id),
                note.body_xhtml
            ));
        }
        let notes_xhtml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" lang=\"{}\"{dir_attr}>\n\
<head><title>Notes</title><link rel=\"stylesheet\" type=\"text/css\" href=\"style.css\"/></head>\n\
<body>\n{notes_body}</body>\n</html>",
            xml_escape(&book.language)
        );
        zip.start_file("OEBPS/notes.xhtml", deflated)?;
        zip.write_all(notes_xhtml.as_bytes())?;
    }

    // Metadata
    let eff_title = if !title_override.trim().is_empty() {
        title_override.trim()
    } else {
        book.title.trim()
    };
    let mut meta_xml = String::new();
    let authors: Vec<String> = if !author_override.trim().is_empty() {
        author_override
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    } else {
        book.authors.clone()
    };
    for a in &authors {
        meta_xml.push_str(&format!("    <dc:creator>{}</dc:creator>\n", xml_escape(a)));
    }
    if let Some(ref p) = book.publisher {
        meta_xml.push_str(&format!(
            "    <dc:publisher>{}</dc:publisher>\n",
            xml_escape(p)
        ));
    }
    if let Some(ref d) = book.description {
        meta_xml.push_str(&format!(
            "    <dc:description>{}</dc:description>\n",
            xml_escape(d)
        ));
    }
    if let Some(ref dt) = book.issue_date {
        meta_xml.push_str(&format!("    <dc:date>{}</dc:date>\n", xml_escape(dt)));
    }
    if let Some(ref isbn) = book.isbn {
        meta_xml.push_str(&format!(
            "    <dc:identifier>urn:isbn:{}</dc:identifier>\n",
            xml_escape(isbn)
        ));
    }
    if let Some(ref series) = book.series
        && !series.trim().is_empty()
    {
        meta_xml.push_str(&format!(
            "    <meta property=\"belongs-to-collection\" id=\"series\">{}</meta>\n",
            xml_escape(series.trim())
        ));
        meta_xml
            .push_str("    <meta refines=\"#series\" property=\"collection-type\">series</meta>\n");
        if let Some(ref pos) = book.series_index {
            let norm = crate::engine::metadata::normalize_series_index(pos);
            if !norm.is_empty() {
                meta_xml.push_str(&format!(
                    "    <meta refines=\"#series\" property=\"group-position\">{}</meta>\n",
                    xml_escape(&norm)
                ));
            }
        }
    }

    let spine_dir = if book.rtl {
        " page-progression-direction=\"rtl\""
    } else {
        ""
    };
    let opf = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<package xmlns=\"http://www.idpf.org/2007/opf\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" version=\"3.0\">\n\
  <metadata>\n\
    <dc:title>{}</dc:title>\n\
    <dc:language>{}</dc:language>\n\
{meta_xml}  </metadata>\n\
  <manifest>\n{manifest}  </manifest>\n\
  <spine{spine_dir}>\n{spine}  </spine>\n\
</package>",
        xml_escape(eff_title),
        xml_escape(&book.language)
    );
    zip.start_file("OEBPS/content.opf", deflated)?;
    zip.write_all(opf.as_bytes())?;

    let nav = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\">\n\
<body>\n\
  <nav epub:type=\"toc\"><ol>\n{nav_toc}  </ol></nav>\n\
  <nav epub:type=\"landmarks\"><ol>\n\
    <li><a epub:type=\"bodymatter\" href=\"{}\">Start Reading</a></li>\n\
  </ol></nav>\n\
</body>\n\
</html>",
        xml_escape(&first_chapter_href)
    );
    zip.start_file("OEBPS/nav.xhtml", deflated)?;
    zip.write_all(nav.as_bytes())?;

    zip.finish()?;
    Ok(())
}

/// Convert any supported rich document / ebook (`.fb2`, `.fb2.zip`, `.docx`, `.odt`, `.md`,
/// `.html`, `.rtf`, `.txt`, `.tex`, `.org`, `.adoc`) into full Enhanced-Typesetting KFX + sidecars!
#[allow(dead_code, clippy::too_many_arguments)]
pub fn compile_doc_to_kfx_with_sidecars<F>(
    source: &Path,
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
    compile_doc_to_kfx_with_overrides(
        source,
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
pub fn compile_doc_to_kfx_with_overrides<F>(
    source: &Path,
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
    let fmt = detect_doc_format(source)
        .ok_or_else(|| anyhow::anyhow!("Unsupported document format: {}", source.display()))?;
    let fallback_title = source
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .trim_end_matches(".fb2")
        .to_owned();

    progress(&format!("Parsing {} structure & media…", fmt.label()), 0.04);
    let mut book = parse_doc_file(source, &fallback_title)?;

    let staged_epub = output.with_extension("doc-stage.epub");
    let _guard = TempFileGuard(Some(staged_epub.clone()));
    let ch_n = book.chapters.len();
    let img_n = book.images.len();
    let stage_label = if img_n > 0 {
        format!(
            "Staging {ch_n} {} & {img_n} {} for Enhanced Typesetting…",
            if ch_n == 1 { "chapter" } else { "chapters" },
            if img_n == 1 { "image" } else { "images" }
        )
    } else {
        format!(
            "Staging {ch_n} {} for Enhanced Typesetting…",
            if ch_n == 1 { "chapter" } else { "chapters" }
        )
    };
    progress(&stage_label, 0.11);
    // Stage with Stored entries (skipping redundant Deflate+Inflate on a temp file)
    // and release parsed chapters/images before compiling KFX.
    write_normalized_book_as_epub_inner(
        &book,
        &staged_epub,
        title,
        author,
        false,
        &mut |msg, frac| progress(msg, 0.11 + 0.06 * frac.clamp(0.0, 1.0)),
    )?;

    let eff_title = if title.trim().is_empty() {
        std::mem::take(&mut book.title)
    } else {
        title.to_owned()
    };
    let eff_author = if author.trim().is_empty() {
        book.authors.join("; ")
    } else {
        author.to_owned()
    };
    let book_asin = book.asin.take();
    drop(book);

    compile_epub_to_kfx_with_overrides(
        &staged_epub,
        output,
        &eff_title,
        &eff_author,
        identity,
        asin.or(book_asin.as_deref()),
        overrides,
        |msg, frac| progress(msg, 0.18 + 0.82 * frac.clamp(0.0, 1.0)),
    )
}
