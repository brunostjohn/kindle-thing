//! Comic B&W auto-leveling, smart color/night preservation, and image filter pipeline tests.

use super::temp_dir;
use crate::books::{ConvertJob, convert};
use std::fs;
use uuid::Uuid;

#[test]
fn bw_levels_makes_washed_out_blacks_true_black_and_preserves_color_accents() {
    use crate::images::{auto_level_bw, is_bw_page};
    use image::{Rgb, RgbImage};

    // 1. Washed-out B&W scan with slight warm tint (RGB noise +-4, black floor ~24, paper ~244)
    let mut scan = RgbImage::from_pixel(200, 200, Rgb([244, 243, 240]));
    for y in 20..80 {
        for x in 20..80 {
            scan.put_pixel(x, y, Rgb([24, 25, 22]));
        }
    }
    for y in 100..150 {
        for x in 20..180 {
            scan.put_pixel(x, y, Rgb([130, 129, 131]));
        }
    }
    assert!(
        is_bw_page(&scan),
        "slightly tinted B&W scan should classify as B&W"
    );

    let mut luma: Vec<u8> = scan.pixels().map(|p| p.0[0]).collect();
    assert!(auto_level_bw(&mut luma));
    // Dark ink became true black (0), paper became pure white (255), midtones preserved
    assert_eq!(luma[20 * 200 + 20], 0);
    assert_eq!(luma[0], 255);
    let mid = luma[110 * 200 + 50];
    assert!(
        (100..=150).contains(&mid),
        "midtone unexpectedly shifted to {mid}"
    );

    // 2. Page with a small red accent (~1% of pixels) MUST remain color!
    let mut accented = scan.clone();
    for y in 0..20 {
        for x in 0..20 {
            accented.put_pixel(x, y, Rgb([220, 30, 30]));
        }
    }
    assert!(
        !is_bw_page(&accented),
        "page with small red accent must stay color"
    );
}

