use crate::{
    engine::{
        Event, Request, Stage,
        books::{InspectedSource, inspect_source},
        images::{is_comic_source, save_cover_thumbnail_from_bytes},
    },
    model::{Book, Status},
    settings::{ComicPanelMode, SpreadMode},
};
use async_channel::Sender;
use image::{DynamicImage, Rgb, RgbImage};
use std::{
    collections::VecDeque,
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};
use uuid::Uuid;

const FAKE_DEVICE_NAME: &str = "Kindle (Fake)";

const PALETTES: &[([u8; 3], [u8; 3], [u8; 3])] = &[
    ([220, 38, 38], [245, 158, 11], [24, 24, 27]), // crimson -> gold
    ([14, 165, 233], [99, 102, 241], [250, 204, 21]), // sky -> indigo
    ([16, 185, 129], [6, 182, 212], [244, 63, 94]), // emerald -> cyan
    ([168, 85, 247], [236, 72, 153], [253, 224, 71]), // violet -> pink
    ([249, 115, 22], [234, 88, 12], [15, 23, 42]), // sunset orange
    ([20, 184, 166], [37, 99, 235], [251, 146, 60]), // teal -> cobalt
];

fn generate_fake_cover(dest: &Path, palette_idx: usize) -> Option<PathBuf> {
    let (top, bot, accent) = PALETTES[palette_idx % PALETTES.len()];
    let (w, h) = (220u32, 320u32);
    let mut img = RgbImage::new(w, h);
    for y in 0..h {
        let fy = y as f32 / (h - 1) as f32;
        for x in 0..w {
            let fx = x as f32 / (w - 1) as f32;
            let t = (0.7 * fy + 0.3 * fx).clamp(0.0, 1.0);
            let r = (top[0] as f32 * (1.0 - t) + bot[0] as f32 * t) as u8;
            let g = (top[1] as f32 * (1.0 - t) + bot[1] as f32 * t) as u8;
            let b = (top[2] as f32 * (1.0 - t) + bot[2] as f32 * t) as u8;
            img.put_pixel(x, y, Rgb([r, g, b]));
        }
    }
    // Crisp accent stripe & centerpiece diamond
    for y in 34..68 {
        for x in 20..(w - 20) {
            img.put_pixel(x, y, Rgb(accent));
        }
    }
    let (cx, cy) = (w as i32 / 2, 175i32);
    for y in 110..240 {
        for x in 45..(w - 45) {
            let d = (x as i32 - cx).abs() + (y as i32 - cy).abs();
            if d < 36 {
                img.put_pixel(x, y, Rgb([255, 255, 255]));
            } else if d < 54 {
                img.put_pixel(x, y, Rgb(accent));
            }
        }
    }
    for y in 268..288 {
        for x in 20..(w - 20) {
            img.put_pixel(x, y, Rgb([255, 255, 255]));
        }
    }

    let mut png_buf = Vec::new();
    DynamicImage::ImageRgb8(img)
        .write_to(&mut Cursor::new(&mut png_buf), image::ImageFormat::Png)
        .ok()?;
    save_cover_thumbnail_from_bytes(&png_buf, dest).ok()?;
    Some(dest.to_path_buf())
}

