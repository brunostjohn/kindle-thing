use super::{
    ComicPreviewOutput, ComicPreviewRequest, PDF_PREVIEW_TARGET_MAX_EDGE,
    cache::{
        CachedFilteredPage, PreviewFilterKey, load_comic_page_rgb, lookup_filtered_cache,
        store_filtered_page, update_cached_panels,
    },
    overlay::{apply_preview_auto_contrast, draw_panel_overlays, virtual_quadrants},
};
use anyhow::{Result, bail};
use image::{DynamicImage, RgbImage};
use kt_core::settings::{ComicPanelMode, ComicSharpen};
use kt_media::{
    filters::{
        apply_gamma_rgb, clean_comic_scan_rgb, crop_page_margins, erase_rainbow_rgb,
        resize_rgb_fast, sharpen_rgb,
    },
    images::{
        dither_1bit_atkinson_rgb_in_place, encode_opaque_jpeg_rgb, has_highlights_for_scan_cleanup,
        is_bw_page_for_model, is_suitable_for_1bit_bw_rgb, target_dimensions_for_model,
    },
    panels::{PanelRect, detect_panels_from_image},
    spread_stitch::{analyze_spread_seam_rgb, stitch_spread_halves_rgb},
};
use pic_scale::ResamplingFunction;
use std::{path::Path, sync::Arc};

/// Render an in-app live preview of a single comic page with optional margin crop,
/// rainbow eraser, auto-contrast stretch, and numbered Guided View / Virtual Panel overlay boxes!
pub fn render_comic_page_preview(
    source: &Path,
    req: &ComicPreviewRequest,
) -> Result<ComicPreviewOutput> {
    let loaded = load_comic_page_rgb(source, req.page_index, PDF_PREVIEW_TARGET_MAX_EDGE)?;
    if loaded.orig_w == 0 || loaded.orig_h == 0 {
        bail!("Comic page has zero dimensions.");
    }
    let total_pages = loaded.total_pages;
    let clamped_idx = loaded.page_index;
    let source_image_ptr = Arc::as_ptr(&loaded.image) as usize;
    let filter_key = PreviewFilterKey::from_req(clamped_idx, req);
    let need_panels = (req.show_panel_boxes || cfg!(test)) && req.panel_mode != ComicPanelMode::Off;

    // Fast path: reuse cached filtered canvas & panel boxes when toggling `show_panel_boxes`
    // or switching `panel_mode` / `rtl` on the same decoded page + filter parameters.
    let (orig_w, orig_h, stitched_with_page, mut canvas, panels) = if let Some(hit) =
        lookup_filtered_cache(source_image_ptr, filter_key, req.panel_mode, req.rtl)
    {
        let panels = if !need_panels {
            Vec::new()
        } else if let Some(p) = hit.panels_hit {
            p
        } else {
            let computed = match req.panel_mode {
                ComicPanelMode::GuidedView => {
                    let dyn_img = DynamicImage::ImageRgb8((*hit.filtered_rgb).clone());
                    let analysis = detect_panels_from_image(&dyn_img, req.rtl);
                    if analysis.panels.is_empty() {
                        virtual_quadrants(hit.orig_w, hit.orig_h, req.rtl)
                    } else {
                        analysis.panels.into_iter().map(|p| p.rect).collect()
                    }
                }
                ComicPanelMode::VirtualPanels => virtual_quadrants(hit.orig_w, hit.orig_h, req.rtl),
                ComicPanelMode::Off => Vec::new(),
            };
            update_cached_panels(
                source_image_ptr,
                filter_key,
                req.panel_mode,
                req.rtl,
                computed.clone(),
            );
            computed
        };
        (
            hit.orig_w,
            hit.orig_h,
            hit.stitched_with_page,
            (*hit.scaled_canvas).clone(),
            panels,
        )
    } else {
        filter_and_cache_page(
            source,
            &loaded.image,
            clamped_idx,
            total_pages,
            source_image_ptr,
            filter_key,
            req,
            need_panels,
        )
    };

    if req.show_panel_boxes && !panels.is_empty() {
        draw_panel_overlays(&mut canvas, orig_w, orig_h, &panels);
    }

    let preview_jpeg = encode_opaque_jpeg_rgb(&canvas, 86)?;
    Ok(ComicPreviewOutput {
        page_index: clamped_idx,
        total_pages,
        stitched_with_page,
        #[cfg(test)]
        panel_count: panels.len(),
        preview_jpeg,
    })
}

