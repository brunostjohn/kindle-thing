use super::discovery::extract_chapter_markers;
use super::page_decode::prepare_single_page_bytes;
use super::spool::{DecodeBudget, DecodePermit, MediaSpool};
use super::stitch::run_parallel_auto_stitch;
use super::types::{
    ImageOptions, MAX_INFLIGHT_DECODE_BYTES, PrepareStats, PreparedPage, check_cancelled,
    is_cancelled,
};
use crate::archives::PreparedArchiveStream;
use crate::tiles::PrecomputedPageAssets;
use anyhow::Result;
use std::{
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering as AtomicOrdering},
        mpsc,
    },
};

/// Pipelined streaming `.cbr`/`.cb7` image preparation: decompresses archive members on the
/// calling thread into a bounded `sync_channel` while multi-core workers concurrently decode,
/// filter, compress, and compute Stage 2 derived assets — never writing a temporary unpack tree.
pub fn prepare_streamed_archive_with_derived_cancellable<F>(
    stream: PreparedArchiveStream,
    options: &ImageOptions,
    spool: Option<&Mutex<MediaSpool>>,
    cancel: Option<&AtomicBool>,
    progress: F,
) -> Result<(
    Vec<PreparedPage>,
    Vec<PrecomputedPageAssets>,
    Option<String>,
)>
where
    F: FnMut(PrepareStats) + Send,
{
    check_cancelled(cancel)?;
    let kept_entries = stream.kept_entries();
    let total = kept_entries.len();
    if total == 0 {
        return Ok((Vec::new(), Vec::new(), None));
    }
    let rel_paths: Vec<String> = kept_entries.iter().map(|e| e.replace('\\', "/")).collect();
    let chapters = extract_chapter_markers(&rel_paths);

    let budget = DecodeBudget::new(MAX_INFLIGHT_DECODE_BYTES);
    if options.auto_stitch_spreads {
        return run_parallel_auto_stitch(
            total,
            options,
            &budget,
            spool,
            cancel,
            progress,
            |emitter, failed_flag| {
                let (_, comic_info_xml) = stream.stream_pages_cancellable(
                    cancel,
                    Some(failed_flag),
                    |page_idx, rel_path, bytes| {
                        check_cancelled(cancel)?;
                        if emitter.is_stopped() {
                            return Ok(());
                        }
                        let chapter = chapters.get(page_idx).cloned().flatten();
                        let is_chapter_boundary = chapter.is_some()
                            || options
                                .chapter_starts
                                .contains(&page_idx.saturating_add(options.trim_leading_pages));
                        emitter.push_raw(
                            page_idx,
                            PathBuf::from(rel_path),
                            bytes,
                            None,
                            chapter,
                            is_chapter_boundary,
                            options,
                        )
                    },
                )?;
                Ok(comic_info_xml)
            },
        );
    }

    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 16)
        .min(total);
    let channel_cap = (workers * 2).clamp(4, 16);

    const MAX_STREAM_CHANNEL_BYTES: usize = 256 * 1024 * 1024;
    let raw_budget = DecodeBudget::new(MAX_STREAM_CHANNEL_BYTES);
    let (tx, rx) = mpsc::sync_channel::<(usize, PathBuf, Vec<u8>, DecodePermit<'_>)>(channel_cap);
    let rx_slot = Mutex::new(Some(rx));
    let failed = AtomicBool::new(false);
    type SlotOutput = (Vec<PreparedPage>, Vec<PrecomputedPageAssets>);
    let results: Mutex<Vec<Option<SlotOutput>>> = Mutex::new(vec![None; total]);
    let first_error: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let tracker = Mutex::new((0usize, 0u64, 0u64, progress));

    let producer_res = std::thread::scope(|scope| -> Result<Option<String>> {
        let rx_slot_ref = &rx_slot;
        let failed_ref = &failed;
        let results_ref = &results;
        let first_error_ref = &first_error;
        let tracker_ref = &tracker;
        let chapters_ref = chapters.as_slice();
        let budget_ref = &budget;

        for _ in 0..workers {
            scope.spawn(move || {
                let mut decode_buf = Vec::new();
                loop {
                    if failed_ref.load(AtomicOrdering::Relaxed) || is_cancelled(cancel) {
                        if let Ok(mut g) = rx_slot_ref.lock() {
                            *g = None;
                        }
                        break;
                    }
                    let item = {
                        let Ok(guard) = rx_slot_ref.lock() else {
                            break;
                        };
                        let Some(ref rx_inner) = *guard else {
                            break;
                        };
                        rx_inner.recv().ok()
                    };
                    let Some((idx, label, raw, raw_permit)) = item else {
                        break;
                    };
                    let step = check_cancelled(cancel).and_then(|()| {
                        prepare_single_page_bytes(
                            idx,
                            &label,
                            raw,
                            None,
                            chapters_ref[idx].clone(),
                            options,
                            budget_ref,
                            spool,
                            &mut decode_buf,
                        )
                    });
                    drop(raw_permit);
                    match step {
                        Ok((batch, batch_pre)) => {
                            if is_cancelled(cancel) {
                                if let Ok(mut g) = rx_slot_ref.lock() {
                                    *g = None;
                                }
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
                            if let Ok(mut g) = rx_slot_ref.lock() {
                                *g = None;
                            }
                            break;
                        }
                    }
                }
            });
        }

        // Run the sequential archive decompressor on the calling thread while workers decode in parallel.
        let mut channel_closed_by_worker = false;
        let stream_res = stream.stream_pages_cancellable(
            cancel,
            Some(failed_ref),
            |page_idx, rel_path, bytes| {
                if failed_ref.load(AtomicOrdering::Relaxed) || is_cancelled(cancel) {
                    channel_closed_by_worker = true;
                    return Ok(());
                }
                let raw_permit = raw_budget.acquire(bytes.len().max(1));
                if failed_ref.load(AtomicOrdering::Relaxed) || is_cancelled(cancel) {
                    drop(raw_permit);
                    channel_closed_by_worker = true;
                    return Ok(());
                }
                if tx
                    .send((page_idx, PathBuf::from(rel_path), bytes, raw_permit))
                    .is_err()
                {
                    channel_closed_by_worker = true;
                }
                Ok(())
            },
        );
        drop(tx);
        match stream_res {
            Ok((_, comic_info_xml)) => Ok(comic_info_xml),
            Err(err) => {
                if !channel_closed_by_worker && !failed_ref.load(AtomicOrdering::Relaxed) {
                    failed_ref.store(true, AtomicOrdering::Relaxed);
                    if let Ok(mut g) = rx_slot_ref.lock() {
                        *g = None;
                    }
                }
                Err(err)
            }
        }
    });

    check_cancelled(cancel)?;
    if let Some(err) = first_error.into_inner().ok().flatten() {
        return Err(err);
    }
    let comic_info_xml = producer_res?;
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
    Ok((pages, precomputed, comic_info_xml))
}
