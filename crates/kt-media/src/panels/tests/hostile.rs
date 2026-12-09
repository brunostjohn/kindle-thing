use super::super::detect_panels_from_image;
use super::{draw_ellipse, draw_panel, draw_text_bars, fill_rect, stroke_rect};
use image::{DynamicImage, Rgb, RgbImage};

fn build_p10_cityscape_page(outer_margin: Rgb<u8>) -> RgbImage {
    let black = Rgb([15, 15, 15]);
    let mut img = RgbImage::from_pixel(800, 1334, outer_margin);
    fill_rect(&mut img, 12, 12, 776, 1310, Rgb([248, 248, 248]));
    stroke_rect(&mut img, 2, 2, 796, 1330, 10, black);

    // Panel 1: top dark header banner
    fill_rect(&mut img, 24, 24, 752, 92, black);
    draw_text_bars(&mut img, 400, 70, 2, 420, Rgb([245, 245, 245]));

    // Panel 2: wide cityscape with pale gray gradient sky, white circle moon, and 7 buildings
    for py in 140..726 {
        let t = ((py - 140) as f32 / 586.0).clamp(0.0, 1.0);
        let g = (172.0 + t * 70.0) as u8;
        for px in 24..776 {
            img.put_pixel(px, py, Rgb([g, g, g]));
        }
    }
    for &cy in &[175, 200, 225, 250, 275, 310] {
        fill_rect(&mut img, 60, cy, 580, 2, Rgb([226, 226, 226]));
    }
    draw_ellipse(&mut img, 320, 245, 78, 78, Some(Rgb([255, 255, 255])), None);
    let bldgs = [
        (30, 480, 92, 242),
        (128, 345, 120, 377),
        (254, 420, 96, 302),
        (356, 515, 118, 207),
        (482, 360, 82, 362),
        (570, 445, 106, 277),
        (682, 535, 88, 187),
    ];
    for &(bx, by, bw, bh) in &bldgs {
        fill_rect(&mut img, bx, by, bw, bh, black);
        let mut wy = by + 16;
        while wy + 12 < by + bh - 8 {
            let mut wx = bx + 12;
            while wx + 10 < bx + bw - 8 {
                fill_rect(&mut img, wx, wy, 8, 12, Rgb([245, 245, 245]));
                wx += 22;
            }
            wy += 26;
        }
    }
    stroke_rect(&mut img, 24, 140, 752, 586, 6, black);

    // Panel 3: bottom white panel with centered oval speech bubble + tail + text
    fill_rect(&mut img, 24, 750, 752, 558, Rgb([248, 248, 248]));
    stroke_rect(&mut img, 24, 750, 752, 558, 6, black);
    draw_ellipse(
        &mut img,
        400,
        995,
        260,
        130,
        Some(Rgb([255, 255, 255])),
        Some((4, black)),
    );
    for dy in 0..95 {
        let half = (95 - dy) / 14;
        fill_rect(&mut img, 400 - half - 2, 1122 + dy, half * 2 + 4, 2, black);
        if half > 1 {
            fill_rect(
                &mut img,
                400 - half + 1,
                1122 + dy,
                half * 2 - 2,
                2,
                Rgb([255, 255, 255]),
            );
        }
    }
    draw_text_bars(&mut img, 400, 995, 4, 240, black);
    img
}

#[test]
fn p10_outer_frame_cityscape_and_speech_bubble_returns_three_clean_panels() {
    for margin_color in [Rgb([248, 248, 248]), Rgb([238, 226, 200])] {
        let img = build_p10_cityscape_page(margin_color);
        let analysis = detect_panels_from_image(&DynamicImage::ImageRgb8(img), false);
        assert_eq!(
            analysis.panels.len(),
            3,
            "expected exactly 3 clean panels for P10 outer-frame page, got {:?}",
            analysis.panels
        );
        let p1 = analysis.panels[0].rect;
        let p2 = analysis.panels[1].rect;
        let p3 = analysis.panels[2].rect;

        // Panel 1: top header bar
        assert!(p1.y <= 30 && p1.bottom() <= 160 && p1.width >= 740);
        // Panel 2: FULL cityscape covering entire moon (y=167..323) and all 7 buildings
        assert!(p2.y <= 145 && p2.bottom() >= 720 && p2.width >= 740);
        // Panel 3: FULL bottom speech-bubble panel with zero thin border strips
        assert!(p3.y >= 720 && p3.bottom() >= 1300 && p3.width >= 740);
        assert!(p1.bottom() <= p2.y && p2.bottom() <= p3.y);
    }
}

