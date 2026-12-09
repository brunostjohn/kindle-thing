use crate::filters::{
    ScanCleanReport, clean_comic_scan_luma, clean_comic_scan_rgb,
    clean_comic_scan_rgb_extract_luma, scan_hist::rgb_luma,
};
use image::{Rgb, RgbImage};

#[test]
fn scan_clean_cmyk_lifted_54_blacks_and_preserves_screentones() {
    let deltas: [i16; 7] = [0, 0, 0, -1, 1, -2, 2];
    let mut rgb = RgbImage::from_fn(128, 128, |x, y| {
        if y < 20 {
            let d = deltas[((x + y) as usize) % deltas.len()];
            Rgb([(50 + d) as u8, (55 + d) as u8, (55 + d) as u8])
        } else if y < 40 {
            Rgb([150, 150, 150])
        } else {
            Rgb([255, 255, 255])
        }
    });
    let mut luma: Vec<u8> = rgb
        .as_raw()
        .as_chunks::<3>()
        .0
        .iter()
        .map(|&[r, g, b]| rgb_luma(r, g, b))
        .collect();

    let report = clean_comic_scan_rgb(&mut rgb, false);
    assert!(report.modified);
    assert!(report.neutralized_monochrome);
    assert!(!report.flattened_background);
    assert!((52..=58).contains(&report.black_point));
    assert_eq!(report.white_point, 250);

    for x in 0..128 {
        assert_eq!(rgb.get_pixel(x, 10).0, [0, 0, 0]);
    }
    let tone = rgb.get_pixel(64, 30).0;
    assert_eq!(tone[0], tone[1]);
    assert_eq!(tone[1], tone[2]);
    assert!((110..=145).contains(&tone[0]));
    assert_eq!(rgb.get_pixel(64, 80).0, [255, 255, 255]);

    let luma_report = clean_comic_scan_luma(&mut luma, 128, 128);
    assert!(luma_report.modified);
    assert!(!luma_report.neutralized_monochrome);
    assert!(!luma_report.flattened_background);
    assert_eq!(luma_report.black_point, report.black_point);
    assert_eq!(luma_report.white_point, report.white_point);
    assert_eq!(luma[10 * 128 + 10], 0);
    assert!((110..=145).contains(&luma[30 * 128 + 64]));
    assert_eq!(luma[80 * 128 + 64], 255);
}

#[test]
fn scan_clean_cmyk_lifted_32_charcoal_title_page_with_ringing() {
    // Mirrors Death-Note-01 p003: dominant charcoal backdrop at RGB(35, 30, 32) (luma = 32),
    // ~1.5% JPEG edge ringing down at 8 (pulling p01 well below 32), mid-gray art, and
    // small white title lettering.
    let deltas: [i16; 7] = [0, 0, 0, -1, 1, -2, 2];
    let mut rgb = RgbImage::from_fn(128, 128, |x, y| {
        if y < 102 {
            let d = deltas[((x + y) as usize) % deltas.len()];
            Rgb([(35 + d) as u8, (30 + d) as u8, (32 + d) as u8])
        } else if y < 104 {
            Rgb([8, 8, 8])
        } else if y < 120 {
            Rgb([140, 140, 140])
        } else {
            Rgb([252, 252, 252])
        }
    });

    let report = clean_comic_scan_rgb(&mut rgb, false);
    assert!(report.modified);
    assert!(report.neutralized_monochrome);
    assert!((32..=36).contains(&report.black_point));
    assert_eq!(report.white_point, 255);

    assert_eq!(rgb.get_pixel(64, 50).0, [0, 0, 0]);
    let mid = rgb.get_pixel(64, 112).0;
    assert_eq!(mid[0], mid[1]);
    assert_eq!(mid[1], mid[2]);
    assert!((110..=135).contains(&mid[0]));
    assert!(rgb.get_pixel(64, 124).0[0] >= 248);
}

