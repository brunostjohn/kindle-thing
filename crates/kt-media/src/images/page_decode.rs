use super::analyze::{is_bw_page_for_model, is_bw_raw_for_model, rgb_to_luma};
use super::covers::peek_simple_jpeg_no_exif;
use super::jpeg_inspect::{into_flatten_to_rgb, is_baseline_jpeg};
use super::page_luma::prepare_decoded_luma_pages;
use super::page_rgb::prepare_decoded_rgb_pages;
use super::spool::{DecodeBudget, MediaBlob, MediaSpool, store_or_passthrough_blob};
use super::types::{DerivedAssetRequest, ImageOptions, PassthroughSourceRef, PreparedPage};
use crate::filters::convert_icc_to_srgb_in_place;
use crate::panels::detect_panels_from_luma;
use crate::tiles::{
    PrecomputedPageAssets, generate_hdv_tiles_from_luma, generate_hdv_tiles_from_rgb,
    generate_page_thumbnail_from_luma, generate_page_thumbnail_from_rgb,
};
use anyhow::{Context, Result, bail};
use image::{
    ColorType as ImgColorType, DynamicImage, GrayImage, ImageDecoder, ImageFormat, ImageReader,
    RgbImage, metadata::Orientation,
};
use kt_core::settings::{ComicSharpen, SpreadMode};
use std::{io::Cursor, path::Path, sync::Mutex};
use zune_jpeg::{
    JpegDecoder,
    zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
};

pub(super) fn compute_derived_from_luma(
    luma: &[u8],
    width: u32,
    height: u32,
    index: usize,
    sub_idx: usize,
    derived: DerivedAssetRequest,
    spool: Option<&Mutex<MediaSpool>>,
) -> PrecomputedPageAssets {
    let thumbnail_jpeg = if derived.thumbnails {
        generate_page_thumbnail_from_luma(luma, width, height, spool)
    } else {
        None
    };
    let panels = if derived.guided_view {
        Some(detect_panels_from_luma(luma, width, height, derived.rtl))
    } else {
        None
    };
    let hdv_tiles = if derived.needs_hdv_for(index, sub_idx, width, height) {
        let tile_edge = derived.effective_tile_size();
        generate_hdv_tiles_from_luma(
            luma,
            width,
            height,
            tile_edge,
            tile_edge,
            derived.hdv_tile_padding,
            spool,
        )
    } else {
        None
    };
    PrecomputedPageAssets {
        thumbnail_jpeg,
        panels,
        hdv_tiles,
    }
}