#[test]
fn framed_two_column_plus_wide_bottom_and_wide_spread_no_shard_explosion() {
    let white = Rgb([252, 252, 252]);
    let black = Rgb([20, 20, 20]);

    // P04-style: 1 wide top panel + 2 framed bottom columns bridged by a speech-bubble tail
    let mut p04 = RgbImage::from_pixel(1066, 1600, Rgb([238, 226, 200]));
    draw_panel(&mut p04, 48, 145, 970, 610, black, Rgb([175, 168, 152]));
    draw_panel(&mut p04, 48, 775, 475, 760, black, Rgb([195, 188, 172]));
    draw_panel(&mut p04, 543, 775, 475, 760, black, Rgb([235, 224, 198]));
    draw_ellipse(
        &mut p04,
        780,
        1000,
        190,
        120,
        Some(Rgb([240, 230, 205])),
        Some((4, black)),
    );
    // Thin speech-bubble tail bridging the vertical gutter between bottom-left & bottom-right
    fill_rect(&mut p04, 515, 1020, 80, 6, black);
    let p04_res = detect_panels_from_image(&DynamicImage::ImageRgb8(p04), true);
    assert_eq!(p04_res.panels.len(), 3, "got {:?}", p04_res.panels);
    assert!(p04_res.panels[0].rect.width > 900);
    assert!(p04_res.panels[1].rect.x > p04_res.panels[2].rect.x);

    // P09-style 2086x1544 wide 2-half framed RTL spread: cleanly 2 halves, zero shard explosion
    let mut spread_2 = RgbImage::from_pixel(2086, 1544, white);
    draw_panel(
        &mut spread_2,
        40,
        40,
        975,
        1464,
        black,
        Rgb([230, 232, 236]),
    );
    draw_panel(
        &mut spread_2,
        1071,
        40,
        975,
        1464,
        black,
        Rgb([230, 232, 236]),
    );
    draw_ellipse(
        &mut spread_2,
        520,
        770,
        220,
        280,
        Some(Rgb([40, 40, 45])),
        None,
    );
    draw_ellipse(
        &mut spread_2,
        1560,
        770,
        220,
        280,
        Some(Rgb([40, 40, 45])),
        None,
    );
    let spread_2_res = detect_panels_from_image(&DynamicImage::ImageRgb8(spread_2), true);
    assert_eq!(
        spread_2_res.panels.len(),
        2,
        "got {:?}",
        spread_2_res.panels
    );
    assert!(spread_2_res.panels[0].rect.x > spread_2_res.panels[1].rect.x);

    // P09-style single framed full-spread splash: stays unsplit (0 panels, no 14-shard blowup)
    let mut spread_1 = RgbImage::from_pixel(2086, 1544, white);
    fill_rect(&mut spread_1, 30, 30, 2026, 1484, Rgb([245, 245, 245]));
    draw_ellipse(
        &mut spread_1,
        1043,
        772,
        340,
        340,
        Some(Rgb([255, 255, 255])),
        None,
    );
    fill_rect(&mut spread_1, 300, 620, 240, 720, black);
    fill_rect(&mut spread_1, 1540, 620, 240, 720, black);
    stroke_rect(&mut spread_1, 30, 30, 2026, 1484, 8, black);
    let spread_1_res = detect_panels_from_image(&DynamicImage::ImageRgb8(spread_1), true);
    assert!(
        spread_1_res.panels.is_empty(),
        "single framed spread should not shatter into slivers: {:?}",
        spread_1_res.panels
    );
}

