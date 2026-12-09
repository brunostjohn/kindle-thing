use super::*;
use image::{Luma, Rgb};

fn make_synthetic_spread(w: u32, h: u32) -> RgbImage {
    RgbImage::from_fn(w, h, |x, y| {
        // Diagonal bold manga-style speed bands + rich gradient crossing the exact centerline
        let band = (((x as i32 * 3 + y as i32 * 5) / 28) % 5) as u8;
        let wave = ((y as f32 / h as f32) * std::f32::consts::TAU * 3.0).sin();
        let base = if band == 0 {
            30u8
        } else if band == 2 {
            185u8
        } else {
            ((110.0 + 70.0 * wave).clamp(20.0, 220.0)) as u8
        };
        let tint_r = ((x as f32 / w as f32) * 40.0) as u8;
        Rgb([
            base.saturating_add(tint_r / 2),
            base,
            base.saturating_sub(tint_r / 3),
        ])
    })
}

fn make_bordered_page(w: u32, h: u32, seed: u32) -> RgbImage {
    RgbImage::from_fn(w, h, |x, y| {
        let margin_x = w / 16;
        let margin_y = h / 16;
        if x < margin_x || x >= w - margin_x || y < margin_y || y >= h - margin_y {
            Rgb([252, 252, 252])
        } else {
            let v = (((x * 7 + y * 11 + seed * 53) % 180) + 30) as u8;
            Rgb([v, v, v])
        }
    })
}

#[test]
fn detects_and_stitches_rtl_manga_spread_and_ltr_comic_spread() {
    let spread = make_synthetic_spread(1000, 720);
    let left_half = image::imageops::crop_imm(&spread, 0, 0, 500, 720).to_image();
    let right_half = image::imageops::crop_imm(&spread, 500, 0, 500, 720).to_image();

    // RTL manga reading order: page N is right_half, page N+1 is left_half
    let rtl_analysis = analyze_spread_seam_rgb(&right_half, &left_half, true);
    assert!(
        rtl_analysis.should_stitch,
        "expected RTL split spread to match: {rtl_analysis:?}"
    );
    assert!(rtl_analysis.confidence >= 0.85);

    let stitched_rtl = stitch_spread_halves_rgb(&right_half, &left_half, true);
    assert_eq!(stitched_rtl.dimensions(), (1000, 720));
    assert_eq!(stitched_rtl.as_raw(), spread.as_raw());

    // LTR western comic reading order: page N is left_half, page N+1 is right_half
    let ltr_analysis = analyze_spread_seam_rgb(&left_half, &right_half, false);
    assert!(
        ltr_analysis.should_stitch,
        "expected LTR split spread to match: {ltr_analysis:?}"
    );
    let stitched_ltr = stitch_spread_halves_rgb(&left_half, &right_half, false);
    assert_eq!(stitched_ltr.as_raw(), spread.as_raw());

    // Wrong reading order (outer edges touching instead of inner seam) should NOT stitch!
    let wrong_order = analyze_spread_seam_rgb(&left_half, &right_half, true);
    assert!(
        !wrong_order.should_stitch,
        "reversed outer edges must not falsely stitch: {wrong_order:?}"
    );
}

#[test]
fn never_falsely_stitches_normal_white_bordered_or_solid_pages() {
    let p1 = make_bordered_page(500, 720, 1);
    let p2 = make_bordered_page(500, 720, 2);
    let res = analyze_spread_seam_rgb(&p1, &p2, true);
    assert!(
        !res.should_stitch,
        "normal white-bordered manga pages must never stitch: {res:?}"
    );

    let solid_black_1 = GrayImage::from_pixel(500, 720, Luma([12]));
    let solid_black_2 = GrayImage::from_pixel(500, 720, Luma([12]));
    let res_black = analyze_spread_seam_luma(&solid_black_1, &solid_black_2, true);
    assert!(
        !res_black.should_stitch,
        "two solid black pages must not falsely stitch: {res_black:?}"
    );
}

#[test]
fn rejects_incompatible_geometry_and_handles_slight_height_difference() {
    // Already-wide spread cannot be stitched again
    assert!(!pages_have_compatible_spread_geometry(1400, 900, 500, 900));
    // Tall webtoon strip cannot be stitched
    assert!(!pages_have_compatible_spread_geometry(400, 1800, 400, 1800));
    // Slight 3% height variance stitches cleanly to max height
    let a = RgbImage::from_pixel(500, 700, Rgb([100, 100, 100]));
    let b = RgbImage::from_pixel(500, 720, Rgb([100, 100, 100]));
    let stitched = stitch_spread_halves_rgb(&a, &b, false);
    assert_eq!(stitched.height(), 720);
    assert!(stitched.width() >= 1000);
}
