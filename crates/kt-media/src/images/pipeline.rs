use super::discovery::extract_chapter_markers;
use super::page_decode::prepare_single_page_bytes;
use super::page_rgb::prepare_single_page_rgb;
use super::pipeline_io::{
    CbzFastIndex, WorkerPageInput, init_worker_reader, open_worker_seed, read_worker_entry,
    run_auto_stitch_comic, run_single_threaded_comic,
};
use super::spool::{DecodeBudget, MediaSpool};
use super::types::{
    ComicPageInputs, ImageOptions, MAX_INFLIGHT_DECODE_BYTES, PrepareStats, PreparedPage,
    check_cancelled, is_cancelled,
};
use crate::archives::CbtArchiveIndex;
use crate::tiles::PrecomputedPageAssets;
use anyhow::{Result, bail};
use kt_core::fs_util::normalize_rel_path;
use std::{
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering},
    },
};

pub fn prepare_comic_into_spool<F>(
    inputs: ComicPageInputs<'_>,
    options: &ImageOptions,
    spool: Option<&Mutex<MediaSpool>>,
    progress: F,
) -> Result<Vec<PreparedPage>>
where
    F: FnMut(PrepareStats) + Send,
{
    prepare_comic_into_spool_cancellable(inputs, options, spool, None, progress)
}

pub fn prepare_comic_into_spool_cancellable<F>(
    inputs: ComicPageInputs<'_>,
    options: &ImageOptions,
    spool: Option<&Mutex<MediaSpool>>,
    cancel: Option<&AtomicBool>,
    progress: F,
) -> Result<Vec<PreparedPage>>
where
    F: FnMut(PrepareStats) + Send,
{
    let (pages, _) =
        prepare_comic_with_derived_cancellable(inputs, options, spool, cancel, progress)?;
    Ok(pages)
}

