//! Comic/manga KFX conversion pipeline across folders, CBZ/CBT/CBR/CB7 archives, and comic PDFs.

use super::{
    comic_info::{
        parse_comic_info_xml, read_comic_info_folder, read_comic_info_from_zip,
        read_sibling_comic_info, with_sibling_comic_info_fallback,
    },
    convert::{ConversionOutcome, ConvertContext},
    cover::build_cover_thumbnails_once,
};
use anyhow::{Context, Result, bail};
use kt_core::{fs_util::TempFileGuard, progress::ProgressThrottler, settings::ComicPanelMode};
use kt_kfx::{
    kfx::resolve_asin_and_cde,
    kfx_comic::{
        ComicExtraMetadata, ComicKfxOptions, ComicPageAnnotations, SpreadSide,
        write_comic_kfx_with_options_cancellable,
    },
};
use kt_media::{
    archives::{
        CbtArchiveIndex, ComicArchiveKind, PreparedArchiveStream, detect_comic_archive_kind,
    },
    covers::load_custom_cover_jpeg,
    images::{
        ComicPageInputs, DerivedAssetRequest, ImageOptions, MediaSpool, PrepareStats, PreparedPage,
        cbz_scan_central_dir, check_cancelled, prepare_comic_with_derived_cancellable,
        prepare_streamed_archive_with_derived_cancellable,
    },
    tiles::PrecomputedPageAssets,
};
use kt_metadata::resolve_series_kfx_metadata;
use kt_pdf::pdf_comic::PdfComicDocument;
use std::{
    fs::File,
    path::PathBuf,
    sync::{Mutex, mpsc},
};
use uuid::Uuid;

