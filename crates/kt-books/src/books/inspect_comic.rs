//! Comic folder, comic archive (CBZ/CBT/CBR/CB7), and PDF source inspection.

use super::{
    comic_info::{
        ComicInfo, parse_comic_info_xml, read_comic_info_folder, read_comic_info_from_zip,
        read_sibling_comic_info, read_zip_entry_bytes, with_sibling_comic_info_fallback,
    },
    direction::{
        detect_comic_direction_common, detect_comic_direction_folder,
        detect_comic_direction_metadata, detect_comic_direction_pdf_doc,
        finalize_comic_direction_visual, visual_sample_indices,
    },
    metadata::{
        apply_comic_info_enrichment, apply_filename_fallback_and_sorts,
        enrich_with_sibling_opf_sidecar, inspected_comic_from_info,
    },
};
use anyhow::{Context, Result};
use kt_core::model::InspectedSource;
use kt_media::{
    archives::{
        CbtArchiveIndex, ComicArchiveKind, inspect_cbr_or_cb7, read_cbr_or_cb7_sample_pages,
    },
    covers::generate_typographic_cover_jpeg,
    images::{
        cbz_scan_central_dir, image_paths, save_cover_thumbnail_from_bytes,
        save_cover_thumbnail_from_file, save_cover_thumbnail_from_rgb,
    },
};
use kt_pdf::{
    pdf_comic::{PdfComicDocument, PdfPageOutput},
    pdf_kfx::{PdfUiInspection, inspect_pdf_for_ui},
};
use std::{
    collections::HashMap,
    fs::{self, File},
    path::Path,
};

pub(super) fn inspect_comic_folder(path: &Path, folder: &Path) -> Result<InspectedSource> {
    let pages = image_paths(path)?;
    let mut total = 0u64;
    for p in &pages {
        total += fs::metadata(p)?.len();
    }
    let raw_stem = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let comic_info = read_comic_info_folder(path);
    let direction = detect_comic_direction_folder(path, &pages, &comic_info);
    let thumb_path = folder.join("cover-thumb.jpg");
    let cover = if save_cover_thumbnail_from_file(&pages[0], &thumb_path).is_ok() {
        thumb_path.to_string_lossy().into_owned()
    } else {
        pages[0].to_string_lossy().into_owned()
    };
    let mut info =
        inspected_comic_from_info(&raw_stem, comic_info, direction, pages.len(), total, cover);
    apply_filename_fallback_and_sorts(&mut info, &raw_stem);
    Ok(info)
}

