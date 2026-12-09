//! Self-contained large-file, ZIP64, fast CBZ index, Kindle 2 GiB auto-split, and MTP cover
//! extraction invariants.

use super::kfx_spec::{assert_kfx_firmware_spec, title_metadata_val};
use image::{ColorType, ImageEncoder as _, Rgb, RgbImage};
use kt_core::{
    model::ConvertJob,
    settings::{ColorProfile, KindleModel},
};
use kt_engine::{
    books::{convert, export_book_bundle},
    device::{CopyOptions, KindleDevice, UsbMassStorageSession},
    images::encode_opaque_jpeg_rgb,
    kfx::{KINDLE_KFX_HARD_MAX_BYTES, KfxContainer},
    merger::merge_comic_chapters_to_cbz,
};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{Cursor, Write as _},
    path::{Path, PathBuf},
};
use uuid::Uuid;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kt-large-{tag}-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn noisy_comic_page(seed: u32, w: u32, h: u32) -> RgbImage {
    // High-frequency deterministic artwork so each JPEG page is ~90-140 KB after compression.
    RgbImage::from_fn(w, h, |x, y| {
        let v = x
            .wrapping_mul(37)
            .wrapping_add(y.wrapping_mul(73))
            .wrapping_add(seed.wrapping_mul(1013));
        let h1 = v ^ (v >> 7) ^ (v.wrapping_mul(2654435761) >> 20);
        let r = ((h1 & 0x7F) as u8).saturating_add(((seed * 53) % 120) as u8);
        let g = (((h1 >> 8) & 0x7F) as u8).saturating_add(((seed * 31) % 120) as u8);
        let b = (((h1 >> 16) & 0x7F) as u8).saturating_add(((seed * 71) % 120) as u8);
        Rgb([r, g, b])
    })
}

fn make_chapter_cbz(path: &Path, chapter_seed: u32, pages: usize) {
    let mut zip = ZipWriter::new(File::create(path).unwrap()).set_auto_large_file();
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for p in 0..pages {
        let img = noisy_comic_page(chapter_seed * 100 + p as u32, 900, 1200);
        let jpg = encode_opaque_jpeg_rgb(&img, 88).unwrap();
        zip.start_file(format!("p{:03}.jpg", p + 1), stored)
            .unwrap();
        zip.write_all(&jpg).unwrap();
    }
    zip.finish().unwrap();
}