/// Extract a single comic page (from a folder, CBZ, CBT, CBR, or CB7) as a quality-90
/// opaque RGB cover JPEG, downscaled proportionally to at most `1200×1800` if larger.
pub fn extract_comic_page_as_cover_jpeg(source: &Path, page_index: usize) -> Result<Vec<u8>> {
    const MAX_COVER_W: u32 = 1200;
    const MAX_COVER_H: u32 = 1800;

    let loaded = load_comic_page_rgb(source, page_index, PDF_PREVIEW_TARGET_MAX_EDGE)?;
    let (w, h) = (loaded.orig_w, loaded.orig_h);
    if w == 0 || h == 0 {
        bail!("Comic page has zero dimensions.");
    }
    if w > MAX_COVER_W || h > MAX_COVER_H {
        let sx = MAX_COVER_W as f64 / w as f64;
        let sy = MAX_COVER_H as f64 / h as f64;
        let scale = sx.min(sy);
        let nw = ((w as f64 * scale).round() as u32).clamp(1, MAX_COVER_W);
        let nh = ((h as f64 * scale).round() as u32).clamp(1, MAX_COVER_H);
        let resized = resize_rgb_fast(&loaded.image, nw, nh, ResamplingFunction::Lanczos3);
        encode_opaque_jpeg_rgb(&resized, 90)
    } else {
        encode_opaque_jpeg_rgb(&loaded.image, 90)
    }
}

#[allow(clippy::too_many_arguments)]
fn filter_and_cache_page(
    source: &Path,
    source_rgb: &RgbImage,
    clamped_idx: usize,
    total_pages: usize,
    source_image_ptr: usize,
    filter_key: PreviewFilterKey,
    req: &ComicPreviewRequest,
    need_panels: bool,
) -> (u32, u32, Option<usize>, RgbImage, Vec<PanelRect>) {
    let mut rgb = source_rgb.clone();
    let stitched_with_page = try_stitch_neighbor(source, &mut rgb, clamped_idx, total_pages, req);

    let page_is_bw = if req.apply_filters {
        apply_comic_filters(&mut rgb, clamped_idx == 0, req)
    } else {
        false
    };

    let orig_w = rgb.width().max(1);
    let orig_h = rgb.height().max(1);

    // Detect panels using the exact same production algorithm as KFX output without cloning `rgb`.
    // Skip hidden panel detection in production when panel boxes are not being drawn.
    let panels: Vec<PanelRect> = if need_panels {
        match req.panel_mode {
            ComicPanelMode::GuidedView => {
                let dyn_img = DynamicImage::ImageRgb8(rgb);
                let analysis = detect_panels_from_image(&dyn_img, req.rtl);
                let DynamicImage::ImageRgb8(back) = dyn_img else {
                    unreachable!()
                };
                rgb = back;
                if analysis.panels.is_empty() {
                    virtual_quadrants(orig_w, orig_h, req.rtl)
                } else {
                    analysis.panels.into_iter().map(|p| p.rect).collect()
                }
            }
            ComicPanelMode::VirtualPanels => virtual_quadrants(orig_w, orig_h, req.rtl),
            ComicPanelMode::Off => Vec::new(),
        }
    } else {
        Vec::new()
    };

    if req.apply_filters
        && req.compress
        && req.one_bit_bw
        && page_is_bw
        && is_suitable_for_1bit_bw_rgb(&rgb)
    {
        dither_1bit_atkinson_rgb_in_place(&mut rgb);
    }

    // Scale down to a snappy UI preview size (max 720px on longest edge) before drawing crisp boxes
    let max_edge = 720u32;
    let (pw, ph) = if orig_w.max(orig_h) > max_edge {
        let scale = max_edge as f64 / orig_w.max(orig_h) as f64;
        (
            ((orig_w as f64 * scale).round() as u32).max(1),
            ((orig_h as f64 * scale).round() as u32).max(1),
        )
    } else {
        (orig_w, orig_h)
    };
    let scaled = if (pw, ph) != (orig_w, orig_h) {
        resize_rgb_fast(&rgb, pw, ph, ResamplingFunction::Bilinear)
    } else {
        rgb.clone()
    };
    let scaled_arc = Arc::new(scaled);
    let filtered_arc = Arc::new(rgb);
    store_filtered_page(CachedFilteredPage {
        source_image_ptr,
        filter_key,
        orig_w,
        orig_h,
        stitched_with_page,
        scaled_canvas: Arc::clone(&scaled_arc),
        filtered_rgb: filtered_arc,
        cached_panels: need_panels.then(|| (req.panel_mode, req.rtl, panels.clone())),
    });

    (
        orig_w,
        orig_h,
        stitched_with_page,
        (*scaled_arc).clone(),
        panels,
    )
}