#[test]
fn scan_clean_off_white_gray_and_yellowed_paper() {
    // Muddy off-white gray paper at 228 (Death-Note-01 p087/p088 style).
    let mut gray_paper = RgbImage::from_fn(128, 128, |_, y| {
        if y < 20 {
            Rgb([0, 0, 0])
        } else if y < 32 {
            Rgb([128, 128, 128])
        } else {
            Rgb([228, 228, 228])
        }
    });
    let gray_report = clean_comic_scan_rgb(&mut gray_paper, false);
    assert!(gray_report.modified);
    assert_eq!(gray_report.black_point, 0);
    assert!((220..=228).contains(&gray_report.white_point));
    assert_eq!(gray_paper.get_pixel(64, 10).0, [0, 0, 0]);
    assert_eq!(gray_paper.get_pixel(64, 80).0, [255, 255, 255]);
    assert!((135..=152).contains(&gray_paper.get_pixel(64, 26).0[0]));

    // Aged / yellowed physical manga scan: RGB(238, 226, 200) paper + faded sepia-gray ink.
    let mut yellowed = RgbImage::from_fn(128, 128, |_, y| {
        if y < 20 {
            Rgb([42, 39, 34])
        } else if y < 32 {
            Rgb([140, 132, 117])
        } else {
            Rgb([238, 226, 200])
        }
    });
    let yellow_report = clean_comic_scan_rgb(&mut yellowed, false);
    assert!(yellow_report.modified);
    assert!(yellow_report.neutralized_monochrome);
    assert!((37..=42).contains(&yellow_report.black_point));
    assert!((220..=230).contains(&yellow_report.white_point));
    assert_eq!(yellowed.get_pixel(64, 10).0, [0, 0, 0]);
    assert_eq!(yellowed.get_pixel(64, 80).0, [255, 255, 255]);
    assert!(
        yellowed
            .as_raw()
            .as_chunks::<3>()
            .0
            .iter()
            .all(|&[r, g, b]| r == g && g == b)
    );
}

#[test]
fn scan_clean_flattens_uneven_spine_shadow() {
    let (w, h) = (240u32, 256u32);
    let mut rgb = RgbImage::from_fn(w, h, |x, y| {
        let v = if y % 16 < 2 || x % 32 < 2 {
            30u8
        } else {
            (200 + (42 * x) / (w - 1)) as u8
        };
        Rgb([v, v, v])
    });
    let mut luma: Vec<u8> = rgb
        .as_raw()
        .as_chunks::<3>()
        .0
        .iter()
        .map(|&[r, _, _]| r)
        .collect();

    let report = clean_comic_scan_rgb(&mut rgb, false);
    assert!(report.modified);
    assert!(report.flattened_background);
    assert!((28..=34).contains(&report.black_point));
    assert!(report.white_point < 245);
    assert_eq!(rgb.get_pixel(0, 0).0, [0, 0, 0]);
    assert!(rgb.get_pixel(12, 8).0[0] >= 248);
    assert_eq!(rgb.get_pixel(120, 8).0, [255, 255, 255]);
    assert_eq!(rgb.get_pixel(228, 8).0, [255, 255, 255]);

    let luma_report = clean_comic_scan_luma(&mut luma, w, h);
    assert!(luma_report.modified);
    assert!(luma_report.flattened_background);
    assert!(!luma_report.neutralized_monochrome);
    assert_eq!(luma[0], 0);
    assert!(luma[8 * (w as usize) + 12] >= 248);
    assert_eq!(luma[8 * (w as usize) + 228], 255);
}

#[test]
fn scan_clean_preserves_color_covers_and_full_bleed_color_interiors() {
    // Full-color cover with intentional beige parchment border RGB(201, 194, 183)
    // (Death-Note-07 p114 style) must be an exact bit-for-bit no-op.
    let mut cover = RgbImage::from_fn(128, 128, |x, y| {
        if !(12..116).contains(&x) || !(12..116).contains(&y) {
            Rgb([201, 194, 183])
        } else if x < 64 && y < 64 {
            Rgb([205, 50, 45])
        } else if x >= 64 && y < 64 {
            Rgb([40, 95, 190])
        } else if x < 64 {
            Rgb([220, 175, 55])
        } else {
            Rgb([35, 95, 55])
        }
    });
    let cover_orig = cover.clone();
    let cover_report = clean_comic_scan_rgb(&mut cover, true);
    assert_eq!(cover_report, ScanCleanReport::default());
    assert_eq!(cover, cover_orig);

    // Full-bleed color interior page with true black outlines and dark colored shadows.
    let mut interior = RgbImage::from_fn(128, 128, |x, y| {
        if x.is_multiple_of(32) || y.is_multiple_of(32) {
            Rgb([4, 4, 4])
        } else if y < 48 {
            Rgb([95, 165, 235])
        } else if y < 96 {
            Rgb([65, 145, 70])
        } else if x < 64 {
            Rgb([235, 190, 160])
        } else {
            Rgb([18, 28, 62])
        }
    });
    let interior_orig = interior.clone();
    let interior_report = clean_comic_scan_rgb(&mut interior, false);
    assert_eq!(interior_report, ScanCleanReport::default());
    assert_eq!(interior, interior_orig);
}

