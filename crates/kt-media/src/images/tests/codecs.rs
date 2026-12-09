use super::super::encode::{
    compute_luma_psnr_into, encode_adaptive_luma_jpeg, encode_jpeg_with_guard,
    encode_luma_jpeg_inner,
};
use super::super::{
    ComicPageInputs, DerivedAssetRequest, ImageOptions, MediaBlob, MediaSpool,
    encode_opaque_jpeg_rgb, is_baseline_jpeg, jpeg_scan_has_restart_marker,
    prepare_comic_with_derived_cancellable,
};
use super::make_temp_dir;
use image::{GrayImage, Rgb, RgbImage};
use kt_core::settings::KindleModel;
use std::{fs, path::Path, sync::Mutex};

#[test]
fn baseline_jpeg_validator_rejects_cmyk_12bit_and_restart_markers() {
    let img = RgbImage::from_pixel(32, 32, Rgb([100, 150, 200]));
    let good = encode_opaque_jpeg_rgb(&img, 85).unwrap();
    assert!(is_baseline_jpeg(&good));

    // Synthetic 4-component CMYK SOF0 JPEG header must be rejected from passthrough
    let cmyk_sof0 = [
        0xFF, 0xD8, // SOI
        0xFF, 0xC0, 0x00, 0x14, // SOF0, len=20
        0x08, // 8-bit precision
        0x00, 0x20, 0x00, 0x20, // 32x32
        0x04, // 4 components (CMYK)
        1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, 4, 0x11, 0, 0xFF, 0xD9,
    ];
    assert!(!is_baseline_jpeg(&cmyk_sof0));

    // Restart marker (RST0) inside scan must be rejected from passthrough
    let mut with_rst = good.clone();
    let pos = with_rst.len() - 2;
    with_rst.splice(pos..pos, [0xFF, 0xD0]);
    assert!(!is_baseline_jpeg(&with_rst));

    // DRI marker (0xFF 0xDD) before SOS must be rejected from passthrough
    let dri = [
        0xFF, 0xD8, 0xFF, 0xDD, 0x00, 0x04, 0x00, 0x08, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x20,
        0x00, 0x20, 0x03, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, 0xFF, 0xD9,
    ];
    assert!(!is_baseline_jpeg(&dri));

    // Truncated JPEG missing EOI must be rejected
    assert!(!is_baseline_jpeg(&good[..good.len() - 2]));

    // APP1 EXIF segment containing bytes 0xFF 0xD0 must NOT trigger false rejection
    let mut with_exif = Vec::with_capacity(good.len() + 10);
    with_exif.extend_from_slice(&good[..2]); // SOI
    with_exif.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x08, b'E', b'x', 0xFF, 0xD0, 0x00, 0x00]);
    with_exif.extend_from_slice(&good[2..]);
    assert!(is_baseline_jpeg(&with_exif));
    assert!(!jpeg_scan_has_restart_marker(&with_exif));
}

#[test]
fn encode_jpeg_with_guard_upgrades_sharp_saturated_color_to_444() {
    // Alternating 1-pixel pure red & cyan vertical stripes destroy 4:2:0 chroma PSNR (<20 dB
    // even at Q=100), so encode_jpeg_with_guard must automatically upgrade to baseline 4:4:4.
    let mut sharp = RgbImage::new(128, 128);
    for y in 0..128 {
        for x in 0..128 {
            let px = if (x / 2 + y / 2) % 2 == 0 {
                Rgb([255, 0, 40])
            } else {
                Rgb([0, 230, 255])
            };
            sharp.put_pixel(x, y, px);
        }
    }
    let (bytes, psnr) =
        encode_jpeg_with_guard(&sharp, false, 90, Path::new("sharp-comic.png")).unwrap();
    assert!(
        psnr >= 33.0,
        "expected 4:4:4 chroma upgrade to clear 33 dB PSNR, got {psnr:.2}"
    );
    assert!(is_baseline_jpeg(&bytes));
}

