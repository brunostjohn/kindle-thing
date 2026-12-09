use super::{
    dom::{resolve_fixed_page_overlays, scan_fixed_page_dom},
    manifest::{FixedEpubManifest, parse_fixed_epub_manifest},
};
use anyhow::{Context, Result, bail};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
use image::{ColorType as ImgColorType, ImageDecoder as _, ImageFormat, ImageReader};
use kt_core::{
    progress::{DEFAULT_PROGRESS_INTERVAL, ParallelProgress, ProgressThrottler},
    settings::ComicPanelMode,
    zip_util::{read_zip_entry, resolve_zip_relative},
};
use kt_kfx::{
    kfx::ValidationSummary,
    kfx_comic::{
        ComicExtraMetadata, ComicKfxOptions, ComicPageAnnotations, SpreadSide,
        write_comic_kfx_with_options_cancellable,
    },
};
use kt_media::images::{
    DecodeBudget, MAX_INFLIGHT_DECODE_BYTES, MediaSpool, PreparedPage, encode_opaque_jpeg_rgb,
    into_flatten_to_rgb, is_baseline_jpeg,
};
use markup5ever_rcdom::RcDom;
use std::{
    fs::File,
    io::Cursor,
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering as AtomicOrdering},
    },
};

/// Compile a Fixed-Layout (pre-paginated) EPUB directly through our rich fixed-layout KFX pipeline
/// preserving facing spreads, Region Magnification Guided View panels, text popups, and
/// spec-compliant `$237 page_list` numbering (with opt-in magazine dual reading orders when
/// `base_options.is_magazine` is `true`).
#[allow(clippy::too_many_arguments)]
pub fn compile_fixed_layout_epub_to_kfx<F>(
    epub_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    base_options: &ComicKfxOptions,
    mut progress: F,
) -> Result<ValidationSummary>
where
    F: FnMut(&str, f32),
{
    progress("Opening fixed-layout EPUB archive", 0.02);
    let file = File::open(epub_path)
        .with_context(|| format!("Couldn't open EPUB {}", epub_path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("Couldn't open EPUB archive.")?;

    let FixedEpubManifest {
        rich_meta,
        language,
        direction,
        toc_by_doc_path,
        spine_entries,
        opf_subjects,
        opf_sort_title,
    } = parse_fixed_epub_manifest(&mut archive)?;

    let spool = Mutex::new(MediaSpool::new(output.with_extension("fxl.spool")));
    let total = spine_entries.len();
    progress(
        &format!("Reading fixed-layout manifest & spine ({total} pages)"),
        0.04,
    );
    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .clamp(1, 16)
        .min(total);
    let budget = DecodeBudget::new(MAX_INFLIGHT_DECODE_BYTES);

    let collect_reflow_text = base_options.is_magazine;
    let process_spine_entry = |worker_zip: &mut zip::ZipArchive<File>,
                               doc_path: &str,
                               spread_side: Option<SpreadSide>|
     -> Option<(PreparedPage, ComicPageAnnotations)> {
        let html_bytes = read_zip_entry(worker_zip, doc_path)?;
        let dom = parse_document(RcDom::default(), ParseOpts::default())
            .from_utf8()
            .read_from(&mut Cursor::new(html_bytes.as_slice()))
            .ok()?;

        let scanned = scan_fixed_page_dom(&dom.document);
        let img_href = scanned.primary_image_href.as_deref()?;
        let img_zip_path = resolve_zip_relative(doc_path, img_href);
        let raw_img = read_zip_entry(worker_zip, &img_zip_path)?;
        let reader = ImageReader::new(Cursor::new(&raw_img))
            .with_guessed_format()
            .ok()?;
        let src_fmt = reader.format();
        let mut decoder = reader.into_decoder().ok()?;
        let (orig_w, orig_h) = decoder.dimensions();
        let orig_color = decoder.color_type();
        let orientation = decoder
            .orientation()
            .unwrap_or(image::metadata::Orientation::NoTransforms);
        let src_bytes = raw_img.len() as u64;
        // Zero-decode fast path for baseline opaque RGB/L8 JPEGs with no orientation transform!
        let can_passthrough = src_fmt == Some(ImageFormat::Jpeg)
            && matches!(orig_color, ImgColorType::Rgb8 | ImgColorType::L8)
            && orientation == image::metadata::Orientation::NoTransforms
            && is_baseline_jpeg(&raw_img);
        // `is_baseline_jpeg` already rejects DRI/RST markers, and `encode_opaque_jpeg_rgb`
        // never emits restart markers.
        let (w, h, encoded) = if can_passthrough {
            drop(decoder);
            (orig_w, orig_h, raw_img)
        } else {
            let est = (orig_w as usize)
                .saturating_mul(orig_h as usize)
                .saturating_mul(6);
            let _permit = budget.acquire(est);
            let mut decoded = image::DynamicImage::from_decoder(decoder).ok()?;
            if orientation != image::metadata::Orientation::NoTransforms {
                decoded.apply_orientation(orientation);
            }
            let (w, h) = (decoded.width(), decoded.height());
            let rgb = into_flatten_to_rgb(decoded);
            let encoded = encode_opaque_jpeg_rgb(&rgb, 90).ok()?;
            (w, h, encoded)
        };
        let out_bytes = encoded.len() as u64;
        let blob = spool.lock().ok()?.store(encoded).ok()?;

        let (panels, popups, reflow_text) =
            resolve_fixed_page_overlays(&scanned, w, h, collect_reflow_text);
        Some((
            PreparedPage {
                blob,
                width: w,
                height: h,
                source_bytes: src_bytes,
                bytes: out_bytes,
                color: orig_color != ImgColorType::L8,
                format: "jpg".into(),
                psnr: 48.0,
                chapter: toc_by_doc_path.get(doc_path).cloned(),
                source_page_index: 0,
                was_split: false,
                was_webtoon_sliced: false,
                has_rst_marker: false,
            },
            ComicPageAnnotations {
                panels,
                backdrop_argb: None,
                backdrop_opacity_pct: None,
                popups,
                spread_side,
                reflow_text,
            },
        ))
    };

    let mut pages: Vec<PreparedPage> = Vec::with_capacity(total);
    let mut annotations: Vec<ComicPageAnnotations> = Vec::with_capacity(total);

    if workers <= 1 {
        let mut page_throttler = ProgressThrottler::default_cadence();
        for (idx, (doc_path, spread_side)) in spine_entries.iter().enumerate() {
            let done = idx + 1;
            if page_throttler.should_emit(done, total) {
                progress(
                    &format!("Reading fixed-layout page {done} of {total}"),
                    0.05 + 0.45 * (done as f32 / total as f32),
                );
            }
            if let Some((mut page, ann)) = process_spine_entry(&mut archive, doc_path, *spread_side)
            {
                page.source_page_index = idx;
                pages.push(page);
                annotations.push(ann);
            }
        }
        drop(archive);
    } else {
        let next_idx = AtomicUsize::new(0);
        let parallel_progress = ParallelProgress::new(total, workers);
        let slots: Vec<Mutex<Option<(PreparedPage, ComicPageAnnotations)>>> =
            (0..total).map(|_| Mutex::new(None)).collect();

        // Reuse the already-open initial `archive` for worker 0; workers 1..N open in parallel.
        let mut seed_archive = Some(archive);

        let mut worker_panicked = false;
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            for _ in 0..workers {
                let initial_zip = seed_archive.take();
                let next_ref = &next_idx;
                let prog_ref = &parallel_progress;
                let slots_ref = &slots;
                let entries_ref = &spine_entries;
                let process_ref = &process_spine_entry;
                handles.push(scope.spawn(move || {
                    let _worker_guard = prog_ref.worker_guard();
                    let mut worker_zip = match initial_zip {
                        Some(z) => z,
                        None => match File::open(epub_path)
                            .ok()
                            .and_then(|f| zip::ZipArchive::new(f).ok())
                        {
                            Some(z) => z,
                            None => return,
                        },
                    };
                    loop {
                        let idx = next_ref.fetch_add(1, AtomicOrdering::Relaxed);
                        if idx >= total {
                            break;
                        }
                        let (ref doc_path, spread_side) = entries_ref[idx];
                        if let Some((mut page, ann)) =
                            process_ref(&mut worker_zip, doc_path, spread_side)
                        {
                            page.source_page_index = idx;
                            if let Ok(mut slot) = slots_ref[idx].lock() {
                                *slot = Some((page, ann));
                            }
                        }
                        prog_ref.inc();
                    }
                }));
            }

            parallel_progress.wait_and_report(None, DEFAULT_PROGRESS_INTERVAL, |done, tot| {
                progress(
                    &format!("Reading fixed-layout page {done} of {tot}"),
                    0.05 + 0.45 * (done as f32 / tot as f32),
                );
            });
            for h in handles {
                if h.join().is_err() {
                    worker_panicked = true;
                }
            }
        });

        if worker_panicked {
            bail!("A background fixed-layout EPUB worker panicked unexpectedly.");
        }

        for slot in slots {
            if let Some((page, ann)) = slot.into_inner().ok().flatten() {
                pages.push(page);
                annotations.push(ann);
            }
        }
    }

    if pages.is_empty() {
        bail!("Fixed-layout EPUB contained no page images.");
    }
    if let Ok(mut guard) = spool.lock() {
        guard.flush()?;
    }

    let mut opts = base_options.clone();
    opts.facing_pages = rich_meta.rendition_spread.as_deref() != Some("none") && opts.facing_pages;
    if opts.panel_mode == ComicPanelMode::VirtualPanels
        && annotations
            .iter()
            .any(|a| !a.panels.is_empty() || !a.popups.is_empty())
    {
        opts.panel_mode = ComicPanelMode::GuidedView;
    }
    opts.page_annotations = annotations;
    let base_meta = &base_options.extra_metadata;
    let pick_opt = |ov: &Option<String>, fallback: Option<String>| {
        ov.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or(fallback)
    };
    let merged_tags = if !base_meta.tags.is_empty() {
        base_meta.tags.clone()
    } else {
        opf_subjects
    };
    opts.extra_metadata = ComicExtraMetadata {
        language: pick_opt(&base_meta.language, Some(language)),
        publisher: pick_opt(&base_meta.publisher, rich_meta.publisher),
        description: pick_opt(&base_meta.description, rich_meta.description),
        issue_date: pick_opt(&base_meta.issue_date, rich_meta.issue_date),
        illustrator: pick_opt(&base_meta.illustrator, rich_meta.illustrator),
        title_pronunciation: pick_opt(
            &base_meta.title_pronunciation,
            rich_meta.title_pronunciation,
        ),
        author_pronunciation: pick_opt(
            &base_meta.author_pronunciation,
            rich_meta.author_pronunciation,
        ),
        series_name: pick_opt(&base_meta.series_name, rich_meta.series_name),
        series_position: pick_opt(&base_meta.series_position, rich_meta.series_position),
        sort_title: pick_opt(&base_meta.sort_title, opf_sort_title),
        author_sort: pick_opt(&base_meta.author_sort, None),
        tags: merged_tags,
    };

    let summary = write_comic_kfx_with_options_cancellable(
        &mut pages,
        output,
        title,
        author,
        direction,
        identity,
        asin,
        &opts,
        None,
        Some(&spool),
        None,
        |msg, frac| progress(msg, 0.50 + 0.50 * frac.clamp(0.0, 1.0)),
    )?;
    drop(pages);
    drop(spool);
    Ok(summary)
}