/// Seed a realistic set of sample books covering every UI state (Queued comic, Queued EPUB,
/// Ready-to-copy, Failed/DRM, and Completed) inside an isolated temporary fake root.
pub fn seed_sample_books(root: &Path) -> Vec<Book> {
    let sources_dir = root.join("fake-sources");
    let covers_dir = root.join("fake-covers");
    let _ = fs::create_dir_all(&sources_dir);
    let _ = fs::create_dir_all(&covers_dir);

    let make_src = |name: &str, is_dir: bool| -> PathBuf {
        let p = sources_dir.join(name);
        if is_dir {
            let _ = fs::create_dir_all(&p);
        } else {
            let _ = fs::write(&p, b"fake sample book");
        }
        p
    };

    let c0 = generate_fake_cover(&covers_dir.join("akira.jpg"), 0);
    let c1 = generate_fake_cover(&covers_dir.join("dune.jpg"), 4);
    let c2 = generate_fake_cover(&covers_dir.join("bakemonogatari.jpg"), 3);
    let c3 = generate_fake_cover(&covers_dir.join("protected.jpg"), 2);
    let c4 = generate_fake_cover(&covers_dir.join("hail-mary.jpg"), 5);

    let ready_id = Uuid::new_v4().to_string();
    let ready_dir = root.join("books").join(&ready_id);
    let ready_out = ready_dir.join("book.kfx");
    let _ = fs::create_dir_all(&ready_dir);
    let _ = fs::write(&ready_out, b"FAKE_KFX_READY");
    let _ = fs::write(
        ready_dir.join(".fake-meta"),
        fake_meta_key(
            "Bakemonogatari Vol. 1",
            "Nisio Isin",
            "B01N25I983",
            "ltr",
            true,
            SpreadMode::Keep,
            true,
            true,
            true,
            ComicPanelMode::VirtualPanels,
            true,
            false,
            true,
            true,
            false,
        ),
    );

    let done_id = Uuid::new_v4().to_string();
    let done_dir = root.join("books").join(&done_id);
    let done_out = done_dir.join("book.kfx");
    let _ = fs::create_dir_all(&done_dir);
    let _ = fs::write(&done_out, b"FAKE_KFX_DONE");
    let _ = fs::write(
        done_dir.join(".fake-meta"),
        fake_meta_key(
            "Project Hail Mary",
            "Andy Weir",
            "B08FHBV4ZX",
            "ltr",
            true,
            SpreadMode::Keep,
            true,
            true,
            true,
            ComicPanelMode::VirtualPanels,
            true,
            false,
            true,
            true,
            false,
        ),
    );

    vec![
        Book {
            id: Uuid::new_v4().to_string(),
            source: make_src("Akira Vol. 1", true),
            kind: "comic".into(),
            title: "Akira Vol. 1".into(),
            author: "Katsuhiro Otomo".into(),
            series: "Akira".into(),
            series_index: "1".into(),
            isbn: "9781935429005".into(),
            asin: String::new(),
            direction: "rtl".into(),
            compress: true,
            panel_mode: None,
            typography_preset_id: None,
            pages: 364,
            source_bytes: 192_937_984,
            output_bytes: 0,
            output: None,
            cover: c0,
            custom_cover: None,
            status: Status::Queued,
            progress: 0.0,
            message: "Ready when you are".into(),
            lookup_pending: false,
            author_edited: false,
            series_edited: false,
            isbn_edited: false,
            asin_edited: false,
            isbn_pending_lookup: false,
            manual_lookup: false,
        },
        Book {
            id: Uuid::new_v4().to_string(),
            source: make_src("Dune.epub", false),
            kind: "book".into(),
            title: "Dune".into(),
            author: "Frank Herbert".into(),
            series: "Dune Chronicles".into(),
            series_index: "1".into(),
            isbn: "9780441172719".into(),
            asin: "B00B7NPRY8".into(),
            direction: "ltr".into(),
            compress: true,
            panel_mode: None,
            typography_preset_id: None,
            pages: 0,
            source_bytes: 4_404_019,
            output_bytes: 0,
            output: None,
            cover: c1,
            custom_cover: None,
            status: Status::Queued,
            progress: 0.0,
            message: "Ready when you are".into(),
            lookup_pending: false,
            author_edited: false,
            series_edited: false,
            isbn_edited: false,
            asin_edited: false,
            isbn_pending_lookup: false,
            manual_lookup: false,
        },
        Book {
            id: ready_id,
            source: make_src("Bakemonogatari Vol. 1.epub", false),
            kind: "book".into(),
            title: "Bakemonogatari Vol. 1".into(),
            author: "Nisio Isin".into(),
            series: "Monogatari".into(),
            series_index: "1".into(),
            isbn: "9781942993889".into(),
            asin: "B01N25I983".into(),
            direction: "ltr".into(),
            compress: true,
            panel_mode: None,
            typography_preset_id: None,
            pages: 0,
            source_bytes: 2_306_867,
            output_bytes: 1_887_436,
            output: Some(ready_out),
            cover: c2,
            custom_cover: None,
            status: Status::Ready,
            progress: 1.0,
            message: "Converted and ready. Plug in your Kindle to copy.".into(),
            lookup_pending: false,
            author_edited: false,
            series_edited: false,
            isbn_edited: false,
            asin_edited: false,
            isbn_pending_lookup: false,
            manual_lookup: false,
        },
        Book {
            id: Uuid::new_v4().to_string(),
            source: make_src("DRM Sample Book.azw3", false),
            kind: "book".into(),
            title: "DRM Sample Book".into(),
            author: "Test Publisher".into(),
            series: String::new(),
            series_index: String::new(),
            isbn: String::new(),
            asin: String::new(),
            direction: "ltr".into(),
            compress: true,
            panel_mode: None,
            typography_preset_id: None,
            pages: 0,
            source_bytes: 1_450_000,
            output_bytes: 0,
            output: None,
            cover: c3,
            custom_cover: None,
            status: Status::Failed,
            progress: 0.0,
            message:
                "DRM-protected books are not supported. (Rename without \"DRM\" to test retry.)"
                    .into(),
            lookup_pending: false,
            author_edited: false,
            series_edited: false,
            isbn_edited: false,
            asin_edited: false,
            isbn_pending_lookup: false,
            manual_lookup: false,
        },
        Book {
            id: done_id,
            source: make_src("Project Hail Mary.epub", false),
            kind: "book".into(),
            title: "Project Hail Mary".into(),
            author: "Andy Weir".into(),
            series: String::new(),
            series_index: String::new(),
            isbn: "9780593135204".into(),
            asin: "B08FHBV4ZX".into(),
            direction: "ltr".into(),
            compress: true,
            panel_mode: None,
            typography_preset_id: None,
            pages: 0,
            source_bytes: 2_936_012,
            output_bytes: 2_333_955,
            output: Some(done_out),
            cover: c4,
            custom_cover: None,
            status: Status::Complete,
            progress: 1.0,
            message: "Copied to Kindle".into(),
            lookup_pending: false,
            author_edited: false,
            series_edited: false,
            isbn_edited: false,
            asin_edited: false,
            isbn_pending_lookup: false,
            manual_lookup: false,
        },
    ]
}