pub fn prepare_comic_with_derived_cancellable<'a, F>(
    inputs: ComicPageInputs<'a>,
    options: &ImageOptions,
    spool: Option<&Mutex<MediaSpool>>,
    cancel: Option<&AtomicBool>,
    progress: F,
) -> Result<(Vec<PreparedPage>, Vec<PrecomputedPageAssets>)>
where
    F: FnMut(PrepareStats) + Send,
{
    check_cancelled(cancel)?;
    let raw_total = match inputs {
        ComicPageInputs::Folder { paths, .. } => paths.len(),
        ComicPageInputs::Cbz { entries, .. }
        | ComicPageInputs::Cbt { entries, .. }
        | ComicPageInputs::CbtIndexed { entries, .. } => entries.len(),
        ComicPageInputs::Custom { source, .. } => source.page_count(),
    };
    if raw_total == 0 {
        return Ok((Vec::new(), Vec::new()));
    }
    if options.compress {
        crate::gpu::prewarm_async();
    }
    if options
        .trim_leading_pages
        .saturating_add(options.trim_trailing_pages)
        >= raw_total
    {
        bail!("Trim settings exclude all pages in this comic.");
    }
    let trim_start = options.trim_leading_pages;
    let trim_end = raw_total - options.trim_trailing_pages;
    let inputs = match inputs {
        ComicPageInputs::Folder { root, paths } => ComicPageInputs::Folder {
            root,
            paths: &paths[trim_start..trim_end],
        },
        ComicPageInputs::Cbz {
            archive_path,
            entries,
        } => ComicPageInputs::Cbz {
            archive_path,
            entries: &entries[trim_start..trim_end],
        },
        ComicPageInputs::Cbt {
            archive_path,
            entries,
        } => ComicPageInputs::Cbt {
            archive_path,
            entries: &entries[trim_start..trim_end],
        },
        ComicPageInputs::CbtIndexed {
            archive_path,
            index,
            entries,
        } => ComicPageInputs::CbtIndexed {
            archive_path,
            index,
            entries: &entries[trim_start..trim_end],
        },
        ComicPageInputs::Custom {
            source,
            target_max_dim,
        } => {
            source.prewarm_all_pages();
            ComicPageInputs::Custom {
                source,
                target_max_dim,
            }
        }
    };

    let (total, chapters): (usize, Vec<Option<String>>) = match inputs {
        ComicPageInputs::Folder { root, paths } => {
            let rel_paths: Vec<String> = paths
                .iter()
                .map(|p| normalize_rel_path(p.strip_prefix(root).unwrap_or(p)))
                .collect();
            (paths.len(), extract_chapter_markers(&rel_paths))
        }
        ComicPageInputs::Cbz { entries, .. }
        | ComicPageInputs::Cbt { entries, .. }
        | ComicPageInputs::CbtIndexed { entries, .. } => {
            let rel_paths: Vec<String> = entries.iter().map(|e| e.replace('\\', "/")).collect();
            (entries.len(), extract_chapter_markers(&rel_paths))
        }
        ComicPageInputs::Custom { source, .. } => {
            let ch: Vec<Option<String>> = (trim_start..trim_end)
                .map(|raw_idx| source.chapter_for_page(raw_idx))
                .collect();
            (trim_end - trim_start, ch)
        }
    };
    if total == 0 {
        return Ok((Vec::new(), Vec::new()));
    }

    // Pre-index CBZ central directory & stored entry spans ONCE (O(N)) so workers never re-parse
    // the ZIP central directory on multi-GB archives and get O(1) seek + zero-copy passthrough.
    let (owned_cbz_index, mut preopened_cbz) = match inputs {
        ComicPageInputs::Cbz {
            archive_path,
            entries,
        } => {
            let (idx, seed_zip) = CbzFastIndex::open(archive_path, entries)?;
            (Some(idx), seed_zip)
        }
        _ => (None, None),
    };
    let cbz_index_ref: Option<&CbzFastIndex> = owned_cbz_index.as_ref();

    // Pre-index CBT TAR offsets once (O(N)) if caller didn't already supply an index.
    let owned_cbt_index = match inputs {
        ComicPageInputs::Cbt { archive_path, .. } => Some(CbtArchiveIndex::open(archive_path)?),
        _ => None,
    };
    let cbt_index_ref: Option<&CbtArchiveIndex> = match inputs {
        ComicPageInputs::CbtIndexed { index, .. } => Some(index),
        ComicPageInputs::Cbt { .. } => owned_cbt_index.as_ref(),
        _ => None,
    };

    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 16)
        .min(total);

    let budget_bytes = (workers.saturating_mul(64 * 1024 * 1024))
        .clamp(MAX_INFLIGHT_DECODE_BYTES, 1536 * 1024 * 1024);
    let budget = DecodeBudget::new(budget_bytes);

    if options.auto_stitch_spreads {
        return run_auto_stitch_comic(
            &inputs,
            &chapters,
            total,
            trim_start,
            cbz_index_ref,
            preopened_cbz.take(),
            cbt_index_ref,
            options,
            &budget,
            spool,
            cancel,
            progress,
        );
    }

    if workers <= 1 {
        return run_single_threaded_comic(
            &inputs,
            &chapters,
            total,
            trim_start,
            cbz_index_ref,
            preopened_cbz.take(),
            cbt_index_ref,
            options,
            &budget,
            spool,
            cancel,
            progress,
        );
    }

    check_cancelled(cancel)?;
    // Validate the archive opens cleanly before spawning worker threads; workers 1..N open in parallel.
    let mut first_seed = Some(open_worker_seed(
        &inputs,
        cbz_index_ref,
        preopened_cbz.take(),
    )?);

    let next_index = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    type SlotOutput = (Vec<PreparedPage>, Vec<PrecomputedPageAssets>);
    let results: Mutex<Vec<Option<SlotOutput>>> = Mutex::new(vec![None; total]);
    let first_error: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let tracker = Mutex::new((0usize, 0u64, 0u64, progress));

    std::thread::scope(|scope| {
        let next_index_ref = &next_index;
        let failed_ref = &failed;
        let results_ref = &results;
        let first_error_ref = &first_error;
        let tracker_ref = &tracker;
        let inputs_ref = &inputs;
        let budget_ref = &budget;
        let chapters_ref = chapters.as_slice();
        for _ in 0..workers {
            let seed_opt = first_seed.take();
            scope.spawn(move || {
                let seed = match seed_opt {
                    Some(s) => s,
                    None => match open_worker_seed(inputs_ref, cbz_index_ref, None) {
                        Ok(s) => s,
                        Err(err) => {
                            failed_ref.store(true, AtomicOrdering::Relaxed);
                            if let Ok(mut slot) = first_error_ref.lock()
                                && slot.is_none()
                            {
                                *slot = Some(err);
                            }
                            return;
                        }
                    },
                };
                let mut worker_reader = init_worker_reader(seed, inputs_ref);
                let mut decode_buf = Vec::new();
                loop {
                    if failed_ref.load(AtomicOrdering::Relaxed) || is_cancelled(cancel) {
                        break;
                    }
                    let idx = next_index_ref.fetch_add(1, AtomicOrdering::Relaxed);
                    if idx >= total {
                        break;
                    }
                    let step = check_cancelled(cancel)
                        .and_then(|()| {
                            read_worker_entry(
                                inputs_ref,
                                &mut worker_reader,
                                idx,
                                trim_start,
                                cbz_index_ref,
                                cbt_index_ref,
                                budget_ref,
                            )
                        })
                        .and_then(|page_input| {
                            check_cancelled(cancel)?;
                            match page_input {
                                WorkerPageInput::RawBytes {
                                    label,
                                    bytes,
                                    passthrough_ref,
                                } => prepare_single_page_bytes(
                                    idx,
                                    &label,
                                    bytes,
                                    passthrough_ref.as_ref(),
                                    chapters_ref[idx].clone(),
                                    options,
                                    budget_ref,
                                    spool,
                                    &mut decode_buf,
                                ),
                                WorkerPageInput::DecodedRgb { label, rgb } => {
                                    prepare_single_page_rgb(
                                        idx,
                                        &label,
                                        rgb,
                                        chapters_ref[idx].clone(),
                                        options,
                                        budget_ref,
                                        spool,
                                        &mut decode_buf,
                                    )
                                }
                            }
                        });
                    match step {
                        Ok((batch, batch_pre)) => {
                            if is_cancelled(cancel) {
                                break;
                            }
                            let src_b: u64 = batch.iter().map(|p| p.source_bytes).sum();
                            let out_b: u64 = batch.iter().map(|p| p.bytes).sum();
                            if let Ok(mut slots) = results_ref.lock() {
                                slots[idx] = Some((batch, batch_pre));
                            }
                            if let Ok(mut guard) = tracker_ref.lock() {
                                guard.0 += 1;
                                guard.1 += src_b;
                                guard.2 += out_b;
                                let stats = PrepareStats {
                                    done: guard.0,
                                    total,
                                    source_bytes: guard.1,
                                    output_bytes: guard.2,
                                };
                                (guard.3)(stats);
                            }
                        }
                        Err(err) => {
                            failed_ref.store(true, AtomicOrdering::Relaxed);
                            if let Ok(mut slot) = first_error_ref.lock()
                                && slot.is_none()
                            {
                                *slot = Some(err);
                            }
                            break;
                        }
                    }
                }
            });
        }
    });

    check_cancelled(cancel)?;
    if let Some(err) = first_error.into_inner().ok().flatten() {
        return Err(err);
    }
    if let Some(spool_lock) = spool {
        spool_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Media spool lock poisoned."))?
            .flush()?;
    }
    let slots = results
        .into_inner()
        .map_err(|_| anyhow::anyhow!("Image preparation worker panicked."))?;
    let mut pages = Vec::with_capacity(total);
    let mut precomputed = Vec::with_capacity(total);
    for slot in slots {
        let (batch, batch_pre) =
            slot.ok_or_else(|| anyhow::anyhow!("A page failed to prepare."))?;
        pages.extend(batch);
        precomputed.extend(batch_pre);
    }
    Ok((pages, precomputed))
}

pub fn prepare_pages_into_spool<F>(
    paths: &[PathBuf],
    compress: bool,
    spool: Option<&Mutex<MediaSpool>>,
    progress: F,
) -> Result<Vec<PreparedPage>>
where
    F: FnMut(PrepareStats) + Send,
{
    let root = paths
        .first()
        .and_then(|p| p.parent())
        .unwrap_or_else(|| Path::new(""));
    prepare_comic_into_spool(
        ComicPageInputs::Folder { root, paths },
        &ImageOptions::simple(compress),
        spool,
        progress,
    )
}

pub fn prepare_pages<F>(
    paths: &[PathBuf],
    compress: bool,
    mut progress: F,
) -> Result<Vec<PreparedPage>>
where
    F: FnMut(usize, usize) + Send,
{
    prepare_pages_into_spool(paths, compress, None, move |stats| {
        progress(stats.done, stats.total);
    })
}
