//! Self-contained Wave 1/2/3 image & cover pipeline KFX end-to-end invariants:
//! - Kaleido 3 `ColorProfile::Vivid` + `local_contrast` color comic KFX + 540×810 `4:4:4` thumbnail
//! - 4-bit E-Ink lossless grayscale PNG (`IHDR bit_depth == 4 && color_type == 0`) manga KFX
//! - Real-fixture `ksc` emulator verification bundle emitter (`#[ignore]`, gated by `KSC_IMG_VERIFY_OUT`)

use super::kfx_spec::assert_kfx_firmware_spec;
use image::{ColorType, ImageEncoder as _, Rgb, RgbImage};
use kt_core::{
    model::ConvertJob,
    settings::{ColorProfile, KindleModel},
};
use kt_engine::{
    books::{convert, inspect_source},
    device::{KindleDevice, UsbMassStorageSession},
    kfx::{EntityPayload, KfxContainer},
};
use std::{
    fs::{self, File},
    io::{Cursor, Write as _},
    path::{Path, PathBuf},
};
use uuid::Uuid;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kt-imginv-{tag}-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn png_bytes(img: &RgbImage) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    image::codecs::png::PngEncoder::new(&mut buf)
        .write_image(img, img.width(), img.height(), ColorType::Rgb8.into())
        .unwrap();
    buf.into_inner()
}

fn make_color_comic_cbz(path: &Path) {
    let mut zip = ZipWriter::new(File::create(path).unwrap());
    let opt = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

    // Rich comic cover + 2 color artwork pages (sky, foliage, warm accents, skin tone, white panel frame)
    for page_idx in 0..3u8 {
        let mut img = RgbImage::new(900, 1200);
        for y in 0..1200u32 {
            for x in 0..900u32 {
                let border = !(18..882).contains(&x) || !(18..1182).contains(&y);
                let px = if border && page_idx == 0 {
                    Rgb([245, 245, 245]) // thin scanner margin on cover
                } else if y < 400 {
                    Rgb([40 + page_idx * 20, 115, (195 - page_idx * 15).max(80)])
                } else if y < 800 {
                    Rgb([185, 72, 62])
                } else {
                    Rgb([55, 150, 75])
                };
                img.put_pixel(x, y, px);
            }
        }
        zip.start_file(format!("p{:02}.png", page_idx + 1), opt)
            .unwrap();
        zip.write_all(&png_bytes(&img)).unwrap();
    }
    zip.finish().unwrap();
}

fn make_bw_manga_cbz(path: &Path) {
    let mut zip = ZipWriter::new(File::create(path).unwrap());
    let opt = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

    for page_idx in 0..4u8 {
        let mut img = RgbImage::from_pixel(1000, 1400, Rgb([250, 250, 250]));
        // Crisp ink panel border + horizontal text-like bars + smooth gradient shading band
        for x in 60..940 {
            for dy in 0..6 {
                img.put_pixel(x, 80 + dy, Rgb([12, 12, 12]));
                img.put_pixel(x, 1320 + dy, Rgb([12, 12, 12]));
            }
        }
        for y in 80..1326 {
            for dx in 0..6 {
                img.put_pixel(60 + dx, y, Rgb([12, 12, 12]));
                img.put_pixel(934 + dx, y, Rgb([12, 12, 12]));
            }
        }
        for y in 200..420 {
            let v = (40 + ((y - 200) * 180) / 220) as u8;
            for x in 140..860 {
                img.put_pixel(x, y, Rgb([v, v, v]));
            }
        }
        for row in 0..6 {
            let y0 = 520 + row * 110 + u32::from(page_idx) * 8;
            for y in y0..(y0 + 18) {
                for x in 180..820 {
                    img.put_pixel(x, y, Rgb([16, 16, 16]));
                }
            }
        }
        zip.start_file(format!("m{:02}.png", page_idx + 1), opt)
            .unwrap();
        zip.write_all(&png_bytes(&img)).unwrap();
    }
    zip.finish().unwrap();
}

fn raw_entity_bytes(payload: &EntityPayload) -> Option<Vec<u8>> {
    match payload {
        EntityPayload::Raw(b) => Some(b.clone()),
        EntityPayload::RawBlob(blob) => blob.read_bytes().ok(),
        _ => None,
    }
}

fn mean_chroma_of_kfx_images(kfx: &KfxContainer) -> f64 {
    let mut sum = 0.0f64;
    let mut count = 0u64;
    for ent in &kfx.entities {
        if ent.ftype == 417
            && let Some(bytes) = raw_entity_bytes(&ent.payload)
            && let Ok(img) = image::load_from_memory(&bytes)
        {
            let rgb = img.to_rgb8();
            if rgb.width() < 400 {
                continue;
            }
            for px in rgb.pixels().step_by(17) {
                let mx = px[0].max(px[1]).max(px[2]) as f64;
                let mn = px[0].min(px[1]).min(px[2]) as f64;
                sum += mx - mn;
                count += 1;
            }
        }
    }
    if count == 0 { 0.0 } else { sum / count as f64 }
}

