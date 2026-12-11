use super::jpeg_inspect::into_flatten_to_rgb;
use super::page_decode::prepare_single_page_bytes;
use super::page_luma::prepare_decoded_luma_pages;
use super::page_rgb::{prepare_decoded_rgb_pages, prepare_single_page_rgb};
use super::spool::{DecodeBudget, DecodePermit, MediaSpool};
use super::types::{
    ImageOptions, PassthroughSourceRef, PrepareStats, PreparedPage, check_cancelled, is_cancelled,
};
use crate::spread_stitch::{
    analyze_spread_seam_luma, analyze_spread_seam_rgb, stitch_spread_halves_luma,
    stitch_spread_halves_rgb,
};
use crate::tiles::PrecomputedPageAssets;
use anyhow::{Context, Result, bail};
use image::{
    ColorType as ImgColorType, DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbImage,
    metadata::Orientation,
};
use kt_core::settings::SpreadMode;
use std::{
    io::Cursor,
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering as AtomicOrdering},
        mpsc,
    },
};

struct PendingStitchPage {
    idx: usize,
    label: PathBuf,
    img: DynamicImage,
    transformed: bool,
    source_bytes: u64,
    src_format: Option<ImageFormat>,
    orig_color: ImgColorType,
    original: Option<Vec<u8>>,
    passthrough_ref: Option<PassthroughSourceRef>,
    chapter: Option<String>,
    est_bytes: usize,
}

enum StitchWorkPayload {
    RawCover {
        idx: usize,
        label: PathBuf,
        original: Vec<u8>,
        passthrough_ref: Option<PassthroughSourceRef>,
        chapter: Option<String>,
    },
    RgbCover {
        idx: usize,
        label: PathBuf,
        rgb: RgbImage,
        chapter: Option<String>,
    },
    Single(PendingStitchPage),
    Stitched {
        first: PendingStitchPage,
        second: PendingStitchPage,
    },
}

struct StitchWorkItem<'b> {
    slot_id: usize,
    source_pages_consumed: usize,
    payload: StitchWorkPayload,
    _permit: DecodePermit<'b>,
}

fn process_stitch_item(
    payload: StitchWorkPayload,
    options: &ImageOptions,
    budget: &DecodeBudget,
    spool: Option<&Mutex<MediaSpool>>,
    decode_buf: &mut Vec<u8>,
) -> Result<(Vec<PreparedPage>, Vec<PrecomputedPageAssets>)> {
    match payload {
        StitchWorkPayload::RawCover {
            idx,
            label,
            original,
            passthrough_ref,
            chapter,
        } => prepare_single_page_bytes(
            idx,
            &label,
            original,
            passthrough_ref.as_ref(),
            chapter,
            options,
            budget,
            spool,
            decode_buf,
        ),
        StitchWorkPayload::RgbCover {
            idx,
            label,
            rgb,
            chapter,
        } => prepare_single_page_rgb(
            idx, &label, rgb, chapter, options, budget, spool, decode_buf,
        ),
        StitchWorkPayload::Single(page) => match page.img {
            DynamicImage::ImageLuma8(gray) if page.idx > 0 => prepare_decoded_luma_pages(
                page.idx,
                &page.label,
                gray,
                page.transformed,
                page.source_bytes,
                page.src_format,
                page.original,
                page.passthrough_ref.as_ref(),
                page.chapter,
                options,
                spool,
                decode_buf,
            ),
            other => {
                let rgb = into_flatten_to_rgb(other);
                prepare_decoded_rgb_pages(
                    page.idx,
                    &page.label,
                    rgb,
                    page.transformed,
                    Some(page.source_bytes),
                    page.src_format,
                    page.orig_color,
                    page.original,
                    page.passthrough_ref.as_ref(),
                    page.chapter,
                    options,
                    spool,
                    decode_buf,
                )
            }
        },
        StitchWorkPayload::Stitched { first, second } => {
            let rtl = options.direction.eq_ignore_ascii_case("rtl");
            let mut stitch_opts = options.clone();
            // Never immediately re-split a freshly auto-stitched double-page spread!
            stitch_opts.spread_mode = SpreadMode::Keep;
            let combined_src_bytes = first.source_bytes.saturating_add(second.source_bytes);
            let combined_chapter = first.chapter.or(second.chapter);
            match (first.img, second.img) {
                (DynamicImage::ImageLuma8(g1), DynamicImage::ImageLuma8(g2)) => {
                    let stitched = stitch_spread_halves_luma(&g1, &g2, rtl);
                    prepare_decoded_luma_pages(
                        first.idx,
                        &first.label,
                        stitched,
                        true,
                        combined_src_bytes,
                        None,
                        None,
                        None,
                        combined_chapter,
                        &stitch_opts,
                        spool,
                        decode_buf,
                    )
                }
                (img1, img2) => {
                    let r1 = into_flatten_to_rgb(img1);
                    let r2 = into_flatten_to_rgb(img2);
                    let stitched = stitch_spread_halves_rgb(&r1, &r2, rtl);
                    prepare_decoded_rgb_pages(
                        first.idx,
                        &first.label,
                        stitched,
                        true,
                        Some(combined_src_bytes),
                        None,
                        ImgColorType::Rgb8,
                        None,
                        None,
                        combined_chapter,
                        &stitch_opts,
                        spool,
                        decode_buf,
                    )
                }
            }
        }
    }
}