#[test]
fn oversized_comic_auto_splits_without_reprocessing_caches_exports_and_copies_all_parts() {
    let dir = temp_dir("autosplit");

    // Merge 4 chapters × 3 pages = 12 pages using the ZIP64-enabled comic merger
    let mut ch_paths = Vec::new();
    for ch in 1..=4u32 {
        let p = dir.join(format!("Issue_{ch:02}.cbz"));
        make_chapter_cbz(&p, ch, 3);
        ch_paths.push(p);
    }
    let merged_cbz = dir.join("Omnibus_4_Issues.cbz");
    let merged_pages = merge_comic_chapters_to_cbz(
        &ch_paths,
        &merged_cbz,
        "Epic Omnibus",
        "Test Author",
        Some("Epic Series"),
        Some("1"),
        "ltr",
        |_, _| {},
    )
    .unwrap();
    assert_eq!(merged_pages, 12);

    // Force a tight per-volume KFX budget (~700 KB) so our 12-page comic cleanly triggers
    // the exact zero-reprocess auto-split path used at 1.90 GiB in production.
    let work = dir.join("work");
    let job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: merged_cbz,
        title: "Epic Omnibus".into(),
        author: "Test Author".into(),
        series: "Epic Series".into(),
        asin: "B0BIG00001".into(), // Even if user had an ASIN, split parts MUST get unique PDOC IDs
        direction: "ltr".into(),
        compress: true,
        kindle_model: KindleModel::ScribeColorsoft,
        color_profile: ColorProfile::Standard,
        thumbnails: false,
        hdv_tiles: false,
        generate_xray: false,
        generate_wordwise: false,
        max_kfx_bytes: Some(700 * 1024),
        ..ConvertJob::default()
    };

    let res = convert(&job, &work, |_, _, _| {}).unwrap();
    assert!(res.validated);
    assert_eq!(res.pages, 12, "Total pages across all parts must match 12");
    assert!(
        res.volume_count() >= 2,
        "Expected auto-split into >= 2 volumes, got {}",
        res.volume_count()
    );
    assert!(
        res.split_notice
            .as_deref()
            .is_some_and(|n| n.contains("2 GB") && n.contains("volumes")),
        "Expected clear user split notice, got {:?}",
        res.split_notice
    );

    // Verify EVERY emitted volume holds full Kindle 5.20.3 KFX firmware invariants, unique IDs,
    // PDOC cover compatibility, and strictly obeys the Kindle 2 GiB hard limit.
    let mut all_paths: Vec<(PathBuf, String, u64, String, Option<PathBuf>)> = vec![(
        PathBuf::from(&res.output),
        res.sha256.clone(),
        res.bytes,
        res.title.clone(),
        None,
    )];
    for extra in &res.extra_volumes {
        all_paths.push((
            PathBuf::from(&extra.output),
            extra.sha256.clone(),
            extra.bytes,
            extra.title.clone(),
            extra.sidecars_dir.as_deref().map(PathBuf::from),
        ));
    }

    let mut seen_asins = HashSet::new();
    let mut seen_containers = HashSet::new();
    let mut total_kfx_pages = 0usize;
    let total_vols = all_paths.len();
    for (idx, (path, _, bytes, title, _)) in all_paths.iter().enumerate() {
        assert!(path.is_file(), "Split volume missing: {}", path.display());
        assert_eq!(fs::metadata(path).unwrap().len(), *bytes);
        assert!(*bytes < KINDLE_KFX_HARD_MAX_BYTES);
        assert!(
            title.contains(&format!("Part {} of {total_vols}", idx + 1)),
            "Unexpected split part title: {title}"
        );
        let kfx = KfxContainer::deserialize(&fs::read(path).unwrap()).unwrap();
        assert_kfx_firmware_spec(&format!("autosplit_part_{}", idx + 1), &kfx);
        assert_eq!(
            title_metadata_val(&kfx, "cde_content_type"),
            Some("PDOC"),
            "Auto-split volumes must use PDOC so each part extracts its own cover over MTP"
        );
        let asin = title_metadata_val(&kfx, "ASIN").unwrap().to_owned();
        assert!(
            seen_asins.insert(asin),
            "Auto-split volumes must never collide on ASIN/cdeKey"
        );
        assert!(
            seen_containers.insert(kfx.container_id.clone()),
            "Auto-split volumes must have unique container IDs"
        );
        total_kfx_pages += kfx.entities.iter().filter(|e| e.ftype == 260).count();
    }
    assert_eq!(total_kfx_pages, 12);

    // Cache reuse must return ALL split volumes & notice cleanly without re-converting
    let cached = convert(&job, &work, |_, _, _| {}).unwrap();
    assert!(cached.cached);
    assert_eq!(cached.volume_count(), res.volume_count());
    assert_eq!(cached.split_notice, res.split_notice);

    // Export bundle must export ALL split `.kfx` volumes + thumbnails
    let export_dir = dir.join("exported");
    export_book_bundle(Path::new(&res.output), &export_dir, &job.title).unwrap();
    let exported_kfx_count = fs::read_dir(&export_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "kfx"))
        .count();
    assert_eq!(
        exported_kfx_count, total_vols,
        "export_book_bundle must export all {total_vols} split volumes"
    );

    // Transfer ALL split volumes onto a mock Kindle UMS volume with per-part sidecar thumbnails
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
    for (path, hash, bytes, title, sidecars_dir) in &all_paths {
        dev.copy_with_options(
            path,
            hash,
            *bytes,
            title,
            CopyOptions {
                sidecars_dir: sidecars_dir.as_deref(),
                ..CopyOptions::default()
            },
            |_, _, _| {},
        )
        .unwrap();
    }
    let copied_kfx = fs::read_dir(vol.join("documents/Kindle Thing"))
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "kfx"))
        .count();
    let copied_thumbs = fs::read_dir(vol.join("system/thumbnails"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("thumbnail_"))
        .count();
    assert_eq!(copied_kfx, total_vols);
    assert_eq!(copied_thumbs, total_vols);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn kindle_device_copy_rejects_kfx_at_or_above_2gb_limit() {
    let dir = temp_dir("2gb-guard");
    let vol = dir.join("Kindle");
    fs::create_dir_all(vol.join("documents")).unwrap();
    fs::create_dir_all(vol.join("system")).unwrap();
    fs::write(
        vol.join("system/version.txt"),
        "Kindle Scribe Colorsoft 5.20.3\n",
    )
    .unwrap();
    let fake_kfx = dir.join("huge.kfx");
    fs::write(&fake_kfx, b"CONT").unwrap();

    let session = UsbMassStorageSession::open(vol).unwrap();
    let mut dev = KindleDevice::with_session(Box::new(session), "Kindle Scribe Colorsoft");
    let err = dev
        .copy(
            &fake_kfx,
            "0000000000000000",
            KINDLE_KFX_HARD_MAX_BYTES,
            "Huge Omnibus",
            |_, _, _| {},
        )
        .unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("2 GB"),
        "Expected 2 GB Kindle KFX limit error, got: {msg}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mixed_stored_and_deflated_cbz_fast_index_round_trips_all_pages() {
    let dir = temp_dir("cbz-fast-index");
    let cbz = dir.join("mixed.cbz");
    {
        let mut zip = ZipWriter::new(File::create(&cbz).unwrap()).set_auto_large_file();
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for i in 0..6u8 {
            let img = RgbImage::from_pixel(400, 600, Rgb([30 + i * 35, 100, 220 - i * 30]));
            if i % 2 == 0 {
                let jpg = encode_opaque_jpeg_rgb(&img, 90).unwrap();
                zip.start_file(format!("p{:02}.jpg", i + 1), stored)
                    .unwrap();
                zip.write_all(&jpg).unwrap();
            } else {
                let mut png = Cursor::new(Vec::new());
                image::codecs::png::PngEncoder::new(&mut png)
                    .write_image(&img, 400, 600, ColorType::Rgb8.into())
                    .unwrap();
                zip.start_file(format!("p{:02}.png", i + 1), deflated)
                    .unwrap();
                zip.write_all(&png.into_inner()).unwrap();
            }
        }
        zip.finish().unwrap();
    }

    for compress in [false, true] {
        let work = dir.join(format!("work_{compress}"));
        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: cbz.clone(),
            title: "Mixed CBZ Fast Index".into(),
            direction: "ltr".into(),
            compress,
            kindle_model: KindleModel::ScribeColorsoft,
            generate_xray: false,
            generate_wordwise: false,
            ..ConvertJob::default()
        };
        let res = convert(&job, &work, |_, _, _| {}).unwrap();
        assert_eq!(res.pages, 6);
        let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
        assert_kfx_firmware_spec(&format!("mixed_cbz_{compress}"), &kfx);
    }

    let _ = fs::remove_dir_all(&dir);
}