#[test]
fn kaleido_vivid_color_comic_and_540x810_thumbnail_invariant() {
    let dir = temp_dir("vivid-comic");
    let cbz = dir.join("color_comic.cbz");
    make_color_comic_cbz(&cbz);

    // 1. Standard baseline
    let work_std = dir.join("work_std");
    let insp = inspect_source(&cbz, &work_std).unwrap();
    let job_std = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: cbz.clone(),
        title: "Kaleido Color Test".into(),
        author: "Test Artist".into(),
        asin: "B0KLD00001".into(),
        direction: "ltr".into(),
        compress: true,
        kindle_model: KindleModel::ScribeColorsoft,
        color_profile: ColorProfile::Standard,
        local_contrast: false,
        generate_xray: false,
        generate_wordwise: false,
        ..ConvertJob::default()
    };
    let res_std = convert(&job_std, &work_std, |_, _, _| {}).unwrap();
    let kfx_std = KfxContainer::deserialize(&fs::read(&res_std.output).unwrap()).unwrap();
    assert_kfx_firmware_spec("kaleido_std", &kfx_std);

    // 2. Kaleido Vivid + Clarity
    let work_vivid = dir.join("work_vivid");
    let job_vivid = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: cbz,
        title: insp.title,
        author: "Test Artist".into(),
        asin: "B0KLD00002".into(),
        direction: "ltr".into(),
        compress: true,
        kindle_model: KindleModel::ScribeColorsoft,
        color_profile: ColorProfile::Vivid,
        local_contrast: true,
        generate_xray: false,
        generate_wordwise: false,
        ..ConvertJob::default()
    };
    let res_vivid = convert(&job_vivid, &work_vivid, |_, _, _| {}).unwrap();
    let kfx_vivid = KfxContainer::deserialize(&fs::read(&res_vivid.output).unwrap()).unwrap();
    assert_kfx_firmware_spec("kaleido_vivid", &kfx_vivid);

    let std_chroma = mean_chroma_of_kfx_images(&kfx_std);
    let vivid_chroma = mean_chroma_of_kfx_images(&kfx_vivid);
    assert!(
        vivid_chroma > std_chroma + 10.0,
        "Kaleido Vivid should meaningfully boost perceptual chroma (std={std_chroma:.2}, vivid={vivid_chroma:.2})"
    );

    // 3. Stage onto mock Kindle volume and verify upgraded 540×810 4:4:4 lockscreen thumbnail
    let vol = dir.join("Kindle");
    fs::create_dir_all(vol.join("documents")).unwrap();
    fs::create_dir_all(vol.join("system")).unwrap();
    fs::write(
        vol.join("system/version.txt"),
        "Kindle Scribe Colorsoft 5.20.3\n",
    )
    .unwrap();
    let session = UsbMassStorageSession::open(vol.clone()).unwrap();
    let mut dev = KindleDevice::with_session(Box::new(session), "Kindle Scribe Colorsoft");
    dev.copy(
        Path::new(&res_vivid.output),
        &res_vivid.sha256,
        res_vivid.bytes,
        &res_vivid.title,
        |_, _, _| {},
    )
    .unwrap();
    let thumb_path = vol.join("system/thumbnails/thumbnail_B0KLD00002_EBOK_portrait.jpg");
    assert!(thumb_path.exists(), "EBOK lockscreen thumbnail missing");
    let thumb_img = image::load_from_memory(&fs::read(&thumb_path).unwrap()).unwrap();
    assert!(
        thumb_img.width() <= 540 && thumb_img.height() <= 810 && thumb_img.height() >= 540,
        "Expected upgraded 540×810 portrait thumbnail tier, got {}x{}",
        thumb_img.width(),
        thumb_img.height()
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn four_bit_eink_png_manga_kfx_invariant() {
    let dir = temp_dir("four-bit-manga");
    let cbz = dir.join("bw_manga.cbz");
    make_bw_manga_cbz(&cbz);

    let work = dir.join("work");
    let job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: cbz,
        title: "Four-Bit Manga Test".into(),
        author: "Manga Artist".into(),
        asin: "B0MNG00004".into(),
        direction: "rtl".into(),
        compress: true,
        kindle_model: KindleModel::ScribeColorsoft,
        clean_scans: true,
        auto_deskew: true,
        four_bit_png: true,
        generate_xray: false,
        generate_wordwise: false,
        ..ConvertJob::default()
    };
    let res = convert(&job, &work, |_, _, _| {}).unwrap();
    let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
    assert_kfx_firmware_spec("four_bit_manga", &kfx);

    let mut four_bit_png_count = 0usize;
    for ent in &kfx.entities {
        if ent.ftype == 417
            && let Some(bytes) = raw_entity_bytes(&ent.payload)
            && bytes.starts_with(b"\x89PNG\r\n\x1a\n")
            && bytes.len() > 26
        {
            let bit_depth = bytes[24];
            let color_type = bytes[25];
            assert_eq!(bit_depth, 4, "Expected 4-bit grayscale PNG bit_depth=4");
            assert_eq!(color_type, 0, "Expected grayscale PNG color_type=0");
            let dec = image::load_from_memory(&bytes).expect("4-bit PNG must decode cleanly");
            assert!(dec.width() > 200 && dec.height() > 200);
            four_bit_png_count += 1;
        }
    }
    assert!(
        four_bit_png_count >= 3,
        "Expected at least 3 4-bit lossless PNG manga pages in KFX, got {four_bit_png_count}"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// Optional real-fixture bundle emitter for live Kindle Scribe Colorsoft (`ksc`) verification.
/// Run with:
/// `KSC_IMG_VERIFY_OUT=/tmp/ksc-img-verify/bundle cargo test --locked -p kt-engine --test invariants emit_ksc_image_verify_bundle -- --ignored --nocapture`
#[test]
#[ignore = "Manual live-Kindle verification helper"]
fn emit_ksc_image_verify_bundle() {
    let out_root = PathBuf::from(
        std::env::var("KSC_IMG_VERIFY_OUT").expect("set KSC_IMG_VERIFY_OUT before running"),
    );
    let fixtures_root = std::env::var("ADVERSARIAL_FIXTURES_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../adversarial-fixtures")
        })
        .join("02-comics-and-manga");
    let _ = fs::remove_dir_all(&out_root);
    let vol = out_root.join("kindle_vol");
    fs::create_dir_all(vol.join("documents")).unwrap();
    fs::create_dir_all(vol.join("system/thumbnails")).unwrap();
    fs::write(
        vol.join("system/version.txt"),
        "Kindle Scribe Colorsoft 5.20.3\n",
    )
    .unwrap();

    // 1. Real Color Comic (.cb7) with Kaleido Vivid + Clarity + Rainbow Eraser
    let color_src = fixtures_root.join("11-color-comic-7zip.cb7");
    let color_work = out_root.join("work_color");
    let color_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: color_src,
        title: "Kaleido Vivid Color Comic".into(),
        author: "Image Engine Verify".into(),
        asin: "B0IMGCL001".into(),
        direction: "ltr".into(),
        compress: true,
        kindle_model: KindleModel::ScribeColorsoft,
        color_profile: ColorProfile::Vivid,
        local_contrast: true,
        clean_scans: true,
        rainbow_eraser: true,
        auto_deskew: true,
        generate_xray: false,
        generate_wordwise: false,
        ..ConvertJob::default()
    };
    let res_color = convert(&color_job, &color_work, |_, _, _| {}).unwrap();
    let kfx_color = KfxContainer::deserialize(&fs::read(&res_color.output).unwrap()).unwrap();
    assert_kfx_firmware_spec("ksc_color_vivid", &kfx_color);
    eprintln!(
        "Color Comic KFX: {} ({} pages, {} bytes)",
        res_color.output, res_color.pages, res_color.bytes
    );

    // 2. Real Bad-Scan Manga (.cbz) with 4-bit E-Ink Lossless PNG + Deskew + Screentone + Bleed/Mosquito Clean
    let manga_src = fixtures_root.join("08-manga-bad-scans-torture.cbz");
    let manga_work = out_root.join("work_manga");
    let manga_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: manga_src,
        title: "Manga 4-Bit Lossless PNG".into(),
        author: "Image Engine Verify".into(),
        asin: "B0IMGMN002".into(),
        direction: "rtl".into(),
        compress: true,
        kindle_model: KindleModel::ScribeColorsoft,
        color_profile: ColorProfile::Standard,
        local_contrast: true,
        clean_scans: true,
        auto_deskew: true,
        four_bit_png: true,
        generate_xray: false,
        generate_wordwise: false,
        ..ConvertJob::default()
    };
    let res_manga = convert(&manga_job, &manga_work, |_, _, _| {}).unwrap();
    let kfx_manga = KfxContainer::deserialize(&fs::read(&res_manga.output).unwrap()).unwrap();
    assert_kfx_firmware_spec("ksc_manga_4bit", &kfx_manga);
    let mut png4_count = 0usize;
    for ent in &kfx_manga.entities {
        if ent.ftype == 417
            && let Some(b) = raw_entity_bytes(&ent.payload)
            && b.starts_with(b"\x89PNG\r\n\x1a\n")
            && b.len() > 26
            && b[24] == 4
            && b[25] == 0
        {
            png4_count += 1;
        }
    }
    eprintln!(
        "Manga 4-bit KFX: {} ({} pages, {} bytes, {} 4-bit PNG resources)",
        res_manga.output, res_manga.pages, res_manga.bytes, png4_count
    );

    // Stage both onto kindle_vol (exact documents/*.kfx + system/thumbnails/thumbnail_*_EBOK_portrait.jpg)
    let session = UsbMassStorageSession::open(vol.clone()).unwrap();
    let mut dev = KindleDevice::with_session(Box::new(session), "Kindle Scribe Colorsoft");
    for res in [&res_color, &res_manga] {
        let receipt = dev
            .copy(
                Path::new(&res.output),
                &res.sha256,
                res.bytes,
                &res.title,
                |_, _, _| {},
            )
            .unwrap();
        eprintln!("Staged onto kindle_vol: {:?}", receipt.path);
    }
}
