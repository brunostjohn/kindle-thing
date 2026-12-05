use crate::{
    engine::{
        dual_reading::{
            SwitchMapping, build_dual_reading_orders, build_reading_order_switch_map,
            dual_reading_order_feature_entry,
        },
        images::{
            DecodeBudget, MAX_INFLIGHT_DECODE_BYTES, MediaBlob, MediaSpool, PreparedPage,
            encode_opaque_jpeg_rgb, flatten_to_rgb, into_flatten_to_rgb,
        },
        ion::{IonValue, SID_NAME, SID_VERSION, SymbolTable},
        kfx::{
            EntityPayload, KfxContainer, KfxEntity, ValidationSummary, fragment_order,
            make_container_id,
        },
        panels::{DetectedPanel, PagePanelAnalysis, PanelRect, detect_panels_from_bytes},
    },
    settings::{ComicPanelMode, Settings},
};
use anyhow::{Context, Result, bail};
use image::{GenericImageView as _, RgbImage, imageops::FilterType};
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering as AtomicOrdering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

const SID_RAW_MEDIA: u32 = 417;
const SID_ENTITY_MAP: u32 = 419;
const THUMB_MAX_W: u32 = 160;
const THUMB_MAX_H: u32 = 240;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpreadSide {
    Single,
    Left,
    Right,
    Center,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComicTextPopup {
    pub ordinal: u32,
    pub source_rect: PanelRect,
    pub popup_rect: PanelRect,
    pub text: String,
    pub font_size_pt: u16,
    pub bg_argb: u32,
    pub fg_argb: u32,
}

#[derive(Clone, Debug, Default)]
pub struct ComicPageAnnotations {
    pub panels: Vec<DetectedPanel>,
    pub backdrop_argb: Option<u32>,
    pub backdrop_opacity_pct: Option<u8>,
    pub popups: Vec<ComicTextPopup>,
    pub spread_side: Option<SpreadSide>,
    /// Optional reflowable text for this fixed-layout page (enables Switchable Dual Reading Order `$701`/`$702`).
    pub reflow_text: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ComicExtraMetadata {
    pub language: Option<String>,
    pub publisher: Option<String>,
    pub description: Option<String>,
    pub issue_date: Option<String>,
    pub illustrator: Option<String>,
    pub title_pronunciation: Option<String>,
    pub author_pronunciation: Option<String>,
    pub series_name: Option<String>,
    pub series_position: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ComicKfxOptions {
    pub panel_mode: ComicPanelMode,
    pub facing_pages: bool,
    pub webtoon_scroll: bool,
    pub hdv_tiles: bool,
    pub hdv_tile_threshold: u32,
    pub hdv_tile_size: u32,
    pub hdv_tile_padding: u32,
    pub thumbnails: bool,
    pub auto_crop: bool,
    pub max_crop_pct: f64,
    pub auto_contrast: bool,
    pub conditional_orientation: bool,
    pub page_annotations: Vec<ComicPageAnnotations>,
    pub extra_metadata: ComicExtraMetadata,
}

impl Default for ComicKfxOptions {
    fn default() -> Self {
        Self {
            panel_mode: ComicPanelMode::VirtualPanels,
            facing_pages: true,
            webtoon_scroll: false,
            hdv_tiles: true,
            hdv_tile_threshold: 1920,
            hdv_tile_size: 1024,
            hdv_tile_padding: 4,
            thumbnails: true,
            auto_crop: false,
            max_crop_pct: 5.0,
            auto_contrast: false,
            conditional_orientation: true,
            page_annotations: Vec::new(),
            extra_metadata: ComicExtraMetadata::default(),
        }
    }
}

impl ComicKfxOptions {
    #[allow(dead_code)]
    pub fn from_settings(settings: &Settings, panel_mode: ComicPanelMode) -> Self {
        let facing = settings.facing_pages && !settings.webtoon_scroll;
        Self {
            panel_mode,
            facing_pages: facing,
            webtoon_scroll: settings.webtoon_scroll,
            hdv_tiles: settings.hdv_tiles,
            thumbnails: settings.thumbnails,
            auto_crop: settings.crop_margins,
            auto_contrast: settings.auto_contrast,
            conditional_orientation: facing,
            ..Default::default()
        }
    }

    /// Plain 1:1 fixed-layout comic options matching legacy single-page tests.
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn plain_single_pages() -> Self {
        Self {
            panel_mode: ComicPanelMode::Off,
            facing_pages: false,
            webtoon_scroll: false,
            hdv_tiles: false,
            thumbnails: false,
            auto_crop: false,
            auto_contrast: false,
            conditional_orientation: false,
            ..Default::default()
        }
    }
}

struct PageDerivedAssets {
    panels: Vec<DetectedPanel>,
    backdrop_argb: u32,
    backdrop_opacity_pct: u8,
    thumbnail_jpeg: Option<(MediaBlob, u32, u32)>,
    hdv_tiles: Option<HdvTiledPage>,
}

struct HdvTiledPage {
    tile_w: u32,
    tile_h: u32,
    padding: u32,
    rows: Vec<Vec<MediaBlob>>,
}

enum SectionPlan {
    Single {
        page_idx: usize,
        is_dps: bool,
    },
    /// Individual page participating in Kindle's dynamic 1-up portrait / 2-up landscape facing spreads
    /// (`$156: $438 facing_page`, `$140: $59 left | $61 right`). Each facing page owns its own
    /// `$260` section & `$259` storyline so portrait shows 1 page per turn while landscape pairs
    /// left+right sections automatically!
    FacingPage {
        page_idx: usize,
        is_left: bool,
    },
    /// Explicit blank facing spacer (`$156: $432 blank`) keeping spread alignment intact.
    BlankSpacer {
        ref_page_idx: usize,
        is_left: bool,
    },
}

fn build_section_plans(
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
                    is_dps: wide || explicit_dps,
                }
            })
            .collect();
    }

    let mut plans = Vec::with_capacity(pages.len() + 2);
    let mut i = 0usize;
    let first_slot_is_left = !rtl;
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

        // Check if explicit left/right placement requires a leading blank spacer ($432)
        if let Some(explicit) = side {
            let wants_left = explicit == SpreadSide::Left;
            if wants_left != first_slot_is_left {
                plans.push(SectionPlan::BlankSpacer {
                    ref_page_idx: i,
                    is_left: first_slot_is_left,
                });
                plans.push(SectionPlan::FacingPage {
                    page_idx: i,
                    is_left: wants_left,
                });
                i += 1;
                continue;
            }
        }

        // Pair consecutive portrait interior pages into left/right facing sections
        plans.push(SectionPlan::FacingPage {
            page_idx: i,
            is_left: first_slot_is_left,
        });
        if i + 1 < pages.len() {
            let next_side = annotations.get(i + 1).and_then(|a| a.spread_side);
            let next_wide = pages[i + 1].width * 10 > pages[i + 1].height * 11;
            if !next_wide
                && next_side != Some(SpreadSide::Center)
                && next_side != Some(SpreadSide::Single)
            {
                plans.push(SectionPlan::FacingPage {
                    page_idx: i + 1,
                    is_left: !first_slot_is_left,
                });
                i += 2;
                continue;
            }
        }

        // Trailing unpaired interior page gets an explicit blank facing partner ($432)
        plans.push(SectionPlan::BlankSpacer {
            ref_page_idx: i,
            is_left: !first_slot_is_left,
        });
        i += 1;
    }
    plans
}

fn generate_hdv_tiles(
    img: image::DynamicImage,
    tile_w: u32,
    tile_h: u32,
    padding: u32,
    spool: &Mutex<MediaSpool>,
) -> Option<HdvTiledPage> {
    let rgb = into_flatten_to_rgb(img);
    let (img_w, img_h) = rgb.dimensions();
    if img_w == 0 || img_h == 0 || tile_w == 0 || tile_h == 0 {
        return None;
    }
    let ncols = img_w.div_ceil(tile_w);
    let nrows = img_h.div_ceil(tile_h);
    if ncols <= 1 && nrows <= 1 {
        return None;
    }

    let src_raw = rgb.as_raw();
    let src_stride = (img_w as usize) * 3;
    let max_tile_bytes = ((tile_w + 2 * padding) as usize)
        .saturating_mul((tile_h + 2 * padding) as usize)
        .saturating_mul(3);
    let mut tile_scratch: Vec<u8> = Vec::with_capacity(max_tile_bytes);
    let mut rows = Vec::with_capacity(nrows as usize);

    for y in 0..nrows {
        let top_pad = if y == 0 { 0 } else { padding };
        let bottom_pad = (padding as i64).min(img_h as i64 - (tile_h as i64) * (y as i64 + 1));
        let mut row_blobs = Vec::with_capacity(ncols as usize);
        for x in 0..ncols {
            let left_pad = if x == 0 { 0 } else { padding };
            let right_pad = (padding as i64).min(img_w as i64 - (tile_w as i64) * (x as i64 + 1));

            // Exact match for Amazon KFX / kfxlib combine_image_tiles formula:
            // expected_w = tile_w + left_pad + right_pad
            // expected_h = tile_h + top_pad + bottom_pad
            let x0 = (x * tile_w).saturating_sub(left_pad);
            let y0 = (y * tile_h).saturating_sub(top_pad);
            let cw = ((tile_w as i64) + (left_pad as i64) + right_pad).max(1) as u32;
            let ch = ((tile_h as i64) + (top_pad as i64) + bottom_pad).max(1) as u32;
            let cw = cw.min(img_w.saturating_sub(x0));
            let ch = ch.min(img_h.saturating_sub(y0));

            let row_bytes = (cw as usize) * 3;
            tile_scratch.clear();
            tile_scratch.reserve(row_bytes * (ch as usize));
            let x0_bytes = (x0 as usize) * 3;
            for dy in 0..(ch as usize) {
                let src_off = ((y0 as usize) + dy) * src_stride + x0_bytes;
                tile_scratch.extend_from_slice(&src_raw[src_off..src_off + row_bytes]);
            }
            let sub = RgbImage::from_raw(cw, ch, std::mem::take(&mut tile_scratch))?;
            let encoded = encode_opaque_jpeg_rgb(&sub, 88).ok()?;
            tile_scratch = sub.into_raw();

            let blob = spool.lock().ok()?.store(encoded).ok()?;
            row_blobs.push(blob);
        }
        rows.push(row_blobs);
    }

    Some(HdvTiledPage {
        tile_w,
        tile_h,
        padding,
        rows,
    })
}

