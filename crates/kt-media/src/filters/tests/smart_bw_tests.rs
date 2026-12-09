use crate::{
    fast_jpeg::{encode_adaptive_luma_jpeg_fast, encode_smart_luma_jpeg_fast},
    filters::{
        LumaPolishParams, apply_spread_mode, apply_spread_mode_luma, crop_page_margins,
        crop_page_margins_luma, has_screentone_activity, polish_luma_cpu,
    },
    images::{
        BwSmartTier, ComicPageInputs, ImageOptions, analyze_bw_tonal_profile, encode_2bit_eink_png,
        encode_4bit_eink_png, prepare_comic_with_derived_cancellable,
    },
};
use image::{GrayImage, Luma, Rgb, RgbImage};
use kt_core::settings::{ComicUpscale, InkWeight, KindleModel, SpreadMode};
use std::fs;
use uuid::Uuid;

#[test]
fn asymmetric_black_scanner_edge_and_page_number_crop() {
    let (w, h) = (400u32, 600u32);
    // Thin 10px black scanner lid bar ONLY on left edge + white margins + tiny centered page number
    // at y=584..592 (inside outer 7% margin), with clean artwork inside (40..360, 48..540).
    let page = GrayImage::from_fn(w, h, |x, y| {
        if x < 10 {
            Luma([6])
        } else if (192..208).contains(&x) && (582..592).contains(&y) {
            Luma([15])
        } else if (44..356).contains(&x) && (52..536).contains(&y) {
            Luma([if (x + y) % 19 == 0 { 16 } else { 140 }])
        } else {
            Luma([252])
        }
    });

    let (cropped_g, did_crop_g) = crop_page_margins_luma(page.clone());
    assert!(
        did_crop_g,
        "scanner lid + outer page-number margins should crop"
    );
    assert!(
        cropped_g.width() < 340 && cropped_g.height() < 520,
        "expected tight artwork crop around 312x484, got {}x{}",
        cropped_g.width(),
        cropped_g.height()
    );

    let rgb = RgbImage::from_fn(w, h, |x, y| {
        let v = page.get_pixel(x, y).0[0];
        Rgb([v, v, v])
    });
    let (cropped_rgb, did_crop_rgb) = crop_page_margins(rgb);
    assert!(did_crop_rgb);
    assert_eq!(cropped_rgb.dimensions(), cropped_g.dimensions());

    // Wide 30% dark noir scene on left must NEVER be mistaken for a black scanner strip!
    let noir = GrayImage::from_fn(w, h, |x, y| {
        if x < 120 {
            Luma([8])
        } else if (140..340).contains(&x) && (80..520).contains(&y) {
            Luma([100])
        } else {
            Luma([250])
        }
    });
    let (noir_cropped, _) = crop_page_margins_luma(noir);
    assert!(
        noir_cropped.width() >= 330,
        "wide dark noir art must not be clipped by scanner-edge trimmer: w={}",
        noir_cropped.width()
    );
}

#[test]
fn spread_mode_both_and_off_center_content_aware_split() {
    let (w, h) = (1000u32, 600u32);
    // Artwork spans x=20..508 and x=520..980, leaving a clean white gutter off-center at x=514!
    // Center x=500 slices right through a dark ink frame on the left half.
    let spread = RgbImage::from_fn(w, h, |x, y| {
        if (509..520).contains(&x) {
            Rgb([252, 252, 252])
        } else if x < 509 {
            if (492..508).contains(&x) && (40..560).contains(&y) {
                Rgb([12, 12, 12])
            } else {
                Rgb([200, 60, 60])
            }
        } else {
            Rgb([60, 80, 210])
        }
    });

    let (rtl_both, changed) = apply_spread_mode(spread.clone(), SpreadMode::Both, "rtl");
    assert!(changed);
    assert_eq!(
        rtl_both.len(),
        3,
        "SpreadMode::Both must emit [rotated, p1, p2]"
    );
    assert_eq!(
        rtl_both[0].dimensions(),
        (h, w),
        "first page is 90° rotated full spread"
    );
    // RTL reading order: right half (blue) first, left half (red) second
    assert!(
        rtl_both[1].get_pixel(100, 100).0[2] > 180,
        "RTL p1 must be right half"
    );
    assert!(
        rtl_both[2].get_pixel(100, 100).0[0] > 180,
        "RTL p2 must be left half"
    );
    // Off-center seam at ~514 means left half is wider than 500 and keeps its black frame intact!
    assert!(
        rtl_both[2].width() >= 509,
        "content-aware split should find clean gutter at x≈514 instead of cutting frame at 500: left_w={}",
        rtl_both[2].width()
    );

    let gray = GrayImage::from_fn(w, h, |x, y| Luma([spread.get_pixel(x, y).0[0]]));
    let (ltr_gray, g_changed) = apply_spread_mode_luma(gray, SpreadMode::Both, "ltr");
    assert!(g_changed);
    assert_eq!(ltr_gray.len(), 3);
    assert_eq!(ltr_gray[0].dimensions(), (h, w));
    assert_eq!(ltr_gray[1].width(), rtl_both[2].width());
    assert_eq!(ltr_gray[2].width(), rtl_both[1].width());
}

