//! Complete compressed color page encoding:
//! - Covers (`is_cover`): crisp `4:4:4` psychovisual trellis + 2-pass optimal Huffman JPEG (or HDV)
//! - Interior color pages: races Indexed Color `PLTE` PNG (for flat/cel-shaded Western comics,
//!   webtoons, and manhwa) against Kaleido-3–aware Smart Trellis RGB JPEG AND against HDV tile
//!   pyramids (skipping 20-tile HDV duplication completely whenever crisp `PLTE` PNG wins!).

use super::{
    color_png::try_encode_color_palette_png_bounded,
    encode::{encode_color_page_jpeg_into, encode_opaque_jpeg_rgb_444},
    jpeg_inspect::is_baseline_jpeg,
    page_decode::compute_derived_from_rgb,
    spool::{MediaBlob, MediaSpool, store_or_passthrough_blob},
    types::{
        ImageOptions, PreparedPage, target_dimensions_for_model,
        target_upscale_dimensions_for_model,
    },
};
use crate::{
    filters::{prefilter_screentones_rgb, resize_rgb_linear_fast, upscale_comic_rgb_with_model},
    tiles::PrecomputedPageAssets,
};
use anyhow::Result;
use image::RgbImage;
use kt_core::settings::{ComicUpscale, SmartCompressionProfile};
use pic_scale::ResamplingFunction;
use std::{path::Path, sync::Mutex};

/// Resize (downscale with screentone prefilter, or upscale with GPU Fast / ONNX AI 2×) an RGB
/// page to match `options.kindle_model`. Returns `(img, resized)`.
pub(super) fn resize_or_upscale_rgb(
    mut img: RgbImage,
    is_cover: bool,
    options: &ImageOptions,
    decode_buf: &mut Vec<u8>,
) -> (RgbImage, bool) {
    if !options.compress {
        return (img, false);
    }
    let (w, h) = img.dimensions();
    if let Some((nw, nh)) = target_dimensions_for_model(w, h, options.kindle_model) {
        let scale = (nw as f32 / w as f32).min(nh as f32 / h as f32);
        if !is_cover && scale <= 0.90 {
            prefilter_screentones_rgb(&mut img, scale);
        }
        let filter = if is_cover {
            ResamplingFunction::Lanczos3
        } else {
            ResamplingFunction::CatmullRom
        };
        let resized_img = resize_rgb_linear_fast(&img, nw, nh, filter);
        let raw = img.into_raw();
        if raw.capacity() > decode_buf.capacity() && raw.capacity() <= 64 * 1024 * 1024 {
            *decode_buf = raw;
        }
        return (resized_img, true);
    }
    if options.comic_upscale != ComicUpscale::Off
        && let Some((uw, uh)) = target_upscale_dimensions_for_model(w, h, options.kindle_model)
    {
        let up = upscale_comic_rgb_with_model(
            &img,
            uw,
            uh,
            options.comic_upscale,
            options.comic_ai_model,
        );
        let raw = img.into_raw();
        if raw.capacity() > decode_buf.capacity() && raw.capacity() <= 64 * 1024 * 1024 {
            *decode_buf = raw;
        }
        return (up, true);
    }
    (img, false)
}

pub(super) struct SmartColorEncodeArgs<'a> {
    pub(super) index: usize,
    pub(super) sub_idx: usize,
    pub(super) is_cover: bool,
    pub(super) bw: bool,
    pub(super) source_bytes: Option<u64>,
    pub(super) chapter: Option<String>,
    pub(super) source_page_index: usize,
    pub(super) was_split: bool,
    pub(super) was_webtoon_sliced: bool,
    pub(super) can_passthrough_orig: bool,
    pub(super) options: &'a ImageOptions,
    pub(super) label: &'a Path,
    pub(super) spool: Option<&'a Mutex<MediaSpool>>,
}