pub(super) fn compute_derived_from_rgb(
    rgb: &RgbImage,
    index: usize,
    sub_idx: usize,
    derived: DerivedAssetRequest,
    spool: Option<&Mutex<MediaSpool>>,
) -> PrecomputedPageAssets {
    let (width, height) = rgb.dimensions();
    let thumbnail_jpeg = if derived.thumbnails {
        generate_page_thumbnail_from_rgb(rgb, spool)
    } else {
        None
    };
    let panels = if derived.guided_view {
        Some(crate::panels::detect_panels_from_rgb(rgb, derived.rtl))
    } else {
        None
    };
    let hdv_tiles = if derived.needs_hdv_for(index, sub_idx, width, height) {
        let tile_edge = derived.effective_tile_size();
        generate_hdv_tiles_from_rgb(rgb, tile_edge, tile_edge, derived.hdv_tile_padding, spool)
    } else {
        None
    };
    PrecomputedPageAssets {
        thumbnail_jpeg,
        panels,
        hdv_tiles,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_single_page_bytes(
    index: usize,
    label: &Path,
    original: Vec<u8>,
    passthrough_ref: Option<&PassthroughSourceRef>,
    chapter: Option<String>,
    options: &ImageOptions,
    budget: &DecodeBudget,
    spool: Option<&Mutex<MediaSpool>>,
    decode_buf: &mut Vec<u8>,
) -> Result<(Vec<PreparedPage>, Vec<PrecomputedPageAssets>)> {
    let source_bytes = original.len() as u64;

    // Ultra-fast direct `zune-jpeg` path when compressing standard 1-ch/3-ch JPEGs without EXIF
    // orientation or Adobe color transforms: skips `ImageReader`, EXIF parsing, and `DynamicImage`
    // zero-initialized double-buffer allocation while invoking the exact same `zune-jpeg` decoder.
    if options.compress
        && let Some((peek_w, peek_h, comps)) = peek_simple_jpeg_no_exif(&original)
    {
        let can_slice_height =
            options.slice_webtoons && peek_w >= 64 && (peek_h as f32) / (peek_w as f32) >= 2.0;
        if peek_w > u16::MAX as u32 || (!can_slice_height && peek_h > u16::MAX as u32) {
            let name = label.file_name().unwrap_or_default().to_string_lossy();
            bail!("Page dimensions ({peek_w}×{peek_h}) exceed JPEG's 65,535 px limit: {name}");
        }
        let estimated_bytes = (peek_w as usize)
            .saturating_mul(peek_h as usize)
            .saturating_mul(if comps == 1 && index > 0 { 2 } else { 4 });
        let _permit = budget.acquire(estimated_bytes);

        let want_luma = comps == 1 && index > 0;
        let out_cs = if want_luma {
            ColorSpace::Luma
        } else {
            ColorSpace::RGB
        };
        let opts = DecoderOptions::default()
            .jpeg_set_out_colorspace(out_cs)
            .set_max_width(u16::MAX as usize)
            .set_max_height(u16::MAX as usize);
        let mut zdec = JpegDecoder::new_with_options(ZCursor::new(&original), opts);
        let expected = (peek_w as usize)
            .saturating_mul(peek_h as usize)
            .saturating_mul(if want_luma { 1 } else { 3 });
        // Reuse the worker's warm decode buffer (`decode_into`) so 16 cores never contend on
        // OS `mmap`/`munmap` kernel page locks for 15–23 MB decoded page frames!
        let decoded_ok = if expected > 0 && expected <= 96 * 1024 * 1024 {
            if decode_buf.len() < expected {
                decode_buf.resize(expected, 0);
            }
            zdec.decode_into(&mut decode_buf[..expected]).is_ok()
        } else {
            false
        };
        if decoded_ok {
            if want_luma {
                // Move `decode_buf` directly into `GrayImage` (zero 2–8 MB `.to_vec()` clone!).
                let mut moved = std::mem::take(decode_buf);
                moved.truncate(expected);
                if let Some(gray) = GrayImage::from_raw(peek_w, peek_h, moved) {
                    return prepare_decoded_luma_pages(
                        index,
                        label,
                        gray,
                        false,
                        source_bytes,
                        Some(ImageFormat::Jpeg),
                        Some(original),
                        passthrough_ref,
                        chapter,
                        options,
                        spool,
                        decode_buf,
                    );
                }
            } else {
                let raw_slice = &decode_buf[..expected];
                // Early NEON B&W handoff straight from the warm `decode_buf` (ZERO 23 MB RGB alloc
                // or `munmap` on RGB-encoded manga pages!).
                let has_icc =
                    comps == 3 && crate::filters::extract_icc_profile(&original).is_some();
                if index > 0
                    && !has_icc
                    && is_bw_raw_for_model(raw_slice, options.kindle_model.is_color())
                {
                    let px_count = (peek_w as usize).saturating_mul(peek_h as usize);
                    let mut luma_vec = vec![0u8; px_count];
                    crate::simd::rgb_to_luma_simd(raw_slice, &mut luma_vec);
                    if let Some(gray) = GrayImage::from_raw(peek_w, peek_h, luma_vec) {
                        return prepare_decoded_luma_pages(
                            index,
                            label,
                            gray,
                            true,
                            source_bytes,
                            Some(ImageFormat::Jpeg),
                            None,
                            None,
                            chapter,
                            options,
                            spool,
                            decode_buf,
                        );
                    }
                }
                let mut owned = std::mem::take(decode_buf);
                owned.truncate(expected);
                if let Some(mut rgb) = RgbImage::from_raw(peek_w, peek_h, owned) {
                    let orig_color = if comps == 1 {
                        ImgColorType::L8
                    } else {
                        ImgColorType::Rgb8
                    };
                    let icc_converted =
                        comps == 3 && convert_icc_to_srgb_in_place(&mut rgb, &original);
                    if index > 0
                        && icc_converted
                        && is_bw_raw_for_model(rgb.as_raw(), options.kindle_model.is_color())
                        && let Some(gray) = GrayImage::from_raw(peek_w, peek_h, rgb_to_luma(&rgb))
                    {
                        let old = rgb.into_raw();
                        if old.capacity() <= 64 * 1024 * 1024 {
                            *decode_buf = old;
                        }
                        return prepare_decoded_luma_pages(
                            index,
                            label,
                            gray,
                            true,
                            source_bytes,
                            Some(ImageFormat::Jpeg),
                            None,
                            None,
                            chapter,
                            options,
                            spool,
                            decode_buf,
                        );
                    }
                    return prepare_decoded_rgb_pages(
                        index,
                        label,
                        rgb,
                        icc_converted,
                        Some(source_bytes),
                        Some(ImageFormat::Jpeg),
                        orig_color,
                        Some(original),
                        passthrough_ref,
                        chapter,
                        options,
                        spool,
                        decode_buf,
                    );
                }
            }
        }
    }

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

    let can_slice_height =
        options.slice_webtoons && peek_w >= 64 && (peek_h as f32) / (peek_w as f32) >= 2.0;
    if peek_w > u16::MAX as u32 || (!can_slice_height && peek_h > u16::MAX as u32) {
        let name = label.file_name().unwrap_or_default().to_string_lossy();
        bail!("Page dimensions ({peek_w}×{peek_h}) exceed JPEG's 65,535 px limit: {name}");
    }

    // Zero-decode fast path: when compression, sharpening, and gamma are off and the source is
    // already a baseline RGB/grayscale JPEG with no orientation, spread, or webtoon transforms
    // needed, keep `original` byte-exact (or zero-copy `MediaBlob::Spool` for Folder/CBT).
    // When Stage 2 derived assets are requested, decode `original` ONCE right here in Stage 1
    // while it is already in RAM instead of writing to spool and re-decoding in Stage 2.
    let needs_sharpen = options.comic_sharpen != ComicSharpen::Off;
    let needs_gamma = options.comic_gamma_pct != 0 && options.comic_gamma_pct != 100;
    let needs_spread = index > 0
        && options.spread_mode != SpreadMode::Keep
        && peek_w >= 128
        && (peek_w as f32) / (peek_h as f32) >= 1.25;
    let needs_slice = options.slice_webtoons
        && peek_w >= 64
        && (peek_h as f32) / (peek_w as f32) >= if index > 0 { 2.0 } else { 3.0 };
    if !options.compress
        && !needs_sharpen
        && !needs_gamma
        && orientation == Orientation::NoTransforms
        && !needs_spread
        && !needs_slice
        && src_format == Some(ImageFormat::Jpeg)
        && matches!(orig_color, ImgColorType::Rgb8 | ImgColorType::L8)
        && is_baseline_jpeg(&original)
    {
        let need_thumb = options.derived.thumbnails;
        let need_panels = options.derived.guided_view;
        let need_hdv = options.derived.needs_hdv_for(index, 0, peek_w, peek_h);

        let pre = if need_thumb || need_panels || need_hdv {
            let est = (peek_w as usize)
                .saturating_mul(peek_h as usize)
                .saturating_mul(if orig_color == ImgColorType::L8 { 2 } else { 4 });
            let _permit = budget.acquire(est);
            let decoded = DynamicImage::from_decoder(decoder)
                .with_context(|| format!("Couldn't load image pixels for {}", label.display()))?;
            match decoded {
                DynamicImage::ImageLuma8(gray) => compute_derived_from_luma(
                    gray.as_raw(),
                    peek_w,
                    peek_h,
                    index,
                    0,
                    options.derived,
                    spool,
                ),
                other => {
                    let rgb = into_flatten_to_rgb(other);
                    compute_derived_from_rgb(&rgb, index, 0, options.derived, spool)
                }
            }
        } else {
            drop(decoder);
            PrecomputedPageAssets::default()
        };

        // `is_baseline_jpeg(&original)` already proved there are no DRI/RST markers.
        let (blob, out_len) = if let Some(ref tiled) = pre.hdv_tiles {
            drop(original);
            let cover_sd = if index == 0 {
                tiled.sd_fallback.0.clone()
            } else {
                MediaBlob::Memory(Vec::new())
            };
            (cover_sd, tiled.total_bytes())
        } else {
            let out_len = original.len() as u64;
            let blob = store_or_passthrough_blob(original, passthrough_ref, spool, true)?;
            (blob, out_len)
        };
        return Ok((
            vec![PreparedPage {
                blob,
                width: peek_w,
                height: peek_h,
                source_bytes,
                bytes: out_len,
                color: orig_color != ImgColorType::L8,
                format: "jpg".into(),
                psnr: 99.0,
                chapter,
                source_page_index: index.saturating_add(options.trim_leading_pages),
                was_split: false,
                was_webtoon_sliced: false,
                has_rst_marker: false,
            }],
            vec![pre],
        ));
    }

    let estimated_bytes = (peek_w as usize)
        .saturating_mul(peek_h as usize)
        .saturating_mul(if orig_color == ImgColorType::L8 && index > 0 {
            3
        } else {
            8
        });
    let _permit = budget.acquire(estimated_bytes);

    let mut decoded = DynamicImage::from_decoder(decoder)
        .with_context(|| format!("Couldn't load image pixels for {}", label.display()))?;
    if orientation != Orientation::NoTransforms {
        decoded.apply_orientation(orientation);
    }
    let transformed = orientation != Orientation::NoTransforms;

    // Native 1-channel GrayImage pipeline for L8 interior pages (skips RGB expansion,
    // `is_bw_page_for_model`, and `rgb_to_luma` completely; covers stay on the RGB path).
    if index > 0
        && let DynamicImage::ImageLuma8(gray) = decoded
    {
        return prepare_decoded_luma_pages(
            index,
            label,
            gray,
            transformed,
            source_bytes,
            src_format,
            Some(original),
            passthrough_ref,
            chapter,
            options,
            spool,
            decode_buf,
        );
    }

    let mut rgb = into_flatten_to_rgb(decoded);
    let icc_converted = convert_icc_to_srgb_in_place(&mut rgb, &original);
    if options.compress
        && index > 0
        && is_bw_page_for_model(&rgb, options.kindle_model.is_color())
        && let Some(gray) = GrayImage::from_raw(rgb.width(), rgb.height(), rgb_to_luma(&rgb))
    {
        drop(rgb);
        return prepare_decoded_luma_pages(
            index,
            label,
            gray,
            true,
            source_bytes,
            src_format,
            None,
            None,
            chapter,
            options,
            spool,
            decode_buf,
        );
    }
    prepare_decoded_rgb_pages(
        index,
        label,
        rgb,
        transformed || icc_converted,
        Some(source_bytes),
        src_format,
        orig_color,
        Some(original),
        passthrough_ref,
        chapter,
        options,
        spool,
        decode_buf,
    )
}