/// Create a fresh virtual sample comic or EPUB source path for the "+ Sample" button in fake mode.
pub fn create_extra_sample_source(root: &Path, seq: usize) -> PathBuf {
    let sources_dir = root.join("fake-sources");
    let _ = fs::create_dir_all(&sources_dir);
    let samples = [
        ("Chainsaw Man Vol. 1.cbz", false),
        ("Saga Vol. 1 (Western)", true),
        ("Three-Body Problem.epub", false),
        ("Nausicaa Vol. 1.cbz", false),
        ("Batman Year One (DC Comics)", true),
        ("Piranesi.epub", false),
    ];
    let (base, is_dir) = samples[seq % samples.len()];
    let suffix = if seq >= samples.len() {
        format!(" #{}", seq / samples.len() + 1)
    } else {
        String::new()
    };
    let name = if let Some((stem, ext)) = base.rsplit_once('.') {
        if !is_dir {
            format!("{stem}{suffix}.{ext}")
        } else {
            format!("{base}{suffix}")
        }
    } else {
        format!("{base}{suffix}")
    };
    let path = sources_dir.join(name);
    if is_dir {
        let _ = fs::create_dir_all(&path);
    } else {
        let _ = fs::write(&path, b"fake sample book");
    }
    path
}

fn fake_lookup_ids(
    title: &str,
    existing_isbn: &str,
    existing_asin: &str,
) -> (Option<String>, Option<String>) {
    let lower = title.to_ascii_lowercase();
    let (sample_isbn, sample_asin) = if lower.contains("three-body") {
        (Some("9780765382030"), Some("B00IQO403K"))
    } else if lower.contains("piranesi") {
        (Some("9781635575637"), Some("B084697B2T"))
    } else if lower.contains("chainsaw man") {
        (Some("9781974709939"), Some("B08K8X4X52"))
    } else if lower.contains("saga") {
        (Some("9781607066019"), Some("B015XE4620"))
    } else if lower.contains("dune") {
        (Some("9780441172719"), Some("B00B7NPRY8"))
    } else {
        (Some("9780143127741"), None)
    };
    let isbn = if existing_isbn.trim().is_empty() {
        sample_isbn.map(str::to_owned)
    } else {
        None
    };
    let asin = if existing_asin.trim().is_empty() {
        sample_asin.map(str::to_owned)
    } else {
        None
    };
    (isbn, asin)
}

#[allow(clippy::too_many_arguments)]
fn fake_meta_key(
    title: &str,
    author: &str,
    asin: &str,
    direction: &str,
    compress: bool,
    spread_mode: SpreadMode,
    crop_margins: bool,
    slice_webtoons: bool,
    rainbow_eraser: bool,
    panel_mode: ComicPanelMode,
    facing_pages: bool,
    webtoon_scroll: bool,
    hdv_tiles: bool,
    thumbnails: bool,
    auto_contrast: bool,
) -> String {
    format!(
        "{title}\n{author}\n{asin}\n{direction}\n{compress}\n{}\n{crop_margins}\n{slice_webtoons}\n{rainbow_eraser}\n{}\n{facing_pages}\n{webtoon_scroll}\n{hdv_tiles}\n{thumbnails}\n{auto_contrast}",
        spread_mode.as_str(),
        panel_mode.as_str()
    )
}

fn is_fake_source(root: &Path, source: &Path) -> bool {
    let fake_dir = root.join("fake-sources");
    if source.starts_with(&fake_dir) {
        return true;
    }
    match (fake_dir.canonicalize(), source.canonicalize()) {
        (Ok(f), Ok(s)) => s.starts_with(f),
        _ => false,
    }
}

fn emit(tx: &Sender<Event>, event: Event) {
    let _ = tx.send_blocking(event);
}

