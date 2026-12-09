use super::{make_mock_kindle_vol, make_test_page};
use crate::{
    device::{CopyOptions, DeviceMetadataUpdateOptions, KindleDevice, UsbMassStorageSession},
    pdoc_upgrade::is_pdoc_kfx_entry,
};
use kt_core::settings::{ComicPanelMode, SeriesTitleFormat};
use kt_kfx::{
    kfx::{KfxContainer, KfxMetadataPatch, extract_kfx_comic_to_cbz},
    kfx_comic::{ComicKfxOptions, write_comic_kfx_with_options},
};
use kt_metadata::normalize_asin;
use std::{
    fs::{self, File},
    io::Read,
};

#[test]
fn full_documents_detection_in_place_kfx_metadata_update_and_comic_reprocess() {
    let vol = make_mock_kindle_vol("in-place-meta", "Kindle Scribe Colorsoft 5.20.3\n");
    let root = vol.parent().unwrap().to_path_buf();
    let docs = vol.join("documents");
    let downloads = docs.join("Downloads");
    let dicts = docs.join("dictionaries");
    fs::create_dir_all(&downloads).unwrap();
    fs::create_dir_all(&dicts).unwrap();
    fs::write(docs.join("My Clippings.txt"), b"clippings").unwrap();
    fs::write(dicts.join("Oxford.kfx"), b"ignored-dict").unwrap();

    // Build two real DRM-free comic KFX files OUTSIDE `Kindle Thing/` (one with HDV tiles!)
    let kfx1_path = downloads.join("Berserk A.kfx");
    let mut pages1 = vec![
        make_test_page(400, 600, [200, 40, 40], 0),
        make_test_page(2000, 1200, [240, 240, 240], 1), // >1920px => triggers HDV tiling!
    ];
    let opts_hdv = ComicKfxOptions {
        panel_mode: ComicPanelMode::Off,
        facing_pages: false,
        hdv_tiles: true,
        thumbnails: true,
        ..Default::default()
    };
    write_comic_kfx_with_options(
        &mut pages1,
        &kfx1_path,
        "The Black Swordsman",
        "Unknown",
        "rtl",
        "11111111111111111111111111111111",
        None,
        &opts_hdv,
        |_, _| {},
    )
    .unwrap();

    let kfx2_path = docs.join("Berserk B.kfx");
    let mut pages2 = vec![
        make_test_page(400, 600, [40, 40, 200], 0),
        make_test_page(400, 600, [230, 230, 230], 1),
    ];
    write_comic_kfx_with_options(
        &mut pages2,
        &kfx2_path,
        "Brand of Sacrifice",
        "Unknown",
        "rtl",
        "22222222222222222222222222222222",
        None,
        &ComicKfxOptions {
            panel_mode: ComicPanelMode::Off,
            facing_pages: false,
            hdv_tiles: false,
            thumbnails: false,
            ..Default::default()
        },
        |_, _| {},
    )
    .unwrap();

    // Add sibling .sdr reading progress to Berserk A so we verify it survives untouched!
    let sdr1 = downloads.join("Berserk A.sdr");
    fs::create_dir_all(&sdr1).unwrap();
    fs::write(sdr1.join("progress.kfx-yjr"), b"page-42-bookmark").unwrap();

    let session = UsbMassStorageSession::open(vol.clone()).unwrap();
    let mut dev = KindleDevice::with_session(Box::new(session), "Kindle Scribe");

    // 1. Full documents/ scan sees BOTH books outside `Kindle Thing/` and ignores dictionaries & clippings
    let books = dev.list_books().unwrap();
    assert_eq!(books.len(), 2);
    assert!(books.iter().all(|b| !b.in_kindle_thing));
    assert!(books.iter().all(|b| b.is_comic && b.direction == "rtl"));
    assert!(
        books
            .iter()
            .any(|b| b.documents_path == "Downloads/Berserk A.kfx")
    );
    assert!(books.iter().any(|b| b.documents_path == "Berserk B.kfx"));

    // 2. Bulk in-place metadata + series + auto-number + tags update (preserving .sdr!)
    let update_opts = DeviceMetadataUpdateOptions {
        targets: vec!["Downloads/Berserk A.kfx".into(), "Berserk B.kfx".into()],
        patch: KfxMetadataPatch {
            author: Some("Kentaro Miura".into()),
            series: Some("Berserk".into()),
            series_title_format: Some(SeriesTitleFormat::PrefixSeries),
            tags: Some(vec!["Manga".into(), "Dark Fantasy".into()]),
            publisher: Some("Dark Horse".into()),
            language: Some("en".into()),
            ..Default::default()
        },
        auto_number_series: true,
        start_index: 1,
        organize_folder_layout: None,
    };
    let report = dev
        .update_books_metadata_in_place(&update_opts, |_, _, _| {})
        .unwrap();
    assert_eq!(report.updated, 2);
    assert_eq!(report.skipped, 0);
    assert!(report.errors.is_empty());

    // Verify .sdr reading progress survived completely untouched in place!
    assert_eq!(
        fs::read(sdr1.join("progress.kfx-yjr")).unwrap(),
        b"page-42-bookmark"
    );

    // Verify re-listing reads back updated title, author, series, series_index, tags, publisher!
    let after = dev.list_books().unwrap();
    let b1 = after
        .iter()
        .find(|b| b.documents_path == "Downloads/Berserk A.kfx")
        .unwrap();
    assert_eq!(b1.title, "Berserk 01 - The Black Swordsman");
    assert_eq!(b1.author, "Kentaro Miura");
    assert_eq!(b1.series, "Berserk");
    assert_eq!(b1.series_index, "1");
    assert_eq!(b1.tags, vec!["Manga", "Dark Fantasy"]);
    assert_eq!(b1.publisher, "Dark Horse");

    let b2 = after
        .iter()
        .find(|b| b.documents_path == "Berserk B.kfx")
        .unwrap();
    assert_eq!(b2.title, "Berserk 02 - Brand of Sacrifice");
    assert_eq!(b2.series, "Berserk");
    assert_eq!(b2.series_index, "2");

    // Verify M7 compliance: kindle_title_metadata has ZERO forbidden non-standard keys!
    let kfx1_bytes = fs::read(&kfx1_path).unwrap();
    let parsed1 = KfxContainer::deserialize(&kfx1_bytes).unwrap();
    let md1 = parsed1.root_ion(490).unwrap();
    let cats = md1.field(491).and_then(|v| v.as_list()).unwrap();
    let title_cat = cats
        .iter()
        .find(|c| c.field(495).and_then(|v| v.as_str()) == Some("kindle_title_metadata"))
        .unwrap();
    for entry in title_cat.field(258).and_then(|v| v.as_list()).unwrap() {
        let k = entry.field(492).and_then(|v| v.as_str()).unwrap_or("");
        assert!(
            !matches!(
                k,
                "series_name" | "series_position" | "title_sort" | "author_sort" | "subject"
            ),
            "M7 violation in patched KFX: forbidden key {k}"
        );
    }

    // 3. Pull HDV-tiled KFX comic for reprocessing -> extracts lossless CBZ reconstructing 2000x1200 page!
    let pull_dir = root.join("pulled");
    let (pulled, errs) = dev
        .download_books_for_reprocess(&["Downloads/Berserk A.kfx".into()], &pull_dir, |_, _, _| {})
        .unwrap();
    assert!(errs.is_empty(), "unexpected errors: {errs:?}");
    assert_eq!(pulled.len(), 1);
    assert_eq!(pulled[0].origin_documents_path, "Downloads/Berserk A.kfx");
    assert_eq!(pulled[0].meta.series, "Berserk");
    assert_eq!(pulled[0].meta.tags, vec!["Manga", "Dark Fantasy"]);

    // Verify extracted CBZ has BOTH pages with exact reconstructed 2000x1200 dimensions + ComicInfo.xml!
    let extracted = extract_kfx_comic_to_cbz(&kfx1_bytes, &pull_dir.join("check.cbz")).unwrap();
    assert_eq!(extracted.pages, 2);
    let cbz_file = File::open(&pulled[0].local_path).unwrap();
    let mut zip = zip::ZipArchive::new(cbz_file).unwrap();
    assert_eq!(zip.len(), 3); // 0001.jpg, 0002.jpg, ComicInfo.xml
    let mut p2_bytes = Vec::new();
    zip.by_name("0002.jpg")
        .unwrap()
        .read_to_end(&mut p2_bytes)
        .unwrap();
    let p2_img = image::load_from_memory(&p2_bytes).unwrap();
    assert_eq!((p2_img.width(), p2_img.height()), (2000, 1200));

    // 4. Copying reprocessed book back with `replace_documents_path` replaces in-place & keeps .sdr!
    let replacement_src = root.join("reprocessed.kfx");
    fs::write(&replacement_src, &kfx1_bytes).unwrap();
    let receipt = dev
        .copy_with_options(
            &replacement_src,
            "aaaaaaaaaaaaaaaa",
            kfx1_bytes.len() as u64,
            "Berserk 01",
            CopyOptions {
                replace_documents_path: Some("Downloads/Berserk A.kfx"),
                ..CopyOptions::default()
            },
            |_, _, _| {},
        )
        .unwrap();
    assert_eq!(
        receipt.path,
        vec!["documents", "Downloads", "Berserk A.kfx"]
    );
    assert_eq!(
        fs::read(sdr1.join("progress.kfx-yjr")).unwrap(),
        b"page-42-bookmark"
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn pdoc_to_ebok_batch_upgrade_flips_cde_and_writes_lockscreen_thumbnail() {
    let vol = make_mock_kindle_vol("pdoc-ebok", "Kindle Paperwhite 5.20.3\n");
    let root = vol.parent().unwrap().to_path_buf();
    let docs = vol.join("documents");
    let downloads = docs.join("Downloads");
    fs::create_dir_all(&downloads).unwrap();

    let kfx_path = downloads.join("Berserk Vol 1.kfx");
    let mut pages = vec![
        make_test_page(400, 600, [180, 30, 30], 0),
        make_test_page(400, 600, [240, 240, 240], 1),
    ];
    write_comic_kfx_with_options(
        &mut pages,
        &kfx_path,
        "Berserk Vol. 1",
        "Kentaro Miura",
        "rtl",
        "11111111111111111111111111111111",
        None,
        &ComicKfxOptions {
            panel_mode: ComicPanelMode::Off,
            facing_pages: false,
            hdv_tiles: false,
            thumbnails: false,
            ..Default::default()
        },
        |_, _| {},
    )
    .unwrap();

    let session = UsbMassStorageSession::open(vol.clone()).unwrap();
    let mut dev = KindleDevice::with_session(Box::new(session), "Kindle Paperwhite");

    let before = dev.list_books().unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].cde_content_type, "PDOC");
    assert!(before[0].asin.as_deref().and_then(normalize_asin).is_none());
    assert!(is_pdoc_kfx_entry(&before[0]));

    let patches = vec![(
        before[0].documents_path.clone(),
        KfxMetadataPatch {
            asin: Some("B073ZJV2VG".into()),
            publisher: Some("Dark Horse Manga".into()),
            ..KfxMetadataPatch::default()
        },
    )];
    let report = dev
        .update_books_metadata_batch(&patches, |_, _, _| {})
        .unwrap();
    assert_eq!(report.updated, 1);
    assert_eq!(report.skipped, 0);
    assert!(report.errors.is_empty());

    // Re-inspect directly on disk and via list_books()
    let (inspected, _) = KfxContainer::inspect_file(&kfx_path).unwrap();
    assert_eq!(inspected.asin, "B073ZJV2VG");
    assert_eq!(inspected.cde_content_type, "EBOK");
    assert_eq!(inspected.publisher, "Dark Horse Manga");
    assert_eq!(inspected.title, "Berserk Vol. 1");

    let after = dev.list_books().unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].cde_content_type, "EBOK");
    assert_eq!(after[0].asin.as_deref(), Some("B073ZJV2VG"));
    assert!(!is_pdoc_kfx_entry(&after[0]));

    // Verify EBOK lockscreen cover thumbnail was automatically written!
    let thumb_path = vol
        .join("system")
        .join("thumbnails")
        .join("thumbnail_B073ZJV2VG_EBOK_portrait.jpg");
    assert!(
        thumb_path.exists(),
        "expected EBOK thumbnail at {}",
        thumb_path.display()
    );
    let thumb_bytes = fs::read(&thumb_path).unwrap();
    let thumb_img = image::load_from_memory(&thumb_bytes).unwrap();
    assert!(thumb_img.width() > 0 && thumb_img.height() > 0);

    let _ = fs::remove_dir_all(root);
}
