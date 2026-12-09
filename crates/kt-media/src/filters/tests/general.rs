use crate::filters::{
    apply_gamma_luma, apply_gamma_rgb, apply_spread_mode, apply_spread_mode_luma,
    crop_page_margins, crop_page_margins_luma, downsample_2x_triangle_rgb_exact,
    erase_rainbow_luma,
    rainbow::{collect_active_rainbow_tiles, erase_rainbow_luma_cpu},
    resize_gray_fast, resize_rgb_fast,
    scan_hist::color_tone_value,
    sharpen_luma, sharpen_rgb, slice_webtoon_strip, slice_webtoon_strip_luma,
};
use image::{GrayImage, Luma, Rgb, RgbImage, imageops};
use kt_core::settings::SpreadMode;
use pic_scale::ResamplingFunction;

#[test]
fn gamma_100_is_noop_and_curve_darkens_below_brightens_above() {
    let mut rgb = RgbImage::from_fn(4, 4, |x, y| {
        let v = match (x + y) % 3 {
            0 => 0,
            1 => 128,
            _ => 255,
        };
        Rgb([v, v, v])
    });
    let orig_rgb = rgb.clone();
    apply_gamma_rgb(&mut rgb, 100);
    assert_eq!(rgb, orig_rgb);

    let mut dark_rgb = orig_rgb.clone();
    apply_gamma_rgb(&mut dark_rgb, 80);
    assert_eq!(dark_rgb.get_pixel(0, 0).0, [0, 0, 0]);
    assert_eq!(dark_rgb.get_pixel(2, 0).0, [255, 255, 255]);
    assert!(dark_rgb.get_pixel(1, 0).0[0] < 128);

    let mut bright_rgb = orig_rgb;
    apply_gamma_rgb(&mut bright_rgb, 120);
    assert_eq!(bright_rgb.get_pixel(0, 0).0, [0, 0, 0]);
    assert_eq!(bright_rgb.get_pixel(2, 0).0, [255, 255, 255]);
    assert!(bright_rgb.get_pixel(1, 0).0[0] > 128);

    let mut gray = GrayImage::from_fn(3, 1, |x, _| {
        Luma([match x {
            0 => 0,
            1 => 128,
            _ => 255,
        }])
    });
    let orig_gray = gray.clone();
    apply_gamma_luma(&mut gray, 100);
    assert_eq!(gray, orig_gray);

    apply_gamma_luma(&mut gray, 75);
    assert_eq!(gray.get_pixel(0, 0).0[0], 0);
    assert!(gray.get_pixel(1, 0).0[0] < 128);
    assert_eq!(gray.get_pixel(2, 0).0[0], 255);

    // Extreme inputs clamp cleanly without NaN or division by zero
    let mut extreme = orig_gray;
    apply_gamma_luma(&mut extreme, 0);
    assert!(extreme.get_pixel(1, 0).0[0] < 128);
    apply_gamma_luma(&mut extreme, 999);
    assert!(extreme.get_pixel(1, 0).0[0] > 0);
}

#[test]
fn sharpen_is_noop_for_disabled_tiny_and_flat_images() {
    let mut tiny = GrayImage::from_pixel(2, 2, Luma([100]));
    tiny.put_pixel(0, 0, Luma([20]));
    let tiny_orig = tiny.clone();
    sharpen_luma(&mut tiny, 1.0);
    assert_eq!(tiny, tiny_orig);

    let mut flat = RgbImage::from_pixel(16, 16, Rgb([140, 140, 140]));
    let flat_orig = flat.clone();
    sharpen_rgb(&mut flat, 1.0);
    assert_eq!(flat, flat_orig);

    // Subtle ±1 checkerboard screentone stays untouched thanks to edge threshold |diff| >= 2
    let mut tone = GrayImage::from_fn(12, 12, |x, y| {
        Luma([if (x + y).is_multiple_of(2) { 120 } else { 121 }])
    });
    let tone_orig = tone.clone();
    sharpen_luma(&mut tone, 1.0);
    assert_eq!(tone, tone_orig);

    // Disabled / tiny / NaN amount must be exact no-op
    let mut edge = GrayImage::from_fn(8, 8, |x, _| Luma([if x < 4 { 40 } else { 200 }]));
    let edge_orig = edge.clone();
    sharpen_luma(&mut edge, 0.0);
    sharpen_luma(&mut edge, 0.0005);
    sharpen_luma(&mut edge, f32::NAN);
    assert_eq!(edge, edge_orig);
}

