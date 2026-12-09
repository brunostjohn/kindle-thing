//! Top-level source inspection dispatch across Calibre folders, comics, PDFs,
//! rich documents, EPUB, MOBI/AZW3, and KFX.

use super::{
    ParsedBookMetadata,
    inspect_comic::{inspect_comic_archive, inspect_comic_folder, inspect_pdf_source},
    inspect_epub::inspect_epub,
    inspect_kfx::inspect_kfx,
    inspect_mobi::inspect_mobi,
    metadata::{
        apply_filename_fallback_and_sorts, enrich_inspected_with_calibre,
        enrich_with_sibling_opf_sidecar, ensure_sort_fields,
    },
};
use anyhow::{Context, Result, bail};
use kt_core::{doc_format::detect_doc_format, model::InspectedSource};
use kt_doc_formats::doc_formats::inspect_doc_file;
use kt_media::{
    archives::detect_comic_archive_kind, covers::generate_typographic_cover_jpeg,
    images::save_cover_thumbnail_from_bytes,
};
use kt_online::calibre::{is_calibre_book_folder, parse_calibre_book_folder};
use std::{fs, path::Path};

pub fn inspect_source(source: &Path, folder: &Path) -> Result<InspectedSource> {
    let path = source
        .canonicalize()
        .with_context(|| format!("Couldn't read {}", source.display()))?;
    if path.is_dir() {
        if is_calibre_book_folder(&path) {
            let entry = parse_calibre_book_folder(&path)?;
            let mut info = inspect_source(&entry.primary_file, folder)?;
            enrich_inspected_with_calibre(&mut info, &entry, folder, true, None, false);
            ensure_sort_fields(&mut info);
            return Ok(info);
        }
        return inspect_comic_folder(&path, folder);
    }

    if let Some(archive_kind) = detect_comic_archive_kind(&path) {
        return inspect_comic_archive(&path, folder, archive_kind);
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let source_bytes = fs::metadata(&path)?.len();
    let fallback_title = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .trim_end_matches(".fb2")
        .to_owned();

    if ext == "pdf" {
        return inspect_pdf_source(&path, folder, source_bytes, &fallback_title);
    }

    let parsed = if detect_doc_format(&path).is_some() {
        let doc = inspect_doc_file(&path, &fallback_title)?;
        ParsedBookMetadata {
            title: doc.title,
            author: doc.author,
            series: doc.series,
            series_index: doc.series_index,
            isbn: doc.isbn,
            asin: doc.asin,
            description: String::new(),
            publisher: String::new(),
            pub_date: String::new(),
            language: String::new(),
            tags: Vec::new(),
            sort_title: String::new(),
            author_sort: String::new(),
            direction: doc.direction,
            cover: doc.cover,
        }
    } else {
        match ext.as_str() {
            "epub" => inspect_epub(&path, &fallback_title)?,
            "mobi" | "azw3" | "azw" | "prc" => inspect_mobi(&path, &fallback_title)?,
            "kfx" => inspect_kfx(&path, &fallback_title)?,
            _ => bail!(
                "Choose a folder of images, or a CBZ, CBR, CB7, CBT, EPUB, FB2, DOCX, ODT, MD, HTML, RTF, TXT, TEX, ORG, ADOC, PDF, MOBI, AZW3, or KFX file."
            ),
        }
    };

    let has_embedded_cover = parsed.cover.is_some();
    let mut cover = String::new();
    if let Some((cover_ext, bytes)) = parsed.cover
        && !bytes.is_empty()
    {
        fs::create_dir_all(folder)?;
        let thumb_path = folder.join("cover-thumb.jpg");
        if save_cover_thumbnail_from_bytes(&bytes, &thumb_path).is_ok() {
            cover = thumb_path.to_string_lossy().into_owned();
        } else {
            let cover_path = folder.join(format!("source-cover.{cover_ext}"));
            fs::write(&cover_path, bytes)?;
            cover = cover_path.to_string_lossy().into_owned();
        }
    }

    let mut info = InspectedSource {
        kind: "book".into(),
        title: parsed.title,
        author: parsed.author,
        series: parsed.series,
        series_index: parsed.series_index,
        isbn: parsed.isbn,
        asin: parsed.asin,
        description: parsed.description,
        publisher: parsed.publisher,
        pub_date: parsed.pub_date,
        language: parsed.language,
        tags: parsed.tags,
        sort_title: parsed.sort_title,
        author_sort: parsed.author_sort,
        direction: parsed.direction,
        pages: 0,
        source_bytes,
        cover,
        custom_cover: None,
        pdf_detected_comic: false,
    };
    enrich_with_sibling_opf_sidecar(
        &mut info,
        &path,
        folder,
        Some(&fallback_title),
        has_embedded_cover,
    );
    apply_filename_fallback_and_sorts(&mut info, &fallback_title);
    if info.cover.is_empty() {
        let series_lbl = if info.series.is_empty() {
            None
        } else if info.series_index.is_empty() {
            Some(info.series.clone())
        } else {
            Some(format!("{} · Book {}", info.series, info.series_index))
        };
        if let Ok(bytes) =
            generate_typographic_cover_jpeg(&info.title, &info.author, series_lbl.as_deref())
            && !bytes.is_empty()
        {
            fs::create_dir_all(folder)?;
            let thumb_path = folder.join("cover-thumb.jpg");
            if save_cover_thumbnail_from_bytes(&bytes, &thumb_path).is_ok() {
                info.cover = thumb_path.to_string_lossy().into_owned();
            } else {
                let cover_path = folder.join("source-cover.jpg");
                fs::write(&cover_path, bytes)?;
                info.cover = cover_path.to_string_lossy().into_owned();
            }
        }
    }
    Ok(info)
}
