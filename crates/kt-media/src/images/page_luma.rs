use super::analyze::has_highlights_for_scan_cleanup_luma;
use super::encode::{encode_adaptive_luma_jpeg, encode_luma_jpeg_with_guard_into};
use super::four_bit::encode_4bit_eink_png;
use super::jpeg_inspect::is_baseline_jpeg;
use super::one_bit::{encode_1bit_atkinson_png, is_suitable_for_1bit_bw};
use super::page_decode::compute_derived_from_luma;
use super::smart_bw::{
    SmartBwEncodeArgs, finish_smart_bw_encode, postprocess_luma_subpage, resize_or_upscale_gray,
};
use super::spool::{MediaBlob, MediaSpool, store_or_passthrough_blob};
use super::types::{ImageOptions, PassthroughSourceRef, PreparedPage};
use crate::filters::{
    apply_gamma_luma, apply_spread_mode_luma, auto_deskew_gray, clean_comic_scan_luma,
    crop_page_margins_luma, sharpen_luma, slice_webtoon_strip_luma,
};
use crate::tiles::PrecomputedPageAssets;
use anyhow::{Result, bail};
use image::{GrayImage, ImageFormat};
use kt_core::settings::ComicSharpen;
use std::{path::Path, sync::Mutex};

pub(super) struct LumaSubpageCtx<'a> {
    pub(super) index: usize,
    pub(super) sub_idx: usize,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) source_bytes: Option<u64>,
    pub(super) chapter: Option<String>,
    pub(super) source_page_index: usize,
    pub(super) was_split: bool,
    pub(super) was_webtoon_sliced: bool,
    pub(super) options: &'a ImageOptions,
    pub(super) cleaned_scan: bool,
    pub(super) resized: bool,
    pub(super) apply_rainbow: bool,
    pub(super) needs_gamma: bool,
    pub(super) needs_sharpen: bool,
    pub(super) orig_is_l8: bool,
    pub(super) passthrough_ref: Option<&'a PassthroughSourceRef>,
    pub(super) label: &'a Path,
    pub(super) spool: Option<&'a Mutex<MediaSpool>>,
}

