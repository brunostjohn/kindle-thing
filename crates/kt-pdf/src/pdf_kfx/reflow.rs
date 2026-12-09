use super::{
    inspect::inspect_pdf_and_nodes_from_source,
    reflow_blocks::reconstruct_page_blocks,
    reflow_chapters::build_reflow_chapters,
    reflow_figures::extract_single_page_layout,
    reflow_layout::{
        build_visual_lines, compute_doc_typography_stats, strip_running_headers_and_folios,
    },
    reflow_stream::extract_positioned_items_from_pdf_stream,
    reflow_types::{PdfBlock, PdfPageLayout},
};
use crate::{
    pdf_comic::extract_pdf_cover_jpeg_if_raster_indexed,
    pdf_lowlevel::{
        DEFAULT_PAGE_H_PT, DEFAULT_PAGE_W_PT, PdfFileIndex, decode_pdf_stream, has_pdf_name_value,
        read_stream_range_into,
    },
};
use anyhow::{Result, bail};
use kt_core::{
    doc_format::{NormalizedBook, NormalizedImage},
    fs_util::TempFileGuard,
    progress::{DEFAULT_PROGRESS_INTERVAL, ParallelProgress, ProgressThrottler},
};
use kt_doc_formats::doc_formats::write_normalized_book_as_staged_epub_with_progress;
use kt_epub::epub_kfx::{EpubCompileOverrides, compile_epub_to_kfx_with_overrides};
use kt_kfx::kfx::ValidationSummary;
use kt_sidecars::KindleSidecarBundle;
use std::{collections::HashMap, path::Path};

/// Extract positioned text streams (including `/FlateDecode` zlib streams) and embedded figures
/// from a text-based PDF into a clean reflowable `NormalizedBook` with running-header/folio
/// stripping, heuristic paragraph merging, dehyphenation, heading hierarchy, and cross-page
/// sentence continuation — ready for Enhanced Typesetting KFX + X-Ray + Word Wise!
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
        let parallel_progress = ParallelProgress::new(page_nodes.len(), workers);
        let next_idx = std::sync::atomic::AtomicUsize::new(0);
        let slots: Vec<std::sync::Mutex<Option<PdfPageLayout>>> = (0..page_nodes.len())
            .map(|_| std::sync::Mutex::new(None))
            .collect();
        std::thread::scope(|s| {
            let mut handles = Vec::with_capacity(workers);
            for _ in 0..workers {
                let index_ref = &index;
                let nodes_ref = &page_nodes;
                let prog_ref = &parallel_progress;
                let cursor_ref = &next_idx;
                let slots_ref = &slots;
                handles.push(s.spawn(move || {
                    let _g = prog_ref.worker_guard();
                    let mut worker_file = index_ref.open_file_if_seeking().ok().flatten();
                    let mut raw_buf = Vec::new();
                    loop {
                        let pi = cursor_ref.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if pi >= nodes_ref.len() {
                            break;
                        }
                        let layout = extract_single_page_layout(
                            index_ref,
                            &nodes_ref[pi],
                            worker_file.as_mut(),
                            &mut raw_buf,
                        );
                        *slots_ref[pi].lock().unwrap() = Some(layout);
                        prog_ref.inc();
                    }
                }));
            }
            parallel_progress.wait_and_report(None, DEFAULT_PROGRESS_INTERVAL, |done, tot| {
                progress(
                    &format!("Extracting PDF text · page {done} of {tot}"),
                    0.05 + 0.09 * (done as f32 / tot as f32),
                );
            });
            for h in handles {
                let _ = h.join();
            }
        });
        slots
            .into_iter()
            .map(|m| m.into_inner().unwrap().unwrap_or_default())
            .collect()
    } else {
        let mut raw_buf = Vec::new();
        let mut throttler = ProgressThrottler::default_cadence();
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
        let mut obj_throttler = ProgressThrottler::default_cadence();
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
    if let Some(cov_jpg) =
        extract_pdf_cover_jpeg_if_raster_indexed(pdf_path, &index, &page_nodes, file_opt.as_mut())
    {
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

    book.chapters = build_reflow_chapters(&meta, &mut page_blocks);
    if book.chapters.is_empty() {
        bail!("Couldn't extract readable reflowable text from this PDF.");
    }
    Ok(book)
}

/// Compile a text-based PDF into full Enhanced-Typesetting Reflowable KFX + X-Ray + Word Wise + Cover!
#[allow(clippy::too_many_arguments)]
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
    let _guard = TempFileGuard::new(staged_epub.clone());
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