fn generate_page_thumbnail(
    img: &image::DynamicImage,
    spool: &Mutex<MediaSpool>,
) -> Option<(MediaBlob, u32, u32)> {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let rgb = if w > THUMB_MAX_W || h > THUMB_MAX_H {
        into_flatten_to_rgb(img.resize(THUMB_MAX_W, THUMB_MAX_H, FilterType::Triangle))
    } else if let Some(rgb_ref) = img.as_rgb8() {
        let (tw, th) = rgb_ref.dimensions();
        let bytes = encode_opaque_jpeg_rgb(rgb_ref, 75).ok()?;
        let blob = spool.lock().ok()?.store(bytes).ok()?;
        return Some((blob, tw, th));
    } else {
        flatten_to_rgb(img)
    };
    let (tw, th) = rgb.dimensions();
    let bytes = encode_opaque_jpeg_rgb(&rgb, 75).ok()?;
    let blob = spool.lock().ok()?.store(bytes).ok()?;
    Some((blob, tw, th))
}

fn feature_entry(ns: &str, name: &str, major: i128, minor: i128) -> IonValue {
    IonValue::Struct(vec![
        (586, IonValue::String(ns.into())),
        (492, IonValue::String(name.into())),
        (
            589,
            IonValue::Struct(vec![(
                SID_VERSION,
                IonValue::Struct(vec![
                    (587, IonValue::Int(major)),
                    (588, IonValue::Int(minor)),
                ]),
            )]),
        ),
    ])
}

/// Multi-core bounded-RAM preprocessing pass for Guided View panels, HDV tiles, and page thumbnails.
/// Decodes each page image AT MOST ONCE across worker threads under a shared `DecodeBudget`,
/// spools derived HDV tiles/thumbnails to disk once over threshold, and drops decoded buffers immediately.
fn derive_page_assets_parallel<F>(
    pages: &[PreparedPage],
    options: &ComicKfxOptions,
    rtl: bool,
    derived_spool: &Mutex<MediaSpool>,
    progress: &mut F,
) -> Vec<PageDerivedAssets>
where
    F: FnMut(&str, f32),
{
    let total = pages.len();
    let need_any_decode = total > 0
        && (options.panel_mode == ComicPanelMode::GuidedView
            || options.thumbnails
            || (options.hdv_tiles
                && pages.iter().enumerate().any(|(idx, p)| {
                    idx > 0
                        && (p.width > options.hdv_tile_threshold
                            || p.height > options.hdv_tile_threshold)
                })));

    if !need_any_decode {
        return (0..total)
            .map(|i| {
                let ann = options.page_annotations.get(i);
                PageDerivedAssets {
                    panels: ann.map(|a| a.panels.clone()).unwrap_or_default(),
                    backdrop_argb: ann.and_then(|a| a.backdrop_argb).unwrap_or(0xFF00_0000),
                    backdrop_opacity_pct: ann.and_then(|a| a.backdrop_opacity_pct).unwrap_or(90),
                    thumbnail_jpeg: None,
                    hdv_tiles: None,
                }
            })
            .collect();
    }

    let stage_label = if options.panel_mode == ComicPanelMode::GuidedView {
        "Detecting Guided View panels"
    } else if options.hdv_tiles
        && pages.iter().enumerate().any(|(idx, p)| {
            idx > 0
                && (p.width > options.hdv_tile_threshold || p.height > options.hdv_tile_threshold)
        })
    {
        "Generating HDV tiles & thumbnails"
    } else {
        "Generating page thumbnails"
    };

    progress(&format!("{stage_label} · page 1 of {total}"), 0.02);

    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(4)
        .min(total)
        .clamp(1, 8);

    let budget = DecodeBudget::new(MAX_INFLIGHT_DECODE_BYTES);
    let next_idx = AtomicUsize::new(0);
    let done_count = AtomicUsize::new(0);
    let slots: Vec<Mutex<Option<PageDerivedAssets>>> =
        (0..total).map(|_| Mutex::new(None)).collect();

    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let next_ref = &next_idx;
            let done_ref = &done_count;
            let slots_ref = &slots;
            let budget_ref = &budget;
            handles.push(scope.spawn(move || {
                let mut cached_spool_file: Option<(PathBuf, File)> = None;
                loop {
                    let i = next_ref.fetch_add(1, AtomicOrdering::Relaxed);
                    if i >= total {
                        break;
                    }
                    let page = &pages[i];
                    let ann = options.page_annotations.get(i);
                    let preset_panels = ann.map(|a| a.panels.clone()).unwrap_or_default();
                    let need_detect = options.panel_mode == ComicPanelMode::GuidedView
                        && preset_panels.is_empty();
                    let need_tile = options.hdv_tiles
                        && i > 0
                        && (page.width > options.hdv_tile_threshold
                            || page.height > options.hdv_tile_threshold);
                    let need_thumb = options.thumbnails;

                    let mut panels = preset_panels;
                    let mut backdrop_argb =
                        ann.and_then(|a| a.backdrop_argb).unwrap_or(0xFF00_0000);
                    let mut backdrop_opacity_pct =
                        ann.and_then(|a| a.backdrop_opacity_pct).unwrap_or(90);
                    let mut thumbnail_jpeg = None;
                    let mut hdv_tiles = None;

                    if need_detect || need_tile || need_thumb {
                        let est_bytes = (page.width as usize)
                            .saturating_mul(page.height as usize)
                            .saturating_mul(if need_tile { 6 } else { 4 });
                        let _permit = budget_ref.acquire(est_bytes);

                        if let Ok(bytes) = page.blob.read_bytes_with_cache(&mut cached_spool_file) {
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
                                if need_detect {
                                    let analysis =
                                        crate::engine::panels::detect_panels_from_image(&img, rtl);
                                    panels = analysis.panels;
                                    if ann.and_then(|a| a.backdrop_argb).is_none() {
                                        backdrop_argb = analysis.backdrop_argb;
                                        backdrop_opacity_pct = analysis.backdrop_opacity_pct;
                                    }
                                }
                                if need_thumb {
                                    thumbnail_jpeg = generate_page_thumbnail(&img, derived_spool);
                                }
                                if need_tile {
                                    hdv_tiles = generate_hdv_tiles(
                                        img,
                                        options.hdv_tile_size,
                                        options.hdv_tile_size,
                                        options.hdv_tile_padding,
                                        derived_spool,
                                    );
                                }
                            }
                        }
                    }

                    *slots_ref[i].lock().unwrap() = Some(PageDerivedAssets {
                        panels,
                        backdrop_argb,
                        backdrop_opacity_pct,
                        thumbnail_jpeg,
                        hdv_tiles,
                    });
                    done_ref.fetch_add(1, AtomicOrdering::Relaxed);
                }
            }));
        }

        // Poll atomic counter cleanly from the calling thread so UI receives smooth updates
        let mut last_reported = 0usize;
        let mut last_tick = Instant::now() - Duration::from_secs(1);
        loop {
            let done = done_count.load(AtomicOrdering::Relaxed);
            if done > last_reported
                && (done == total || last_tick.elapsed() >= Duration::from_millis(60))
            {
                let frac = 0.02 + 0.36 * (done as f32 / total as f32);
                progress(&format!("{stage_label} · page {done} of {total}"), frac);
                last_reported = done;
                last_tick = Instant::now();
            }
            if done >= total {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        for h in handles {
            let _ = h.join();
        }
    });

    slots
        .into_iter()
        .map(|m| {
            m.into_inner().unwrap().unwrap_or(PageDerivedAssets {
                panels: Vec::new(),
                backdrop_argb: 0xFF00_0000,
                backdrop_opacity_pct: 90,
                thumbnail_jpeg: None,
                hdv_tiles: None,
            })
        })
        .collect()
}