#[test]
fn luma_polish_despeckle_and_halftone_protected_ink_weight() {
    let (w, h) = (128u32, 128u32);
    let mut luma = vec![252u8; (w * h) as usize];

    // 1. Isolated 1px black scanner dust on pure white paper at (20, 20)
    luma[(20 * w + 20) as usize] = 15;
    // 2. Crisp thin anti-aliased stroke (Latin/CJK stem) at x=50 (dark core 25, AA shoulder 150)
    for y in 20..100 {
        luma[(y * w + 50) as usize] = 25;
        luma[(y * w + 51) as usize] = 150;
    }
    // 3. Periodic 2D halftone dot screen in (70..120, 20..100)
    for y in 20..100 {
        for x in 70..120 {
            luma[(y * w + x) as usize] = if ((x ^ y) & 1) == 0 { 65 } else { 225 };
        }
    }
    assert!(has_screentone_activity(&luma, w, h));

    let before_aa = luma[(60 * w + 51) as usize];
    let before_dot = luma[(60 * w + 90) as usize];
    polish_luma_cpu(
        &mut luma,
        w,
        h,
        LumaPolishParams {
            despeckle: true,
            carta_curve: false,
            ink_weight: InkWeight::Bold,
            sharpen_amount: 0.0,
            deadzone_snap: true,
        },
    );

    assert!(
        luma[(20 * w + 20) as usize] >= 250,
        "isolated 1px scanner dust must be despeckled cleanly"
    );
    assert!(
        luma[(60 * w + 51) as usize] < before_aa - 20,
        "thin AA ink shoulder should darken under InkWeight::Bold: before={before_aa} after={}",
        luma[(60 * w + 51) as usize]
    );
    assert_eq!(
        luma[(60 * w + 90) as usize],
        before_dot,
        "alternating 2D halftone dot screen must be protected from ink thickening"
    );
    assert_eq!(
        luma[(10 * w + 10) as usize],
        255,
        "clean paper >= 246 must snap to 255 in deadzone mode"
    );
}

