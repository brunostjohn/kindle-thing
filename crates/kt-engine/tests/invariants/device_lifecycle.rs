//! Self-contained Kindle on-device lifecycle invariants:
//! - EBOK transfer + lockscreen cover thumbnail + X-Ray / Word Wise SQLite sidecar schemas
//! - In-place cover swap + Auto-Group + bulk metadata/series patch preserving `.sdr` & M7
//! - PDOC -> EBOK upgrade + active reading-progress safety guard
//! - Full reprocess round-trip preserving PDOC identity & `.sdr` reading progress
//! - FAT32/MTP special-char filename sanitization + coverless auto-cover generation

use super::kfx_spec::{assert_kfx_firmware_spec, title_metadata_val};
use image::{Rgb, RgbImage};
use kt_core::{
    model::ConvertJob,
    settings::{KindleModel, SeriesTitleFormat},
};
use kt_engine::{
    auto_group::build_auto_group_plan,
    books::{convert, inspect_source},
    device::{CopyOptions, DeviceMetadataUpdateOptions, KindleDevice, UsbMassStorageSession},
    images::encode_opaque_jpeg_rgb,
    kfx::{KfxContainer, KfxMetadataPatch},
    pdoc_upgrade::{PdocLocalHint, build_pdoc_upgrade_plan_with_base},
};
use std::{
    fs::{self, File},
    io::Write as _,
    path::{Path, PathBuf},
};
use uuid::Uuid;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

fn receipt_docs_rel(segs: &[String]) -> String {
    let trimmed = if segs.first().is_some_and(|s| s == "documents") {
        &segs[1..]
    } else {
        segs
    };
    trimmed.join("/")
}

fn make_mock_kindle(tag: &str) -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("kt-devinv-{tag}-{}", Uuid::new_v4()));
    let vol = root.join("Kindle");
    fs::create_dir_all(vol.join("documents")).unwrap();
    fs::create_dir_all(vol.join("system")).unwrap();
    fs::write(
        vol.join("system/version.txt"),
        "Kindle Scribe Colorsoft 5.20.3\n",
    )
    .unwrap();
    (root, vol)
}

fn make_minimal_epub(path: &Path, title: &str, author: &str, with_cover: bool) {
    let mut zip = ZipWriter::new(File::create(path).unwrap());
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let defl = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file("mimetype", stored).unwrap();
    zip.write_all(b"application/epub+zip").unwrap();
    zip.start_file("META-INF/container.xml", defl).unwrap();
    zip.write_all(
        br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
    ).unwrap();
    let cover_item = if with_cover {
        r#"<item id="cov" href="cover.jpg" media-type="image/jpeg" properties="cover-image"/>"#
    } else {
        ""
    };
    let escaped_title = title.replace('&', "&amp;").replace('<', "&lt;");
    let escaped_author = author.replace('&', "&amp;").replace('<', "&lt;");
    let opf = format!(
        r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">inv-epub</dc:identifier><dc:title>{escaped_title}</dc:title><dc:creator>{escaped_author}</dc:creator><dc:language>en</dc:language></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/>{cover_item}</manifest><spine><itemref idref="c1"/></spine></package>"#
    );
    zip.start_file("OEBPS/content.opf", defl).unwrap();
    zip.write_all(opf.as_bytes()).unwrap();
    zip.start_file("OEBPS/ch1.xhtml", defl).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter 1</h1><p>Elena Vance and Marcus Sterling studied the luminous observatory inside the Veridian Citadel. Elena Vance noted every extraordinary ephemeral phenomenon with meticulous precision and unwavering perseverance.</p><p>Marcus Sterling returned to the Veridian Citadel after crossing the labyrinthine meridian corridor where Elena Vance archived ancient manuscripts.</p></body></html>"#,
    ).unwrap();
    if with_cover {
        let img = RgbImage::from_pixel(400, 600, Rgb([180, 50, 50]));
        zip.start_file("OEBPS/cover.jpg", stored).unwrap();
        zip.write_all(&encode_opaque_jpeg_rgb(&img, 85).unwrap())
            .unwrap();
    }
    zip.finish().unwrap();
}