#[test]
fn scan_clean_preserves_vivid_color_accents_on_bw_page() {
    // Off-white paper + CMYK-lifted washed-out blacks + vivid red SFX + small vivid blue accent.
    let mut page = RgbImage::from_fn(128, 128, |x, y| {
        if (20..46).contains(&y) && (12..116).contains(&x) {
            Rgb([52, 54, 54])
        } else if (54..66).contains(&y) && (28..96).contains(&x) {
            Rgb([220, 30, 30])
        } else if (72..82).contains(&y) && (52..68).contains(&x) {
            Rgb([20, 40, 220])
        } else {
            Rgb([234, 232, 226])
        }
    });

    let report = clean_comic_scan_rgb(&mut page, false);
    assert!(report.modified);
    assert!(!report.neutralized_monochrome);
    assert!(!report.flattened_background);
    assert!((50..=56).contains(&report.black_point));
    assert!((228..=234).contains(&report.white_point));

    // Paper cleans to pure white and washed-out ink snaps to pure black.
    assert_eq!(page.get_pixel(2, 2).0, [255, 255, 255]);
    assert_eq!(page.get_pixel(40, 30).0, [0, 0, 0]);

    // Vivid red SFX and vivid blue accent remain bright and richly saturated (never crushed).
    let [rr, rg, rb] = page.get_pixel(60, 60).0;
    assert!(rr >= 220 && rg <= 40 && rb <= 40 && rr.saturating_sub(rg) >= 180);
    let [br, bg, bb] = page.get_pixel(60, 76).0;
    assert!(bb >= 220 && br <= 35 && bg <= 55 && bb.saturating_sub(br) >= 180);
}

#[test]
fn scan_clean_whitens_uniform_off_white_border_even_with_white_speech_bubbles() {
    // Color interior page with `#F6F7F1` off-white paper margin (Fixture 34b style)
    // plus a >10% pure-white speech bubble and vivid color artwork panels.
    let mut page = RgbImage::from_fn(128, 128, |x, y| {
        if !(14..114).contains(&x) || !(14..114).contains(&y) {
            Rgb([246, 247, 241])
        } else if (20..56).contains(&y) && (20..108).contains(&x) {
            Rgb([255, 255, 255]) // >15% pure white speech bubble
        } else if (62..106).contains(&y) && (20..62).contains(&x) {
            Rgb([60, 120, 185])
        } else if (62..106).contains(&y) && (66..108).contains(&x) {
            Rgb([190, 95, 85])
        } else {
            Rgb([246, 247, 241])
        }
    });

    let report = clean_comic_scan_rgb(&mut page, false);
    assert!(report.modified);
    assert!(!report.neutralized_monochrome);
    assert!((240..=248).contains(&report.white_point));
    assert_eq!(page.get_pixel(2, 2).0, [255, 255, 255]);
    assert_eq!(page.get_pixel(40, 35).0, [255, 255, 255]);
    let [br, _, bb] = page.get_pixel(40, 80).0;
    assert!(bb > br + 90);
}

