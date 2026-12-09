//! Native CBR (RAR5), CB7 (7z), misnamed archive conversion, and KFX disk-spool parity tests.

use super::{copy_dir, fixtures_dir, kfx_audit::assert_kfx_spec_invariants, temp_dir};
use crate::{
    books::{ConvertJob, convert, inspect_source},
    images::image_paths,
};
use std::{fs, path::Path, sync::Mutex};
use uuid::Uuid;

#[test]
fn spooled_kfx_is_byte_identical_to_memory_and_cleans_up_spool() {
    use crate::{
        images::{MediaSpool, prepare_pages_into_spool},
        kfx::{KfxContainer, write_comic_with_progress},
    };

    let root = temp_dir("spool-kfx");
    let comic = root.join("comic");
    copy_dir(&fixtures_dir().join("comic-pages"), &comic);
    let paths = image_paths(&comic).unwrap();
    let identity = Uuid::new_v4().to_string();

    // 1. In-memory path (no spool)
    let mut mem_pages = prepare_pages_into_spool(&paths, true, None, |_| {}).unwrap();
    let mem_out = root.join("mem.kfx");
    let mem_summary = write_comic_with_progress(
        &mut mem_pages,
        &mem_out,
        "Spool Parity Test",
        "Author",
        "rtl",
        &identity,
        None,
        |_, _| {},
    )
    .unwrap();

    // 2. Forced disk-spool path (threshold = 0 bytes -> every page spills to pages.spool)
    let spool_path = root.join("pages.spool");
    let spool_summary = {
        let spool = Mutex::new(MediaSpool::with_threshold(spool_path.clone(), 0));
        let mut spooled_pages =
            prepare_pages_into_spool(&paths, true, Some(&spool), |_| {}).unwrap();
        assert!(spool.lock().unwrap().spooled_bytes() > 0);
        assert!(spool_path.is_file());
        let spooled_out = root.join("spooled.kfx");
        write_comic_with_progress(
            &mut spooled_pages,
            &spooled_out,
            "Spool Parity Test",
            "Author",
            "rtl",
            &identity,
            None,
            |_, _| {},
        )
        .unwrap()
    };
    // Spool file must be auto-deleted on drop
    assert!(!spool_path.exists());

    // Byte-for-byte identical KFX output & payload SHA-1!
    assert_eq!(mem_summary.content_hash, spool_summary.content_hash);
    assert_eq!(mem_summary.bytes, spool_summary.bytes);
    let mem_bytes = fs::read(&mem_out).unwrap();
    let spooled_bytes = fs::read(root.join("spooled.kfx")).unwrap();
    assert_eq!(mem_bytes, spooled_bytes);

    // Header-only inspect_file extracts metadata & cover without deserializing whole file
    let (meta, cover) = KfxContainer::inspect_file(&mem_out).unwrap();
    assert_eq!(meta.title, "Spool Parity Test");
    assert_eq!(meta.authors, vec!["Author"]);
    assert_eq!(meta.cde_content_type, "PDOC");
    let (ext, cov_bytes) = cover.expect("expected cover from inspect_file");
    assert_eq!(ext, "jpg");
    assert!(!cov_bytes.is_empty());

    // Inspecting comic folder generates a lightweight <= 280x400 UI thumbnail
    let info = inspect_source(&comic, &root.join("inspect-thumb")).unwrap();
    let thumb_img = image::open(&info.cover).unwrap();
    assert!(
        thumb_img.width() <= 280 && thumb_img.height() <= 400,
        "expected downscaled UI thumbnail, got {}x{}",
        thumb_img.width(),
        thumb_img.height()
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn converts_native_cbr_rar5_and_cb7_lzma2_and_misnamed_archives_to_validated_kfx() {
    use crate::{ion::IonValue, kfx::KfxContainer};
    use image::{ImageFormat, Rgb, RgbImage};
    use std::io::{Cursor, Write as _};

    let root = temp_dir("native-cbr-cb7");
    let make_page = |r: u8, g: u8, b: u8| -> Vec<u8> {
        let img = RgbImage::from_pixel(600, 900, Rgb([r, g, b]));
        let mut jpg = Vec::new();
        img.write_to(&mut Cursor::new(&mut jpg), ImageFormat::Jpeg)
            .unwrap();
        jpg
    };
    let p1 = make_page(230, 190, 180);
    let p2 = make_page(180, 220, 190);
    let p3 = make_page(180, 195, 230);

    // 1. Real solid RAR5 .cbr with ComicInfo.xml -> inspect_source + convert -> KFX
    let cbr_path = root.join("vagabond-vol1.cbr");
    {
        let xml = br#"<?xml version="1.0"?>
            <ComicInfo>
              <Writer>Takehiko Inoue</Writer>
              <Publisher>Kodansha</Publisher>
              <Manga>YesAndRightToLeft</Manga>
            </ComicInfo>"#;
        let mut b = rars::Builder::new(rars::ArchiveVersion::Rar50)
            .compression_level(Some(3))
            .solid(true);
        b.add_bytes(b"ComicInfo.xml".to_vec(), xml.to_vec(), None, None)
            .unwrap();
        b.add_bytes(b"ch1/001.jpg".to_vec(), p1.clone(), None, None)
            .unwrap();
        b.add_bytes(b"ch1/002.jpg".to_vec(), p2.clone(), None, None)
            .unwrap();
        b.add_bytes(b"ch1/003.jpg".to_vec(), p3.clone(), None, None)
            .unwrap();
        b.write_to_path(&cbr_path, None).unwrap();
    }

    let cbr_info = inspect_source(&cbr_path, &root.join("insp-cbr")).unwrap();
    assert_eq!(cbr_info.kind, "comic");
    assert_eq!(cbr_info.author, "Takehiko Inoue");
    assert_eq!(cbr_info.direction, "rtl");
    assert_eq!(cbr_info.pages, 3);
    assert!(Path::new(&cbr_info.cover).is_file());

    let cbr_out = root.join("out-cbr");
    let cbr_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: cbr_path.clone(),
        title: cbr_info.title,
        author: cbr_info.author,
        direction: cbr_info.direction,
        facing_pages: true,
        thumbnails: true,
        ..Default::default()
    };
    let mut cbr_prog = Vec::new();
    let cbr_res = convert(&cbr_job, &cbr_out, |_, msg, p| {
        cbr_prog.push((msg.to_owned(), p));
    })
    .unwrap();
    assert_eq!(cbr_res.pages, 3);
    assert!(
        cbr_prog.iter().any(|(m, _)| m.contains("Unpacking")),
        "expected unpacking progress for .cbr, got {cbr_prog:?}"
    );
    for w in cbr_prog.windows(2) {
        assert!(w[1].1 >= w[0].1, ".cbr progress moved backward: {w:?}");
    }
    assert!((cbr_prog.last().unwrap().1 - 1.0).abs() < 1e-5);
    // No leftover temp extract-* folder
    assert!(
        !fs::read_dir(&cbr_out)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("extract-"))
    );
    let cbr_kfx = KfxContainer::deserialize(&fs::read(&cbr_res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&cbr_kfx);
    let cats = cbr_kfx
        .root_ion(490)
        .unwrap()
        .field(491)
        .unwrap()
        .as_list()
        .unwrap();
    let title_entries = cats
        .iter()
        .find(|c| c.field(495).and_then(IonValue::as_str) == Some("kindle_title_metadata"))
        .unwrap()
        .field(258)
        .unwrap()
        .as_list()
        .unwrap();
    assert!(title_entries.iter().any(|e| {
        e.field(492).and_then(IonValue::as_str) == Some("publisher")
            && e.field(307).and_then(IonValue::as_str) == Some("Kodansha")
    }));

    // 2. Real LZMA2 .cb7 with ComicInfo.xml -> inspect_source + convert -> KFX
    let cb7_path = root.join("hellboy-issue1.cb7");
    {
        let xml = br#"<?xml version="1.0"?>
            <ComicInfo>
              <Writer>Mike Mignola</Writer>
              <Publisher>Dark Horse</Publisher>
              <Manga>No</Manga>
            </ComicInfo>"#;
        let mut sz = sevenz_rust2::ArchiveWriter::create(&cb7_path).unwrap();
        sz.push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("ComicInfo.xml"),
            Some(Cursor::new(&xml[..])),
        )
        .unwrap();
        sz.push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("001.jpg"),
            Some(Cursor::new(&p1)),
        )
        .unwrap();
        sz.push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("002.jpg"),
            Some(Cursor::new(&p2)),
        )
        .unwrap();
        sz.push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("003.jpg"),
            Some(Cursor::new(&p3)),
        )
        .unwrap();
        sz.finish().unwrap();
    }

    let cb7_info = inspect_source(&cb7_path, &root.join("insp-cb7")).unwrap();
    assert_eq!(cb7_info.kind, "comic");
    assert_eq!(cb7_info.author, "Mike Mignola");
    assert_eq!(cb7_info.direction, "ltr");
    assert_eq!(cb7_info.pages, 3);
    assert!(Path::new(&cb7_info.cover).is_file());

    let cb7_out = root.join("out-cb7");
    let cb7_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: cb7_path,
        title: cb7_info.title,
        author: cb7_info.author,
        direction: cb7_info.direction,
        ..Default::default()
    };
    let mut cb7_prog = Vec::new();
    let cb7_res = convert(&cb7_job, &cb7_out, |_, _, p| cb7_prog.push(p)).unwrap();
    assert_eq!(cb7_res.pages, 3);
    for w in cb7_prog.windows(2) {
        assert!(w[1] >= w[0], ".cb7 progress moved backward: {w:?}");
    }
    assert!((cb7_prog.last().copied().unwrap_or(0.0) - 1.0).abs() < 1e-5);
    assert!(
        !fs::read_dir(&cb7_out)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("extract-"))
    );
    let cb7_kfx = KfxContainer::deserialize(&fs::read(&cb7_res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&cb7_kfx);

    // 3. Misnamed archives: RAR5 file renamed .cbz AND ZIP file renamed .cbr both convert cleanly
    let rar_as_cbz = root.join("misnamed-rar.cbz");
    fs::copy(&cbr_path, &rar_as_cbz).unwrap();
    let mis1_info = inspect_source(&rar_as_cbz, &root.join("insp-mis1")).unwrap();
    assert_eq!(mis1_info.pages, 3);
    let mis1_res = convert(
        &ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: rar_as_cbz,
            title: mis1_info.title,
            author: mis1_info.author,
            direction: mis1_info.direction,
            ..Default::default()
        },
        &root.join("out-mis1"),
        |_, _, _| {},
    )
    .unwrap();
    assert_eq!(mis1_res.pages, 3);
    assert_kfx_spec_invariants(
        &KfxContainer::deserialize(&fs::read(&mis1_res.output).unwrap()).unwrap(),
    );

    let zip_as_cbr = root.join("misnamed-zip.cbr");
    {
        let mut zw = zip::ZipWriter::new(fs::File::create(&zip_as_cbr).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("001.jpg", opts).unwrap();
        zw.write_all(&p1).unwrap();
        zw.start_file("002.jpg", opts).unwrap();
        zw.write_all(&p2).unwrap();
        zw.finish().unwrap();
    }
    let mis2_info = inspect_source(&zip_as_cbr, &root.join("insp-mis2")).unwrap();
    assert_eq!(mis2_info.pages, 2);
    let mis2_res = convert(
        &ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: zip_as_cbr,
            title: mis2_info.title,
            author: mis2_info.author,
            direction: "ltr".into(),
            ..Default::default()
        },
        &root.join("out-mis2"),
        |_, _, _| {},
    )
    .unwrap();
    assert_eq!(mis2_res.pages, 2);
    assert_kfx_spec_invariants(
        &KfxContainer::deserialize(&fs::read(&mis2_res.output).unwrap()).unwrap(),
    );

    let _ = fs::remove_dir_all(root);
}
