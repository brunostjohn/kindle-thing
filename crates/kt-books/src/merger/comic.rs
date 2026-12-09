//! Multi-chapter comic folder/archive/PDF merger producing a chaptered `.cbz` volume.

use super::comic_pdf::write_pdf_chapter_into_cbz;
use crate::common::{COPY_BUF_BYTES, MAX_CBT_ENTRY_BYTES, TempDirGuard, has_supported_image_ext};
use anyhow::{Context, Result, bail};
use kt_core::{
    comic_info::{ComicInfoSpec, build_comic_info_xml},
    fs_util::{TempFileGuard, copy_with_buf, replace_file},
    progress::ProgressThrottler,
};
use kt_media::{
    archives::{
        CbtArchiveIndex, ComicArchiveKind, detect_comic_archive_kind,
        extract_cbr_or_cb7_to_dir_with_progress, natural_cmp_path, safe_relative_archive_path,
    },
    images::{image_paths, is_comic_source, is_pdf_path},
};
use kt_pdf::pdf_comic::PdfComicDocument;
use std::{
    fs::{self, File},
    io::{self, BufWriter, Read as _, Seek as _, SeekFrom, Write as _},
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// Merge multiple comic folders and/or comic archives (`.cbz`, `.cbr`, `.cb7`, `.cbt`)
/// into a single multi-chapter `.cbz` volume with per-chapter subdirectories (so our
/// auto-chapter TOC builds clickable KFX chapters) plus rich `ComicInfo.xml` metadata.
#[allow(clippy::too_many_arguments)]
pub fn merge_comic_chapters_to_cbz<F>(
    inputs: &[PathBuf],
    output_cbz: &Path,
    title: &str,
    author: &str,
    series: Option<&str>,
    volume: Option<&str>,
    direction: &str,
    mut progress: F,
) -> Result<usize>
where
    F: FnMut(&str, f32),
{
    if inputs.is_empty() {
        bail!("Select at least one comic folder or archive to merge.");
    }
    for src in inputs {
        if !is_comic_source(src) && !is_pdf_path(src) {
            bail!(
                "'{}' is not a comic folder, archive, or PDF.",
                src.display()
            );
        }
    }
    if let Some(parent) = output_cbz.parent() {
        fs::create_dir_all(parent)?;
    }

    let file_name = output_cbz
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("merged.cbz");
    let pending_path = output_cbz.with_file_name(format!(
        ".{file_name}.{}.pending.cbz",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    let mut pending_guard = TempFileGuard::new(pending_path.clone());

    let total_pages = {
        let file = File::create(&pending_path)
            .with_context(|| format!("Couldn't create merged CBZ {}", output_cbz.display()))?;
        let mut zip = zip::ZipWriter::new(BufWriter::with_capacity(2 * 1024 * 1024, file))
            .set_auto_large_file();
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let deflated = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);

        // Emit ComicInfo.xml with title, writer, series/volume, and manga direction
        let manga_tag = if direction.eq_ignore_ascii_case("rtl") {
            "YesAndRightToLeft"
        } else {
            "No"
        };
        let xml = build_comic_info_xml(&ComicInfoSpec {
            title: title.trim(),
            series: series.map(str::trim).unwrap_or(""),
            number: volume.map(str::trim).unwrap_or(""),
            writer: author.trim(),
            manga: Some(manga_tag),
            ..Default::default()
        });
        zip.start_file("ComicInfo.xml", deflated)?;
        zip.write_all(xml.as_bytes())?;

        let total_inputs = inputs.len();
        let mut total_pages = 0usize;
        let mut copy_buf = vec![0u8; COPY_BUF_BYTES];

        for (ch_idx, src) in inputs.iter().enumerate() {
            let ch_label = sanitize_chapter_folder(
                src.file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Chapter"),
            );
            let ch_dir = format!("{:03} - {ch_label}", ch_idx + 1);
            let ch_num = ch_idx + 1;
            let ch_base = 0.96 * (ch_idx as f32 / total_inputs.max(1) as f32);
            let ch_span = 0.96 / total_inputs.max(1) as f32;
            progress(
                &format!("Merging chapter {ch_num} of {total_inputs}…"),
                ch_base,
            );

            if is_pdf_path(src) {
                let doc = PdfComicDocument::open_lazy(src)?;
                total_pages +=
                    write_pdf_chapter_into_cbz(&doc, &ch_dir, &mut zip, stored, |done, tot| {
                        progress(
                            &format!(
                                "Merging chapter {ch_num} of {total_inputs} · page {done} of {tot}"
                            ),
                            ch_base + ch_span * (done as f32 / tot.max(1) as f32),
                        );
                    })?;
                continue;
            }

            let kind = detect_comic_archive_kind(src);
            match kind {
                Some(ComicArchiveKind::Cbz) => {
                    let mut src_zip = zip::ZipArchive::new(
                        File::open(src)
                            .with_context(|| format!("Couldn't open CBZ {}", src.display()))?,
                    )
                    .with_context(|| format!("Couldn't read CBZ {}", src.display()))?;
                    let mut entries: Vec<(String, usize)> = Vec::new();
                    for i in 0..src_zip.len() {
                        let Some(Ok(raw_name)) = src_zip.name_for_index(i) else {
                            continue;
                        };
                        if raw_name.ends_with('/') || raw_name.ends_with('\\') {
                            continue;
                        }
                        if safe_relative_archive_path(&raw_name).is_none() {
                            continue;
                        }
                        if !has_supported_image_ext(&raw_name) {
                            continue;
                        }
                        entries.push((raw_name.into_owned(), i));
                    }
                    if entries.is_empty() {
                        bail!("This CBZ archive has no JPG, PNG, or WebP pages.");
                    }
                    entries.sort_by(|a, b| natural_cmp_path(&a.0, &b.0));

                    let n_pages = entries.len();
                    let mut page_throttler = ProgressThrottler::default_cadence();
                    for (p_idx, (name, zip_idx)) in entries.iter().enumerate() {
                        let ext = page_ext(name);
                        let dst_name = format!("{ch_dir}/{:04}.{ext}", p_idx + 1);
                        let can_raw_copy = src_zip.by_index_data(*zip_idx).is_ok_and(|meta| {
                            meta.compression() == zip::CompressionMethod::Stored
                                && !meta.encrypted()
                        });
                        if can_raw_copy {
                            let raw_entry = src_zip.by_index_raw(*zip_idx)?;
                            zip.raw_copy_file_rename(raw_entry, &dst_name)?;
                        } else {
                            let mut entry = src_zip.by_index(*zip_idx)?;
                            zip.start_file(&dst_name, stored)?;
                            copy_with_buf(&mut entry, &mut zip, &mut copy_buf)?;
                        }
                        total_pages += 1;
                        let done = p_idx + 1;
                        if page_throttler.should_emit(done, n_pages) {
                            progress(
                                &format!(
                                    "Merging chapter {ch_num} of {total_inputs} · page {done} of {n_pages}"
                                ),
                                ch_base + ch_span * (done as f32 / n_pages as f32),
                            );
                        }
                    }
                }
                Some(ComicArchiveKind::Cbt) => {
                    let index = CbtArchiveIndex::open(src)?;
                    let entries = index.image_entries()?;
                    let mut src_file = File::open(src)?;
                    let n_pages = entries.len().max(1);
                    let mut page_throttler = ProgressThrottler::default_cadence();
                    for (p_idx, name) in entries.iter().enumerate() {
                        let Some((offset, size)) = index.entry_span(name) else {
                            bail!("Entry {name} not found in CBT archive.");
                        };
                        if size > MAX_CBT_ENTRY_BYTES {
                            bail!("CBT entry {name} is unexpectedly large.");
                        }
                        src_file.seek(SeekFrom::Start(offset))?;
                        let mut limited = io::Read::by_ref(&mut src_file).take(size);
                        let ext = page_ext(name);
                        zip.start_file(format!("{ch_dir}/{:04}.{ext}", p_idx + 1), stored)?;
                        let copied = copy_with_buf(&mut limited, &mut zip, &mut copy_buf)?;
                        if copied != size {
                            bail!("Unexpected EOF while reading {name} from CBT archive.");
                        }
                        total_pages += 1;
                        let done = p_idx + 1;
                        if page_throttler.should_emit(done, n_pages) {
                            progress(
                                &format!(
                                    "Merging chapter {ch_num} of {total_inputs} · page {done} of {n_pages}"
                                ),
                                ch_base + ch_span * (done as f32 / n_pages as f32),
                            );
                        }
                    }
                }
                Some(ComicArchiveKind::Cbr | ComicArchiveKind::Cb7) => {
                    let tmp = std::env::temp_dir().join(format!("kt-merge-{}", Uuid::new_v4()));
                    let _guard = TempDirGuard(Some(tmp.clone()));
                    let mut unpack_throttler = ProgressThrottler::default_cadence();
                    extract_cbr_or_cb7_to_dir_with_progress(src, &tmp, |done, tot| {
                        if unpack_throttler.should_emit(done, tot.max(1)) {
                            progress(
                                &format!(
                                    "Unpacking chapter {ch_num} of {total_inputs} · file {done} of {}",
                                    tot.max(done)
                                ),
                                ch_base + ch_span * 0.5 * (done as f32 / tot.max(1) as f32),
                            );
                        }
                    })?;
                    let paths = image_paths(&tmp)?;
                    let n_pages = paths.len().max(1);
                    let mut page_throttler = ProgressThrottler::default_cadence();
                    for (p_idx, p) in paths.iter().enumerate() {
                        let ext = p
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(str::to_ascii_lowercase)
                            .unwrap_or_else(|| "jpg".into());
                        zip.start_file(format!("{ch_dir}/{:04}.{ext}", p_idx + 1), stored)?;
                        let mut src_file = File::open(p)?;
                        copy_with_buf(&mut src_file, &mut zip, &mut copy_buf)?;
                        total_pages += 1;
                        let done = p_idx + 1;
                        if page_throttler.should_emit(done, n_pages) {
                            progress(
                                &format!(
                                    "Merging chapter {ch_num} of {total_inputs} · page {done} of {n_pages}"
                                ),
                                ch_base + ch_span * (0.5 + 0.5 * (done as f32 / n_pages as f32)),
                            );
                        }
                    }
                }
                None => {
                    let paths = image_paths(src)?;
                    let n_pages = paths.len().max(1);
                    let mut page_throttler = ProgressThrottler::default_cadence();
                    for (p_idx, p) in paths.iter().enumerate() {
                        let ext = p
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(str::to_ascii_lowercase)
                            .unwrap_or_else(|| "jpg".into());
                        zip.start_file(format!("{ch_dir}/{:04}.{ext}", p_idx + 1), stored)?;
                        let mut src_file = File::open(p)?;
                        copy_with_buf(&mut src_file, &mut zip, &mut copy_buf)?;
                        total_pages += 1;
                        let done = p_idx + 1;
                        if page_throttler.should_emit(done, n_pages) {
                            progress(
                                &format!(
                                    "Merging chapter {ch_num} of {total_inputs} · page {done} of {n_pages}"
                                ),
                                ch_base + ch_span * (done as f32 / n_pages as f32),
                            );
                        }
                    }
                }
            }
        }

        if total_pages == 0 {
            bail!("No comic pages were found across the selected chapters.");
        }
        progress("Finalizing merged CBZ archive…", 0.97);
        zip.finish()?;
        total_pages
    };

    replace_file(&pending_path, output_cbz)
        .with_context(|| format!("Couldn't finalize merged CBZ {}", output_cbz.display()))?;
    pending_guard.disarm();
    progress("Merged comic volume ready", 1.0);
    Ok(total_pages)
}

fn sanitize_chapter_folder(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') {
                c
            } else {
                ' '
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "Chapter".into()
    } else {
        trimmed.chars().take(60).collect()
    }
}

fn page_ext(name: &str) -> &str {
    name.rsplit_once('.')
        .map(|(_, e)| e)
        .filter(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "webp" | "gif"
            )
        })
        .unwrap_or("jpg")
}