#[test]
fn ebok_sidecars_cover_swap_and_sqlite_integrity_invariant() {
    let (root, vol) = make_mock_kindle("ebok-sidecars");
    let epub = root.join("citadel.epub");
    make_minimal_epub(&epub, "Veridian Citadel", "Jane Doe", true);

    let work = root.join("work");
    let insp = inspect_source(&epub, &work).unwrap();
    let job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: epub,
        title: insp.title,
        author: insp.author,
        asin: "B0INV00001".into(),
        language: "en".into(),
        kindle_model: KindleModel::ScribeColorsoft,
        generate_xray: true,
        generate_wordwise: true,
        ..ConvertJob::default()
    };
    let res = convert(&job, &work, |_, _, _| {}).unwrap();
    let kfx_path = PathBuf::from(&res.output);
    let kfx = KfxContainer::deserialize(&fs::read(&kfx_path).unwrap()).unwrap();
    assert_kfx_firmware_spec("ebok_sidecars", &kfx);
    assert_eq!(title_metadata_val(&kfx, "cde_content_type"), Some("EBOK"));
    assert_eq!(title_metadata_val(&kfx, "ASIN"), Some("B0INV00001"));

    // Transfer onto mock Kindle UMS volume
    let session = UsbMassStorageSession::open(vol.clone()).unwrap();
    let mut dev = KindleDevice::with_session(Box::new(session), "Kindle Scribe Colorsoft");
    let receipt = dev
        .copy(&kfx_path, &res.sha256, res.bytes, &res.title, |_, _, _| {})
        .unwrap();

    // 1. Lockscreen thumbnail MUST land at exact Kindle path & decode as JPEG
    let thumb = vol.join("system/thumbnails/thumbnail_B0INV00001_EBOK_portrait.jpg");
    assert!(thumb.exists(), "EBOK lockscreen thumbnail missing");
    let thumb_orig_bytes = fs::read(&thumb).unwrap();
    assert!(image::load_from_memory(&thumb_orig_bytes).is_ok());

    // 2. X-Ray (.asc) & Word Wise (.kll) & offline klld MUST be valid SQLite databases
    let remote_rel = receipt_docs_rel(&receipt.path);
    let stem = Path::new(&remote_rel)
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let sdr = vol
        .join("documents")
        .join(Path::new(&remote_rel).parent().unwrap_or(Path::new("")))
        .join(format!("{stem}.sdr"));
    let xray_db = sdr.join("XRAY.entities.B0INV00001.asc");
    let ww_db = sdr.join("LanguageLayer.en.B0INV00001.kll");
    let klld_db = vol.join("system/kll/kll.en.en.klld");
    assert!(xray_db.exists(), "X-Ray .asc missing in .sdr");
    assert!(ww_db.exists(), "Word Wise .kll missing in .sdr");
    assert!(
        klld_db.exists(),
        "Offline Word Wise klld missing in system/kll"
    );

    let xconn = rusqlite::Connection::open(&xray_db).unwrap();
    let entity_count: i64 = xconn
        .query_row("SELECT COUNT(*) FROM entity", [], |r| r.get(0))
        .unwrap();
    assert!(entity_count > 0, "X-Ray entity table must be populated");

    let wconn = rusqlite::Connection::open(&ww_db).unwrap();
    let gloss_count: i64 = wconn
        .query_row("SELECT COUNT(*) FROM glosses", [], |r| r.get(0))
        .unwrap();
    assert!(gloss_count > 0, "Word Wise glosses table must be populated");

    // Seed reading progress file in .sdr and perform in-place cover swap
    fs::write(sdr.join("progress.kfx-yjr"), b"saved-reading-pos-77").unwrap();
    let new_cov_img = RgbImage::from_pixel(400, 600, Rgb([20, 175, 90]));
    let new_cov_jpg = encode_opaque_jpeg_rgb(&new_cov_img, 88).unwrap();
    dev.swap_book_cover_in_place(&remote_rel, &new_cov_jpg)
        .unwrap();

    // Cover swap MUST update BOTH thumbnail and KFX while leaving .sdr untouched!
    assert_ne!(fs::read(&thumb).unwrap(), thumb_orig_bytes);
    assert_eq!(
        fs::read(sdr.join("progress.kfx-yjr")).unwrap(),
        b"saved-reading-pos-77"
    );
    let swapped_kfx =
        KfxContainer::deserialize(&fs::read(vol.join("documents").join(&remote_rel)).unwrap())
            .unwrap();
    assert_kfx_firmware_spec("after_cover_swap", &swapped_kfx);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn auto_group_pdoc_upgrade_and_reprocess_preserve_sdr_and_m7() {
    let (root, vol) = make_mock_kindle("lifecycle-full");
    let cbz = root.join("vol1.cbz");
    let mut z = ZipWriter::new(File::create(&cbz).unwrap());
    let opt = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for i in 1..=3u8 {
        let img = RgbImage::from_pixel(500, 750, Rgb([40 * i, 90, 180]));
        z.start_file(format!("{i:02}.jpg"), opt).unwrap();
        z.write_all(&encode_opaque_jpeg_rgb(&img, 85).unwrap())
            .unwrap();
    }
    z.finish().unwrap();

    // Convert two volumes as PDOC comics and copy them onto Kindle
    let session = UsbMassStorageSession::open(vol.clone()).unwrap();
    let mut dev = KindleDevice::with_session(Box::new(session), "Kindle Scribe Colorsoft");
    let mut remote_paths = Vec::new();
    for (idx, title) in [(1, "Akira Vol. 1"), (2, "Akira Vol. 2")] {
        let work = root.join(format!("w{idx}"));
        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: cbz.clone(),
            title: title.into(),
            author: "Katsuhiro Otomo".into(),
            direction: "rtl".into(),
            compress: true,
            kindle_model: KindleModel::ScribeColorsoft,
            generate_xray: false,
            generate_wordwise: false,
            ..ConvertJob::default()
        };
        let res = convert(&job, &work, |_, _, _| {}).unwrap();
        let rec = dev
            .copy(
                Path::new(&res.output),
                &res.sha256,
                res.bytes,
                &res.title,
                |_, _, _| {},
            )
            .unwrap();
        remote_paths.push(receipt_docs_rel(&rec.path));
    }

    // Seed real .sdr progress on Vol. 1
    let v1_stem = Path::new(&remote_paths[0])
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let v1_sdr = vol
        .join("documents")
        .join(
            Path::new(&remote_paths[0])
                .parent()
                .unwrap_or(Path::new("")),
        )
        .join(format!("{v1_stem}.sdr"));
    fs::create_dir_all(&v1_sdr).unwrap();
    fs::write(v1_sdr.join("Akira.kfx-yjr"), b"page-3-checkpoint").unwrap();

    // 1. Auto-Group detects the 2 ungrouped volumes cleanly
    let books = dev.list_books().unwrap();
    let ag = build_auto_group_plan(&books, SeriesTitleFormat::PrefixSeries);
    assert_eq!(
        ag.proposals.len(),
        1,
        "Auto-Group should propose 1 Akira series"
    );
    assert_eq!(ag.proposals[0].members.len(), 2);

    // 2. PDOC -> EBOK upgrade planner matches offline hints cleanly & guards active progress
    let hints = vec![PdocLocalHint {
        title: "Akira Vol. 1".into(),
        author: "Katsuhiro Otomo".into(),
        series: "Akira".into(),
        series_index: "1".into(),
        asin: "B0AKIRA001".into(),
        ..Default::default()
    }];
    let plan = build_pdoc_upgrade_plan_with_base(&books, None, &hints, None, None, |_, _, _| {});
    assert!(
        plan.items
            .iter()
            .any(|c| c.proposed_asin.as_deref() == Some("B0AKIRA001")),
        "PDOC upgrade planner must match offline B0AKIRA001 hint"
    );

    // 3. Apply in-place metadata + series + EBOK upgrade on Vol. 2 and verify M7 & thumbnail
    let upd = DeviceMetadataUpdateOptions {
        targets: vec![remote_paths[1].clone()],
        patch: KfxMetadataPatch {
            series: Some("Akira".into()),
            series_index: Some("2".into()),
            series_title_format: Some(SeriesTitleFormat::PrefixSeries),
            asin: Some("B0AKIRA002".into()),
            ..Default::default()
        },
        auto_number_series: false,
        start_index: 1,
        organize_folder_layout: None,
    };
    let rep = dev
        .update_books_metadata_in_place(&upd, |_, _, _| {})
        .unwrap();
    assert_eq!(rep.updated, 1);
    let kfx2 =
        KfxContainer::deserialize(&fs::read(vol.join("documents").join(&remote_paths[1])).unwrap())
            .unwrap();
    assert_kfx_firmware_spec("upgraded_v2", &kfx2);
    assert_eq!(title_metadata_val(&kfx2, "cde_content_type"), Some("EBOK"));

    // 4. Full reprocess round-trip on Vol. 1 preserves original PDOC path & .sdr reading progress!
    let pull_dir = root.join("pulled");
    let (pulled, errs) = dev
        .download_books_for_reprocess(&[remote_paths[0].clone()], &pull_dir, |_, _, _| {})
        .unwrap();
    assert!(errs.is_empty() && pulled.len() == 1);
    let orig_asin = pulled[0].meta.asin.clone().unwrap_or_default();
    let rep_work = root.join("reconvert");
    let rep_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: pulled[0].local_path.clone(),
        title: pulled[0].meta.title.clone(),
        author: pulled[0].meta.author.clone(),
        asin: orig_asin.clone(),
        direction: "rtl".into(),
        compress: true,
        kindle_model: KindleModel::ScribeColorsoft,
        generate_xray: false,
        generate_wordwise: false,
        replace_documents_path: Some(pulled[0].origin_documents_path.clone()),
        ..ConvertJob::default()
    };
    let rep_res = convert(&rep_job, &rep_work, |_, _, _| {}).unwrap();
    let receipt = dev
        .copy_with_options(
            Path::new(&rep_res.output),
            &rep_res.sha256,
            rep_res.bytes,
            &rep_res.title,
            CopyOptions {
                replace_documents_path: rep_job.replace_documents_path.as_deref(),
                ..CopyOptions::default()
            },
            |_, _, _| {},
        )
        .unwrap();
    let replaced_rel = receipt_docs_rel(&receipt.path);
    assert_eq!(
        replaced_rel, remote_paths[0],
        "reprocess must replace at exact original documents path"
    );
    assert_eq!(
        fs::read(v1_sdr.join("Akira.kfx-yjr")).unwrap(),
        b"page-3-checkpoint",
        "reprocess must preserve .sdr reading progress untouched"
    );
    let rep_kfx =
        KfxContainer::deserialize(&fs::read(vol.join("documents").join(&remote_paths[0])).unwrap())
            .unwrap();
    assert_kfx_firmware_spec("reprocessed_v1", &rep_kfx);
    assert_eq!(
        title_metadata_val(&rep_kfx, "ASIN"),
        Some(orig_asin.as_str())
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn special_fat32_mtp_filenames_and_coverless_autogen_invariants() {
    let (root, vol) = make_mock_kindle("fat32-coverless");
    let epub = root.join(r#"Dune & The Art of "Testing" — Special.epub"#);
    make_minimal_epub(
        &epub,
        r#"Dune & The Art of "Testing" — Special"#,
        "Frank Tester",
        false,
    );

    let work = root.join("work");
    let insp = inspect_source(&epub, &work).unwrap();
    let job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: epub,
        title: insp.title,
        author: insp.author,
        auto_generate_covers: true,
        kindle_model: KindleModel::ScribeColorsoft,
        generate_xray: false,
        generate_wordwise: false,
        ..ConvertJob::default()
    };
    let res = convert(&job, &work, |_, _, _| {}).unwrap();
    let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
    assert_kfx_firmware_spec("coverless_special", &kfx);
    assert!(
        title_metadata_val(&kfx, "cover_image").is_some(),
        "coverless EPUB with auto_generate_covers=true must embed a cover_image in KFX"
    );
    let sidecar_has_thumb = fs::read_dir(work.join("sidecars"))
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().starts_with("thumbnail_"));
    assert!(
        sidecar_has_thumb,
        "coverless EPUB with auto_generate_covers=true must emit lockscreen thumbnail sidecar"
    );
    assert_eq!(
        title_metadata_val(&kfx, "title"),
        Some(r#"Dune & The Art of "Testing" — Special"#)
    );

    // Transfer onto Kindle -> filename MUST strip illegal FAT32/MTP chars while title stays intact!
    let session = UsbMassStorageSession::open(vol.clone()).unwrap();
    let mut dev = KindleDevice::with_session(Box::new(session), "Kindle Scribe Colorsoft");
    let rec = dev
        .copy(
            Path::new(&res.output),
            &res.sha256,
            res.bytes,
            &res.title,
            |_, _, _| {},
        )
        .unwrap();
    let fname = rec.path.last().map(String::as_str).unwrap_or("");
    for bad in ['"', ':', '*', '?', '<', '>', '|', '\\', '/'] {
        assert!(
            !fname.contains(bad),
            "device filename '{fname}' must not contain illegal char '{bad}'"
        );
    }

    let _ = fs::remove_dir_all(&root);
}