pub(super) fn convert_comic_source<F>(
    ctx: &ConvertContext<'_>,
    is_pdf_comic: bool,
    folder_image_paths: &[PathBuf],
    progress: &mut F,
) -> Result<ConversionOutcome>
where
    F: FnMut(&str, &str, f32),
{
    let job = ctx.job;
    let source = ctx.source;
    let folder = ctx.folder;
    let cancel = ctx.cancel;

    let archive_kind = if is_pdf_comic {
        None
    } else {
        detect_comic_archive_kind(source)
    };
    let pdf_doc = if is_pdf_comic {
        progress("converting", "Opening comic PDF…", 0.02);
        Some(PdfComicDocument::open_lazy(source)?)
    } else {
        None
    };
    let (cbz_entries, cbz_comic_info) = if archive_kind == Some(ComicArchiveKind::Cbz) {
        progress("converting", "Reading CBZ archive index…", 0.02);
        let file = File::open(source)
            .with_context(|| format!("Couldn't open CBZ archive {}", source.display()))?;
        let mut archive = zip::ZipArchive::new(file)
            .with_context(|| format!("Couldn't read CBZ archive {}", source.display()))?;
        let (entries, ci_entry) = cbz_scan_central_dir(&archive)?;
        let embedded = read_comic_info_from_zip(&mut archive, ci_entry.as_deref());
        (Some(entries), Some(embedded))
    } else {
        (None, None)
    };
    let (cbt_index, cbt_entries, cbt_comic_info) = if archive_kind == Some(ComicArchiveKind::Cbt) {
        progress("converting", "Indexing CBT archive…", 0.02);
        let idx = CbtArchiveIndex::open(source)?;
        let entries = idx.image_entries()?;
        let mut cbt_file = File::open(source)?;
        let embedded = idx
            .read_comic_info_with_file(&mut cbt_file)
            .map(|raw| parse_comic_info_xml(&raw))
            .unwrap_or_default();
        (Some(idx), Some(entries), Some(embedded))
    } else {
        (None, None, None)
    };
    let streamed_archive = if matches!(
        archive_kind,
        Some(ComicArchiveKind::Cbr | ComicArchiveKind::Cb7)
    ) {
        progress("converting", "Unpacking comic archive…", 0.02);
        check_cancelled(cancel)?;
        Some(PreparedArchiveStream::open(
            source,
            job.trim_leading_pages,
            job.trim_trailing_pages,
        )?)
    } else {
        None
    };

    let prep_base = 0.03f32;
    let raw_total_pages = if let Some(ref doc) = pdf_doc {
        doc.page_count()
    } else if let Some(ref stream) = streamed_archive {
        stream.raw_total_pages()
    } else {
        cbz_entries
            .as_ref()
            .or(cbt_entries.as_ref())
            .map_or_else(|| folder_image_paths.len(), Vec::len)
    };
    let total_pages = raw_total_pages
        .saturating_sub(job.trim_leading_pages)
        .saturating_sub(job.trim_trailing_pages)
        .max(1);
    progress(
        "converting",
        &format!("Preparing page 1 of {total_pages}…"),
        prep_base,
    );

    let compress = job.compress;
    let kfx_defaults = ComicKfxOptions::default();
    let derived_req = DerivedAssetRequest {
        thumbnails: job.thumbnails,
        guided_view: job.panel_mode == ComicPanelMode::GuidedView,
        rtl: job.direction == "rtl",
        hdv_tiles: job.hdv_tiles,
        hdv_threshold: kfx_defaults.hdv_tile_threshold,
        hdv_tile_size: kfx_defaults.hdv_tile_size,
        hdv_tile_padding: kfx_defaults.hdv_tile_padding,
    };
    let pre_comic_info_chapters: Vec<usize> = cbz_comic_info
        .as_ref()
        .or(cbt_comic_info.as_ref())
        .map(|ci| ci.chapter_starts.clone())
        .unwrap_or_default();
    let img_options = ImageOptions {
        compress,
        direction: job.direction.clone(),
        spread_mode: job.spread_mode,
        crop_margins: job.crop_margins,
        // Slice tall vertical webtoon strips (`h/w >= 2.0`) into screen-proportional segments
        // even when native `webtoon_scroll` is active: Kindle's `WebtoonsReadingViewController`
        // scales each KFX section to fit the viewport height before stitching sections into a
        // continuous vertical scroll, so unsliced `800×4400` pages render as a skinny ~24%-wide
        // column whereas sliced `800×1100` segments fill 100% viewport width seamlessly.
        slice_webtoons: job.slice_webtoons || job.webtoon_scroll,
        rainbow_eraser: job.rainbow_eraser,
        clean_scans: job.clean_scans,
        one_bit_bw: job.one_bit_bw,
        auto_stitch_spreads: job.auto_stitch_spreads,
        chapter_starts: pre_comic_info_chapters,
        comic_sharpen: job.comic_sharpen,
        comic_gamma_pct: if job.comic_gamma_pct == 0 {
            100
        } else {
            job.comic_gamma_pct
        },
        kindle_model: job.kindle_model,
        trim_leading_pages: job.trim_leading_pages,
        trim_trailing_pages: job.trim_trailing_pages,
        derived: derived_req,
    };

    // Single shared MediaSpool for both Stage 1 (pages) and Stage 2 (thumbnails / HDV tiles).
    let spool = Mutex::new(MediaSpool::new(folder.join("pages.spool")));
    let prep_span = 0.70 - prep_base;
    check_cancelled(cancel)?;
    let (stats_tx, stats_rx) = mpsc::channel::<PrepareStats>();
    let (mut pages, mut precomputed, streamed_ci_xml) = std::thread::scope(
        |s| -> Result<(
            Vec<PreparedPage>,
            Vec<PrecomputedPageAssets>,
            Option<String>,
        )> {
            let spool_ref = &spool;
            let opts_ref = &img_options;
            let handle = if let Some(stream) = streamed_archive {
                s.spawn(move || {
                    prepare_streamed_archive_with_derived_cancellable(
                        stream,
                        opts_ref,
                        Some(spool_ref),
                        cancel,
                        move |stats| {
                            let _ = stats_tx.send(stats);
                        },
                    )
                })
            } else {
                let comic_inputs = if let Some(ref doc) = pdf_doc {
                    let (mw, mh) = job.kindle_model.dimensions();
                    let target_max_dim = mw.max(mh).max(1680);
                    ComicPageInputs::Custom {
                        source: doc,
                        target_max_dim,
                    }
                } else if let Some(entries) = &cbz_entries {
                    ComicPageInputs::Cbz {
                        archive_path: source,
                        entries,
                    }
                } else if let (Some(idx), Some(entries)) = (&cbt_index, &cbt_entries) {
                    ComicPageInputs::CbtIndexed {
                        archive_path: source,
                        index: idx,
                        entries,
                    }
                } else {
                    ComicPageInputs::Folder {
                        root: source,
                        paths: folder_image_paths,
                    }
                };
                s.spawn(move || {
                    let (p, pre) = prepare_comic_with_derived_cancellable(
                        comic_inputs,
                        opts_ref,
                        Some(spool_ref),
                        cancel,
                        move |stats| {
                            let _ = stats_tx.send(stats);
                        },
                    )?;
                    Ok((p, pre, None))
                })
            };
            let is_streamed_unpack = matches!(
                archive_kind,
                Some(ComicArchiveKind::Cbr | ComicArchiveKind::Cb7)
            );
            let mut prep_throttler = ProgressThrottler::default_cadence();
            while let Ok(stats) = stats_rx.recv() {
                if stats.total > 8 && !prep_throttler.should_emit(stats.done, stats.total) {
                    continue;
                }
                let pct_note = if compress
                    && stats.source_bytes > 0
                    && stats.output_bytes < stats.source_bytes
                {
                    let saved =
                        ((stats.source_bytes - stats.output_bytes) * 100) / stats.source_bytes;
                    if saved >= 2 {
                        format!(" · {saved}% smaller")
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                };
                let mode_note = if is_pdf_comic {
                    " (PDF)"
                } else if is_streamed_unpack {
                    " (unpacking)"
                } else {
                    ""
                };
                progress(
                    "converting",
                    &format!(
                        "Preparing page {} of {}{mode_note}{pct_note}",
                        stats.done, stats.total
                    ),
                    prep_base + prep_span * (stats.done as f32 / stats.total.max(1) as f32),
                );
            }
            handle
                .join()
                .map_err(|_| anyhow::anyhow!("Comic preparation worker panicked."))?
        },
    )?;
    drop(pdf_doc);
    drop(cbt_index);
    check_cancelled(cancel)?;
    if pages.is_empty() {
        bail!("A comic needs at least one image.");
    }

    let comic_info = if is_pdf_comic {
        read_sibling_comic_info(source).unwrap_or_default()
    } else {
        match archive_kind {
            Some(ComicArchiveKind::Cbz) => {
                with_sibling_comic_info_fallback(cbz_comic_info.unwrap_or_default(), source)
            }
            Some(ComicArchiveKind::Cbt) => {
                with_sibling_comic_info_fallback(cbt_comic_info.unwrap_or_default(), source)
            }
            Some(ComicArchiveKind::Cbr | ComicArchiveKind::Cb7) => {
                let embedded = streamed_ci_xml
                    .as_deref()
                    .map(parse_comic_info_xml)
                    .unwrap_or_default();
                with_sibling_comic_info_fallback(embedded, source)
            }
            None => read_comic_info_folder(source),
        }
    };

    // Stage UI cover thumbnail + Kindle system/thumbnails sidecar in ONE cover decode
    let cover_path = folder.join("cover.jpg");
    let custom_cov_bytes = ctx
        .effective_custom_cover
        .and_then(|p| load_custom_cover_jpeg(p).ok());
    let cover_bytes = match custom_cov_bytes.as_ref() {
        Some(bytes) => bytes.clone(),
        None => pages[0].blob.read_bytes()?,
    };
    let img_src = Some(pages.iter().map(|p| p.source_bytes).sum());
    let img_out = Some(pages.iter().map(|p| p.bytes).sum());

    let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;
    let identity = Uuid::new_v5(&job_uuid, ctx.fingerprint.as_bytes()).to_string();
    let synthetic_comic_id = Uuid::parse_str(&identity)
        .unwrap_or(job_uuid)
        .simple()
        .to_string()
        .to_uppercase();
    let (eff_asin, eff_cde) =
        resolve_asin_and_cde(ctx.normalized_asin, synthetic_comic_id, "EBOK", "PDOC");
    check_cancelled(cancel)?;
    progress("converting", "Preparing cover & Kindle thumbnail…", 0.70);
    let (sidecar_bundle, ui_thumb) = build_cover_thumbnails_once(&cover_bytes, &eff_asin, eff_cde);
    let (pending_ui_cover_jpeg, pending_cover_bytes) = if let Some(thumb_jpg) = ui_thumb {
        (Some(thumb_jpg), None)
    } else {
        (None, Some(cover_bytes))
    };

    let mut page_annotations: Vec<ComicPageAnnotations> = pages
        .iter()
        .map(|page| {
            let side = if job.auto_stitch_spreads && page.width > page.height && !page.was_split {
                Some(SpreadSide::Center)
            } else {
                comic_info
                    .page_spread_sides
                    .get(&page.source_page_index)
                    .copied()
                    .filter(|s| !(page.was_split && *s == SpreadSide::Center))
            };
            ComicPageAnnotations {
                spread_side: side,
                ..Default::default()
            }
        })
        .collect();
    if page_annotations.iter().all(|a| a.spread_side.is_none()) {
        page_annotations.clear();
    }
    let eff_series = if !job.series.trim().is_empty() {
        Some(job.series.trim().to_owned())
    } else {
        comic_info.series
    };
    let eff_series_pos = if !job.series_index.trim().is_empty() {
        Some(job.series_index.trim().to_owned())
    } else {
        comic_info.series_index
    };
    let eff_language = if !job.language.trim().is_empty() {
        Some(job.language.trim().to_owned())
    } else {
        comic_info.language
    };
    let eff_publisher = if !job.publisher.trim().is_empty() {
        Some(job.publisher.trim().to_owned())
    } else {
        comic_info.publisher
    };
    let eff_description = if !job.description.trim().is_empty() {
        Some(job.description.trim().to_owned())
    } else {
        comic_info.summary
    };
    let eff_issue_date = if !job.pub_date.trim().is_empty() {
        Some(job.pub_date.trim().to_owned())
    } else {
        comic_info.issue_date
    };
    let (eff_title, eff_sort_title) = resolve_series_kfx_metadata(
        &job.title,
        &job.sort_title,
        eff_series.as_deref().unwrap_or(""),
        eff_series_pos.as_deref().unwrap_or(""),
        job.series_title_format,
    );
    let eff_author_sort =
        (!job.author_sort.trim().is_empty()).then(|| job.author_sort.trim().to_owned());
    let eff_tags: Vec<String> = {
        let job_tags: Vec<String> = job
            .tags
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .collect();
        if !job_tags.is_empty() {
            job_tags
        } else {
            comic_info.tags
        }
    };
    let has_tall_webtoon_strips = pages.iter().any(|p| {
        p.was_webtoon_sliced || (p.width >= 64 && (p.height as f32) / (p.width as f32) >= 2.0)
    });
    let effective_webtoon_scroll = job.webtoon_scroll && has_tall_webtoon_strips;
    let facing = job.facing_pages && !effective_webtoon_scroll;
    let comic_opts = ComicKfxOptions {
        panel_mode: job.panel_mode,
        facing_pages: facing,
        webtoon_scroll: effective_webtoon_scroll,
        hdv_tiles: job.hdv_tiles,
        thumbnails: job.thumbnails,
        auto_crop: job.crop_margins,
        auto_contrast: job.auto_contrast,
        page_annotations,
        extra_metadata: ComicExtraMetadata {
            language: eff_language,
            publisher: eff_publisher,
            description: eff_description,
            issue_date: eff_issue_date,
            illustrator: comic_info.illustrator,
            series_name: eff_series,
            series_position: eff_series_pos,
            sort_title: eff_sort_title,
            author_sort: eff_author_sort,
            tags: eff_tags,
            ..Default::default()
        },
        custom_cover_jpeg: custom_cov_bytes,
        ..Default::default()
    };

    check_cancelled(cancel)?;
    let final_output = folder.join("book.kfx");
    let pending = folder.join("book.pending.kfx");
    let pending_guard = TempFileGuard::new(pending.clone());
    let summary = write_comic_kfx_with_options_cancellable(
        &mut pages,
        &pending,
        &eff_title,
        &job.author,
        &job.direction,
        &identity,
        ctx.normalized_asin,
        &comic_opts,
        Some(&mut precomputed),
        Some(&spool),
        cancel,
        |msg, frac| {
            progress("converting", msg, 0.70 + 0.28 * frac.clamp(0.0, 1.0));
        },
    )?;
    drop(precomputed);
    drop(pages);
    drop(spool);

    Ok(ConversionOutcome {
        final_output,
        pending,
        pending_guard,
        result_hash: summary.content_hash,
        result_bytes: summary.bytes,
        result_pages: summary.pages,
        result_title: eff_title,
        cover: Some(cover_path.to_string_lossy().into_owned()),
        img_src,
        img_out,
        pending_cover_bytes,
        pending_ui_cover_jpeg,
        pending_sidecars: Some(sidecar_bundle),
    })
}