fn try_stitch_neighbor(
    source: &Path,
    rgb: &mut RgbImage,
    clamped_idx: usize,
    total_pages: usize,
    req: &ComicPreviewRequest,
) -> Option<usize> {
    if !(req.apply_filters && req.auto_stitch_spreads && clamped_idx > 0) {
        return None;
    }
    // Check next page first (`(cur, cur+1)`), then previous page (`(cur-1, cur)`)
    // so previewing either half of a split double-page spread shows the stitched spread.
    if clamped_idx + 1 < total_pages
        && let Ok(next_loaded) =
            load_comic_page_rgb(source, clamped_idx + 1, PDF_PREVIEW_TARGET_MAX_EDGE)
        && analyze_spread_seam_rgb(rgb, &next_loaded.image, req.rtl).should_stitch
    {
        *rgb = stitch_spread_halves_rgb(rgb, &next_loaded.image, req.rtl);
        return Some(clamped_idx + 1);
    }
    if clamped_idx >= 2
        && let Ok(prev_loaded) =
            load_comic_page_rgb(source, clamped_idx - 1, PDF_PREVIEW_TARGET_MAX_EDGE)
        && analyze_spread_seam_rgb(&prev_loaded.image, rgb, req.rtl).should_stitch
    {
        *rgb = stitch_spread_halves_rgb(&prev_loaded.image, rgb, req.rtl);
        return Some(clamped_idx - 1);
    }
    None
}

fn apply_comic_filters(rgb: &mut RgbImage, is_cover: bool, req: &ComicPreviewRequest) -> bool {
    let effective_gamma = if req.comic_gamma_pct == 0 {
        100
    } else {
        req.comic_gamma_pct
    };
    if req.compress && req.crop_margins && !is_cover {
        let taken = std::mem::replace(rgb, RgbImage::new(0, 0));
        let (out, _) = crop_page_margins(taken);
        *rgb = out;
    }
    if req.compress
        && let Some((nw, nh)) =
            target_dimensions_for_model(rgb.width(), rgb.height(), req.kindle_model)
    {
        *rgb = resize_rgb_fast(rgb, nw, nh, ResamplingFunction::CatmullRom);
    }
    if req.compress && req.clean_scans && has_highlights_for_scan_cleanup(rgb) {
        clean_comic_scan_rgb(rgb, is_cover);
    }
    let bw = req.compress && !is_cover && is_bw_page_for_model(rgb, req.kindle_model.is_color());
    if bw {
        let raw: &mut [u8] = rgb.as_mut();
        for px in raw.as_chunks_mut::<3>().0 {
            let [r, g, b] = *px;
            let y = if r == g && g == b {
                r
            } else {
                ((77u16 * u16::from(r) + 150u16 * u16::from(g) + 29u16 * u16::from(b) + 128) >> 8)
                    as u8
            };
            px[0] = y;
            px[1] = y;
            px[2] = y;
        }
    }
    if req.compress && req.rainbow_eraser && !is_cover {
        erase_rainbow_rgb(rgb);
    }
    if req.auto_contrast && !req.clean_scans {
        apply_preview_auto_contrast(rgb);
    }
    if effective_gamma != 100 {
        apply_gamma_rgb(rgb, effective_gamma);
    }
    if req.comic_sharpen != ComicSharpen::Off {
        sharpen_rgb(rgb, req.comic_sharpen.amount());
    }
    bw
}