#[test]
fn parseval_fdct_estimator_matches_exact_minimum_adaptive_luma_quality() {
    // 1. Constant page hits single-pass Q=58 fast exit with PSNR 99.0.
    let flat = vec![240u8; 64 * 64];
    let mut decode_buf = Vec::new();
    let (flat_jpg, flat_psnr) =
        encode_adaptive_luma_jpeg(&flat, 64, 64, Path::new("flat.png"), &mut decode_buf).unwrap();
    assert_eq!(flat_psnr, 99.0);
    assert!(is_baseline_jpeg(&flat_jpg));

    // 2. Textured line-art / halftone manga tile: adaptive encoder finds the exact minimum Q
    //    in 58..=84 achieving >= 34.5 dB, matching brute-force `zune-jpeg` PSNR bit-for-bit.
    let (w, h) = (256u32, 256u32);
    let mut luma = vec![242u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) as usize;
            let grad = (((x as f32 * 0.045).sin() + (y as f32 * 0.035).cos()) * 28.0) as i32;
            let mut val = (205 + grad).clamp(60, 248) as u8;
            if (x % 48) < 3 || (y % 48) < 3 {
                val = 28;
            } else if x > 80 && x < 200 && y > 48 && y < 192 && ((x / 2 + y / 2) % 3 == 0) {
                val = val.saturating_sub(36);
            }
            luma[idx] = val;
        }
    }
    let mut expected_q = None;
    for q in 58u8..=84 {
        let probe = encode_luma_jpeg_inner(&luma, w, h, q, false).unwrap();
        let s = compute_luma_psnr_into(&luma, &probe, &mut decode_buf).unwrap();
        if s >= 34.5 {
            expected_q = Some((q, s));
            break;
        }
    }
    let (exact_q, exact_psnr) = expected_q.expect("textured tile should clear 34.5 dB in 58..=84");
    let (encoded, got_psnr) =
        encode_adaptive_luma_jpeg(&luma, w, h, Path::new("manga.png"), &mut decode_buf).unwrap();
    assert!(got_psnr >= 34.5, "adaptive PSNR {got_psnr:.2} < 34.5");
    assert!(
        (got_psnr - exact_psnr).abs() < 1e-12,
        "adaptive search selected different quality than exact minimum {exact_q}: {got_psnr:.6} vs {exact_psnr:.6}"
    );
    assert!(is_baseline_jpeg(&encoded));
}