#[test]
fn scan_clean_protects_night_scenes_pristine_pages_and_edge_cases() {
    // Genuine dark/night scene (Death-Note-07 p140 style: 89% true black 0..=6, 11% moonlight).
    let mut night = RgbImage::from_fn(128, 128, |x, y| {
        let v = if y < 114 {
            ((x + y) % 7) as u8
        } else {
            (105 + ((x * 50) / 127)) as u8
        };
        Rgb([v, v, v])
    });
    let night_orig = night.clone();
    let night_report = clean_comic_scan_rgb(&mut night, false);
    assert_eq!(night_report, ScanCleanReport::default());
    assert_eq!(night, night_orig);

    // Already-clean B&W manga page (paper 254..=255, crisp black 0..=2, screentone 128).
    let mut pristine = RgbImage::from_fn(128, 128, |x, y| {
        let v = if y < 13 {
            0
        } else if y < 26 {
            1 + (x % 2) as u8
        } else if y < 45 {
            128
        } else {
            254 + (x % 2) as u8
        };
        Rgb([v, v, v])
    });
    let pristine_orig = pristine.clone();
    let pristine_report = clean_comic_scan_rgb(&mut pristine, false);
    assert_eq!(pristine_report, ScanCleanReport::default());
    assert_eq!(pristine, pristine_orig);

    // Solid / uniform pages and tiny / invalid inputs must safely no-op without panicking.
    for solid_rgb in [[0, 0, 0], [54, 54, 54], [238, 226, 200], [255, 255, 255]] {
        let mut solid = RgbImage::from_pixel(64, 64, Rgb(solid_rgb));
        let orig = solid.clone();
        assert_eq!(
            clean_comic_scan_rgb(&mut solid, false),
            ScanCleanReport::default()
        );
        assert_eq!(solid, orig);
    }

    let mut empty = RgbImage::new(0, 0);
    assert_eq!(
        clean_comic_scan_rgb(&mut empty, false),
        ScanCleanReport::default()
    );

    let mut tiny = RgbImage::from_pixel(15, 64, Rgb([50, 55, 55]));
    let tiny_orig = tiny.clone();
    assert_eq!(
        clean_comic_scan_rgb(&mut tiny, false),
        ScanCleanReport::default()
    );
    assert_eq!(tiny, tiny_orig);

    let mut bad_luma = vec![54u8; 10];
    assert_eq!(
        clean_comic_scan_luma(&mut bad_luma, 32, 32),
        ScanCleanReport::default()
    );
    assert_eq!(
        clean_comic_scan_luma(&mut bad_luma, u32::MAX, u32::MAX),
        ScanCleanReport::default()
    );
}

#[test]
fn clean_comic_scan_rgb_extract_luma_avoids_rgb_writeback_on_neutralized_interiors() {
    // Washed-out yellowed B&W interior -> returns Some(luma) matching clean_comic_scan_rgb,
    // without mutating `rgb`.
    let orig = RgbImage::from_fn(128, 128, |_, y| {
        if y < 20 {
            Rgb([42, 39, 34])
        } else if y < 32 {
            Rgb([140, 132, 117])
        } else {
            Rgb([238, 226, 200])
        }
    });
    let mut ref_rgb = orig.clone();
    let ref_report = clean_comic_scan_rgb(&mut ref_rgb, false);

    let mut untouched_rgb = orig.clone();
    let (ext_report, ext_luma) = clean_comic_scan_rgb_extract_luma(&mut untouched_rgb, false);
    assert_eq!(ext_report, ref_report);
    assert_eq!(
        untouched_rgb, orig,
        "rgb must not be overwritten when extracting luma"
    );
    let luma = ext_luma.expect("expected extracted luma for neutralized monochrome interior");
    assert_eq!(luma.len(), 128 * 128);
    for (px, &y) in ref_rgb.as_raw().as_chunks::<3>().0.iter().zip(luma.iter()) {
        assert_eq!(px[0], y);
        assert_eq!(px[1], y);
        assert_eq!(px[2], y);
    }

    // Cover mode keeps RGB writeback and returns None.
    let mut cover_rgb = orig;
    let (cov_report, cov_luma) = clean_comic_scan_rgb_extract_luma(&mut cover_rgb, true);
    assert_eq!(cov_report, ref_report);
    assert!(cov_luma.is_none());
    assert_eq!(cover_rgb, ref_rgb);

    // Pristine B&W page returns default report and None without allocation.
    let mut pristine = RgbImage::from_fn(128, 128, |_, y| {
        if y < 20 {
            Rgb([0, 0, 0])
        } else {
            Rgb([255, 255, 255])
        }
    });
    let pristine_orig = pristine.clone();
    let (pr_report, pr_luma) = clean_comic_scan_rgb_extract_luma(&mut pristine, false);
    assert_eq!(pr_report, ScanCleanReport::default());
    assert!(pr_luma.is_none());
    assert_eq!(pristine, pristine_orig);
}
