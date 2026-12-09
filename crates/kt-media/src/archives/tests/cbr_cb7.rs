use super::sample_jpeg_bytes;
use crate::{archives::*, images::CANCELLED_ERROR_MARKER};
use std::{
    fs::{self, File},
    io::{Cursor, Write},
    sync::atomic::AtomicBool,
};

#[test]
fn native_cbr_rar5_solid_and_rar4_inspect_and_extract_safely() {
    let dir =
        std::env::temp_dir().join(format!("kindle-thing-cbr-native-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();

    let p1 = sample_jpeg_bytes(220, 40, 40);
    let p2 = sample_jpeg_bytes(40, 200, 60);
    let p10 = sample_jpeg_bytes(40, 60, 220);
    let comic_xml =
        b"<ComicInfo><Writer>Kazuo Umezu</Writer><Manga>YesAndRightToLeft</Manga></ComicInfo>";

    // Test BOTH RAR5 (solid + compressed) AND legacy RAR4 (compressed)
    for (label, ver, solid) in [
        ("rar5-solid.cbr", rars::ArchiveVersion::Rar50, true),
        ("rar4-legacy.cbr", rars::ArchiveVersion::Rar29, false),
    ] {
        let cbr_path = dir.join(label);
        let mut builder = rars::Builder::new(ver)
            .compression_level(Some(3))
            .solid(solid);
        builder
            .add_bytes(b"ch1/page10.jpg".to_vec(), p10.clone(), None, None)
            .unwrap();
        builder
            .add_bytes(b"ch1/page2.jpg".to_vec(), p2.clone(), None, None)
            .unwrap();
        builder
            .add_bytes(b"ch1/page1.jpg".to_vec(), p1.clone(), None, None)
            .unwrap();
        builder
            .add_bytes(b"ComicInfo.xml".to_vec(), comic_xml.to_vec(), None, None)
            .unwrap();
        builder
            .add_unix_symlink(
                b"ch1/escape_link.jpg".to_vec(),
                b"/etc/passwd".to_vec(),
                false,
                None,
                None,
            )
            .unwrap();
        builder
            .add_bytes(b"notes.txt".to_vec(), b"junk".to_vec(), None, None)
            .unwrap();
        builder
            .add_bytes(
                b"__MACOSX/._page1.jpg".to_vec(),
                b"MAC".to_vec(),
                None,
                None,
            )
            .unwrap();
        builder.write_to_path(&cbr_path, None).unwrap();

        assert_eq!(
            detect_comic_archive_kind(&cbr_path),
            Some(ComicArchiveKind::Cbr)
        );

        // Fast inspection reads headers + cover + ComicInfo without unpacking to disk
        let inspected = inspect_cbr_or_cb7(&cbr_path).unwrap();
        assert_eq!(
            inspected.entries,
            vec!["ch1/page1.jpg", "ch1/page2.jpg", "ch1/page10.jpg"]
        );
        assert_eq!(inspected.first_image_bytes.as_deref(), Some(p1.as_slice()));
        assert!(
            inspected
                .comic_info_xml
                .as_deref()
                .unwrap()
                .contains("Kazuo Umezu")
        );
        assert_eq!(inspected.is_solid, solid);

        // Streaming extraction writes ONLY safe comic images + ComicInfo.xml with progress
        let out_dir = dir.join(format!("out-{label}"));
        let mut progress_steps = Vec::new();
        extract_cbr_or_cb7_to_dir_with_progress(&cbr_path, &out_dir, |done, total| {
            progress_steps.push((done, total));
        })
        .unwrap();
        assert_eq!(progress_steps.last().copied(), Some((4, 4)));
        assert_eq!(fs::read(out_dir.join("ch1/page1.jpg")).unwrap(), p1);
        assert_eq!(fs::read(out_dir.join("ch1/page2.jpg")).unwrap(), p2);
        assert_eq!(fs::read(out_dir.join("ch1/page10.jpg")).unwrap(), p10);
        assert!(out_dir.join("ComicInfo.xml").is_file());
        assert!(!out_dir.join("notes.txt").exists());
        assert!(!out_dir.join("ch1/escape_link.jpg").exists());
    }

    // Verify path sanitizer rejects traversal, absolute, drive-letter, NUL, and hidden paths
    for bad in [
        "../../evil.jpg",
        "/etc/passwd.jpg",
        "C:\\windows\\evil.jpg",
        "ch1/bad\0name.jpg",
        ".hidden.jpg",
        "__MACOSX/._001.jpg",
    ] {
        assert!(
            safe_relative_archive_path(bad).is_none(),
            "expected sanitizer to reject {bad:?}"
        );
    }

    // Corrupt .cbr must fail cleanly
    let bad_cbr = dir.join("corrupt.cbr");
    fs::write(&bad_cbr, b"definitely not a rar file").unwrap();
    assert!(inspect_cbr_or_cb7(&bad_cbr).is_err());

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn native_cb7_lzma2_inspects_extracts_and_magic_sniffs_misnamed_archives() {
    let dir =
        std::env::temp_dir().join(format!("kindle-thing-cb7-native-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();

    let p1 = sample_jpeg_bytes(200, 120, 40);
    let p2 = sample_jpeg_bytes(40, 120, 200);
    let comic_xml =
        b"<ComicInfo><Writer>Naoki Urasawa</Writer><Manga>YesAndRightToLeft</Manga></ComicInfo>";

    let cb7_path = dir.join("monster-vol1.cb7");
    {
        let mut sz = sevenz_rust2::ArchiveWriter::create(&cb7_path).unwrap();
        sz.push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("vol1/010.jpg"),
            Some(Cursor::new(&p2)),
        )
        .unwrap();
        sz.push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("vol1/002.jpg"),
            Some(Cursor::new(&p1)),
        )
        .unwrap();
        sz.push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("ComicInfo.xml"),
            Some(Cursor::new(&comic_xml[..])),
        )
        .unwrap();
        sz.push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("../escape.jpg"),
            Some(Cursor::new(&b"EVIL"[..])),
        )
        .unwrap();
        sz.push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("readme.txt"),
            Some(Cursor::new(&b"skip me"[..])),
        )
        .unwrap();
        sz.finish().unwrap();
    }

    assert_eq!(
        detect_comic_archive_kind(&cb7_path),
        Some(ComicArchiveKind::Cb7)
    );

    let inspected = inspect_cbr_or_cb7(&cb7_path).unwrap();
    assert_eq!(inspected.entries, vec!["vol1/002.jpg", "vol1/010.jpg"]);
    assert_eq!(inspected.first_image_bytes.as_deref(), Some(p1.as_slice()));
    assert!(
        inspected
            .comic_info_xml
            .as_deref()
            .unwrap()
            .contains("Naoki Urasawa")
    );

    let out_dir = dir.join("out-cb7");
    let mut steps = Vec::new();
    extract_cbr_or_cb7_to_dir_with_progress(&cb7_path, &out_dir, |done, total| {
        steps.push((done, total));
    })
    .unwrap();
    assert_eq!(steps.last().copied(), Some((3, 3)));
    assert_eq!(fs::read(out_dir.join("vol1/002.jpg")).unwrap(), p1);
    assert_eq!(fs::read(out_dir.join("vol1/010.jpg")).unwrap(), p2);
    assert!(out_dir.join("ComicInfo.xml").is_file());
    assert!(!out_dir.join("readme.txt").exists());
    assert!(!dir.join("escape.jpg").exists());

    // Misnamed archive sniffing: a real 7z file renamed with `.cbr` extension is detected as Cb7!
    let misnamed = dir.join("actually-7z.cbr");
    fs::copy(&cb7_path, &misnamed).unwrap();
    assert_eq!(
        detect_comic_archive_kind(&misnamed),
        Some(ComicArchiveKind::Cb7)
    );
    assert_eq!(
        inspect_cbr_or_cb7(&misnamed).unwrap().entries,
        vec!["vol1/002.jpg", "vol1/010.jpg"]
    );

    // Real ZIP renamed `.cbr` is detected as Cbz!
    let zip_as_cbr = dir.join("actually-zip.cbr");
    {
        let mut zw = zip::ZipWriter::new(File::create(&zip_as_cbr).unwrap());
        zw.start_file("001.jpg", zip::write::SimpleFileOptions::default())
            .unwrap();
        zw.write_all(&p1).unwrap();
        zw.finish().unwrap();
    }
    assert_eq!(
        detect_comic_archive_kind(&zip_as_cbr),
        Some(ComicArchiveKind::Cbz)
    );

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn streaming_cbr_and_cb7_trim_cancel_and_batch_samples() {
    let dir = std::env::temp_dir().join(format!("kindle-stream-arch-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();

    let p1 = sample_jpeg_bytes(220, 40, 40);
    let p2 = sample_jpeg_bytes(40, 220, 40);
    let p3 = sample_jpeg_bytes(40, 40, 220);
    let p4 = sample_jpeg_bytes(220, 220, 40);
    let xml = b"<ComicInfo><Series>StreamTest</Series></ComicInfo>";

    // Build solid RAR5 .cbr (out-of-order members)
    let cbr_path = dir.join("solid.cbr");
    {
        let mut b = rars::Builder::new(rars::ArchiveVersion::Rar50)
            .compression_level(Some(3))
            .solid(true);
        b.add_bytes(b"ch1/page10.jpg".to_vec(), p4.clone(), None, None)
            .unwrap();
        b.add_bytes(b"ch1/page1.jpg".to_vec(), p1.clone(), None, None)
            .unwrap();
        b.add_bytes(b"ComicInfo.xml".to_vec(), xml.to_vec(), None, None)
            .unwrap();
        b.add_bytes(b"ch1/page3.jpg".to_vec(), p3.clone(), None, None)
            .unwrap();
        b.add_bytes(b"ch1/page2.jpg".to_vec(), p2.clone(), None, None)
            .unwrap();
        b.write_to_path(&cbr_path, None).unwrap();
    }

    // Build LZMA2 .cb7 (out-of-order entries)
    let cb7_path = dir.join("lzma2.cb7");
    {
        let mut sz = sevenz_rust2::ArchiveWriter::create(&cb7_path).unwrap();
        sz.push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("ch1/page10.jpg"),
            Some(Cursor::new(&p4)),
        )
        .unwrap();
        sz.push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("ch1/page2.jpg"),
            Some(Cursor::new(&p2)),
        )
        .unwrap();
        sz.push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("ComicInfo.xml"),
            Some(Cursor::new(&xml[..])),
        )
        .unwrap();
        sz.push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("ch1/page1.jpg"),
            Some(Cursor::new(&p1)),
        )
        .unwrap();
        sz.push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("ch1/page3.jpg"),
            Some(Cursor::new(&p3)),
        )
        .unwrap();
        sz.finish().unwrap();
    }

    for archive_path in [&cbr_path, &cb7_path] {
        // Batch sample page reader opens archive once and returns all requested keys
        let samples = read_cbr_or_cb7_sample_pages(
            archive_path,
            &["ch1/page1.jpg", "ch1/page3.jpg", "ch1/page10.jpg"],
        );
        assert_eq!(samples.get("ch1/page1.jpg"), Some(&p1));
        assert_eq!(samples.get("ch1/page3.jpg"), Some(&p3));
        assert_eq!(samples.get("ch1/page10.jpg"), Some(&p4));

        // Full streaming pass returns all 4 sorted pages + ComicInfo.xml
        let mut got: Vec<(usize, String, Vec<u8>)> = Vec::new();
        let (sorted, ci) =
            stream_cbr_or_cb7_pages_cancellable(archive_path, 0, 0, None, |idx, rel, bytes| {
                got.push((idx, rel, bytes));
                Ok(())
            })
            .unwrap();
        assert_eq!(
            sorted,
            vec![
                "ch1/page1.jpg",
                "ch1/page2.jpg",
                "ch1/page3.jpg",
                "ch1/page10.jpg"
            ]
        );
        assert!(ci.as_deref().unwrap().contains("StreamTest"));
        got.sort_by_key(|(idx, _, _)| *idx);
        assert_eq!(got.len(), 4);
        assert_eq!(got[0].2, p1);
        assert_eq!(got[1].2, p2);
        assert_eq!(got[2].2, p3);
        assert_eq!(got[3].2, p4);

        // Trimmed streaming pass (trim_leading=1, trim_trailing=1) yields only page2 and page3
        let mut trimmed: Vec<(usize, String, Vec<u8>)> = Vec::new();
        let (_, ci_trim) =
            stream_cbr_or_cb7_pages_cancellable(archive_path, 1, 1, None, |idx, rel, bytes| {
                trimmed.push((idx, rel, bytes));
                Ok(())
            })
            .unwrap();
        assert!(ci_trim.as_deref().unwrap().contains("StreamTest"));
        trimmed.sort_by_key(|(idx, _, _)| *idx);
        assert_eq!(trimmed.len(), 2);
        assert_eq!(trimmed[0], (0, "ch1/page2.jpg".to_owned(), p2.clone()));
        assert_eq!(trimmed[1], (1, "ch1/page3.jpg".to_owned(), p3.clone()));

        // Pre-cancelled stream aborts cleanly with CANCELLED_ERROR_MARKER
        let cancelled = AtomicBool::new(true);
        let err =
            stream_cbr_or_cb7_pages_cancellable(archive_path, 0, 0, Some(&cancelled), |_, _, _| {
                Ok(())
            })
            .unwrap_err()
            .to_string();
        assert!(err.contains(CANCELLED_ERROR_MARKER), "{err}");
    }

    let _ = fs::remove_dir_all(dir);
}
