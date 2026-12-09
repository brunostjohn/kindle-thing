mod epub_stage;
#[cfg(test)]
mod tests_hw2;
#[cfg(test)]
mod tests_hw7;

pub use epub_stage::{
    write_normalized_book_as_epub, write_normalized_book_as_staged_epub,
    write_normalized_book_as_staged_epub_with_progress,
};
pub use kt_core::doc_format::*;
pub use kt_core::image_sniff::{decode_data_image_uri, sniff_image_mime_and_ext};
pub use kt_core::text::{
    decode_base64, decode_base64_bytes, decode_text_bytes, win1252_byte_to_char, xml_escape,
    xml_escape_into,
};

use crate::{
    doc_tech::{parse_asciidoc_file, parse_latex_file, parse_org_file},
    doc_text::{parse_html_file, parse_markdown_file, parse_rtf_file, parse_txt_file},
    doc_xml::{
        inspect_docx_file, inspect_fb2_file, inspect_fb2_zip_file, inspect_odt_file,
        parse_docx_file, parse_fb2_file, parse_fb2_zip_file, parse_odt_file,
    },
};
use anyhow::{Context, Result, bail};
use epub_stage::write_normalized_book_as_epub_inner;
use kt_core::fs_util::TempFileGuard;
use kt_core::text::percent_decode;
use kt_epub::epub_kfx::{EpubCompileOverrides, compile_epub_to_kfx_with_overrides};
use kt_kfx::kfx::ValidationSummary;
use kt_metadata::{extract_isbn_from_text, normalize_asin, normalize_isbn};
use kt_sidecars::KindleSidecarBundle;
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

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
    let decoded = percent_decode(trimmed);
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
    let _guard = TempFileGuard::new(staged_epub.clone());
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
