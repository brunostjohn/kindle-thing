use super::inspect::extract_first_embedded_jpeg_from_index;
use crate::pdf_comic::{PdfComicDocument, PdfPageOutput};
use anyhow::Result;
use image::{Rgb, RgbImage};
use kt_core::progress::{DEFAULT_PROGRESS_INTERVAL, ParallelProgress};
use kt_ion::IonValue;
use kt_kfx::kfx_comic::generate_page_thumbnail_from_rgb;
use kt_media::images::{
    DecodeBudget, MAX_INFLIGHT_DECODE_BYTES, MediaBlob, decode_cover_to_rgb,
    encode_opaque_jpeg_rgb, jpeg_scan_has_restart_marker,
};
use std::path::Path;

pub(super) type PageThumb = (Vec<u8>, u32, u32);

/// Generate a crisp placeholder cover JPEG for Kindle library thumbnails when wrapping a PDF.
pub(super) fn make_pdf_cover_jpeg() -> Result<Vec<u8>> {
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

fn page_output_to_thumb_jpeg(output: PdfPageOutput) -> Option<PageThumb> {
    let rgb = match output {
        PdfPageOutput::Rgb(rgb) => rgb,
        PdfPageOutput::RawJpeg(bytes) => decode_cover_to_rgb(&bytes).ok()?,
    };
    let (blob, tw, th) = generate_page_thumbnail_from_rgb(&rgb, None)?;
    match blob {
        MediaBlob::Memory(bytes) if !bytes.is_empty() && tw > 0 && th > 0 => Some((bytes, tw, th)),
        _ => None,
    }
}

/// Render crisp low-DPI JPEG page thumbnails (max 160x240, baseline q75) for every page of a
/// Print Replica PDF reusing an already-open [`PdfComicDocument`], parallelizing from `count >= 2`
/// across up to 16 workers with work-stealing, and optionally extracting page-0 cover concurrently.
pub(super) fn render_print_replica_thumbnails_and_cover<F>(
    pdf_path: &Path,
    doc: &PdfComicDocument,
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
        let budget = DecodeBudget::new(MAX_INFLIGHT_DECODE_BYTES);
        let total_tasks = count + usize::from(extract_cover);
        let total_workers = workers + usize::from(extract_cover);
        let parallel_progress = ParallelProgress::new(total_tasks, total_workers);
        let slots: Vec<std::sync::Mutex<Option<PageThumb>>> =
            (0..count).map(|_| std::sync::Mutex::new(None)).collect();

        std::thread::scope(|s| {
            let next_ref = &next_idx;
            let budget_ref = &budget;
            let prog_ref = &parallel_progress;
            let slots_ref = &slots;
            let cover_handle = extract_cover.then(|| {
                s.spawn(move || {
                    let _g = prog_ref.worker_guard();
                    let _permit = budget_ref.acquire(64 * 1024 * 1024);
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
                        {
                            // Bound concurrent uncompressed page decodes on multi-GB high-DPI PDFs.
                            let _permit = budget_ref.acquire(64 * 1024 * 1024);
                            if let Ok(page_out) =
                                doc.extract_page_output(i, THUMB_RENDER_EDGE, &mut session)
                                && let Some(thumb) = page_output_to_thumb_jpeg(page_out)
                            {
                                *slots_ref[i].lock().unwrap() = Some(thumb);
                            }
                        }
                        prog_ref.inc();
                    }
                }));
            }

            parallel_progress.wait_and_report(None, DEFAULT_PROGRESS_INTERVAL, |done, tot| {
                let shown_page = done.min(count).max(1);
                progress(
                    &format!("Rendering Print Replica thumbnails · page {shown_page} of {count}"),
                    0.08 + 0.47 * (done as f32 / tot as f32),
                );
            });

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

pub(super) fn jpeg_has_rst_marker(bytes: &[u8]) -> bool {
    jpeg_scan_has_restart_marker(bytes)
        || bytes
            .windows(2)
            .any(|w| w[0] == 0xFF && (0xD0..=0xD7).contains(&w[1]))
}

pub(super) fn pdf_resource_dim_ion(dim_pt: f64) -> IonValue {
    let clamped = dim_pt.max(100.0);
    if (clamped - clamped.round()).abs() < 0.005 {
        IonValue::dec_int(clamped.round() as i128)
    } else {
        IonValue::dec_from_f64(clamped)
    }
}