/// Complete next-generation fixed-layout KFX writer supporting ALL 9 comic/manga/webtoon
/// features plus Switchable Dual Reading Orders (`$701`/`$702`) for fixed-layout EPUBs.
#[allow(clippy::too_many_arguments)]
pub fn write_comic_kfx_with_options<F>(
    pages: &mut [PreparedPage],
    output: &Path,
    title: &str,
    author: &str,
    direction: &str,
    identity: &str,
    asin: Option<&str>,
    options: &ComicKfxOptions,
    mut progress: F,
) -> Result<ValidationSummary>
where
    F: FnMut(&str, f32),
{
    if pages.is_empty() {
        bail!("A comic needs at least one image.");
    }
    if direction != "rtl" && direction != "ltr" {
        bail!("Unknown reading direction.");
    }
    let rtl = direction == "rtl";
    let total_pages = pages.len();

    // Multi-core bounded-RAM preprocessing pass: Guided View panels, spooled HDV tiles, and thumbnails
    let derived_spool = Mutex::new(MediaSpool::new(output.with_extension("derived.spool")));
    let mut derived =
        derive_page_assets_parallel(pages, options, rtl, &derived_spool, &mut progress);
    if let Ok(mut guard) = derived_spool.lock() {
        guard.flush()?;
    }

    let id_uuid = Uuid::parse_str(identity).context("Invalid comic book identity")?;
    let synthetic_id = id_uuid.simple().to_string().to_uppercase();
    let real_asin = asin.and_then(crate::engine::metadata::normalize_asin);
    let (effective_id, cde_content_type) = match real_asin {
        Some(real) => (real, "EBOK"),
        None => (synthetic_id, "PDOC"),
    };
    let container_id = make_container_id(&format!("comic:{identity}"));

    let plans = build_section_plans(pages, &options.page_annotations, options.facing_pages, rtl);
    let has_facing_spread = plans
        .iter()
        .any(|p| matches!(p, SectionPlan::FacingPage { .. }));
    let has_dps = plans
        .iter()
        .any(|p| matches!(p, SectionPlan::Single { is_dps: true, .. }));
    let has_guided_view_panels = derived.iter().any(|d| !d.panels.is_empty());
    let has_text_popups = options
        .page_annotations
        .iter()
        .any(|a| !a.popups.is_empty());
    let has_hdv_tiles = derived.iter().any(|d| d.hdv_tiles.is_some());
    let has_hdv_overlapped_tiles = derived
        .iter()
        .any(|d| d.hdv_tiles.as_ref().is_some_and(|t| t.padding > 0));
    let has_hdv_dim = pages
        .iter()
        .any(|p| p.width > options.hdv_tile_threshold || p.height > options.hdv_tile_threshold);
    let has_thumbnails = derived.iter().any(|d| d.thumbnail_jpeg.is_some());
    let has_conditional_orientation = options.conditional_orientation && has_facing_spread;
    let has_dual_reading_order = options.page_annotations.iter().any(|a| {
        a.reflow_text
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty())
    });

    let mut symtab = SymbolTable::new();
    let nav_id = symtab.intern(&Uuid::new_v5(&id_uuid, b"nav").to_string());
    let has_chapters = pages.iter().any(|p| p.chapter.is_some());
    let toc_nav_id = has_chapters.then(|| symtab.intern("nav_toc"));
    let thumbs_nav_id = has_thumbnails.then(|| symtab.intern("nav_thumbnails"));
    let scrubbers_nav_id = has_thumbnails.then(|| symtab.intern("nav_scrubbers"));

    // Allocate symbols for each page resource
    let resource_ids: Vec<u32> = (0..total_pages)
        .map(|i| symtab.intern(&format!("e{i}")))
        .collect();
    let raw_ids: Vec<u32> = (0..total_pages)
        .map(|i| symtab.intern(&format!("resource/rsrc{i}")))
        .collect();
    let thumb_res_ids: Vec<Option<u32>> = (0..total_pages)
        .map(|i| {
            derived[i]
                .thumbnail_jpeg
                .as_ref()
                .map(|_| symtab.intern(&format!("e{i}_thumb")))
        })
        .collect();
    let thumb_raw_ids: Vec<Option<u32>> = (0..total_pages)
        .map(|i| {
            derived[i]
                .thumbnail_jpeg
                .as_ref()
                .map(|_| symtab.intern(&format!("resource/rsrc{i}_thumb.jpg")))
        })
        .collect();

    let mut entities: Vec<KfxEntity> = Vec::new();
    let mut fixed_section_sids: Vec<u32> = Vec::with_capacity(plans.len());
    let mut reflow_section_sids: Vec<u32> = Vec::new();
    let mut switch_mappings: Vec<SwitchMapping> = Vec::new();
    let mut fixed_section_records: Vec<(u32, Vec<(i64, i64)>)> = Vec::with_capacity(plans.len());
    let mut reflow_section_records: Vec<(u32, Vec<(i64, i64)>)> = Vec::new();
    let mut locations: Vec<IonValue> = Vec::with_capacity(plans.len());
    let mut contains: Vec<IonValue> = Vec::with_capacity(total_pages * 6);
    let mut dependencies: Vec<IonValue> = Vec::with_capacity(total_pages * 4);
    let mut page_first_eids: Vec<i64> = vec![1000; total_pages];
    let mut section_first_eids: Vec<(usize, i64)> = Vec::with_capacity(plans.len());
    let mut popup_strings: Vec<String> = Vec::new();
    let popup_content_sid =
        (has_text_popups || has_dual_reading_order).then(|| symtab.intern("content_1"));

    // Optional conditional orientation style definitions ($157)
    let landscape_spread_style_sid = if has_conditional_orientation {
        let sid = symtab.intern("s_spread_cond");
        let cond_style = IonValue::Struct(vec![
            (173, IonValue::Symbol(sid)),
            (
                172,
                IonValue::List(vec![
                    IonValue::Struct(vec![
                        (171, IonValue::SExp(vec![IonValue::Symbol(525)])), // isLandscape
                        (156, IonValue::Symbol(438)),                       // facing_page
                    ]),
                    IonValue::Struct(vec![
                        (171, IonValue::SExp(vec![IonValue::Symbol(526)])), // isPortrait
                        (156, IonValue::Symbol(326)),                       // scale_fit
                    ]),
                ]),
            ),
        ]);
        entities.push(KfxEntity {
            ftype: 157,
            fid: Some(sid),
            payload: EntityPayload::Ion(cond_style),
        });
        contains.push(IonValue::Symbol(sid));
        Some(sid)
    } else {
        None
    };

    let popup_text_style_sid = if has_text_popups || has_dual_reading_order {
        let sid = symtab.intern("s_popup_text");
        entities.push(KfxEntity {
            ftype: 157,
            fid: Some(sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (173, IonValue::Symbol(sid)),
                (
                    16,
                    IonValue::Struct(vec![
                        (307, IonValue::dec_int(1)),
                        (306, IonValue::Symbol(505)),
                    ]),
                ),
                (
                    42,
                    IonValue::Struct(vec![
                        (307, IonValue::dec_from_f64(1.2)),
                        (306, IonValue::Symbol(310)),
                    ]),
                ),
            ])),
        });
        contains.push(IonValue::Symbol(sid));
        Some(sid)
    } else {
        None
    };

    let mut next_eid: i64 = 1000;
    let mut alloc_eid = || {
        let e = next_eid;
        next_eid += 1;
        e
    };

    // Emit each page's $164 external_resource (+ optional HDV $417 tiles + optional $214 thumbnail)
    let mut last_pack_report = Instant::now() - Duration::from_secs(1);
    for (index, page) in pages.iter_mut().enumerate() {
        let w = page.width as i128;
        let h = page.height as i128;
        let resource = resource_ids[index];
        let raw_id = raw_ids[index];
        let format_sid = if page.format == "png" { 284 } else { 285 };
        let mime_str = if page.format == "png" {
            "image/png"
        } else {
            "image/jpg"
        };

        let mut res_fields = vec![
            (161, IonValue::Symbol(format_sid)),
            (162, IonValue::String(mime_str.into())),
            (422, IonValue::dec_int(w)),
            (423, IonValue::dec_int(h)),
            (175, IonValue::Symbol(resource)),
        ];

        // Optional thumbnail resource ($214: $164:: thumb_res_sid)
        let mut res_deps = Vec::new();
        if let (Some((thumb_blob, tw, th)), Some(t_res), Some(t_raw)) = (
            derived[index].thumbnail_jpeg.take(),
            thumb_res_ids[index],
            thumb_raw_ids[index],
        ) {
            let t_loc = format!("resource/rsrc{index}_thumb.jpg");
            entities.push(KfxEntity {
                ftype: 164,
                fid: Some(t_res),
                payload: EntityPayload::Ion(IonValue::Struct(vec![
                    (161, IonValue::Symbol(285)),
                    (162, IonValue::String("image/jpg".into())),
                    (165, IonValue::String(t_loc)),
                    (422, IonValue::dec_int(tw as i128)),
                    (423, IonValue::dec_int(th as i128)),
                    (175, IonValue::Symbol(t_res)),
                ])),
            });
            entities.push(KfxEntity {
                ftype: SID_RAW_MEDIA,
                fid: Some(t_raw),
                payload: EntityPayload::RawBlob(thumb_blob),
            });
            contains.push(IonValue::Symbol(t_res));
            contains.push(IonValue::Symbol(t_raw));
            dependencies.push(IonValue::Struct(vec![
                (155, IonValue::Symbol(t_res)),
                (254, IonValue::List(vec![IonValue::Symbol(t_raw)])),
            ]));
            res_fields.push((
                214,
                IonValue::Annotated(vec![164], Box::new(IonValue::Symbol(t_res))),
            ));
            res_deps.push(IonValue::Symbol(t_res));
        }

        // HDV Tiled Image ($636 yj.tiles, $637/$638 tile dims, $797 padding) OR monolithic $417
        if let Some(tiled) = derived[index].hdv_tiles.take() {
            let mut tile_rows_ion = Vec::with_capacity(tiled.rows.len());
            for (ty, row) in tiled.rows.into_iter().enumerate() {
                let mut row_ion = Vec::with_capacity(row.len());
                for (tx, tile_blob) in row.into_iter().enumerate() {
                    let loc = format!("resource/rsrc{index}-hd-tile-{tx}-{ty}");
                    let tile_sid = symtab.intern(&loc);
                    entities.push(KfxEntity {
                        ftype: SID_RAW_MEDIA,
                        fid: Some(tile_sid),
                        payload: EntityPayload::RawBlob(tile_blob),
                    });
                    contains.push(IonValue::Symbol(tile_sid));
                    res_deps.push(IonValue::Symbol(tile_sid));
                    row_ion.push(IonValue::String(loc));
                }
                tile_rows_ion.push(IonValue::List(row_ion));
            }
            res_fields.push((637, IonValue::Int(tiled.tile_w as i128)));
            res_fields.push((638, IonValue::Int(tiled.tile_h as i128)));
            if tiled.padding > 0 {
                res_fields.push((797, IonValue::Int(tiled.padding as i128)));
            }
            res_fields.push((636, IonValue::List(tile_rows_ion)));
            // Drop original page blob now that tiles are stored
            let _ = std::mem::take(&mut page.blob);
        } else {
            res_fields.push((165, IonValue::String(format!("resource/rsrc{index}"))));
            let image_blob = std::mem::take(&mut page.blob);
            if image_blob.is_empty() {
                bail!("A prepared page had no image data.");
            }
            entities.push(KfxEntity {
                ftype: SID_RAW_MEDIA,
                fid: Some(raw_id),
                payload: EntityPayload::RawBlob(image_blob),
            });
            contains.push(IonValue::Symbol(raw_id));
            res_deps.push(IonValue::Symbol(raw_id));
        }

        entities.push(KfxEntity {
            ftype: 164,
            fid: Some(resource),
            payload: EntityPayload::Ion(IonValue::Struct(res_fields)),
        });
        contains.push(IonValue::Symbol(resource));
        dependencies.push(IonValue::Struct(vec![
            (155, IonValue::Symbol(resource)),
            (254, IonValue::List(res_deps)),
        ]));

        let done = index + 1;
        if done == total_pages || last_pack_report.elapsed() >= Duration::from_millis(60) {
            progress(
                &format!("Building the comic · packing page {done} of {total_pages}"),
                0.40 + 0.30 * (done as f32 / total_pages as f32),
            );
            last_pack_report = Instant::now();
        }
    }

    // Build $260 sections & $259 storylines according to SectionPlan (single / DPS / facing pairs)
    for (sec_idx, plan) in plans.iter().enumerate() {
        let sec_sid = symtab.intern(&format!("c{sec_idx}"));
        let story_sid = symtab.intern(&format!("l{sec_idx}"));
        fixed_section_sids.push(sec_sid);

        let mut sec_eid_lens: Vec<(i64, i64)> = Vec::new();
        let mut sec_res_deps: Vec<IonValue> = Vec::new();
        let mut page_templates: Vec<IonValue> = Vec::new();
        let mut story_items: Vec<IonValue> = Vec::new();

        // Helper closure to build a single page's storyline box + Guided View panels + text popups
        let mut emit_page_story_box =
            |page_idx: usize,
             template_eid: i64,
             alloc_eid: &mut dyn FnMut() -> i64,
             sec_eid_lens: &mut Vec<(i64, i64)>,
             sec_res_deps: &mut Vec<IonValue>,
             story_items: &mut Vec<IonValue>| {
                let w = pages[page_idx].width as i128;
                let h = pages[page_idx].height as i128;
                let resource = resource_ids[page_idx];
                sec_res_deps.push(IonValue::Symbol(resource));
                page_first_eids[page_idx] = template_eid;

                let box_eid = alloc_eid();
                let img_eid = alloc_eid();
                sec_eid_lens.push((box_eid, 1));
                sec_eid_lens.push((img_eid, 1));

                let mut box_children = vec![IonValue::Struct(vec![
                    (155, IonValue::Int(img_eid as i128)),
                    (56, IonValue::Int(w)),
                    (57, IonValue::Int(h)),
                    (175, IonValue::Symbol(resource)),
                    (546, IonValue::Symbol(377)),
                    (159, IonValue::Symbol(271)),
                    (183, IonValue::Symbol(324)),
                ])];

                // Feature 3: True Guided View ($439 zoom_target + $426 activate + $429 backdrop_style)
                let page_panels = &derived[page_idx].panels;
                if !page_panels.is_empty() {
                    let bg_argb = derived[page_idx].backdrop_argb as i128;
                    let bg_opacity = (derived[page_idx].backdrop_opacity_pct as f64) / 100.0;
                    for panel in page_panels {
                        let act_eid = alloc_eid();
                        let target_eid = alloc_eid();
                        let inner_img_eid = alloc_eid();
                        sec_eid_lens.push((act_eid, 1));
                        sec_eid_lens.push((target_eid, 1));
                        sec_eid_lens.push((inner_img_eid, 1));

                        // Compute clean zoom factor fitting the panel into the full page viewport
                        let zoom_x = (w as f64) / (panel.rect.width.max(1) as f64);
                        let zoom_y = (h as f64) / (panel.rect.height.max(1) as f64);
                        let zoom = zoom_x.min(zoom_y).clamp(1.0, 2.5);
                        let zoomed_w = ((panel.rect.width as f64) * zoom).round() as i128;
                        let zoomed_h = ((panel.rect.height as f64) * zoom).round() as i128;
                        let scaled_page_w = ((w as f64) * zoom).round() as i128;
                        let scaled_page_h = ((h as f64) * zoom).round() as i128;
                        let crop_left = -(((panel.rect.x as f64) * zoom).round() as i128);
                        let crop_top = -(((panel.rect.y as f64) * zoom).round() as i128);

                        // 1) Activation trigger region over the base page
                        box_children.push(IonValue::Struct(vec![
                            (155, IonValue::Int(act_eid as i128)),
                            (159, IonValue::Symbol(270)),
                            (427, IonValue::Int(panel.ordinal as i128)),
                            (183, IonValue::Symbol(324)),
                            (58, IonValue::Int(panel.rect.y as i128)),
                            (59, IonValue::Int(panel.rect.x as i128)),
                            (56, IonValue::Int(panel.rect.width as i128)),
                            (57, IonValue::Int(panel.rect.height as i128)),
                            (
                                426,
                                IonValue::List(vec![IonValue::Struct(vec![
                                    (428, IonValue::Symbol(468)), // zoom_in
                                    (474, IonValue::Int(act_eid as i128)),
                                    (163, IonValue::Int(target_eid as i128)),
                                ])]),
                            ),
                        ]));

                        // 2) $439 zoom_target clipped zoomed viewport reusing the same $175 resource
                        box_children.push(IonValue::Struct(vec![
                            (155, IonValue::Int(target_eid as i128)),
                            (159, IonValue::Symbol(439)), // zoom_target
                            (427, IonValue::Int(panel.ordinal as i128)),
                            (183, IonValue::Symbol(324)),
                            (476, IonValue::Bool(true)), // clip
                            (56, IonValue::Int(zoomed_w)),
                            (57, IonValue::Int(zoomed_h)),
                            (
                                429,
                                IonValue::Annotated(
                                    vec![157],
                                    Box::new(IonValue::Struct(vec![
                                        (70, IonValue::Int(bg_argb)),
                                        (72, IonValue::dec_from_f64(bg_opacity)),
                                    ])),
                                ),
                            ),
                            (
                                146,
                                IonValue::List(vec![IonValue::Struct(vec![
                                    (155, IonValue::Int(inner_img_eid as i128)),
                                    (159, IonValue::Symbol(271)),
                                    (175, IonValue::Symbol(resource)),
                                    (183, IonValue::Symbol(324)),
                                    (58, IonValue::Int(crop_top)),
                                    (59, IonValue::Int(crop_left)),
                                    (56, IonValue::Int(scaled_page_w)),
                                    (57, IonValue::Int(scaled_page_h)),
                                ])]),
                            ),
                        ]));
                    }
                }

                // Feature 8: Interactive Text Popups ($440 popup)
                if let Some(ann) = options.page_annotations.get(page_idx)
                    && !ann.popups.is_empty()
                    && let (Some(c_sid), Some(st_sid)) = (popup_content_sid, popup_text_style_sid)
                {
                    for popup in &ann.popups {
                        let act_eid = alloc_eid();
                        let popup_eid = alloc_eid();
                        let text_eid = alloc_eid();
                        let str_idx = popup_strings.len() as i128;
                        let text_chars = popup.text.chars().count().max(1) as i64;
                        popup_strings.push(popup.text.clone());
                        sec_eid_lens.push((act_eid, 1));
                        sec_eid_lens.push((popup_eid, 1));
                        sec_eid_lens.push((text_eid, text_chars));

                        box_children.push(IonValue::Struct(vec![
                            (155, IonValue::Int(act_eid as i128)),
                            (159, IonValue::Symbol(270)),
                            (427, IonValue::Int(popup.ordinal as i128)),
                            (183, IonValue::Symbol(324)),
                            (58, IonValue::Int(popup.source_rect.y as i128)),
                            (59, IonValue::Int(popup.source_rect.x as i128)),
                            (56, IonValue::Int(popup.source_rect.width as i128)),
                            (57, IonValue::Int(popup.source_rect.height as i128)),
                            (
                                426,
                                IonValue::List(vec![IonValue::Struct(vec![
                                    (428, IonValue::Symbol(440)), // popup
                                    (474, IonValue::Int(act_eid as i128)),
                                    (163, IonValue::Int(popup_eid as i128)),
                                ])]),
                            ),
                        ]));

                        box_children.push(IonValue::Struct(vec![
                            (155, IonValue::Int(popup_eid as i128)),
                            (159, IonValue::Symbol(440)), // popup
                            (427, IonValue::Int(popup.ordinal as i128)),
                            (183, IonValue::Symbol(324)),
                            (58, IonValue::Int(popup.popup_rect.y as i128)),
                            (59, IonValue::Int(popup.popup_rect.x as i128)),
                            (56, IonValue::Int(popup.popup_rect.width as i128)),
                            (57, IonValue::Int(popup.popup_rect.height as i128)),
                            (
                                429,
                                IonValue::Annotated(
                                    vec![157],
                                    Box::new(IonValue::Struct(vec![
                                        (70, IonValue::Int(popup.bg_argb as i128)),
                                        (72, IonValue::dec_from_f64(0.95)),
                                        (19, IonValue::Int(popup.fg_argb as i128)),
                                    ])),
                                ),
                            ),
                            (
                                146,
                                IonValue::List(vec![IonValue::Struct(vec![
                                    (155, IonValue::Int(text_eid as i128)),
                                    (157, IonValue::Symbol(st_sid)),
                                    (159, IonValue::Symbol(269)),
                                    (
                                        145,
                                        IonValue::Struct(vec![
                                            (SID_NAME, IonValue::Symbol(c_sid)),
                                            (403, IonValue::Int(str_idx)),
                                        ]),
                                    ),
                                ])]),
                            ),
                        ]));
                    }
                }

                story_items.push(IonValue::Struct(vec![
                    (155, IonValue::Int(box_eid as i128)),
                    (56, IonValue::Int(w)),
                    (57, IonValue::Int(h)),
                    (546, IonValue::Symbol(377)),
                    (156, IonValue::Symbol(323)),
                    (159, IonValue::Symbol(270)),
                    (146, IonValue::List(box_children)),
                ]));
            };

        let append_template_hints = |fields: &mut Vec<(u32, IonValue)>, page_idx: usize| {
            // Feature 1: Virtual Panels ($434 virtual_panel: $441 enabled) when active or fallback
            let use_virtual = options.panel_mode == ComicPanelMode::VirtualPanels
                || (options.panel_mode == ComicPanelMode::GuidedView
                    && derived[page_idx].panels.is_empty());
            if use_virtual {
                fields.push((434, IonValue::Symbol(441)));
            }
            // Feature 4: Native vertical scroll
            if options.webtoon_scroll {
                fields.push((830, IonValue::Symbol(441)));
            }
            // Feature 7: Auto-crop & Auto-contrast hints
            if options.auto_crop {
                fields.push((435, IonValue::Symbol(441)));
                fields.push((645, IonValue::dec_from_f64(options.max_crop_pct)));
            }
            if options.auto_contrast {
                fields.push((668, IonValue::Symbol(441)));
            }
        };

        match *plan {
            SectionPlan::Single { page_idx, is_dps } => {
                let tpl_eid = alloc_eid();
                section_first_eids.push((page_idx, tpl_eid));
                sec_eid_lens.push((tpl_eid, 1));
                let w = pages[page_idx].width as i128;
                let h = pages[page_idx].height as i128;

                let mut tpl = vec![
                    (155, IonValue::Int(tpl_eid as i128)),
                    (176, IonValue::Symbol(story_sid)),
                    (66, IonValue::Int(w)),
                    (67, IonValue::Int(h)),
                    (156, IonValue::Symbol(if is_dps { 437 } else { 326 })), // page_spread vs scale_fit
                    (140, IonValue::Symbol(320)),
                    (159, IonValue::Symbol(270)),
                ];
                if is_dps {
                    tpl.push((656, IonValue::Bool(true))); // yj.enable_connected_dps
                    tpl.push((655, IonValue::Int(2))); // yj.connected_pagination
                }
                append_template_hints(&mut tpl, page_idx);
                page_templates.push(IonValue::Struct(tpl));

                emit_page_story_box(
                    page_idx,
                    tpl_eid,
                    &mut alloc_eid,
                    &mut sec_eid_lens,
                    &mut sec_res_deps,
                    &mut story_items,
                );
                locations.push(IonValue::Struct(vec![
                    (155, IonValue::Int(tpl_eid as i128)),
                    (143, IonValue::Int(0)),
                ]));
            }
            SectionPlan::FacingPage { page_idx, is_left } => {
                let tpl_eid = alloc_eid();
                section_first_eids.push((page_idx, tpl_eid));
                sec_eid_lens.push((tpl_eid, 1));
                let w = pages[page_idx].width as i128;
                let h = pages[page_idx].height as i128;
                let pos_sid = if is_left { 59 } else { 61 }; // left vs right

                let mut tpl = vec![
                    (155, IonValue::Int(tpl_eid as i128)),
                    (176, IonValue::Symbol(story_sid)),
                    (66, IonValue::Int(w)),
                    (67, IonValue::Int(h)),
                    (156, IonValue::Symbol(438)), // facing_page
                    (140, IonValue::Symbol(pos_sid)),
                    (159, IonValue::Symbol(270)),
                ];
                if let Some(cond_sid) = landscape_spread_style_sid {
                    tpl.push((157, IonValue::Symbol(cond_sid)));
                }
                append_template_hints(&mut tpl, page_idx);
                page_templates.push(IonValue::Struct(tpl));

                emit_page_story_box(
                    page_idx,
                    tpl_eid,
                    &mut alloc_eid,
                    &mut sec_eid_lens,
                    &mut sec_res_deps,
                    &mut story_items,
                );
                locations.push(IonValue::Struct(vec![
                    (155, IonValue::Int(tpl_eid as i128)),
                    (143, IonValue::Int(0)),
                ]));
            }
            SectionPlan::BlankSpacer {
                ref_page_idx,
                is_left,
            } => {
                let blank_eid = alloc_eid();
                sec_eid_lens.push((blank_eid, 1));
                let w = pages[ref_page_idx].width as i128;
                let h = pages[ref_page_idx].height as i128;
                let pos_sid = if is_left { 59 } else { 61 };
                page_templates.push(IonValue::Struct(vec![
                    (155, IonValue::Int(blank_eid as i128)),
                    (66, IonValue::Int(w)),
                    (67, IonValue::Int(h)),
                    (156, IonValue::Symbol(432)), // blank
                    (140, IonValue::Symbol(pos_sid)),
                    (159, IonValue::Symbol(270)),
                ]));
            }
        }

        // Emit $260 section & (for non-blank sections) $259 storyline
        entities.push(KfxEntity {
            ftype: 260,
            fid: Some(sec_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (174, IonValue::Symbol(sec_sid)),
                (141, IonValue::List(page_templates)),
            ])),
        });
        contains.push(IonValue::Symbol(sec_sid));
        if !story_items.is_empty() {
            entities.push(KfxEntity {
                ftype: 259,
                fid: Some(story_sid),
                payload: EntityPayload::Ion(IonValue::Struct(vec![
                    (176, IonValue::Symbol(story_sid)),
                    (146, IonValue::List(story_items)),
                ])),
            });
            contains.push(IonValue::Symbol(story_sid));
        }
        if !sec_res_deps.is_empty() {
            dependencies.push(IonValue::Struct(vec![
                (155, IonValue::Symbol(sec_sid)),
                (254, IonValue::List(sec_res_deps)),
            ]));
        }
        fixed_section_records.push((sec_sid, sec_eid_lens));
    }

    // Optional Switchable Dual Reading Order ($701/$702) reflowable text sections
    if has_dual_reading_order
        && let (Some(c_sid), Some(st_sid)) = (popup_content_sid, popup_text_style_sid)
    {
        for (page_idx, ann) in options.page_annotations.iter().enumerate() {
            let Some(ref text) = ann.reflow_text else {
                continue;
            };
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let r_sec_sid = symtab.intern(&format!("cr{page_idx}"));
            let r_story_sid = symtab.intern(&format!("lr{page_idx}"));
            let tpl_eid = alloc_eid();
            let txt_eid = alloc_eid();
            let str_idx = popup_strings.len() as i128;
            popup_strings.push(trimmed.to_owned());

            entities.push(KfxEntity {
                ftype: 260,
                fid: Some(r_sec_sid),
                payload: EntityPayload::Ion(IonValue::Struct(vec![
                    (174, IonValue::Symbol(r_sec_sid)),
                    (
                        141,
                        IonValue::List(vec![IonValue::Struct(vec![
                            (155, IonValue::Int(tpl_eid as i128)),
                            (176, IonValue::Symbol(r_story_sid)),
                            (159, IonValue::Symbol(269)),
                        ])]),
                    ),
                ])),
            });
            entities.push(KfxEntity {
                ftype: 259,
                fid: Some(r_story_sid),
                payload: EntityPayload::Ion(IonValue::Struct(vec![
                    (176, IonValue::Symbol(r_story_sid)),
                    (
                        146,
                        IonValue::List(vec![IonValue::Struct(vec![
                            (155, IonValue::Int(txt_eid as i128)),
                            (157, IonValue::Symbol(st_sid)),
                            (159, IonValue::Symbol(269)),
                            (
                                145,
                                IonValue::Struct(vec![
                                    (SID_NAME, IonValue::Symbol(c_sid)),
                                    (403, IonValue::Int(str_idx)),
                                ]),
                            ),
                        ])]),
                    ),
                ])),
            });
            reflow_section_sids.push(r_sec_sid);
            contains.push(IonValue::Symbol(r_sec_sid));
            contains.push(IonValue::Symbol(r_story_sid));

            let char_count = trimmed.chars().count().max(1) as i64;
            reflow_section_records.push((r_sec_sid, vec![(tpl_eid, 1), (txt_eid, char_count)]));

            if let Some(&fixed_eid) = page_first_eids.get(page_idx) {
                switch_mappings.push(SwitchMapping {
                    fixed_section_eid: fixed_eid,
                    reflow_section_eid: tpl_eid,
                });
            }
        }
    }

    // Build $264 position_map & $265 position_id_map in exact $169 reading order
    // (When dual reading order is active, $169 lists $351 reflow first, then $701 fixed.)
    let mut positions: Vec<IonValue> =
        Vec::with_capacity(reflow_section_records.len() + fixed_section_records.len());
    let mut offsets: Vec<IonValue> = Vec::with_capacity(total_pages * 6 + 1);
    let mut cur_pid: i64 = 0;
    for (sec_sid, eid_lens) in reflow_section_records
        .into_iter()
        .chain(fixed_section_records)
    {
        let mut eids = Vec::with_capacity(eid_lens.len());
        for (eid, pid_len) in eid_lens {
            eids.push(IonValue::Int(eid as i128));
            offsets.push(IonValue::Struct(vec![
                (184, IonValue::Int(cur_pid as i128)),
                (185, IonValue::Int(eid as i128)),
            ]));
            cur_pid += pid_len.max(1);
        }
        positions.push(IonValue::Struct(vec![
            (181, IonValue::List(eids)),
            (174, IonValue::Symbol(sec_sid)),
        ]));
    }
    offsets.push(IonValue::Struct(vec![
        (184, IonValue::Int(cur_pid as i128)),
        (185, IonValue::Int(0)),
    ]));

    // Emit $145 content fragment if any text popups or dual-reading text strings were collected
    let emitted_content_fragment = !popup_strings.is_empty();
    if let Some(c_sid) = popup_content_sid
        && emitted_content_fragment
    {
        entities.push(KfxEntity {
            ftype: 145,
            fid: Some(c_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (SID_NAME, IonValue::Symbol(c_sid)),
                (
                    146,
                    IonValue::List(popup_strings.into_iter().map(IonValue::String).collect()),
                ),
            ])),
        });
        contains.push(IonValue::Symbol(c_sid));
    }

    // Reading orders (single fixed vs switchable dual reading orders)
    let reading_order = if !reflow_section_sids.is_empty() {
        build_dual_reading_orders(&reflow_section_sids, &fixed_section_sids)
    } else {
        IonValue::List(vec![IonValue::Struct(vec![
            (178, IonValue::Symbol(351)),
            (
                170,
                IonValue::List(
                    fixed_section_sids
                        .iter()
                        .copied()
                        .map(IonValue::Symbol)
                        .collect(),
                ),
            ),
        ])])
    };

    // $585 content_features — emit ONLY features genuinely present in the book
    let mut features = vec![feature_entry(
        "com.amazon.yjconversion",
        "yj_non_pdf_fixed_layout",
        2,
        0,
    )];
    if has_guided_view_panels {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_publisher_panels",
            2,
            0,
        ));
    }
    if has_facing_spread {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_facing_page",
            1,
            0,
        ));
    }
    if has_dps {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_double_page_spread",
            1,
            0,
        ));
    }
    if options.webtoon_scroll {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_forced_continuous_scroll",
            1,
            0,
        ));
    }
    if has_hdv_overlapped_tiles {
        features.push(feature_entry("com.amazon.yjconversion", "yj_hdv", 2, 0));
    } else if has_hdv_tiles || (options.hdv_tiles && has_hdv_dim) {
        features.push(feature_entry("com.amazon.yjconversion", "yj_hdv", 1, 0));
    }
    if has_thumbnails {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_thumbnails_present",
            1,
            0,
        ));
    }
    if has_text_popups {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_has_text_popups",
            1,
            0,
        ));
    }
    if has_conditional_orientation {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj.conditional_structure",
            1,
            0,
        ));
    }
    if rtl {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_direction_rtl",
            1,
            0,
        ));
    }
    if !reflow_section_sids.is_empty() {
        features.push(dual_reading_order_feature_entry());
    }
    features.push(feature_entry("SDK.Marker", "CanonicalFormat", 1, 0));

    entities.push(KfxEntity {
        ftype: 585,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(590, IonValue::List(features))])),
    });

    // $490 book_metadata
    let kv =
        |k: &str, v: IonValue| IonValue::Struct(vec![(492, IonValue::String(k.into())), (307, v)]);
    let mut cap_entries = vec![kv("yj_fixed_layout", IonValue::Int(1))];
    if has_guided_view_panels {
        cap_entries.push(kv("yj_publisher_panels", IonValue::Int(1)));
    }
    if has_facing_spread {
        cap_entries.push(kv("yj_facing_page", IonValue::Int(1)));
    }
    if has_dps {
        cap_entries.push(kv("yj_double_page_spread", IonValue::Int(1)));
    }
    if options.webtoon_scroll {
        cap_entries.push(kv(
            "yj_forced_continuous_scroll",
            IonValue::String("vertical".into()),
        ));
        cap_entries.push(kv(
            "yj_default_navigation_mode",
            IonValue::String("swipe_and_scroll".into()),
        ));
    }
    if has_text_popups {
        cap_entries.push(kv("yj_has_text_popups", IonValue::Int(1)));
        cap_entries.push(kv("continuous_popup_progression", IonValue::Int(1)));
    }

    let language = options
        .extra_metadata
        .language
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("en-US");
    let mut title_entries = vec![
        kv("ASIN", IonValue::String(effective_id.clone())),
        kv("asset_id", IonValue::String(container_id.clone())),
        kv("book_id", IonValue::String(identity.into())),
        kv(
            "cde_content_type",
            IonValue::String(cde_content_type.into()),
        ),
        kv("content_id", IonValue::String(effective_id)),
        kv("cover_image", IonValue::String("e0".into())),
        kv("is_sample", IonValue::Bool(false)),
        kv("language", IonValue::String(language.into())),
        kv("override_kindle_font", IonValue::Bool(false)),
        kv("title", IonValue::String(title.into())),
    ];
    for name in author.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        title_entries.push(kv("author", IonValue::String(name.into())));
    }
    if let Some(ref pub_name) = options.extra_metadata.publisher
        && !pub_name.trim().is_empty()
    {
        title_entries.push(kv("publisher", IonValue::String(pub_name.trim().into())));
    }
    if let Some(ref desc) = options.extra_metadata.description
        && !desc.trim().is_empty()
    {
        title_entries.push(kv("description", IonValue::String(desc.trim().into())));
    }
    if let Some(ref date) = options.extra_metadata.issue_date
        && !date.trim().is_empty()
    {
        title_entries.push(kv("issue_date", IonValue::String(date.trim().into())));
    }
    if let Some(ref ill) = options.extra_metadata.illustrator
        && !ill.trim().is_empty()
    {
        title_entries.push(kv("illustrator", IonValue::String(ill.trim().into())));
    }
    if let Some(ref tp) = options.extra_metadata.title_pronunciation
        && !tp.trim().is_empty()
    {
        title_entries.push(kv(
            "title_pronunciation",
            IonValue::String(tp.trim().into()),
        ));
    }
    if let Some(ref ap) = options.extra_metadata.author_pronunciation
        && !ap.trim().is_empty()
    {
        title_entries.push(kv(
            "author_pronunciation",
            IonValue::String(ap.trim().into()),
        ));
    }
    if let Some(ref series) = options.extra_metadata.series_name
        && !series.trim().is_empty()
    {
        title_entries.push(kv("series_name", IonValue::String(series.trim().into())));
    }
    if let Some(ref pos) = options.extra_metadata.series_position
        && !pos.trim().is_empty()
    {
        title_entries.push(kv("series_position", IonValue::String(pos.trim().into())));
    }

    if !reflow_section_sids.is_empty() {
        title_entries.push(kv(
            "periodicals_generation_V2",
            IonValue::String("true".into()),
        ));
    }
    let mut ebook_entries = vec![kv("selection", IonValue::String("enabled".into()))];
    if options.webtoon_scroll {
        ebook_entries.push(kv(
            "book_orientation_lock",
            IonValue::String("portrait".into()),
        ));
    } else if has_facing_spread || has_dps {
        ebook_entries.push(kv("book_orientation_lock", IonValue::String("none".into())));
    }

    entities.push(KfxEntity {
        ftype: 490,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(
            491,
            IonValue::List(vec![
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_capability_metadata".into())),
                    (258, IonValue::List(cap_entries)),
                ]),
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_title_metadata".into())),
                    (258, IonValue::List(title_entries)),
                ]),
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_ebook_metadata".into())),
                    (258, IonValue::List(ebook_entries)),
                ]),
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_audit_metadata".into())),
                    (
                        258,
                        IonValue::List(vec![
                            kv("file_creator", IonValue::String("Kindle Thing".into())),
                            kv(
                                "creator_version",
                                IonValue::String(env!("CARGO_PKG_VERSION").into()),
                            ),
                        ]),
                    ),
                ]),
            ]),
        )])),
    });

    // $258 metadata
    entities.push(KfxEntity {
        ftype: 258,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(169, reading_order.clone())])),
    });

    // $538 document_data
    let dir_sid = if rtl { 375 } else { 376 };
    let mut doc_data_fields = vec![
        (16, IonValue::dec_int(16)),
        (560, IonValue::Symbol(557)),
        (8, IonValue::Int(next_eid as i128)), // max_id
        (192, IonValue::Symbol(dir_sid)),
        (581, IonValue::Symbol(441)), // pan_zoom: enabled
        (169, reading_order),
    ];
    if has_guided_view_panels {
        doc_data_fields.push((665, IonValue::Symbol(666))); // yj.comic_panel_view_mode: yj.guided_view
    }
    if options.webtoon_scroll {
        doc_data_fields.push((830, IonValue::Symbol(441))); // scrollable: enabled
    }
    if options.auto_crop {
        doc_data_fields.push((435, IonValue::Symbol(441)));
        doc_data_fields.push((645, IonValue::dec_from_f64(options.max_crop_pct)));
    }
    if options.auto_contrast {
        doc_data_fields.push((668, IonValue::Symbol(441)));
    }
    if !switch_mappings.is_empty() {
        doc_data_fields.push((702, build_reading_order_switch_map(&switch_mappings)));
    }
    entities.push(KfxEntity {
        ftype: 538,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(doc_data_fields)),
    });

    // $389 book_navigation (TOC + landmarks + thumbnails + scrubbers)
    let mut nav_containers = Vec::new();
    if let Some(toc_sid) = toc_nav_id {
        let toc_units: Vec<IonValue> = pages
            .iter()
            .enumerate()
            .filter_map(|(index, page)| {
                let label = page.chapter.as_ref()?;
                let eid = page_first_eids[index];
                Some(IonValue::Annotated(
                    vec![393],
                    Box::new(IonValue::Struct(vec![
                        (
                            241,
                            IonValue::Struct(vec![(244, IonValue::String(label.clone()))]),
                        ),
                        (
                            246,
                            IonValue::Struct(vec![
                                (155, IonValue::Int(eid as i128)),
                                (143, IonValue::Int(0)),
                            ]),
                        ),
                    ])),
                ))
            })
            .collect();
        if !toc_units.is_empty() {
            nav_containers.push(IonValue::Annotated(
                vec![391],
                Box::new(IonValue::Struct(vec![
                    (235, IonValue::Symbol(212)),
                    (239, IonValue::Symbol(toc_sid)),
                    (247, IonValue::List(toc_units)),
                ])),
            ));
        }
    }

    // Feature 6: Thumbnail Scrubber Bar ($214 thumbnails & $213 scrubbers)
    if let Some(th_nav_sid) = thumbs_nav_id {
        let thumb_units: Vec<IonValue> = (0..total_pages)
            .filter_map(|i| {
                let t_res = thumb_res_ids[i]?;
                let eid = page_first_eids[i];
                Some(IonValue::Annotated(
                    vec![393],
                    Box::new(IonValue::Struct(vec![
                        (
                            241,
                            IonValue::Struct(vec![(
                                244,
                                IonValue::String(format!("Page {}", i + 1)),
                            )]),
                        ),
                        (
                            246,
                            IonValue::Struct(vec![
                                (155, IonValue::Int(eid as i128)),
                                (143, IonValue::Int(0)),
                            ]),
                        ),
                        (175, IonValue::Symbol(t_res)),
                    ])),
                ))
            })
            .collect();
        if !thumb_units.is_empty() {
            nav_containers.push(IonValue::Annotated(
                vec![391],
                Box::new(IonValue::Struct(vec![
                    (235, IonValue::Symbol(214)), // thumbnails
                    (239, IonValue::Symbol(th_nav_sid)),
                    (247, IonValue::List(thumb_units)),
                ])),
            ));
        }
    }
    if let Some(sc_nav_sid) = scrubbers_nav_id {
        let scrubber_units: Vec<IonValue> = section_first_eids
            .iter()
            .enumerate()
            .map(|(sec_i, &(page_i, eid))| {
                let mut fields = vec![
                    (
                        241,
                        IonValue::Struct(vec![(244, IonValue::String(format!("{}", sec_i + 1)))]),
                    ),
                    (
                        246,
                        IonValue::Struct(vec![
                            (155, IonValue::Int(eid as i128)),
                            (143, IonValue::Int(0)),
                        ]),
                    ),
                ];
                if let Some(t_res) = thumb_res_ids[page_i] {
                    fields.push((175, IonValue::Symbol(t_res)));
                }
                IonValue::Annotated(vec![393], Box::new(IonValue::Struct(fields)))
            })
            .collect();
        if !scrubber_units.is_empty() {
            nav_containers.push(IonValue::Annotated(
                vec![391],
                Box::new(IonValue::Struct(vec![
                    (235, IonValue::Symbol(213)), // scrubbers
                    (239, IonValue::Symbol(sc_nav_sid)),
                    (247, IonValue::List(scrubber_units)),
                ])),
            ));
        }
    }

    // Landmarks ($236: cover_page + srl)
    let mut landmark_units = vec![IonValue::Annotated(
        vec![393],
        Box::new(IonValue::Struct(vec![
            (238, IonValue::Symbol(233)), // cover_page
            (
                241,
                IonValue::Struct(vec![(244, IonValue::String("cover-nav-unit".into()))]),
            ),
            (
                246,
                IonValue::Struct(vec![
                    (155, IonValue::Int(page_first_eids[0] as i128)),
                    (143, IonValue::Int(0)),
                ]),
            ),
        ])),
    )];
    let srl_eid = if total_pages > 1 {
        page_first_eids[1]
    } else {
        page_first_eids[0]
    };
    landmark_units.push(IonValue::Annotated(
        vec![393],
        Box::new(IonValue::Struct(vec![
            (238, IonValue::Symbol(396)), // srl
            (
                241,
                IonValue::Struct(vec![(244, IonValue::String("Start of Content".into()))]),
            ),
            (
                246,
                IonValue::Struct(vec![
                    (155, IonValue::Int(srl_eid as i128)),
                    (143, IonValue::Int(0)),
                ]),
            ),
        ])),
    ));
    nav_containers.push(IonValue::Annotated(
        vec![391],
        Box::new(IonValue::Struct(vec![
            (235, IonValue::Symbol(236)),
            (239, IonValue::Symbol(nav_id)),
            (247, IonValue::List(landmark_units)),
        ])),
    ));
    let mut book_nav_orders = vec![IonValue::Struct(vec![
        (178, IonValue::Symbol(351)),
        (392, IonValue::List(nav_containers)),
    ])];
    if !reflow_section_sids.is_empty() {
        book_nav_orders.push(IonValue::Struct(vec![
            (178, IonValue::Symbol(701)),
            (392, IonValue::List(Vec::new())),
        ]));
    }
    entities.push(KfxEntity {
        ftype: 389,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(book_nav_orders)),
    });

    // $264, $265, $550, $395, $419
    entities.push(KfxEntity {
        ftype: 264,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(positions)),
    });
    entities.push(KfxEntity {
        ftype: 265,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(offsets)),
    });
    entities.push(KfxEntity {
        ftype: 550,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(vec![IonValue::Struct(vec![(
            182,
            IonValue::List(locations),
        )])])),
    });
    entities.push(KfxEntity {
        ftype: 395,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(247, IonValue::List(Vec::new()))])),
    });
    entities.push(KfxEntity {
        ftype: SID_ENTITY_MAP,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![
            (
                252,
                IonValue::List(vec![IonValue::Struct(vec![
                    (155, IonValue::String(container_id.clone())),
                    (181, IonValue::List(contains)),
                ])]),
            ),
            (253, IonValue::List(dependencies)),
        ])),
    });

    entities.sort_by_key(|e| (fragment_order(e.ftype), e.fid.unwrap_or(0)));

    progress("Building the comic · streaming KFX to disk", 0.78);
    let format_capabilities = if emitted_content_fragment {
        IonValue::List(vec![IonValue::Struct(vec![
            (492, IonValue::String("kfxgen.textBlock".into())),
            (SID_VERSION, IonValue::Int(1)),
        ])])
    } else {
        IonValue::List(Vec::new())
    };
    let mut container = KfxContainer {
        container_id,
        creator_app: "Kindle Thing".into(),
        creator_version: env!("CARGO_PKG_VERSION").into(),
        symtab,
        format_capabilities,
        entities,
    };
    let (expected_len, payload_sha1) = container.write_to_file(output)?;
    if expected_len == 0 {
        bail!("The KFX encoder produced no output.");
    }
    progress("Building the comic · complete", 1.0);
    Ok(ValidationSummary {
        content_hash: payload_sha1,
        bytes: expected_len,
        pages: total_pages,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::images::MediaBlob;
    use image::{Rgb, RgbImage};
    use std::fs;

    fn make_page(w: u32, h: u32, draw_panels: bool, chapter: Option<&str>) -> PreparedPage {
        let mut img = RgbImage::from_pixel(w, h, Rgb([250, 250, 250]));
        if draw_panels {
            let rects = [
                (w / 16, h / 20, w * 7 / 16, h * 4 / 10),
                (w * 9 / 16, h / 20, w * 6 / 16, h * 4 / 10),
                (w / 16, h / 2, w * 14 / 16, h * 4 / 10),
            ];
            for (x0, y0, pw, ph) in rects {
                for y in y0..(y0 + ph).min(h) {
                    for x in x0..(x0 + pw).min(w) {
                        let edge = x < x0 + 4 || x + 4 >= x0 + pw || y < y0 + 4 || y + 4 >= y0 + ph;
                        img.put_pixel(
                            x,
                            y,
                            if edge {
                                Rgb([15, 15, 15])
                            } else {
                                Rgb([110, 125, 145])
                            },
                        );
                    }
                }
            }
        }
        let jpeg = encode_opaque_jpeg_rgb(&img, 85).unwrap();
        let len = jpeg.len() as u64;
        PreparedPage {
            blob: MediaBlob::Memory(jpeg),
            width: w,
            height: h,
            source_bytes: len,
            bytes: len,
            color: true,
            format: "jpg".into(),
            psnr: 45.0,
            chapter: chapter.map(str::to_owned),
        }
    }

    fn feature_names(container: &KfxContainer) -> Vec<String> {
        container
            .root_ion(585)
            .and_then(|f| f.field(590))
            .and_then(IonValue::as_list)
            .map(|list| {
                list.iter()
                    .filter_map(|e| e.field(492).and_then(IonValue::as_str).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn emits_virtual_panels_facing_spreads_thumbnails_autocrop_and_conditional_orientation() {
        let dir = std::env::temp_dir().join(format!("kindle-comic-vp-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let out = dir.join("manga.kfx");

        let mut pages = vec![
            make_page(600, 900, false, Some("Cover")),
            make_page(600, 900, false, Some("Chapter 1")),
            make_page(600, 900, false, None),
            make_page(1200, 900, false, None), // wide DPS
        ];
        let opts = ComicKfxOptions {
            panel_mode: ComicPanelMode::VirtualPanels,
            facing_pages: true,
            thumbnails: true,
            auto_crop: true,
            auto_contrast: true,
            conditional_orientation: true,
            extra_metadata: ComicExtraMetadata {
                publisher: Some("Shueisha".into()),
                description: Some("A manga test.".into()),
                ..Default::default()
            },
            ..Default::default()
        };

        let id = Uuid::new_v4().to_string();
        write_comic_kfx_with_options(
            &mut pages,
            &out,
            "Test Manga",
            "Author A",
            "rtl",
            &id,
            Some("B08TEST001"),
            &opts,
            |_, _| {},
        )
        .unwrap();

        let data = fs::read(&out).unwrap();
        let c = KfxContainer::deserialize(&data).unwrap();
        let feats = feature_names(&c);
        assert!(feats.contains(&"yj_non_pdf_fixed_layout".to_owned()));
        assert!(feats.contains(&"yj_facing_page".to_owned()));
        assert!(feats.contains(&"yj_double_page_spread".to_owned()));
        assert!(feats.contains(&"yj_thumbnails_present".to_owned()));
        assert!(feats.contains(&"yj.conditional_structure".to_owned()));
        assert!(feats.contains(&"yj_direction_rtl".to_owned()));
        assert!(!feats.contains(&"yj_publisher_panels".to_owned()));

        // Cover (c0), right facing (c1), left facing (c2), wide DPS (c3) => 4 sections
        let secs = c
            .root_ion(258)
            .and_then(|m| m.field(169))
            .and_then(IonValue::as_list)
            .unwrap()[0]
            .field(170)
            .and_then(IonValue::as_list)
            .unwrap();
        assert_eq!(secs.len(), 4);

        // Verify $434 virtual_panel: $441, $438 facing_page, right ($61) on c1 & left ($59) on c2
        let c1_sid = secs[1].as_symbol().unwrap();
        let c1 = c.entity_ion(260, c1_sid).unwrap();
        let tpls1 = c1.field(141).and_then(IonValue::as_list).unwrap();
        assert_eq!(tpls1.len(), 1);
        assert_eq!(tpls1[0].field(434).and_then(IonValue::as_symbol), Some(441));
        assert_eq!(tpls1[0].field(156).and_then(IonValue::as_symbol), Some(438));
        assert_eq!(tpls1[0].field(140).and_then(IonValue::as_symbol), Some(61));
        assert_eq!(tpls1[0].field(435).and_then(IonValue::as_symbol), Some(441));
        assert_eq!(tpls1[0].field(668).and_then(IonValue::as_symbol), Some(441));

        let c2_sid = secs[2].as_symbol().unwrap();
        let c2 = c.entity_ion(260, c2_sid).unwrap();
        let tpls2 = c2.field(141).and_then(IonValue::as_list).unwrap();
        assert_eq!(tpls2[0].field(156).and_then(IonValue::as_symbol), Some(438));
        assert_eq!(tpls2[0].field(140).and_then(IonValue::as_symbol), Some(59));

        // Verify $437 page_spread + connected DPS on c3
        let c3_sid = secs[3].as_symbol().unwrap();
        let c3 = c.entity_ion(260, c3_sid).unwrap();
        let dps_tpl = &c3.field(141).and_then(IonValue::as_list).unwrap()[0];
        assert_eq!(dps_tpl.field(156).and_then(IonValue::as_symbol), Some(437));
        assert_eq!(dps_tpl.field(655).and_then(IonValue::as_i64), Some(2));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn emits_guided_view_panels_hdv_tiles_text_popups_webtoon_scroll_and_dual_reading() {
        let dir = std::env::temp_dir().join(format!("kindle-comic-gv-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let out = dir.join("comic.kfx");

        let mut pages = vec![
            make_page(600, 900, false, None),
            make_page(2100, 1400, true, None), // triggers HDV tiling (>1920) + Guided View panels!
        ];
        let opts = ComicKfxOptions {
            panel_mode: ComicPanelMode::GuidedView,
            facing_pages: false,
            webtoon_scroll: true,
            hdv_tiles: true,
            hdv_tile_threshold: 1920,
            hdv_tile_size: 1024,
            hdv_tile_padding: 4,
            thumbnails: true,
            page_annotations: vec![
                ComicPageAnnotations {
                    reflow_text: Some("Cover page text".into()),
                    ..Default::default()
                },
                ComicPageAnnotations {
                    popups: vec![ComicTextPopup {
                        ordinal: 1,
                        source_rect: PanelRect {
                            x: 100,
                            y: 100,
                            width: 300,
                            height: 200,
                        },
                        popup_rect: PanelRect {
                            x: 80,
                            y: 80,
                            width: 420,
                            height: 260,
                        },
                        text: "Hello Kindle popup!".into(),
                        font_size_pt: 14,
                        bg_argb: 0xFFFF_FFFF,
                        fg_argb: 0xFF11_1111,
                    }],
                    reflow_text: Some("Page 2 speech bubble dialogue.".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let id = Uuid::new_v4().to_string();
        write_comic_kfx_with_options(
            &mut pages,
            &out,
            "Guided Comic",
            "Artist",
            "ltr",
            &id,
            None,
            &opts,
            |_, _| {},
        )
        .unwrap();

        let data = fs::read(&out).unwrap();
        let c = KfxContainer::deserialize(&data).unwrap();
        let feats = feature_names(&c);
        assert!(feats.contains(&"yj_publisher_panels".to_owned()));
        assert!(feats.contains(&"yj_hdv".to_owned()));
        assert!(feats.contains(&"yj_has_text_popups".to_owned()));
        assert!(feats.contains(&"yj_forced_continuous_scroll".to_owned()));
        assert!(feats.contains(&"multiple_reading_orders-switchable".to_owned()));

        // Verify Guided View mode ($665: $666) & switch map ($702) in $538
        let doc = c.root_ion(538).unwrap();
        assert_eq!(doc.field(665).and_then(IonValue::as_symbol), Some(666));
        assert_eq!(doc.field(830).and_then(IonValue::as_symbol), Some(441));
        assert!(doc.field(702).is_some());

        // Verify page 1 resource uses HDV tiles ($636, $637, $638, $797)
        let e1_sid = c.symtab.lookup("e1").unwrap();
        let e1 = c.entity_ion(164, e1_sid).unwrap();
        assert!(e1.field(636).is_some());
        assert_eq!(e1.field(637).and_then(IonValue::as_i64), Some(1024));
        assert_eq!(e1.field(797).and_then(IonValue::as_i64), Some(4));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn hdv_tiles_reconstruct_exact_pixels_and_odd_facing_emits_blank_spacer() {
        let dir = std::env::temp_dir().join(format!("kindle-comic-hdv-stitch-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let out = dir.join("hdv.kfx");

        // Create a 2200x1400 four-quadrant color image so every tile has distinct RGB
        let (orig_w, orig_h) = (2200u32, 1400u32);
        let mut img = RgbImage::new(orig_w, orig_h);
        for y in 0..orig_h {
            for x in 0..orig_w {
                let px = match (x >= orig_w / 2, y >= orig_h / 2) {
                    (false, false) => Rgb([210, 40, 40]), // top-left red
                    (true, false) => Rgb([40, 200, 50]),  // top-right green
                    (false, true) => Rgb([40, 60, 215]),  // bottom-left blue
                    (true, true) => Rgb([220, 200, 40]),  // bottom-right yellow
                };
                img.put_pixel(x, y, px);
            }
        }
        let jpg = encode_opaque_jpeg_rgb(&img, 95).unwrap();
        let bytes_len = jpg.len() as u64;
        let mut pages = vec![
            make_page(600, 900, false, Some("Cover")),
            PreparedPage {
                blob: MediaBlob::Memory(jpg),
                format: "jpg".into(),
                width: orig_w,
                height: orig_h,
                bytes: bytes_len,
                source_bytes: bytes_len,
                color: true,
                psnr: 0.0,
                chapter: None,
            },
            make_page(600, 900, false, None), // odd trailing portrait page => triggers $432 blank spacer!
        ];

        let opts = ComicKfxOptions {
            panel_mode: ComicPanelMode::VirtualPanels,
            facing_pages: true,
            hdv_tiles: true,
            hdv_tile_threshold: 1920,
            hdv_tile_size: 1024,
            hdv_tile_padding: 6,
            thumbnails: false,
            ..Default::default()
        };
        write_comic_kfx_with_options(
            &mut pages,
            &out,
            "HDV Stitch Test",
            "Tester",
            "rtl",
            &Uuid::new_v4().to_string(),
            None,
            &opts,
            |_, _| {},
        )
        .unwrap();

        let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
        // Verify trailing $432 blank spacer section exists for odd interior page
        let has_blank_spacer = c.entities.iter().any(|e| {
            e.ftype == 260
                && matches!(&e.payload, EntityPayload::Ion(v) if v
                    .field(141)
                    .and_then(IonValue::as_list)
                    .is_some_and(|tpls| tpls.iter().any(|t| t.field(156).and_then(IonValue::as_symbol) == Some(432))))
        });
        assert!(
            has_blank_spacer,
            "expected trailing $432 blank facing spacer"
        );

        // Reconstruct HDV tiled page (e1) using exact Kindle / kfxlib tile-overlap stitching
        let e1_sid = c.symtab.lookup("e1").unwrap();
        let e1 = c.entity_ion(164, e1_sid).unwrap();
        let pad = e1.field(797).and_then(IonValue::as_i64).unwrap() as u32;
        assert_eq!(pad, 6);
        let tile_rows = e1.field(636).and_then(IonValue::as_list).unwrap();
        let mut stitched = RgbImage::new(orig_w, orig_h);
        let mut dst_y = 0u32;
        for (row_idx, row_val) in tile_rows.iter().enumerate() {
            let cols = row_val.as_list().unwrap();
            let mut dst_x = 0u32;
            let mut row_adv_h = 0u32;
            for (col_idx, loc_val) in cols.iter().enumerate() {
                let loc = loc_val.as_str().unwrap();
                let raw_sid = c.symtab.lookup(loc).unwrap();
                let raw = c.entity_raw(SID_RAW_MEDIA, raw_sid).unwrap();
                let tile = image::load_from_memory(raw).unwrap().to_rgb8();
                let (tw, th) = tile.dimensions();
                let crop_l = if col_idx == 0 { 0 } else { pad };
                let crop_t = if row_idx == 0 { 0 } else { pad };
                let crop_r = if col_idx + 1 == cols.len() { 0 } else { pad };
                let crop_b = if row_idx + 1 == tile_rows.len() {
                    0
                } else {
                    pad
                };
                let use_w = tw - crop_l - crop_r;
                let use_h = th - crop_t - crop_b;
                for ty in 0..use_h {
                    for tx in 0..use_w {
                        stitched.put_pixel(
                            dst_x + tx,
                            dst_y + ty,
                            *tile.get_pixel(crop_l + tx, crop_t + ty),
                        );
                    }
                }
                dst_x += use_w;
                row_adv_h = use_h;
            }
            assert_eq!(dst_x, orig_w, "stitched row {row_idx} width mismatch");
            dst_y += row_adv_h;
        }
        assert_eq!(dst_y, orig_h, "stitched total height mismatch");

        // Verify all 4 quadrants survived overlap tiling with accurate colors
        let near = |a: Rgb<u8>, b: Rgb<u8>| {
            (a[0] as i32 - b[0] as i32).abs() <= 15
                && (a[1] as i32 - b[1] as i32).abs() <= 15
                && (a[2] as i32 - b[2] as i32).abs() <= 15
        };
        assert!(near(*stitched.get_pixel(100, 100), Rgb([210, 40, 40])));
        assert!(near(*stitched.get_pixel(2050, 100), Rgb([40, 200, 50])));
        assert!(near(*stitched.get_pixel(100, 1300), Rgb([40, 60, 215])));
        assert!(near(*stitched.get_pixel(2050, 1300), Rgb([220, 200, 40])));

        let _ = fs::remove_dir_all(dir);
    }
}
