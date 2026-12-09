use crate::{
    fast_jpeg::{
        encode_rgb_jpeg_fast, encode_smart_luma_jpeg_with_profile,
        encode_smart_rgb_jpeg_with_profile,
    },
    filters::{
        compute_adaptive_vibrance_scale, cross_bilateral_chroma_rgb_cpu,
        equiluminant_luma_pop_rgb_cpu,
    },
    images::{color_png::try_encode_color_palette_png_for_profile, encode_4bit_eink_png},
    tiles::generate_hdv_tiles_from_rgb,
};
use image::{Rgb, RgbImage};
use jpeg_encoder::SamplingFactor;
use kt_core::settings::SmartCompressionProfile;

fn decode_jpeg_rgb(bytes: &[u8]) -> RgbImage {
    image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg)
        .expect("valid Baseline SOF0 JPEG")
        .to_rgb8()
}

fn jpeg_component_count(bytes: &[u8]) -> u8 {
    let mut i = 2usize;
    while i + 4 < bytes.len() {
        if bytes[i] != 0xFF {
            break;
        }
        let marker = bytes[i + 1];
        if marker == 0xC0 || marker == 0xC2 {
            return bytes[i + 9];
        }
        let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
        i += 2 + len;
    }
    0
}

#[test]
fn sharp_yuv_reduces_black_ink_over_red_color_bleed_vs_naive_420() {
    // 128×128 vivid red panel crossed by 1px & 2px pure-black comic outlines
    let mut img = RgbImage::from_pixel(128, 128, Rgb([235, 22, 22]));
    for y in 0..128 {
        for x in 0..128 {
            if x % 16 == 1 || y % 16 == 1 {
                img.put_pixel(x, y, Rgb([0, 0, 0]));
            }
        }
    }
    let naive = encode_rgb_jpeg_fast(img.as_raw(), 128, 128, 86, SamplingFactor::F_2_2).unwrap();
    let (smart, _) = encode_smart_rgb_jpeg_with_profile(
        img.as_raw(),
        128,
        128,
        90,
        true,
        SmartCompressionProfile::Default,
    )
    .unwrap();
    let dec_naive = decode_jpeg_rgb(&naive);
    let dec_smart = decode_jpeg_rgb(&smart);

    let mut naive_ink_leak: u64 = 0;
    let mut smart_ink_leak: u64 = 0;
    let mut naive_red_drop: u64 = 0;
    let mut smart_red_drop: u64 = 0;
    for y in 4..124 {
        for x in 4..124 {
            let orig = img.get_pixel(x, y).0;
            let dn = dec_naive.get_pixel(x, y).0;
            let ds = dec_smart.get_pixel(x, y).0;
            if orig == [0, 0, 0] {
                naive_ink_leak += u64::from(dn[0]);
                smart_ink_leak += u64::from(ds[0]);
            } else if (x % 16 == 0 || x % 16 == 2) && orig[0] > 200 {
                naive_red_drop += u64::from(orig[0].saturating_sub(dn[0]));
                smart_red_drop += u64::from(orig[0].saturating_sub(ds[0]));
            }
        }
    }
    assert!(
        smart_ink_leak < naive_ink_leak || smart_red_drop < naive_red_drop,
        "SharpYUV should improve ink-over-red accuracy (ink leak {smart_ink_leak} vs {naive_ink_leak}, red drop {smart_red_drop} vs {naive_red_drop})"
    );
}

#[test]
fn neutral_mcu_chroma_gate_locks_speech_bubbles_to_exact_white() {
    // 256×256 comic page: vivid outer border, white speech bubble with realistic ±2 alternating
    // JPEG ringing on the left half, and an intentional pale cream wall [253, 250, 242] on the
    // right half that must NOT be bleached into 16×16 pure-white MCU squares.
    let mut img = RgbImage::from_fn(256, 256, |x, y| {
        if (64..128).contains(&x) && (64..192).contains(&y) {
            if ((x >> 1) + (y >> 1)) % 2 == 0 {
                Rgb([253, 252, 255])
            } else {
                Rgb([254, 255, 252])
            }
        } else if (128..192).contains(&x) && (64..192).contains(&y) {
            Rgb([253, 250, 242])
        } else if (x + y) % 2 == 0 {
            Rgb([30, 120, 235])
        } else {
            Rgb([220, 45, 55])
        }
    });
    cross_bilateral_chroma_rgb_cpu(&mut img);
    let (jpg, _) = encode_smart_rgb_jpeg_with_profile(
        img.as_raw(),
        256,
        256,
        90,
        true,
        SmartCompressionProfile::Default,
    )
    .unwrap();
    let dec = decode_jpeg_rgb(&jpg);
    for y in 80..176 {
        for x in 80..112 {
            let p = dec.get_pixel(x, y).0;
            assert_eq!(
                p,
                [255, 255, 255],
                "Speech bubble interior ({x},{y}) must decode to exact pure-Carta white, got {p:?}"
            );
        }
    }
    let cream = dec.get_pixel(160, 128).0;
    assert!(
        cream[0] > cream[2] + 4,
        "Intentional pale cream wall must stay warm without 16×16 MCU bleaching, got {cream:?}"
    );
}

