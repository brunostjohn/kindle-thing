use super::{make_mock_kindle_vol, write_minimal_epub};
use crate::device::{
    CopyOptions, KindleDevice, MTP_UPLOAD_CHUNK_BYTES, MTP_UPLOAD_POOL_BUFFERS,
    UsbMassStorageSession, mtp_stream::with_overlapped_reader_stream,
    parse_hash_prefix_from_filename, session::format_from_filename,
};
use kt_core::{
    settings::{DeviceFolderLayout, KindleModel},
    text::clean_filename_stem,
};
use rustc_hash::FxHashSet;
use std::{
    fs,
    io::Read,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[test]
fn parses_hash_prefix_clean_title_and_format_from_filenames() {
    assert_eq!(
        parse_hash_prefix_from_filename("Dune-abcdef0123456789.kfx"),
        Some("abcdef0123456789".into())
    );
    assert_eq!(
        parse_hash_prefix_from_filename("Frank Herbert/Dune-ABCDEF0123456789.kfx"),
        Some("abcdef0123456789".into())
    );
    assert_eq!(parse_hash_prefix_from_filename("Catch-22.epub"), None);
    assert_eq!(parse_hash_prefix_from_filename("Book-12345678.kfx"), None);
    assert_eq!(
        parse_hash_prefix_from_filename("Book-zzzzzzzzzzzzzzzz.kfx"),
        None
    );
    assert_eq!(clean_filename_stem("Dune-abcdef0123456789.kfx"), "Dune");
    assert_eq!(clean_filename_stem("Catch-22.epub"), "Catch-22");
    assert_eq!(format_from_filename("Dune-abcdef0123456789.kfx"), "KFX");
    assert_eq!(format_from_filename("book.azw3"), "AZW3");
}

#[test]
fn ums_detects_kindle_model_from_version_txt() {
    let vol = make_mock_kindle_vol("model", "Kindle Colorsoft 5.18.1 (123456)\n");
    let root = vol.parent().unwrap().to_path_buf();
    let session = UsbMassStorageSession::open(vol).unwrap();
    let dev = KindleDevice::with_session(Box::new(session), "Kindle");
    assert_eq!(dev.info().detected_model, Some(KindleModel::Colorsoft));
    assert_eq!(dev.device_name(), "Kindle");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn copy_with_options_subfolders_inspect_metadata_and_nested_delete() {
    let vol = make_mock_kindle_vol("nested", "Kindle Scribe 5.17.3\n");
    let root = vol.parent().unwrap().to_path_buf();
    let thumb_bytes = b"\xff\xd8\xff\xe0dummythumbjpg";
    fs::write(
        vol.join("system/thumbnails/thumbnail_B00DUNE999_EBOK_portrait.jpg"),
        thumb_bytes,
    )
    .unwrap();

    let local_dir = root.join("local");
    fs::create_dir_all(local_dir.join("sidecars")).unwrap();
    let epub_src = local_dir.join("dune.epub");
    write_minimal_epub(&epub_src, "Dune", "Frank Herbert", "B00DUNE999");
    let epub_size = fs::metadata(&epub_src).unwrap().len();
    fs::write(
        local_dir.join("sidecars/XRAY.entities.B00DUNE999.asc"),
        b"xray-data",
    )
    .unwrap();

    let second_src = local_dir.join("akira.pdf");
    fs::write(&second_src, b"%PDF-1.4 dummy").unwrap();
    let second_size = fs::metadata(&second_src).unwrap().len();

    let session = UsbMassStorageSession::open(vol.clone()).unwrap();
    let mut dev = KindleDevice::with_session(Box::new(session), "Kindle Scribe");
    assert_eq!(dev.info().detected_model, Some(KindleModel::Scribe));

    let receipt = dev
        .copy_with_options(
            &epub_src,
            "0123456789abcdef9999",
            epub_size,
            "Dune",
            CopyOptions {
                folder_layout: DeviceFolderLayout::ByAuthorSeries,
                author: "Frank Herbert",
                series: "Dune Chronicles",
                ..CopyOptions::default()
            },
            |_, _, _| {},
        )
        .unwrap();
    assert_eq!(
        receipt.path,
        vec![
            "documents",
            "Kindle Thing",
            "Frank Herbert",
            "Dune Chronicles",
            "Dune-0123456789abcdef.epub",
        ]
    );
    assert!(
        vol.join("documents/Kindle Thing/Frank Herbert/Dune Chronicles/Dune-0123456789abcdef.sdr/XRAY.entities.B00DUNE999.asc")
            .is_file()
    );

    let receipt2 = dev
        .copy_with_options(
            &second_src,
            "fedcba9876543210aaaa",
            second_size,
            "Akira",
            CopyOptions {
                folder_layout: DeviceFolderLayout::ByAuthor,
                author: "Katsuhiro Otomo",
                series: "",
                ..CopyOptions::default()
            },
            |_, _, _| {},
        )
        .unwrap();
    assert_eq!(
        receipt2.path,
        vec![
            "documents",
            "Kindle Thing",
            "Katsuhiro Otomo",
            "Akira-fedcba9876543210.pdf",
        ]
    );

    let books = dev.list_books().unwrap();
    assert_eq!(books.len(), 2);

    let dune = books
        .iter()
        .find(|b| b.filename == "Dune-0123456789abcdef.epub")
        .unwrap();
    assert_eq!(
        dune.relative_path,
        "Frank Herbert/Dune Chronicles/Dune-0123456789abcdef.epub"
    );
    assert_eq!(dune.title, "Dune");
    assert_eq!(dune.author, "Frank Herbert");
    assert_eq!(dune.format, "EPUB");
    assert_eq!(dune.asin.as_deref(), Some("B00DUNE999"));
    assert_eq!(dune.hash_prefix.as_deref(), Some("0123456789abcdef"));
    assert_eq!(dune.cover_jpeg.as_deref(), Some(thumb_bytes.as_slice()));

    let akira = books
        .iter()
        .find(|b| b.filename == "Akira-fedcba9876543210.pdf")
        .unwrap();
    assert_eq!(
        akira.relative_path,
        "Katsuhiro Otomo/Akira-fedcba9876543210.pdf"
    );
    assert_eq!(akira.title, "Akira");
    assert_eq!(akira.format, "PDF");
    assert_eq!(akira.hash_prefix.as_deref(), Some("fedcba9876543210"));

    // Delete first by relative_path (removes book + sibling .sdr)
    dev.delete_book("Frank Herbert/Dune Chronicles/Dune-0123456789abcdef.epub")
        .unwrap();
    assert!(
        !vol.join("documents/Kindle Thing/Frank Herbert/Dune Chronicles/Dune-0123456789abcdef.sdr")
            .exists()
    );
    // Delete second by bare filename inside nested subfolder
    dev.delete_book("Akira-fedcba9876543210.pdf").unwrap();
    assert!(dev.list_books().unwrap().is_empty());

    let _ = fs::remove_dir_all(root);
}

#[test]
fn copy_with_options_honors_cancellation_and_cleans_up_partial_file() {
    let vol = make_mock_kindle_vol("cancel", "Kindle 5.19.2\n");
    let root = vol.parent().unwrap().to_path_buf();
    let src = root.join("large.kfx");
    let payload = vec![0x42u8; 600 * 1024];
    fs::write(&src, &payload).unwrap();

    // 1. Pre-cancelled transfer
    let pre_cancel = AtomicBool::new(true);
    let session = UsbMassStorageSession::open(vol.clone()).unwrap();
    let mut dev = KindleDevice::with_session(Box::new(session), "Kindle");
    let err = dev
        .copy_with_options(
            &src,
            "1111222233334444",
            payload.len() as u64,
            "Cancelled Book",
            CopyOptions {
                cancel: Some(&pre_cancel),
                ..CopyOptions::default()
            },
            |_, _, _| {},
        )
        .unwrap_err();
    assert!(err.to_string().to_ascii_lowercase().contains("cancelled"));
    assert!(
        !vol.join("documents/Kindle Thing/Cancelled Book-1111222233334444.kfx")
            .exists()
    );

    // 2. Mid-transfer cancellation after first 256 KiB chunk removes partial file
    let mid_cancel = Arc::new(AtomicBool::new(false));
    let mid_cancel_cb = Arc::clone(&mid_cancel);
    let session2 = UsbMassStorageSession::open(vol.clone()).unwrap();
    let mut dev2 = KindleDevice::with_session(Box::new(session2), "Kindle");
    let err2 = dev2
        .copy_with_options(
            &src,
            "5555666677778888",
            payload.len() as u64,
            "Mid Cancel",
            CopyOptions {
                cancel: Some(mid_cancel.as_ref()),
                ..CopyOptions::default()
            },
            move |_, msg, _| {
                if msg.contains("Copying to Kindle ·") {
                    mid_cancel_cb.store(true, Ordering::Relaxed);
                }
            },
        )
        .unwrap_err();
    assert!(err2.to_string().to_ascii_lowercase().contains("cancelled"));
    assert!(
        !vol.join("documents/Kindle Thing/Mid Cancel-5555666677778888.kfx")
            .exists()
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn read_vocab_db_bytes_and_session_download_put_bytes() {
    let vol = make_mock_kindle_vol("vocab", "Kindle 5.19.2\n");
    let root = vol.parent().unwrap().to_path_buf();
    fs::create_dir_all(vol.join("system/vocabulary")).unwrap();
    let fake_db = b"SQLite format 3\0vocab-test-bytes";
    fs::write(vol.join("system/vocabulary/vocab.db"), fake_db).unwrap();

    let session = UsbMassStorageSession::open(vol.clone()).unwrap();
    let mut dev = KindleDevice::with_session(Box::new(session), "Kindle");
    let got = dev.read_vocab_db_bytes().unwrap().unwrap();
    assert_eq!(got, fake_db);

    let sess = dev.session_mut().unwrap();
    let folder = sess.ensure_kindle_thing_folder().unwrap();
    let handle = sess.put_bytes(folder, "state.bin", b"hello-sdr").unwrap();
    let downloaded = sess.download_object(handle).unwrap();
    assert_eq!(downloaded, b"hello-sdr");

    let _ = fs::remove_dir_all(root);
}

#[test]
fn overlapped_reader_stream_coalesces_short_reads_recycles_buffers_and_honors_cancel() {
    struct ShortReader {
        data: Vec<u8>,
        pos: usize,
        max_step: usize,
    }
    impl Read for ShortReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            let n = buf.len().min(self.max_step).min(self.data.len() - self.pos);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    // 1. Multi-chunk payload (> MTP_UPLOAD_POOL_BUFFERS) with 17 KiB short reads coalesces into
    //    full MTP_UPLOAD_CHUNK_BYTES chunks and recycles at most MTP_UPLOAD_POOL_BUFFERS buffers.
    let total_len = 4 * MTP_UPLOAD_CHUNK_BYTES + 123_456;
    let expected: Vec<u8> = (0..total_len)
        .map(|i| ((i * 31 + 7) & 0xFF) as u8)
        .collect();
    let reader = ShortReader {
        data: expected.clone(),
        pos: 0,
        max_step: 17 * 1024,
    };
    let mut received = Vec::with_capacity(total_len);
    let mut chunk_lens = Vec::new();
    let mut seen_ptrs = FxHashSet::default();
    with_overlapped_reader_stream(reader, total_len as u64, None, |rx| {
        while let Ok(item) = rx.recv_blocking() {
            let bytes = item?;
            chunk_lens.push(bytes.len());
            seen_ptrs.insert(bytes.as_ptr() as usize);
            received.extend_from_slice(&bytes);
            // Drop `bytes` explicitly so its backing Vec recycles into the pool.
            drop(bytes);
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(received, expected);
    assert_eq!(chunk_lens.len(), 5);
    assert!(chunk_lens[..4].iter().all(|&l| l == MTP_UPLOAD_CHUNK_BYTES));
    assert_eq!(chunk_lens[4], 123_456);
    assert!(
        seen_ptrs.len() <= MTP_UPLOAD_POOL_BUFFERS,
        "expected <= {} recycled buffers, saw {} unique addresses",
        MTP_UPLOAD_POOL_BUFFERS,
        seen_ptrs.len()
    );

    // 2. Empty file produces 0 chunks cleanly.
    let empty_count = with_overlapped_reader_stream(std::io::empty(), 0, None, |rx| {
        let mut n = 0usize;
        while rx.recv_blocking().is_ok() {
            n += 1;
        }
        Ok(n)
    })
    .unwrap();
    assert_eq!(empty_count, 0);

    // 3. Cancellation stops the scoped reader immediately without hanging.
    let cancel = AtomicBool::new(false);
    let reader2 = ShortReader {
        data: expected,
        pos: 0,
        max_step: 16 * 1024,
    };
    let cancel_res =
        with_overlapped_reader_stream(reader2, total_len as u64, Some(&cancel), |rx| {
            let first = rx.recv_blocking().unwrap()?;
            assert_eq!(first.len(), MTP_UPLOAD_CHUNK_BYTES);
            cancel.store(true, Ordering::Relaxed);
            drop(first);
            Ok(())
        });
    assert!(cancel_res.is_ok());
}

#[test]
fn replace_in_place_cleans_stale_old_asin_sidecars_and_keeps_yjf_progress() {
    let vol = make_mock_kindle_vol("stale-sidecars", "Kindle 5.19.2\n");
    let root = vol.parent().unwrap().to_path_buf();

    let book_dir = vol.join("documents/Kindle Thing/Dale Carnegie");
    let sdr_dir = book_dir.join("HowToWin.sdr");
    fs::create_dir_all(&sdr_dir).unwrap();
    fs::write(book_dir.join("HowToWin.kfx"), b"old-kfx").unwrap();
    // Stale old-ASIN sidecars + existing reading progress files
    fs::write(sdr_dir.join("XRAY.entities.B00EAXXNGG.asc"), b"old-xray").unwrap();
    fs::write(
        sdr_dir.join("LanguageLayer.en.B00EAXXNGG.kll"),
        b"old-wordwise",
    )
    .unwrap();
    fs::write(sdr_dir.join("HowToWin1234.yjf"), b"krds-progress").unwrap();
    fs::write(sdr_dir.join("HowToWin1234.yjr"), b"krds-backup").unwrap();

    // New local conversion + fresh B003WEAI4E sidecars
    let work = root.join("work");
    let sidecars = work.join("sidecars");
    fs::create_dir_all(&sidecars).unwrap();
    let new_kfx = work.join("book.kfx");
    let new_payload = b"new-kfx-payload";
    fs::write(&new_kfx, new_payload).unwrap();
    fs::write(sidecars.join("XRAY.entities.B003WEAI4E.asc"), b"new-xray").unwrap();
    fs::write(
        sidecars.join("LanguageLayer.en.B003WEAI4E.kll"),
        b"new-wordwise",
    )
    .unwrap();

    let session = UsbMassStorageSession::open(vol.clone()).unwrap();
    let mut dev = KindleDevice::with_session(Box::new(session), "Kindle");
    dev.copy_with_options(
        &new_kfx,
        "abcdef1234567890",
        new_payload.len() as u64,
        "HowToWin",
        CopyOptions {
            replace_documents_path: Some("Kindle Thing/Dale Carnegie/HowToWin.kfx"),
            sidecars_dir: Some(&sidecars),
            ..CopyOptions::default()
        },
        |_, _, _| {},
    )
    .unwrap();

    // Old Spanish-ASIN sidecars removed; new English-ASIN sidecars present; progress preserved!
    assert!(!sdr_dir.join("XRAY.entities.B00EAXXNGG.asc").exists());
    assert!(!sdr_dir.join("LanguageLayer.en.B00EAXXNGG.kll").exists());
    assert!(sdr_dir.join("XRAY.entities.B003WEAI4E.asc").is_file());
    assert!(sdr_dir.join("LanguageLayer.en.B003WEAI4E.kll").is_file());
    assert_eq!(
        fs::read(sdr_dir.join("HowToWin1234.yjf")).unwrap(),
        b"krds-progress"
    );
    assert_eq!(
        fs::read(sdr_dir.join("HowToWin1234.yjr")).unwrap(),
        b"krds-backup"
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn prune_empty_folders_removes_empty_legacy_dirs_and_preserves_protected_roots() {
    let vol = make_mock_kindle_vol("prune-empty", "Kindle 5.19.2\n");
    let root = vol.parent().unwrap().to_path_buf();

    fs::create_dir_all(vol.join("documents/Legacy Empty/Nested")).unwrap();
    fs::create_dir_all(vol.join("documents/Downloads/Items01")).unwrap();
    fs::create_dir_all(vol.join("documents/Kindle Thing")).unwrap();
    fs::create_dir_all(vol.join("documents/KeepMe")).unwrap();
    fs::write(vol.join("documents/KeepMe/Book.kfx"), b"keep").unwrap();

    let session = UsbMassStorageSession::open(vol.clone()).unwrap();
    let mut dev = KindleDevice::with_session(Box::new(session), "Kindle");
    let pruned = dev.prune_empty_folders().unwrap();

    assert!(pruned.iter().any(|p| p.contains("Legacy Empty")));
    assert!(!vol.join("documents/Legacy Empty").exists());
    assert!(vol.join("documents/Downloads/Items01").is_dir());
    assert!(vol.join("documents/Kindle Thing").is_dir());
    assert!(vol.join("documents/KeepMe/Book.kfx").is_file());

    let _ = fs::remove_dir_all(root);
}