fn sleep_or_shutdown(
    ms: u64,
    requests: &mpsc::Receiver<Request>,
    backlog: &mut VecDeque<Request>,
    detected: &mut bool,
    connected: &mut bool,
    events: &Sender<Event>,
) -> bool {
    let steps = (ms / 25).max(1);
    for _ in 0..steps {
        thread::sleep(Duration::from_millis(25));
        while let Ok(req) = requests.try_recv() {
            match req {
                Request::Shutdown => return true,
                Request::FakeSetPlugged(plugged) => {
                    *detected = plugged;
                    if !plugged {
                        *connected = false;
                    }
                    emit(
                        events,
                        Event::Device {
                            detected: *detected,
                            connected: *connected,
                            name: if *detected {
                                FAKE_DEVICE_NAME.into()
                            } else {
                                "Your Kindle".into()
                            },
                            released: false,
                            free_bytes: (*connected).then_some(11_400_000_000),
                            total_bytes: (*connected).then_some(14_500_000_000),
                        },
                    );
                }
                other => backlog.push_back(other),
            }
        }
    }
    false
}

pub fn run_fake_worker(root: PathBuf, requests: mpsc::Receiver<Request>, events: Sender<Event>) {
    let mut detected = true;
    let mut connected = false;
    let mut cover_seq = 1usize;
    let mut backlog: VecDeque<Request> = VecDeque::new();

    let mut fake_device_books = vec![
        crate::engine::device::RemoteBookEntry {
            handle: 101,
            filename: "Project Hail Mary-9a8b7c6d.kfx".into(),
            size: 2_333_955,
        },
        crate::engine::device::RemoteBookEntry {
            handle: 102,
            filename: "Akira Vol. 1-4f3e2d1c.kfx".into(),
            size: 72_351_744,
        },
    ];

    emit(&events, Event::Hello);
    emit(
        &events,
        Event::Device {
            detected,
            connected,
            name: FAKE_DEVICE_NAME.into(),
            released: false,
            free_bytes: None,
            total_bytes: None,
        },
    );

    loop {
        let request = match backlog.pop_front() {
            Some(req) => req,
            None => match requests.recv() {
                Ok(req) => req,
                Err(_) => break,
            },
        };
        match request {
            Request::Shutdown => break,
            Request::UsbChanged => {}
            Request::FakeSetPlugged(plugged) => {
                detected = plugged;
                if !plugged {
                    connected = false;
                }
                emit(
                    &events,
                    Event::Device {
                        detected,
                        connected,
                        name: if detected {
                            FAKE_DEVICE_NAME.into()
                        } else {
                            "Your Kindle".into()
                        },
                        released: false,
                        free_bytes: connected.then_some(11_400_000_000),
                        total_bytes: connected.then_some(14_500_000_000),
                    },
                );
            }
            Request::Connect => {
                thread::sleep(Duration::from_millis(220));
                if !detected {
                    emit(
                        &events,
                        Event::Device {
                            detected: false,
                            connected: false,
                            name: "Your Kindle".into(),
                            released: false,
                            free_bytes: None,
                            total_bytes: None,
                        },
                    );
                    emit(
                        &events,
                        Event::Error {
                            id: None,
                            message: "Connect your Kindle with a USB data cable, then try again."
                                .into(),
                        },
                    );
                    continue;
                }
                connected = true;
                emit(
                    &events,
                    Event::Device {
                        detected: true,
                        connected: true,
                        name: FAKE_DEVICE_NAME.into(),
                        released: false,
                        free_bytes: Some(11_400_000_000),
                        total_bytes: Some(14_500_000_000),
                    },
                );
            }
            Request::Disconnect => {
                thread::sleep(Duration::from_millis(180));
                connected = false;
                emit(
                    &events,
                    Event::Device {
                        detected,
                        connected: false,
                        name: if detected {
                            FAKE_DEVICE_NAME.into()
                        } else {
                            "Your Kindle".into()
                        },
                        released: true,
                        free_bytes: None,
                        total_bytes: None,
                    },
                );
            }
            Request::Inspect { id, source } => {
                thread::sleep(Duration::from_millis(140));
                let folder = root.join("books").join(&id);
                let _ = fs::create_dir_all(&folder);

                // If the user dropped a real comic/book onto fake mode, inspect its real metadata
                // & cover; otherwise synthesize realistic metadata for fake sample items.
                let info = if !is_fake_source(&root, &source) {
                    match inspect_source(&source, &folder) {
                        Ok(real) => real,
                        Err(err) => {
                            emit(
                                &events,
                                Event::Error {
                                    id: Some(id),
                                    message: err.to_string(),
                                },
                            );
                            continue;
                        }
                    }
                } else {
                    let is_comic = is_comic_source(&source);
                    let title = source
                        .file_stem()
                        .or_else(|| source.file_name())
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    let cover_path = folder.join("cover-thumb.jpg");
                    let cover = generate_fake_cover(&cover_path, cover_seq)
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    cover_seq += 1;
                    let lower_title = title.to_ascii_lowercase();
                    let is_ltr_comic = lower_title.contains("western")
                        || lower_title.contains("dc comics")
                        || lower_title.contains("manhwa");
                    let direction = if is_comic && !is_ltr_comic {
                        "rtl"
                    } else {
                        "ltr"
                    };
                    InspectedSource {
                        kind: if is_comic {
                            "comic".into()
                        } else {
                            "book".into()
                        },
                        title,
                        author: if is_comic {
                            if is_ltr_comic {
                                "Sample Writer".into()
                            } else {
                                "Sample Mangaka".into()
                            }
                        } else {
                            "Sample Author".into()
                        },
                        series: String::new(),
                        series_index: String::new(),
                        isbn: String::new(),
                        asin: String::new(),
                        direction: direction.into(),
                        pages: if is_comic { 196 } else { 0 },
                        source_bytes: if is_comic { 128_450_560 } else { 3_460_300 },
                        cover,
                        custom_cover: None,
                    }
                };
                let should_lookup =
                    !info.title.trim().is_empty() && (info.isbn.is_empty() || info.asin.is_empty());
                let lookup_id = id.clone();
                let lookup_title = info.title.clone();
                let lookup_isbn = info.isbn.clone();
                let lookup_asin = info.asin.clone();
                emit(
                    &events,
                    Event::Inspected {
                        id,
                        info,
                        lookup_started: should_lookup,
                    },
                );
                if should_lookup {
                    let events_bg = events.clone();
                    thread::spawn(move || {
                        thread::sleep(Duration::from_millis(320));
                        let (isbn, asin) =
                            fake_lookup_ids(&lookup_title, &lookup_isbn, &lookup_asin);
                        emit(
                            &events_bg,
                            Event::MetadataLookedUp {
                                id: lookup_id,
                                isbn,
                                asin,
                                author: None,
                            },
                        );
                    });
                }
            }
            Request::LookupMetadata {
                id,
                title,
                isbn,
                asin,
                ..
            } => {
                let events_bg = events.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(320));
                    let (found_isbn, found_asin) = fake_lookup_ids(&title, &isbn, &asin);
                    emit(
                        &events_bg,
                        Event::MetadataLookedUp {
                            id,
                            isbn: found_isbn,
                            asin: found_asin,
                            author: None,
                        },
                    );
                });
            }
            Request::FetchOpenLibraryCover { id, .. } => {
                let folder = root.join("books").join(&id);
                let _ = fs::create_dir_all(&folder);
                let dest = folder.join("fetched-cover.jpg");
                if let Some(p) = generate_fake_cover(&dest, cover_seq) {
                    cover_seq += 1;
                    emit(&events, Event::CoverFetched { id, cover_path: p });
                }
            }
            Request::ExportBook {
                output,
                dest_dir,
                title,
                ..
            } => match crate::engine::books::export_book_bundle(&output, &dest_dir, &title) {
                Ok(exported_path) => emit(&events, Event::ExportFinished { exported_path }),
                Err(err) => emit(
                    &events,
                    Event::Error {
                        id: None,
                        message: err.to_string(),
                    },
                ),
            },
            Request::ImportWebArticle { url } => {
                let path = create_extra_sample_source(&root, cover_seq);
                cover_seq += 1;
                emit(
                    &events,
                    Event::StagedSourceReady {
                        path,
                        notice: format!("Imported sample web article from {url}"),
                    },
                );
            }
            Request::MergeBooks { title, paths, .. } => {
                let path = create_extra_sample_source(&root, cover_seq);
                cover_seq += 1;
                emit(
                    &events,
                    Event::StagedSourceReady {
                        path,
                        notice: format!("Merged {} items into \"{title}\"", paths.len()),
                    },
                );
            }
            Request::PreviewComicPage {
                book_id,
                source,
                request,
            } => {
                let folder = root.join("books").join(&book_id);
                let _ = fs::create_dir_all(&folder);
                let preview_path = folder.join(format!(
                    "preview-{}.jpg",
                    &Uuid::new_v4().simple().to_string()[..8]
                ));
                if !is_fake_source(&root, &source)
                    && let Ok(out) =
                        crate::engine::preview::render_comic_page_preview(&source, &request)
                    && fs::write(&preview_path, &out.preview_jpeg).is_ok()
                {
                    emit(
                        &events,
                        Event::ComicPreviewReady {
                            book_id,
                            page_index: out.page_index,
                            total_pages: out.total_pages,
                            preview_path,
                        },
                    );
                } else if let Some(p) = generate_fake_cover(&preview_path, request.page_index) {
                    emit(
                        &events,
                        Event::ComicPreviewReady {
                            book_id,
                            page_index: request.page_index,
                            total_pages: 24,
                            preview_path: p,
                        },
                    );
                }
            }
            Request::ListDeviceBooks => {
                if !detected {
                    emit(
                        &events,
                        Event::Error {
                            id: None,
                            message: "Connect your Kindle first.".into(),
                        },
                    );
                    continue;
                }
                connected = true;
                emit(
                    &events,
                    Event::Device {
                        detected: true,
                        connected: true,
                        name: FAKE_DEVICE_NAME.into(),
                        released: false,
                        free_bytes: Some(11_400_000_000),
                        total_bytes: Some(14_500_000_000),
                    },
                );
                emit(
                    &events,
                    Event::DeviceBooksBatch {
                        books: fake_device_books.clone(),
                        free_bytes: Some(11_400_000_000),
                        total_bytes: Some(14_500_000_000),
                        reset: true,
                        done: true,
                    },
                );
            }
            Request::DeleteDeviceBook { filename } => {
                fake_device_books.retain(|b| b.filename != filename);
                emit(
                    &events,
                    Event::DeviceBooksBatch {
                        books: fake_device_books.clone(),
                        free_bytes: Some(11_470_000_000),
                        total_bytes: Some(14_500_000_000),
                        reset: true,
                        done: true,
                    },
                );
                emit(
                    &events,
                    Event::DeviceActionDone {
                        message: format!("Removed \"{filename}\" from Kindle (Fake)."),
                    },
                );
            }
            Request::InstallDeviceFonts { paths } => {
                emit(
                    &events,
                    Event::DeviceActionDone {
                        message: format!(
                            "Installed {} font{} into Kindle (Fake) fonts/.",
                            paths.len(),
                            if paths.len() == 1 { "" } else { "s" }
                        ),
                    },
                );
            }
            Request::ExtractDeviceClippings { dest_dir } => {
                let _ = fs::create_dir_all(&dest_dir);
                let _ = fs::write(
                    dest_dir.join("kindle-clippings.md"),
                    "# Kindle Highlights & Notes\n\n## Dune — Frank Herbert\n\n> Fear is the mind-killer.\n",
                );
                let _ = fs::write(dest_dir.join("kindle-clippings.json"), "[]");
                emit(
                    &events,
                    Event::ClippingsExported {
                        count: 1,
                        book_count: 1,
                        dest_dir,
                    },
                );
            }
            Request::ScanCalibreLibrary { root: lib_root } => {
                let books = if super::calibre::is_calibre_library_root(&lib_root)
                    && let Ok(real_books) =
                        super::calibre::scan_calibre_library(&lib_root, |_, _| {})
                    && !real_books.is_empty()
                {
                    real_books
                } else {
                    let sources_dir = root.join("fake-calibre");
                    let _ = fs::create_dir_all(&sources_dir);
                    let covers_dir = root.join("fake-covers");
                    let _ = fs::create_dir_all(&covers_dir);
                    let mk = |idx: usize,
                              title: &str,
                              author: &str,
                              series: Option<&str>,
                              si: Option<&str>,
                              isbn: Option<&str>,
                              asin: Option<&str>,
                              tags: &[&str],
                              rating: Option<u8>,
                              fmt: &str| {
                        let book_dir = sources_dir.join(format!("book-{idx}"));
                        let _ = fs::create_dir_all(&book_dir);
                        let file = book_dir.join(format!("{title}.{fmt}"));
                        if !file.exists() {
                            let _ = fs::write(&file, format!("fake-calibre:{title}"));
                        }
                        let cov = generate_fake_cover(
                            &covers_dir.join(format!("calibre-{idx}.png")),
                            idx + 2,
                        );
                        super::calibre::CalibreBookEntry {
                            book_dir,
                            primary_file: file.clone(),
                            primary_format: fmt.into(),
                            available_formats: vec![(fmt.into(), file)],
                            title: title.into(),
                            authors: vec![author.into()],
                            series: series.map(str::to_owned),
                            series_index: si.map(str::to_owned),
                            isbn: isbn.map(str::to_owned),
                            asin: asin.map(str::to_owned),
                            tags: tags.iter().map(|s| (*s).to_owned()).collect(),
                            rating,
                            publisher: Some("Fake Press".into()),
                            description: None,
                            language: Some("en".into()),
                            cover_path: cov,
                        }
                    };
                    let seeded_dune = root.join("fake-sources").join("Dune.epub");
                    let seeded_dune_cov = covers_dir.join("cover-1.png");
                    let mut list = Vec::new();
                    if seeded_dune.exists() {
                        list.push(super::calibre::CalibreBookEntry {
                            book_dir: sources_dir.join("book-0"),
                            primary_file: seeded_dune.clone(),
                            primary_format: "epub".into(),
                            available_formats: vec![("epub".into(), seeded_dune)],
                            title: "Dune".into(),
                            authors: vec!["Frank Herbert".into()],
                            series: Some("Dune".into()),
                            series_index: Some("1".into()),
                            isbn: Some("9780441172719".into()),
                            asin: Some("B00B7NPRY8".into()),
                            tags: vec!["Science Fiction".into(), "Classic".into()],
                            rating: Some(5),
                            publisher: Some("Ace".into()),
                            description: None,
                            language: Some("en".into()),
                            cover_path: seeded_dune_cov
                                .exists()
                                .then_some(seeded_dune_cov)
                                .or_else(|| {
                                    generate_fake_cover(&covers_dir.join("calibre-0.png"), 1)
                                }),
                        });
                    }
                    list.extend([
                        mk(
                            1,
                            "The Left Hand of Darkness",
                            "Ursula K. Le Guin",
                            None,
                            None,
                            Some("9780441478125"),
                            Some("B00YBA7PGW"),
                            &["Science Fiction", "Classic"],
                            Some(4),
                            "epub",
                        ),
                        mk(
                            2,
                            "Akira Vol. 2",
                            "Katsuhiro Otomo",
                            Some("Akira"),
                            Some("2"),
                            Some("9781935429029"),
                            None,
                            &["Manga", "Cyberpunk"],
                            Some(5),
                            "cbz",
                        ),
                        mk(
                            3,
                            "Dune Messiah",
                            "Frank Herbert",
                            Some("Dune"),
                            Some("2"),
                            Some("9780593098233"),
                            Some("B0011UGNDG"),
                            &["Science Fiction", "Classic"],
                            Some(5),
                            "epub",
                        ),
                        mk(
                            4,
                            "Piranesi",
                            "Susanna Clarke",
                            None,
                            None,
                            Some("9781635575637"),
                            Some("B08466489D"),
                            &["Fantasy", "Mystery"],
                            Some(5),
                            "epub",
                        ),
                        mk(
                            5,
                            "Designing Data-Intensive Applications",
                            "Martin Kleppmann",
                            None,
                            None,
                            Some("9781449373320"),
                            Some("B06XPJML5D"),
                            &["Technical", "Distributed Systems"],
                            Some(5),
                            "epub",
                        ),
                    ]);
                    list
                };
                let total_candidates = books.len();
                emit(
                    &events,
                    Event::CalibreLibraryBatch {
                        root: lib_root,
                        books,
                        total_candidates,
                        reset: true,
                        done: true,
                    },
                );
            }
            Request::Run { job, copy } => {
                let id = job.id.clone();
                let lower_title = job.title.to_ascii_lowercase();
                if lower_title.contains("drm") || lower_title.contains("fail") {
                    thread::sleep(Duration::from_millis(250));
                    emit(
                        &events,
                        Event::Error {
                            id: Some(id),
                            message: "DRM-protected books are not supported.".into(),
                        },
                    );
                    continue;
                }

                let is_comic = is_comic_source(&job.source);
                let folder = root.join("books").join(&id);
                let _ = fs::create_dir_all(&folder);
                let output = folder.join("book.kfx");
                let meta_path = folder.join(".fake-meta");
                let meta_key = format!(
                    "{}|{}",
                    fake_meta_key(
                        &job.title,
                        &job.author,
                        &job.asin,
                        &job.direction,
                        job.compress,
                        job.spread_mode,
                        job.crop_margins,
                        job.slice_webtoons,
                        job.rainbow_eraser,
                        job.panel_mode,
                        job.facing_pages,
                        job.webtoon_scroll,
                        job.hdv_tiles,
                        job.thumbnails,
                        job.auto_contrast,
                    ),
                    job.typography.fingerprint()
                );
                let cached = output.is_file()
                    && fs::read_to_string(&meta_path)
                        .map(|s| s == meta_key)
                        .unwrap_or(false);

                let fake_bytes: u64 = if is_comic {
                    if job.compress {
                        72_351_744
                    } else {
                        192_937_984
                    }
                } else {
                    2_411_724
                };

                let mut cancelled = false;
                if cached {
                    if copy {
                        emit(
                            &events,
                            Event::Progress {
                                id: id.clone(),
                                stage: Stage::Copying,
                                message: "Using converted book · preparing copy…".into(),
                                progress: 0.03,
                            },
                        );
                        if sleep_or_shutdown(
                            160,
                            &requests,
                            &mut backlog,
                            &mut detected,
                            &mut connected,
                            &events,
                        ) {
                            break;
                        }
                    }
                } else {
                    let conv_scale = if copy { 0.70 } else { 1.0 };
                    let steps: Vec<(&str, f32)> = if is_comic {
                        vec![
                            ("Scanning original files…", 0.02),
                            ("Preparing page 1 of 24…", 0.06),
                            ("Preparing page 4 of 24 · 48% smaller", 0.18),
                            ("Preparing page 9 of 24 · 54% smaller", 0.34),
                            ("Preparing page 15 of 24 · 59% smaller", 0.52),
                            ("Preparing page 20 of 24 · 61% smaller", 0.68),
                            ("Preparing page 24 of 24 · 62% smaller", 0.80),
                            ("Building the comic · packing page 24 of 24", 0.90),
                            ("Building the comic · streaming KFX to disk", 0.97),
                        ]
                    } else {
                        vec![
                            ("Scanning original files…", 0.03),
                            ("Opening EPUB archive", 0.10),
                            ("Reading EPUB metadata and table of contents", 0.18),
                            ("Converting chapter 1 of 12", 0.30),
                            ("Converting chapter 5 of 12", 0.48),
                            ("Converting chapter 9 of 12", 0.66),
                            ("Converting chapter 12 of 12", 0.80),
                            ("Assembling reflowable KFX (13 sections)", 0.90),
                            ("Streaming KFX file to disk", 0.97),
                        ]
                    };

                    for (msg, frac) in steps {
                        emit(
                            &events,
                            Event::Progress {
                                id: id.clone(),
                                stage: Stage::Converting,
                                message: msg.into(),
                                progress: frac * conv_scale,
                            },
                        );
                        if sleep_or_shutdown(
                            130,
                            &requests,
                            &mut backlog,
                            &mut detected,
                            &mut connected,
                            &events,
                        ) {
                            cancelled = true;
                            break;
                        }
                    }
                    if cancelled {
                        break;
                    }

                    let _ = fs::write(&output, b"FAKE_KFX_OUTPUT");
                    let _ = fs::write(&meta_path, &meta_key);
                }

                emit(
                    &events,
                    Event::Converted {
                        id: id.clone(),
                        output,
                        bytes: fake_bytes,
                        cover: None,
                    },
                );

                if !copy {
                    emit(&events, Event::Finished { id, copied: false });
                    continue;
                }

                let copy_start = if cached { 0.03f32 } else { 0.72f32 };

                if !detected {
                    emit(
                        &events,
                        Event::Error {
                            id: Some(id),
                            message: "Connect your Kindle with a USB data cable, then try again."
                                .into(),
                        },
                    );
                    continue;
                }

                if !connected {
                    emit(
                        &events,
                        Event::Progress {
                            id: id.clone(),
                            stage: Stage::Copying,
                            message: "Connecting to Kindle over USB…".into(),
                            progress: copy_start,
                        },
                    );
                    if sleep_or_shutdown(
                        200,
                        &requests,
                        &mut backlog,
                        &mut detected,
                        &mut connected,
                        &events,
                    ) {
                        break;
                    }
                    if !detected {
                        emit(
                            &events,
                            Event::Error {
                                id: Some(id),
                                message: "Kindle was unplugged while connecting.".into(),
                            },
                        );
                        continue;
                    }
                    connected = true;
                    emit(
                        &events,
                        Event::Device {
                            detected: true,
                            connected: true,
                            name: FAKE_DEVICE_NAME.into(),
                            released: false,
                            free_bytes: Some(11_400_000_000),
                            total_bytes: Some(14_500_000_000),
                        },
                    );
                }

                let total_mb = fake_bytes as f64 / 1_048_576.0;
                let mut unplugged_mid_copy = false;
                for step in 1..=8 {
                    if !detected {
                        unplugged_mid_copy = true;
                        break;
                    }
                    let frac = step as f32 / 8.0;
                    let done_mb = total_mb * frac as f64;
                    let speed = 26.4 + (step % 3) as f64 * 1.3;
                    emit(
                        &events,
                        Event::Progress {
                            id: id.clone(),
                            stage: Stage::Copying,
                            message: format!(
                                "Copying to Kindle · {done_mb:.1} / {total_mb:.1} MB ({speed:.1} MB/s)"
                            ),
                            progress: copy_start + (1.0 - copy_start) * frac,
                        },
                    );
                    if sleep_or_shutdown(
                        125,
                        &requests,
                        &mut backlog,
                        &mut detected,
                        &mut connected,
                        &events,
                    ) {
                        cancelled = true;
                        break;
                    }
                }
                if cancelled {
                    break;
                }
                if unplugged_mid_copy || !detected {
                    connected = false;
                    emit(
                        &events,
                        Event::Error {
                            id: Some(id),
                            message: "Kindle was unplugged during transfer.".into(),
                        },
                    );
                    continue;
                }

                emit(&events, Event::Finished { id, copied: true });
            }
        }
    }

    emit(&events, Event::Closed);
}
