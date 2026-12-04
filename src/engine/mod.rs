pub mod books;
pub mod device;
pub mod images;
pub mod ion;
pub mod kfx;

use anyhow::{Context, Result, bail};
use async_channel::{Receiver, Sender, unbounded};
use books::{ConvertJob, convert, find_previewer, inspect_source};
use device::KindleDevice;
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::mpsc,
};
use uuid::Uuid;

pub struct Engine {
    input: mpsc::Sender<Value>,
}

impl Engine {
    pub fn start(root: &Path) -> Result<(Self, Receiver<Value>)> {
        let root = root.to_path_buf();
        fs::create_dir_all(&root)?;
        fs::create_dir_all(root.join("books"))?;

        let (req_tx, req_rx) = mpsc::channel::<Value>();
        let (evt_tx, evt_rx) = unbounded::<Value>();

        std::thread::Builder::new()
            .name("kindle-thing-engine".into())
            .spawn(move || run_worker(root, req_rx, evt_tx))
            .context("Couldn't start the conversion engine thread.")?;

        Ok((Self { input: req_tx }, evt_rx))
    }

    pub fn send(&self, value: Value) -> Result<()> {
        self.input
            .send(value)
            .map_err(|_| anyhow::anyhow!("The conversion engine is unavailable."))
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.input.send(json!({"op": "shutdown"}));
    }
}

fn append_log(log_path: &Path, line: &str) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = writeln!(file, "{line}");
    }
}

fn emit(tx: &Sender<Value>, value: Value) {
    let _ = tx.send_blocking(value);
}

fn run_worker(root: PathBuf, requests: mpsc::Receiver<Value>, events: Sender<Value>) {
    let log_path = root.join("engine.log");
    let mut device = KindleDevice::new();
    let previewer_ready = find_previewer().is_some();

    append_log(
        &log_path,
        &format!(
            "Standalone Rust engine started (previewer_ready={previewer_ready}, root={})",
            root.display()
        ),
    );

    emit(
        &events,
        json!({
            "event": "hello",
            "version": 2,
            "standalone": true,
            "kfx": true,
            "previewer": previewer_ready,
            "root": root,
        }),
    );

    while let Ok(request) = requests.recv() {
        let operation = request["op"].as_str().unwrap_or("").to_owned();
        let identity = request["id"].as_str().unwrap_or("").to_owned();

        let result: Result<()> = (|| {
            match operation.as_str() {
                "shutdown" => return Ok(()),
                "connect" => {
                    let info = device.connect()?;
                    emit(
                        &events,
                        json!({"event": "device", "connected": info.connected, "name": info.name}),
                    );
                    return Ok(());
                }
                "disconnect" => {
                    let _ = device.disconnect();
                    emit(
                        &events,
                        json!({"event": "device", "connected": false, "name": "Kindle Scribe", "released": true}),
                    );
                    return Ok(());
                }
                _ => {}
            }

            Uuid::parse_str(&identity).context("Invalid book identity.")?;
            let folder = root.join("books").join(&identity);

            match operation.as_str() {
                "inspect" => {
                    let source = request["source"]
                        .as_str()
                        .context("Missing source path.")?;
                    let info = inspect_source(Path::new(source), &folder)?;
                    emit(
                        &events,
                        json!({
                            "event": "inspected",
                            "id": identity,
                            "kind": info.kind,
                            "title": info.title,
                            "author": info.author,
                            "pages": info.pages,
                            "source_bytes": info.source_bytes,
                            "cover": info.cover,
                        }),
                    );
                }
                "run" => {
                    let job: ConvertJob = serde_json::from_value(request["job"].clone())
                        .context("Invalid conversion job payload.")?;
                    if job.id != identity {
                        bail!("Invalid book identity.");
                    }
                    let result = convert(&job, &folder, |stage, message, fraction| {
                        emit(
                            &events,
                            json!({
                                "event": "progress",
                                "id": identity,
                                "stage": stage,
                                "message": message,
                                "progress": fraction,
                            }),
                        );
                    })?;
                    let mut converted_evt = serde_json::to_value(&result)?;
                    if let Some(obj) = converted_evt.as_object_mut() {
                        obj.insert("event".into(), json!("converted"));
                        obj.insert("id".into(), json!(identity));
                    }
                    emit(&events, converted_evt);

                    if request["copy"].as_bool().unwrap_or(false) {
                        device.connect()?;
                        let info = device.info();
                        emit(
                            &events,
                            json!({"event": "device", "connected": info.connected, "name": info.name}),
                        );
                        let receipt = device.copy(
                            Path::new(&result.output),
                            &result.sha256,
                            result.bytes,
                            &job.title,
                            |stage, message, fraction| {
                                emit(
                                    &events,
                                    json!({
                                        "event": "progress",
                                        "id": identity,
                                        "stage": stage,
                                        "message": message,
                                        "progress": fraction,
                                    }),
                                );
                            },
                        )?;
                        let tmp_receipt = folder.join("transfer.tmp");
                        fs::write(&tmp_receipt, serde_json::to_vec_pretty(&receipt)?)?;
                        fs::rename(&tmp_receipt, folder.join("transfer.json"))?;

                        let mut finished_evt = serde_json::to_value(&receipt)?;
                        if let Some(obj) = finished_evt.as_object_mut() {
                            obj.insert("event".into(), json!("finished"));
                            obj.insert("id".into(), json!(identity));
                            obj.insert("copied".into(), json!(true));
                        }
                        emit(&events, finished_evt);
                    } else {
                        emit(
                            &events,
                            json!({"event": "finished", "id": identity, "copied": false}),
                        );
                    }
                }
                _ => bail!("Unknown worker operation."),
            }
            Ok(())
        })();

        if operation == "shutdown" {
            break;
        }

        if let Err(error) = result {
            append_log(
                &log_path,
                &format!("Error during '{operation}' (id={identity}): {error:#}"),
            );
            let info = device.info();
            emit(
                &events,
                json!({"event": "device", "connected": info.connected, "name": info.name}),
            );
            emit(
                &events,
                json!({
                    "event": "error",
                    "id": if identity.is_empty() { Value::Null } else { Value::String(identity) },
                    "operation": operation,
                    "message": error.to_string(),
                }),
            );
        }
    }

    let _ = device.disconnect();
    emit(&events, json!({"event": "closed"}));
}

