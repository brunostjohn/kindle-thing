use super::super::{
    ComicPageInputs, DerivedAssetRequest, ImageOptions, is_baseline_jpeg,
    prepare_comic_with_derived_cancellable, try_encode_color_palette_png,
};
use super::make_temp_dir;
use crate::{
    fast_jpeg::{
        encode_adaptive_luma_jpeg_fast, encode_rgb_jpeg_fast, encode_smart_luma_jpeg_with_profile,
        encode_smart_rgb_jpeg_with_profile,
    },
    images::palette_bw::{
        encode_custom_4bit_bw_plte_png, encode_optimal_2bit_bw_png, find_optimal_2bit_bw_palette,
        find_optimal_4bit_bw_palette, luma_histogram,
    },
};
use image::{Rgb, RgbImage};
use jpeg_encoder::SamplingFactor;
use kt_core::settings::{KindleModel, SmartCompressionProfile};
use std::fs;

fn rgb_psnr(a: &RgbImage, b: &RgbImage) -> f64 {
    let sq = crate::simd::mse_sq_sum_u8_simd(a.as_raw(), b.as_raw());
    if sq == 0 {
        return 99.0;
    }
    let mse = sq as f64 / a.as_raw().len() as f64;
    10.0 * (255.0 * 255.0 / mse).log10()
}

#[test]
fn spatially_adaptive_trellis_and_psycho_dqt_beat_legacy_luma_and_rgb() {
    // 1. Mixed manga page: crisp white speech bubble + ink lettering + busy screentone backdrop
    let (w, h) = (512u32, 512u32);
    let mut manga = vec![252u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) as usize;
            if (64..220).contains(&x) && (64..220).contains(&y) {
                // Speech bubble with crisp thin dark text strokes
                let stroke = ((x - 64) % 14 < 2) && ((y - 64) % 22 < 12);
                manga[idx] = if stroke { 12 } else { 255 };
            } else {
                // Dense textured halftone + shading background
                let base = 100 + ((x * 90) / w) as i32;
                let dot = if ((x ^ y) & 1) == 0 { 26 } else { -26 };
                manga[idx] = (base + dot).clamp(0, 255) as u8;
            }
        }
    }
    let (legacy, _) = encode_adaptive_luma_jpeg_fast(&manga, w, h)
        .unwrap()
        .unwrap();
    let (crisp, crisp_psnr) =
        encode_smart_luma_jpeg_with_profile(&manga, w, h, SmartCompressionProfile::Crisp)
            .unwrap()
            .unwrap();
    let (balanced, bal_psnr) =
        encode_smart_luma_jpeg_with_profile(&manga, w, h, SmartCompressionProfile::Default)
            .unwrap()
            .unwrap();
    let (compact, comp_psnr) =
        encode_smart_luma_jpeg_with_profile(&manga, w, h, SmartCompressionProfile::Compact)
            .unwrap()
            .unwrap();
    assert!(is_baseline_jpeg(&crisp) && is_baseline_jpeg(&balanced) && is_baseline_jpeg(&compact));
    assert!(
        crisp.len() * 100 <= legacy.len() * 92,
        "Crisp trellis + psycho DQT ({} B) should save >= 8% over legacy ({} B)",
        crisp.len(),
        legacy.len()
    );
    assert!(
        compact.len() <= balanced.len() && balanced.len() <= crisp.len(),
        "expected Compact ({}) <= Default ({}) <= Crisp ({})",
        compact.len(),
        balanced.len(),
        crisp.len()
    );
    assert!(
        crisp_psnr >= 34.0,
        "Crisp expected >= 34.0 dB, got {crisp_psnr:.2}"
    );
    assert!(
        bal_psnr >= 28.9,
        "Default expected >= 28.9 dB, got {bal_psnr:.2}"
    );
    assert!(
        comp_psnr >= 25.4,
        "Compact expected >= 25.4 dB, got {comp_psnr:.2}"
    );

    // Verify speech-bubble lettering region stays ultra-crisp in Crisp & Default
    let dec = image::load_from_memory(&crisp).unwrap().to_luma8();
    let mut text_sq = 0u64;
    let mut text_n = 0u64;
    for y in 64..220 {
        for x in 64..220 {
            let d = manga[(y * w + x) as usize].abs_diff(dec.get_pixel(x, y).0[0]) as u64;
            text_sq += d * d;
            text_n += 1;
        }
    }
    let text_psnr = 10.0 * (255.0 * 255.0 / (text_sq as f64 / text_n as f64)).log10();
    assert!(
        text_psnr >= 35.0,
        "text/speech-bubble region must remain razor-sharp (>= 35 dB), got {text_psnr:.2}"
    );

    // 2. Color comic page: Smart RGB (box 4:2:0 + psycho DQT + trellis + 2-pass Huffman) beats
    //    legacy fixed-Huffman RGB JPEG cleanly AND orders Compact <= Default <= Crisp.
    let color = RgbImage::from_fn(512, 512, |x, y| {
        if (40..200).contains(&x) && (40..200).contains(&y) {
            if (x % 16) < 2 {
                Rgb([15, 15, 15])
            } else {
                Rgb([255, 255, 255])
            }
        } else {
            let r = (180 + ((x * 60) / 512)) as u8;
            let g = (50 + ((y * 140) / 512)) as u8;
            let b = (90 + ((((x / 4) ^ (y / 4)) & 15) * 4)) as u8;
            Rgb([r, g, b])
        }
    });
    let legacy_rgb =
        encode_rgb_jpeg_fast(color.as_raw(), 512, 512, 90, SamplingFactor::F_2_2).unwrap();
    let (k_crisp, k_crisp_psnr) = encode_smart_rgb_jpeg_with_profile(
        color.as_raw(),
        512,
        512,
        90,
        true,
        SmartCompressionProfile::Crisp,
    )
    .unwrap();
    let (k_def, _) = encode_smart_rgb_jpeg_with_profile(
        color.as_raw(),
        512,
        512,
        90,
        true,
        SmartCompressionProfile::Default,
    )
    .unwrap();
    let (k_comp, _) = encode_smart_rgb_jpeg_with_profile(
        color.as_raw(),
        512,
        512,
        90,
        true,
        SmartCompressionProfile::Compact,
    )
    .unwrap();
    assert!(is_baseline_jpeg(&k_crisp) && is_baseline_jpeg(&k_def) && is_baseline_jpeg(&k_comp));
    assert!(k_crisp_psnr >= 34.0);
    assert!(k_comp.len() <= k_def.len() && k_def.len() <= k_crisp.len());
    assert!(
        k_crisp.len() * 100 <= legacy_rgb.len() * 88,
        "Smart Kaleido RGB ({} B) should save >= 12% over legacy 4:2:0 ({} B)",
        k_crisp.len(),
        legacy_rgb.len()
    );
    let dec_k = image::load_from_memory(&k_crisp).unwrap().to_rgb8();
    assert!(rgb_psnr(&color, &dec_k) >= 34.0);
}

