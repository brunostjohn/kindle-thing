use super::{make_mock_kindle_vol, write_minimal_epub};
use crate::device::{
    DeviceSession, KindleDevice, MAX_REMOTE_COVER_HEIGHT, MAX_REMOTE_COVER_WIDTH,
    UsbMassStorageSession, cover_extract::normalize_cover_jpeg,
};
#[cfg(unix)]
use crate::device::{
    usb::{VOLUME_STORAGE_CACHE, invalidate_volume_storage_cache},
    volume_storage_info,
};
use anyhow::{Result, bail};
use kt_media::images::encode_opaque_jpeg_rgb;
use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

#[test]
fn normalize_cover_jpeg_resizes_oversized_covers_and_keeps_compact_jpegs() {
    // 1. Oversized 1000x1500 JPEG is downscaled to fit within 280x400 (~267x400)
    let big_rgb = image::RgbImage::from_fn(1000, 1500, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x ^ y) % 256) as u8])
    });
    let big_jpg = encode_opaque_jpeg_rgb(&big_rgb, 92).unwrap();
    let compact = normalize_cover_jpeg(big_jpg.clone()).unwrap();
    let (cw, ch) =
        image::ImageReader::with_format(std::io::Cursor::new(&compact), image::ImageFormat::Jpeg)
            .into_dimensions()
            .unwrap();
    assert!(cw <= MAX_REMOTE_COVER_WIDTH && ch <= MAX_REMOTE_COVER_HEIGHT);
    assert_eq!((cw, ch), (267, 400));
    assert!(compact.len() < big_jpg.len());

    // 2. Compact 200x300 JPEG passes through unchanged with zero re-encoding
    let small_rgb = image::RgbImage::from_pixel(200, 300, image::Rgb([40, 120, 200]));
    let small_jpg = encode_opaque_jpeg_rgb(&small_rgb, 85).unwrap();
    let kept = normalize_cover_jpeg(small_jpg.clone()).unwrap();
    assert_eq!(kept, small_jpg);

    // 3. Oversized 900x1200 PNG is resized to <= 280x400 and encoded as JPEG
    let png_img = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
        900,
        1200,
        image::Rgb([220, 80, 50]),
    ));
    let mut png_bytes = Vec::new();
    png_img
        .write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    let from_png = normalize_cover_jpeg(png_bytes).unwrap();
    assert!(from_png.starts_with(&[0xFF, 0xD8, 0xFF]));
    let (pw, ph) =
        image::ImageReader::with_format(std::io::Cursor::new(&from_png), image::ImageFormat::Jpeg)
            .into_dimensions()
            .unwrap();
    assert!(pw <= MAX_REMOTE_COVER_WIDTH && ph <= MAX_REMOTE_COVER_HEIGHT);
    assert_eq!((pw, ph), (280, 373));
}

#[test]
fn ums_list_books_uses_thumbnail_index_and_resizes_large_thumbnails() {
    let vol = make_mock_kindle_vol("thumb-index", "Kindle Paperwhite 12 5.19.2\n");
    let root = vol.parent().unwrap().to_path_buf();
    let kt_dir = vol.join("documents/Kindle Thing");
    fs::create_dir_all(&kt_dir).unwrap();

    let big_rgb = image::RgbImage::from_pixel(800, 1200, image::Rgb([30, 150, 210]));
    let big_jpg = encode_opaque_jpeg_rgb(&big_rgb, 90).unwrap();
    let small_rgb = image::RgbImage::from_pixel(180, 260, image::Rgb([190, 90, 40]));
    let small_jpg = encode_opaque_jpeg_rgb(&small_rgb, 85).unwrap();

    fs::write(
        vol.join("system/thumbnails/thumbnail_B00BIG0001_EBOK_portrait.jpg"),
        &big_jpg,
    )
    .unwrap();
    fs::write(
        vol.join("system/thumbnails/thumbnail_B00SML0002_EBOK_portrait.jpg"),
        &small_jpg,
    )
    .unwrap();

    write_minimal_epub(
        &kt_dir.join("Big Cover.epub"),
        "Big Cover",
        "Author A",
        "B00BIG0001",
    );
    write_minimal_epub(
        &kt_dir.join("Small Cover.epub"),
        "Small Cover",
        "Author B",
        "B00SML0002",
    );

    let session = UsbMassStorageSession::open(vol).unwrap();
    let mut dev = KindleDevice::with_session(Box::new(session), "Kindle");
    let books = dev.list_books().unwrap();
    assert_eq!(books.len(), 2);

    let b1 = books.iter().find(|b| b.title == "Big Cover").unwrap();
    let b1_cov = b1.cover_jpeg.as_ref().expect("missing big cover");
    let (w1, h1) =
        image::ImageReader::with_format(std::io::Cursor::new(b1_cov), image::ImageFormat::Jpeg)
            .into_dimensions()
            .unwrap();
    assert!(w1 <= MAX_REMOTE_COVER_WIDTH && h1 <= MAX_REMOTE_COVER_HEIGHT);

    let b2 = books.iter().find(|b| b.title == "Small Cover").unwrap();
    assert_eq!(b2.cover_jpeg.as_deref(), Some(small_jpg.as_slice()));

    let _ = fs::remove_dir_all(root);
}

