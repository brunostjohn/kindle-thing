use super::super::components::{build_sat_tables, sat_rect_sum};
use super::super::gutters::tighten_to_foreground;
use super::super::{
    PanelRect, detect_panels_from_bytes, detect_panels_from_image, detect_panels_from_luma,
};
use super::draw_panel;
use image::{DynamicImage, Rgb, RgbImage};

#[test]
fn detects_four_panel_western_comic_in_ltr_order() {
    let mut img = RgbImage::from_pixel(800, 1200, Rgb([252, 252, 252]));
    let black = Rgb([15, 15, 15]);
    let art = Rgb([110, 130, 160]);
    draw_panel(&mut img, 40, 40, 340, 530, black, art);
    draw_panel(&mut img, 420, 40, 340, 530, black, art);
    draw_panel(&mut img, 40, 620, 340, 530, black, art);
    draw_panel(&mut img, 420, 620, 340, 530, black, art);

    let analysis = detect_panels_from_image(&DynamicImage::ImageRgb8(img), false);
    assert_eq!(analysis.backdrop_argb, 0xFFFF_FFFF);
    assert_eq!(analysis.panels.len(), 4);
    // LTR reading order: TL -> TR -> BL -> BR
    assert!(analysis.panels[0].rect.x < analysis.panels[1].rect.x);
    assert!(analysis.panels[0].rect.y < analysis.panels[2].rect.y);
    assert!(analysis.panels[2].rect.x < analysis.panels[3].rect.x);
    assert_eq!(
        analysis
            .panels
            .iter()
            .map(|p| p.ordinal)
            .collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );
}

#[test]
fn detects_irregular_rtl_manga_layout_with_xy_tree_order() {
    let mut img = RgbImage::from_pixel(800, 1200, Rgb([250, 250, 250]));
    let ink = Rgb([20, 20, 20]);
    let tone = Rgb([130, 130, 130]);
    // Top full-width banner (panel 1)
    draw_panel(&mut img, 40, 40, 720, 320, ink, tone);
    // Right column stacked: top-right (panel 2), bottom-right (panel 3)
    draw_panel(&mut img, 430, 410, 330, 350, ink, tone);
    draw_panel(&mut img, 430, 810, 330, 340, ink, tone);
    // Left column tall panel (panel 4)
    draw_panel(&mut img, 40, 410, 340, 740, ink, tone);

    let analysis = detect_panels_from_image(&DynamicImage::ImageRgb8(img), true);
    assert_eq!(analysis.panels.len(), 4);
    // 1 = top banner, 2 = top-right, 3 = bottom-right, 4 = left tall
    assert!(analysis.panels[0].rect.width > 600);
    assert!(analysis.panels[1].rect.x > 350 && analysis.panels[1].rect.y < 600);
    assert!(analysis.panels[2].rect.x > 350 && analysis.panels[2].rect.y > 700);
    assert!(analysis.panels[3].rect.x < 100 && analysis.panels[3].rect.height > 600);
}

#[test]
fn detects_dark_gutter_comic_and_dark_backdrop() {
    let mut img = RgbImage::from_pixel(800, 1000, Rgb([10, 10, 10]));
    let white = Rgb([240, 240, 240]);
    let art = Rgb([190, 160, 120]);
    draw_panel(&mut img, 50, 50, 700, 410, white, art);
    draw_panel(&mut img, 50, 520, 700, 410, white, art);

    let analysis = detect_panels_from_image(&DynamicImage::ImageRgb8(img), false);
    assert_eq!(analysis.backdrop_argb, 0xFF00_0000);
    assert_eq!(analysis.panels.len(), 2);
    assert!(analysis.panels[0].rect.y < analysis.panels[1].rect.y);
}

#[test]
fn splits_borderless_panels_with_speech_bubble_bridge() {
    let mut img = RgbImage::from_pixel(800, 1000, Rgb([255, 255, 255]));
    let fill_a = Rgb([120, 120, 120]);
    let fill_b = Rgb([90, 100, 140]);
    // Two borderless panels separated by a white horizontal gutter
    for y in 60..460 {
        for x in 50..750 {
            img.put_pixel(x, y, fill_a);
        }
    }
    for y in 520..920 {
        for x in 50..750 {
            img.put_pixel(x, y, fill_b);
        }
    }
    // Small narrow speech-bubble tail bridging the gutter (~4% width)
    for y in 455..525 {
        for x in 385..410 {
            img.put_pixel(x, y, Rgb([30, 30, 30]));
        }
    }

    let analysis = detect_panels_from_image(&DynamicImage::ImageRgb8(img), false);
    assert_eq!(analysis.panels.len(), 2);
    assert!(analysis.panels[0].rect.y < analysis.panels[1].rect.y);
}

#[test]
fn full_bleed_splash_returns_no_redundant_single_panel() {
    let img = RgbImage::from_fn(800, 1200, |x, y| {
        let r = (30 + (x * 160 / 800)) as u8;
        let g = (40 + (y * 140 / 1200)) as u8;
        let dx = x as i32 - 400;
        let dy = y as i32 - 600;
        let b = if dx * dx + dy * dy < 220 * 220 {
            180
        } else {
            90
        };
        Rgb([r, g, b])
    });
    let analysis = detect_panels_from_image(&DynamicImage::ImageRgb8(img), false);
    assert!(analysis.panels.is_empty());
}

