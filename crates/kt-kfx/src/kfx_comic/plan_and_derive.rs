use super::{ComicKfxOptions, ComicPageAnnotations, PageDerivedAssets, SectionPlan, SpreadSide};
use anyhow::{Result, bail};
use kt_core::{
    progress::{DEFAULT_PROGRESS_INTERVAL, ParallelProgress},
    settings::ComicPanelMode,
};
use kt_media::{
    images::{
        DecodeBudget, MAX_INFLIGHT_DECODE_BYTES, MediaSpool, PreparedPage, check_cancelled,
        is_cancelled,
    },
    panels::{PagePanelAnalysis, detect_panels_from_bytes, detect_panels_from_image},
    tiles::{PrecomputedPageAssets, generate_hdv_tiles, generate_page_thumbnail},
};
use std::{
    fs::File,
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering},
    },
};

pub(super) fn build_section_plans(
    pages: &[PreparedPage],
    annotations: &[ComicPageAnnotations],
    facing_pages: bool,
    rtl: bool,
) -> Vec<SectionPlan> {
    if !facing_pages || pages.len() < 2 {
        return (0..pages.len())
            .map(|i| {
                let wide = pages[i].width * 10 > pages[i].height * 11;
                let explicit_dps = annotations
                    .get(i)
                    .and_then(|a| a.spread_side)
                    .is_some_and(|s| s == SpreadSide::Center);
                SectionPlan::Single {
                    page_idx: i,
                    is_dps: i > 0 && (wide || explicit_dps),
                }
            })
            .collect();
    }

    let mut plans = Vec::with_capacity(pages.len());
    let mut i = 0usize;
    let first_expected = if rtl {
        SpreadSide::Right
    } else {
        SpreadSide::Left
    };
    let second_expected = if rtl {
        SpreadSide::Left
    } else {
        SpreadSide::Right
    };
    while i < pages.len() {
        let side = annotations.get(i).and_then(|a| a.spread_side);
        let wide = pages[i].width * 10 > pages[i].height * 11;
        // Cover (page 0) or wide double-page spreads stay standalone sections
        if i == 0 || wide || side == Some(SpreadSide::Center) || side == Some(SpreadSide::Single) {
            plans.push(SectionPlan::Single {
                page_idx: i,
                is_dps: i > 0 && (wide || side == Some(SpreadSide::Center)),
            });
            i += 1;
            continue;
        }

        // Pair consecutive portrait interior pages into a true 2-child `$438 facing_page` section
        // (respecting explicit EPUB spread sides when present).
        if i + 1 < pages.len() {
            let next_side = annotations.get(i + 1).and_then(|a| a.spread_side);
            let next_wide = pages[i + 1].width * 10 > pages[i + 1].height * 11;
            let side_allows_first = side.is_none() || side == Some(first_expected);
            let next_allows_second = next_side.is_none() || next_side == Some(second_expected);
            if !next_wide
                && next_side != Some(SpreadSide::Center)
                && next_side != Some(SpreadSide::Single)
                && side_allows_first
                && next_allows_second
            {
                plans.push(SectionPlan::FacingPair {
                    first_idx: i,
                    second_idx: i + 1,
                });
                i += 2;
                continue;
            }
        }

        // Unpaired trailing, pre-DPS, or lone explicit-side portrait page stays a clean standalone
        // centered `scale_fit` page (never inserts empty blank pages in portrait mode).
        plans.push(SectionPlan::Single {
            page_idx: i,
            is_dps: false,
        });
        i += 1;
    }
    plans
}