#[test]
fn tight_16px_and_8px_gutters_do_not_bleed_into_adjacent_panel_borders() {
    let white = Rgb([255, 255, 255]);
    let black = Rgb([10, 10, 10]);

    // Two stacked framed panels separated by an exact 16px gutter: [40..480) and [496..936)
    let mut img16 = RgbImage::from_pixel(800, 1000, white);
    draw_panel(&mut img16, 40, 40, 720, 440, black, Rgb([180, 185, 195]));
    draw_panel(&mut img16, 40, 496, 720, 440, black, Rgb([195, 185, 180]));
    let res16 = detect_panels_from_image(&DynamicImage::ImageRgb8(img16), false);
    assert_eq!(res16.panels.len(), 2, "got {:?}", res16.panels);
    let top = res16.panels[0].rect;
    let bot = res16.panels[1].rect;
    assert!(
        top.bottom() < 496,
        "top panel bottom {} bled into bottom panel top border at y=496",
        top.bottom()
    );
    assert!(
        bot.y > 480,
        "bottom panel top {} bled into top panel bottom border at y=480",
        bot.y
    );
    assert!(
        top.bottom() <= bot.y,
        "padded rects overlapped across 16px gutter: top={top:?} bot={bot:?}"
    );

    // 2x2 framed panels separated by ultra-tight 8px gutters
    let mut img8 = RgbImage::from_pixel(800, 1200, white);
    draw_panel(&mut img8, 40, 40, 356, 556, black, Rgb([150, 165, 180]));
    draw_panel(&mut img8, 404, 40, 356, 556, black, Rgb([180, 155, 160]));
    draw_panel(&mut img8, 40, 604, 356, 556, black, Rgb([160, 180, 150]));
    draw_panel(&mut img8, 404, 604, 356, 556, black, Rgb([175, 170, 145]));
    let res8 = detect_panels_from_image(&DynamicImage::ImageRgb8(img8), false);
    assert_eq!(res8.panels.len(), 4, "got {:?}", res8.panels);
    assert!(res8.panels[0].rect.right() <= res8.panels[1].rect.x);
    assert!(res8.panels[0].rect.bottom() <= res8.panels[2].rect.y);
}

