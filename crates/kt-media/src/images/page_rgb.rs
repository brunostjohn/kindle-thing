use super::analyze::{
    has_highlights_for_scan_cleanup, has_highlights_for_scan_cleanup_luma, is_bw_page_for_model,
    rgb_to_luma,
};
use super::cover_enhance::trim_cover_borders;
use super::encode::encode_jpeg_with_guard_into;
use super::jpeg_inspect::is_baseline_jpeg;
use super::page_decode::compute_derived_from_rgb;
use super::page_luma::{LumaSubpageCtx, finish_luma_subpage};
use super::smart_bw::resize_or_upscale_gray;
use super::smart_color::{SmartColorEncodeArgs, finish_smart_color_encode, resize_or_upscale_rgb};
use super::spool::{DecodeBudget, MediaBlob, MediaSpool, store_or_passthrough_blob};
use super::types::{ImageOptions, PassthroughSourceRef, PreparedPage};
use crate::filters::{
    RgbEnhanceParams, VintagePaperCast, apply_gamma_rgb, apply_spread_mode, auto_deskew_rgb,
    clean_comic_scan_luma, clean_comic_scan_rgb_extract_luma, compute_adaptive_vibrance_scale,
    crop_page_margins, detect_vintage_newsprint_cast, enhance_rgb_fast, erase_rainbow_rgb,
    sharpen_rgb, slice_webtoon_strip,
};
use crate::tiles::PrecomputedPageAssets;
use anyhow::{Result, bail};
use image::{ColorType as ImgColorType, GrayImage, ImageFormat, RgbImage};
use kt_core::settings::{ColorProfile, ComicSharpen, PreviewSoftProof};
use std::{path::Path, sync::Mutex};

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_decoded_rgb_pages(
    index: usize,
    label: &Path,
    rgb: RgbImage,
    mut transformed: bool,
    source_bytes: Option<u64>,
    src_format: Option<ImageFormat>,
    orig_color: ImgColorType,
    original: Option<Vec<u8>>,
    passthrough_ref: Option<&PassthroughSourceRef>,
    chapter: Option<String>,
    options: &ImageOptions,
    spool: Option<&Mutex<MediaSpool>>,
    decode_buf: &mut Vec<u8>,
) -> Result<(Vec<PreparedPage>, Vec<PrecomputedPageAssets>)> {
    let needs_sharpen = options.comic_sharpen != ComicSharpen::Off;
    let needs_gamma = options.comic_gamma_pct != 0 && options.comic_gamma_pct != 100;
    let resolved_profile = options.color_profile.resolve(options.kindle_model);
    let needs_color_profile = options.compress && resolved_profile.is_boosted();
    let needs_clarity = options.compress && options.local_contrast;

    // 0. Auto-deskew crooked physical scans (±0.25°..±3.0°, skip cover at index 0)
    let rgb = if options.compress && options.auto_deskew && index > 0 {
        let (deskewed, did_deskew) = auto_deskew_rgb(rgb);
        transformed |= did_deskew;
        deskewed
    } else {
        rgb
    };

    // 1. Double-page spread handling (skip cover at index 0)
    let spread_pages = if index > 0 {
        let (pages, changed) = apply_spread_mode(rgb, options.spread_mode, &options.direction);
        transformed |= changed;
        pages
    } else {
        vec![rgb]
    };

    // 2. Webtoon / vertical strip slicing (skip normal covers; allow ultra-tall strip even at index 0)
    let mut sub_pages: Vec<RgbImage> = Vec::with_capacity(spread_pages.len());
    let mut was_webtoon_sliced = false;
    for page_img in spread_pages {
        let allow_slice = options.slice_webtoons
            && (index > 0
                || (page_img.width() > 0
                    && (page_img.height() as f32) / (page_img.width() as f32) >= 3.0));
        if allow_slice {
            let (slices, sliced) = slice_webtoon_strip(page_img);
            transformed |= sliced;
            was_webtoon_sliced |= sliced;
            sub_pages.extend(slices);
        } else {
            sub_pages.push(page_img);
        }
    }

    // 3. Automatic margin cropping (only when smart compression is enabled; never crop cover)
    if options.compress && options.crop_margins && index > 0 {
        for page_img in &mut sub_pages {
            let owned = std::mem::take(page_img);
            let (cropped, did_crop) = crop_page_margins(owned);
            transformed |= did_crop;
            *page_img = cropped;
        }
    }

    let can_keep_original = !transformed
        && !needs_sharpen
        && !needs_gamma
        && !needs_color_profile
        && !needs_clarity
        && sub_pages.len() == 1
        && src_format == Some(ImageFormat::Jpeg)
        && matches!(orig_color, ImgColorType::Rgb8 | ImgColorType::L8)
        && !(options.compress && options.rainbow_eraser && index > 0);
    let mut original_opt = if can_keep_original { original } else { None };

    let mut chapter_slot = chapter;
    let was_split = sub_pages.len() > 1;
    let source_page_index = index.saturating_add(options.trim_leading_pages);
    let mut out_pages = Vec::with_capacity(sub_pages.len());
    let mut out_pre = Vec::with_capacity(sub_pages.len());

    for (sub_idx, mut sub_rgb) in sub_pages.into_iter().enumerate() {
        let is_cover = index == 0 && sub_idx == 0;
        let mut cover_trimmed = false;
        if is_cover && options.compress {
            let (trimmed, did_trim) = trim_cover_borders(&sub_rgb);
            if did_trim {
                sub_rgb = trimmed;
                cover_trimmed = true;
                original_opt = None;
            }
        }

        // Fast monochrome pre-upscale handoff: many B&W manga pages are stored as 3-channel RGB
        // JPEGs (`R≈G≈B`). Detect true neutral B&W pages BEFORE resizing/upscaling so Hybrid AI
        // routes them to fast 1-channel ArtCNN instead of 3-channel Waifu2x, and every upscale/
        // downscale & scan-cleanup pass avoids 3× RGB bandwidth.
        if !is_cover
            && options.compress
            && is_bw_page_for_model(&sub_rgb, options.kindle_model.is_color())
        {
            let (orig_w, orig_h) = sub_rgb.dimensions();
            let luma_raw = rgb_to_luma(&sub_rgb);
            let raw = sub_rgb.into_raw();
            if raw.capacity() > decode_buf.capacity() && raw.capacity() <= 64 * 1024 * 1024 {
                *decode_buf = raw;
            }
            let gray = GrayImage::from_raw(orig_w, orig_h, luma_raw)
                .expect("luma buffer matches image dimensions");
            let (mut sub_gray, resized) = resize_or_upscale_gray(gray, options);
            if resized {
                original_opt = None;
            }
            let (width, height) = sub_gray.dimensions();
            if width > u16::MAX as u32 || height > u16::MAX as u32 {
                let name = label.file_name().unwrap_or_default().to_string_lossy();
                bail!("Page dimensions ({width}×{height}) exceed JPEG's 65,535 px limit: {name}");
            }
            let cleaned_scan =
                if options.clean_scans && has_highlights_for_scan_cleanup_luma(sub_gray.as_raw()) {
                    clean_comic_scan_luma(sub_gray.as_mut(), width, height).modified
                } else {
                    false
                };
            if cleaned_scan {
                original_opt = None;
            }
            let apply_rainbow = options.rainbow_eraser;
            if apply_rainbow {
                original_opt = None;
            }
            let sub_source_bytes = source_bytes.map(|b| if sub_idx == 0 { b } else { 0 });
            let (page, pre) = finish_luma_subpage(
                sub_gray.into_raw(),
                LumaSubpageCtx {
                    index,
                    sub_idx,
                    width,
                    height,
                    source_bytes: sub_source_bytes,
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
                    orig_is_l8: orig_color == ImgColorType::L8,
                    passthrough_ref,
                    label,
                    spool,
                },
                &mut original_opt,
                decode_buf,
            )?;
            out_pages.push(page);
            out_pre.push(pre);
            continue;
        }

        // 4. Target Kindle screen downscaling or low-res upscaling (GPU Fast / ONNX AI 2×)
        let (resized_img, resized) = resize_or_upscale_rgb(sub_rgb, is_cover, options, decode_buf);
        sub_rgb = resized_img;
        if resized {
            original_opt = None;
        }

        let (width, height) = sub_rgb.dimensions();
        if width > u16::MAX as u32 || height > u16::MAX as u32 {
            let name = label.file_name().unwrap_or_default().to_string_lossy();
            bail!("Page dimensions ({width}×{height}) exceed JPEG's 65,535 px limit: {name}");
        }
        let apply_rainbow = options.compress && options.rainbow_eraser && !is_cover;
        if apply_rainbow {
            original_opt = None;
        }

        let (cleaned_scan, extracted_luma) =
            if options.compress && options.clean_scans && has_highlights_for_scan_cleanup(&sub_rgb)
            {
                let (report, luma_opt) = clean_comic_scan_rgb_extract_luma(&mut sub_rgb, is_cover);
                (report.modified, luma_opt)
            } else {
                (false, None)
            };
        if cleaned_scan {
            original_opt = None;
        }

        let sub_source_bytes = source_bytes.map(|b| if sub_idx == 0 { b } else { 0 });

        // Fast monochrome handoff: when scan cleanup already classified & neutralized an interior
        // page to 1-channel luma, drop `sub_rgb` immediately (freeing 6–18 MB per worker) and
        // skip `is_bw_page_for_model` + `rgb_to_luma` completely.
        if let Some(luma) = extracted_luma {
            drop(sub_rgb);
            let (page, pre) = finish_luma_subpage(
                luma,
                LumaSubpageCtx {
                    index,
                    sub_idx,
                    width,
                    height,
                    source_bytes: sub_source_bytes,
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
                    orig_is_l8: orig_color == ImgColorType::L8,
                    passthrough_ref,
                    label,
                    spool,
                },
                &mut original_opt,
                decode_buf,
            )?;
            out_pages.push(page);
            out_pre.push(pre);
            continue;
        }

        let bw = is_bw_page_for_model(&sub_rgb, options.kindle_model.is_color());

        if !options.compress {
            if let Some(orig) = original_opt.take().filter(|o| is_baseline_jpeg(o)) {
                let pre =
                    compute_derived_from_rgb(&sub_rgb, index, sub_idx, options.derived, spool);
                drop(sub_rgb);
                let (blob, out_len) = if let Some(ref tiled) = pre.hdv_tiles {
                    drop(orig);
                    let cover_sd = if index == 0 && sub_idx == 0 {
                        tiled.sd_fallback.0.clone()
                    } else {
                        MediaBlob::Memory(Vec::new())
                    };
                    (cover_sd, tiled.total_bytes())
                } else {
                    let out_len = orig.len() as u64;
                    let blob = store_or_passthrough_blob(orig, passthrough_ref, spool, true)?;
                    (blob, out_len)
                };
                out_pages.push(PreparedPage {
                    blob,
                    width,
                    height,
                    source_bytes: sub_source_bytes.unwrap_or(out_len),
                    bytes: out_len,
                    color: !bw,
                    format: "jpg".into(),
                    psnr: 99.0,
                    chapter: chapter_slot.take(),
                    source_page_index,
                    was_split,
                    was_webtoon_sliced,
                    has_rst_marker: false,
                });
                out_pre.push(pre);
            } else if bw && !is_cover {
                let luma = rgb_to_luma(&sub_rgb);
                drop(sub_rgb);
                let (page, pre) = finish_luma_subpage(
                    luma,
                    LumaSubpageCtx {
                        index,
                        sub_idx,
                        width,
                        height,
                        source_bytes: sub_source_bytes,
                        chapter: chapter_slot.take(),
                        source_page_index,
                        was_split,
                        was_webtoon_sliced,
                        options,
                        cleaned_scan: false,
                        resized: false,
                        apply_rainbow: false,
                        needs_gamma,
                        needs_sharpen,
                        orig_is_l8: orig_color == ImgColorType::L8,
                        passthrough_ref: None,
                        label,
                        spool,
                    },
                    &mut original_opt,
                    decode_buf,
                )?;
                out_pages.push(page);
                out_pre.push(pre);
            } else {
                if needs_gamma {
                    apply_gamma_rgb(&mut sub_rgb, options.comic_gamma_pct);
                }
                if needs_sharpen {
                    sharpen_rgb(&mut sub_rgb, options.comic_sharpen.amount());
                }
                let pre =
                    compute_derived_from_rgb(&sub_rgb, index, sub_idx, options.derived, spool);
                let (blob, out_len, psnr) = if let Some(ref tiled) = pre.hdv_tiles {
                    drop(sub_rgb);
                    let cover_sd = if index == 0 && sub_idx == 0 {
                        tiled.sd_fallback.0.clone()
                    } else {
                        MediaBlob::Memory(Vec::new())
                    };
                    (cover_sd, tiled.total_bytes(), 99.0)
                } else {
                    let (bytes, score) =
                        encode_jpeg_with_guard_into(&sub_rgb, false, 95, label, decode_buf)?;
                    drop(sub_rgb);
                    let out_len = bytes.len() as u64;
                    let blob = store_or_passthrough_blob(bytes, None, spool, false)?;
                    (blob, out_len, score)
                };
                out_pages.push(PreparedPage {
                    blob,
                    width,
                    height,
                    source_bytes: sub_source_bytes.unwrap_or(out_len),
                    bytes: out_len,
                    color: !bw,
                    format: "jpg".into(),
                    psnr,
                    chapter: chapter_slot.take(),
                    source_page_index,
                    was_split,
                    was_webtoon_sliced,
                    has_rst_marker: false,
                });
                out_pre.push(pre);
            }
        } else if bw && !is_cover {
            let luma = rgb_to_luma(&sub_rgb);
            drop(sub_rgb);
            let (page, pre) = finish_luma_subpage(
                luma,
                LumaSubpageCtx {
                    index,
                    sub_idx,
                    width,
                    height,
                    source_bytes: sub_source_bytes,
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
                    orig_is_l8: orig_color == ImgColorType::L8,
                    passthrough_ref,
                    label,
                    spool,
                },
                &mut original_opt,
                decode_buf,
            )?;
            out_pages.push(page);
            out_pre.push(pre);
        } else {
            // Color page (or cover page): preserve full RGB color with Kaleido 3 / Clarity / 4:4:4
            let paper_cast = if options.clean_scans && !is_cover {
                detect_vintage_newsprint_cast(&sub_rgb, is_cover)
            } else {
                VintagePaperCast::default()
            };
            let is_kaleido_interior =
                options.compress && options.kindle_model.is_color() && !is_cover;
            let adaptive_vibrance = if needs_color_profile {
                compute_adaptive_vibrance_scale(&sub_rgb)
            } else {
                1.0
            };
            let enhance_params = RgbEnhanceParams {
                color_profile: if needs_color_profile {
                    resolved_profile
                } else {
                    ColorProfile::Standard
                },
                clarity_strength: if needs_clarity {
                    if is_cover { 0.34 } else { 0.30 }
                } else {
                    0.0
                },
                gamma_pct: options.comic_gamma_pct,
                paper_cast,
                soft_proof: PreviewSoftProof::Off,
                adaptive_vibrance,
                chroma_denoise: is_kaleido_interior,
                equiluminant_pop: is_kaleido_interior,
            };
            let sharpen_amt = if needs_sharpen {
                options.comic_sharpen.amount()
            } else if is_cover && resized {
                0.24
            } else {
                0.0
            };
            let enhanced_rgb = !enhance_params.is_noop();
            if enhanced_rgb || apply_rainbow || sharpen_amt > 0.001 {
                if enhanced_rgb {
                    original_opt = None;
                }
                if !crate::gpu::try_postprocess_rgb_gpu(
                    &mut sub_rgb,
                    apply_rainbow,
                    enhance_params,
                    sharpen_amt,
                ) {
                    if apply_rainbow {
                        erase_rainbow_rgb(&mut sub_rgb);
                    }
                    if enhanced_rgb {
                        enhance_rgb_fast(&mut sub_rgb, enhance_params);
                    }
                    if sharpen_amt > 0.001 {
                        sharpen_rgb(&mut sub_rgb, sharpen_amt);
                    }
                }
            }
            let can_passthrough_orig = !cleaned_scan
                && !apply_rainbow
                && !resized
                && !cover_trimmed
                && !enhanced_rgb
                && !needs_gamma
                && !needs_sharpen;
            let (page, pre) = finish_smart_color_encode(
                sub_rgb,
                SmartColorEncodeArgs {
                    index,
                    sub_idx,
                    is_cover,
                    bw,
                    source_bytes: sub_source_bytes,
                    chapter: chapter_slot.take(),
                    source_page_index,
                    was_split,
                    was_webtoon_sliced,
                    can_passthrough_orig,
                    options,
                    label,
                    spool,
                },
                &mut original_opt,
                decode_buf,
            )?;
            out_pages.push(page);
            out_pre.push(pre);
        }
    }

    Ok((out_pages, out_pre))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_single_page_rgb(
    index: usize,
    label: &Path,
    rgb: RgbImage,
    chapter: Option<String>,
    options: &ImageOptions,
    budget: &DecodeBudget,
    spool: Option<&Mutex<MediaSpool>>,
    decode_buf: &mut Vec<u8>,
) -> Result<(Vec<PreparedPage>, Vec<PrecomputedPageAssets>)> {
    let (peek_w, peek_h) = rgb.dimensions();
    if peek_w == 0 || peek_h == 0 {
        bail!("Image has zero dimensions: {}", label.display());
    }
    let can_slice_height =
        options.slice_webtoons && peek_w >= 64 && (peek_h as f32) / (peek_w as f32) >= 2.0;
    if peek_w > u16::MAX as u32 || (!can_slice_height && peek_h > u16::MAX as u32) {
        let name = label.file_name().unwrap_or_default().to_string_lossy();
        bail!("Page dimensions ({peek_w}×{peek_h}) exceed JPEG's 65,535 px limit: {name}");
    }
    let estimated_bytes = (peek_w as usize)
        .saturating_mul(peek_h as usize)
        .saturating_mul(6);
    let _permit = budget.acquire(estimated_bytes);
    prepare_decoded_rgb_pages(
        index,
        label,
        rgb,
        false,
        None,
        None,
        ImgColorType::Rgb8,
        None,
        None,
        chapter,
        options,
        spool,
        decode_buf,
    )
}