#[test]
fn sharpen_enhances_edge_contrast_for_rgb_and_luma() {
    // Vertical step edge: left half dark gray (60), right half light gray (180)
    let mut luma = GrayImage::from_fn(12, 12, |x, _| Luma([if x < 6 { 60 } else { 180 }]));
    sharpen_luma(&mut luma, 0.65);
    // Dark side of the edge (x=5) gets darker; light side (x=6) gets brighter
    assert!(luma.get_pixel(5, 6).0[0] < 60);
    assert!(luma.get_pixel(6, 6).0[0] > 180);
    // Interior away from the edge remains unchanged
    assert_eq!(luma.get_pixel(1, 6).0[0], 60);
    assert_eq!(luma.get_pixel(10, 6).0[0], 180);

    let mut rgb = RgbImage::from_fn(12, 12, |x, _| {
        if x < 6 {
            Rgb([50, 70, 90])
        } else {
            Rgb([190, 170, 150])
        }
    });
    sharpen_rgb(&mut rgb, 1.0);
    assert!(rgb.get_pixel(5, 6).0[0] < 50);
    assert!(rgb.get_pixel(6, 6).0[0] > 190);
    assert_eq!(rgb.get_pixel(1, 6).0, [50, 70, 90]);
    assert_eq!(rgb.get_pixel(10, 6).0, [190, 170, 150]);
}

#[test]
fn color_tone_value_fast_div25_is_exact_for_all_valid_numerators() {
    for num in 0u32..=6400 {
        assert_eq!(
            (num * 5243) >> 17,
            num / 25,
            "fast div25 mismatch at num={num}"
        );
    }
    // Exhaustively verify `color_tone_value` against exact `/ 25` for representative triples.
    for chroma in 21u8..45 {
        for luma in (0u8..=255).step_by(17) {
            for max_c in (luma..=255).step_by(19) {
                let w = (chroma - 20) as u32;
                let expected = ((luma as u32 * (25 - w) + max_c as u32 * w + 12) / 25) as u8;
                assert_eq!(color_tone_value(luma, max_c, chroma), expected);
            }
        }
    }
}

#[test]
fn pic_scale_resize_helpers_preserve_content_and_handle_edge_cases() {
    // Gradient + sharp block RGB & Gray resize, hitting 8-slot plan cache on repeated calls.
    let src_rgb = RgbImage::from_fn(240, 320, |x, y| {
        let r = ((x * 255) / 239) as u8;
        let g = ((y * 255) / 319) as u8;
        let b = if x >= 120 { 200 } else { 40 };
        Rgb([r, g, b])
    });
    let dst1 = resize_rgb_fast(&src_rgb, 120, 160, ResamplingFunction::CatmullRom);
    let dst2 = resize_rgb_fast(&src_rgb, 120, 160, ResamplingFunction::CatmullRom);
    assert_eq!(dst1.dimensions(), (120, 160));
    assert_eq!(dst1, dst2);
    // Switch filter & size (exercises cache eviction + MRU swap)
    let dst3 = resize_rgb_fast(&src_rgb, 80, 100, ResamplingFunction::Lanczos3);
    assert_eq!(dst3.dimensions(), (80, 100));
    let dst4 = resize_rgb_fast(&src_rgb, 120, 160, ResamplingFunction::CatmullRom);
    assert_eq!(dst4, dst1);
    // Same-size noop & zero-dim graceful fallback
    assert_eq!(
        resize_rgb_fast(&src_rgb, 240, 320, ResamplingFunction::Bilinear),
        src_rgb
    );
    assert_eq!(
        resize_rgb_fast(&src_rgb, 0, 100, ResamplingFunction::Bilinear).dimensions(),
        (0, 100)
    );

    let src_gray = GrayImage::from_fn(240, 320, |x, y| Luma([(((x + y) * 255) / 558) as u8]));
    let g1 = resize_gray_fast(&src_gray, 120, 160, ResamplingFunction::Bilinear);
    let g2 = resize_gray_fast(&src_gray, 120, 160, ResamplingFunction::Bilinear);
    assert_eq!(g1.dimensions(), (120, 160));
    assert_eq!(g1, g2);
    assert!(g1.get_pixel(0, 0).0[0] < 10);
    assert!(g1.get_pixel(119, 159).0[0] > 245);
    assert_eq!(
        resize_gray_fast(&src_gray, 240, 320, ResamplingFunction::Bilinear),
        src_gray
    );
    assert_eq!(
        resize_gray_fast(&src_gray, 100, 0, ResamplingFunction::Bilinear).dimensions(),
        (100, 0)
    );
}