/// Sliding-window auto-stitching producer that performs lightweight sequential seam detection
/// (`<= 1` pending decoded page) and dispatches independent `Single` / `Stitched` work items to
/// a bounded parallel worker pool so upscaling (2×GPU+2×ANE), scan cleanup, PNG, and HDV tiling
/// utilize all CPU cores and accelerators concurrently while preserving deterministic page order.
pub(super) struct StitchEmitter<'tx, 'b> {
    next_slot: usize,
    pending: Option<PendingStitchPage>,
    tx: &'tx mpsc::SyncSender<StitchWorkItem<'b>>,
    inflight_budget: &'b DecodeBudget,
    failed: &'b AtomicBool,
    cancel: Option<&'b AtomicBool>,
    channel_closed: bool,
}

impl<'tx, 'b> StitchEmitter<'tx, 'b> {
    fn stopped(&self) -> bool {
        self.channel_closed
            || self.failed.load(AtomicOrdering::Relaxed)
            || is_cancelled(self.cancel)
    }

    fn dispatch(
        &mut self,
        payload: StitchWorkPayload,
        source_pages_consumed: usize,
        est_bytes: usize,
    ) {
        if self.stopped() {
            return;
        }
        let permit = self.inflight_budget.acquire(est_bytes.max(1));
        if self.stopped() {
            drop(permit);
            return;
        }
        let slot_id = self.next_slot;
        self.next_slot += 1;
        if self
            .tx
            .send(StitchWorkItem {
                slot_id,
                source_pages_consumed,
                payload,
                _permit: permit,
            })
            .is_err()
        {
            self.channel_closed = true;
        }
    }