#[test]
fn delete_books_caches_parent_siblings_and_preserves_shared_stem_sdr() {
    struct CountingState {
        // folder_handle -> Vec<(handle, name, is_dir)>
        folders: HashMap<u64, Vec<(u64, String, bool)>>,
        list_calls: HashMap<u64, usize>,
        deleted: Vec<u64>,
    }
    struct CountingSession(Arc<Mutex<CountingState>>);

    impl DeviceSession for CountingSession {
        fn ensure_kindle_thing_folder(&mut self) -> Result<u64> {
            Ok(1)
        }
        fn list_folder_entries(&mut self, folder: u64) -> Result<Vec<(u64, String, u64, bool)>> {
            let mut st = self.0.lock().unwrap();
            *st.list_calls.entry(folder).or_insert(0) += 1;
            Ok(st
                .folders
                .get(&folder)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|(h, n, d)| (h, n, 128, d))
                .collect())
        }
        fn delete_object(&mut self, handle: u64) -> Result<()> {
            let mut st = self.0.lock().unwrap();
            st.deleted.push(handle);
            st.folders.remove(&handle);
            for entries in st.folders.values_mut() {
                entries.retain(|(h, _, _)| *h != handle);
            }
            Ok(())
        }
        fn find_file(&mut self, _folder: u64, _filename: &str) -> Result<Option<u64>> {
            Ok(None)
        }
        fn put_file(
            &mut self,
            _folder: u64,
            _filename: &str,
            _source: &Path,
            _size: u64,
            _on_progress: &mut (dyn FnMut(u64, u64) + Send),
        ) -> Result<u64> {
            bail!("unused")
        }
        fn get_file_size(&mut self, _handle: u64) -> Result<u64> {
            Ok(0)
        }
        fn close(&mut self) -> Result<()> {
            Ok(())
        }
    }

    let state = Arc::new(Mutex::new(CountingState {
        folders: HashMap::from([
            (
                1,
                vec![
                    (10, "Shared.kfx".into(), false),
                    (11, "Shared.epub".into(), false),
                    (12, "Shared.sdr".into(), true),
                    (20, "Solo1.kfx".into(), false),
                    (21, "Solo1.sdr".into(), true),
                    (30, "Solo2.kfx".into(), false),
                    (31, "Solo2.sdr".into(), true),
                ],
            ),
            (12, vec![]),
            (21, vec![]),
            (31, vec![]),
        ]),
        list_calls: HashMap::new(),
        deleted: Vec::new(),
    }));

    let mut dev =
        KindleDevice::with_session(Box::new(CountingSession(Arc::clone(&state))), "Mock Kindle");
    let removed = dev
        .delete_books(&["Shared.kfx".into(), "Solo1.kfx".into(), "Solo2.kfx".into()])
        .unwrap();
    assert_eq!(removed, 3);
    {
        let st = state.lock().unwrap();
        // Root folder 1 was listed ONCE for the whole 3-book batch (zero per-book re-lists).
        assert_eq!(st.list_calls.get(&1).copied(), Some(1));
        assert!(st.deleted.contains(&10));
        assert!(st.deleted.contains(&20));
        assert!(st.deleted.contains(&21));
        assert!(st.deleted.contains(&30));
        assert!(st.deleted.contains(&31));
        // Shared.sdr (12) must remain because Shared.epub (11) is still present!
        assert!(!st.deleted.contains(&12));
    }

    // Deleting the second format now cleans up Shared.sdr (12).
    dev.delete_book("Shared.epub").unwrap();
    assert!(state.lock().unwrap().deleted.contains(&12));
}

#[test]
fn ums_deferred_sync_and_unsynced_replace_persist_and_flush() {
    let vol = make_mock_kindle_vol("defer-sync", "Kindle 5.19.2\n");
    let root = vol.parent().unwrap().to_path_buf();
    let session = UsbMassStorageSession::open(vol.clone()).unwrap();
    let mut dev = KindleDevice::with_session(Box::new(session), "Kindle");

    dev.set_defer_sync(true);
    let sess = dev.session_mut().unwrap();
    let kt = sess.ensure_kindle_thing_folder().unwrap();
    let sdr = sess.ensure_subfolder(kt, "Book.sdr").unwrap().unwrap();
    sess.replace_bytes(sdr, "a.mbp1", b"state-a").unwrap();
    sess.replace_bytes_unsynced(sdr, "b.mbp1", b"state-b")
        .unwrap();
    dev.flush_writes().unwrap();
    dev.set_defer_sync(false);

    assert_eq!(
        fs::read(vol.join("documents/Kindle Thing/Book.sdr/a.mbp1")).unwrap(),
        b"state-a"
    );
    assert_eq!(
        fs::read(vol.join("documents/Kindle Thing/Book.sdr/b.mbp1")).unwrap(),
        b"state-b"
    );
    let _ = fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn volume_storage_info_caches_within_ttl_and_invalidates() {
    let vol = make_mock_kindle_vol("df-cache", "Kindle 5.19.2\n");
    let root = vol.parent().unwrap().to_path_buf();

    invalidate_volume_storage_cache(&vol);
    let first = volume_storage_info(&vol).expect("df -Pk should report temp dir storage");
    assert!(first.total_bytes > 0);
    {
        let cache = VOLUME_STORAGE_CACHE.get().unwrap().lock().unwrap();
        assert!(cache.contains_key(&vol));
    }
    let second = volume_storage_info(&vol).unwrap();
    assert_eq!(first, second);

    invalidate_volume_storage_cache(&vol);
    {
        let cache = VOLUME_STORAGE_CACHE.get().unwrap().lock().unwrap();
        assert!(!cache.contains_key(&vol));
    }
    let _ = fs::remove_dir_all(root);
}