pub(super) fn inspect_comic_archive(
    path: &Path,
    folder: &Path,
    archive_kind: ComicArchiveKind,
) -> Result<InspectedSource> {
    let source_bytes = fs::metadata(path)?.len();
    let raw_stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let mut info = match archive_kind {
        ComicArchiveKind::Cbz => {
            let file = File::open(path)
                .with_context(|| format!("Couldn't open CBZ archive {}", path.display()))?;
            let mut archive = zip::ZipArchive::new(file)
                .with_context(|| format!("Couldn't read CBZ archive {}", path.display()))?;
            let (entries, comic_info_entry) = cbz_scan_central_dir(&archive)?;
            let embedded_ci = read_comic_info_from_zip(&mut archive, comic_info_entry.as_deref());
            let comic_info = with_sibling_comic_info_fallback(embedded_ci, path);
            let sample_names: Vec<String> = entries
                .iter()
                .take(16)
                .map(|e| e.replace('\\', "/"))
                .collect();
            let mut first_entry_cache: Option<Vec<u8>> = None;
            let direction = detect_comic_direction_common(
                path,
                entries.len(),
                &sample_names,
                &comic_info,
                |idx| {
                    let bytes = read_zip_entry_bytes(&mut archive, &entries[idx])?;
                    if idx == 0 && first_entry_cache.is_none() {
                        first_entry_cache = Some(bytes.clone());
                    }
                    Some(bytes)
                },
            );
            let mut cover = String::new();
            let first_bytes =
                first_entry_cache.or_else(|| read_zip_entry_bytes(&mut archive, &entries[0]));
            if let Some(first_bytes) = first_bytes
                && !first_bytes.is_empty()
            {
                fs::create_dir_all(folder)?;
                let thumb_path = folder.join("cover-thumb.jpg");
                if save_cover_thumbnail_from_bytes(&first_bytes, &thumb_path).is_ok() {
                    cover = thumb_path.to_string_lossy().into_owned();
                }
            }
            inspected_comic_from_info(
                &raw_stem,
                comic_info,
                direction,
                entries.len(),
                source_bytes,
                cover,
            )
        }
        ComicArchiveKind::Cbt => {
            let cbt_index = CbtArchiveIndex::open(path)?;
            let entries = cbt_index.image_entries()?;
            let mut cbt_file = File::open(path)?;
            let embedded_ci = cbt_index
                .read_comic_info_with_file(&mut cbt_file)
                .map(|raw| parse_comic_info_xml(&raw))
                .unwrap_or_default();
            let comic_info = with_sibling_comic_info_fallback(embedded_ci, path);
            let sample_names: Vec<String> = entries.iter().take(16).cloned().collect();
            let mut first_entry_cache: Option<Vec<u8>> = None;
            let direction = detect_comic_direction_common(
                path,
                entries.len(),
                &sample_names,
                &comic_info,
                |idx| {
                    let bytes = cbt_index
                        .read_entry_with_file(&mut cbt_file, &entries[idx])
                        .ok()?;
                    if idx == 0 && first_entry_cache.is_none() {
                        first_entry_cache = Some(bytes.clone());
                    }
                    Some(bytes)
                },
            );
            let mut cover = String::new();
            let first_bytes = first_entry_cache.or_else(|| {
                cbt_index
                    .read_entry_with_file(&mut cbt_file, &entries[0])
                    .ok()
            });
            if let Some(first_bytes) = first_bytes
                && !first_bytes.is_empty()
            {
                fs::create_dir_all(folder)?;
                let thumb_path = folder.join("cover-thumb.jpg");
                if save_cover_thumbnail_from_bytes(&first_bytes, &thumb_path).is_ok() {
                    cover = thumb_path.to_string_lossy().into_owned();
                }
            }
            inspected_comic_from_info(
                &raw_stem,
                comic_info,
                direction,
                entries.len(),
                source_bytes,
                cover,
            )
        }
        ComicArchiveKind::Cbr | ComicArchiveKind::Cb7 => {
            let inspected = inspect_cbr_or_cb7(path)?;
            let embedded_ci = inspected
                .comic_info_xml
                .as_deref()
                .map(parse_comic_info_xml)
                .unwrap_or_default();
            let comic_info = with_sibling_comic_info_fallback(embedded_ci, path);
            let sample_names: Vec<String> = inspected.entries.iter().take(16).cloned().collect();
            let mut batch_samples: Option<HashMap<String, Vec<u8>>> = None;
            let direction = detect_comic_direction_common(
                path,
                inspected.entries.len(),
                &sample_names,
                &comic_info,
                |idx| {
                    if idx == 0 {
                        inspected.first_image_bytes.clone()
                    } else if inspected.is_solid {
                        // Avoid decompressing an entire solid RAR/7z just for direction sampling
                        None
                    } else {
                        let cache = batch_samples.get_or_insert_with(|| {
                            let keys: Vec<&str> = visual_sample_indices(inspected.entries.len())
                                .into_iter()
                                .filter(|&i| i > 0)
                                .filter_map(|i| inspected.entries.get(i).map(String::as_str))
                                .collect();
                            read_cbr_or_cb7_sample_pages(path, &keys)
                        });
                        inspected.entries.get(idx).and_then(|key| cache.remove(key))
                    }
                },
            );
            let mut cover = String::new();
            if let Some(first_bytes) = inspected.first_image_bytes.as_deref()
                && !first_bytes.is_empty()
            {
                fs::create_dir_all(folder)?;
                let thumb_path = folder.join("cover-thumb.jpg");
                if save_cover_thumbnail_from_bytes(first_bytes, &thumb_path).is_ok() {
                    cover = thumb_path.to_string_lossy().into_owned();
                }
            }
            inspected_comic_from_info(
                &raw_stem,
                comic_info,
                direction,
                inspected.entries.len(),
                source_bytes,
                cover,
            )
        }
    };
    let has_cover = !info.cover.is_empty();
    enrich_with_sibling_opf_sidecar(&mut info, path, folder, Some(&raw_stem), has_cover);
    apply_filename_fallback_and_sorts(&mut info, &raw_stem);
    Ok(info)
}