#[test]
fn rainbow_eraser_gpu_matches_cpu_soa_radix4_on_1024x1024() {
    let (w, h) = (1024usize, 1024usize);
    let mut src = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            // Combine 45° diagonal screentone + vertical + horizontal bars + solid white margins
            let val = if x < 256 && y < 256 {
                // Constant tile (0, 0) exercises exact constant-tile skip
                250u8
            } else {
                let diag = 55.0 * (((x + y) as f32) * std::f32::consts::FRAC_PI_2).sin();
                let anti = 35.0 * (((x as isize - y as isize) as f32) * 1.35).cos();
                let horiz = if (y / 32).is_multiple_of(2) {
                    25.0
                } else {
                    -25.0
                };
                let vert = if (x / 48).is_multiple_of(2) {
                    20.0
                } else {
                    -20.0
                };
                (128.0 + diag + anti + horiz + vert).clamp(0.0, 255.0) as u8
            };
            src[y * w + x] = val;
        }
    }

    let active_tiles = collect_active_rainbow_tiles(&src, w, h);
    // 6x6 = 36 total tiles; tile (0, 0) is strictly constant (250) and skipped.
    assert_eq!(active_tiles.len(), 35);
    assert!(!active_tiles.contains(&(0, 0)));

    let mut cpu_out = src.clone();
    erase_rainbow_luma_cpu(&src, &mut cpu_out, w, h, &active_tiles);

    // Verify paired CPU output matches unpaired (single-tile) CPU output to <= 1 luma level.
    let mut single_out = src.clone();
    for &tile in &active_tiles {
        erase_rainbow_luma_cpu(&src, &mut single_out, w, h, &[tile]);
    }
    for i in 0..src.len() {
        assert!(
            cpu_out[i].abs_diff(single_out[i]) <= 1,
            "dual-tile vs single-tile mismatch at pixel {i}: dual={} single={}",
            cpu_out[i],
            single_out[i]
        );
    }

    // Verify constant image is an exact zero-work no-op.
    let mut blank = vec![240u8; 512 * 512];
    assert!(collect_active_rainbow_tiles(&blank, 512, 512).is_empty());
    erase_rainbow_luma(&mut blank, 512, 512);
    assert!(blank.iter().all(|&v| v == 240));

    // When hardware GPU compute is available, verify GPU matches CPU within 0 luma levels on EVERY pixel!
    if crate::gpu::is_gpu_compute_available() {
        let mut gpu_out = src.clone();
        let ran_gpu =
            crate::gpu::try_erase_rainbow_luma_gpu(&src, &mut gpu_out, w, h, &active_tiles);
        assert!(
            ran_gpu,
            "expected GPU compute dispatch to succeed on 1024x1024"
        );
        let mut max_diff = 0u8;
        let mut diff_count = 0usize;
        for (i, (&g, &c)) in gpu_out.iter().zip(cpu_out.iter()).enumerate() {
            let d = g.abs_diff(c);
            if d > 0 {
                diff_count += 1;
                if diff_count <= 5 {
                    eprintln!(
                        "GPU vs CPU diff #{diff_count} at pixel {i} ({}, {}): gpu={g} cpu={c}",
                        i % w,
                        i / w
                    );
                }
            }
            max_diff = max_diff.max(d);
        }
        assert_eq!(
            max_diff, 0,
            "GPU vs CPU had {diff_count} differing pixels (max_diff={max_diff})"
        );
    }
}

#[test]
fn downsample_2x_triangle_rgb_exact_matches_imageops_bit_for_bit() {
    for &(dw, dh) in &[(16u32, 16u32), (37, 29), (120, 180)] {
        let src = RgbImage::from_fn(dw * 2, dh * 2, |x, y| {
            Rgb([
                ((x * 13 + y * 7) % 256) as u8,
                (((x * 5) ^ (y * 19)) & 0xFF) as u8,
                ((x * 29 + y * 3) % 256) as u8,
            ])
        });
        let expected = imageops::resize(&src, dw, dh, imageops::FilterType::Triangle);
        let actual = downsample_2x_triangle_rgb_exact(&src);
        assert_eq!(actual.dimensions(), expected.dimensions());
        assert_eq!(
            actual.as_raw(),
            expected.as_raw(),
            "2x Triangle downsample mismatch on {}x{}",
            dw * 2,
            dh * 2
        );
    }
}