#[test]
fn custom_bw_plte_palettes_upgrade_nonlinear_2bit_and_dark_noir_4bit() {
    let (w, h) = (320u32, 480u32);

    // Non-linear 4-shade manga page (`0, 140, 210, 255` — NOT fixed `0, 85, 170, 255`!)
    let mut nonlin = vec![255u8; (w * h) as usize];
    for y in 20..460 {
        for x in 20..300 {
            let v = if x < 40 || y < 40 {
                0
            } else if x < 160 {
                140
            } else {
                210
            };
            nonlin[(y * w + x) as usize] = v;
        }
    }
    let (hist, total) = luma_histogram(&nonlin);
    let opt2 = find_optimal_2bit_bw_palette(&hist, total);
    assert!(
        !opt2.use_linear_gray,
        "non-linear tones [0,140,210,255] should select custom PLTE"
    );
    assert!(opt2.psnr_db >= 45.0, "got {:.2} dB", opt2.psnr_db);
    let png2 = encode_optimal_2bit_bw_png(&nonlin, w, h, opt2).unwrap();
    assert_eq!(png2[24], 2, "IHDR bit_depth must be 2");
    assert_eq!(png2[25], 3, "IHDR color_type must be 3 (PLTE)");
    let dec2 = image::load_from_memory(&png2).unwrap().to_luma8();
    let max_diff = nonlin
        .iter()
        .zip(dec2.as_raw().iter())
        .map(|(&a, &b)| a.abs_diff(b))
        .max()
        .unwrap_or(0);
    assert!(
        max_diff <= 2,
        "custom 2-bit PLTE must reconstruct non-linear shades within <=2 LSB, got {max_diff}"
    );

    // Dark noir B&W page whose grays cluster tightly in `0..=64` (linear 4-bit wastes 12 levels!)
    let mut noir = vec![0u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            noir[(y * w + x) as usize] = ((x * 60) / w + (y & 3)) as u8;
        }
    }
    let (hist_n, total_n) = luma_histogram(&noir);
    let shades4 = find_optimal_4bit_bw_palette(&hist_n, total_n)
        .expect("dark noir clustered histogram must beat linear 4-bit by >= 1.5 dB");
    let png4 = encode_custom_4bit_bw_plte_png(&noir, w, h, shades4).unwrap();
    assert_eq!(png4[24], 4, "IHDR bit_depth must be 4");
    assert_eq!(png4[25], 3, "IHDR color_type must be 3 (PLTE)");
    let dec4 = image::load_from_memory(&png4).unwrap().to_luma8();
    let sq = crate::simd::mse_sq_sum_u8_simd(&noir, dec4.as_raw());
    let psnr4 = 10.0 * (255.0 * 255.0 / (sq as f64 / noir.len() as f64)).log10();
    assert!(
        psnr4 >= 44.0,
        "custom 4-bit noir PLTE PSNR too low: {psnr4:.2}"
    );
}