#[test]
fn hostile_borderless_bridged_dark_noir_floating_insets_and_yonkoma() {
    let white = Rgb([255, 255, 255]);
    let black = Rgb([15, 15, 15]);

    // 1. Borderless pastel panels bridged by two large white speech bubbles (H03 Page 1 style)
    let mut h1 = RgbImage::from_pixel(1000, 1500, white);
    fill_rect(&mut h1, 50, 80, 425, 650, Rgb([232, 240, 249]));
    draw_ellipse(&mut h1, 250, 340, 110, 110, Some(Rgb([40, 75, 145])), None);
    fill_rect(&mut h1, 525, 80, 425, 650, Rgb([242, 232, 224]));
    draw_ellipse(&mut h1, 740, 340, 110, 110, Some(Rgb([185, 55, 45])), None);
    fill_rect(&mut h1, 50, 780, 900, 650, Rgb([233, 243, 235]));
    draw_ellipse(&mut h1, 500, 1100, 130, 130, Some(Rgb([35, 125, 70])), None);
    draw_ellipse(&mut h1, 500, 410, 145, 75, Some(white), Some((4, black)));
    draw_text_bars(&mut h1, 500, 410, 2, 160, black);
    draw_ellipse(&mut h1, 360, 755, 165, 80, Some(white), Some((4, black)));
    draw_text_bars(&mut h1, 360, 755, 2, 180, black);
    let h1_res = detect_panels_from_image(&DynamicImage::ImageRgb8(h1), true);
    assert_eq!(
        h1_res.panels.len(),
        3,
        "H03 borderless bridged: {:?}",
        h1_res.panels
    );
    assert!(h1_res.panels[0].rect.x > h1_res.panels[1].rect.x);
    assert!(h1_res.panels[2].rect.y > h1_res.panels[0].rect.y);

    // 2. Margin-cropped black-on-black dark noir panels (H03 Page 4 style: luma 0 gutter, luma 31 interior)
    let mut noir = RgbImage::from_pixel(1068, 1667, Rgb([0, 0, 0]));
    let noir_border = Rgb([75, 78, 88]);
    let noir_fill = Rgb([28, 30, 41]);
    draw_panel(&mut noir, 2, 74, 1064, 496, noir_border, noir_fill);
    draw_panel(&mut noir, 2, 606, 514, 502, noir_border, noir_fill);
    draw_panel(&mut noir, 552, 606, 514, 502, noir_border, noir_fill);
    draw_panel(&mut noir, 2, 1144, 1064, 520, noir_border, noir_fill);
    let noir_res = detect_panels_from_image(&DynamicImage::ImageRgb8(noir), true);
    assert_eq!(
        noir_res.panels.len(),
        4,
        "H03 dark noir: {:?}",
        noir_res.panels
    );
    assert!(noir_res.panels[1].rect.x > noir_res.panels[2].rect.x);

    // 3. Full-bleed gradient splash + 2 floating insets vs pure full-bleed splash (0 panels)
    let mut splash_insets = RgbImage::from_fn(800, 1200, |x, y| {
        Rgb([
            (50 + y * 130 / 1200) as u8,
            (60 + x * 40 / 800) as u8,
            (140 - y * 40 / 1200) as u8,
        ])
    });
    fill_rect(&mut splash_insets, 50, 90, 310, 280, white);
    draw_panel(
        &mut splash_insets,
        58,
        98,
        294,
        264,
        black,
        Rgb([245, 240, 220]),
    );
    fill_rect(&mut splash_insets, 430, 560, 320, 300, white);
    draw_panel(
        &mut splash_insets,
        438,
        568,
        304,
        284,
        black,
        Rgb([245, 240, 220]),
    );
    let inset_res = detect_panels_from_image(&DynamicImage::ImageRgb8(splash_insets), false);
    assert_eq!(
        inset_res.panels.len(),
        2,
        "floating insets: {:?}",
        inset_res.panels
    );

    let pure_splash = RgbImage::from_fn(800, 1200, |x, y| {
        let dx = x as i32 - 400;
        let dy = y as i32 - 580;
        let b = if dx * dx + dy * dy < 210 * 210 {
            210
        } else {
            105
        };
        Rgb([(40 + x * 140 / 800) as u8, (50 + y * 110 / 1200) as u8, b])
    });
    assert!(
        detect_panels_from_image(&DynamicImage::ImageRgb8(pure_splash), false)
            .panels
            .is_empty()
    );

    // 4. Two-column 4-koma RTL reading order: right column 1..4 top-to-bottom, then left 5..8
    let mut yonkoma = RgbImage::from_pixel(800, 1200, white);
    for i in 0..4u32 {
        draw_panel(
            &mut yonkoma,
            430,
            40 + i * 288,
            320,
            260,
            black,
            Rgb([150, 165, 185]),
        );
        draw_panel(
            &mut yonkoma,
            50,
            40 + i * 288,
            320,
            260,
            black,
            Rgb([180, 160, 150]),
        );
    }
    let yk_res = detect_panels_from_image(&DynamicImage::ImageRgb8(yonkoma), true);
    assert_eq!(yk_res.panels.len(), 8);
    for i in 0..4 {
        assert!(
            yk_res.panels[i].rect.x > 400,
            "panel {} should be in right column",
            i + 1
        );
        assert!(
            yk_res.panels[i + 4].rect.x < 100,
            "panel {} should be in left column",
            i + 5
        );
    }
    for i in 0..3 {
        assert!(yk_res.panels[i].rect.y < yk_res.panels[i + 1].rect.y);
        assert!(yk_res.panels[i + 4].rect.y < yk_res.panels[i + 5].rect.y);
    }
}