#[test]
fn luma_variants_match_rgb_for_spread_webtoon_and_margin_crop() {
    // 1. Spread split & rotate
    let spread_rgb = RgbImage::from_fn(400, 200, |x, y| {
        let v = if x < 200 {
            (30 + (y % 50)) as u8
        } else {
            (180 + (y % 50)) as u8
        };
        Rgb([v, v, v])
    });
    let spread_gray = GrayImage::from_fn(400, 200, |x, y| Luma([spread_rgb.get_pixel(x, y).0[0]]));

    let (rgb_rtl, rgb_did) = apply_spread_mode(spread_rgb.clone(), SpreadMode::Split, "rtl");
    let (gray_rtl, gray_did) =
        apply_spread_mode_luma(spread_gray.clone(), SpreadMode::Split, "rtl");
    assert_eq!(rgb_did, gray_did);
    assert_eq!(rgb_rtl.len(), gray_rtl.len());
    for (r, g) in rgb_rtl.iter().zip(gray_rtl.iter()) {
        assert_eq!(r.dimensions(), g.dimensions());
        for (px, &yv) in r.as_raw().as_chunks::<3>().0.iter().zip(g.as_raw().iter()) {
            assert_eq!(px[0], yv);
        }
    }

    let (rgb_rot, _) = apply_spread_mode(spread_rgb, SpreadMode::Rotate, "ltr");
    let (gray_rot, _) = apply_spread_mode_luma(spread_gray, SpreadMode::Rotate, "ltr");
    assert_eq!(rgb_rot[0].dimensions(), gray_rot[0].dimensions());

    // 2. Webtoon vertical strip slicing
    let mut strip_rgb = RgbImage::from_pixel(200, 900, Rgb([255, 255, 255]));
    for (y0, y1, v) in [(10u32, 280u32, 60u8), (310, 590, 120), (620, 880, 180)] {
        for y in y0..y1 {
            for x in 10..190 {
                strip_rgb.put_pixel(x, y, Rgb([v, v, v]));
            }
        }
    }
    let strip_gray = GrayImage::from_fn(200, 900, |x, y| Luma([strip_rgb.get_pixel(x, y).0[0]]));
    let (rgb_slices, rgb_sliced) = slice_webtoon_strip(strip_rgb);
    let (gray_slices, gray_sliced) = slice_webtoon_strip_luma(strip_gray);
    assert!(rgb_sliced && gray_sliced);
    assert_eq!(rgb_slices.len(), gray_slices.len());
    for (r, g) in rgb_slices.iter().zip(gray_slices.iter()) {
        assert_eq!(r.dimensions(), g.dimensions());
        for (px, &yv) in r.as_raw().as_chunks::<3>().0.iter().zip(g.as_raw().iter()) {
            assert_eq!(px[0], yv);
        }
    }

    // 3. In-place margin crop (light margins + dark margins)
    for (bg, fg) in [(252u8, 30u8), (8u8, 220u8)] {
        let mut page_rgb = RgbImage::from_pixel(400, 500, Rgb([bg, bg, bg]));
        for y in 65..435 {
            for x in 53..347 {
                let v = fg.wrapping_add(((x + y) % 17) as u8);
                page_rgb.put_pixel(x, y, Rgb([v, v, v]));
            }
        }
        let page_gray = GrayImage::from_fn(400, 500, |x, y| Luma([page_rgb.get_pixel(x, y).0[0]]));
        let (cr_rgb, did_rgb) = crop_page_margins(page_rgb);
        let (cr_gray, did_gray) = crop_page_margins_luma(page_gray);
        assert!(did_rgb && did_gray);
        assert_eq!(cr_rgb.dimensions(), cr_gray.dimensions());
        for (px, &yv) in cr_rgb
            .as_raw()
            .as_chunks::<3>()
            .0
            .iter()
            .zip(cr_gray.as_raw().iter())
        {
            assert_eq!(px[0], yv);
        }
    }
}
