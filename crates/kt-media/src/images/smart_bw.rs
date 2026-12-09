//! Crispness-first Smart Per-Page B&W Compression (`1-bit` / `2-bit AA` / `4-bit Gradient-Smart`
//! / `Smart Trellis L8 JPEG`) + shared comic upscale dimension & dispatch helpers.

use super::{
    encode::encode_smart_luma_jpeg,
    jpeg_inspect::is_baseline_jpeg,
    page_decode::compute_derived_from_luma,
    palette_bw::encode_smart_bw_png_candidate,
    spool::{MediaBlob, MediaSpool, store_or_passthrough_blob},
    types::{
        ImageOptions, PreparedPage, target_dimensions_for_model,
        target_upscale_dimensions_for_model,
    },
};
use crate::{
    filters::{
        LumaPolishParams, apply_clarity_luma, apply_eink_ink_curve_luma,
        denoise_speech_bubbles_luma, erase_rainbow_luma, has_screentone_activity,
        is_light_paper_bw_page, polish_luma_cpu, prefilter_screentones_gray,
        prefilter_screentones_rgb, remove_bleed_through_luma, resize_gray_linear_fast,
        resize_rgb_linear_fast, upscale_comic_gray, upscale_comic_rgb,
    },
    tiles::PrecomputedPageAssets,
};
use anyhow::Result;
use image::{GrayImage, RgbImage};
use kt_core::settings::{ComicUpscale, InkWeight, SmartCompressionProfile};
use pic_scale::ResamplingFunction;
use std::{path::Path, sync::Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BwSmartTier {
    /// Pure B&W line art / title / divider page -> 1-bit Grayscale PNG (`bit_depth=1`).
    OneBit,
    /// Crisp anti-aliased line art / dialogue / Western B&W ink -> 2-bit AA Grayscale PNG (`bit_depth=2`).
    TwoBitAa,
    /// Screentone manga or continuous-tone B&W comic -> race Gradient-Smart 4-bit PNG vs Smart Trellis JPEG.
    FourBitVsJpeg,
}

#[derive(Clone, Copy, Debug)]
pub struct BwTonalProfile {
    pub non_bw_permille: u32,
    pub rich_midtone_permille: u32,
    pub psnr_1bit_db: f64,
    pub psnr_2bit_db: f64,
    pub tier: BwSmartTier,
}

/// Fast (< 0.15 ms) tonal classifier deciding the crispest, smallest lossless/near-lossless
/// encoding tier for an 8-bit grayscale comic or manga page using the default profile.
pub fn analyze_bw_tonal_profile(luma: &[u8]) -> BwTonalProfile {
    analyze_bw_tonal_profile_for(luma, SmartCompressionProfile::Default)
}

/// Profile-aware tonal classifier (`Default` / `Crisp` / `Compact`).
pub fn analyze_bw_tonal_profile_for(
    luma: &[u8],
    profile: SmartCompressionProfile,
) -> BwTonalProfile {
    if luma.is_empty() {
        return BwTonalProfile {
            non_bw_permille: 0,
            rich_midtone_permille: 0,
            psnr_1bit_db: 99.0,
            psnr_2bit_db: 99.0,
            tier: BwSmartTier::OneBit,
        };
    }
    let step = if luma.len() > 2_000_000 { 2 } else { 1 };
    let mut total: u64 = 0;
    let mut non_bw: u64 = 0;
    let mut rich_midtone: u64 = 0;
    let mut sq1: u64 = 0;
    let mut sq2: u64 = 0;

    for &v in luma.iter().step_by(step) {
        total += 1;
        let q1: u8 = if v >= 128 { 255 } else { 0 };
        let d1 = u64::from(v.abs_diff(q1));
        sq1 += d1 * d1;

        let q2: u8 = if v < 43 {
            0
        } else if v < 128 {
            85
        } else if v < 213 {
            170
        } else {
            255
        };
        let d2 = u64::from(v.abs_diff(q2));
        sq2 += d2 * d2;

        if v > 12 && v < 243 {
            non_bw += 1;
            let near_aa = (68..=102).contains(&v) || (153..=187).contains(&v);
            if !near_aa {
                rich_midtone += 1;
            }
        }
    }

    let non_bw_permille = ((non_bw * 1000) / total.max(1)) as u32;
    let rich_midtone_permille = ((rich_midtone * 1000) / total.max(1)) as u32;
    let psnr = |sq: u64| -> f64 {
        if sq == 0 {
            99.0
        } else {
            let mse = sq as f64 / total.max(1) as f64;
            10.0 * (255.0 * 255.0 / mse).log10()
        }
    };
    let psnr_1bit_db = psnr(sq1);
    let psnr_2bit_db = psnr(sq2);

    let (max_1b, min_1b_db, max_2b, min_2b_db) = match profile {
        SmartCompressionProfile::Default => (8, 34.0, 45, 33.5),
        SmartCompressionProfile::Crisp => (4, 36.0, 22, 35.5),
        SmartCompressionProfile::Compact => (18, 31.0, 85, 30.5),
    };
    let tier = if non_bw_permille <= max_1b && psnr_1bit_db >= min_1b_db {
        BwSmartTier::OneBit
    } else if rich_midtone_permille <= max_2b && psnr_2bit_db >= min_2b_db {
        BwSmartTier::TwoBitAa
    } else {
        BwSmartTier::FourBitVsJpeg
    };

    BwTonalProfile {
        non_bw_permille,
        rich_midtone_permille,
        psnr_1bit_db,
        psnr_2bit_db,
        tier,
    }
}

/// Run the fused B&W cleanup + GPU/CPU 2D-FFT Screentone/Rainbow + Clarity + Luma Polish pass.
/// Returns `(luma_modified, sharpen_handled)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn postprocess_luma_subpage(
    luma: &mut [u8],
    width: u32,
    height: u32,
    is_interior: bool,
    cleaned_scan: bool,
    resized: bool,
    apply_rainbow: bool,
    needs_gamma: bool,
    needs_sharpen: bool,
    options: &ImageOptions,
) -> (bool, bool) {
    let mut luma_modified = cleaned_scan;
    if options.compress && options.clean_scans && is_interior {
        if remove_bleed_through_luma(luma, width, height) {
            luma_modified = true;
        }
        if denoise_speech_bubbles_luma(luma, width, height) {
            luma_modified = true;
        }
        if (luma_modified || resized) && apply_eink_ink_curve_luma(luma) {
            luma_modified = true;
        }
    }
    let apply_clarity = options.compress && options.local_contrast && !options.one_bit_bw;
    let smart_features = options.smart_bw_compression || options.ink_weight != InkWeight::Off;
    let adaptive_screentone_fft = options.compress
        && options.clean_scans
        && is_interior
        && smart_features
        && has_screentone_activity(luma, width, height);
    let fuse_sharpen = needs_sharpen && !needs_gamma;
    let polish = LumaPolishParams {
        despeckle: options.compress && options.clean_scans && is_interior && smart_features,
        carta_curve: options.compress
            && options.clean_scans
            && is_interior
            && !options.kindle_model.is_color()
            && !needs_gamma
            && options.ink_weight != InkWeight::Off
            && is_light_paper_bw_page(luma),
        ink_weight: if options.compress && is_interior {
            options.ink_weight
        } else {
            InkWeight::Off
        },
        sharpen_amount: if fuse_sharpen {
            options.comic_sharpen.amount()
        } else {
            0.0
        },
        deadzone_snap: options.compress
            && is_interior
            && (options.smart_bw_compression || options.four_bit_png || options.one_bit_bw),
    };
    let mut sharpen_handled = false;
    if apply_rainbow || adaptive_screentone_fft || apply_clarity || !polish.is_noop() {
        let clarity_amt = if apply_clarity { 0.24 } else { 0.0 };
        if !crate::gpu::try_postprocess_luma_full_gpu(
            luma,
            width,
            height,
            apply_rainbow,
            adaptive_screentone_fft,
            clarity_amt,
            polish,
        ) {
            if apply_rainbow {
                erase_rainbow_luma(luma, width, height);
            }
            if apply_clarity {
                apply_clarity_luma(luma, width, height, 0.24);
            }
            if !polish.is_noop() {
                polish_luma_cpu(luma, width, height, polish);
            }
        }
        sharpen_handled = fuse_sharpen;
        luma_modified = true;
    }
    (luma_modified, sharpen_handled)
}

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
        let up = upscale_comic_rgb(&img, uw, uh, options.comic_upscale);
        let raw = img.into_raw();
        if raw.capacity() > decode_buf.capacity() && raw.capacity() <= 64 * 1024 * 1024 {
            *decode_buf = raw;
        }
        return (up, true);
    }
    (img, false)
}