#[test]
fn smart_bw_comic_levels_blacks_preserves_color_accents_and_night_scenes() {
    use crate::kfx::{EntityPayload, KfxContainer};
    use image::{DynamicImage, Rgb, RgbImage, Rgba, RgbaImage};

    let root = temp_dir("smart-bw-comic");
    let comic = root.join("Manga Vol 1");
    fs::create_dir_all(&comic).unwrap();

    // Page 1: RGBA PNG cover with transparency
    let mut cover = RgbaImage::from_pixel(240, 320, Rgba([20, 90, 210, 255]));
    for y in 0..40 {
        for x in 0..40 {
            cover.put_pixel(x, y, Rgba([255, 0, 0, 128]));
        }
    }
    DynamicImage::ImageRgba8(cover)
        .save(comic.join("01-cover.png"))
        .unwrap();

    // Page 2: Washed-out warm-tinted B&W scan saved as RGB JPEG
    let mut scan = RgbImage::from_pixel(400, 560, Rgb([244, 240, 232]));
    for y in 40..200 {
        for x in 40..360 {
            scan.put_pixel(x, y, Rgb([26, 24, 22]));
        }
    }
    for y in 240..440 {
        for x in 40..360 {
            let g = 90 + ((x + y) % 80) as u8;
            scan.put_pixel(x, y, Rgb([g + 3, g, g.saturating_sub(2)]));
        }
    }
    let scan_path = comic.join("02-bw-scan.jpg");
    DynamicImage::ImageRgb8(scan).save(&scan_path).unwrap();

    // Page 3: B&W page with a red SFX accent (~2% of pixels) -> MUST stay RGB
    let mut sfx = RgbImage::from_pixel(400, 560, Rgb([250, 250, 250]));
    for y in 20..120 {
        for x in 20..380 {
            sfx.put_pixel(x, y, Rgb([10, 10, 10]));
        }
    }
    for y in 200..260 {
        for x in 100..220 {
            sfx.put_pixel(x, y, Rgb([225, 20, 25]));
        }
    }
    DynamicImage::ImageRgb8(sfx)
        .save(comic.join("03-red-sfx.jpg"))
        .unwrap();

    // Page 4: Dark moody B&W night scene (no white paper) -> grayscale, NOT crushed to 0/255
    let mut night = RgbImage::from_pixel(400, 560, Rgb([32, 32, 32]));
    for y in 60..220 {
        for x in 60..340 {
            let v = 40 + ((x / 4) % 60) as u8;
            night.put_pixel(x, y, Rgb([v, v, v]));
        }
    }
    DynamicImage::ImageRgb8(night)
        .save(comic.join("04-night.jpg"))
        .unwrap();

    // Test compressed smart B&W pipeline
    let job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: comic.clone(),
        title: "Smart BW Comic".into(),
        author: "Mangaka".into(),
        direction: "rtl".into(),
        compress: true,
        ..Default::default()
    };
    let res = convert(&job, &root.join("out-compressed"), |_, _, _| {}).unwrap();
    assert!(res.validated);
    assert_eq!(res.pages, 4);

    let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
    let raw_pages: Vec<&[u8]> = kfx
        .entities
        .iter()
        .filter(|e| e.ftype == 417)
        .filter_map(|e| match &e.payload {
            EntityPayload::Raw(b) => Some(b.as_slice()),
            EntityPayload::Ion(_) | EntityPayload::EncodedIon(_) | EntityPayload::RawBlob(_) => {
                None
            }
        })
        .collect();
    assert_eq!(raw_pages.len(), 4);

    // Page 1: RGB opaque JPEG cover
    let p1 = image::load_from_memory(raw_pages[0]).unwrap();
    assert_eq!(p1.color(), image::ColorType::Rgb8);

    // Page 2: Grayscale L8 JPEG with true #000000 black & #FFFFFF white
    let p2 = image::load_from_memory(raw_pages[1]).unwrap();
    assert_eq!(p2.color(), image::ColorType::L8);
    let p2_luma = p2.to_luma8();
    assert_eq!(p2_luma.as_raw().iter().copied().min(), Some(0));
    assert_eq!(p2_luma.as_raw().iter().copied().max(), Some(255));

    // Page 3: Red SFX page preserved as full RGB
    let p3 = image::load_from_memory(raw_pages[2]).unwrap();
    assert_eq!(p3.color(), image::ColorType::Rgb8);

    // Page 4: Dark night scene converted to L8 grayscale without crushing shadows/highlights
    let p4 = image::load_from_memory(raw_pages[3]).unwrap();
    assert_eq!(p4.color(), image::ColorType::L8);
    let p4_luma = p4.to_luma8();
    let p4_min = p4_luma.as_raw().iter().copied().min().unwrap();
    let p4_max = p4_luma.as_raw().iter().copied().max().unwrap();
    assert!(
        p4_min >= 10 && p4_max <= 140,
        "night scene was crushed: ({p4_min}, {p4_max})"
    );

    // Test compress=false preserves original JPEGs byte-for-byte
    let mut passthrough_job = job.clone();
    passthrough_job.compress = false;
    let pt_res = convert(
        &passthrough_job,
        &root.join("out-passthrough"),
        |_, _, _| {},
    )
    .unwrap();
    let pt_kfx = KfxContainer::deserialize(&fs::read(&pt_res.output).unwrap()).unwrap();
    let pt_raw: Vec<&[u8]> = pt_kfx
        .entities
        .iter()
        .filter(|e| e.ftype == 417)
        .filter_map(|e| match &e.payload {
            EntityPayload::Raw(b) => Some(b.as_slice()),
            EntityPayload::Ion(_) | EntityPayload::EncodedIon(_) | EntityPayload::RawBlob(_) => {
                None
            }
        })
        .collect();
    assert_eq!(pt_raw[1], fs::read(&scan_path).unwrap().as_slice());

    let _ = fs::remove_dir_all(root);
}