pub(super) fn finish_luma_subpage(
    mut luma: Vec<u8>,
    ctx: LumaSubpageCtx<'_>,
    original_opt: &mut Option<Vec<u8>>,
    decode_buf: &mut Vec<u8>,
) -> Result<(PreparedPage, PrecomputedPageAssets)> {
    let LumaSubpageCtx {
        index,
        sub_idx,
        width,
        height,
        source_bytes,
        chapter,
        source_page_index,
        was_split,
        was_webtoon_sliced,
        options,
        cleaned_scan,
        resized,
        apply_rainbow,
        needs_gamma,
        needs_sharpen,
        orig_is_l8,
        passthrough_ref,
        label,
        spool,
    } = ctx;

    let is_interior = !(index == 0 && sub_idx == 0);
    let (luma_modified, sharpen_handled) = postprocess_luma_subpage(
        &mut luma,
        width,
        height,
        is_interior,
        cleaned_scan,
        resized,
        apply_rainbow,
        needs_gamma,
        needs_sharpen,
        options,
    );
    if luma_modified {
        *original_opt = None;
    }
    if needs_gamma || (needs_sharpen && !sharpen_handled) {
        let mut gray =
            GrayImage::from_raw(width, height, luma).expect("luma buffer matches image dimensions");
        if needs_gamma {
            apply_gamma_luma(&mut gray, options.comic_gamma_pct);
        }
        if needs_sharpen && !sharpen_handled {
            sharpen_luma(&mut gray, options.comic_sharpen.amount());
        }
        luma = gray.into_raw();
    }

    if options.compress
        && is_interior
        && options.smart_bw_compression
        && !options.one_bit_bw
        && !options.four_bit_png
    {
        let can_passthrough_orig = !luma_modified
            && !apply_rainbow
            && !resized
            && !needs_gamma
            && !needs_sharpen
            && orig_is_l8;
        return finish_smart_bw_encode(
            luma,
            SmartBwEncodeArgs {
                index,
                sub_idx,
                width,
                height,
                source_bytes,
                chapter,
                source_page_index,
                was_split,
                was_webtoon_sliced,
                options,
                can_passthrough_orig,
                label,
                spool,
            },
            original_opt,
        );
    }

    let try_one_bit =
        options.compress && options.one_bit_bw && is_interior && is_suitable_for_1bit_bw(&luma);
    let try_four_bit = options.compress && options.four_bit_png && !try_one_bit && is_interior;
    // Allow 1-bit PNG when <= 90% of JPEG; allow lossless 4-bit E-Ink PNG up to 135% of lossy JPEG
    // (eliminating all speech-bubble mosquito ringing while bounding worst-case noisy photos).
    let png_size_ratio_pct: usize = if try_one_bit { 90 } else { 135 };
    let mut pending_png: Option<Vec<u8>> = None;

    if try_one_bit || try_four_bit {
        let png_bytes = if try_one_bit {
            encode_1bit_atkinson_png(&luma, width, height)?
        } else {
            encode_4bit_eink_png(&luma, width, height)?
        };
        let orig_passthrough_len = if !luma_modified
            && !apply_rainbow
            && !resized
            && !needs_gamma
            && !needs_sharpen
            && orig_is_l8
            && !options.derived.needs_hdv_for(index, sub_idx, width, height)
        {
            original_opt
                .as_ref()
                .filter(|o| is_baseline_jpeg(o))
                .map(|o| o.len())
        } else {
            None
        };
        let passthrough_beats_png = orig_passthrough_len.is_some_and(|orig_len| {
            png_bytes.len().saturating_mul(100) > orig_len.saturating_mul(png_size_ratio_pct)
        });
        if !passthrough_beats_png {
            let pixel_count = u64::from(width).saturating_mul(u64::from(height));
            let fast_threshold = if try_one_bit { 12u64 } else { 8u64 };
            if (png_bytes.len() as u64).saturating_mul(fast_threshold) < pixel_count {
                // Clearly compact E-Ink PNG — build thumbnails & Guided View panels from 8-bit
                // luma, skipping lossy HDV JPEG tiling.
                let mut derived_no_hdv = options.derived;
                derived_no_hdv.hdv_tiles = false;
                let pre = compute_derived_from_luma(
                    &luma,
                    width,
                    height,
                    index,
                    sub_idx,
                    derived_no_hdv,
                    spool,
                );
                drop(luma);
                let _ = original_opt.take();
                let out_len = png_bytes.len() as u64;
                let blob = store_or_passthrough_blob(png_bytes, None, spool, false)?;
                return Ok((
                    PreparedPage {
                        blob,
                        width,
                        height,
                        source_bytes: source_bytes.unwrap_or(out_len),
                        bytes: out_len,
                        color: false,
                        format: "png".into(),
                        psnr: 99.0,
                        chapter,
                        source_page_index,
                        was_split,
                        was_webtoon_sliced,
                        has_rst_marker: false,
                    },
                    pre,
                ));
            }
            pending_png = Some(png_bytes);
        }
    }

    let mut pre =
        compute_derived_from_luma(&luma, width, height, index, sub_idx, options.derived, spool);

    if let Some(ref tiled) = pre.hdv_tiles {
        let out_len = tiled.total_bytes();
        if let Some(png_bytes) = pending_png.take()
            && (png_bytes.len() as u64).saturating_mul(100)
                <= out_len.saturating_mul(png_size_ratio_pct as u64)
        {
            pre.hdv_tiles = None;
            drop(luma);
            let _ = original_opt.take();
            let png_len = png_bytes.len() as u64;
            let blob = store_or_passthrough_blob(png_bytes, None, spool, false)?;
            return Ok((
                PreparedPage {
                    blob,
                    width,
                    height,
                    source_bytes: source_bytes.unwrap_or(png_len),
                    bytes: png_len,
                    color: false,
                    format: "png".into(),
                    psnr: 99.0,
                    chapter,
                    source_page_index,
                    was_split,
                    was_webtoon_sliced,
                    has_rst_marker: false,
                },
                pre,
            ));
        }
        let blob = if index == 0 && sub_idx == 0 {
            tiled.sd_fallback.0.clone()
        } else {
            MediaBlob::Memory(Vec::new())
        };
        drop(luma);
        let _ = original_opt.take();
        return Ok((
            PreparedPage {
                blob,
                width,
                height,
                source_bytes: source_bytes.unwrap_or(out_len),
                bytes: out_len,
                color: false,
                format: "jpg".into(),
                psnr: 99.0,
                chapter,
                source_page_index,
                was_split,
                was_webtoon_sliced,
                has_rst_marker: false,
            },
            pre,
        ));
    }

    let (blob, out_len, psnr, fmt) = if !options.compress {
        if let Some(orig) = original_opt.take().filter(|o| is_baseline_jpeg(o)) {
            drop(luma);
            let out_len = orig.len() as u64;
            let blob = store_or_passthrough_blob(orig, passthrough_ref, spool, true)?;
            (blob, out_len, 99.0, "jpg")
        } else {
            let (bytes, score) =
                encode_luma_jpeg_with_guard_into(&luma, width, height, 95, label, decode_buf)?;
            drop(luma);
            let out_len = bytes.len() as u64;
            let blob = store_or_passthrough_blob(bytes, None, spool, false)?;
            (blob, out_len, score, "jpg")
        }
    } else {
        let (mut candidate, mut score) =
            encode_adaptive_luma_jpeg(&luma, width, height, label, decode_buf)?;
        drop(luma);
        if !luma_modified
            && !apply_rainbow
            && !resized
            && !needs_gamma
            && !needs_sharpen
            && orig_is_l8
            && let Some(orig) = original_opt.take()
            && orig.len() <= candidate.len()
            && is_baseline_jpeg(&orig)
        {
            candidate = orig;
            score = 99.0;
        }
        if let Some(png_bytes) = pending_png.take()
            && png_bytes.len().saturating_mul(100)
                <= candidate.len().saturating_mul(png_size_ratio_pct)
        {
            let out_len = png_bytes.len() as u64;
            let blob = store_or_passthrough_blob(png_bytes, None, spool, false)?;
            (blob, out_len, 99.0, "png")
        } else {
            let out_len = candidate.len() as u64;
            let blob = store_or_passthrough_blob(candidate, None, spool, false)?;
            (blob, out_len, score, "jpg")
        }
    };

    Ok((
        PreparedPage {
            blob,
            width,
            height,
            source_bytes: source_bytes.unwrap_or(out_len),
            bytes: out_len,
            color: false,
            format: fmt.into(),
            psnr,
            chapter,
            source_page_index,
            was_split,
            was_webtoon_sliced,
            has_rst_marker: false,
        },
        pre,
    ))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_decoded_luma_pages(
    index: usize,
    label: &Path,
    gray: GrayImage,
    mut transformed: bool,
    source_bytes: u64,
    src_format: Option<ImageFormat>,
    original: Option<Vec<u8>>,
    passthrough_ref: Option<&PassthroughSourceRef>,
    chapter: Option<String>,
    options: &ImageOptions,
    spool: Option<&Mutex<MediaSpool>>,
    decode_buf: &mut Vec<u8>,
) -> Result<(Vec<PreparedPage>, Vec<PrecomputedPageAssets>)> {
    let needs_sharpen = options.comic_sharpen != ComicSharpen::Off;
    let needs_gamma = options.comic_gamma_pct != 0 && options.comic_gamma_pct != 100;

    // 0. Auto-deskew crooked physical scans (±0.25°..±3.0°)
    let gray = if options.compress && options.auto_deskew {
        let (deskewed, did_deskew) = auto_deskew_gray(gray);
        transformed |= did_deskew;
        deskewed
    } else {
        gray
    };

    // 1. Double-page spread handling (native 1-channel)
    let (spread_pages, spread_changed) =
        apply_spread_mode_luma(gray, options.spread_mode, &options.direction);
    transformed |= spread_changed;

    // 2. Webtoon / vertical strip slicing (native 1-channel)
    let mut sub_pages: Vec<GrayImage> = Vec::with_capacity(spread_pages.len());
    let mut was_webtoon_sliced = false;
    for page_img in spread_pages {
        if options.slice_webtoons {
            let (slices, sliced) = slice_webtoon_strip_luma(page_img);
            transformed |= sliced;
            was_webtoon_sliced |= sliced;
            sub_pages.extend(slices);
        } else {
            sub_pages.push(page_img);
        }
    }

    // 3. Automatic margin cropping (native 1-channel, only when smart compression is enabled)
    if options.compress && options.crop_margins {
        for page_img in &mut sub_pages {
            let owned = std::mem::take(page_img);
            let (cropped, did_crop) = crop_page_margins_luma(owned);
            transformed |= did_crop;
            *page_img = cropped;
        }
    }

    // Defer `is_baseline_jpeg` until passthrough is actually considered, and drop `original` early
    // whenever transforms or filters already rule out keeping it.
    let rainbow_active = options.compress && options.rainbow_eraser;
    let can_keep_original = !transformed
        && !needs_sharpen
        && !needs_gamma
        && !rainbow_active
        && sub_pages.len() == 1
        && src_format == Some(ImageFormat::Jpeg);
    let mut original_opt = if can_keep_original { original } else { None };

    let mut chapter_slot = chapter;
    let was_split = sub_pages.len() > 1;
    let source_page_index = index.saturating_add(options.trim_leading_pages);
    let mut out_pages = Vec::with_capacity(sub_pages.len());
    let mut out_pre = Vec::with_capacity(sub_pages.len());

    for (sub_idx, sub_gray_in) in sub_pages.into_iter().enumerate() {
        let (mut sub_gray, resized) = resize_or_upscale_gray(sub_gray_in, options);
        if resized {
            original_opt = None;
        }

        let (width, height) = sub_gray.dimensions();
        if width > u16::MAX as u32 || height > u16::MAX as u32 {
            let name = label.file_name().unwrap_or_default().to_string_lossy();
            bail!("Page dimensions ({width}×{height}) exceed JPEG's 65,535 px limit: {name}");
        }

        let cleaned_scan = if options.compress
            && options.clean_scans
            && has_highlights_for_scan_cleanup_luma(sub_gray.as_raw())
        {
            clean_comic_scan_luma(sub_gray.as_mut(), width, height).modified
        } else {
            false
        };
        if cleaned_scan {
            original_opt = None;
        }
        let apply_rainbow = options.compress && options.rainbow_eraser;
        if apply_rainbow {
            original_opt = None;
        }

        let (page, pre) = finish_luma_subpage(
            sub_gray.into_raw(),
            LumaSubpageCtx {
                index,
                sub_idx,
                width,
                height,
                source_bytes: Some(if sub_idx == 0 { source_bytes } else { 0 }),
                chapter: chapter_slot.take(),
                source_page_index,
                was_split,
                was_webtoon_sliced,
                options,
                cleaned_scan,
                resized,
                apply_rainbow,
                needs_gamma,
                needs_sharpen,
                orig_is_l8: true,
                passthrough_ref,
                label,
                spool,
            },
            &mut original_opt,
            decode_buf,
        )?;
        out_pages.push(page);
        out_pre.push(pre);
    }

    Ok((out_pages, out_pre))
}
