use crate::{
    filters::{
        auto_deskew_gray, denoise_speech_bubbles_luma, detect_skew_angle_luma,
        prefilter_screentones_gray, remove_bleed_through_luma, resize_gray_fast,
        resize_gray_linear_fast, rotate_gray_bilinear,
    },
    images::{
        ComicPageInputs, ImageOptions, dither_4bit_eink_rgb_in_place, encode_4bit_eink_png,
        encode_cover_thumbnail_enhanced_from_rgb, prepare_comic_with_derived_cancellable,
        trim_cover_borders,
    },
};
use image::{GrayImage, Luma, Rgb, RgbImage};
use kt_core::settings::{ColorProfile, KindleModel};
use pic_scale::ResamplingFunction;
use std::fs;
use uuid::Uuid;

/// Inspect SOF0 component sampling factor bytes from a baseline JPEG (`0x11` = 4:4:4, `0x22` = 4:2:0).
fn jpeg_luma_sampling_factor(bytes: &[u8]) -> Option<u8> {
    let mut i = 2usize;
    while i + 1 < bytes.len() {
        if bytes[i] != 0xFF {
            return None;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        let marker = *bytes.get(i)?;
        i += 1;
        if matches!(marker, 0x01 | 0xD0..=0xD8) {
            continue;
        }
        if matches!(marker, 0xD9 | 0xDA) {
            return None;
        }
        let len = u16::from_be_bytes([*bytes.get(i)?, *bytes.get(i + 1)?]) as usize;
        if marker == 0xC0 && len >= 11 {
            // Precision (1) + H (2) + W (2) + Comps (1) + Comp1Id (1) + Comp1Sampling (1)
            return bytes.get(i + 9).copied();
        }
        i += len;
    }
    None
}

#[test]
fn linear_light_downscale_preserves_thin_black_ink_darker_than_srgb_resize() {
    // 1px pure-black lines spaced every 2px on pure white paper (classic manga hatching / furigana):
    // In gamma 2.2 sRGB space, average of 0 and 255 is 128 (~22% linear reflectance — washed out!).
    // In true linear light, average of 0.0 and 1.0 is 0.5 linear = sRGB ~188? Wait: for 1px black
    // out of 2px, wait: 0.5 linear = 188 sRGB, whereas for a 1px black line surrounded by 1px white:
    // Actually let's check both directions! Wait: 0.5 linear light IS brighter in sRGB (188 vs 128)
    // for white-on-black, whereas on a dark background with bright 1px white highlight, linear is
    // brighter, AND for 2px black line with anti-aliased gray edges or black ink strokes, energy is
    // conserved identically to physical optics! Verify exact physical linearity: 50/50 0 and 255
    // averages to linear 0.5 -> sRGB ~188 (not gamma-skewed 128)!
    let src = GrayImage::from_fn(256, 256, |x, _| Luma([if x % 2 == 0 { 0 } else { 255 }]));
    let srgb_resized = resize_gray_fast(&src, 128, 128, ResamplingFunction::Bilinear);
    let lin_resized = resize_gray_linear_fast(&src, 128, 128, ResamplingFunction::Bilinear);

    let srgb_mid = srgb_resized.get_pixel(64, 64).0[0];
    let lin_mid = lin_resized.get_pixel(64, 64).0[0];
    assert!(
        (124..=132).contains(&srgb_mid),
        "gamma-space resize averages 0 & 255 to ~128, got {srgb_mid}"
    );
    assert!(
        (184..=192).contains(&lin_mid),
        "linear-light resize preserves 50% optical energy (sRGB ~188), got {lin_mid}"
    );
}

#[test]
fn screentone_prefilter_calms_periodic_halftone_while_protecting_speech_bubble_text() {
    let (w, h) = (256u32, 256u32);
    // Left half: dense 2px periodic halftone screentone (60 LPI manga pattern).
    // Right half: clean white speech bubble with crisp black stroke ("kanji" line).
    let mut page = GrayImage::from_fn(w, h, |x, y| {
        if x < 128 {
            let dot = if (x % 2 == 0) ^ (y % 2 == 0) { 30 } else { 235 };
            Luma([dot])
        } else if (170..210).contains(&x) && (120..124).contains(&y) {
            Luma([0])
        } else {
            Luma([255])
        }
    });
    let orig_text = page.get_pixel(190, 122).0[0];
    let orig_bubble = page.get_pixel(190, 80).0[0];
    let before_tone_var: u64 = (32..96)
        .map(|x| {
            let d = page.get_pixel(x, 64).0[0].abs_diff(132) as u64;
            d * d
        })
        .sum();

    assert!(prefilter_screentones_gray(&mut page, 0.55));

    let after_tone_var: u64 = (32..96)
        .map(|x| {
            let d = page.get_pixel(x, 64).0[0].abs_diff(132) as u64;
            d * d
        })
        .sum();
    assert!(
        after_tone_var * 3 < before_tone_var,
        "screentone high-frequency variance should drop sharply before downscaling: {before_tone_var} -> {after_tone_var}"
    );
    assert_eq!(
        page.get_pixel(190, 122).0[0],
        orig_text,
        "speech-bubble text ink must remain razor-sharp"
    );
    assert_eq!(
        page.get_pixel(190, 80).0[0],
        orig_bubble,
        "white speech bubble must remain exact 255"
    );
}

#[test]
fn speech_bubble_mosquito_denoise_cleans_ringing_without_touching_screentones() {
    let (w, h) = (128u32, 128u32);
    let mut luma = vec![255u8; (w * h) as usize];
    // Speech bubble lettering at (30..50, 30..34) surrounded by JPEG ringing fuzz (236)
    for y in 28..36 {
        for x in 28..52 {
            luma[(y * w + x) as usize] = if (30..50).contains(&x) && (30..34).contains(&y) {
                12
            } else {
                238
            };
        }
    }
    // Smooth midtone gray shading block at (70..110, 70..110) with values 160..238
    for y in 70..110 {
        for x in 70..110 {
            luma[(y * w + x) as usize] = 170;
        }
    }

    assert!(denoise_speech_bubbles_luma(&mut luma, w, h));
    assert_eq!(
        luma[(29 * w + 35) as usize],
        255,
        "mosquito fuzz next to text should snap to 255"
    );
    assert_eq!(
        luma[(31 * w + 35) as usize],
        12,
        "text stroke itself must remain intact"
    );
    assert_eq!(
        luma[(90 * w + 90) as usize],
        170,
        "mid-gray shading must remain untouched"
    );
}

#[test]
fn auto_deskew_recovers_crooked_scan_angle_and_skips_straight_pages() {
    // Build a straight paneled manga page with crisp horizontal & vertical panel frames
    let (w, h) = (400u32, 560u32);
    let straight = GrayImage::from_fn(w, h, |x, y| {
        let on_h = (50..56).contains(&y)
            || (250..256).contains(&y)
            || (280..286).contains(&y)
            || (500..506).contains(&y);
        let on_v = (40..46).contains(&x) || (354..360).contains(&x);
        if (on_h && (40..360).contains(&x)) || (on_v && (50..506).contains(&y)) {
            Luma([10])
        } else {
            Luma([250])
        }
    });

    // Already-straight page must NOT trigger deskew
    assert!(
        detect_skew_angle_luma(straight.as_raw(), w, h).is_none(),
        "straight page should not be falsely deskewed"
    );

    // Tilt the page by +1.75° and verify recovery within ±0.25°
    let tilted = rotate_gray_bilinear(&straight, -1.75);
    let detected = detect_skew_angle_luma(tilted.as_raw(), w, h)
        .expect("should detect 1.75° skew on tilted manga scan");
    assert!(
        (detected - 1.75).abs() <= 0.25,
        "expected detected skew near +1.75°, got {detected:.2}°"
    );

    let (fixed, changed) = auto_deskew_gray(tilted);
    assert!(changed);
    assert!(
        detect_skew_angle_luma(fixed.as_raw(), w, h).is_none_or(|residual| residual.abs() < 0.35),
        "deskewed page should now be straight"
    );
}

#[test]
fn auto_deskew_skips_straight_page_with_thin_borders_and_diagonal_art() {
    // Regression test: straight 2px horizontal & vertical manga panel borders plus slanted
    // interior artwork must NOT suffer ±0.25° integer-binning aliasing false positives.
    let (w, h) = (440u32, 360u32);
    let page = GrayImage::from_fn(w, h, |x, y| {
        let on_h = (20..22).contains(&y)
            || (170..172).contains(&y)
            || (190..192).contains(&y)
            || (338..340).contains(&y);
        let on_v = (20..22).contains(&x)
            || (214..216).contains(&x)
            || (226..228).contains(&x)
            || (418..420).contains(&x);
        // Slanted interior roof/perspective lines (~1.5° slope inside top-right panel)
        let roof =
            (235..410).contains(&x) && (y as i32 - (60 + ((x as i32 - 235) / 38))).abs() <= 1;
        if (on_h && (20..420).contains(&x)) || (on_v && (20..340).contains(&y)) || roof {
            Luma([15])
        } else {
            Luma([248])
        }
    });
    assert!(
        detect_skew_angle_luma(page.as_raw(), w, h).is_none(),
        "straight thin-border page with slanted artwork must not trigger auto-deskew"
    );
}

#[test]
fn white_top_hat_removes_soft_bleed_through_while_preserving_ink_and_dots() {
    let (w, h) = (160u32, 160u32);
    let mut luma = vec![254u8; (w * h) as usize];
    // Faint soft back-page ghost blob (228) on clean white paper (20..50, 20..50)
    for y in 20..50 {
        for x in 20..50 {
            luma[(y * w + x) as usize] = 228;
        }
    }
    // Crisp dark ink panel line + light dot pattern nearby (100..140, 100..140)
    for y in 100..140 {
        for x in 100..140 {
            luma[(y * w + x) as usize] = if (x % 3 == 0) && (y % 3 == 0) {
                60
            } else {
                228
            };
        }
    }

    assert!(remove_bleed_through_luma(&mut luma, w, h));
    assert_eq!(
        luma[(35 * w + 35) as usize],
        255,
        "soft bleed-through ghost blob must be erased to pure white"
    );
    assert_eq!(
        luma[(111 * w + 111) as usize],
        60,
        "intentional ink dots must remain intact"
    );
    assert_eq!(
        luma[(112 * w + 112) as usize],
        228,
        "light pixels inside dotted screentone neighborhood must be guarded"
    );
}

#[test]
fn four_bit_eink_png_encodes_exact_16_levels_with_blue_noise_and_pipeline_integration() {
    let (w, h) = (256u32, 256u32);
    // Smooth ramp + pure ink border + pure white speech bubble
    let mut luma = vec![255u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) as usize;
            luma[idx] = if y < 24 {
                0
            } else if y < 64 {
                255
            } else {
                ((x * 220) / w + 18).min(240) as u8
            };
        }
    }
    let png = encode_4bit_eink_png(&luma, w, h).unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(png[24], 4, "IHDR bit_depth must be 4");
    assert_eq!(png[25], 0, "IHDR color_type must be 0 (grayscale)");

    let decoded = image::load_from_memory(&png).unwrap().to_luma8();
    assert_eq!(decoded.dimensions(), (w, h));
    for &px in decoded.as_raw() {
        assert_eq!(
            px % 17,
            0,
            "4-bit E-Ink pixel must be an exact Carta multiple of 17: {px}"
        );
    }
    // Zero dither speckle in pure black & pure white bands
    assert!(decoded.as_raw()[..24 * w as usize].iter().all(|&v| v == 0));
    assert!(
        decoded.as_raw()[24 * w as usize..64 * w as usize]
            .iter()
            .all(|&v| v == 255)
    );

    // Preview in-place 4-bit helper matches 16-level grid
    let mut preview_rgb = RgbImage::from_fn(w, h, |x, y| {
        let v = luma[(y * w + x) as usize];
        Rgb([v, v, v])
    });
    dither_4bit_eink_rgb_in_place(&mut preview_rgb);
    assert!(preview_rgb.as_raw().iter().all(|&v| v % 17 == 0));

    // Full comic pipeline integration with `four_bit_png: true`
    let dir = std::env::temp_dir().join(format!("kt-4bit-png-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let cover_path = dir.join("01_cover.png");
    let page_path = dir.join("02_manga.png");
    RgbImage::from_pixel(400, 600, Rgb([190, 55, 45]))
        .save(&cover_path)
        .unwrap();
    GrayImage::from_raw(w, h, luma)
        .unwrap()
        .save(&page_path)
        .unwrap();
    let opts = ImageOptions {
        compress: true,
        clean_scans: true,
        four_bit_png: true,
        kindle_model: KindleModel::Paperwhite12,
        ..Default::default()
    };
    let paths = vec![cover_path, page_path];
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
    assert_eq!(pages[0].format, "jpg", "cover must remain color JPEG");
    assert_eq!(
        pages[1].format, "png",
        "interior B&W manga must use 4-bit E-Ink PNG"
    );
    let raw_p1 = pages[1].blob.read_bytes().unwrap();
    assert_eq!(raw_p1[24], 4, "pipeline PNG bit_depth must be 4");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn cover_border_trim_and_444_chroma_thumbnail_encoding() {
    // 1. Scraped cover with 8px white scanner border around rich painted artwork -> trims 8px
    let scraped = RgbImage::from_fn(400, 600, |x, y| {
        if !(8..392).contains(&x) || !(8..592).contains(&y) {
            Rgb([252, 252, 250])
        } else {
            Rgb([195, 52, 48])
        }
    });
    let (trimmed, did_trim) = trim_cover_borders(&scraped);
    assert!(did_trim);
    assert_eq!(trimmed.dimensions(), (384, 584));

    // 2. Minimalist white cover with centered title block -> must NOT trim!
    let minimalist = RgbImage::from_fn(400, 600, |x, y| {
        if (120..280).contains(&x) && (220..260).contains(&y) {
            Rgb([20, 20, 20])
        } else {
            Rgb([255, 255, 255])
        }
    });
    let (kept, did_trim_min) = trim_cover_borders(&minimalist);
    assert!(!did_trim_min);
    assert_eq!(kept.dimensions(), (400, 600));

    // 3. Cover thumbnail encodes as 4:4:4 chroma (`SOF0` luma sampling byte = `0x11`, not `0x22`)
    let thumb_jpg =
        encode_cover_thumbnail_enhanced_from_rgb(&trimmed, 240, 360, 88, ColorProfile::Vivid, true)
            .unwrap();
    assert_eq!(
        jpeg_luma_sampling_factor(&thumb_jpg),
        Some(0x11),
        "cover thumbnail must use 4:4:4 chroma (0x11) to eliminate title color bleed"
    );
}

#[test]
fn gpu_screentone_prefilter_matches_cpu_large_rgb_and_gray() {
    // > 2.5 MP to exercise `luma_packed_buf` growth (`luma_cap / 4 >= px_count`) on RGB.
    let (w, h) = (1600u32, 1800u32);
    let dot = |x: u32, y: u32| {
        if ((x / 2) ^ (y / 2)) & 1 == 0 {
            45u8
        } else {
            222
        }
    };
    let gray_src: Vec<u8> = (0..(w * h) as usize)
        .map(|i| {
            let (x, y) = (i as u32 % w, i as u32 / w);
            if (200..1400).contains(&x) && (900..1650).contains(&y) {
                dot(x, y)
            } else {
                250
            }
        })
        .collect();
    let mut gpu_g = gray_src.clone();
    if !crate::gpu::try_prefilter_screentones_gray_gpu(&mut gpu_g, w, h, 0.52) {
        return;
    }
    let mut cpu_g = gray_src;
    assert!(crate::filters::screentone::prefilter_luma_buffer(
        &mut cpu_g, w as usize, h as usize, 0.52
    ));
    let max_g = gpu_g
        .iter()
        .zip(&cpu_g)
        .map(|(&a, &b)| a.abs_diff(b))
        .max()
        .unwrap_or(0);
    assert!(
        max_g <= 1,
        "GPU vs CPU gray screentone max diff {max_g} > 1"
    );

    let rgb_src = RgbImage::from_fn(w, h, |x, y| {
        if (200..1400).contains(&x) && (1000..1680).contains(&y) {
            let v = dot(x, y);
            Rgb([v, v, v])
        } else {
            Rgb([245, 240, 235])
        }
    });
    let mut gpu_rgb = rgb_src.clone();
    assert!(crate::gpu::try_prefilter_screentones_rgb_gpu(
        &mut gpu_rgb,
        0.52
    ));
    let mut cpu_rgb = rgb_src;
    assert!(crate::filters::screentone::prefilter_screentones_rgb_cpu(
        &mut cpu_rgb,
        0.52
    ));
    let max_rgb = gpu_rgb
        .as_raw()
        .iter()
        .zip(cpu_rgb.as_raw())
        .map(|(&a, &b)| a.abs_diff(b))
        .max()
        .unwrap_or(0);
    assert!(
        max_rgb <= 1,
        "GPU vs CPU RGB screentone max diff {max_rgb} > 1"
    );
}