#[test]
fn color_plte_png_compresses_cel_shaded_comics_and_bypasses_hdv_tiling() {
    // 1. Flat cel-shaded Western comic / webtoon panel (8 colors, crisp speech bubble + lettering)
    let cel = RgbImage::from_fn(400, 400, |x, y| {
        if (30..160).contains(&x) && (30..130).contains(&y) {
            if (x % 12 < 2) && (y % 18 < 10) {
                Rgb([0, 0, 0])
            } else {
                Rgb([255, 255, 255])
            }
        } else if y < 200 {
            Rgb([42, 138, 224])
        } else if x < 200 {
            Rgb([228, 64, 52])
        } else {
            Rgb([246, 202, 58])
        }
    });
    let png = try_encode_color_palette_png(&cel)
        .unwrap()
        .expect("cel-shaded comic must produce crisp PLTE PNG");
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(png[24], 4, "<=16 colors should pack into 4-bit PLTE");
    assert_eq!(png[25], 3, "IHDR color_type must be 3 (PLTE)");
    let dec = image::load_from_memory(&png).unwrap().to_rgb8();
    assert_eq!(
        dec.as_raw(),
        cel.as_raw(),
        "<=16 colors must be 100% lossless"
    );

    // 2. Verify GPU palette mapper matches exact CPU perceptual nearest-color (when GPU present)
    let pal = vec![
        [0, 0, 0],
        [255, 255, 255],
        [42, 138, 224],
        [228, 64, 52],
        [246, 202, 58],
    ];
    if let Some((gpu_idx, gpu_sq)) =
        crate::gpu::try_palette_map_rgb_gpu(cel.as_raw(), 400, 400, &pal)
    {
        assert_eq!(
            gpu_sq, 0,
            "exact palette must yield zero RGB squared error on GPU"
        );
        assert_eq!(gpu_idx.len(), 400 * 400);
        for (i, &k) in gpu_idx.iter().enumerate() {
            assert_eq!(
                pal[k as usize],
                [
                    cel.as_raw()[i * 3],
                    cel.as_raw()[i * 3 + 1],
                    cel.as_raw()[i * 3 + 2]
                ]
            );
        }
    }

    // 3. Continuous-tone noisy photographic rainbow must be rejected (no posterization!)
    let photo = RgbImage::from_fn(256, 256, |x, y| {
        let r = ((x * 255) / 256) as u8;
        let g = ((y * 255) / 256) as u8;
        let b = (((x * 3 + y * 5) ^ (x.wrapping_mul(17))) & 0xFF) as u8;
        Rgb([r, g, b])
    });
    assert!(
        try_encode_color_palette_png(&photo).unwrap().is_none(),
        "continuous-tone high-entropy color photo must skip PLTE PNG"
    );

    // 4. End-to-end Scribe Colorsoft (>1920px HDV): crisp cel-shaded webtoon page wins as single
    //    PLTE PNG and skips all 20 HDV tiles completely!
    let dir = make_temp_dir("color-plte-hdv");
    let cover_p = dir.join("00_cover.png");
    let webtoon_p = dir.join("01_cel_page.png");
    RgbImage::from_pixel(400, 600, Rgb([210, 50, 40]))
        .save(&cover_p)
        .unwrap();
    let big_cel = RgbImage::from_fn(1600, 2200, |x, y| {
        if (200..700).contains(&x) && (200..600).contains(&y) {
            if x % 24 < 3 {
                Rgb([0, 0, 0])
            } else {
                Rgb([255, 255, 255])
            }
        } else if y < 1100 {
            Rgb([46, 144, 226])
        } else {
            Rgb([238, 194, 52])
        }
    });
    big_cel.save(&webtoon_p).unwrap();

    let opts = ImageOptions {
        compress: true,
        smart_bw_compression: true,
        kindle_model: KindleModel::ScribeColorsoft,
        derived: DerivedAssetRequest {
            thumbnails: true,
            guided_view: false,
            rtl: false,
            hdv_tiles: true,
            hdv_threshold: 1920,
            hdv_tile_size: 512,
            hdv_tile_padding: 4,
        },
        ..Default::default()
    };
    let paths = vec![cover_p, webtoon_p];
    let (pages, pre) = prepare_comic_with_derived_cancellable(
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
    assert_eq!(
        pages[1].format, "png",
        "cel-shaded >1920px page must pick single crisp PLTE PNG"
    );
    assert!(pages[1].color);
    assert!(
        pre[1].hdv_tiles.is_none(),
        "winning PLTE PNG must bypass 20-tile HDV duplication completely"
    );
    assert!(
        pages[1].bytes < 25_000,
        "cel-shaded 1600x2200 page should compress under 25 KB as PLTE PNG, got {} B",
        pages[1].bytes
    );
    let _ = fs::remove_dir_all(dir);
}