pub fn app_data() -> Result<PathBuf> {
    if let Some(root) = std::env::var_os("KINDLE_THING_DATA") {
        if root.is_empty() {
            bail!("KINDLE_THING_DATA must not be empty");
        }
        return Ok(PathBuf::from(root));
    }
    directories::ProjectDirs::from("com", "kindlething", "KindleThing")
        .map(|dirs| dirs.data_local_dir().to_path_buf())
        .context("Couldn't locate the application data directory.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{
        books::{ConvertJob, convert, inspect_source},
        device::{DeviceSession, KindleDevice, file_digest},
        images::{image_paths, prepare_pages, sha256_hex},
        kfx::validate_comic,
    };
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };

    fn fixtures_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kindle-thing-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn copy_dir(src: &Path, dst: &Path) {
        fs::create_dir_all(dst).unwrap();
        for entry in fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let target = dst.join(entry.file_name());
            if path.is_dir() {
                copy_dir(&path, &target);
            } else {
                fs::copy(&path, &target).unwrap();
            }
        }
    }

    #[test]
    fn natural_order_ignores_hidden_files() {
        let root = temp_dir("nat");
        let comic = root.join("comic");
        copy_dir(&fixtures_dir().join("comic-pages"), &comic);
        fs::copy(comic.join("page-1.jpg"), comic.join(".hidden.jpg")).unwrap();
        let names: Vec<String> = image_paths(&comic)
            .unwrap()
            .into_iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["page-1.jpg", "page-2.jpg", "page-10.jpg"]);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_cannot_escape_selected_folder() {
        let root = temp_dir("symlink");
        let comic = root.join("comic");
        copy_dir(&fixtures_dir().join("comic-pages"), &comic);
        std::os::unix::fs::symlink(
            fixtures_dir().join("comic-pages/page-1.jpg"),
            comic.join("outside.jpg"),
        )
        .unwrap();
        let err = image_paths(&comic).unwrap_err().to_string();
        assert!(err.contains("outside"), "unexpected error: {err}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn compression_preserves_color_dimensions_and_originals() {
        let root = temp_dir("compress");
        let comic = root.join("comic");
        copy_dir(&fixtures_dir().join("comic-pages"), &comic);
        let paths = image_paths(&comic).unwrap();
        let before: Vec<Vec<u8>> = paths.iter().map(|p| fs::read(p).unwrap()).collect();

        let pages = prepare_pages(&paths, &root.join("pages"), true, |_, _| {}).unwrap();
        let dims: Vec<(u32, u32)> = pages.iter().map(|p| (p.width, p.height)).collect();
        assert_eq!(dims, vec![(1200, 1600), (1200, 1600), (2400, 1600)]);
        assert!(pages[0].color);
        assert!(!pages[1].color);
        let out_total: u64 = pages.iter().map(|p| p.bytes).sum();
        let src_total: u64 = pages.iter().map(|p| p.source_bytes).sum();
        assert!(out_total < src_total, "expected compression: {out_total} < {src_total}");
        let after: Vec<Vec<u8>> = paths.iter().map(|p| fs::read(p).unwrap()).collect();
        assert_eq!(before, after);
        for page in &pages {
            assert!(page.psnr >= 33.0, "psnr was {}", page.psnr);
            let img = image::open(&page.path).unwrap();
            assert_eq!((img.width(), img.height()), (page.width, page.height));
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn keep_original_jpegs_is_byte_exact() {
        let root = temp_dir("exact");
        let comic = root.join("comic");
        copy_dir(&fixtures_dir().join("comic-pages"), &comic);
        let pages = prepare_pages(&image_paths(&comic).unwrap(), &root.join("pages"), false, |_, _| {})
            .unwrap();
        assert!(pages.iter().all(|p| p.sha256 == p.source_sha256));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn kfx_round_trip_both_directions_and_order_rejection() {
        let root = temp_dir("kfx-rt");
        let comic = root.join("comic");
        copy_dir(&fixtures_dir().join("comic-pages"), &comic);
        let job_id = Uuid::new_v4().to_string();

        for direction in ["rtl", "ltr"] {
            let job = ConvertJob {
                id: job_id.clone(),
                source: comic.clone(),
                title: "Original comic – test".into(),
                author: "Test Author".into(),
                direction: direction.into(),
                compress: true,
            };
            let res = convert(&job, &root.join("output"), |_, _, _| {}).unwrap();
            let verify_pages =
                prepare_pages(&image_paths(&comic).unwrap(), &root.join("verify"), true, |_, _| {})
                    .unwrap();
            assert!(
                validate_comic(Path::new(&res.output), &verify_pages, &job.title, direction).is_ok()
            );

            let wrong_dir = if direction == "rtl" { "ltr" } else { "rtl" };
            let err = validate_comic(Path::new(&res.output), &verify_pages, &job.title, wrong_dir)
                .unwrap_err()
                .to_string();
            assert!(err.contains("direction"), "unexpected: {err}");

            let reversed: Vec<_> = verify_pages.into_iter().rev().collect();
            let err = validate_comic(Path::new(&res.output), &reversed, &job.title, direction)
                .unwrap_err()
                .to_string();
            assert!(err.contains("out of order"), "unexpected: {err}");
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn cache_reuse_corruption_repair_source_change_and_broken_page() {
        let root = temp_dir("cache");
        let comic = root.join("comic");
        copy_dir(&fixtures_dir().join("comic-pages"), &comic);
        let out_dir = root.join("output");
        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: comic.clone(),
            title: "Cache Test".into(),
            author: String::new(),
            direction: "rtl".into(),
            compress: true,
        };

        let first = convert(&job, &out_dir, |_, _, _| {}).unwrap();
        let output = PathBuf::from(&first.output);
        let mtime = fs::metadata(&output).unwrap().modified().unwrap();
        let second = convert(&job, &out_dir, |_, _, _| {}).unwrap();
        assert_eq!(second.sha256, first.sha256);
        assert_eq!(fs::metadata(&output).unwrap().modified().unwrap(), mtime);

        // Corrupt output -> automatically rebuilt
        fs::write(&output, b"corrupted").unwrap();
        let repaired = convert(&job, &out_dir, |_, _, _| {}).unwrap();
        assert!(repaired.validated);
        assert_eq!(sha256_hex(&fs::read(&output).unwrap()), repaired.sha256);

        // Damaged manifest -> automatically rebuilt
        fs::write(out_dir.join("manifest.json"), "{broken").unwrap();
        assert!(convert(&job, &out_dir, |_, _, _| {}).unwrap().validated);

        // New source page -> invalidates cache
        fs::copy(comic.join("page-2.jpg"), comic.join("page-3.jpg")).unwrap();
        let added = convert(&job, &out_dir, |_, _, _| {}).unwrap();
        assert_ne!(added.fingerprint, first.fingerprint);
        assert_eq!(added.pages, 4);

        // Source modified mid-conversion -> rejected
        let mid_dir = root.join("mid-output");
        let comic_clone = comic.clone();
        let err = convert(&job, &mid_dir, move |_, message, _| {
            if message.starts_with("Building the comic") {
                let _ = fs::copy(comic_clone.join("page-2.jpg"), comic_clone.join("page-4.jpg"));
            }
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("source changed"), "unexpected: {err}");
        assert!(!mid_dir.join("book.kfx").exists());

        // Broken page -> rejected with no output
        let broken_dir = root.join("broken-output");
        fs::write(comic.join("page-2.jpg"), b"broken jpeg").unwrap();
        assert!(convert(&job, &broken_dir, |_, _, _| {}).is_err());
        assert!(!broken_dir.join("book.kfx").exists());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn inspects_epub_metadata_and_cover() {
        let root = temp_dir("epub");
        let info = inspect_source(&fixtures_dir().join("ordinary-book.epub"), &root).unwrap();
        assert_eq!(info.kind, "book");
        assert_eq!(info.title, "A Small Book for Kindle Thing");
        assert_eq!(info.author, "Kindle Thing");
        assert!(!info.cover.is_empty());
        assert!(Path::new(&info.cover).is_file());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn epub_converts_to_validated_kfx_when_previewer_is_available() {
        if find_previewer().is_none() {
            return;
        }
        let root = temp_dir("epub-kfx");
        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: fixtures_dir().join("ordinary-book.epub"),
            title: "Custom Title for Kindle".into(),
            author: "Author One; Author Two".into(),
            direction: "ltr".into(),
            compress: true,
        };
        let res = convert(&job, &root.join("out"), |_, _, _| {}).unwrap();
        assert!(res.validated);
        let kfx = crate::engine::kfx::KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
        let meta = kfx.extract_metadata();
        assert_eq!(meta.title, "Custom Title for Kindle");
        assert_eq!(meta.authors, vec!["Author One", "Author Two"]);
        assert_eq!(meta.cde_content_type, "PDOC");
        assert!(kfx.extract_cover_bytes().is_some());

        // Also test inspecting the generated .kfx directly
        let inspected = inspect_source(Path::new(&res.output), &root.join("re-inspect")).unwrap();
        assert_eq!(inspected.title, "Custom Title for Kindle");
        assert_eq!(inspected.author, "Author One; Author Two");
        assert!(!inspected.cover.is_empty());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn inspects_and_prepares_drm_free_mobi_without_external_tools() {
        let root = temp_dir("mobi");
        let mobi_path = root.join("sample.mobi");

        // Build a minimal valid PalmDB + MOBI + EXTH record 0 (DRM-free)
        let mut rec0 = vec![0u8; 16 + 232];
        rec0[12..14].copy_from_slice(&0u16.to_be_bytes()); // encryption = 0
        rec0[16..20].copy_from_slice(b"MOBI");
        rec0[20..24].copy_from_slice(&232u32.to_be_bytes()); // mobi_hdr_len
        rec0[108..112].copy_from_slice(&u32::MAX.to_be_bytes()); // no images
        rec0[128..132].copy_from_slice(&0x40u32.to_be_bytes()); // has EXTH

        let author_bytes = b"Jane Doe";
        let title_bytes = b"Standalone MOBI";
        let mut exth = Vec::new();
        exth.extend_from_slice(b"EXTH");
        let r1_len = (8 + author_bytes.len()) as u32;
        let r2_len = (8 + title_bytes.len()) as u32;
        let exth_len = 12 + r1_len + r2_len;
        exth.extend_from_slice(&exth_len.to_be_bytes());
        exth.extend_from_slice(&2u32.to_be_bytes());
        exth.extend_from_slice(&100u32.to_be_bytes());
        exth.extend_from_slice(&r1_len.to_be_bytes());
        exth.extend_from_slice(author_bytes);
        exth.extend_from_slice(&503u32.to_be_bytes());
        exth.extend_from_slice(&r2_len.to_be_bytes());
        exth.extend_from_slice(title_bytes);
        rec0.extend_from_slice(&exth);

        let mut pdb = vec![0u8; 78 + 8];
        pdb[0..11].copy_from_slice(b"Sample_MOBI");
        pdb[76..78].copy_from_slice(&1u16.to_be_bytes()); // 1 record
        pdb[78..82].copy_from_slice(&(86u32).to_be_bytes()); // record 0 offset
        pdb.extend_from_slice(&rec0);
        fs::write(&mobi_path, &pdb).unwrap();

        let info = inspect_source(&mobi_path, &root.join("inspect")).unwrap();
        assert_eq!(info.kind, "book");
        assert_eq!(info.title, "Standalone MOBI");
        assert_eq!(info.author, "Jane Doe");

        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: mobi_path.clone(),
            title: info.title.clone(),
            author: info.author.clone(),
            direction: "ltr".into(),
            compress: true,
        };
        let res = convert(&job, &root.join("out"), |_, _, _| {}).unwrap();
        assert!(res.output.ends_with("book.mobi"));
        assert_eq!(res.sha256, sha256_hex(&pdb));

        // Verify DRM-encrypted MOBI is rejected
        pdb[86 + 12..86 + 14].copy_from_slice(&2u16.to_be_bytes());
        fs::write(&mobi_path, &pdb).unwrap();
        let err = inspect_source(&mobi_path, &root.join("drm")).unwrap_err().to_string();
        assert!(err.contains("DRM"), "unexpected error: {err}");

        let _ = fs::remove_dir_all(root);
    }

    // ---- Fake MTP session tests ----

    #[derive(Default)]
    struct FakeState {
        files: HashMap<String, (u64, Vec<u8>)>,
        next_handle: u64,
        puts: usize,
        closed: usize,
        corrupt_read: bool,
        fail_close: bool,
    }

    struct FakeSession {
        state: Arc<Mutex<FakeState>>,
    }

    impl DeviceSession for FakeSession {
        fn ensure_kindle_thing_folder(&mut self) -> Result<u64> {
            Ok(42)
        }
        fn find_file(&mut self, _folder: u64, filename: &str) -> Result<Option<u64>> {
            Ok(self.state.lock().unwrap().files.get(filename).map(|(h, _)| *h))
        }
        fn put_file(&mut self, _folder: u64, filename: &str, source: &Path, _size: u64) -> Result<u64> {
            let mut st = self.state.lock().unwrap();
            if st.files.contains_key(filename) {
                bail!("overwrite attempted");
            }
            st.puts += 1;
            st.next_handle += 1;
            let h = st.next_handle;
            let data = fs::read(source)?;
            st.files.insert(filename.to_owned(), (h, data));
            Ok(h)
        }
        fn read_file_digest(&mut self, handle: u64) -> Result<(String, u64)> {
            let st = self.state.lock().unwrap();
            if st.corrupt_read {
                let bad = b"corrupt";
                return Ok((sha256_hex(bad), bad.len() as u64));
            }
            let (_, data) = st
                .files
                .values()
                .find(|(h, _)| *h == handle)
                .ok_or_else(|| anyhow::anyhow!("missing remote handle"))?;
            Ok((sha256_hex(data), data.len() as u64))
        }
        fn close(&mut self) -> Result<()> {
            let mut st = self.state.lock().unwrap();
            st.closed += 1;
            if st.fail_close {
                bail!("unplugged");
            }
            Ok(())
        }
    }

    #[test]
    fn mtp_copy_deduplicates_refuses_overwrite_and_recovers_on_error() {
        let root = temp_dir("mtp");
        let path = root.join("book.kfx");
        fs::write(&path, b"an original generated test payload").unwrap();
        let (checksum, size) = file_digest(&path).unwrap();

        // 1. Session reuse + deduplication
        let state = Arc::new(Mutex::new(FakeState::default()));
        let mut dev = KindleDevice::with_session(
            Box::new(FakeSession {
                state: Arc::clone(&state),
            }),
            "Kindle Scribe",
        );
        assert!(dev.copy(&path, &checksum, size, "A test book", |_, _, _| {}).unwrap().verified);
        assert!(dev.copy(&path, &checksum, size, "A test book", |_, _, _| {}).unwrap().verified);
        assert_eq!(state.lock().unwrap().puts, 1);
        assert_eq!(state.lock().unwrap().closed, 0);
        assert!(dev.is_connected());

        // 2. Existing different file is never overwritten
        {
            let mut st = state.lock().unwrap();
            for (_, (_, data)) in st.files.iter_mut() {
                *data = b"existing different content".to_vec();
            }
        }
        let err = dev
            .copy(&path, &checksum, size, "A test book", |_, _, _| {})
            .unwrap_err()
            .to_string();
        assert!(err.contains("Nothing was overwritten"), "unexpected: {err}");
        assert_eq!(state.lock().unwrap().puts, 1);
        assert!(!dev.is_connected());

        // 3. Bad readback fails and clears connection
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
            .copy(&path, &checksum, size, "A test book", |_, _, _| {})
            .unwrap_err()
            .to_string();
        assert!(err.contains("readback did not match"), "unexpected: {err}");
        assert!(!dev2.is_connected());
        assert_eq!(state2.lock().unwrap().closed, 1);

        // 4. Local corruption rejected before upload
        let state3 = Arc::new(Mutex::new(FakeState::default()));
        let mut dev3 = KindleDevice::with_session(
            Box::new(FakeSession {
                state: Arc::clone(&state3),
            }),
            "Kindle Scribe",
        );
        fs::write(&path, b"changed locally").unwrap();
        let err = dev3
            .copy(&path, &checksum, size, "A test book", |_, _, _| {})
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
}