#[test]
fn filters_crop_margins_slice_webtoons_handle_spreads_and_erase_rainbow() {
    use crate::filters::{
        apply_spread_mode, crop_page_margins, erase_rainbow_luma, erase_rainbow_rgb,
        slice_webtoon_strip,
    };
    use image::{Rgb, RgbImage};
    use kt_core::settings::SpreadMode;

    // 1. Margin cropping trims wide white borders while keeping artwork intact
    let mut bordered = RgbImage::from_pixel(400, 500, Rgb([252, 252, 250]));
    for y in 60..440 {
        for x in 50..350 {
            bordered.put_pixel(x, y, Rgb([30, 30, 30]));
        }
    }
    let (cropped, did_crop) = crop_page_margins(bordered);
    assert!(did_crop);
    assert!(
        cropped.width() <= 310 && cropped.width() >= 300,
        "width={}",
        cropped.width()
    );
    assert!(
        cropped.height() <= 390 && cropped.height() >= 380,
        "height={}",
        cropped.height()
    );

    // Mostly-blank page is protected by 40% area guard
    let mut minimal = RgbImage::from_pixel(400, 500, Rgb([255, 255, 255]));
    for y in 230..270 {
        for x in 180..220 {
            minimal.put_pixel(x, y, Rgb([0, 0, 0]));
        }
    }
    let (kept, did_crop_min) = crop_page_margins(minimal);
    assert!(!did_crop_min);
    assert_eq!(kept.dimensions(), (400, 500));

    // 2. Webtoon vertical strip slicing cuts at uniform horizontal panel gutters
    let mut strip = RgbImage::from_pixel(200, 900, Rgb([255, 255, 255]));
    // Draw 3 colorful panels separated by clean white gutters at y=280..310 and y=590..620
    for (y0, y1, color) in [
        (10u32, 280u32, [210u8, 60, 40]),
        (310, 590, [40, 170, 90]),
        (620, 880, [40, 90, 210]),
    ] {
        for y in y0..y1 {
            for x in 10..190 {
                strip.put_pixel(x, y, Rgb(color));
            }
        }
    }
    let (slices, sliced) = slice_webtoon_strip(strip);
    assert!(sliced);
    assert_eq!(
        slices.len(),
        3,
        "expected 3 panel slices, got {}",
        slices.len()
    );
    let total_h: u32 = slices.iter().map(|s| s.height()).sum();
    assert_eq!(total_h, 900);
    // First cut should land inside the 280..310 gutter
    assert!(
        (280..=310).contains(&slices[0].height()),
        "first cut at {}",
        slices[0].height()
    );

    // 3. Spread rotation swaps width and height; LTR split orders left before right
    let mut spread = RgbImage::new(400, 200);
    for y in 0..200 {
        for x in 0..400 {
            spread.put_pixel(
                x,
                y,
                if x < 200 {
                    Rgb([200, 20, 20])
                } else {
                    Rgb([20, 20, 200])
                },
            );
        }
    }
    let (rotated, did_rot) = apply_spread_mode(spread.clone(), SpreadMode::Rotate, "ltr");
    assert!(did_rot);
    assert_eq!(rotated.len(), 1);
    assert_eq!(rotated[0].dimensions(), (200, 400));

    let (ltr_halves, did_split) = apply_spread_mode(spread, SpreadMode::Split, "ltr");
    assert!(did_split);
    assert_eq!(ltr_halves.len(), 2);
    assert!(ltr_halves[0].get_pixel(50, 50).0[0] > 150);
    assert!(ltr_halves[1].get_pixel(50, 50).0[2] > 150);

    // 4. Rainbow eraser suppresses 45-degree diagonal halftone screentones (freq ~0.354 cyc/px)
    //    while preserving crisp horizontal ink bars and avoiding tile boundary seams (x=192).
    let (w, h) = (320u32, 240u32);
    let mut diag_luma = vec![128u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            // High-frequency 45° diagonal grating: period ~2.83px -> r = sqrt(0.25^2 + 0.25^2) = 0.3536
            let phase = ((x + y) as f32) * std::f32::consts::FRAC_PI_2;
            let v = (128.0 + 90.0 * phase.sin()).round().clamp(0.0, 255.0) as u8;
            diag_luma[(y * w + x) as usize] = v;
        }
    }
    let var_before: f64 = diag_luma
        .iter()
        .map(|&v| {
            let d = v as f64 - 128.0;
            d * d
        })
        .sum::<f64>()
        / diag_luma.len() as f64;
    erase_rainbow_luma(&mut diag_luma, w, h);
    let var_after: f64 = diag_luma
        .iter()
        .map(|&v| {
            let d = v as f64 - 128.0;
            d * d
        })
        .sum::<f64>()
        / diag_luma.len() as f64;
    assert!(
        var_after < var_before * 0.08,
        "expected >=92% diagonal moiré energy reduction, before={var_before:.1} after={var_after:.1}"
    );

    // Crisp horizontal bar across tile boundary (x=192) stays sharp with zero seam
    let mut horiz = RgbImage::from_pixel(320, 128, Rgb([245, 245, 245]));
    for y in 50..78 {
        for x in 0..320 {
            horiz.put_pixel(x, y, Rgb([15, 15, 15]));
        }
    }
    erase_rainbow_rgb(&mut horiz);
    assert!(
        horiz.get_pixel(192, 64).0[0] < 25,
        "horizontal ink bar should stay crisp"
    );
    assert!(
        horiz.get_pixel(192, 20).0[0] > 235,
        "white paper should stay clean"
    );
}