/// Optional live Kindle Scribe Colorsoft (`ksc`) verifier for auto-split multi-volume PDOC comics
/// WITHOUT copying `/system/thumbnails/` (exact MTP transfer simulation).
/// Run with:
/// `KSC_SPLIT_VERIFY_OUT=/tmp/ksc-split-verify cargo test --locked -p kt-engine --test invariants emit_ksc_autosplit_verify_bundle -- --ignored --nocapture`
#[test]
#[ignore = "Manual live-Kindle auto-split MTP verification helper"]
fn emit_ksc_autosplit_verify_bundle() {
    let out = PathBuf::from(std::env::var("KSC_SPLIT_VERIFY_OUT").unwrap());
    let _ = fs::remove_dir_all(&out);
    fs::create_dir_all(&out).unwrap();
    let fixtures = std::env::var("ADVERSARIAL_FIXTURES_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../adversarial-fixtures")
        })
        .join("02-comics-and-manga");
    let merged = out.join("merged_omnibus.cbz");
    merge_comic_chapters_to_cbz(
        &[
            fixtures.join("11-color-comic-7zip.cb7"),
            fixtures.join("08-manga-bad-scans-torture.cbz"),
        ],
        &merged,
        "Scribe Omnibus AutoSplit",
        "Kindle Thing",
        Some("Scribe Omnibus"),
        Some("1"),
        "ltr",
        |_, _| {},
    )
    .unwrap();
    let work = out.join("work");
    let job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: merged,
        title: "Scribe Omnibus AutoSplit".into(),
        author: "Kindle Thing".into(),
        direction: "ltr".into(),
        compress: true,
        kindle_model: KindleModel::ScribeColorsoft,
        color_profile: ColorProfile::Vivid,
        local_contrast: true,
        clean_scans: true,
        hdv_tiles: true,
        generate_xray: false,
        generate_wordwise: false,
        // Trigger a clean 2-part split across the two merged issues
        max_kfx_bytes: Some(3_500_000),
        ..ConvertJob::default()
    };
    let res = convert(&job, &work, |_, _, _| {}).unwrap();
    eprintln!(
        "Emitted {} volumes: notice={:?}",
        res.volume_count(),
        res.split_notice
    );
    export_book_bundle(Path::new(&res.output), &out.join("kfx_only"), &job.title).unwrap();
}