    fn try_stitch_or_advance(
        &mut self,
        second: PendingStitchPage,
        is_chapter_boundary: bool,
        options: &ImageOptions,
    ) {
        let Some(first) = self.pending.take() else {
            self.pending = Some(second);
            return;
        };

        let rtl = options.direction.eq_ignore_ascii_case("rtl");
        let should_stitch = if is_chapter_boundary {
            false
        } else {
            match (&first.img, &second.img) {
                (DynamicImage::ImageLuma8(g1), DynamicImage::ImageLuma8(g2)) => {
                    analyze_spread_seam_luma(g1, g2, rtl).should_stitch
                }
                _ => {
                    let r1: std::borrow::Cow<'_, RgbImage> = match &first.img {
                        DynamicImage::ImageRgb8(r) => std::borrow::Cow::Borrowed(r),
                        other => std::borrow::Cow::Owned(other.to_rgb8()),
                    };
                    let r2: std::borrow::Cow<'_, RgbImage> = match &second.img {
                        DynamicImage::ImageRgb8(r) => std::borrow::Cow::Borrowed(r),
                        other => std::borrow::Cow::Owned(other.to_rgb8()),
                    };
                    analyze_spread_seam_rgb(&r1, &r2, rtl).should_stitch
                }
            }
        };

        if should_stitch {
            let est = first.est_bytes.saturating_add(second.est_bytes);
            self.dispatch(StitchWorkPayload::Stitched { first, second }, 2, est);
        } else {
            let est = first.est_bytes;
            self.dispatch(StitchWorkPayload::Single(first), 1, est);
            self.pending = Some(second);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_raw(
        &mut self,
        idx: usize,
        label: PathBuf,
        original: Vec<u8>,
        passthrough_ref: Option<PassthroughSourceRef>,
        chapter: Option<String>,
        is_chapter_boundary: bool,
        options: &ImageOptions,
    ) -> Result<()> {
        if self.stopped() {
            return Ok(());
        }
        // Page 0 is always the cover — never stitch it with page 1.
        if idx == 0 {
            let est = original.len().max(1);
            self.dispatch(
                StitchWorkPayload::RawCover {
                    idx,
                    label,
                    original,
                    passthrough_ref,
                    chapter,
                },
                1,
                est,
            );
            return Ok(());
        }

        let source_bytes = original.len() as u64;
        let reader = ImageReader::new(Cursor::new(&original))
            .with_guessed_format()
            .with_context(|| format!("Couldn't identify image format for {}", label.display()))?;
        let src_format = reader.format();
        let mut decoder = reader
            .into_decoder()
            .with_context(|| format!("Couldn't decode {}", label.display()))?;
        let (peek_w, peek_h) = decoder.dimensions();
        if peek_w == 0 || peek_h == 0 {
            bail!("Image has zero dimensions: {}", label.display());
        }
        let orig_color = decoder.color_type();
        let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
        let est_bytes = (peek_w as usize)
            .saturating_mul(peek_h as usize)
            .saturating_mul(if orig_color == ImgColorType::L8 { 3 } else { 6 });
        let mut decoded = DynamicImage::from_decoder(decoder)
            .with_context(|| format!("Couldn't load image pixels for {}", label.display()))?;
        if orientation != Orientation::NoTransforms {
            decoded.apply_orientation(orientation);
        }
        let cand = PendingStitchPage {
            idx,
            label,
            img: decoded,
            transformed: orientation != Orientation::NoTransforms,
            source_bytes,
            src_format,
            orig_color,
            original: Some(original),
            passthrough_ref,
            chapter,
            est_bytes,
        };
        self.try_stitch_or_advance(cand, is_chapter_boundary, options);
        Ok(())
    }

    pub(super) fn push_rgb(
        &mut self,
        idx: usize,
        label: PathBuf,
        rgb: RgbImage,
        chapter: Option<String>,
        is_chapter_boundary: bool,
        options: &ImageOptions,
    ) {
        if self.stopped() {
            return;
        }
        let (w, h) = rgb.dimensions();
        let est_bytes = (w as usize).saturating_mul(h as usize).saturating_mul(6);
        if idx == 0 {
            self.dispatch(
                StitchWorkPayload::RgbCover {
                    idx,
                    label,
                    rgb,
                    chapter,
                },
                1,
                est_bytes,
            );
            return;
        }
        let source_bytes = (w as u64).saturating_mul(h as u64).saturating_mul(3);
        let cand = PendingStitchPage {
            idx,
            label,
            img: DynamicImage::ImageRgb8(rgb),
            transformed: false,
            source_bytes,
            src_format: None,
            orig_color: ImgColorType::Rgb8,
            original: None,
            passthrough_ref: None,
            chapter,
            est_bytes,
        };
        self.try_stitch_or_advance(cand, is_chapter_boundary, options);
    }

    fn finish(&mut self) {
        if let Some(last) = self.pending.take() {
            let est = last.est_bytes;
            self.dispatch(StitchWorkPayload::Single(last), 1, est);
        }
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.stopped()
    }
}