pub(super) fn inspect_pdf_source(
    path: &Path,
    folder: &Path,
    source_bytes: u64,
    fallback_title: &str,
) -> Result<InspectedSource> {
    let PdfUiInspection {
        info: pdf_meta,
        is_comic: is_pdf_comic,
        cover: extracted_pdf_cov,
        index: pdf_index,
        page_nodes,
        parsed_hayro,
    } = inspect_pdf_for_ui(path)?;

    let mut cover = String::new();
    let has_embedded_cover = extracted_pdf_cov.is_some();
    if let Some(cov_out) = extracted_pdf_cov {
        fs::create_dir_all(folder)?;
        let thumb_path = folder.join("cover-thumb.jpg");
        let saved = match cov_out {
            PdfPageOutput::RawJpeg(bytes) if !bytes.is_empty() => {
                save_cover_thumbnail_from_bytes(&bytes, &thumb_path).is_ok()
            }
            PdfPageOutput::Rgb(rgb) => save_cover_thumbnail_from_rgb(&rgb, &thumb_path).is_ok(),
            PdfPageOutput::RawJpeg(_) => false,
        };
        if saved {
            cover = thumb_path.to_string_lossy().into_owned();
        }
    }

    let sibling_ci = read_sibling_comic_info(path);
    let pages = pdf_meta.page_count;
    let (kind, pdf_detected_comic, direction) = if is_pdf_comic {
        let empty_ci = ComicInfo::default();
        let ci_ref = sibling_ci.as_ref().unwrap_or(&empty_ci);
        let dir = match detect_comic_direction_metadata(path, &[], ci_ref) {
            Ok(dir) => dir,
            Err((has_comics_label, has_issue_tag)) => {
                match PdfComicDocument::from_indexed(
                    path,
                    pdf_index,
                    &page_nodes,
                    HashMap::new(),
                    parsed_hayro,
                ) {
                    Ok(doc) => {
                        detect_comic_direction_pdf_doc(&doc, pages, has_comics_label, has_issue_tag)
                    }
                    Err(_) => {
                        finalize_comic_direction_visual(0, 0, 0, 0, has_comics_label, has_issue_tag)
                    }
                }
            }
        };
        ("comic".into(), true, dir)
    } else {
        ("book".into(), false, "ltr".into())
    };

    let mut info = InspectedSource {
        kind,
        title: pdf_meta.title,
        author: pdf_meta.author,
        series: String::new(),
        series_index: String::new(),
        isbn: String::new(),
        asin: String::new(),
        description: pdf_meta.subject.trim().to_owned(),
        publisher: String::new(),
        pub_date: String::new(),
        language: String::new(),
        tags: Vec::new(),
        sort_title: String::new(),
        author_sort: String::new(),
        direction,
        pages,
        source_bytes,
        cover,
        custom_cover: None,
        pdf_detected_comic,
    };
    if let Some(ref ci) = sibling_ci {
        apply_comic_info_enrichment(&mut info, ci);
    }
    enrich_with_sibling_opf_sidecar(
        &mut info,
        path,
        folder,
        Some(fallback_title),
        has_embedded_cover,
    );
    apply_filename_fallback_and_sorts(&mut info, fallback_title);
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
            }
        }
    }
    Ok(info)
}