#[test]
fn kaleido_opt_cross_bilateral_equiluminant_pop_and_adaptive_vibrance() {
    // 1. Cross-bilateral chroma denoise scrubs flat color noise without bleeding into black ink.
    let mut cb_img = RgbImage::from_fn(64, 64, |x, y| {
        if (28..36).contains(&x) {
            Rgb([0, 0, 0])
        } else if (x + y) % 2 == 0 {
            Rgb([190, 90, 95])
        } else {
            Rgb([184, 96, 89])
        }
    });
    cross_bilateral_chroma_rgb_cpu(&mut cb_img);
    assert_eq!(
        cb_img.get_pixel(32, 32).0,
        [0, 0, 0],
        "Black ink line must stay exact (0,0,0)"
    );
    let p_a = cb_img.get_pixel(10, 10).0;
    let p_b = cb_img.get_pixel(11, 10).0;
    assert!(
        p_a[0].abs_diff(p_b[0]) <= 3,
        "Chroma noise inside flat fill should be scrubbed ({p_a:?} vs {p_b:?})"
    );

    // 2. Equiluminant chroma-edge luma pop injects 300 PPI luma contrast across red-on-cyan edge.
    // Red (220, 65, 65) has Y ≈ 111.4; Teal (50, 130, 175) has Y ≈ 111.2 (equiluminant!).
    let mut eq = RgbImage::from_fn(64, 64, |x, _| {
        if x < 32 {
            Rgb([220, 65, 65])
        } else {
            Rgb([50, 130, 175])
        }
    });
    equiluminant_luma_pop_rgb_cpu(&mut eq);
    let luma_of =
        |p: [u8; 3]| 0.299 * f32::from(p[0]) + 0.587 * f32::from(p[1]) + 0.114 * f32::from(p[2]);
    let edge_diff = (luma_of(eq.get_pixel(31, 32).0) - luma_of(eq.get_pixel(32, 32).0)).abs();
    assert!(
        edge_diff >= 3.0,
        "Equiluminant color boundary should gain 300 PPI luma pop, got ΔY={edge_diff:.2}"
    );
    // Flat interior far from edge stays unchanged
    assert_eq!(eq.get_pixel(8, 32).0, [220, 65, 65]);

    // 3. Adaptive vibrance backs off on neon art and stays conservative on muted art.
    let neon = RgbImage::from_pixel(64, 64, Rgb([255, 10, 240]));
    let muted = RgbImage::from_pixel(64, 64, Rgb([175, 145, 140]));
    let s_neon = compute_adaptive_vibrance_scale(&neon);
    let s_muted = compute_adaptive_vibrance_scale(&muted);
    assert!(
        s_neon < 0.88,
        "Neon page should taper vibrance, got {s_neon}"
    );
    assert!(
        s_muted > s_neon && s_muted <= 1.07,
        "Muted page should stay gentle for FW Vivid compatibility, got {s_muted}"
    );
}

#[test]
fn four_bit_png_hysteresis_eliminates_midpoint_chatter() {
    // 256×256 flat gray fill hovering right on the 6↔7 Carta midpoint (110.5)
    let mut luma = vec![0u8; 256 * 256];
    for y in 0..256 {
        for x in 0..256 {
            luma[y * 256 + x] = if (x + y) % 2 == 0 { 110 } else { 111 };
        }
    }
    let png = encode_4bit_eink_png(&luma, 256, 256).unwrap();
    let dec = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
        .unwrap()
        .to_luma8();
    // Interior pixels should all lock cleanly onto a single 4-bit level per row (zero chatter!)
    let mut row_flips = 0usize;
    for y in 8..248 {
        for x in 8..248 {
            if dec.get_pixel(x, y).0[0] != dec.get_pixel(x - 1, y).0[0] {
                row_flips += 1;
            }
        }
    }
    assert_eq!(
        row_flips, 0,
        "4-bit flat hysteresis must eliminate 100% of midpoint chatter, got {row_flips} flips"
    );
    assert!(
        png.len() < 800,
        "Stabilized flat 4-bit PNG should compress tiny, got {} bytes",
        png.len()
    );
}