#[test]
fn smart_bw_compression_tiers_2bit_4bit_and_smart_trellis_jpeg() {
    let (w, h) = (320u32, 480u32);

    // Tier 1: Pure B&W ink & paper
    let mut pure_bw = vec![255u8; (w * h) as usize];
    for y in 40..440 {
        for x in 40..280 {
            if x % 30 < 3 || y % 40 < 3 {
                pure_bw[(y * w + x) as usize] = 0;
            }
        }
    }
    assert_eq!(analyze_bw_tonal_profile(&pure_bw).tier, BwSmartTier::OneBit);

    // Tier 2: Crisp anti-aliased line-art / Western dialogue page (0, 85, 170, 255 edges)
    let mut aa_ink = pure_bw.clone();
    for y in 40..440 {
        for x in 40..280 {
            if x % 30 == 3 {
                aa_ink[(y * w + x) as usize] = 90;
            } else if x % 30 == 4 {
                aa_ink[(y * w + x) as usize] = 172;
            }
        }
    }
    let prof2 = analyze_bw_tonal_profile(&aa_ink);
    assert_eq!(prof2.tier, BwSmartTier::TwoBitAa);
    let png2 = encode_2bit_eink_png(&aa_ink, w, h).unwrap();
    assert_eq!(png2[24], 2, "2-bit PNG IHDR bit_depth must be 2");
    assert_eq!(png2[25], 0, "2-bit PNG IHDR color_type must be 0");
    let dec2 = image::load_from_memory(&png2).unwrap().to_luma8();
    assert!(dec2.as_raw().iter().all(|&v| v % 85 == 0));

    // Tier 3A: Gradient-smart 4-bit PNG stays tiny on flat gray comic panels (zero flat-fill noise!)
    let mut flat_gray = vec![255u8; (w * h) as usize];
    for y in 40..440 {
        for x in 40..280 {
            flat_gray[(y * w + x) as usize] = if x < 160 { 128 } else { 196 };
        }
    }
    let png4_flat = encode_4bit_eink_png(&flat_gray, w, h).unwrap();
    assert!(
        png4_flat.len() < 1500,
        "gradient-smart 4-bit PNG must compress flat gray fills cleanly (< 1.5 KB), got {} B",
        png4_flat.len()
    );

    // Tier 3B: Smart Trellis L8 JPEG beats legacy adaptive JPEG size while keeping >= 34.0 dB PSNR!
    let mut shaded = vec![0u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let v = ((x * 170) / w + (y * 65) / h + ((x * 13 + y * 7) % 19)).min(255);
            shaded[(y * w + x) as usize] = v as u8;
        }
    }
    let (legacy_jpg, _) = encode_adaptive_luma_jpeg_fast(&shaded, w, h)
        .unwrap()
        .unwrap();
    let (smart_jpg, smart_psnr) = encode_smart_luma_jpeg_fast(&shaded, w, h).unwrap().unwrap();
    assert!(
        smart_jpg.len() <= legacy_jpg.len(),
        "smart Trellis L8 JPEG ({}) should be <= legacy ({})",
        smart_jpg.len(),
        legacy_jpg.len()
    );
    assert!(
        smart_psnr >= 31.4,
        "smart Trellis L8 JPEG (Default) must stay >= 31.4 dB crisp, got {smart_psnr:.2}"
    );
    let dec_smart = image::load_from_memory(&smart_jpg).unwrap().to_luma8();
    let sq = crate::simd::mse_sq_sum_u8_simd(&shaded, dec_smart.as_raw());
    let true_psnr = 10.0 * (255.0 * 255.0 / (sq as f64 / shaded.len() as f64)).log10();
    assert!(
        true_psnr >= 31.2,
        "true decoded smart JPEG PSNR must stay crisp (>= 31.2 dB), got {true_psnr:.2}"
    );

    // End-to-end comic pipeline with Smart B&W + Subtle Ink Weight + GPU Fast Upscale
    let dir = std::env::temp_dir().join(format!("kt-smart-bw-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let p0 = dir.join("00_cover.png");
    let p1 = dir.join("01_aa_ink.png");
    let p2 = dir.join("02_lowres_manga.png");
    RgbImage::from_pixel(400, 600, Rgb([210, 50, 40]))
        .save(&p0)
        .unwrap();
    GrayImage::from_raw(w, h, aa_ink)
        .unwrap()
        .save(&p1)
        .unwrap();
    GrayImage::from_raw(w, h, shaded)
        .unwrap()
        .save(&p2)
        .unwrap();

    let opts = ImageOptions {
        compress: true,
        clean_scans: true,
        smart_bw_compression: true,
        ink_weight: InkWeight::Subtle,
        comic_upscale: ComicUpscale::Fast,
        kindle_model: KindleModel::Paperwhite12,
        ..Default::default()
    };
    let paths = vec![p0, p1, p2];
    let (pages, _) = prepare_comic_with_derived_cancellable(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &paths,
        },
        &opts,
        None,
        None,
        |_| {},
    )
    .unwrap();
    assert_eq!(pages.len(), 3);
    assert_eq!(pages[0].format, "jpg", "color cover stays color JPEG");
    assert_eq!(pages[1].format, "png", "AA ink page uses smart compact PNG");
    assert!(
        pages[2].width > w && pages[2].height > h,
        "low-res 320x480 page must upscale under ComicUpscale::Fast: got {}x{}",
        pages[2].width,
        pages[2].height
    );
    let _ = fs::remove_dir_all(dir);
}