pub(super) fn finish_smart_color_encode(
    sub_rgb: RgbImage,
    args: SmartColorEncodeArgs<'_>,
    original_opt: &mut Option<Vec<u8>>,
    decode_buf: &mut Vec<u8>,
) -> Result<(PreparedPage, PrecomputedPageAssets)> {
    let (width, height) = sub_rgb.dimensions();
    let pixel_count = u64::from(width).saturating_mul(u64::from(height));

    let comp = if args.options.smart_bw_compression {
        args.options.smart_compression_profile
    } else {
        SmartCompressionProfile::Crisp
    };
    let is_color_model = args.options.kindle_model.is_color();
    let needs_hdv = args
        .options
        .derived
        .needs_hdv_for(args.index, args.sub_idx, width, height);

    // On HDV-sized pages (>1920px Scribe CS), race compact cel-shaded `PLTE` PNG BEFORE building
    // 20-tile HDV pyramids so crisp flat comics skip tiling completely (bounded at 2.0 bpp to
    // reject textured full-color manga before GPU mapping & deflate).
    if needs_hdv {
        let color_png = if !args.is_cover && args.options.smart_bw_compression {
            let hdv_png_cap = ((pixel_count / 4).max(64 * 1024)) as usize;
            try_encode_color_palette_png_bounded(&sub_rgb, is_color_model, comp, Some(hdv_png_cap))?
        } else {
            None
        };
        if let Some(ref png_bytes) = color_png
            && (png_bytes.len() as u64).saturating_mul(14) < pixel_count
        {
            let mut derived_no_hdv = args.options.derived;
            derived_no_hdv.hdv_tiles = false;
            let pre = compute_derived_from_rgb(
                &sub_rgb,
                args.index,
                args.sub_idx,
                derived_no_hdv,
                args.spool,
            );
            drop(sub_rgb);
            let _ = original_opt.take();
            let png_owned = color_png.unwrap();
            let out_len = png_owned.len() as u64;
            let blob = store_or_passthrough_blob(png_owned, None, args.spool, false)?;
            return Ok((
                PreparedPage {
                    blob,
                    width,
                    height,
                    source_bytes: args.source_bytes.unwrap_or(out_len),
                    bytes: out_len,
                    color: !args.bw,
                    format: "png".into(),
                    psnr: 99.0,
                    chapter: args.chapter,
                    source_page_index: args.source_page_index,
                    was_split: args.was_split,
                    was_webtoon_sliced: args.was_webtoon_sliced,
                    has_rst_marker: false,
                },
                pre,
            ));
        }

        let mut pre = compute_derived_from_rgb(
            &sub_rgb,
            args.index,
            args.sub_idx,
            args.options.derived,
            args.spool,
        );
        if let Some(ref tiled) = pre.hdv_tiles {
            let hdv_len = tiled.total_bytes();
            if let Some(png_bytes) = color_png
                && (png_bytes.len() as u64).saturating_mul(100) <= hdv_len.saturating_mul(112)
            {
                pre.hdv_tiles = None;
                drop(sub_rgb);
                let _ = original_opt.take();
                let out_len = png_bytes.len() as u64;
                let blob = store_or_passthrough_blob(png_bytes, None, args.spool, false)?;
                return Ok((
                    PreparedPage {
                        blob,
                        width,
                        height,
                        source_bytes: args.source_bytes.unwrap_or(out_len),
                        bytes: out_len,
                        color: !args.bw,
                        format: "png".into(),
                        psnr: 99.0,
                        chapter: args.chapter,
                        source_page_index: args.source_page_index,
                        was_split: args.was_split,
                        was_webtoon_sliced: args.was_webtoon_sliced,
                        has_rst_marker: false,
                    },
                    pre,
                ));
            }
            let raw = sub_rgb.into_raw();
            if raw.capacity() > decode_buf.capacity() && raw.capacity() <= 64 * 1024 * 1024 {
                *decode_buf = raw;
            }
            let _ = original_opt.take();
            let cover_sd = if args.is_cover {
                tiled.sd_fallback.0.clone()
            } else {
                MediaBlob::Memory(Vec::new())
            };
            return Ok((
                PreparedPage {
                    blob: cover_sd,
                    width,
                    height,
                    source_bytes: args.source_bytes.unwrap_or(hdv_len),
                    bytes: hdv_len,
                    color: !args.bw,
                    format: "jpg".into(),
                    psnr: 99.0,
                    chapter: args.chapter,
                    source_page_index: args.source_page_index,
                    was_split: args.was_split,
                    was_webtoon_sliced: args.was_webtoon_sliced,
                    has_rst_marker: false,
                },
                pre,
            ));
        }
    }

    // Standard non-HDV color pages (Colorsoft / Paperwhite / <=1920px):
    // Encode Smart Trellis RGB JPEG FIRST so we know the exact byte budget before attempting
    // `PLTE` PNG — textured full-color manga rejects in ~0.15 ms without GPU map or L7 deflate!
    let pre = compute_derived_from_rgb(
        &sub_rgb,
        args.index,
        args.sub_idx,
        args.options.derived,
        args.spool,
    );

    let (plte_ratio, min_psnr) = match comp {
        SmartCompressionProfile::Default => (103usize, 31.5f64),
        SmartCompressionProfile::Crisp => (108usize, 33.0f64),
        SmartCompressionProfile::Compact => (96usize, 29.5f64),
    };

    let (mut candidate, mut score) = if args.is_cover {
        let bytes = encode_opaque_jpeg_rgb_444(&sub_rgb, 90)?;
        (bytes, 42.0)
    } else {
        encode_color_page_jpeg_into(&sub_rgb, 90, is_color_model, comp, args.label, decode_buf)?
    };

    if args.can_passthrough_orig
        && let Some(orig) = original_opt.take()
        && (candidate.len() >= orig.len() || score < min_psnr)
        && is_baseline_jpeg(&orig)
    {
        candidate = orig;
        score = 99.0;
    }

    let color_png = if !args.is_cover && args.options.smart_bw_compression {
        let png_budget = candidate.len().saturating_mul(plte_ratio) / 100;
        try_encode_color_palette_png_bounded(&sub_rgb, is_color_model, comp, Some(png_budget))?
    } else {
        None
    };
    drop(sub_rgb);

    let (blob, out_len, final_psnr, fmt) = if let Some(png_bytes) = color_png
        && png_bytes.len().saturating_mul(100) <= candidate.len().saturating_mul(plte_ratio)
    {
        let len = png_bytes.len() as u64;
        let b = store_or_passthrough_blob(png_bytes, None, args.spool, false)?;
        (b, len, 99.0, "png")
    } else {
        let len = candidate.len() as u64;
        let b = store_or_passthrough_blob(candidate, None, args.spool, false)?;
        (b, len, score, "jpg")
    };

    Ok((
        PreparedPage {
            blob,
            width,
            height,
            source_bytes: args.source_bytes.unwrap_or(out_len),
            bytes: out_len,
            color: !args.bw,
            format: fmt.into(),
            psnr: final_psnr,
            chapter: args.chapter,
            source_page_index: args.source_page_index,
            was_split: args.was_split,
            was_webtoon_sliced: args.was_webtoon_sliced,
            has_rst_marker: false,
        },
        pre,
    ))
}