#[test]
fn detects_six_panel_noisy_scanned_manga_and_handles_tiny_images() {
    // Off-white paper scan tone with deterministic pseudo-noise + 6 RTL panels (3 rows x 2 cols)
    let mut img = RgbImage::from_fn(900, 1300, |x, y| {
        let n = (((x.wrapping_mul(31) ^ y.wrapping_mul(17)) & 7) as i16) - 3;
        let v = (242 + n).clamp(0, 255) as u8;
        Rgb([v, v, v.saturating_sub(4)])
    });
    let ink = Rgb([20, 20, 22]);
    let tone = Rgb([175, 172, 168]);
    let boxes = [
        (470, 50, 380, 360),  // 1: top-right
        (50, 50, 380, 360),   // 2: top-left
        (470, 460, 380, 360), // 3: mid-right
        (50, 460, 380, 360),  // 4: mid-left
        (470, 870, 380, 360), // 5: bot-right
        (50, 870, 380, 360),  // 6: bot-left
    ];
    for &(x, y, w, h) in &boxes {
        draw_panel(&mut img, x, y, w, h, ink, tone);
    }
    // Round-trip through JPEG to simulate real comic scan artifacts
    let jpg = crate::images::encode_opaque_jpeg_rgb(&img, 80).unwrap();
    let analysis = detect_panels_from_bytes(&jpg, true).expect("decoded JPEG");
    assert_eq!(analysis.panels.len(), 6);
    // Verify RTL reading order: top-right -> top-left -> mid-right -> mid-left -> bot-right -> bot-left
    assert!(analysis.panels[0].rect.x > analysis.panels[1].rect.x);
    assert!(analysis.panels[1].rect.y < analysis.panels[2].rect.y);
    assert!(analysis.panels[2].rect.x > analysis.panels[3].rect.x);
    assert!(analysis.panels[3].rect.y < analysis.panels[4].rect.y);
    assert!(analysis.panels[4].rect.x > analysis.panels[5].rect.x);

    // Tiny image (<64px) and blank white page must never panic and must return empty panels
    let tiny = RgbImage::from_pixel(32, 32, Rgb([255, 255, 255]));
    assert!(
        detect_panels_from_image(&DynamicImage::ImageRgb8(tiny), false)
            .panels
            .is_empty()
    );
    let blank = RgbImage::from_pixel(600, 900, Rgb([255, 255, 255]));
    assert!(
        detect_panels_from_image(&DynamicImage::ImageRgb8(blank), true)
            .panels
            .is_empty()
    );
}

#[test]
fn detect_panels_from_luma_matches_rgb_and_handles_edge_cases() {
    let mut img = RgbImage::from_pixel(800, 1200, Rgb([250, 250, 250]));
    let ink = Rgb([20, 20, 20]);
    let tone = Rgb([130, 130, 130]);
    draw_panel(&mut img, 40, 40, 720, 320, ink, tone);
    draw_panel(&mut img, 430, 410, 330, 350, ink, tone);
    draw_panel(&mut img, 430, 810, 330, 340, ink, tone);
    draw_panel(&mut img, 40, 410, 340, 740, ink, tone);

    let gray = image::GrayImage::from_fn(800, 1200, |x, y| {
        let [r, g, b] = img.get_pixel(x, y).0;
        image::Luma([((77u32 * r as u32 + 150 * g as u32 + 29 * b as u32 + 128) >> 8) as u8])
    });

    let from_rgb = detect_panels_from_image(&DynamicImage::ImageRgb8(img), true);
    let from_luma_img = detect_panels_from_image(&DynamicImage::ImageLuma8(gray.clone()), true);
    let from_luma_slice = detect_panels_from_luma(gray.as_raw(), 800, 1200, true);
    assert_eq!(from_luma_slice, from_rgb);
    assert_eq!(from_luma_img, from_rgb);
    assert_eq!(from_luma_slice.panels.len(), 4);

    // Edge cases: mismatched buffer len, zero/tiny dimensions
    assert!(
        detect_panels_from_luma(&[0u8; 10], 800, 1200, false)
            .panels
            .is_empty()
    );
    assert!(detect_panels_from_luma(&[], 0, 0, false).panels.is_empty());
    let tiny = vec![250u8; 32 * 32];
    let tiny_res = detect_panels_from_luma(&tiny, 32, 32, false);
    assert!(tiny_res.panels.is_empty());
    assert_eq!(tiny_res.backdrop_argb, 0xFFFF_FFFF);

    // Verify 2D SAT rect sums and O(1) edge-tightening match brute-force pixel scanning
    let (w, h) = (32usize, 24usize);
    let mut fg = vec![0u8; w * h];
    let mut grad = vec![0u16; w * h];
    for y in 5..19 {
        for x in 7..25 {
            fg[y * w + x] = 1;
            grad[y * w + x] = ((x * 13 + y * 7) % 400) as u16;
        }
    }
    let mut sat_fg = Vec::new();
    let mut sat_grad = Vec::new();
    let sat_w = build_sat_tables(&fg, &grad, w, h, &mut sat_fg, &mut sat_grad);
    assert_eq!(
        sat_rect_sum(&sat_fg, sat_w, 0, 0, w, h),
        fg.iter().map(|&v| v as u32).sum::<u32>()
    );
    assert_eq!(
        sat_rect_sum(&sat_grad, sat_w, 7, 5, 25, 19),
        grad.iter().map(|&v| v as u32).sum::<u32>()
    );
    let tight = tighten_to_foreground(
        PanelRect {
            x: 0,
            y: 0,
            width: w as u32,
            height: h as u32,
        },
        &sat_fg,
        sat_w,
        w,
        h,
    );
    assert_eq!(
        tight,
        PanelRect {
            x: 7,
            y: 5,
            width: 18,
            height: 14,
        }
    );
}