/// Runs the auto-stitch producer on the calling thread while up to `workers` scoped threads
/// concurrently execute upscaling, scan cleanup, compression, and HDV tiling.
pub(super) fn run_parallel_auto_stitch<Prod, F, R>(
    total: usize,
    options: &ImageOptions,
    budget: &DecodeBudget,
    spool: Option<&Mutex<MediaSpool>>,
    cancel: Option<&AtomicBool>,
    progress: F,
    produce: Prod,
) -> Result<(Vec<PreparedPage>, Vec<PrecomputedPageAssets>, R)>
where
    Prod: FnOnce(&mut StitchEmitter<'_, '_>, &AtomicBool) -> Result<R>,
    F: FnMut(PrepareStats) + Send,
{
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 16)
        .min(total.max(1));
    let channel_cap = (workers * 2).clamp(2, 16);
    // Dedicated in-flight budget for queued/executing items (never held by the producer's 1-page
    // `pending` slot, so workers always drain permits and even giant spreads cannot deadlock).
    let inflight_limit =
        (workers.saturating_mul(48 * 1024 * 1024)).clamp(128 * 1024 * 1024, 768 * 1024 * 1024);
    let inflight_budget = DecodeBudget::new(inflight_limit);

    let failed = AtomicBool::new(false);
    let (tx, rx) = mpsc::sync_channel::<StitchWorkItem<'_>>(channel_cap);
    let rx_slot = Mutex::new(Some(rx));
    type SlotOutput = (Vec<PreparedPage>, Vec<PrecomputedPageAssets>);
    let results: Mutex<Vec<Option<SlotOutput>>> = Mutex::new(Vec::with_capacity(total));
    let first_error: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let tracker = Mutex::new((0usize, 0u64, 0u64, progress));

    let producer_out = std::thread::scope(|scope| -> Result<(usize, R)> {
        let rx_slot_ref = &rx_slot;
        let failed_ref = &failed;
        let results_ref = &results;
        let first_error_ref = &first_error;
        let tracker_ref = &tracker;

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
                    let Some(StitchWorkItem {
                        slot_id,
                        source_pages_consumed,
                        payload,
                        _permit,
                    }) = item
                    else {
                        break;
                    };
                    let step = check_cancelled(cancel).and_then(|()| {
                        process_stitch_item(payload, options, budget, spool, &mut decode_buf)
                    });
                    drop(_permit);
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
                                if slots.len() <= slot_id {
                                    slots.resize_with(slot_id + 1, || None);
                                }
                                slots[slot_id] = Some((batch, batch_pre));
                            }
                            if let Ok(mut guard) = tracker_ref.lock() {
                                guard.0 = guard.0.saturating_add(source_pages_consumed).min(total);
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

        let mut emitter = StitchEmitter {
            next_slot: 0,
            pending: None,
            tx: &tx,
            inflight_budget: &inflight_budget,
            failed: &failed,
            cancel,
            channel_closed: false,
        };
        let res = produce(&mut emitter, &failed);
        let slot_count = match &res {
            Ok(_) => {
                if !emitter.is_stopped() {
                    emitter.finish();
                }
                emitter.next_slot
            }
            Err(_) => {
                if !emitter.channel_closed && !failed.load(AtomicOrdering::Relaxed) {
                    failed.store(true, AtomicOrdering::Relaxed);
                    if let Ok(mut g) = rx_slot.lock() {
                        *g = None;
                    }
                }
                emitter.next_slot
            }
        };
        drop(tx);
        res.map(|r| (slot_count, r))
    });

    check_cancelled(cancel)?;
    if let Some(err) = first_error.into_inner().ok().flatten() {
        return Err(err);
    }
    let (slot_count, extra) = producer_out?;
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
    for slot in slots.into_iter().take(slot_count) {
        let (batch, batch_pre) =
            slot.ok_or_else(|| anyhow::anyhow!("A page failed to prepare."))?;
        pages.extend(batch);
        precomputed.extend(batch_pre);
    }
    Ok((pages, precomputed, extra))
}