/// Multi-core bounded-RAM preprocessing pass for Guided View panels, HDV tiles, and page thumbnails.
/// Skips decoding any page whose requested assets were already precomputed during Stage 1, and
/// skips spawning the Stage 2 worker pool completely when every page is already satisfied.
pub(super) fn derive_page_assets_parallel<F>(
    pages: &[PreparedPage],
    options: &ComicKfxOptions,
    rtl: bool,
    precomputed: Option<&mut [PrecomputedPageAssets]>,
    derived_spool: &Mutex<MediaSpool>,
    cancel: Option<&AtomicBool>,
    progress: &mut F,
) -> Result<(Vec<PageDerivedAssets>, bool)>
where
    F: FnMut(&str, f32),
{
    check_cancelled(cancel)?;
    let total = pages.len();
    let mut pre_vec: Vec<PrecomputedPageAssets> = match precomputed {
        Some(slice) => (0..total)
            .map(|i| slice.get_mut(i).map(std::mem::take).unwrap_or_default())
            .collect(),
        None => (0..total)
            .map(|_| PrecomputedPageAssets::default())
            .collect(),
    };

    let page_needs_decode = |i: usize, pre: &PrecomputedPageAssets| -> (bool, bool, bool) {
        let page = &pages[i];
        let ann = options.page_annotations.get(i);
        let has_preset_panels = ann.is_some_and(|a| !a.panels.is_empty());
        let need_detect = options.panel_mode == ComicPanelMode::GuidedView
            && !has_preset_panels
            && pre.panels.is_none();
        let tile_edge = options.hdv_tile_size.max(256);
        let need_tile = options.hdv_tiles
            && (page.width > options.hdv_tile_threshold
                || page.height > options.hdv_tile_threshold)
            && (page.width.div_ceil(tile_edge) > 1 || page.height.div_ceil(tile_edge) > 1)
            && pre.hdv_tiles.is_none();
        let need_thumb = options.thumbnails && pre.thumbnail_jpeg.is_none();
        (need_detect, need_thumb, need_tile)
    };

    let mut any_need_decode = false;
    let mut any_need_detect = false;
    let mut any_need_tile = false;
    for (i, pre) in pre_vec.iter().enumerate() {
        let (nd, nth, ntl) = page_needs_decode(i, pre);
        if nd || nth || ntl {
            any_need_decode = true;
            any_need_detect |= nd;
            any_need_tile |= ntl;
        }
    }

    if !any_need_decode {
        let assembled = (0..total)
            .map(|i| {
                let ann = options.page_annotations.get(i);
                let mut pre = std::mem::take(&mut pre_vec[i]);
                let preset_panels = ann.map(|a| a.panels.clone()).unwrap_or_default();
                let mut backdrop_argb = ann.and_then(|a| a.backdrop_argb).unwrap_or(0xFF00_0000);
                let mut backdrop_opacity_pct =
                    ann.and_then(|a| a.backdrop_opacity_pct).unwrap_or(90);
                let panels = if !preset_panels.is_empty() {
                    preset_panels
                } else if options.panel_mode == ComicPanelMode::GuidedView
                    && let Some(analysis) = pre.panels.take()
                {
                    if ann.and_then(|a| a.backdrop_argb).is_none() {
                        backdrop_argb = analysis.backdrop_argb;
                        backdrop_opacity_pct = analysis.backdrop_opacity_pct;
                    }
                    analysis.panels
                } else {
                    Vec::new()
                };
                let thumbnail_jpeg = if options.thumbnails {
                    pre.thumbnail_jpeg.take()
                } else {
                    None
                };
                let hdv_tiles = if options.hdv_tiles {
                    pre.hdv_tiles.take()
                } else {
                    None
                };
                PageDerivedAssets {
                    panels,
                    backdrop_argb,
                    backdrop_opacity_pct,
                    thumbnail_jpeg,
                    hdv_tiles,
                }
            })
            .collect();
        return Ok((assembled, false));
    }

    let stage_label = if any_need_detect {
        "Detecting Guided View panels"
    } else if any_need_tile {
        "Generating HDV tiles & thumbnails"
    } else {
        "Generating page thumbnails"
    };

    progress(&format!("{stage_label} · page 1 of {total}"), 0.02);

    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(4)
        .clamp(1, 16)
        .min(total);

    let budget = DecodeBudget::new(MAX_INFLIGHT_DECODE_BYTES);
    let next_idx = AtomicUsize::new(0);
    let parallel_progress = ParallelProgress::new(total, workers);
    let pre_slots: Vec<Mutex<PrecomputedPageAssets>> =
        pre_vec.into_iter().map(Mutex::new).collect();
    let slots: Vec<Mutex<Option<PageDerivedAssets>>> =
        (0..total).map(|_| Mutex::new(None)).collect();

    let mut worker_panicked = false;
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let next_ref = &next_idx;
            let prog_ref = &parallel_progress;
            let pre_slots_ref = &pre_slots;
            let slots_ref = &slots;
            let budget_ref = &budget;
            handles.push(scope.spawn(move || {
                let _worker_guard = prog_ref.worker_guard();
                let mut cached_spool_file: Option<(PathBuf, File)> = None;
                loop {
                    if is_cancelled(cancel) {
                        break;
                    }
                    let i = next_ref.fetch_add(1, AtomicOrdering::Relaxed);
                    if i >= total {
                        break;
                    }
                    let page = &pages[i];
                    let ann = options.page_annotations.get(i);
                    let mut pre = pre_slots_ref[i]
                        .lock()
                        .map(|mut g| std::mem::take(&mut *g))
                        .unwrap_or_default();
                    let preset_panels = ann.map(|a| a.panels.clone()).unwrap_or_default();

                    let mut backdrop_argb =
                        ann.and_then(|a| a.backdrop_argb).unwrap_or(0xFF00_0000);
                    let mut backdrop_opacity_pct =
                        ann.and_then(|a| a.backdrop_opacity_pct).unwrap_or(90);
                    let has_precomputed_panels = pre.panels.is_some();
                    let mut panels = if !preset_panels.is_empty() {
                        preset_panels
                    } else if options.panel_mode == ComicPanelMode::GuidedView
                        && let Some(analysis) = pre.panels.take()
                    {
                        if ann.and_then(|a| a.backdrop_argb).is_none() {
                            backdrop_argb = analysis.backdrop_argb;
                            backdrop_opacity_pct = analysis.backdrop_opacity_pct;
                        }
                        analysis.panels
                    } else {
                        Vec::new()
                    };
                    let mut thumbnail_jpeg = if options.thumbnails {
                        pre.thumbnail_jpeg.take()
                    } else {
                        None
                    };
                    let mut hdv_tiles = if options.hdv_tiles {
                        pre.hdv_tiles.take()
                    } else {
                        None
                    };

                    let need_detect = options.panel_mode == ComicPanelMode::GuidedView
                        && !has_precomputed_panels
                        && ann.is_none_or(|a| a.panels.is_empty());
                    let tile_edge = options.hdv_tile_size.max(256);
                    let need_tile = options.hdv_tiles
                        && hdv_tiles.is_none()
                        && (page.width > options.hdv_tile_threshold
                            || page.height > options.hdv_tile_threshold)
                        && (page.width.div_ceil(tile_edge) > 1
                            || page.height.div_ceil(tile_edge) > 1);
                    let need_thumb = options.thumbnails && thumbnail_jpeg.is_none();

                    if (need_detect || need_tile || need_thumb) && !is_cancelled(cancel) {
                        let est_bytes = (page.width as usize)
                            .saturating_mul(page.height as usize)
                            .saturating_mul(if need_tile { 6 } else { 4 });
                        let _permit = budget_ref.acquire(est_bytes);

                        if !is_cancelled(cancel)
                            && let Ok(bytes) = page.blob.read_cow_with_cache(&mut cached_spool_file)
                        {
                            if need_detect && !need_tile && !need_thumb {
                                if let Some(PagePanelAnalysis {
                                    panels: det,
                                    backdrop_argb: bg,
                                    backdrop_opacity_pct: op,
                                    ..
                                }) = detect_panels_from_bytes(&bytes, rtl)
                                {
                                    panels = det;
                                    if ann.and_then(|a| a.backdrop_argb).is_none() {
                                        backdrop_argb = bg;
                                        backdrop_opacity_pct = op;
                                    }
                                }
                            } else if let Ok(img) = image::load_from_memory(&bytes) {
                                drop(bytes);
                                if need_detect && !is_cancelled(cancel) {
                                    let analysis = detect_panels_from_image(&img, rtl);
                                    panels = analysis.panels;
                                    if ann.and_then(|a| a.backdrop_argb).is_none() {
                                        backdrop_argb = analysis.backdrop_argb;
                                        backdrop_opacity_pct = analysis.backdrop_opacity_pct;
                                    }
                                }
                                if need_thumb && !is_cancelled(cancel) {
                                    thumbnail_jpeg =
                                        generate_page_thumbnail(&img, Some(derived_spool));
                                }
                                if need_tile && !is_cancelled(cancel) {
                                    hdv_tiles = generate_hdv_tiles(
                                        img,
                                        tile_edge,
                                        tile_edge,
                                        options.hdv_tile_padding,
                                        Some(derived_spool),
                                    );
                                }
                            }
                        }
                    }

                    if let Ok(mut slot) = slots_ref[i].lock() {
                        *slot = Some(PageDerivedAssets {
                            panels,
                            backdrop_argb,
                            backdrop_opacity_pct,
                            thumbnail_jpeg,
                            hdv_tiles,
                        });
                    }
                    prog_ref.inc();
                }
            }));
        }

        parallel_progress.wait_and_report(cancel, DEFAULT_PROGRESS_INTERVAL, |done, tot| {
            let frac = 0.02 + 0.36 * (done as f32 / tot as f32);
            progress(&format!("{stage_label} · page {done} of {tot}"), frac);
        });

        for h in handles {
            if h.join().is_err() {
                worker_panicked = true;
            }
        }
    });

    check_cancelled(cancel)?;
    if worker_panicked {
        bail!("A background comic preprocessing worker panicked unexpectedly.");
    }

    let derived = slots
        .into_iter()
        .map(|m| {
            m.into_inner().ok().flatten().unwrap_or(PageDerivedAssets {
                panels: Vec::new(),
                backdrop_argb: 0xFF00_0000,
                backdrop_opacity_pct: 90,
                thumbnail_jpeg: None,
                hdv_tiles: None,
            })
        })
        .collect();
    Ok((derived, true))
}