/// Resize (downscale with screentone prefilter, or upscale with GPU Fast / ONNX AI 2×) a grayscale
/// page to match `options.kindle_model`. Returns `(img, resized)`.
pub(super) fn resize_or_upscale_gray(
    mut img: GrayImage,
    options: &ImageOptions,
) -> (GrayImage, bool) {
    if !options.compress {
        return (img, false);
    }
    let (w, h) = img.dimensions();
    if let Some((nw, nh)) = target_dimensions_for_model(w, h, options.kindle_model) {
        let scale = (nw as f32 / w as f32).min(nh as f32 / h as f32);
        if scale <= 0.90 {
            prefilter_screentones_gray(&mut img, scale);
        }
        return (
            resize_gray_linear_fast(&img, nw, nh, ResamplingFunction::CatmullRom),
            true,
        );
    }
    if options.comic_upscale != ComicUpscale::Off
        && let Some((uw, uh)) = target_upscale_dimensions_for_model(w, h, options.kindle_model)
    {
        return (
            upscale_comic_gray(&img, uw, uh, options.comic_upscale),
            true,
        );
    }
    (img, false)
}

pub(super) struct SmartBwEncodeArgs<'a> {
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
    pub(super) can_passthrough_orig: bool,
    pub(super) label: &'a Path,
    pub(super) spool: Option<&'a Mutex<MediaSpool>>,
}

