//! MTP transfer deduplication, overwrite protection, 4 GiB limit, and thumbnail/X-Ray/Word Wise uploads.

use super::{
    fake_session::{FakeSession, FakeState},
    temp_dir,
};
use crate::device::{DeviceSession, KindleDevice};
use anyhow::Result;
use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

#[test]
fn mtp_copy_deduplicates_refuses_overwrite_and_recovers_on_error() {
    let root = temp_dir("mtp");
    let path = root.join("book.kfx");
    let payload = b"an original generated test payload";
    fs::write(&path, payload).unwrap();
    let content_hash = "0123456789abcdef0123456789abcdef01234567";
    let size = payload.len() as u64;

    // 1. Session reuse + deduplication + monotonic streaming progress
    let state = Arc::new(Mutex::new(FakeState::default()));
    let mut dev = KindleDevice::with_session(
        Box::new(FakeSession {
            state: Arc::clone(&state),
        }),
        "Kindle Scribe",
    );
    let mut copy_updates: Vec<(String, String, f32)> = Vec::new();
    let receipt = dev
        .copy(&path, content_hash, size, "A test book", |stage, msg, p| {
            copy_updates.push((stage.to_owned(), msg.to_owned(), p));
        })
        .unwrap();
    assert_eq!(receipt.bytes, size);
    assert!(
        copy_updates.len() >= 4,
        "expected granular copy progress updates, got {copy_updates:?}"
    );
    assert!(
        copy_updates
            .iter()
            .any(|(s, m, _)| s == "copying" && m.contains("Copying to Kindle"))
    );
    for win in copy_updates.windows(2) {
        assert!(
            win[1].2 >= win[0].2,
            "copy progress moved backward: {:?} -> {:?}",
            win[0],
            win[1]
        );
    }
    assert!((copy_updates.last().unwrap().2 - 1.0).abs() < 1e-5);
    assert_eq!(
        dev.copy(&path, content_hash, size, "A test book", |_, _, _| {})
            .unwrap()
            .bytes,
        size
    );
    assert_eq!(state.lock().unwrap().puts, 1);
    assert_eq!(state.lock().unwrap().closed, 0);
    assert!(dev.is_connected());

    // 2. Existing different-sized file is never overwritten
    {
        let mut st = state.lock().unwrap();
        for (_, data) in st.files.values_mut() {
            *data = b"different".to_vec();
        }
    }
    let err = dev
        .copy(&path, content_hash, size, "A test book", |_, _, _| {})
        .unwrap_err()
        .to_string();
    assert!(err.contains("Nothing was overwritten"), "unexpected: {err}");
    assert_eq!(state.lock().unwrap().puts, 1);
    assert!(!dev.is_connected());

    // 3. Mismatched remote size after upload fails and clears connection
    let state2 = Arc::new(Mutex::new(FakeState {
        corrupt_read: true,
        ..Default::default()
    }));
    let mut dev2 = KindleDevice::with_session(
        Box::new(FakeSession {
            state: Arc::clone(&state2),
        }),
        "Kindle Scribe",
    );
    let err = dev2
        .copy(&path, content_hash, size, "A test book", |_, _, _| {})
        .unwrap_err()
        .to_string();
    assert!(err.contains("file size did not match"), "unexpected: {err}");
    assert!(!dev2.is_connected());
    assert_eq!(state2.lock().unwrap().closed, 1);

    // 4. Local size change rejected before upload
    let state3 = Arc::new(Mutex::new(FakeState::default()));
    let mut dev3 = KindleDevice::with_session(
        Box::new(FakeSession {
            state: Arc::clone(&state3),
        }),
        "Kindle Scribe",
    );
    fs::write(&path, b"changed locally").unwrap();
    let err = dev3
        .copy(&path, content_hash, size, "A test book", |_, _, _| {})
        .unwrap_err()
        .to_string();
    assert!(err.contains("converted file changed"), "unexpected: {err}");
    assert_eq!(state3.lock().unwrap().puts, 0);

    // 5. Disconnect clears handle even when close() fails
    let state4 = Arc::new(Mutex::new(FakeState {
        fail_close: true,
        ..Default::default()
    }));
    let mut dev4 = KindleDevice::with_session(
        Box::new(FakeSession {
            state: Arc::clone(&state4),
        }),
        "Kindle Scribe",
    );
    assert!(dev4.disconnect().is_err());
    assert!(!dev4.is_connected());

    let _ = fs::remove_dir_all(root);
}

