//! Deterministic Condvar-gated USB pipelining, serialization, and in-flight/queued USB copy cancellation tests.

use super::{fixtures_dir, temp_dir};
use crate::{
    Engine, Event, Request, Stage,
    books::ConvertJob,
    device::{self, KindleDevice},
};
use anyhow::{Result, bail};
use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use uuid::Uuid;

#[test]
fn engine_pipelines_conversion_with_usb_copy_and_serializes_usb_ops() {
    use device::DeviceSession;
    use std::time::{Duration, Instant};

    struct SlowMockSession {
        in_use: Arc<AtomicBool>,
        next_handle: u64,
        files: HashMap<u64, (String, u64)>,
        first_copy_gate: Arc<(Mutex<bool>, Condvar)>,
        first_copy_waited: bool,
    }

    impl SlowMockSession {
        fn enter(&self) -> impl Drop + use<> {
            assert!(
                !self.in_use.swap(true, Ordering::SeqCst),
                "concurrent DeviceSession access detected!"
            );
            struct Guard(Arc<AtomicBool>);
            impl Drop for Guard {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::SeqCst);
                }
            }
            Guard(Arc::clone(&self.in_use))
        }
    }

    impl DeviceSession for SlowMockSession {
        fn ensure_kindle_thing_folder(&mut self) -> Result<u64> {
            let _g = self.enter();
            Ok(1)
        }
        fn list_folder_entries(&mut self, folder: u64) -> Result<Vec<(u64, String, u64, bool)>> {
            let _g = self.enter();
            if folder != 1 {
                return Ok(Vec::new());
            }
            Ok(self
                .files
                .iter()
                .map(|(&h, (n, sz))| (h, n.clone(), *sz, false))
                .collect())
        }
        fn delete_object(&mut self, handle: u64) -> Result<()> {
            let _g = self.enter();
            self.files.remove(&handle);
            Ok(())
        }
        fn find_file(&mut self, folder: u64, filename: &str) -> Result<Option<u64>> {
            let _g = self.enter();
            if folder != 1 {
                return Ok(None);
            }
            Ok(self
                .files
                .iter()
                .find(|(_, (n, _))| n.eq_ignore_ascii_case(filename))
                .map(|(&h, _)| h))
        }
        fn put_file(
            &mut self,
            folder: u64,
            filename: &str,
            source: &Path,
            size: u64,
            on_progress: &mut (dyn FnMut(u64, u64) + Send),
        ) -> Result<u64> {
            self.put_file_cancellable(folder, filename, source, size, None, on_progress)
        }
        fn put_file_cancellable(
            &mut self,
            _folder: u64,
            filename: &str,
            _source: &Path,
            size: u64,
            cancel: Option<&AtomicBool>,
            on_progress: &mut (dyn FnMut(u64, u64) + Send),
        ) -> Result<u64> {
            let _g = self.enter();
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                bail!("Transfer cancelled.");
            }
            if !self.first_copy_waited && filename.ends_with(".kfx") {
                self.first_copy_waited = true;
                let (lock, cv) = &*self.first_copy_gate;
                let guard = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let _ = cv.wait_timeout_while(guard, Duration::from_secs(10), |&mut done| !done);
            }
            on_progress(size, size);
            self.next_handle += 1;
            let h = self.next_handle;
            self.files.insert(h, (filename.to_owned(), size));
            Ok(h)
        }
        fn get_file_size(&mut self, handle: u64) -> Result<u64> {
            let _g = self.enter();
            Ok(self.files.get(&handle).map(|(_, sz)| *sz).unwrap_or(0))
        }
        fn close(&mut self) -> Result<()> {
            let _g = self.enter();
            Ok(())
        }
    }

    let root = temp_dir("engine-pipeline");
    let first_copy_gate = Arc::new((Mutex::new(false), Condvar::new()));
    let mock = SlowMockSession {
        in_use: Arc::new(AtomicBool::new(false)),
        next_handle: 10,
        files: HashMap::new(),
        first_copy_gate: Arc::clone(&first_copy_gate),
        first_copy_waited: false,
    };
    let device = KindleDevice::with_session(Box::new(mock), "Mock Kindle");
    let (engine, events) = Engine::start_with_device(&root, device).unwrap();
    assert!(matches!(events.recv_blocking().unwrap(), Event::Hello));

    let ids: Vec<String> = (0..3).map(|_| Uuid::new_v4().to_string()).collect();
    for (i, id) in ids.iter().enumerate() {
        engine
            .send(Request::Run {
                job: ConvertJob {
                    id: id.clone(),
                    source: fixtures_dir().join("ordinary-book.epub"),
                    title: format!("Pipeline Book {}", i + 1),
                    author: "Tester".into(),
                    direction: "ltr".into(),
                    compress: true,
                    ..Default::default()
                },
                copy: true,
                folder_layout: kt_core::settings::DeviceFolderLayout::Flat,
            })
            .unwrap();
    }
    // Immediately queue a ListDeviceBooks behind the batch; USB worker must serialize it
    // after all 3 copies complete.
    engine.send(Request::ListDeviceBooks).unwrap();

    let mut converted_at: HashMap<String, Instant> = HashMap::new();
    let mut finished_at: HashMap<String, Instant> = HashMap::new();
    let mut finished_order = Vec::new();
    let mut listed_books = Vec::new();
    let mut listed_done = false;

    while !(finished_order.len() == 3 && listed_done) {
        match events.recv_blocking().expect("engine channel closed") {
            Event::Converted { id, .. } => {
                let now = Instant::now();
                if id == ids[1] {
                    let (lock, cv) = &*first_copy_gate;
                    let mut released = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    *released = true;
                    cv.notify_all();
                }
                converted_at.insert(id, now);
            }
            Event::Finished { id, copied } => {
                assert!(copied);
                finished_at.insert(id.clone(), Instant::now());
                finished_order.push(id);
            }
            Event::DeviceBooksBatch { books, done, .. } => {
                listed_books.extend(books);
                if done {
                    listed_done = true;
                }
            }
            Event::Error { id, message, .. } => {
                panic!("unexpected pipeline error (id={id:?}): {message}");
            }
            _ => {}
        }
    }

    // Strict FIFO copy completion order
    assert_eq!(finished_order, ids);
    // Pipelining proof: Book 2 finished converting while Book 1 was still copying over USB!
    assert!(
        converted_at[&ids[1]] < finished_at[&ids[0]],
        "expected Book 2 conversion to overlap Book 1 USB copy"
    );
    // transfer.json written for every book
    for id in &ids {
        assert!(root.join("books").join(id).join("transfer.json").is_file());
    }
    // Serialized ListDeviceBooks saw all 3 copied books
    assert_eq!(listed_books.len(), 3);

    // Background ExportBook works concurrently without blocking
    let export_dir = root.join("exported");
    engine
        .send(Request::ExportBook {
            id: ids[0].clone(),
            output: root.join("books").join(&ids[0]).join("book.kfx"),
            dest_dir: export_dir,
            title: "Pipeline Book 1".into(),
        })
        .unwrap();
    loop {
        match events.recv_blocking().expect("engine channel closed") {
            Event::ExportFinished { exported_path } => {
                assert!(exported_path.is_file());
                break;
            }
            Event::Error { message, .. } => panic!("ExportBook failed: {message}"),
            _ => {}
        }
    }

    drop(engine);
    while let Ok(ev) = events.recv_blocking() {
        if matches!(ev, Event::Closed) {
            break;
        }
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn engine_cancels_in_flight_and_queued_usb_copies_cleanly() {
    use device::DeviceSession;
    use std::time::{Duration, Instant};

    struct CancellableCopySession {
        next_handle: u64,
        sizes: HashMap<u64, u64>,
    }

    impl DeviceSession for CancellableCopySession {
        fn ensure_kindle_thing_folder(&mut self) -> Result<u64> {
            Ok(1)
        }
        fn find_file(&mut self, _folder: u64, _filename: &str) -> Result<Option<u64>> {
            Ok(None)
        }
        fn put_file(
            &mut self,
            folder: u64,
            filename: &str,
            source: &Path,
            size: u64,
            on_progress: &mut (dyn FnMut(u64, u64) + Send),
        ) -> Result<u64> {
            self.put_file_cancellable(folder, filename, source, size, None, on_progress)
        }
        fn put_file_cancellable(
            &mut self,
            _folder: u64,
            _filename: &str,
            _source: &Path,
            size: u64,
            cancel: Option<&AtomicBool>,
            on_progress: &mut (dyn FnMut(u64, u64) + Send),
        ) -> Result<u64> {
            on_progress(1, size.max(1));
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(250) {
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    bail!("Transfer cancelled.");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                bail!("Transfer cancelled.");
            }
            on_progress(size, size);
            self.next_handle += 1;
            let h = self.next_handle;
            self.sizes.insert(h, size);
            Ok(h)
        }
        fn get_file_size(&mut self, handle: u64) -> Result<u64> {
            Ok(self.sizes.get(&handle).copied().unwrap_or(0))
        }
        fn close(&mut self) -> Result<()> {
            Ok(())
        }
    }

    let root = temp_dir("engine-usb-cancel");
    let device = KindleDevice::with_session(
        Box::new(CancellableCopySession {
            next_handle: 10,
            sizes: HashMap::new(),
        }),
        "Mock Kindle",
    );
    let (engine, events) = Engine::start_with_device(&root, device).unwrap();
    assert!(matches!(events.recv_blocking().unwrap(), Event::Hello));

    let b1 = Uuid::new_v4().to_string();
    let b2 = Uuid::new_v4().to_string();
    let b3 = Uuid::new_v4().to_string();
    let b4 = Uuid::new_v4().to_string();
    for (idx, id) in [&b1, &b2, &b3].iter().enumerate() {
        engine
            .send(Request::Run {
                job: ConvertJob {
                    id: (*id).clone(),
                    source: fixtures_dir().join("ordinary-book.epub"),
                    title: format!("Cancel Pipeline Book {}", idx + 1),
                    author: "Tester".into(),
                    direction: "ltr".into(),
                    compress: true,
                    ..Default::default()
                },
                copy: true,
                folder_layout: kt_core::settings::DeviceFolderLayout::Flat,
            })
            .unwrap();
    }

    // Phase 1: Cancel B2 while B1 is actively copying; B1 & B3 must still finish cleanly
    // while B2 emits Event::Cancelled without touching the session or writing transfer.json.
    let mut cancel_b2_sent = false;
    let mut b1_finished = false;
    let mut b2_cancelled = false;
    let mut b3_finished = false;
    while !(b1_finished && b2_cancelled && b3_finished) {
        match events.recv_blocking().expect("engine channel closed") {
            Event::Progress {
                id,
                stage: Stage::Copying,
                ..
            } if id == b1 && !cancel_b2_sent => {
                cancel_b2_sent = true;
                engine.send(Request::Cancel { id: b2.clone() }).unwrap();
            }
            Event::Finished { id, copied } if id == b1 => {
                assert!(copied);
                b1_finished = true;
            }
            Event::Cancelled { id } if id == b2 => b2_cancelled = true,
            Event::Finished { id, copied } if id == b3 => {
                assert!(copied);
                b3_finished = true;
            }
            Event::Error { id, message, .. } => {
                panic!("unexpected error in phase 1 (id={id:?}): {message}");
            }
            _ => {}
        }
    }

    assert!(root.join("books").join(&b1).join("transfer.json").is_file());
    assert!(!root.join("books").join(&b2).join("transfer.json").exists());
    assert!(root.join("books").join(&b3).join("transfer.json").is_file());

    // Phase 2: Cancel B4 mid-flight while it is actively copying on the USB worker.
    engine
        .send(Request::Run {
            job: ConvertJob {
                id: b4.clone(),
                source: fixtures_dir().join("ordinary-book.epub"),
                title: "Cancel Mid Copy Book".into(),
                author: "Tester".into(),
                direction: "ltr".into(),
                compress: true,
                ..Default::default()
            },
            copy: true,
            folder_layout: kt_core::settings::DeviceFolderLayout::Flat,
        })
        .unwrap();
    let mut cancel_b4_sent = false;
    loop {
        match events.recv_blocking().expect("engine channel closed") {
            Event::Progress {
                id,
                stage: Stage::Copying,
                ..
            } if id == b4 && !cancel_b4_sent => {
                cancel_b4_sent = true;
                engine.send(Request::Cancel { id: b4.clone() }).unwrap();
            }
            Event::Cancelled { id } if id == b4 => break,
            Event::Error { id, message, .. } => {
                panic!("unexpected error in phase 2 (id={id:?}): {message}");
            }
            _ => {}
        }
    }
    assert!(!root.join("books").join(&b4).join("transfer.json").exists());

    drop(engine);
    while let Ok(ev) = events.recv_blocking() {
        if matches!(ev, Event::Closed) {
            break;
        }
    }
    let _ = fs::remove_dir_all(root);
}