#[test]
fn native_l8_pipeline_fused_stage1_derived_and_zero_copy_passthrough() {
    let dir = make_temp_dir("fused-l8");
    let cover_path = dir.join("001.jpg");
    let l8_path = dir.join("002.png");

    // Cover (RGB baseline JPEG)
    let cover = RgbImage::from_pixel(600, 900, Rgb([180, 60, 40]));
    let cover_bytes = encode_opaque_jpeg_rgb(&cover, 85).unwrap();
    fs::write(&cover_path, &cover_bytes).unwrap();

    // High-res L8 grayscale interior page (1800x2200 > 1920 threshold, fits Scribe 1860x2480)
    let mut gray = GrayImage::from_pixel(1800, 2200, image::Luma([245]));
    for y in 100..950 {
        for x in 100..1700 {
            if !(116..934).contains(&y) || !(116..1684).contains(&x) {
                gray.put_pixel(x, y, image::Luma([20]));
            } else {
                gray.put_pixel(x, y, image::Luma([180]));
            }
        }
    }
    for y in 1100..2050 {
        for x in 100..1700 {
            if !(1116..2034).contains(&y) || !(116..1684).contains(&x) {
                gray.put_pixel(x, y, image::Luma([20]));
            } else {
                gray.put_pixel(x, y, image::Luma([140]));
            }
        }
    }
    gray.save(&l8_path).unwrap();

    let paths = vec![cover_path.clone(), l8_path.clone()];
    let spool = Mutex::new(MediaSpool::with_threshold(dir.join("shared.spool"), 0));
    let opts = ImageOptions {
        compress: true,
        kindle_model: KindleModel::Scribe,
        derived: DerivedAssetRequest {
            thumbnails: true,
            guided_view: true,
            rtl: true,
            hdv_tiles: true,
            hdv_threshold: 1920,
            hdv_tile_size: 1024,
            hdv_tile_padding: 4,
        },
        ..Default::default()
    };
    let (pages, pre) = prepare_comic_with_derived_cancellable(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &paths,
        },
        &opts,
        Some(&spool),
        None,
        |_| {},
    )
    .unwrap();
    assert_eq!(pages.len(), 2);
    assert_eq!(pre.len(), 2);

    // Small cover (600x900 <= 1920 threshold) keeps its monolithic blob + thumbnail + panels without HDV tiles
    assert!(!pages[0].blob.is_empty());
    assert!(pre[0].thumbnail_jpeg.is_some());
    assert!(pre[0].panels.is_some());
    assert!(pre[0].hdv_tiles.is_none());

    // L8 interior page stays monochrome, precomputes thumb + panels + HDV tiles, and skips
    // monolithic JPEG encoding (`blob.is_empty()`).
    assert!(!pages[1].color);
    assert!(pre[1].thumbnail_jpeg.is_some());
    assert!(pre[1].panels.is_some());
    let tiled = pre[1]
        .hdv_tiles
        .as_ref()
        .expect("interior page should be HDV tiled");
    assert!(pages[1].blob.is_empty());
    assert_eq!(pages[1].bytes, tiled.total_bytes());

    // Zero-copy passthrough from Folder with `!compress` and a spool points directly to the
    // source file without duplicating bytes into `pages.spool`.
    let passthrough_spool = Mutex::new(MediaSpool::with_threshold(dir.join("pt.spool"), 0));
    let pt_paths = vec![cover_path.clone()];
    let (pt_pages, _) = prepare_comic_with_derived_cancellable(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &pt_paths,
        },
        &ImageOptions::simple(false),
        Some(&passthrough_spool),
        None,
        |_| {},
    )
    .unwrap();
    assert_eq!(pt_pages.len(), 1);
    assert_eq!(passthrough_spool.lock().unwrap().spooled_bytes(), 0);
    match &pt_pages[0].blob {
        MediaBlob::Spool { path, offset, len } => {
            assert_eq!(path, &cover_path);
            assert_eq!(*offset, 0);
            assert_eq!(*len, cover_bytes.len() as u64);
        }
        MediaBlob::Memory(_) => panic!("expected zero-copy MediaBlob::Spool passthrough"),
    }
    assert_eq!(pt_pages[0].blob.read_bytes().unwrap(), cover_bytes);

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn cover_exceeding_hdv_threshold_gets_hdv_tiles_and_keeps_decodable_sd_blob() {
    let dir = make_temp_dir("hdv-cover");
    let cover_path = dir.join("001.jpg");

    // High-res cover exceeding 1920px threshold (1800x2200 fits Scribe 1860x2480 without downscaling)
    let cover = RgbImage::from_pixel(1800, 2200, Rgb([195, 70, 50]));
    let cover_bytes = encode_opaque_jpeg_rgb(&cover, 90).unwrap();
    fs::write(&cover_path, &cover_bytes).unwrap();

    let paths = vec![cover_path.clone()];
    let spool = Mutex::new(MediaSpool::with_threshold(dir.join("cover.spool"), 0));
    let opts = ImageOptions {
        compress: true,
        kindle_model: KindleModel::Scribe,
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
    assert!(opts.derived.needs_hdv_for(0, 0, 1800, 2200));

    let (pages, pre) = prepare_comic_with_derived_cancellable(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &paths,
        },
        &opts,
        Some(&spool),
        None,
        |_| {},
    )
    .unwrap();
    assert_eq!(pages.len(), 1);
    assert_eq!(pre.len(), 1);
    let tiled = pre[0]
        .hdv_tiles
        .as_ref()
        .expect("cover > 1920px must receive HDV tiles");
    assert!(tiled.sd_fallback.1 <= 1920 && tiled.sd_fallback.2 <= 1920);
    // Cover still preserves a non-empty, decodable SD JPEG in `pages[0].blob` for cover extraction
    assert!(!pages[0].blob.is_empty());
    let sd_bytes = pages[0].blob.read_bytes().unwrap();
    let sd_img = image::load_from_memory(&sd_bytes).unwrap();
    assert_eq!(sd_img.width(), tiled.sd_fallback.1);
    assert_eq!(sd_img.height(), tiled.sd_fallback.2);

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn one_bit_atkinson_png_encodes_valid_1bit_gray_and_respects_guards() {
    let dir = make_temp_dir("one_bit_bw");

    // 1. B&W manga-style page: crisp white paper + black panel borders + shaded mid-gray tone
    let mut manga = RgbImage::from_pixel(600, 900, Rgb([250, 250, 250]));
    for y in 40..860 {
        for x in 40..560 {
            if !(52..548).contains(&x) || !(52..848).contains(&y) {
                manga.put_pixel(x, y, Rgb([8, 8, 8]));
            } else if (200..420).contains(&x) && (200..420).contains(&y) {
                let tone = 110u8.wrapping_add(((x + y) & 15) as u8);
                manga.put_pixel(x, y, Rgb([tone, tone, tone]));
            } else if (x / 12 + y / 12) % 7 == 0 && y > 500 && y < 780 {
                manga.put_pixel(x, y, Rgb([18, 18, 18]));
            }
        }
    }
    let manga_path = dir.join("02_manga.png");
    manga.save(&manga_path).unwrap();

    // 2. Color artwork page: must NEVER become 1-bit even when `one_bit_bw: true`
    let mut color_page = RgbImage::from_pixel(600, 900, Rgb([245, 245, 245]));
    for y in 120..700 {
        for x in 100..500 {
            color_page.put_pixel(x, y, Rgb([210, 60, 45]));
        }
    }
    let color_path = dir.join("03_color.png");
    color_page.save(&color_path).unwrap();

    // 3. Continuous-tone B&W photo / smooth gray wash (no pure ink/paper margins): must stay JPEG
    let mut photo = GrayImage::new(600, 900);
    for y in 0..900 {
        for x in 0..600 {
            let v = (50 + ((x * 130) / 600) + ((y * 20) / 900)) as u8;
            photo.put_pixel(x, y, image::Luma([v]));
        }
    }
    let photo_path = dir.join("04_photo.png");
    photo.save(&photo_path).unwrap();

    // Cover (index 0) uses the exact same B&W manga page — covers must NEVER be 1-bit'd!
    let cover_path = dir.join("01_cover.png");
    manga.save(&cover_path).unwrap();

    let opts_on = ImageOptions {
        compress: true,
        clean_scans: true,
        one_bit_bw: true,
        kindle_model: KindleModel::Paperwhite12,
        ..Default::default()
    };
    let opts_off = ImageOptions {
        one_bit_bw: false,
        ..opts_on.clone()
    };

    let paths = vec![cover_path, manga_path, color_path, photo_path];

    let (pages_off, _) = prepare_comic_with_derived_cancellable(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &paths,
        },
        &opts_off,
        None,
        None,
        |_| {},
    )
    .unwrap();
    let (pages_on, _) = prepare_comic_with_derived_cancellable(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &paths,
        },
        &opts_on,
        None,
        None,
        |_| {},
    )
    .unwrap();
    assert_eq!(pages_off.len(), 4);
    assert_eq!(pages_on.len(), 4);

    // Cover (page 0): stays JPEG
    assert_eq!(pages_on[0].format, "jpg");

    // Manga B&W interior (page 1): becomes valid 1-bit Grayscale PNG and beats JPEG size!
    assert_eq!(pages_off[1].format, "jpg");
    assert_eq!(pages_on[1].format, "png");
    assert!(
        pages_on[1].bytes < pages_off[1].bytes,
        "1-bit PNG ({}B) should be smaller than JPEG ({}B)",
        pages_on[1].bytes,
        pages_off[1].bytes
    );
    let png_raw = pages_on[1].blob.read_bytes().unwrap();
    assert_eq!(&png_raw[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(png_raw[24], 1, "IHDR bit_depth must be 1");
    assert_eq!(png_raw[25], 0, "IHDR color_type must be 0 (grayscale)");
    let decoded = image::load_from_memory(&png_raw).unwrap();
    assert_eq!(
        (decoded.width(), decoded.height()),
        (pages_on[1].width, pages_on[1].height)
    );

    // Color page (page 2): strictly stays RGB JPEG
    assert_eq!(pages_on[2].format, "jpg");
    assert!(pages_on[2].color);

    // Continuous-tone B&W wash (page 3): strictly stays smooth 8-bit grayscale JPEG
    assert_eq!(pages_on[3].format, "jpg");
    assert!(!pages_on[3].color);

    let _ = fs::remove_dir_all(dir);
}