#[test]
fn mtp_copy_rejects_files_over_4gb_upfront() {
    let state = Arc::new(Mutex::new(FakeState::default()));
    let mut dev = KindleDevice::with_session(
        Box::new(FakeSession {
            state: Arc::clone(&state),
        }),
        "Kindle Scribe",
    );
    let err = dev
        .copy(
            Path::new("/nonexistent/giant.pdf"),
            "0123456789abcdef",
            u32::MAX as u64 + 1024,
            "Giant Omnibus",
            |_, _, _| {},
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("4 GB"), "unexpected error: {err}");
    assert_eq!(state.lock().unwrap().puts, 0);

    let kfx_err = dev
        .copy(
            Path::new("/nonexistent/giant.kfx"),
            "0123456789abcdef",
            kt_kfx::kfx::KINDLE_KFX_HARD_MAX_BYTES,
            "Giant Omnibus",
            |_, _, _| {},
        )
        .unwrap_err()
        .to_string();
    assert!(kfx_err.contains("2 GB"), "unexpected KFX error: {kfx_err}");
    assert_eq!(state.lock().unwrap().puts, 0);
}

#[test]
fn mtp_copy_uploads_lockscreen_thumbnail_and_sdr_xray_wordwise_sidecars() {
    #[derive(Default)]
    struct SidecarMtpState {
        has_system_folder: bool,
        next_handle: u64,
        subfolders: HashMap<(u64, String), u64>,
        files: HashMap<(u64, String), (u64, Vec<u8>)>,
        puts: usize,
    }

    struct SidecarMtpSession {
        state: Arc<Mutex<SidecarMtpState>>,
    }

    impl DeviceSession for SidecarMtpSession {
        fn ensure_kindle_thing_folder(&mut self) -> Result<u64> {
            Ok(42)
        }
        fn ensure_subfolder(&mut self, parent: u64, name: &str) -> Result<Option<u64>> {
            let mut st = self.state.lock().unwrap();
            if let Some(&h) = st.subfolders.get(&(parent, name.to_owned())) {
                return Ok(Some(h));
            }
            st.next_handle += 1;
            let h = 1000 + st.next_handle;
            st.subfolders.insert((parent, name.to_owned()), h);
            Ok(Some(h))
        }
        fn ensure_system_thumbnails_folder(&mut self) -> Result<Option<u64>> {
            let st = self.state.lock().unwrap();
            if st.has_system_folder {
                Ok(Some(99))
            } else {
                Ok(None)
            }
        }
        fn find_file(&mut self, folder: u64, filename: &str) -> Result<Option<u64>> {
            Ok(self
                .state
                .lock()
                .unwrap()
                .files
                .get(&(folder, filename.to_owned()))
                .map(|(h, _)| *h))
        }
        fn put_file(
            &mut self,
            folder: u64,
            filename: &str,
            source: &Path,
            size: u64,
            on_progress: &mut (dyn FnMut(u64, u64) + Send),
        ) -> Result<u64> {
            let mut st = self.state.lock().unwrap();
            st.puts += 1;
            st.next_handle += 1;
            let h = 5000 + st.next_handle;
            let data = fs::read(source)?;
            on_progress(size, size.max(1));
            st.files.insert((folder, filename.to_owned()), (h, data));
            Ok(h)
        }
        fn get_file_size(&mut self, handle: u64) -> Result<u64> {
            let st = self.state.lock().unwrap();
            let (_, data) = st
                .files
                .values()
                .find(|(h, _)| *h == handle)
                .ok_or_else(|| anyhow::anyhow!("missing handle"))?;
            Ok(data.len() as u64)
        }
        fn close(&mut self) -> Result<()> {
            Ok(())
        }
    }

    let root = temp_dir("mtp-sidecars");
    let kfx_path = root.join("book.kfx");
    let payload = b"synthetic-kfx-main-book-payload";
    fs::write(&kfx_path, payload).unwrap();

    let sidecars_dir = root.join("sidecars");
    fs::create_dir_all(&sidecars_dir).unwrap();
    fs::write(
        sidecars_dir.join("thumbnail_B09TEST123_EBOK_portrait.jpg"),
        b"JPEG_THUMB",
    )
    .unwrap();
    fs::write(
        sidecars_dir.join("XRAY.entities.B09TEST123.asc"),
        b"SQLITE_XRAY",
    )
    .unwrap();
    fs::write(
        sidecars_dir.join("LanguageLayer.en.B09TEST123.kll"),
        b"SQLITE_WORDWISE",
    )
    .unwrap();
    fs::write(sidecars_dir.join("ignored.tmp"), b"SHOULD_NOT_UPLOAD").unwrap();

    let hash = "abcdef0123456789abcdef0123456789abcdef01";
    let size = payload.len() as u64;

    // 1. With system/thumbnails present: uploads main KFX + lockscreen thumb + .sdr X-Ray + Word Wise
    let state = Arc::new(Mutex::new(SidecarMtpState {
        has_system_folder: true,
        ..Default::default()
    }));
    let mut dev = KindleDevice::with_session(
        Box::new(SidecarMtpSession {
            state: Arc::clone(&state),
        }),
        "Kindle Paperwhite",
    );
    let mut prog = Vec::new();
    dev.copy(&kfx_path, hash, size, "Atlas Book", |_, _, p| prog.push(p))
        .unwrap();
    for w in prog.windows(2) {
        assert!(w[1] >= w[0], "MTP sidecar progress moved backward: {w:?}");
    }
    assert!((prog.last().copied().unwrap_or(0.0) - 1.0).abs() < 1e-5);

    {
        let st = state.lock().unwrap();
        assert_eq!(st.puts, 4, "expected main book + 3 sidecars uploaded");
        assert!(
            st.files
                .contains_key(&(42, "Atlas Book-abcdef0123456789.kfx".into()))
        );
        assert!(
            st.files
                .contains_key(&(99, "thumbnail_B09TEST123_EBOK_portrait.jpg".into()))
        );
        let sdr_handle = *st
            .subfolders
            .get(&(42, "Atlas Book-abcdef0123456789.sdr".into()))
            .expect("missing .sdr subfolder");
        assert!(
            st.files
                .contains_key(&(sdr_handle, "XRAY.entities.B09TEST123.asc".into()))
        );
        assert!(
            st.files
                .contains_key(&(sdr_handle, "LanguageLayer.en.B09TEST123.kll".into()))
        );
        assert!(!st.files.keys().any(|(_, n)| n == "ignored.tmp"));
    }

    // Repeat copy deduplicates both main book AND every sidecar
    dev.copy(&kfx_path, hash, size, "Atlas Book", |_, _, _| {})
        .unwrap();
    assert_eq!(
        state.lock().unwrap().puts,
        4,
        "repeat MTP copy must deduplicate main KFX and all sidecars"
    );

    // 2. Without system/thumbnails folder: succeeds cleanly and still uploads main KFX + .sdr sidecars
    let state_no_sys = Arc::new(Mutex::new(SidecarMtpState {
        has_system_folder: false,
        ..Default::default()
    }));
    let mut dev2 = KindleDevice::with_session(
        Box::new(SidecarMtpSession {
            state: Arc::clone(&state_no_sys),
        }),
        "Kindle Scribe",
    );
    dev2.copy(&kfx_path, hash, size, "Atlas Book", |_, _, _| {})
        .unwrap();
    assert_eq!(
        state_no_sys.lock().unwrap().puts,
        3,
        "without system/ folder should upload main book + 2 .sdr sidecars cleanly"
    );

    let _ = fs::remove_dir_all(root);
}