#[test]
fn mixed_hdv_tiles_use_grayscale_jpeg_for_monochrome_quadrants() {
    // 1024×1024 page: top-left quadrant is vivid color, other 3 quadrants are B&W ink on white
    let img = RgbImage::from_fn(1024, 1024, |x, y| {
        if x < 500 && y < 500 {
            Rgb([(x % 256) as u8, 40, (y % 256) as u8])
        } else if (x + y) % 17 == 0 {
            Rgb([16, 16, 16])
        } else {
            Rgb([255, 255, 255])
        }
    });
    let tiled = generate_hdv_tiles_from_rgb(&img, 512, 512, 4, None).expect("2×2 HDV grid");
    assert_eq!(tiled.rows.len(), 2);
    assert_eq!(tiled.rows[0].len(), 2);

    let c_tl = jpeg_component_count(&tiled.rows[0][0].read_bytes().unwrap());
    let c_tr = jpeg_component_count(&tiled.rows[0][1].read_bytes().unwrap());
    let c_bl = jpeg_component_count(&tiled.rows[1][0].read_bytes().unwrap());
    let c_br = jpeg_component_count(&tiled.rows[1][1].read_bytes().unwrap());
    assert_eq!(c_tl, 3, "Colored quadrant tile must remain 3-channel RGB");
    assert_eq!(
        c_tr, 1,
        "Monochrome top-right tile must be 1-channel Grayscale"
    );
    assert_eq!(
        c_bl, 1,
        "Monochrome bottom-left tile must be 1-channel Grayscale"
    );
    assert_eq!(
        c_br, 1,
        "Monochrome bottom-right tile must be 1-channel Grayscale"
    );
}

#[test]
fn adapted_dqt_carta_flat_floor_and_kaleido_plte_keep_profiles_monotonic() {
    // Rich B&W manga page with flat paper noise, text lines, and diagonal screentone
    let (w, h) = (320u32, 320u32);
    let mut luma = vec![252u8; (w * h) as usize];
    for y in 0..h as usize {
        for x in 0..w as usize {
            let v = if y < 100 {
                // Flat paper with ±2 scanner grain
                250 + ((x * 7 + y * 13) % 4) as u8
            } else if y < 210 {
                // Diagonal screentone
                if (x + y) % 4 == 0 { 85 } else { 225 }
            } else if (x % 24) < 3 && (y % 18) < 12 {
                12
            } else {
                248
            };
            luma[y * w as usize + x] = v;
        }
    }
    let (compact, _) =
        encode_smart_luma_jpeg_with_profile(&luma, w, h, SmartCompressionProfile::Compact)
            .unwrap()
            .unwrap();
    let (default, _) =
        encode_smart_luma_jpeg_with_profile(&luma, w, h, SmartCompressionProfile::Default)
            .unwrap()
            .unwrap();
    let (crisp, _) =
        encode_smart_luma_jpeg_with_profile(&luma, w, h, SmartCompressionProfile::Crisp)
            .unwrap()
            .unwrap();
    assert!(
        compact.len() <= default.len() && default.len() <= crisp.len(),
        "B&W Smart JPEG profiles must stay monotonic: compact={} default={} crisp={}",
        compact.len(),
        default.len(),
        crisp.len()
    );

    // Kaleido-calibrated PLTE PNG with neutral gray speech bubble + cel-shaded fills
    let comic = RgbImage::from_fn(256, 256, |x, y| {
        if (60..196).contains(&x) && (60..196).contains(&y) {
            if (x % 16) < 2 {
                Rgb([0, 0, 0])
            } else {
                Rgb([255, 255, 255])
            }
        } else if x < 128 {
            Rgb([220, 60, 50])
        } else {
            Rgb([40, 150, 220])
        }
    });
    let png =
        try_encode_color_palette_png_for_profile(&comic, true, SmartCompressionProfile::Default)
            .unwrap()
            .expect("Cel-shaded comic must pass Kaleido PLTE PNG");
    assert!(
        png.len() < 4096,
        "PLTE PNG should be tiny, got {}",
        png.len()
    );
}