fn build_bw_page(
    args: SmartBwEncodeArgs<'_>,
    blob: MediaBlob,
    bytes: u64,
    format: &str,
    psnr: f64,
) -> PreparedPage {
    PreparedPage {
        blob,
        width: args.width,
        height: args.height,
        source_bytes: args.source_bytes.unwrap_or(bytes),
        bytes,
        color: false,
        format: format.into(),
        psnr,
        chapter: args.chapter,
        source_page_index: args.source_page_index,
        was_split: args.was_split,
        was_webtoon_sliced: args.was_webtoon_sliced,
        has_rst_marker: false,
    }
}

/// Crispness-first Smart B&W per-page encoder (`1-bit` / `2-bit AA` / `4-bit Gradient-Smart` /
/// `Smart Trellis L8 JPEG`). Picks the smallest artifact-free format and avoids lossy 20-tile
/// HDV JPEG slicing whenever a crisp compact E-Ink PNG wins.
pub(super) fn finish_smart_bw_encode(
    luma: Vec<u8>,
    args: SmartBwEncodeArgs<'_>,
    original_opt: &mut Option<Vec<u8>>,
) -> Result<(PreparedPage, PrecomputedPageAssets)> {
    let comp = args.options.smart_compression_profile;
    let profile = analyze_bw_tonal_profile_for(&luma, comp);
    let pixel_count = u64::from(args.width).saturating_mul(u64::from(args.height));
    let (png_bytes, effective_tier) =
        encode_smart_bw_png_candidate(&luma, args.width, args.height, profile.tier, comp)?;

    let png_ratio_pct: usize = match (comp, effective_tier) {
        (SmartCompressionProfile::Crisp, BwSmartTier::OneBit | BwSmartTier::TwoBitAa) => 118,
        (SmartCompressionProfile::Crisp, BwSmartTier::FourBitVsJpeg) => 112,
        (SmartCompressionProfile::Default, BwSmartTier::OneBit | BwSmartTier::TwoBitAa) => 104,
        (SmartCompressionProfile::Default, BwSmartTier::FourBitVsJpeg) => 100,
        (SmartCompressionProfile::Compact, BwSmartTier::OneBit | BwSmartTier::TwoBitAa) => 100,
        (SmartCompressionProfile::Compact, BwSmartTier::FourBitVsJpeg) => 94,
    };
    let fast_div: u64 = match (comp, effective_tier) {
        (_, BwSmartTier::OneBit) => 28,
        (SmartCompressionProfile::Crisp, BwSmartTier::TwoBitAa) => 32,
        (_, BwSmartTier::TwoBitAa) => 36,
        (SmartCompressionProfile::Crisp, BwSmartTier::FourBitVsJpeg) => 48,
        (SmartCompressionProfile::Default, BwSmartTier::FourBitVsJpeg) => 56,
        (SmartCompressionProfile::Compact, BwSmartTier::FourBitVsJpeg) => 66,
    };

    let orig_len_opt = if args.can_passthrough_orig
        && !args
            .options
            .derived
            .needs_hdv_for(args.index, args.sub_idx, args.width, args.height)
    {
        original_opt
            .as_ref()
            .filter(|o| is_baseline_jpeg(o))
            .map(|o| o.len())
    } else {
        None
    };

    let passthrough_beats_png = orig_len_opt.is_some_and(|orig_len| {
        png_bytes.len().saturating_mul(100) > orig_len.saturating_mul(png_ratio_pct)
    });

    if !passthrough_beats_png && (png_bytes.len() as u64).saturating_mul(fast_div) < pixel_count {
        let mut derived_no_hdv = args.options.derived;
        derived_no_hdv.hdv_tiles = false;
        let pre = compute_derived_from_luma(
            &luma,
            args.width,
            args.height,
            args.index,
            args.sub_idx,
            derived_no_hdv,
            args.spool,
        );
        drop(luma);
        let _ = original_opt.take();
        let out_len = png_bytes.len() as u64;
        let blob = store_or_passthrough_blob(png_bytes, None, args.spool, false)?;
        return Ok((build_bw_page(args, blob, out_len, "png", 99.0), pre));
    }

    let mut pre = compute_derived_from_luma(
        &luma,
        args.width,
        args.height,
        args.index,
        args.sub_idx,
        args.options.derived,
        args.spool,
    );

    if let Some(ref tiled) = pre.hdv_tiles {
        let hdv_len = tiled.total_bytes();
        if (png_bytes.len() as u64).saturating_mul(100)
            <= hdv_len.saturating_mul(png_ratio_pct as u64)
        {
            pre.hdv_tiles = None;
            drop(luma);
            let _ = original_opt.take();
            let out_len = png_bytes.len() as u64;
            let blob = store_or_passthrough_blob(png_bytes, None, args.spool, false)?;
            return Ok((build_bw_page(args, blob, out_len, "png", 99.0), pre));
        }
        drop(luma);
        let _ = original_opt.take();
        return Ok((
            build_bw_page(args, MediaBlob::Memory(Vec::new()), hdv_len, "jpg", 99.0),
            pre,
        ));
    }

    let (mut jpg_bytes, mut score) =
        encode_smart_luma_jpeg(&luma, args.width, args.height, comp, args.label)?;
    drop(luma);
    if args.can_passthrough_orig
        && let Some(orig) = original_opt.take()
        && orig.len() <= jpg_bytes.len()
        && is_baseline_jpeg(&orig)
    {
        jpg_bytes = orig;
        score = 99.0;
    }

    let (blob, out_len, final_psnr, fmt) =
        if png_bytes.len().saturating_mul(100) <= jpg_bytes.len().saturating_mul(png_ratio_pct) {
            let len = png_bytes.len() as u64;
            let b = store_or_passthrough_blob(png_bytes, None, args.spool, false)?;
            (b, len, 99.0, "png")
        } else {
            let len = jpg_bytes.len() as u64;
            let b = store_or_passthrough_blob(jpg_bytes, None, args.spool, false)?;
            (b, len, score, "jpg")
        };

    Ok((build_bw_page(args, blob, out_len, fmt, final_psnr), pre))
}
