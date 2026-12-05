pub mod books;
pub mod device;
pub mod epub_kfx;
#[cfg(feature = "fake-ui")]
pub mod fake;
pub mod filters;
pub mod images;
pub mod ion;
pub mod kfx;

use anyhow::{Context, Result, bail};
use async_channel::{Receiver, Sender, unbounded};
use books::{ConvertJob, InspectedSource, convert, inspect_source};
use device::{KindleDevice, is_kindle_mtp_device, kindle_device_name, scan_connected_kindles};
use futures::{StreamExt as _, future::Either};
use nusb::hotplug::HotplugEvent;
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::mpsc,
};
use uuid::Uuid;

const MAX_LOG_BYTES: u64 = 512 * 1024;

#[derive(Clone, Debug)]
pub enum Request {
    Connect,
    Disconnect,
    UsbChanged,
    #[cfg(feature = "fake-ui")]
    FakeSetPlugged(bool),
    Inspect {
        id: String,
        source: PathBuf,
    },
    Run {
        job: ConvertJob,
        copy: bool,
    },
    Shutdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Converting,
    Ready,
    Copying,
}

impl Stage {
    fn from_label(label: &str) -> Self {
        match label {
            "copying" => Self::Copying,
            "ready" => Self::Ready,
            _ => Self::Converting,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Event {
    Hello,
    Device {
        detected: bool,
        connected: bool,
        name: String,
        released: bool,
    },
    Inspected {
        id: String,
        info: InspectedSource,
    },
    Progress {
        id: String,
        stage: Stage,
        message: String,
        progress: f32,
    },
    Converted {
        id: String,
        output: PathBuf,
        bytes: u64,
        cover: Option<PathBuf>,
    },
    Finished {
        id: String,
        copied: bool,
    },
    Error {
        id: Option<String>,
        message: String,
    },
    Closed,
}

pub struct Engine {
    input: mpsc::Sender<Request>,
}

impl Engine {
    #[cfg_attr(feature = "fake-ui", allow(dead_code))]
    pub fn start(root: &Path) -> Result<(Self, Receiver<Event>)> {
        let root = root.to_path_buf();
        fs::create_dir_all(&root)?;
        fs::create_dir_all(root.join("books"))?;

        let (req_tx, req_rx) = mpsc::channel::<Request>();
        let (evt_tx, evt_rx) = unbounded::<Event>();
        let watcher_tx = req_tx.clone();

        std::thread::Builder::new()
            .name("kindle-thing-engine".into())
            .spawn(move || run_worker(root, req_rx, watcher_tx, evt_tx))
            .context("Couldn't start the conversion engine thread.")?;

        Ok((Self { input: req_tx }, evt_rx))
    }

    #[cfg(feature = "fake-ui")]
    pub fn start_fake(root: &Path) -> Result<(Self, Receiver<Event>)> {
        let root = root.to_path_buf();
        fs::create_dir_all(&root)?;
        fs::create_dir_all(root.join("books"))?;

        let (req_tx, req_rx) = mpsc::channel::<Request>();
        let (evt_tx, evt_rx) = unbounded::<Event>();

        std::thread::Builder::new()
            .name("kindle-thing-fake-engine".into())
            .spawn(move || fake::run_fake_worker(root, req_rx, evt_tx))
            .context("Couldn't start the fake UI engine thread.")?;

        Ok((Self { input: req_tx }, evt_rx))
    }

    pub fn send(&self, request: Request) -> Result<()> {
        self.input
            .send(request)
            .map_err(|_| anyhow::anyhow!("The conversion engine is unavailable."))
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.input.send(Request::Shutdown);
    }
}

fn append_log(log_path: &Path, line: &str) {
    if fs::metadata(log_path)
        .map(|m| m.len() >= MAX_LOG_BYTES)
        .unwrap_or(false)
    {
        let backup = log_path.with_extension("log.old");
        let _ = crate::platform::replace_file(log_path, &backup);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = writeln!(file, "{line}");
    }
}

fn emit(tx: &Sender<Event>, event: Event) {
    let _ = tx.send_blocking(event);
}

fn spawn_usb_watcher(
    initial: Vec<(nusb::DeviceId, String)>,
    notify: mpsc::Sender<Request>,
    stop_rx: Receiver<()>,
) {
    let Ok(watch) = nusb::watch_devices() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("kindle-thing-usb".into())
        .spawn(move || {
            let mut tracked: HashMap<nusb::DeviceId, String> = initial.into_iter().collect();
            let mut watch = watch;
            smol::block_on(async move {
                loop {
                    let next_evt = watch.next();
                    let stop = stop_rx.recv();
                    match futures::future::select(Box::pin(next_evt), Box::pin(stop)).await {
                        Either::Left((Some(HotplugEvent::Connected(info)), _)) => {
                            if is_kindle_mtp_device(&info) {
                                tracked.insert(info.id(), kindle_device_name(&info));
                                if notify.send(Request::UsbChanged).is_err() {
                                    break;
                                }
                            }
                        }
                        Either::Left((Some(HotplugEvent::Disconnected(id)), _)) => {
                            if tracked.remove(&id).is_some()
                                && notify.send(Request::UsbChanged).is_err()
                            {
                                break;
                            }
                        }
                        Either::Left((None, _)) | Either::Right(_) => break,
                    }
                }
            });
        });
}

fn emit_usb_state(
    device: &KindleDevice,
    kindles: &[(nusb::DeviceId, String)],
    events: &Sender<Event>,
    released: bool,
) {
    let info = device.info();
    let detected = !kindles.is_empty() || info.connected;
    let name = if info.connected {
        info.name
    } else if let Some((_, usb_name)) = kindles.first() {
        usb_name.clone()
    } else {
        "Your Kindle".into()
    };
    emit(
        events,
        Event::Device {
            detected,
            connected: info.connected,
            name,
            released,
        },
    );
}

fn run_worker(
    root: PathBuf,
    requests: mpsc::Receiver<Request>,
    notify_tx: mpsc::Sender<Request>,
    events: Sender<Event>,
) {
    let log_path = root.join("engine.log");
    let mut device = KindleDevice::new();

    append_log(
        &log_path,
        &format!("Standalone Rust engine started (root={})", root.display()),
    );

    emit(&events, Event::Hello);

    let initial_kindles = scan_connected_kindles();
    emit_usb_state(&device, &initial_kindles, &events, false);
    let (_stop_tx, stop_rx) = unbounded::<()>();
    spawn_usb_watcher(initial_kindles, notify_tx, stop_rx);

    while let Ok(request) = requests.recv() {
        if matches!(request, Request::Shutdown) {
            break;
        }

        let (op_name, book_id): (&'static str, Option<String>) = match &request {
            Request::Connect => ("connect", None),
            Request::Disconnect => ("disconnect", None),
            Request::UsbChanged => ("usb_changed", None),
            #[cfg(feature = "fake-ui")]
            Request::FakeSetPlugged(_) => ("fake_set_plugged", None),
            Request::Inspect { id, .. } => ("inspect", Some(id.clone())),
            Request::Run { job, .. } => ("run", Some(job.id.clone())),
            Request::Shutdown => unreachable!(),
        };

        let result: Result<()> = (|| match request {
            Request::Shutdown => Ok(()),
            #[cfg(feature = "fake-ui")]
            Request::FakeSetPlugged(_) => Ok(()),
            Request::UsbChanged => {
                let kindles = scan_connected_kindles();
                if kindles.is_empty() && device.info().connected {
                    let _ = device.disconnect();
                }
                emit_usb_state(&device, &kindles, &events, false);
                Ok(())
            }
            Request::Connect => {
                let info = device.connect()?;
                emit(
                    &events,
                    Event::Device {
                        detected: true,
                        connected: info.connected,
                        name: info.name,
                        released: false,
                    },
                );
                Ok(())
            }
            Request::Disconnect => {
                let _ = device.disconnect();
                let kindles = scan_connected_kindles();
                emit_usb_state(&device, &kindles, &events, true);
                Ok(())
            }
            Request::Inspect { id, source } => {
                Uuid::parse_str(&id).context("Invalid book identity.")?;
                let folder = root.join("books").join(&id);
                let info = inspect_source(&source, &folder)?;
                emit(&events, Event::Inspected { id, info });
                Ok(())
            }
            Request::Run { job, copy } => {
                Uuid::parse_str(&job.id).context("Invalid book identity.")?;
                let id = job.id.clone();
                let folder = root.join("books").join(&id);
                let mut last_progress = 0.0f32;
                let result = {
                    let events = events.clone();
                    let id = id.clone();
                    let mut emit_convert = move |stage: &str, message: &str, fraction: f32| {
                        let (out_stage, out_msg, scaled) = if copy {
                            if stage == "ready" && message.starts_with("Using already converted") {
                                (
                                    Stage::Copying,
                                    "Using converted book · preparing copy…",
                                    0.03,
                                )
                            } else {
                                (
                                    Stage::from_label(stage),
                                    message,
                                    0.70 * fraction.clamp(0.0, 1.0),
                                )
                            }
                        } else {
                            (Stage::from_label(stage), message, fraction.clamp(0.0, 1.0))
                        };
                        let clamped = scaled.max(last_progress).min(1.0);
                        last_progress = clamped;
                        emit(
                            &events,
                            Event::Progress {
                                id: id.clone(),
                                stage: out_stage,
                                message: out_msg.to_owned(),
                                progress: clamped,
                            },
                        );
                    };
                    convert(&job, &folder, &mut emit_convert)?
                };
                emit(
                    &events,
                    Event::Converted {
                        id: id.clone(),
                        output: PathBuf::from(&result.output),
                        bytes: result.bytes,
                        cover: result
                            .cover
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .map(PathBuf::from),
                    },
                );

                if copy {
                    let copy_start = if result.cached { 0.03 } else { 0.70 };
                    let mut copy_last = copy_start;
                    if !device.info().connected {
                        emit(
                            &events,
                            Event::Progress {
                                id: id.clone(),
                                stage: Stage::Copying,
                                message: "Connecting to Kindle over USB…".into(),
                                progress: copy_start,
                            },
                        );
                    }
                    device.connect()?;
                    let info = device.info();
                    emit(
                        &events,
                        Event::Device {
                            detected: true,
                            connected: info.connected,
                            name: info.name,
                            released: false,
                        },
                    );
                    let receipt = {
                        let events = events.clone();
                        let id = id.clone();
                        device.copy(
                            Path::new(&result.output),
                            &result.sha256,
                            result.bytes,
                            &job.title,
                            move |stage, message, fraction| {
                                let scaled =
                                    copy_start + (1.0 - copy_start) * fraction.clamp(0.0, 1.0);
                                let clamped = scaled.max(copy_last).min(1.0);
                                copy_last = clamped;
                                emit(
                                    &events,
                                    Event::Progress {
                                        id: id.clone(),
                                        stage: Stage::from_label(stage),
                                        message: message.to_owned(),
                                        progress: clamped,
                                    },
                                );
                            },
                        )?
                    };
                    let tmp_receipt = folder.join("transfer.tmp");
                    fs::write(&tmp_receipt, serde_json::to_vec_pretty(&receipt)?)?;
                    crate::platform::replace_file(&tmp_receipt, &folder.join("transfer.json"))?;

                    emit(&events, Event::Finished { id, copied: true });
                } else {
                    emit(&events, Event::Finished { id, copied: false });
                }
                Ok(())
            }
        })();

        if let Err(error) = result {
            append_log(
                &log_path,
                &format!(
                    "Error during '{op_name}' (id={}): {error:#}",
                    book_id.as_deref().unwrap_or("")
                ),
            );
            let kindles = scan_connected_kindles();
            emit_usb_state(&device, &kindles, &events, false);
            emit(
                &events,
                Event::Error {
                    id: book_id,
                    message: error.to_string(),
                },
            );
        }
    }

    let _ = device.disconnect();
    emit(&events, Event::Closed);
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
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
        device::{DeviceSession, KindleDevice},
        images::{image_paths, prepare_pages},
        kfx::validate_comic,
    };
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };

    fn fixtures_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures")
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

        let pages = prepare_pages(&paths, true, |_, _| {}).unwrap();
        let dims: Vec<(u32, u32)> = pages.iter().map(|p| (p.width, p.height)).collect();
        assert_eq!(dims, vec![(1200, 1600), (1200, 1600), (2400, 1600)]);
        assert!(pages[0].color);
        assert!(!pages[1].color);
        let out_total: u64 = pages.iter().map(|p| p.bytes).sum();
        let src_total: u64 = pages.iter().map(|p| p.source_bytes).sum();
        assert!(
            out_total < src_total,
            "expected compression: {out_total} < {src_total}"
        );
        let after: Vec<Vec<u8>> = paths.iter().map(|p| fs::read(p).unwrap()).collect();
        assert_eq!(before, after);
        for page in &pages {
            assert!(page.psnr >= 33.0, "psnr was {}", page.psnr);
            let bytes = page.blob.read_bytes().unwrap();
            let img = image::load_from_memory(&bytes).unwrap();
            assert_eq!((img.width(), img.height()), (page.width, page.height));
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn keep_original_jpegs_is_byte_exact() {
        let root = temp_dir("exact");
        let comic = root.join("comic");
        copy_dir(&fixtures_dir().join("comic-pages"), &comic);
        let paths = image_paths(&comic).unwrap();
        let originals: Vec<Vec<u8>> = paths.iter().map(|p| fs::read(p).unwrap()).collect();
        let pages = prepare_pages(&paths, false, |_, _| {}).unwrap();
        for (page, orig) in pages.iter().zip(originals.iter()) {
            assert_eq!(&page.blob.read_bytes().unwrap(), orig);
        }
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
                ..Default::default()
            };
            let res = convert(&job, &root.join("output"), |_, _, _| {}).unwrap();
            let verify_pages =
                prepare_pages(&image_paths(&comic).unwrap(), true, |_, _| {}).unwrap();
            assert!(
                validate_comic(Path::new(&res.output), &verify_pages, &job.title, direction)
                    .is_ok()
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
            ..Default::default()
        };

        let first = convert(&job, &out_dir, |_, _, _| {}).unwrap();
        let output = PathBuf::from(&first.output);
        let mtime = fs::metadata(&output).unwrap().modified().unwrap();
        let second = convert(&job, &out_dir, |_, _, _| {}).unwrap();
        assert_eq!(second.sha256, first.sha256);
        assert!(second.cached);
        assert_eq!(fs::metadata(&output).unwrap().modified().unwrap(), mtime);

        // Corrupt output -> automatically rebuilt
        fs::write(&output, b"corrupted").unwrap();
        let repaired = convert(&job, &out_dir, |_, _, _| {}).unwrap();
        assert!(repaired.validated);
        assert!(!repaired.cached);
        assert_eq!(fs::metadata(&output).unwrap().len(), repaired.bytes);
        assert_eq!(repaired.sha256, first.sha256);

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
                let _ = fs::copy(
                    comic_clone.join("page-2.jpg"),
                    comic_clone.join("page-4.jpg"),
                );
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
    fn epub_converts_to_validated_kfx_standalone() {
        let root = temp_dir("epub-kfx");
        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: fixtures_dir().join("ordinary-book.epub"),
            title: "Custom Title for Kindle".into(),
            author: "Author One; Author Two".into(),
            direction: "ltr".into(),
            compress: true,
            ..Default::default()
        };
        let res = convert(&job, &root.join("out"), |_, _, _| {}).unwrap();
        assert!(res.validated);
        let kfx =
            crate::engine::kfx::KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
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
    fn bw_levels_makes_washed_out_blacks_true_black_and_preserves_color_accents() {
        use crate::engine::images::{auto_level_bw, is_bw_page};
        use image::{Rgb, RgbImage};

        // 1. Washed-out B&W scan with slight warm tint (RGB noise +-4, black floor ~24, paper ~244)
        let mut scan = RgbImage::from_pixel(200, 200, Rgb([244, 243, 240]));
        for y in 20..80 {
            for x in 20..80 {
                scan.put_pixel(x, y, Rgb([24, 25, 22]));
            }
        }
        for y in 100..150 {
            for x in 20..180 {
                scan.put_pixel(x, y, Rgb([130, 129, 131]));
            }
        }
        assert!(
            is_bw_page(&scan),
            "slightly tinted B&W scan should classify as B&W"
        );

        let mut luma: Vec<u8> = scan.pixels().map(|p| p.0[0]).collect();
        assert!(auto_level_bw(&mut luma));
        // Dark ink became true black (0), paper became pure white (255), midtones preserved
        assert_eq!(luma[20 * 200 + 20], 0);
        assert_eq!(luma[0], 255);
        let mid = luma[110 * 200 + 50];
        assert!(
            (100..=150).contains(&mid),
            "midtone unexpectedly shifted to {mid}"
        );

        // 2. Page with a small red accent (~1% of pixels) MUST remain color!
        let mut accented = scan.clone();
        for y in 0..20 {
            for x in 0..20 {
                accented.put_pixel(x, y, Rgb([220, 30, 30]));
            }
        }
        assert!(
            !is_bw_page(&accented),
            "page with small red accent must stay color"
        );
    }

    #[test]
    fn pure_rust_rich_epub_compiles_with_formatting_links_lists_images_and_toc() {
        use std::io::Write;
        let root = temp_dir("rich-epub");
        let epub = root.join("rich.epub");
        {
            let f = fs::File::create(&epub).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let deflated = zip::write::SimpleFileOptions::default();

            z.start_file("mimetype", stored).unwrap();
            z.write_all(b"application/epub+zip").unwrap();
            z.start_file("META-INF/container.xml", deflated).unwrap();
            z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
            z.start_file("OEBPS/content.opf", deflated).unwrap();
            z.write_all(br#"<?xml version="1.0" encoding="utf-8"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">rich-rust</dc:identifier><dc:title>Rich Rust Book</dc:title><dc:creator>Rust Author</dc:creator><dc:language>en</dc:language></metadata><manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/><item id="css" href="style.css" media-type="text/css"/><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/><item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/><item id="cover" href="cover.jpg" media-type="image/jpeg" properties="cover-image"/></manifest><spine><itemref idref="ch1"/><itemref idref="ch2"/></spine></package>"#).unwrap();
            z.start_file("OEBPS/style.css", deflated).unwrap();
            z.write_all(b"p { text-indent: 1.5em; } .center { text-align: center; text-indent: 0; } blockquote { font-style: italic; }").unwrap();
            z.start_file("OEBPS/nav.xhtml", deflated).unwrap();
            z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="ch1.xhtml">Chapter One</a></li><li><a href="ch2.xhtml">Chapter Two</a></li></ol></nav></body></html>"#).unwrap();
            z.start_file("OEBPS/ch1.xhtml", deflated).unwrap();
            z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><head><link rel="stylesheet" href="style.css"/></head><body><h1 id="top">Chapter One</h1><p>Normal with <em>italic</em>, <strong>bold</strong>, <b><i>both</i></b>, <u>under</u>, <s>strike</s>, x<sup>2</sup>, H<sub>2</sub>O, <code>code()</code>, <a href="ch2.xhtml#n1">internal</a> and <a href="https://example.com">external</a>.</p><p class="center">Centered<br/>line</p><blockquote><p>Quoted text.</p></blockquote><hr/><ul><li>Bullet A</li><li>Bullet B</li></ul><ol><li>Num 1</li><li>Num 2</li></ol><pre>pre  line 1
pre  line 2</pre><p><img src="cover.jpg" alt="pic"/></p></body></html>"#).unwrap();
            z.start_file("OEBPS/ch2.xhtml", deflated).unwrap();
            z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><head><link rel="stylesheet" href="style.css"/></head><body><h2>Chapter Two</h2><p id="n1">Back to <a href="ch1.xhtml#top">top</a>.</p></body></html>"#).unwrap();
            z.start_file("OEBPS/cover.jpg", deflated).unwrap();
            z.write_all(&fs::read(fixtures_dir().join("comic-pages/page-1.jpg")).unwrap())
                .unwrap();
            z.finish().unwrap();
        }

        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: epub,
            title: "Rich Rust Book".into(),
            author: "Rust Author".into(),
            direction: "ltr".into(),
            compress: true,
            ..Default::default()
        };
        let res = convert(&job, &root.join("out"), |_, _, _| {}).unwrap();
        assert!(res.validated);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn adversarial_rtl_nested_lists_tables_mixed_divs_and_emoji_offsets() {
        use crate::engine::ion::IonValue;
        use crate::engine::kfx::{EntityPayload, KfxContainer};
        use std::io::Write;

        let root = temp_dir("adversarial-epub");
        let epub = root.join("adversarial.epub");
        {
            let f = fs::File::create(&epub).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let deflated = zip::write::SimpleFileOptions::default();

            z.start_file("mimetype", stored).unwrap();
            z.write_all(b"application/epub+zip").unwrap();
            z.start_file("META-INF/container.xml", deflated).unwrap();
            z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
            z.start_file("OEBPS/content.opf", deflated).unwrap();
            z.write_all(r#"<?xml version="1.0" encoding="utf-8"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">adv-1</dc:identifier><dc:title>日本語と絵文字テスト</dc:title><dc:creator>夏目漱石</dc:creator><dc:language>ja</dc:language></metadata><manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine page-progression-direction="rtl"><itemref idref="ch1"/></spine></package>"#.as_bytes()).unwrap();
            z.start_file("OEBPS/nav.xhtml", deflated).unwrap();
            z.write_all(r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="ch1.xhtml#target-a">第一章</a></li></ol></nav></body></html>"#.as_bytes()).unwrap();
            z.start_file("OEBPS/ch1.xhtml", deflated).unwrap();
            z.write_all("\u{feff}<html xmlns=\"http://www.w3.org/1999/xhtml\"><body><a id=\"target-a\"></a><h1>第一章</h1><p>Emoji test 📚✨ <em>after emoji</em> and <strong>bold</strong>.</p><ul><li>Outer one<ul><li>Inner A</li><li>Inner B</li></ul></li><li>Outer two</li></ul><table><tr><td>Cell A</td><td><em>Cell B</em></td></tr><tr><td></td><td><a href=\"#target-a\">Jump top</a></td></tr></table><div>Bare leading text with <em>emphasis</em> inside div.<p>Middle paragraph.</p>Bare trailing <strong>bold text</strong> after paragraph.</div><p><img src=\"missing.png\" alt=\"missing\"/></p></body></html>".as_bytes()).unwrap();
            z.finish().unwrap();
        }

        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: epub,
            title: "日本語と絵文字テスト".into(),
            author: "夏目漱石".into(),
            direction: "rtl".into(),
            compress: true,
            ..Default::default()
        };
        let res = convert(&job, &root.join("out"), |_, _, _| {}).unwrap();
        assert!(res.validated);

        let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
        // Verify Japanese vertical RTL document_data & content_features
        let doc_data = kfx.root_ion(538).expect("missing $538 document_data");
        assert_eq!(doc_data.field(560).and_then(IonValue::as_symbol), Some(559));
        assert_eq!(doc_data.field(192).and_then(IonValue::as_symbol), Some(376));

        let features = kfx
            .root_ion(585)
            .and_then(|f| f.field(590))
            .and_then(IonValue::as_list)
            .expect("missing $585 features");
        let feature_names: Vec<&str> = features
            .iter()
            .filter_map(|f| f.field(492).and_then(IonValue::as_str))
            .collect();
        assert!(feature_names.contains(&"yj_table"));
        assert!(feature_names.contains(&"yj_table_viewer"));
        assert!(feature_names.contains(&"jpvertical-reflow-language"));

        // Verify all text strings & emoji/mixed-div style events
        let mut texts = Vec::new();
        for ent in &kfx.entities {
            if ent.ftype == 145
                && let EntityPayload::Ion(v) = &ent.payload
                && let Some(list) = v.field(146).and_then(IonValue::as_list)
            {
                for item in list {
                    if let Some(s) = item.as_str() {
                        texts.push(s.to_owned());
                    }
                }
            }
        }
        assert_eq!(
            texts,
            vec![
                "第一章",
                "Emoji test 📚✨ after emoji and bold.",
                "Outer one",
                "Inner A",
                "Inner B",
                "Outer two",
                "Cell A",
                "Cell B",
                "Jump top",
                "Bare leading text with emphasis inside div.",
                "Middle paragraph.",
                "Bare trailing bold text after paragraph.",
            ]
        );

        fn walk_story_counts(
            val: &IonValue,
            lists: &mut usize,
            tables: &mut usize,
            events: &mut Vec<(i128, i128, bool, bool)>,
        ) {
            if let Some(fields) = val.as_struct() {
                if let Some(t) = val.field(159).and_then(IonValue::as_symbol) {
                    if t == 276 {
                        *lists += 1;
                    } else if t == 278 {
                        *tables += 1;
                    }
                }
                if let Some(ev_list) = val.field(142).and_then(IonValue::as_list) {
                    for ev in ev_list {
                        let off = ev.field(143).and_then(IonValue::as_i64).unwrap_or(0) as i128;
                        let len = ev.field(144).and_then(IonValue::as_i64).unwrap_or(0) as i128;
                        events.push((off, len, ev.field(157).is_some(), ev.field(179).is_some()));
                    }
                }
                for (_, v) in fields {
                    walk_story_counts(v, lists, tables, events);
                }
            } else if let Some(items) = val.as_list() {
                for item in items {
                    walk_story_counts(item, lists, tables, events);
                }
            }
        }
        let mut lists = 0;
        let mut tables = 0;
        let mut style_events = Vec::new();
        for ent in &kfx.entities {
            if ent.ftype == 259
                && let EntityPayload::Ion(v) = &ent.payload
            {
                walk_story_counts(v, &mut lists, &mut tables, &mut style_events);
            }
        }
        assert_eq!(lists, 2, "nested <ul> must produce 2 $276 list nodes");
        assert_eq!(tables, 1, "native table must produce 1 $278 table node");
        // Notice: <td><em>Cell B</em></td> promoted full-block italic onto block style (no (0, 6) event)
        assert_eq!(
            style_events,
            vec![
                (14, 11, true, false), // "after emoji" after 2 4-byte emojis
                (30, 4, true, false),  // "bold"
                (0, 8, false, true),   // "Jump top" link
                (23, 8, true, false),  // "emphasis" in bare leading div text
                (14, 9, true, false),  // "bold text" in bare trailing div text
            ]
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn smart_bw_comic_levels_blacks_preserves_color_accents_and_night_scenes() {
        use crate::engine::kfx::{EntityPayload, KfxContainer};
        use image::{DynamicImage, Rgb, RgbImage, Rgba, RgbaImage};

        let root = temp_dir("smart-bw-comic");
        let comic = root.join("Manga Vol 1");
        fs::create_dir_all(&comic).unwrap();

        // Page 1: RGBA PNG cover with transparency
        let mut cover = RgbaImage::from_pixel(240, 320, Rgba([20, 90, 210, 255]));
        for y in 0..40 {
            for x in 0..40 {
                cover.put_pixel(x, y, Rgba([255, 0, 0, 128]));
            }
        }
        DynamicImage::ImageRgba8(cover)
            .save(comic.join("01-cover.png"))
            .unwrap();

        // Page 2: Washed-out warm-tinted B&W scan saved as RGB JPEG
        let mut scan = RgbImage::from_pixel(400, 560, Rgb([244, 240, 232]));
        for y in 40..200 {
            for x in 40..360 {
                scan.put_pixel(x, y, Rgb([26, 24, 22]));
            }
        }
        for y in 240..440 {
            for x in 40..360 {
                let g = 90 + ((x + y) % 80) as u8;
                scan.put_pixel(x, y, Rgb([g + 3, g, g.saturating_sub(2)]));
            }
        }
        let scan_path = comic.join("02-bw-scan.jpg");
        DynamicImage::ImageRgb8(scan).save(&scan_path).unwrap();

        // Page 3: B&W page with a red SFX accent (~2% of pixels) -> MUST stay RGB
        let mut sfx = RgbImage::from_pixel(400, 560, Rgb([250, 250, 250]));
        for y in 20..120 {
            for x in 20..380 {
                sfx.put_pixel(x, y, Rgb([10, 10, 10]));
            }
        }
        for y in 200..260 {
            for x in 100..220 {
                sfx.put_pixel(x, y, Rgb([225, 20, 25]));
            }
        }
        DynamicImage::ImageRgb8(sfx)
            .save(comic.join("03-red-sfx.jpg"))
            .unwrap();

        // Page 4: Dark moody B&W night scene (no white paper) -> grayscale, NOT crushed to 0/255
        let mut night = RgbImage::from_pixel(400, 560, Rgb([32, 32, 32]));
        for y in 60..220 {
            for x in 60..340 {
                let v = 40 + ((x / 4) % 60) as u8;
                night.put_pixel(x, y, Rgb([v, v, v]));
            }
        }
        DynamicImage::ImageRgb8(night)
            .save(comic.join("04-night.jpg"))
            .unwrap();

        // Test compressed smart B&W pipeline
        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: comic.clone(),
            title: "Smart BW Comic".into(),
            author: "Mangaka".into(),
            direction: "rtl".into(),
            compress: true,
            ..Default::default()
        };
        let res = convert(&job, &root.join("out-compressed"), |_, _, _| {}).unwrap();
        assert!(res.validated);
        assert_eq!(res.pages, 4);

        let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
        let raw_pages: Vec<&[u8]> = kfx
            .entities
            .iter()
            .filter(|e| e.ftype == 417)
            .filter_map(|e| match &e.payload {
                EntityPayload::Raw(b) => Some(b.as_slice()),
                EntityPayload::Ion(_) | EntityPayload::RawBlob(_) => None,
            })
            .collect();
        assert_eq!(raw_pages.len(), 4);

        // Page 1: RGB opaque JPEG cover
        let p1 = image::load_from_memory(raw_pages[0]).unwrap();
        assert_eq!(p1.color(), image::ColorType::Rgb8);

        // Page 2: Grayscale L8 JPEG with true #000000 black & #FFFFFF white
        let p2 = image::load_from_memory(raw_pages[1]).unwrap();
        assert_eq!(p2.color(), image::ColorType::L8);
        let p2_luma = p2.to_luma8();
        assert_eq!(p2_luma.as_raw().iter().copied().min(), Some(0));
        assert_eq!(p2_luma.as_raw().iter().copied().max(), Some(255));

        // Page 3: Red SFX page preserved as full RGB
        let p3 = image::load_from_memory(raw_pages[2]).unwrap();
        assert_eq!(p3.color(), image::ColorType::Rgb8);

        // Page 4: Dark night scene converted to L8 grayscale without crushing shadows/highlights
        let p4 = image::load_from_memory(raw_pages[3]).unwrap();
        assert_eq!(p4.color(), image::ColorType::L8);
        let p4_luma = p4.to_luma8();
        let p4_min = p4_luma.as_raw().iter().copied().min().unwrap();
        let p4_max = p4_luma.as_raw().iter().copied().max().unwrap();
        assert!(
            p4_min >= 10 && p4_max <= 140,
            "night scene was crushed: ({p4_min}, {p4_max})"
        );

        // Test compress=false preserves original JPEGs byte-for-byte
        let mut passthrough_job = job.clone();
        passthrough_job.compress = false;
        let pt_res = convert(
            &passthrough_job,
            &root.join("out-passthrough"),
            |_, _, _| {},
        )
        .unwrap();
        let pt_kfx = KfxContainer::deserialize(&fs::read(&pt_res.output).unwrap()).unwrap();
        let pt_raw: Vec<&[u8]> = pt_kfx
            .entities
            .iter()
            .filter(|e| e.ftype == 417)
            .filter_map(|e| match &e.payload {
                EntityPayload::Raw(b) => Some(b.as_slice()),
                EntityPayload::Ion(_) | EntityPayload::RawBlob(_) => None,
            })
            .collect();
        assert_eq!(pt_raw[1], fs::read(&scan_path).unwrap().as_slice());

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
            ..Default::default()
        };
        let res = convert(&job, &root.join("out"), |_, _, _| {}).unwrap();
        assert!(res.output.ends_with("book.mobi"));
        assert_eq!(res.bytes, pdb.len() as u64);
        assert_eq!(fs::read(&res.output).unwrap(), pdb);

        // Verify DRM-encrypted MOBI is rejected
        pdb[86 + 12..86 + 14].copy_from_slice(&2u16.to_be_bytes());
        fs::write(&mobi_path, &pdb).unwrap();
        let err = inspect_source(&mobi_path, &root.join("drm"))
            .unwrap_err()
            .to_string();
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
            Ok(self
                .state
                .lock()
                .unwrap()
                .files
                .get(filename)
                .map(|(h, _)| *h))
        }
        fn put_file(
            &mut self,
            _folder: u64,
            filename: &str,
            source: &Path,
            size: u64,
            on_progress: &mut (dyn FnMut(u64, u64) + Send),
        ) -> Result<u64> {
            let mut st = self.state.lock().unwrap();
            if st.files.contains_key(filename) {
                bail!("overwrite attempted");
            }
            st.puts += 1;
            st.next_handle += 1;
            let h = st.next_handle;
            let data = fs::read(source)?;
            on_progress(size / 2, size.max(1));
            on_progress(size, size.max(1));
            st.files.insert(filename.to_owned(), (h, data));
            Ok(h)
        }
        fn get_file_size(&mut self, handle: u64) -> Result<u64> {
            let st = self.state.lock().unwrap();
            if st.corrupt_read {
                return Ok(7);
            }
            let (_, data) = st
                .files
                .values()
                .find(|(h, _)| *h == handle)
                .ok_or_else(|| anyhow::anyhow!("missing remote handle"))?;
            Ok(data.len() as u64)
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
            for (_, (_, data)) in st.files.iter_mut() {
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
    fn comic_and_epub_conversion_emit_granular_monotonic_progress_to_100_percent() {
        let root = temp_dir("progress");

        // 1. Comic conversion emits granular monotonic progress across all phases up to 1.0
        let comic_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: fixtures_dir().join("comic-pages"),
            title: "Progress Comic".into(),
            author: "Author".into(),
            direction: "rtl".into(),
            compress: true,
            ..Default::default()
        };
        let mut comic_events: Vec<(String, String, f32)> = Vec::new();
        let comic_res = convert(&comic_job, &root.join("comic-out"), |stage, msg, p| {
            comic_events.push((stage.to_owned(), msg.to_owned(), p));
        })
        .unwrap();
        assert!(!comic_res.cached);
        assert!(
            comic_events.len() >= 8,
            "expected granular comic progress updates, got {comic_events:?}"
        );
        assert!(
            comic_events
                .iter()
                .any(|(_, m, _)| m.contains("Scanning original"))
        );
        assert!(
            comic_events
                .iter()
                .any(|(_, m, _)| m.contains("Preparing page"))
        );
        assert!(
            comic_events
                .iter()
                .any(|(_, m, _)| m.contains("Building the comic"))
        );
        for win in comic_events.windows(2) {
            assert!(
                win[1].2 >= win[0].2,
                "comic progress went backward: {:?} -> {:?}",
                win[0],
                win[1]
            );
        }
        assert!((comic_events.last().unwrap().2 - 1.0).abs() < 1e-5);

        // Cache hit sets cached=true
        let cached_res = convert(&comic_job, &root.join("comic-out"), |_, _, _| {}).unwrap();
        assert!(cached_res.cached);

        // 2. EPUB conversion emits granular monotonic progress across chapters up to 1.0
        let epub_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: fixtures_dir().join("ordinary-book.epub"),
            title: "Progress EPUB".into(),
            author: "Author".into(),
            direction: "ltr".into(),
            compress: true,
            ..Default::default()
        };
        let mut epub_events: Vec<(String, String, f32)> = Vec::new();
        convert(&epub_job, &root.join("epub-out"), |stage, msg, p| {
            epub_events.push((stage.to_owned(), msg.to_owned(), p));
        })
        .unwrap();
        assert!(
            epub_events.len() >= 6,
            "expected granular epub progress updates, got {epub_events:?}"
        );
        assert!(
            epub_events
                .iter()
                .any(|(_, m, _)| m.contains("Converting chapter"))
        );
        assert!(
            epub_events
                .iter()
                .any(|(_, m, _)| m.contains("Assembling reflowable KFX"))
        );
        for win in epub_events.windows(2) {
            assert!(
                win[1].2 >= win[0].2,
                "epub progress went backward: {:?} -> {:?}",
                win[0],
                win[1]
            );
        }
        assert!((epub_events.last().unwrap().2 - 1.0).abs() < 1e-5);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn typed_engine_channel_inspects_converts_and_rotates_oversized_log() {
        let root = temp_dir("engine-ipc");
        let log_path = root.join("engine.log");
        fs::write(&log_path, vec![b'x'; (MAX_LOG_BYTES + 16) as usize]).unwrap();

        let (engine, rx) = Engine::start(&root).unwrap();
        assert!(matches!(rx.recv_blocking().unwrap(), Event::Hello));
        assert!(matches!(rx.recv_blocking().unwrap(), Event::Device { .. }));
        assert!(root.join("engine.log.old").is_file());
        assert!(fs::metadata(&log_path).unwrap().len() < MAX_LOG_BYTES);

        let id = Uuid::new_v4().to_string();
        let source = fixtures_dir().join("ordinary-book.epub");
        engine
            .send(Request::Inspect {
                id: id.clone(),
                source: source.clone(),
            })
            .unwrap();
        loop {
            match rx.recv_blocking().unwrap() {
                Event::Device { .. } => continue,
                Event::Inspected { id: got_id, info } => {
                    assert_eq!(got_id, id);
                    assert_eq!(info.kind, "book");
                    assert_eq!(info.title, "A Small Book for Kindle Thing");
                    break;
                }
                other => panic!("expected Inspected, got {other:?}"),
            }
        }

        engine
            .send(Request::Run {
                job: ConvertJob {
                    id: id.clone(),
                    source,
                    title: "A Small Book for Kindle Thing".into(),
                    author: "Kindle Thing".into(),
                    direction: "ltr".into(),
                    compress: true,
                    ..Default::default()
                },
                copy: false,
            })
            .unwrap();

        let mut saw_converted = false;
        let mut saw_finished = false;
        while let Ok(evt) = rx.recv_blocking() {
            match evt {
                Event::Converted {
                    id: got_id,
                    output,
                    bytes,
                    ..
                } => {
                    assert_eq!(got_id, id);
                    assert!(output.is_file());
                    assert!(bytes > 0);
                    saw_converted = true;
                }
                Event::Finished { id: got_id, copied } => {
                    assert_eq!(got_id, id);
                    assert!(!copied);
                    saw_finished = true;
                    break;
                }
                Event::Progress { .. } | Event::Device { .. } => {}
                other => panic!("unexpected event: {other:?}"),
            }
        }
        assert!(saw_converted && saw_finished);

        drop(engine);
        loop {
            match rx.recv_blocking().unwrap() {
                Event::Closed => break,
                Event::Device { .. } => continue,
                other => panic!("expected Closed, got {other:?}"),
            }
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn epub_with_guide_xhtml_svg_cover_produces_pdoc_baseline_rgb_cover() {
        use crate::engine::{images::is_baseline_jpeg, kfx::KfxContainer};
        use image::{DynamicImage, Rgb, RgbImage};
        use std::io::Write;

        let root = temp_dir("epub-svg-cover");
        let epub = root.join("svg-cover.epub");

        // Vibrant colorful PNG cover whose filename does NOT contain "cover"
        let mut art = RgbImage::new(300, 450);
        for y in 0..450u32 {
            for x in 0..300u32 {
                art.put_pixel(
                    x,
                    y,
                    Rgb([((x * 255) / 299) as u8, ((y * 255) / 449) as u8, 210]),
                );
            }
        }
        let png_path = root.join("art.png");
        DynamicImage::ImageRgb8(art).save(&png_path).unwrap();
        let png_bytes = fs::read(&png_path).unwrap();

        {
            let f = fs::File::create(&epub).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let deflated = zip::write::SimpleFileOptions::default();

            z.start_file("mimetype", stored).unwrap();
            z.write_all(b"application/epub+zip").unwrap();
            z.start_file("META-INF/container.xml", deflated).unwrap();
            z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
            // <meta name="cover"> points to XHTML wrapper (common in real-world EPUB2), image filename has no "cover"
            z.start_file("OEBPS/content.opf", deflated).unwrap();
            z.write_all(br#"<?xml version="1.0" encoding="utf-8"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">svg-cover-1</dc:identifier><dc:title>SVG Cover Book</dc:title><dc:creator>Test</dc:creator><dc:language>en</dc:language><meta name="cover" content="titlepage"/></metadata><manifest><item id="titlepage" href="titlepage.xhtml" media-type="application/xhtml+xml"/><item id="img1" href="images/0001.png" media-type="image/png"/><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="titlepage"/><itemref idref="ch1"/></spine><guide><reference type="cover" href="titlepage.xhtml"/></guide></package>"#).unwrap();
            z.start_file("OEBPS/titlepage.xhtml", deflated).unwrap();
            z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><body xmlns:xlink="http://www.w3.org/1999/xlink"><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 450"><image width="300" height="450" xlink:href="images/0001.png"/></svg></body></html>"#).unwrap();
            z.start_file("OEBPS/ch1.xhtml", deflated).unwrap();
            z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter One</h1><p>Hello world.</p></body></html>"#).unwrap();
            z.start_file("OEBPS/images/0001.png", deflated).unwrap();
            z.write_all(&png_bytes).unwrap();
            z.finish().unwrap();
        }

        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: epub,
            title: "SVG Cover Book".into(),
            author: "Test".into(),
            direction: "ltr".into(),
            compress: true,
            ..Default::default()
        };
        let res = convert(&job, &root.join("out"), |_, _, _| {}).unwrap();
        let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
        let meta = kfx.extract_metadata();
        assert_eq!(meta.cde_content_type, "PDOC");
        assert!(meta.cover_resource.is_some());
        let (ext, cov_bytes) = kfx.extract_cover_bytes().expect("expected extracted cover");
        assert_eq!(ext, "jpg");
        assert!(is_baseline_jpeg(&cov_bytes));
        let img = image::load_from_memory(&cov_bytes).unwrap();
        assert_eq!(img.color(), image::ColorType::Rgb8);
        assert_eq!((img.width(), img.height()), (300, 450));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn spooled_kfx_is_byte_identical_to_memory_and_cleans_up_spool() {
        use crate::engine::{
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
                Path::new("/nonexistent/giant.kfx"),
                "0123456789abcdef",
                u32::MAX as u64 + 1024,
                "Giant Omnibus",
                |_, _, _| {},
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("4 GB"), "unexpected error: {err}");
        assert_eq!(state.lock().unwrap().puts, 0);
    }

    #[test]
    fn autodetects_manga_rtl_vs_western_comic_and_manhwa_ltr() {
        use image::{Rgb, RgbImage};

        let root = temp_dir("direction");
        let write_page = |path: &Path, w: u32, h: u32, color: bool| {
            let mut img = RgbImage::from_pixel(w, h, Rgb([248, 248, 248]));
            for y in 20..h.saturating_sub(20) {
                for x in 20..w.saturating_sub(20) {
                    if color {
                        img.put_pixel(x, y, Rgb([220, 60, 40]));
                    } else if (x + y) % 4 == 0 {
                        img.put_pixel(x, y, Rgb([18, 18, 18]));
                    }
                }
            }
            img.save(path).unwrap();
        };

        // 1. Unnamed folder with color cover + B&W interior -> auto-detected as Manga (RTL)
        let bw_manga = root.join("vol01");
        fs::create_dir_all(&bw_manga).unwrap();
        write_page(&bw_manga.join("001.jpg"), 200, 300, true);
        for i in 2..=6 {
            write_page(&bw_manga.join(format!("{i:03}.jpg")), 200, 300, false);
        }
        let info = inspect_source(&bw_manga, &root.join("out-1")).unwrap();
        assert_eq!(info.direction, "rtl");

        // 2. Unnamed folder with full-color interior -> Western comic (LTR)
        let color_comic = root.join("book01");
        fs::create_dir_all(&color_comic).unwrap();
        for i in 1..=6 {
            write_page(&color_comic.join(format!("{i:03}.jpg")), 200, 300, true);
        }
        let info = inspect_source(&color_comic, &root.join("out-2")).unwrap();
        assert_eq!(info.direction, "ltr");

        // 3. ComicInfo.xml <Manga>Yes</Manga> overrides full-color interior & reads <Writer>
        let colored_manga = root.join("colored-with-meta");
        fs::create_dir_all(&colored_manga).unwrap();
        for i in 1..=4 {
            write_page(&colored_manga.join(format!("{i:03}.jpg")), 200, 300, true);
        }
        fs::write(
            colored_manga.join("ComicInfo.xml"),
            "<ComicInfo><Manga>Yes</Manga><Writer>Eiichiro Oda</Writer></ComicInfo>",
        )
        .unwrap();
        let info = inspect_source(&colored_manga, &root.join("out-3")).unwrap();
        assert_eq!(info.direction, "rtl");
        assert_eq!(info.author, "Eiichiro Oda");

        // 4. ComicInfo.xml <Manga>No</Manga> overrides B&W interior
        let bw_western = root.join("bw-indie");
        fs::create_dir_all(&bw_western).unwrap();
        for i in 1..=4 {
            write_page(&bw_western.join(format!("{i:03}.jpg")), 200, 300, false);
        }
        fs::write(
            bw_western.join("ComicInfo.xml"),
            "<ComicInfo><Manga>No</Manga></ComicInfo>",
        )
        .unwrap();
        let info = inspect_source(&bw_western, &root.join("out-4")).unwrap();
        assert_eq!(info.direction, "ltr");

        // 5. Japanese Kana title with full-color pages -> Manga (RTL)
        let jp_manga = root.join("ワンピース 第1巻");
        fs::create_dir_all(&jp_manga).unwrap();
        for i in 1..=4 {
            write_page(&jp_manga.join(format!("{i:03}.jpg")), 200, 300, true);
        }
        let info = inspect_source(&jp_manga, &root.join("out-5")).unwrap();
        assert_eq!(info.direction, "rtl");

        // 6. Tall vertical webtoon strip (even B&W) -> Manhwa/Webtoon (LTR)
        let webtoon = root.join("strip-episode");
        fs::create_dir_all(&webtoon).unwrap();
        for i in 1..=4 {
            write_page(&webtoon.join(format!("{i:03}.jpg")), 120, 400, false);
        }
        let info = inspect_source(&webtoon, &root.join("out-6")).unwrap();
        assert_eq!(info.direction, "ltr");

        // 7. Western B&W single-issue inside Comics/ folder -> LTR
        let bw_issue = root.join("Comics").join("The Walking Dead #001");
        fs::create_dir_all(&bw_issue).unwrap();
        for i in 1..=4 {
            write_page(&bw_issue.join(format!("{i:03}.jpg")), 200, 300, false);
        }
        let info = inspect_source(&bw_issue, &root.join("out-7")).unwrap();
        assert_eq!(info.direction, "ltr");

        // 8. Full-color volume inside a Manga/ parent folder -> RTL
        let parent_manga = root.join("Manga").join("Colored Volume 1");
        fs::create_dir_all(&parent_manga).unwrap();
        for i in 1..=4 {
            write_page(&parent_manga.join(format!("{i:03}.jpg")), 200, 300, true);
        }
        let info = inspect_source(&parent_manga, &root.join("out-8")).unwrap();
        assert_eq!(info.direction, "rtl");

        // 9. Ordinary English EPUB -> LTR
        let epub_info = inspect_source(
            &fixtures_dir().join("ordinary-book.epub"),
            &root.join("out-9"),
        )
        .unwrap();
        assert_eq!(epub_info.direction, "ltr");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn cbz_inspects_comic_info_and_converts_with_auto_chapter_toc_and_spread_split() {
        use crate::engine::ion::IonValue;
        use crate::engine::kfx::KfxContainer;
        use crate::settings::SpreadMode;
        use image::{Rgb, RgbImage};
        use std::io::Cursor;

        let root = temp_dir("cbz-toc");
        let cbz_path = root.join("Test Volume 01.cbz");

        let encode_page = |w: u32, h: u32, left_rgb: [u8; 3], right_rgb: [u8; 3]| -> Vec<u8> {
            let mut img = RgbImage::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    let c = if x < w / 2 { left_rgb } else { right_rgb };
                    img.put_pixel(x, y, Rgb(c));
                }
            }
            let mut buf = Vec::new();
            image::DynamicImage::ImageRgb8(img)
                .write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Jpeg)
                .unwrap();
            buf
        };

        // Build a CBZ with a single wrapper folder, root cover, Chapter 1 (including a wide spread),
        // Chapter 2, and ComicInfo.xml!
        {
            let file = fs::File::create(&cbz_path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("Vol1/ComicInfo.xml", opts).unwrap();
            zip.write_all(
                b"<ComicInfo><Manga>Yes</Manga><Writer>Test Mangaka</Writer></ComicInfo>",
            )
            .unwrap();
            zip.start_file("Vol1/000-cover.jpg", opts).unwrap();
            zip.write_all(&encode_page(200, 300, [200, 50, 50], [50, 50, 200]))
                .unwrap();
            zip.start_file("Vol1/Chapter 01/001.jpg", opts).unwrap();
            zip.write_all(&encode_page(200, 300, [240, 240, 240], [30, 30, 30]))
                .unwrap();
            // Wide spread page inside Chapter 01: left side bright red, right side bright blue
            zip.start_file("Vol1/Chapter 01/002-spread.jpg", opts)
                .unwrap();
            zip.write_all(&encode_page(400, 200, [220, 40, 40], [40, 60, 220]))
                .unwrap();
            zip.start_file("Vol1/Chapter 02/001.jpg", opts).unwrap();
            zip.write_all(&encode_page(200, 300, [240, 240, 240], [20, 20, 20]))
                .unwrap();
            zip.finish().unwrap();
        }

        // Inspect CBZ
        let info = inspect_source(&cbz_path, &root.join("inspect")).unwrap();
        assert_eq!(info.kind, "comic");
        assert_eq!(info.title, "Test Volume 01");
        assert_eq!(info.author, "Test Mangaka");
        assert_eq!(info.direction, "rtl");
        assert_eq!(info.pages, 4);
        assert!(Path::new(&info.cover).is_file());

        // Convert with SpreadMode::Keep -> 4 pages, Chapter 01 @ eid 1003, Chapter 02 @ eid 1009
        let keep_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: cbz_path.clone(),
            title: info.title.clone(),
            author: info.author.clone(),
            direction: "rtl".into(),
            compress: true,
            spread_mode: SpreadMode::Keep,
            crop_margins: false,
            slice_webtoons: false,
            rainbow_eraser: false,
        };
        let keep_res = convert(&keep_job, &root.join("out-keep"), |_, _, _| {}).unwrap();
        assert_eq!(keep_res.pages, 4);
        fn unwrap_ann(v: &IonValue) -> &IonValue {
            match v {
                IonValue::Annotated(_, inner) => inner.as_ref(),
                other => other,
            }
        }
        let extract_toc = |kfx: &KfxContainer| -> Vec<(String, i128)> {
            let nav_root = kfx.root_ion(389).expect("missing $389 book_navigation");
            let mut out = Vec::new();
            if let IonValue::List(orders) = nav_root {
                for order in orders {
                    if let Some(IonValue::List(containers)) = order.field(392) {
                        for cont in containers {
                            let cont = unwrap_ann(cont);
                            if cont.field(235).and_then(IonValue::as_symbol) == Some(212)
                                && let Some(IonValue::List(units)) = cont.field(247)
                            {
                                for unit in units {
                                    let unit = unwrap_ann(unit);
                                    let label = unit
                                        .field(241)
                                        .and_then(|r| r.field(244))
                                        .and_then(IonValue::as_str)
                                        .unwrap()
                                        .to_owned();
                                    let eid = unit
                                        .field(246)
                                        .and_then(|t| t.field(155))
                                        .and_then(IonValue::as_i64)
                                        .unwrap()
                                        as i128;
                                    out.push((label, eid));
                                }
                            }
                        }
                    }
                }
            }
            out
        };
        let kfx_keep = KfxContainer::deserialize(&fs::read(&keep_res.output).unwrap()).unwrap();
        assert_eq!(
            extract_toc(&kfx_keep),
            vec![("Chapter 01".into(), 1003), ("Chapter 02".into(), 1009)]
        );

        // Convert with SpreadMode::Split (RTL) -> 5 pages, Chapter 02 shifts to eid 1012!
        let split_job = ConvertJob {
            spread_mode: SpreadMode::Split,
            ..keep_job.clone()
        };
        let split_res = convert(&split_job, &root.join("out-split"), |_, _, _| {}).unwrap();
        assert_eq!(split_res.pages, 5);
        let kfx_split = KfxContainer::deserialize(&fs::read(&split_res.output).unwrap()).unwrap();
        assert_eq!(
            extract_toc(&kfx_split),
            vec![("Chapter 01".into(), 1003), ("Chapter 02".into(), 1012)]
        );

        // Verify RTL split put the right half (blue) BEFORE the left half (red)
        let raw_pages: Vec<&[u8]> = kfx_split
            .entities
            .iter()
            .filter(|e| e.ftype == 417)
            .filter_map(|e| match &e.payload {
                crate::engine::kfx::EntityPayload::Raw(b) => Some(b.as_slice()),
                _ => None,
            })
            .collect();
        let half_1 = image::load_from_memory(raw_pages[2]).unwrap().to_rgb8();
        let half_2 = image::load_from_memory(raw_pages[3]).unwrap().to_rgb8();
        let p1 = half_1.get_pixel(100, 100).0;
        let p2 = half_2.get_pixel(100, 100).0;
        assert!(
            p1[2] > p1[0] + 100,
            "RTL split first half should be blue (right half), got {p1:?}"
        );
        assert!(
            p2[0] > p2[2] + 100,
            "RTL split second half should be red (left half), got {p2:?}"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn filters_crop_margins_slice_webtoons_handle_spreads_and_erase_rainbow() {
        use crate::engine::filters::{
            apply_spread_mode, crop_page_margins, erase_rainbow_luma, erase_rainbow_rgb,
            slice_webtoon_strip,
        };
        use crate::settings::SpreadMode;
        use image::{Rgb, RgbImage};

        // 1. Margin cropping trims wide white borders while keeping artwork intact
        let mut bordered = RgbImage::from_pixel(400, 500, Rgb([252, 252, 250]));
        for y in 60..440 {
            for x in 50..350 {
                bordered.put_pixel(x, y, Rgb([30, 30, 30]));
            }
        }
        let (cropped, did_crop) = crop_page_margins(bordered);
        assert!(did_crop);
        assert!(
            cropped.width() <= 310 && cropped.width() >= 300,
            "width={}",
            cropped.width()
        );
        assert!(
            cropped.height() <= 390 && cropped.height() >= 380,
            "height={}",
            cropped.height()
        );

        // Mostly-blank page is protected by 40% area guard
        let mut minimal = RgbImage::from_pixel(400, 500, Rgb([255, 255, 255]));
        for y in 230..270 {
            for x in 180..220 {
                minimal.put_pixel(x, y, Rgb([0, 0, 0]));
            }
        }
        let (kept, did_crop_min) = crop_page_margins(minimal);
        assert!(!did_crop_min);
        assert_eq!(kept.dimensions(), (400, 500));

        // 2. Webtoon vertical strip slicing cuts at uniform horizontal panel gutters
        let mut strip = RgbImage::from_pixel(200, 900, Rgb([255, 255, 255]));
        // Draw 3 colorful panels separated by clean white gutters at y=280..310 and y=590..620
        for (y0, y1, color) in [
            (10u32, 280u32, [210u8, 60, 40]),
            (310, 590, [40, 170, 90]),
            (620, 880, [40, 90, 210]),
        ] {
            for y in y0..y1 {
                for x in 10..190 {
                    strip.put_pixel(x, y, Rgb(color));
                }
            }
        }
        let (slices, sliced) = slice_webtoon_strip(strip);
        assert!(sliced);
        assert_eq!(
            slices.len(),
            3,
            "expected 3 panel slices, got {}",
            slices.len()
        );
        let total_h: u32 = slices.iter().map(|s| s.height()).sum();
        assert_eq!(total_h, 900);
        // First cut should land inside the 280..310 gutter
        assert!(
            (280..=310).contains(&slices[0].height()),
            "first cut at {}",
            slices[0].height()
        );

        // 3. Spread rotation swaps width and height; LTR split orders left before right
        let mut spread = RgbImage::new(400, 200);
        for y in 0..200 {
            for x in 0..400 {
                spread.put_pixel(
                    x,
                    y,
                    if x < 200 {
                        Rgb([200, 20, 20])
                    } else {
                        Rgb([20, 20, 200])
                    },
                );
            }
        }
        let (rotated, did_rot) = apply_spread_mode(spread.clone(), SpreadMode::Rotate, "ltr");
        assert!(did_rot);
        assert_eq!(rotated.len(), 1);
        assert_eq!(rotated[0].dimensions(), (200, 400));

        let (ltr_halves, did_split) = apply_spread_mode(spread, SpreadMode::Split, "ltr");
        assert!(did_split);
        assert_eq!(ltr_halves.len(), 2);
        assert!(ltr_halves[0].get_pixel(50, 50).0[0] > 150);
        assert!(ltr_halves[1].get_pixel(50, 50).0[2] > 150);

        // 4. Rainbow eraser suppresses 45-degree diagonal halftone screentones (freq ~0.354 cyc/px)
        //    while preserving crisp horizontal ink bars and avoiding tile boundary seams (x=192).
        let (w, h) = (320u32, 240u32);
        let mut diag_luma = vec![128u8; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                // High-frequency 45° diagonal grating: period ~2.83px -> r = sqrt(0.25^2 + 0.25^2) = 0.3536
                let phase = ((x + y) as f32) * std::f32::consts::FRAC_PI_2;
                let v = (128.0 + 90.0 * phase.sin()).round().clamp(0.0, 255.0) as u8;
                diag_luma[(y * w + x) as usize] = v;
            }
        }
        let var_before: f64 = diag_luma
            .iter()
            .map(|&v| {
                let d = v as f64 - 128.0;
                d * d
            })
            .sum::<f64>()
            / diag_luma.len() as f64;
        erase_rainbow_luma(&mut diag_luma, w, h);
        let var_after: f64 = diag_luma
            .iter()
            .map(|&v| {
                let d = v as f64 - 128.0;
                d * d
            })
            .sum::<f64>()
            / diag_luma.len() as f64;
        assert!(
            var_after < var_before * 0.08,
            "expected >=92% diagonal moiré energy reduction, before={var_before:.1} after={var_after:.1}"
        );

        // Crisp horizontal bar across tile boundary (x=192) stays sharp with zero seam
        let mut horiz = RgbImage::from_pixel(320, 128, Rgb([245, 245, 245]));
        for y in 50..78 {
            for x in 0..320 {
                horiz.put_pixel(x, y, Rgb([15, 15, 15]));
            }
        }
        erase_rainbow_rgb(&mut horiz);
        assert!(
            horiz.get_pixel(192, 64).0[0] < 25,
            "horizontal ink bar should stay crisp"
        );
        assert!(
            horiz.get_pixel(192, 20).0[0] > 235,
            "white paper should stay clean"
        );
    }

    #[cfg(feature = "fake-ui")]
    #[test]
    fn fake_engine_seeds_books_and_simulates_usb_and_transfers() {
        let root = temp_dir("fake-ui");
        let seeded = fake::seed_sample_books(&root);
        assert_eq!(seeded.len(), 5);
        for book in &seeded {
            assert!(
                book.cover.as_ref().is_some_and(|p| p.is_file()),
                "expected cover thumbnail for {}",
                book.title
            );
        }

        let (engine, rx) = Engine::start_fake(&root).unwrap();
        assert!(matches!(rx.recv_blocking().unwrap(), Event::Hello));
        match rx.recv_blocking().unwrap() {
            Event::Device {
                detected,
                connected,
                ..
            } => {
                assert!(detected);
                assert!(!connected);
            }
            other => panic!("expected initial Device event, got {other:?}"),
        }

        // Unplug fake Kindle -> copy fails cleanly
        engine.send(Request::FakeSetPlugged(false)).unwrap();
        match rx.recv_blocking().unwrap() {
            Event::Device {
                detected,
                connected,
                ..
            } => {
                assert!(!detected);
                assert!(!connected);
            }
            other => panic!("expected unplugged Device event, got {other:?}"),
        }

        let ready_book = seeded
            .iter()
            .find(|b| b.status == crate::model::Status::Ready)
            .expect("expected seeded Ready book");
        engine
            .send(Request::Run {
                job: ready_book.to_convert_job(&crate::settings::Settings::default()),
                copy: true,
            })
            .unwrap();
        let mut saw_unplugged_err = false;
        while let Ok(evt) = rx.recv_blocking() {
            if let Event::Error { id, message } = evt {
                assert_eq!(id.as_deref(), Some(ready_book.id.as_str()));
                assert!(message.contains("USB"), "unexpected error: {message}");
                saw_unplugged_err = true;
                break;
            }
        }
        assert!(saw_unplugged_err);

        // Plug fake Kindle back in -> cached Ready book copies cleanly to Finished(copied: true)
        engine.send(Request::FakeSetPlugged(true)).unwrap();
        match rx.recv_blocking().unwrap() {
            Event::Device { detected: true, .. } => {}
            other => panic!("expected plugged Device event, got {other:?}"),
        }
        engine
            .send(Request::Run {
                job: ready_book.to_convert_job(&crate::settings::Settings::default()),
                copy: true,
            })
            .unwrap();
        let mut saw_finished = false;
        while let Ok(evt) = rx.recv_blocking() {
            if let Event::Finished { id, copied } = evt {
                assert_eq!(id, ready_book.id);
                assert!(copied);
                saw_finished = true;
                break;
            }
        }
        assert!(saw_finished);

        // Extra sample book inspects cleanly via fake worker (even with canonicalized path)
        let extra = fake::create_extra_sample_source(&root, 0)
            .canonicalize()
            .unwrap();
        let extra_id = Uuid::new_v4().to_string();
        engine
            .send(Request::Inspect {
                id: extra_id.clone(),
                source: extra,
            })
            .unwrap();
        match rx.recv_blocking().unwrap() {
            Event::Inspected { id, info } => {
                assert_eq!(id, extra_id);
                assert_eq!(info.kind, "comic");
                assert!(Path::new(&info.cover).is_file());
            }
            other => panic!("expected Inspected event, got {other:?}"),
        }

        drop(engine);
        let _ = fs::remove_dir_all(root);
    }
}
