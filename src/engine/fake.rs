use crate::{
    engine::{
        ErrorScope, Event, Request, Stage,
        books::{
            ConvertJob, InspectedSource, apply_custom_cover_bytes, export_book_bundle,
            inspect_source,
        },
        clippings::{BookClippings, ClippingEntry, ClippingKind, export_clippings_to_dir},
        device::RemoteBookEntry,
        doc_formats::xml_escape,
        images::{encode_opaque_jpeg_rgb, is_comic_source, save_cover_thumbnail_from_bytes},
        metadata::{
            CoverCandidate, MetadataCandidate, MetadataSearchQuery, clean_search_title,
            compute_author_sort, compute_sort_title, normalize_asin, normalize_isbn,
            parse_filename_metadata, write_metadata_sidecar,
        },
        preview::{extract_comic_page_as_cover_jpeg, render_comic_page_preview},
        sdr_backup::{SdrBackupSummary, list_sdr_backups},
        splitter::{SplitMode, split_comic_into_cbz_volumes},
        typography::{LiveBookExcerpt, TocEntry, inspect_epub_toc_and_excerpt},
        vocab::{VocabEntry, export_vocab_bundle_to_dir},
    },
    model::{Book, BookOverrides, Status},
    settings::{KindleModel, Settings},
};
use async_channel::Sender;
use chrono::Utc;
use image::{Rgb, RgbImage};
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::Write as _,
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

fn build_fake_cover_rgb(palette_idx: usize) -> RgbImage {
    let (top, bot, accent) = PALETTES[palette_idx % PALETTES.len()];
    let (w, h) = (220u32, 330u32);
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
    for y in 36..70 {
        for x in 20..(w - 20) {
            img.put_pixel(x, y, Rgb(accent));
        }
    }
    let (cx, cy) = (w as i32 / 2, 180i32);
    for y in 115..245 {
        for x in 45..(w - 45) {
            let d = (x as i32 - cx).abs() + (y as i32 - cy).abs();
            if d < 36 {
                img.put_pixel(x, y, Rgb([255, 255, 255]));
            } else if d < 54 {
                img.put_pixel(x, y, Rgb(accent));
            }
        }
    }
    for y in 274..294 {
        for x in 20..(w - 20) {
            img.put_pixel(x, y, Rgb([255, 255, 255]));
        }
    }
    img
}

fn generate_fake_cover_jpeg(palette_idx: usize) -> Option<Vec<u8>> {
    encode_opaque_jpeg_rgb(&build_fake_cover_rgb(palette_idx), 88).ok()
}

fn generate_fake_cover(dest: &Path, palette_idx: usize) -> Option<PathBuf> {
    let jpeg = generate_fake_cover_jpeg(palette_idx)?;
    save_cover_thumbnail_from_bytes(&jpeg, dest).ok()?;
    Some(dest.to_path_buf())
}

fn fake_meta_key(job: &ConvertJob) -> String {
    serde_json::to_string(job).unwrap_or_default()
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
    let c5 = generate_fake_cover(&covers_dir.join("ddia-pdf.jpg"), 1);

    let ready_id = Uuid::new_v4().to_string();
    let ready_dir = root.join("books").join(&ready_id);
    let ready_out = ready_dir.join("book.kfx");
    let _ = fs::create_dir_all(&ready_dir);
    let _ = fs::write(&ready_out, b"FAKE_KFX_READY");

    let done_id = Uuid::new_v4().to_string();
    let done_dir = root.join("books").join(&done_id);
    let done_out = done_dir.join("book.kfx");
    let _ = fs::create_dir_all(&done_dir);
    let _ = fs::write(&done_out, b"FAKE_KFX_DONE");

    let books = vec![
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
            description: "Sample cyberpunk manga volume set in a rebuilt futuristic metropolis, showcasing high-contrast panels and right-to-left page flow.".into(),
            publisher: "Kodansha Comics".into(),
            pub_date: "1984".into(),
            language: "en".into(),
            tags: vec![
                "Manga".into(),
                "Cyberpunk".into(),
                "Science Fiction".into(),
                "Seinen".into(),
            ],
            sort_title: "Akira Vol. 1".into(),
            author_sort: "Otomo, Katsuhiro".into(),
            direction: "rtl".into(),
            compress: true,
            panel_mode: None,
            typography_preset_id: None,
            overrides: BookOverrides::default(),
            trim_leading_pages: 0,
            trim_trailing_pages: 0,
            pdf_detected_comic: false,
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
            cached_source_ext: None,
            device_origin_path: None,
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
            description: "Sample desert-world science fiction epic exploring ecology, interstellar trade, and dynastic strategy across harsh arid dunes.".into(),
            publisher: "Ace Books".into(),
            pub_date: "1965".into(),
            language: "en".into(),
            tags: vec![
                "Science Fiction".into(),
                "Classic".into(),
                "Space Opera".into(),
            ],
            sort_title: "Dune".into(),
            author_sort: "Herbert, Frank".into(),
            direction: "ltr".into(),
            compress: true,
            panel_mode: None,
            typography_preset_id: None,
            overrides: BookOverrides::default(),
            trim_leading_pages: 0,
            trim_trailing_pages: 0,
            pdf_detected_comic: false,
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
            cached_source_ext: None,
            device_origin_path: None,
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
            description: "Sample supernatural light novel blending sharp wordplay, urban folklore, and character-driven mystery chapters.".into(),
            publisher: "Vertical".into(),
            pub_date: "2016-12-20".into(),
            language: "en".into(),
            tags: vec![
                "Light Novel".into(),
                "Supernatural".into(),
                "Mystery".into(),
            ],
            sort_title: "Bakemonogatari Vol. 1".into(),
            author_sort: "Isin, Nisio".into(),
            direction: "ltr".into(),
            compress: true,
            panel_mode: None,
            typography_preset_id: None,
            overrides: BookOverrides::default(),
            trim_leading_pages: 0,
            trim_trailing_pages: 0,
            pdf_detected_comic: false,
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
            cached_source_ext: None,
            device_origin_path: None,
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
            description: "Sample protected AZW3 item demonstrating DRM detection and retry messaging in Fake UI mode.".into(),
            publisher: "Test Publisher".into(),
            pub_date: "2024".into(),
            language: "en".into(),
            tags: vec!["Sample".into()],
            sort_title: "DRM Sample Book".into(),
            author_sort: "Publisher, Test".into(),
            direction: "ltr".into(),
            compress: true,
            panel_mode: None,
            typography_preset_id: None,
            overrides: BookOverrides::default(),
            trim_leading_pages: 0,
            trim_trailing_pages: 0,
            pdf_detected_comic: false,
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
            cached_source_ext: None,
            device_origin_path: None,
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
            description: "Sample hard science fiction survival story aboard an interstellar research vessel racing to solve a solar anomaly.".into(),
            publisher: "Ballantine Books".into(),
            pub_date: "2021-05-04".into(),
            language: "en".into(),
            tags: vec![
                "Science Fiction".into(),
                "Hard Sci-Fi".into(),
                "First Contact".into(),
            ],
            sort_title: "Project Hail Mary".into(),
            author_sort: "Weir, Andy".into(),
            direction: "ltr".into(),
            compress: true,
            panel_mode: None,
            typography_preset_id: None,
            overrides: BookOverrides::default(),
            trim_leading_pages: 0,
            trim_trailing_pages: 0,
            pdf_detected_comic: false,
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
            cached_source_ext: None,
            device_origin_path: None,
        },
        Book {
            id: Uuid::new_v4().to_string(),
            source: make_src("Designing Data-Intensive Applications.pdf", false),
            kind: "book".into(),
            title: "Designing Data-Intensive Applications".into(),
            author: "Martin Kleppmann".into(),
            series: String::new(),
            series_index: String::new(),
            isbn: "9781449373320".into(),
            asin: String::new(),
            description: "Sample technical PDF demonstrating per-book Print Replica vs. Reflowable PDF conversion mode.".into(),
            publisher: "O'Reilly Media".into(),
            pub_date: "2017-03-16".into(),
            language: "en".into(),
            tags: vec![
                "Distributed Systems".into(),
                "Databases".into(),
                "Engineering".into(),
            ],
            sort_title: "Designing Data-Intensive Applications".into(),
            author_sort: "Kleppmann, Martin".into(),
            direction: "ltr".into(),
            compress: true,
            panel_mode: None,
            typography_preset_id: None,
            overrides: BookOverrides::default(),
            trim_leading_pages: 0,
            trim_trailing_pages: 0,
            pdf_detected_comic: false,
            pages: 0,
            source_bytes: 18_454_937,
            output_bytes: 0,
            output: None,
            cover: c5,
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
            cached_source_ext: Some("pdf".into()),
            device_origin_path: None,
        },
    ];

    let default_settings = Settings::default();
    let _ = fs::write(
        ready_dir.join(".fake-meta"),
        fake_meta_key(&books[2].to_convert_job_for_model(&default_settings, None)),
    );
    let _ = fs::write(
        done_dir.join(".fake-meta"),
        fake_meta_key(&books[4].to_convert_job_for_model(&default_settings, None)),
    );

    books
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
    let name = if !is_dir && let Some((stem, ext)) = base.rsplit_once('.') {
        format!("{stem}{suffix}.{ext}")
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
    } else if lower.contains("nausicaa") {
        (Some("9781421550640"), Some("B00AK78D56"))
    } else if lower.contains("batman") {
        (Some("9781401207526"), Some("B0064W652A"))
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

fn fake_inspect_source(source: &Path, folder: &Path, cover_seq: &mut usize) -> InspectedSource {
    let raw_title = source
        .file_stem()
        .or_else(|| source.file_name())
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let lower = raw_title.to_ascii_lowercase();
    let is_pdf = source
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
    let pdf_detected_comic =
        is_pdf && (lower.contains("comic") || lower.contains("manga") || lower.contains("humble"));
    let is_comic = is_comic_source(source) || pdf_detected_comic;
    let cover_path = folder.join("cover-thumb.jpg");
    let cover = generate_fake_cover(&cover_path, *cover_seq)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    *cover_seq += 1;

    let is_ltr_comic = lower.contains("western")
        || lower.contains("dc comics")
        || lower.contains("manhwa")
        || lower.contains("saga")
        || lower.contains("batman")
        || lower.contains("humble")
        || (pdf_detected_comic && !lower.contains("manga"));
    let direction = if is_comic && !is_ltr_comic {
        "rtl"
    } else {
        "ltr"
    };

    let parsed = parse_filename_metadata(&raw_title);
    let (title, author, series, series_index, description, publisher, pub_date, language, tags) =
        if lower.contains("akira") {
            (
                raw_title.clone(),
                "Katsuhiro Otomo".to_owned(),
                "Akira".to_owned(),
                if parsed.series_index.is_empty() {
                    "1".to_owned()
                } else {
                    parsed.series_index
                },
                "Sample cyberpunk manga volume set in a rebuilt futuristic metropolis with dense architectural inkwork.".to_owned(),
                "Kodansha Comics".to_owned(),
                "1984".to_owned(),
                "en".to_owned(),
                vec!["Manga".into(), "Cyberpunk".into(), "Science Fiction".into()],
            )
        } else if lower.contains("dune") {
            (
                raw_title.clone(),
                "Frank Herbert".to_owned(),
                "Dune Chronicles".to_owned(),
                if parsed.series_index.is_empty() {
                    "1".to_owned()
                } else {
                    parsed.series_index
                },
                "Sample desert-world science fiction classic examining arid ecology, diplomacy, and planetary stewardship.".to_owned(),
                "Ace Books".to_owned(),
                "1965".to_owned(),
                "en".to_owned(),
                vec!["Science Fiction".into(), "Classic".into(), "Space Opera".into()],
            )
        } else if lower.contains("bakemonogatari") {
            (
                raw_title.clone(),
                "Nisio Isin".to_owned(),
                "Monogatari".to_owned(),
                if parsed.series_index.is_empty() {
                    "1".to_owned()
                } else {
                    parsed.series_index
                },
                "Sample supernatural light novel featuring sharp dialogue and folklore-inspired mysteries.".to_owned(),
                "Vertical".to_owned(),
                "2016-12-20".to_owned(),
                "en".to_owned(),
                vec!["Light Novel".into(), "Supernatural".into(), "Mystery".into()],
            )
        } else if lower.contains("chainsaw man") {
            (
                raw_title.clone(),
                "Tatsuki Fujimoto".to_owned(),
                "Chainsaw Man".to_owned(),
                if parsed.series_index.is_empty() {
                    "1".to_owned()
                } else {
                    parsed.series_index
                },
                "Sample dark-action shonen manga featuring kinetic ink brushwork and fast-paced supernatural battles.".to_owned(),
                "VIZ Media".to_owned(),
                "2020-10-06".to_owned(),
                "en".to_owned(),
                vec!["Manga".into(), "Action".into(), "Dark Fantasy".into()],
            )
        } else if lower.contains("saga") {
            (
                raw_title.clone(),
                "Brian K. Vaughan; Fiona Staples".to_owned(),
                "Saga".to_owned(),
                if parsed.series_index.is_empty() {
                    "1".to_owned()
                } else {
                    parsed.series_index
                },
                "Sample full-color space-fantasy graphic novel formatted in left-to-right western comic layout.".to_owned(),
                "Image Comics".to_owned(),
                "2012-10-10".to_owned(),
                "en".to_owned(),
                vec!["Graphic Novel".into(), "Science Fiction".into(), "Fantasy".into()],
            )
        } else if lower.contains("three-body") {
            (
                "The Three-Body Problem".to_owned(),
                "Cixin Liu".to_owned(),
                "Remembrance of Earth's Past".to_owned(),
                "1".to_owned(),
                "Sample hard science fiction novel spanning orbital mechanics, astrophysics, and interstellar contact.".to_owned(),
                "Tor Books".to_owned(),
                "2014-11-11".to_owned(),
                "en".to_owned(),
                vec!["Science Fiction".into(), "Hard Sci-Fi".into(), "First Contact".into()],
            )
        } else if lower.contains("nausicaa") {
            (
                raw_title.clone(),
                "Hayao Miyazaki".to_owned(),
                "Nausicaä of the Valley of the Wind".to_owned(),
                if parsed.series_index.is_empty() {
                    "1".to_owned()
                } else {
                    parsed.series_index
                },
                "Sample hand-inked ecological fantasy manga exploring ancient forests, gliders, and fragile frontier kingdoms.".to_owned(),
                "VIZ Media".to_owned(),
                "1984".to_owned(),
                "en".to_owned(),
                vec!["Manga".into(), "Fantasy".into(), "Adventure".into()],
            )
        } else if lower.contains("batman") {
            (
                "Batman: Year One".to_owned(),
                "Frank Miller; David Mazzucchelli".to_owned(),
                "Batman".to_owned(),
                "1".to_owned(),
                "Sample noir graphic novel with stark shadow work and grounded urban detective storytelling.".to_owned(),
                "DC Comics".to_owned(),
                "1987".to_owned(),
                "en".to_owned(),
                vec!["Comics".into(), "Noir".into(), "Mystery".into()],
            )
        } else if lower.contains("piranesi") {
            (
                raw_title.clone(),
                "Susanna Clarke".to_owned(),
                String::new(),
                String::new(),
                "Sample atmospheric fantasy novel chronicling tide-swept marble halls, statues, and quiet journal entries.".to_owned(),
                "Bloomsbury Publishing".to_owned(),
                "2020-09-15".to_owned(),
                "en".to_owned(),
                vec!["Fantasy".into(), "Mystery".into(), "Literary Fiction".into()],
            )
        } else if lower.contains("left hand of darkness") {
            (
                raw_title.clone(),
                "Ursula K. Le Guin".to_owned(),
                "Hainish Cycle".to_owned(),
                "4".to_owned(),
                "Sample anthropological science fiction novel set on an ice-bound planet during an envoy's winter crossing.".to_owned(),
                "Ace Books".to_owned(),
                "1969".to_owned(),
                "en".to_owned(),
                vec!["Science Fiction".into(), "Classic".into()],
            )
        } else if lower.contains("data-intensive") {
            (
                raw_title.clone(),
                "Martin Kleppmann".to_owned(),
                String::new(),
                String::new(),
                "Sample technical handbook covering replication, partitioning, consensus, and reliable storage engines.".to_owned(),
                "O'Reilly Media".to_owned(),
                "2017-03-16".to_owned(),
                "en".to_owned(),
                vec!["Technical".into(), "Distributed Systems".into(), "Databases".into()],
            )
        } else {
            let clean_title = if parsed.title.is_empty() {
                raw_title
            } else {
                parsed.title
            };
            let fallback_author = if !parsed.author.is_empty() {
                parsed.author
            } else if is_comic {
                if is_ltr_comic {
                    "Sample Writer".to_owned()
                } else {
                    "Sample Mangaka".to_owned()
                }
            } else {
                "Sample Author".to_owned()
            };
            let fallback_desc = if is_comic {
                "Sample comic volume prepared in Fake UI mode for testing page layout, panel detection, and metadata editing.".to_owned()
            } else {
                "Sample reflowable e-book prepared in Fake UI mode for testing typography presets, metadata, and Kindle transfer.".to_owned()
            };
            let fallback_tags = if is_comic {
                vec!["Comic".into(), "Illustrated".into()]
            } else {
                vec!["Fiction".into(), "Sample".into()]
            };
            (
                clean_title,
                fallback_author,
                parsed.series,
                parsed.series_index,
                fallback_desc,
                "Kindle Thing Sample Press".to_owned(),
                if parsed.year.is_empty() {
                    "2024".to_owned()
                } else {
                    parsed.year
                },
                "en".to_owned(),
                fallback_tags,
            )
        };

    let sort_title = compute_sort_title(&title);
    let author_sort = compute_author_sort(&author);

    InspectedSource {
        kind: if is_comic {
            "comic".into()
        } else {
            "book".into()
        },
        title,
        author,
        series,
        series_index,
        isbn: String::new(),
        asin: String::new(),
        description,
        publisher,
        pub_date,
        language,
        tags,
        sort_title,
        author_sort,
        direction: direction.into(),
        pages: if is_comic { 196 } else { 0 },
        source_bytes: if is_comic { 128_450_560 } else { 3_460_300 },
        cover,
        custom_cover: None,
        pdf_detected_comic,
    }
}

fn fake_metadata_candidates(query: &MetadataSearchQuery) -> Vec<MetadataCandidate> {
    let cleaned = clean_search_title(&query.title);
    let parsed = parse_filename_metadata(&cleaned);
    let display_title = if !cleaned.is_empty() {
        cleaned
    } else if !query.isbn.trim().is_empty() {
        format!("Catalog Edition ({})", query.isbn.trim())
    } else {
        "Untitled Sample Book".to_owned()
    };
    let primary_author = if !query.author.trim().is_empty() {
        query.author.trim().to_owned()
    } else if !parsed.author.is_empty() {
        parsed.author.clone()
    } else if query.is_comic {
        "Katsuhiro Otomo".to_owned()
    } else {
        "Frank Herbert".to_owned()
    };
    let series_name = if !parsed.series.is_empty() {
        parsed.series.clone()
    } else if query.is_comic {
        display_title.clone()
    } else {
        String::new()
    };
    let series_idx = if !parsed.series_index.is_empty() {
        parsed.series_index.clone()
    } else if !series_name.is_empty() {
        "1".to_owned()
    } else {
        String::new()
    };

    let (looked_isbn, looked_asin) = fake_lookup_ids(&display_title, &query.isbn, "");
    let base_isbn = normalize_isbn(&query.isbn)
        .or(looked_isbn)
        .unwrap_or_else(|| "9780441172719".to_owned());
    let base_asin = looked_asin.unwrap_or_else(|| "B00B7NPRY8".to_owned());
    let slug = sanitize_url_slug(&display_title);

    let sort_title = compute_sort_title(&display_title);
    let author_sort = compute_author_sort(&primary_author);

    if query.is_comic {
        vec![
            MetadataCandidate {
                source: "AniList".into(),
                title: display_title.clone(),
                author: primary_author.clone(),
                series: series_name.clone(),
                series_index: series_idx.clone(),
                description: format!(
                    "Annotated catalog summary for {display_title}, detailing serialization history, art style, and volume structure."
                ),
                publisher: "Kodansha Comics".into(),
                pub_date: if parsed.year.is_empty() {
                    "2020-04-15".into()
                } else {
                    parsed.year.clone()
                },
                language: "ja".into(),
                tags: vec![
                    "Manga".into(),
                    "Action".into(),
                    "Science Fiction".into(),
                    "Seinen".into(),
                ],
                isbn: base_isbn.clone(),
                asin: base_asin.clone(),
                sort_title: sort_title.clone(),
                author_sort: author_sort.clone(),
                edition_note: "Manga · Completed".into(),
                cover_url: Some(format!(
                    "https://s4.anilist.co/file/anilistcdn/media/manga/cover/large/{slug}.jpg"
                )),
                score: 96,
            },
            MetadataCandidate {
                source: "MangaDex".into(),
                title: format!("{display_title} (Digital Tankōbon)"),
                author: primary_author.clone(),
                series: series_name.clone(),
                series_index: series_idx.clone(),
                description: format!(
                    "High-resolution digital tankōbon metadata record for {display_title} with genre classifications and original publication year."
                ),
                publisher: "VIZ Media".into(),
                pub_date: "2021".into(),
                language: "en".into(),
                tags: vec!["Manga".into(), "Adventure".into(), "Drama".into()],
                isbn: String::new(),
                asin: String::new(),
                sort_title: compute_sort_title(&format!("{display_title} (Digital Tankōbon)")),
                author_sort: author_sort.clone(),
                edition_note: "Ongoing · Official English".into(),
                cover_url: Some(format!(
                    "https://uploads.mangadex.org/covers/{slug}/volume-1.512.jpg"
                )),
                score: 89,
            },
            MetadataCandidate {
                source: "Open Library".into(),
                title: format!("{display_title}: Collector's Edition"),
                author: primary_author,
                series: series_name,
                series_index: series_idx,
                description: format!(
                    "Omnibus and hardcover bibliographic record for {display_title}, including ISBN and Kindle digital identifiers."
                ),
                publisher: "Vertical Comics".into(),
                pub_date: "2022".into(),
                language: "en".into(),
                tags: vec!["Graphic Novels".into(), "Comics".into()],
                isbn: base_isbn,
                asin: base_asin,
                sort_title,
                author_sort,
                edition_note: "14 editions".into(),
                cover_url: Some(format!(
                    "https://covers.openlibrary.org/b/id/{}-L.jpg",
                    10_521_200 + (slug.len() % 70)
                )),
                score: 82,
            },
        ]
    } else {
        vec![
            MetadataCandidate {
                source: "Open Library".into(),
                title: display_title.clone(),
                author: primary_author.clone(),
                series: series_name.clone(),
                series_index: series_idx.clone(),
                description: format!(
                    "Authoritative bibliographic record for {display_title} by {primary_author}, matched with ISBN-13 and Kindle Store ASIN."
                ),
                publisher: "Ace Books".into(),
                pub_date: if parsed.year.is_empty() {
                    "2019".into()
                } else {
                    parsed.year.clone()
                },
                language: "en".into(),
                tags: vec!["Science Fiction".into(), "Classic".into(), "Fiction".into()],
                isbn: base_isbn.clone(),
                asin: base_asin.clone(),
                sort_title: sort_title.clone(),
                author_sort: author_sort.clone(),
                edition_note: "Kindle eBook · 28 editions".into(),
                cover_url: Some(format!(
                    "https://covers.openlibrary.org/b/isbn/{base_isbn}-L.jpg?default=false"
                )),
                score: 97,
            },
            MetadataCandidate {
                source: "Google Books".into(),
                title: format!("{display_title} (Deluxe Edition)"),
                author: primary_author.clone(),
                series: series_name.clone(),
                series_index: series_idx.clone(),
                description: format!(
                    "Expanded publisher synopsis for {display_title}, covering major story arcs, edition notes, and editorial reviews."
                ),
                publisher: "Ballantine Books".into(),
                pub_date: "2021-05-04".into(),
                language: "en".into(),
                tags: vec!["Fiction".into(), "Speculative".into(), "Bestseller".into()],
                isbn: base_isbn.clone(),
                asin: String::new(),
                sort_title: compute_sort_title(&format!("{display_title} (Deluxe Edition)")),
                author_sort: author_sort.clone(),
                edition_note: "496 pp.".into(),
                cover_url: Some(format!(
                    "https://books.google.com/books/content?id={slug}&printsec=frontcover&img=1&zoom=2"
                )),
                score: 90,
            },
            MetadataCandidate {
                source: "Open Library".into(),
                title: format!("{display_title}: Annotated Trade Paperback"),
                author: primary_author,
                series: series_name,
                series_index: series_idx,
                description: format!(
                    "Annotated trade edition of {display_title} featuring appendix notes, glossary, and updated typesetting."
                ),
                publisher: "Tor Books".into(),
                pub_date: "2023".into(),
                language: "en".into(),
                tags: vec!["Literature".into(), "Annotated".into()],
                isbn: base_isbn,
                asin: base_asin,
                sort_title,
                author_sort,
                edition_note: "Trade Paperback · 9 editions".into(),
                cover_url: Some(format!(
                    "https://covers.openlibrary.org/b/id/{}-L.jpg",
                    12_400_100 + (slug.len() % 90)
                )),
                score: 83,
            },
        ]
    }
}

fn fake_cover_candidates(title: &str, isbn: &str, is_comic: bool) -> Vec<CoverCandidate> {
    let display_title = {
        let clean = clean_search_title(title);
        if clean.is_empty() {
            "Sample Book".to_owned()
        } else {
            clean
        }
    };
    let slug = sanitize_url_slug(&display_title);
    let clean_isbn = normalize_isbn(isbn).unwrap_or_else(|| "9780441172719".to_owned());

    if is_comic {
        vec![
            CoverCandidate {
                source: "AniList".into(),
                url: format!(
                    "https://s4.anilist.co/file/anilistcdn/media/manga/cover/large/{slug}-1.jpg"
                ),
                label: format!("{display_title} — Japanese Tankōbon Cover"),
            },
            CoverCandidate {
                source: "MangaDex".into(),
                url: format!("https://uploads.mangadex.org/covers/{slug}/vol1.512.jpg"),
                label: format!("{display_title} — Full-Art Volume Cover"),
            },
            CoverCandidate {
                source: "Open Library".into(),
                url: format!("https://covers.openlibrary.org/b/isbn/{clean_isbn}-L.jpg"),
                label: format!("{display_title} — Hardcover Collector's Edition"),
            },
        ]
    } else {
        vec![
            CoverCandidate {
                source: "Open Library".into(),
                url: format!("https://covers.openlibrary.org/b/isbn/{clean_isbn}-L.jpg"),
                label: format!("{display_title} — Hardcover First Edition"),
            },
            CoverCandidate {
                source: "Google Books".into(),
                url: format!(
                    "https://books.google.com/books/content?id={slug}&printsec=frontcover&img=1&zoom=2"
                ),
                label: format!("{display_title} — Trade Paperback Cover"),
            },
            CoverCandidate {
                source: "Open Library".into(),
                url: format!(
                    "https://covers.openlibrary.org/b/id/{}-L.jpg",
                    10_521_270 + (slug.len() % 50)
                ),
                label: format!("{display_title} — Kindle Digital Edition"),
            },
        ]
    }
}

fn fake_toc_and_excerpt(source: &Path) -> (Vec<TocEntry>, Option<LiveBookExcerpt>) {
    let stem = source
        .file_stem()
        .or_else(|| source.file_name())
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let book_title = if stem.trim().is_empty() {
        "Sample Reflowable Book".to_owned()
    } else {
        stem
    };
    let lower = book_title.to_ascii_lowercase();

    let (part_one, ch1, ch2, ch3, part_two, ch4, excerpt) = if lower.contains("dune") {
        (
            "Part I — The Desert World",
            "Chapter 1 — Departure from the Sea Keep",
            "Chapter 2 — Wind Traps and Basin Maps",
            "Chapter 3 — Crossing the Red Ridge",
            "Part II — Deep Sand",
            "Chapter 4 — Stillwater Outpost",
            LiveBookExcerpt {
                book_title: book_title.clone(),
                chapter_title: "Chapter 1 — Departure from the Sea Keep".into(),
                paragraphs: vec![
                    "Before dawn the harbour lanterns dimmed along the stone quay while cargo tenders hauled sealed crates of survey instruments toward the waiting transport.".into(),
                    "Every chart laid across the map table told the same arid story: vast ochre basins, shifting dune ridges, and settlements built where wind traps could coax moisture from night air.".into(),
                    "By midday the engines hummed steady beneath the deck plates, carrying the household toward an equatorial outpost where water was measured with greater care than gold.".into(),
                ],
                code_sample: Some(
                    "fn wind_trap_yield(humidity: f32, airflow_m3: f32) -> f32 {\n    (humidity * airflow_m3 * 0.42).max(0.0)\n}".into(),
                ),
            },
        )
    } else if lower.contains("bakemonogatari") {
        (
            "Part I — Dusk Stairwell",
            "Chapter 1 — Paperweights and Hallways",
            "Chapter 2 — The Empty Classroom",
            "Chapter 3 — Footsteps After Rain",
            "Part II — Midnight Shrine",
            "Chapter 4 — Lanterns on the Hill",
            LiveBookExcerpt {
                book_title: book_title.clone(),
                chapter_title: "Chapter 1 — Paperweights and Hallways".into(),
                paragraphs: vec![
                    "Late May sunlight slanted across the third-floor landing, turning drifting chalk dust into tiny sparks above the wooden banister.".into(),
                    "An ordinary walk home after cram school rarely asks for quick reflexes, yet one unexpected slip on the stairwell changed the entire rhythm of that week.".into(),
                    "Between dry banter and old folk tales scribbled in notebook margins, the quiet neighborhood began revealing corners nobody remembered mapping.".into(),
                ],
                code_sample: Some(
                    "struct OddityNote {\n    chapter: &'static str,\n    resolved: bool,\n}".into(),
                ),
            },
        )
    } else if lower.contains("hail mary") {
        (
            "Part I — Wake Sequence",
            "Chapter 1 — Telemetry Check",
            "Chapter 2 — Pendulum Gravity Test",
            "Chapter 3 — Starfield Triangulation",
            "Part II — Distant Beacon",
            "Chapter 4 — First Signal Exchange",
            LiveBookExcerpt {
                book_title: book_title.clone(),
                chapter_title: "Chapter 1 — Telemetry Check".into(),
                paragraphs: vec![
                    "Three soft chimes echoed through the white laboratory bay as overhead panels brightened from amber standby to crisp daylight.".into(),
                    "A quick drop of a wrench proved the cabin gravity was slightly stronger than expected, pointing straight toward a centrifuge spin rather than planetary surface pull.".into(),
                    "Outside the viewport, unfamiliar constellations rotated past a faint hull shadow while automated sensors logged spectral curves on every console.".into(),
                ],
                code_sample: Some(
                    "fn centripetal_g(radius_m: f64, omega_rad_s: f64) -> f64 {\n    (omega_rad_s * omega_rad_s * radius_m) / 9.80665\n}".into(),
                ),
            },
        )
    } else {
        (
            "Part I — Foundations",
            "Chapter 1 — Opening Measures",
            "Chapter 2 — Paper, Ink, and Rhythm",
            "Chapter 3 — Quiet Margins",
            "Part II — Horizons",
            "Chapter 4 — Notes on Craft",
            LiveBookExcerpt {
                book_title: book_title.clone(),
                chapter_title: "Chapter 1 — Opening Measures".into(),
                paragraphs: vec![
                    "Through the tall reading-room windows, clear afternoon light settled across freshly bound pages where balanced line height and generous margins invited steady focus.".into(),
                    "Subtle adjustments to indentation, paragraph rhythm, and character tracking transform dense manuscripts into calm, effortless e-ink layouts.".into(),
                    "When structured examples sit beside flowing prose, crisp monospace styling keeps every symbol aligned without disrupting the cadence of the chapter.".into(),
                ],
                code_sample: Some(
                    "fn page_line_step(em_px: f32, line_height: f32) -> f32 {\n    (em_px * line_height).clamp(12.0, 36.0)\n}".into(),
                ),
            },
        )
    };

    let toc = vec![
        TocEntry {
            title: "Prologue".into(),
            href: "text/prologue.xhtml".into(),
            depth: 0,
        },
        TocEntry {
            title: part_one.into(),
            href: "text/part01.xhtml".into(),
            depth: 0,
        },
        TocEntry {
            title: ch1.into(),
            href: "text/ch01.xhtml".into(),
            depth: 1,
        },
        TocEntry {
            title: ch2.into(),
            href: "text/ch02.xhtml".into(),
            depth: 1,
        },
        TocEntry {
            title: ch3.into(),
            href: "text/ch03.xhtml".into(),
            depth: 1,
        },
        TocEntry {
            title: part_two.into(),
            href: "text/part02.xhtml".into(),
            depth: 0,
        },
        TocEntry {
            title: ch4.into(),
            href: "text/ch04.xhtml".into(),
            depth: 1,
        },
        TocEntry {
            title: "Epilogue".into(),
            href: "text/epilogue.xhtml".into(),
            depth: 0,
        },
    ];

    (toc, Some(excerpt))
}

fn fake_sample_clippings() -> Vec<BookClippings> {
    vec![
        BookClippings {
            title: "Dune".into(),
            author: "Frank Herbert".into(),
            entries: vec![
                ClippingEntry {
                    book_title: "Dune".into(),
                    author: "Frank Herbert".into(),
                    kind: ClippingKind::Highlight,
                    page: Some("18".into()),
                    location: Some("240-246".into()),
                    location_start: Some(240),
                    added_on: Some("Monday, November 18, 2026 8:42:10 PM".into()),
                    body: "Calm focus outlasts panic when every variable in an unfamiliar terrain shifts at once.".into(),
                },
                ClippingEntry {
                    book_title: "Dune".into(),
                    author: "Frank Herbert".into(),
                    kind: ClippingKind::Note,
                    page: Some("18".into()),
                    location: Some("246".into()),
                    location_start: Some(246),
                    added_on: Some("Monday, November 18, 2026 8:43:02 PM".into()),
                    body: "Revisit this theme in Part II when desert survival discipline pays off.".into(),
                },
                ClippingEntry {
                    book_title: "Dune".into(),
                    author: "Frank Herbert".into(),
                    kind: ClippingKind::Highlight,
                    page: Some("114".into()),
                    location: Some("1620-1628".into()),
                    location_start: Some(1620),
                    added_on: Some("Wednesday, November 20, 2026 10:15:44 PM".into()),
                    body: "Long-term ecological design requires patience measured in generations rather than harvest seasons.".into(),
                },
            ],
        },
        BookClippings {
            title: "Project Hail Mary".into(),
            author: "Andy Weir".into(),
            entries: vec![
                ClippingEntry {
                    book_title: "Project Hail Mary".into(),
                    author: "Andy Weir".into(),
                    kind: ClippingKind::Highlight,
                    page: Some("42".into()),
                    location: Some("610-615".into()),
                    location_start: Some(610),
                    added_on: Some("Friday, November 22, 2026 7:19:05 AM".into()),
                    body: "When an instrument reading disagrees with intuition, check the calibration first and trust the repeatable measurement.".into(),
                },
                ClippingEntry {
                    book_title: "Project Hail Mary".into(),
                    author: "Andy Weir".into(),
                    kind: ClippingKind::Note,
                    page: Some("42".into()),
                    location: Some("615".into()),
                    location_start: Some(615),
                    added_on: Some("Friday, November 22, 2026 7:20:11 AM".into()),
                    body: "Great reminder for debugging experimental setups step by step.".into(),
                },
                ClippingEntry {
                    book_title: "Project Hail Mary".into(),
                    author: "Andy Weir".into(),
                    kind: ClippingKind::Highlight,
                    page: Some("208".into()),
                    location: Some("3140-3148".into()),
                    location_start: Some(3140),
                    added_on: Some("Sunday, November 24, 2026 9:04:30 PM".into()),
                    body: "Shared curiosity turns two completely different engineering traditions into a working partnership.".into(),
                },
            ],
        },
        BookClippings {
            title: "The Left Hand of Darkness".into(),
            author: "Ursula K. Le Guin".into(),
            entries: vec![
                ClippingEntry {
                    book_title: "The Left Hand of Darkness".into(),
                    author: "Ursula K. Le Guin".into(),
                    kind: ClippingKind::Highlight,
                    page: Some("67".into()),
                    location: Some("980-986".into()),
                    location_start: Some(980),
                    added_on: Some("Tuesday, December 1, 2026 11:02:18 PM".into()),
                    body: "Winter travel strips away every polite illusion until only endurance and mutual trust remain.".into(),
                },
                ClippingEntry {
                    book_title: "The Left Hand of Darkness".into(),
                    author: "Ursula K. Le Guin".into(),
                    kind: ClippingKind::Highlight,
                    page: Some("189".into()),
                    location: Some("2810-2816".into()),
                    location_start: Some(2810),
                    added_on: Some("Thursday, December 3, 2026 9:55:40 PM".into()),
                    body: "True diplomacy begins by listening closely to the questions a culture chooses not to ask.".into(),
                },
                ClippingEntry {
                    book_title: "The Left Hand of Darkness".into(),
                    author: "Ursula K. Le Guin".into(),
                    kind: ClippingKind::Bookmark,
                    page: Some("212".into()),
                    location: Some("3150".into()),
                    location_start: Some(3150),
                    added_on: Some("Thursday, December 3, 2026 10:12:00 PM".into()),
                    body: String::new(),
                },
            ],
        },
    ]
}

fn fake_sample_vocab() -> Vec<VocabEntry> {
    vec![
        VocabEntry {
            id: "en:prescience".into(),
            word: "prescience".into(),
            stem: "prescience".into(),
            lang: "en".into(),
            usage: "The council debated whether prescience clarifies duty or narrows every remaining choice.".into(),
            book_title: "Dune".into(),
            authors: "Frank Herbert".into(),
            timestamp_ms: 1_795_812_000_000,
            mastered: true,
        },
        VocabEntry {
            id: "en:inexorable".into(),
            word: "inexorable".into(),
            stem: "inexorable".into(),
            lang: "en".into(),
            usage: "An inexorable dry wind swept fine quartz dust across the outer landing field.".into(),
            book_title: "Dune".into(),
            authors: "Frank Herbert".into(),
            timestamp_ms: 1_795_725_600_000,
            mastered: false,
        },
        VocabEntry {
            id: "en:heliocentric".into(),
            word: "heliocentric".into(),
            stem: "heliocentric".into(),
            lang: "en".into(),
            usage: "The navigation computer recalculated their heliocentric transfer orbit after the thruster burn.".into(),
            book_title: "Project Hail Mary".into(),
            authors: "Andy Weir".into(),
            timestamp_ms: 1_795_639_200_000,
            mastered: true,
        },
        VocabEntry {
            id: "en:ephemeral".into(),
            word: "ephemeral".into(),
            stem: "ephemeral".into(),
            lang: "en".into(),
            usage: "The bright ice halo around the midday sun proved ephemeral as clouds gathered over the glacier.".into(),
            book_title: "The Left Hand of Darkness".into(),
            authors: "Ursula K. Le Guin".into(),
            timestamp_ms: 1_795_552_800_000,
            mastered: false,
        },
        VocabEntry {
            id: "en:equinox".into(),
            word: "equinox".into(),
            stem: "equinox".into(),
            lang: "en".into(),
            usage: "Caravans waited for the spring equinox before attempting the high mountain pass.".into(),
            book_title: "The Left Hand of Darkness".into(),
            authors: "Ursula K. Le Guin".into(),
            timestamp_ms: 1_795_466_400_000,
            mastered: true,
        },
        VocabEntry {
            id: "ja:怪異".into(),
            word: "怪異".into(),
            stem: "怪異".into(),
            lang: "ja".into(),
            usage: "放課後の静かな校舎で、説明のつかない怪異の噂がささやかれていた。".into(),
            book_title: "Bakemonogatari Vol. 1".into(),
            authors: "Nisio Isin".into(),
            timestamp_ms: 1_795_380_000_000,
            mastered: false,
        },
        VocabEntry {
            id: "ja:無常".into(),
            word: "無常".into(),
            stem: "無常".into(),
            lang: "ja".into(),
            usage: "夕暮れの坂道を歩きながら、移ろう季節の無常をふと感じた。".into(),
            book_title: "Bakemonogatari Vol. 1".into(),
            authors: "Nisio Isin".into(),
            timestamp_ms: 1_795_293_600_000,
            mastered: true,
        },
        VocabEntry {
            id: "ja:邂逅".into(),
            word: "邂逅".into(),
            stem: "邂逅".into(),
            lang: "ja".into(),
            usage: "古い街角での思いがけない邂逅が、長い物語の始まりとなった。".into(),
            book_title: "Akira Vol. 1".into(),
            authors: "Katsuhiro Otomo".into(),
            timestamp_ms: 1_795_207_200_000,
            mastered: false,
        },
    ]
}

fn seed_fake_device_books() -> Vec<RemoteBookEntry> {
    vec![
        RemoteBookEntry {
            handle: 101,
            filename: "Project Hail Mary-9a8b7c6d01234567.kfx".into(),
            size: 2_333_955,
            relative_path: "Project Hail Mary-9a8b7c6d01234567.kfx".into(),
            documents_path: "Kindle Thing/Project Hail Mary-9a8b7c6d01234567.kfx".into(),
            in_kindle_thing: true,
            title: "Project Hail Mary".into(),
            author: "Andy Weir".into(),
            tags: vec!["Sci-Fi".into()],
            format: "KFX".into(),
            asin: Some("B08FHBV4ZX".into()),
            cde_content_type: "EBOK".into(),
            hash_prefix: Some("9a8b7c6d01234567".into()),
            reading_progress_pct: Some(100),
            is_finished: true,
            has_opened: true,
            has_sdr: true,
            cover_jpeg: generate_fake_cover_jpeg(5),
            ..Default::default()
        },
        RemoteBookEntry {
            handle: 102,
            filename: "Akira Vol. 1-4f3e2d1c89abcdef.kfx".into(),
            size: 72_351_744,
            relative_path: "Katsuhiro Otomo/Akira/Akira Vol. 1-4f3e2d1c89abcdef.kfx".into(),
            documents_path: "Kindle Thing/Katsuhiro Otomo/Akira/Akira Vol. 1-4f3e2d1c89abcdef.kfx"
                .into(),
            in_kindle_thing: true,
            title: "Akira Vol. 1".into(),
            author: "Katsuhiro Otomo".into(),
            series: "Akira".into(),
            series_index: "1".into(),
            tags: vec!["Manga".into(), "Cyberpunk".into()],
            format: "KFX".into(),
            asin: None,
            cde_content_type: "PDOC".into(),
            hash_prefix: Some("4f3e2d1c89abcdef".into()),
            is_comic: true,
            direction: "rtl".into(),
            reading_progress_pct: Some(38),
            is_finished: false,
            has_opened: true,
            has_sdr: true,
            cover_jpeg: generate_fake_cover_jpeg(0),
            ..Default::default()
        },
        RemoteBookEntry {
            handle: 103,
            filename: "Dune-1a2b3c4d5e6f7081.kfx".into(),
            size: 4_128_768,
            relative_path: "Frank Herbert/Dune Chronicles/Dune-1a2b3c4d5e6f7081.kfx".into(),
            documents_path: "Kindle Thing/Frank Herbert/Dune Chronicles/Dune-1a2b3c4d5e6f7081.kfx"
                .into(),
            in_kindle_thing: true,
            title: "Dune".into(),
            author: "Frank Herbert".into(),
            series: "Dune Chronicles".into(),
            series_index: "1".into(),
            tags: vec!["Sci-Fi".into(), "Classic".into()],
            format: "KFX".into(),
            asin: Some("B00B7NPRY8".into()),
            cde_content_type: "EBOK".into(),
            hash_prefix: Some("1a2b3c4d5e6f7081".into()),
            reading_progress_pct: Some(64),
            is_finished: false,
            has_opened: true,
            has_sdr: true,
            cover_jpeg: generate_fake_cover_jpeg(4),
            ..Default::default()
        },
        RemoteBookEntry {
            handle: 104,
            filename: "The Left Hand of Darkness-778899aabbccddee.kfx".into(),
            size: 1_945_600,
            relative_path: "Ursula K. Le Guin/The Left Hand of Darkness-778899aabbccddee.kfx"
                .into(),
            documents_path:
                "Kindle Thing/Ursula K. Le Guin/The Left Hand of Darkness-778899aabbccddee.kfx"
                    .into(),
            in_kindle_thing: true,
            title: "The Left Hand of Darkness".into(),
            author: "Ursula K. Le Guin".into(),
            format: "KFX".into(),
            asin: Some("B00YBA7PGW".into()),
            cde_content_type: "EBOK".into(),
            hash_prefix: Some("778899aabbccddee".into()),
            reading_progress_pct: Some(100),
            is_finished: true,
            has_opened: true,
            has_sdr: true,
            cover_jpeg: generate_fake_cover_jpeg(1),
            ..Default::default()
        },
        RemoteBookEntry {
            handle: 105,
            filename: "Berserk Vol 01.kfx".into(),
            size: 84_920_320,
            relative_path: "Downloads/Berserk Vol 01.kfx".into(),
            documents_path: "Downloads/Berserk Vol 01.kfx".into(),
            in_kindle_thing: false,
            title: "Berserk Vol 01".into(),
            author: "Kentaro Miura".into(),
            format: "KFX".into(),
            cde_content_type: "PDOC".into(),
            is_comic: true,
            direction: "rtl".into(),
            cover_jpeg: generate_fake_cover_jpeg(2),
            ..Default::default()
        },
        RemoteBookEntry {
            handle: 106,
            filename: "Berserk Vol 02.kfx".into(),
            size: 86_120_448,
            relative_path: "Downloads/Berserk Vol 02.kfx".into(),
            documents_path: "Downloads/Berserk Vol 02.kfx".into(),
            in_kindle_thing: false,
            title: "Berserk Vol 02".into(),
            author: "Kentaro Miura".into(),
            format: "KFX".into(),
            cde_content_type: "PDOC".into(),
            is_comic: true,
            direction: "rtl".into(),
            cover_jpeg: generate_fake_cover_jpeg(3),
            ..Default::default()
        },
        RemoteBookEntry {
            handle: 107,
            filename: "Bakemonogatari Vol. 1.mobi".into(),
            size: 2_610_400,
            relative_path: "Downloads/Bakemonogatari Vol. 1.mobi".into(),
            documents_path: "Downloads/Bakemonogatari Vol. 1.mobi".into(),
            in_kindle_thing: false,
            title: "Bakemonogatari Vol. 1".into(),
            author: "Nisio Isin".into(),
            format: "MOBI".into(),
            asin: Some("B01N25I983".into()),
            reading_progress_pct: Some(22),
            has_opened: true,
            has_sdr: true,
            cover_jpeg: generate_fake_cover_jpeg(3),
            ..Default::default()
        },
    ]
}

fn sanitize_url_slug(raw: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = true;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_end_matches('-');
    if trimmed.is_empty() {
        "sample-book".into()
    } else {
        trimmed.chars().take(40).collect()
    }
}

fn sanitize_fake_filename_stem(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(|c| c == ' ' || c == '.');
    let limited: String = trimmed.chars().take(96).collect();
    let final_stem = limited.trim_matches(|c| c == ' ' || c == '.');
    if final_stem.is_empty() {
        "Book".into()
    } else {
        final_stem.to_owned()
    }
}

fn fake_hash_prefix(id: &str, title: &str) -> String {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x9e37_79b9_7f4a_7c15;
    for b in id.bytes().chain(title.bytes()) {
        h1 = (h1 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        h2 = h2.rotate_left(7) ^ u64::from(b).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    format!("{:08x}{:08x}", h1 as u32, h2 as u32)
}

fn create_fake_split_volumes(
    dest_dir: &Path,
    base_name: &str,
    mode: SplitMode,
    trim_leading: usize,
    trim_trailing: usize,
    cover_seq: &mut usize,
) -> anyhow::Result<(Vec<PathBuf>, Vec<usize>)> {
    fs::create_dir_all(dest_dir)?;
    let total_pages = 360usize
        .saturating_sub(trim_leading.saturating_add(trim_trailing))
        .max(24);
    let parts = match mode {
        SplitMode::Parts(n) => n.clamp(2, 6),
        SplitMode::MaxPages(per) => total_pages.div_ceil(per.max(1)).clamp(2, 6),
        SplitMode::MaxSizeMb(mb) => (192u64.div_ceil(mb.max(1)) as usize).clamp(2, 5),
    };
    let clean_base = sanitize_fake_filename_stem(base_name);
    let escaped_base = xml_escape(&clean_base);
    let base_count = total_pages / parts;
    let rem = total_pages % parts;

    let mut output_paths = Vec::with_capacity(parts);
    let mut part_page_counts = Vec::with_capacity(parts);
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);

    for idx in 0..parts {
        let part_num = idx + 1;
        let pages_in_part = base_count + usize::from(idx < rem);
        let part_path = dest_dir.join(format!("{clean_base} - Part {part_num:02}.cbz"));
        let file = File::create(&part_path)?;
        let mut zip = zip::ZipWriter::new(file);
        if let Some(jpeg) = generate_fake_cover_jpeg(*cover_seq) {
            zip.start_file("0001.jpg", stored)?;
            zip.write_all(&jpeg)?;
        }
        *cover_seq += 1;
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<ComicInfo><Title>{escaped_base} - Part {part_num:02}</Title><Number>{part_num}</Number><Count>{parts}</Count></ComicInfo>\n"
        );
        zip.start_file("ComicInfo.xml", stored)?;
        zip.write_all(xml.as_bytes())?;
        zip.finish()?;

        output_paths.push(part_path);
        part_page_counts.push(pages_in_part);
    }

    Ok((output_paths, part_page_counts))
}

fn create_fake_sdr_backup(
    root: &Path,
    device_books: &[RemoteBookEntry],
) -> anyhow::Result<(SdrBackupSummary, Vec<SdrBackupSummary>)> {
    let backups_root = root.join("sdr-backups");
    let now = Utc::now();
    let created_at = now.to_rfc3339();
    let suffix = &Uuid::new_v4().simple().to_string()[..6];
    let id = format!("sdr-{}-{suffix}", now.format("%Y%m%d-%H%M%S"));
    let backup_dir = backups_root.join(&id);
    let files_dir = backup_dir.join("files");
    fs::create_dir_all(&files_dir)?;

    let mut book_count = 0usize;
    let mut file_count = 0usize;
    let mut total_bytes = 0u64;

    for book in device_books {
        let rel = if book.relative_path.is_empty() {
            &book.filename
        } else {
            &book.relative_path
        };
        let stem = Path::new(rel)
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("book");
        let parent_rel = Path::new(rel).parent().unwrap_or_else(|| Path::new(""));
        let sdr_dir = files_dir.join(parent_rel).join(format!("{stem}.sdr"));
        fs::create_dir_all(&sdr_dir)?;

        let payload = serde_json::json!({
            "title": book.title,
            "asin": book.asin.as_deref().unwrap_or(""),
            "progress": 0.42,
        })
        .to_string();
        let yjr_path = sdr_dir.join(format!("{stem}.kfx-yjr"));
        fs::write(&yjr_path, payload.as_bytes())?;
        book_count += 1;
        file_count += 1;
        total_bytes = total_bytes.saturating_add(payload.len() as u64);
    }

    let summary = SdrBackupSummary {
        id,
        created_at,
        device_name: FAKE_DEVICE_NAME.into(),
        book_count,
        file_count,
        total_bytes,
        path: backup_dir.clone(),
    };
    fs::write(
        backup_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&summary)?,
    )?;

    let all_backups = list_sdr_backups(&backups_root);
    Ok((summary, all_backups))
}

fn is_fake_source(root: &Path, source: &Path) -> bool {
    for dir_name in ["fake-sources", "fake-calibre"] {
        let fake_dir = root.join(dir_name);
        if source.starts_with(&fake_dir) {
            return true;
        }
        if let (Ok(f), Ok(s)) = (fake_dir.canonicalize(), source.canonicalize())
            && s.starts_with(f)
        {
            return true;
        }
    }
    false
}

fn emit(tx: &Sender<Event>, event: Event) {
    let _ = tx.send_blocking(event);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WaitOutcome {
    Completed,
    Cancelled,
    Shutdown,
}

struct FakeWorkerState {
    detected: bool,
    connected: bool,
    cover_seq: usize,
    next_device_handle: u64,
    backlog: VecDeque<Request>,
    device_books: Vec<RemoteBookEntry>,
}

impl FakeWorkerState {
    fn emit_device(&self, events: &Sender<Event>, released: bool) {
        emit(
            events,
            Event::Device {
                detected: self.detected,
                connected: self.connected,
                name: if self.detected {
                    FAKE_DEVICE_NAME.into()
                } else {
                    "Your Kindle".into()
                },
                serial: self.detected.then(|| "G0920X0123456789".to_owned()),
                released,
                free_bytes: self.connected.then_some(11_400_000_000),
                total_bytes: self.connected.then_some(14_500_000_000),
                detected_model: self.detected.then_some(KindleModel::Paperwhite12),
            },
        );
    }

    fn sleep_or_cancel(
        &mut self,
        ms: u64,
        active_id: Option<&str>,
        requests: &mpsc::Receiver<Request>,
        events: &Sender<Event>,
    ) -> WaitOutcome {
        let steps = (ms / 25).max(1);
        for _ in 0..steps {
            thread::sleep(Duration::from_millis(25));
            while let Ok(req) = requests.try_recv() {
                match req {
                    Request::Shutdown => return WaitOutcome::Shutdown,
                    Request::Cancel { id } if active_id == Some(id.as_str()) => {
                        return WaitOutcome::Cancelled;
                    }
                    Request::FakeSetPlugged(plugged) => {
                        self.detected = plugged;
                        if !plugged {
                            self.connected = false;
                        }
                        self.emit_device(events, false);
                    }
                    other => self.backlog.push_back(other),
                }
            }
        }
        WaitOutcome::Completed
    }
}

pub fn run_fake_worker(root: PathBuf, requests: mpsc::Receiver<Request>, events: Sender<Event>) {
    let mut state = FakeWorkerState {
        detected: true,
        connected: false,
        cover_seq: 1,
        next_device_handle: 200,
        backlog: VecDeque::new(),
        device_books: seed_fake_device_books(),
    };

    emit(&events, Event::Hello);
    state.emit_device(&events, false);

    loop {
        let request = match state.backlog.pop_front() {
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
                state.detected = plugged;
                if !plugged {
                    state.connected = false;
                }
                state.emit_device(&events, false);
            }
            Request::Connect => {
                thread::sleep(Duration::from_millis(220));
                if !state.detected {
                    state.emit_device(&events, false);
                    emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Device,
                            message: "Connect your Kindle with a USB data cable, then try again."
                                .into(),
                        },
                    );
                    continue;
                }
                state.connected = true;
                state.emit_device(&events, false);
            }
            Request::Disconnect => {
                thread::sleep(Duration::from_millis(180));
                state.connected = false;
                state.emit_device(&events, true);
            }
            Request::Cancel { id } => {
                let before = state.backlog.len();
                state.backlog.retain(|queued| match queued {
                    Request::Run { job, .. } => job.id != id,
                    Request::SplitComicVolume { id: split_id, .. } => *split_id != id,
                    _ => true,
                });
                if state.backlog.len() < before {
                    emit(&events, Event::Cancelled { id });
                }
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
                                    scope: ErrorScope::Book,
                                    message: err.to_string(),
                                },
                            );
                            continue;
                        }
                    }
                } else {
                    fake_inspect_source(&source, &folder, &mut state.cover_seq)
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
            Request::SearchMetadata {
                id,
                search_id,
                query,
            } => {
                let events_bg = events.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(180));
                    let candidates = fake_metadata_candidates(&query);
                    emit(
                        &events_bg,
                        Event::MetadataSearchResults {
                            id,
                            search_id,
                            candidates,
                        },
                    );
                });
            }
            Request::FetchCoverCandidates {
                id,
                search_id,
                title,
                isbn,
                is_comic,
                ..
            } => {
                let events_bg = events.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(160));
                    let candidates = fake_cover_candidates(&title, &isbn, is_comic);
                    emit(
                        &events_bg,
                        Event::CoverCandidatesReady {
                            id,
                            search_id,
                            candidates,
                        },
                    );
                });
            }
            Request::FetchOpenLibraryCover { id, .. } => {
                let folder = root.join("books").join(&id);
                let _ = fs::create_dir_all(&folder);
                let dest = folder.join(format!(
                    "custom-cover-{}.jpg",
                    &Uuid::new_v4().simple().to_string()[..8]
                ));
                if let Some(p) = generate_fake_cover(&dest, state.cover_seq) {
                    state.cover_seq += 1;
                    emit(&events, Event::CoverFetched { id, cover_path: p });
                }
            }
            Request::ApplyCoverUrl { id, .. } => {
                let folder = root.join("books").join(&id);
                let _ = fs::create_dir_all(&folder);
                let dest = folder.join(format!(
                    "custom-cover-{}.jpg",
                    &Uuid::new_v4().simple().to_string()[..8]
                ));
                if let Some(p) = generate_fake_cover(&dest, state.cover_seq) {
                    state.cover_seq += 1;
                    emit(&events, Event::CoverFetched { id, cover_path: p });
                }
            }
            Request::ApplyCoverBytes {
                id,
                bytes,
                crop_to_kindle,
            } => {
                let book_dir = root.join("books").join(&id);
                match apply_custom_cover_bytes(&book_dir, &bytes, crop_to_kindle) {
                    Ok(cover_path) => emit(&events, Event::CoverFetched { id, cover_path }),
                    Err(err) => emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Cover,
                            message: err.to_string(),
                        },
                    ),
                }
            }
            Request::SetComicPageAsCover {
                id,
                source,
                page_index,
                crop_to_kindle,
            } => {
                let book_dir = root.join("books").join(&id);
                let _ = fs::create_dir_all(&book_dir);
                if !is_fake_source(&root, &source) {
                    match extract_comic_page_as_cover_jpeg(&source, page_index).and_then(|bytes| {
                        apply_custom_cover_bytes(&book_dir, &bytes, crop_to_kindle)
                    }) {
                        Ok(cover_path) => emit(&events, Event::CoverFetched { id, cover_path }),
                        Err(err) => emit(
                            &events,
                            Event::Error {
                                id: None,
                                scope: ErrorScope::Cover,
                                message: err.to_string(),
                            },
                        ),
                    }
                } else {
                    let dest = book_dir.join(format!(
                        "custom-cover-{}.jpg",
                        &Uuid::new_v4().simple().to_string()[..8]
                    ));
                    let palette = page_index.wrapping_add(state.cover_seq);
                    state.cover_seq += 1;
                    if let Some(cover_path) = generate_fake_cover(&dest, palette) {
                        emit(&events, Event::CoverFetched { id, cover_path });
                    }
                }
            }
            Request::WriteMetadataSidecar {
                id,
                source,
                is_comic,
                meta,
            } => match write_metadata_sidecar(&source, is_comic, &meta) {
                Ok(path) => {
                    emit(&events, Event::SidecarWritten { id, path });
                }
                Err(err) => emit(
                    &events,
                    Event::Error {
                        id: None,
                        scope: ErrorScope::Sidecar,
                        message: err.to_string(),
                    },
                ),
            },
            Request::SplitComicVolume {
                id,
                source,
                dest_dir,
                base_name,
                mode,
                trim_leading,
                trim_trailing,
            } => {
                let res = if !is_fake_source(&root, &source) {
                    split_comic_into_cbz_volumes(
                        &source,
                        &dest_dir,
                        &base_name,
                        mode,
                        trim_leading,
                        trim_trailing,
                        None,
                        |_, _| {},
                    )
                    .map(|r| (r.output_paths, r.part_page_counts))
                } else {
                    create_fake_split_volumes(
                        &dest_dir,
                        &base_name,
                        mode,
                        trim_leading,
                        trim_trailing,
                        &mut state.cover_seq,
                    )
                };
                match res {
                    Ok((output_paths, part_page_counts)) => emit(
                        &events,
                        Event::SplitFinished {
                            id,
                            output_paths,
                            part_page_counts,
                        },
                    ),
                    Err(err) => emit(
                        &events,
                        Event::Error {
                            id: Some(id),
                            scope: ErrorScope::Split,
                            message: err.to_string(),
                        },
                    ),
                }
            }
            Request::InspectBookToc { id, source } => {
                let root_bg = root.clone();
                let events_bg = events.clone();
                thread::spawn(move || {
                    let (toc, excerpt) = if !is_fake_source(&root_bg, &source)
                        && let Ok(real) = inspect_epub_toc_and_excerpt(&source)
                    {
                        real
                    } else {
                        fake_toc_and_excerpt(&source)
                    };
                    emit(&events_bg, Event::BookTocReady { id, toc, excerpt });
                });
            }
            Request::LoadClippingsAndVocab => {
                if !state.detected {
                    emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::ReaderNotes,
                            message: "Connect your Kindle first.".into(),
                        },
                    );
                    continue;
                }
                state.connected = true;
                state.emit_device(&events, false);
                emit(
                    &events,
                    Event::ReaderNotesLoaded {
                        clippings: fake_sample_clippings(),
                        vocab: fake_sample_vocab(),
                    },
                );
            }
            Request::ExportVocab { entries, dest_dir } => {
                let count = entries.len();
                match export_vocab_bundle_to_dir(&entries, &dest_dir) {
                    Ok(_) => emit(&events, Event::VocabExported { count, dest_dir }),
                    Err(err) => emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::ReaderNotes,
                            message: err.to_string(),
                        },
                    ),
                }
            }
            Request::ExportClippingsData { books, dest_dir } => {
                let count: usize = books.iter().map(|b| b.entries.len()).sum();
                let book_count = books.len();
                match export_clippings_to_dir(&books, &dest_dir) {
                    Ok(_) => emit(
                        &events,
                        Event::ClippingsExported {
                            count,
                            book_count,
                            dest_dir,
                        },
                    ),
                    Err(err) => emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::ReaderNotes,
                            message: err.to_string(),
                        },
                    ),
                }
            }
            Request::BackupDeviceSdrs => {
                if !state.detected {
                    emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Sdr,
                            message: "Connect your Kindle first.".into(),
                        },
                    );
                    continue;
                }
                state.connected = true;
                state.emit_device(&events, false);
                match create_fake_sdr_backup(&root, &state.device_books) {
                    Ok((summary, all_backups)) => emit(
                        &events,
                        Event::SdrBackupFinished {
                            summary,
                            all_backups,
                        },
                    ),
                    Err(err) => emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Sdr,
                            message: err.to_string(),
                        },
                    ),
                }
            }
            Request::RestoreDeviceSdrs { backup_dir } => {
                if !state.detected {
                    emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Sdr,
                            message: "Connect your Kindle first.".into(),
                        },
                    );
                    continue;
                }
                state.connected = true;
                state.emit_device(&events, false);
                let label = backup_dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("backup");
                emit(
                    &events,
                    Event::DeviceActionDone {
                        message: format!("Restored reading state from {label} to Fake Kindle."),
                    },
                );
            }
            Request::ListSdrBackups => {
                let backups = list_sdr_backups(&root.join("sdr-backups"));
                emit(&events, Event::SdrBackupsListed { backups });
            }
            Request::ExportBook {
                output,
                dest_dir,
                title,
                ..
            } => match export_book_bundle(&output, &dest_dir, &title) {
                Ok(exported_path) => emit(&events, Event::ExportFinished { exported_path }),
                Err(err) => emit(
                    &events,
                    Event::Error {
                        id: None,
                        scope: ErrorScope::Book,
                        message: err.to_string(),
                    },
                ),
            },
            Request::ImportWebArticle { url } => {
                let staged = root.join("fake-sources");
                let _ = fs::create_dir_all(&staged);
                let uid = &Uuid::new_v4().simple().to_string()[..6];
                let path = staged.join(format!("Web Article-{uid}.epub"));
                let _ = fs::write(&path, format!("fake-web-article:{url}"));
                emit(
                    &events,
                    Event::StagedSourceReady {
                        path,
                        notice: format!("Imported sample web article from {url}"),
                    },
                );
            }
            Request::MergeBooks {
                title,
                paths,
                is_comic,
                ..
            } => {
                let staged = root.join("fake-sources");
                let _ = fs::create_dir_all(&staged);
                let uid = &Uuid::new_v4().simple().to_string()[..6];
                let slug = sanitize_fake_filename_stem(&title);
                let ext = if is_comic { "cbz" } else { "epub" };
                let path = staged.join(format!("{slug}-{uid}.{ext}"));
                let _ = fs::write(&path, format!("fake-merged:{title}"));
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
                request_id,
                source,
                request,
            } => {
                if !is_fake_source(&root, &source) {
                    match render_comic_page_preview(&source, &request) {
                        Ok(out) => emit(
                            &events,
                            Event::ComicPreviewReady {
                                book_id,
                                request_id,
                                page_index: out.page_index,
                                total_pages: out.total_pages,
                                preview_jpeg: out.preview_jpeg,
                                stitched_with_page: out.stitched_with_page,
                            },
                        ),
                        Err(err) => emit(
                            &events,
                            Event::ComicPreviewError {
                                book_id,
                                request_id,
                                message: err.to_string(),
                            },
                        ),
                    }
                } else {
                    let lower_name = source
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    let total_pages = if lower_name.contains("akira") {
                        364
                    } else if lower_name.contains("chainsaw") {
                        192
                    } else if lower_name.contains("saga") {
                        168
                    } else if lower_name.contains("nausica") {
                        136
                    } else if lower_name.contains("batman") {
                        104
                    } else {
                        24
                    };
                    let page_index = request.page_index.min(total_pages - 1);
                    if let Some(preview_jpeg) = generate_fake_cover_jpeg(page_index) {
                        emit(
                            &events,
                            Event::ComicPreviewReady {
                                book_id,
                                request_id,
                                page_index,
                                total_pages,
                                preview_jpeg,
                                stitched_with_page: None,
                            },
                        );
                    } else {
                        emit(
                            &events,
                            Event::ComicPreviewError {
                                book_id,
                                request_id,
                                message: "Couldn't generate fake preview page.".into(),
                            },
                        );
                    }
                }
            }
            Request::PreviewBookPage {
                book_id,
                request_id,
                source,
                request,
            } => {
                if !is_fake_source(&root, &source) {
                    match super::book_preview::render_book_section_preview(&source, &request) {
                        Ok(output) => emit(
                            &events,
                            Event::BookPreviewReady {
                                book_id,
                                request_id,
                                output,
                            },
                        ),
                        Err(err) => emit(
                            &events,
                            Event::BookPreviewError {
                                book_id,
                                request_id,
                                message: err.to_string(),
                            },
                        ),
                    }
                } else {
                    let output = fake_book_section_preview(&source, &request);
                    emit(
                        &events,
                        Event::BookPreviewReady {
                            book_id,
                            request_id,
                            output,
                        },
                    );
                }
            }
            Request::ListDeviceBooks => {
                if !state.detected {
                    emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Device,
                            message: "Connect your Kindle first.".into(),
                        },
                    );
                    continue;
                }
                state.connected = true;
                state.emit_device(&events, false);
                emit(
                    &events,
                    Event::DeviceBooksBatch {
                        books: state.device_books.clone(),
                        free_bytes: Some(11_400_000_000),
                        total_bytes: Some(14_500_000_000),
                        reset: true,
                        done: true,
                    },
                );
            }
            Request::DeleteDeviceBook { filename } => {
                if !state.detected {
                    emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Device,
                            message: "Connect your Kindle first.".into(),
                        },
                    );
                    continue;
                }
                state
                    .device_books
                    .retain(|b| b.relative_path != filename && b.filename != filename);
                emit(
                    &events,
                    Event::DeviceBooksBatch {
                        books: state.device_books.clone(),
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
            Request::DeleteDeviceBooks { filenames } => {
                if !state.detected {
                    emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Device,
                            message: "Connect your Kindle first.".into(),
                        },
                    );
                    continue;
                }
                let before = state.device_books.len();
                state.device_books.retain(|b| {
                    !filenames.iter().any(|f| {
                        b.documents_path.eq_ignore_ascii_case(f)
                            || b.relative_path.eq_ignore_ascii_case(f)
                            || b.filename.eq_ignore_ascii_case(f)
                    })
                });
                let removed = before.saturating_sub(state.device_books.len());
                emit(
                    &events,
                    Event::DeviceBooksBatch {
                        books: state.device_books.clone(),
                        free_bytes: Some(11_470_000_000),
                        total_bytes: Some(14_500_000_000),
                        reset: true,
                        done: true,
                    },
                );
                emit(
                    &events,
                    Event::DeviceActionDone {
                        message: if removed == 1 {
                            "Removed 1 book from Kindle (Fake).".into()
                        } else {
                            format!("Removed {removed} books from Kindle (Fake).")
                        },
                    },
                );
            }
            Request::CleanUpFinishedDeviceBooks { filenames } => {
                if !state.detected {
                    emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Device,
                            message: "Connect your Kindle first.".into(),
                        },
                    );
                    continue;
                }
                let before = state.device_books.len();
                state.device_books.retain(|b| {
                    !filenames.iter().any(|f| {
                        b.documents_path.eq_ignore_ascii_case(f)
                            || b.relative_path.eq_ignore_ascii_case(f)
                            || b.filename.eq_ignore_ascii_case(f)
                    })
                });
                let removed = before.saturating_sub(state.device_books.len());
                emit(
                    &events,
                    Event::DeviceBooksBatch {
                        books: state.device_books.clone(),
                        free_bytes: Some(11_550_000_000),
                        total_bytes: Some(14_500_000_000),
                        reset: true,
                        done: true,
                    },
                );
                emit(
                    &events,
                    Event::DeviceActionDone {
                        message: format!(
                            "Backed up .sdr notes & removed {removed} finished book{} from Kindle (Fake).",
                            if removed == 1 { "" } else { "s" }
                        ),
                    },
                );
            }
            Request::UpdateDeviceBooksMetadata { options } => {
                if !state.detected {
                    emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Device,
                            message: "Connect your Kindle first.".into(),
                        },
                    );
                    continue;
                }
                let mut report = super::device::DeviceMetadataUpdateReport::default();
                let mut seq = options.start_index.max(1);
                for target in &options.targets {
                    if let Some(book) = state.device_books.iter_mut().find(|b| {
                        b.documents_path.eq_ignore_ascii_case(target)
                            || b.relative_path.eq_ignore_ascii_case(target)
                            || b.filename.eq_ignore_ascii_case(target)
                    }) {
                        if let Some(ref t) = options.patch.title {
                            book.title = t.trim().to_owned();
                        }
                        if let Some(ref a) = options.patch.author {
                            book.author = a.trim().to_owned();
                        }
                        if let Some(ref s) = options.patch.series {
                            book.series = s.trim().to_owned();
                        }
                        if options.auto_number_series {
                            book.series_index = seq.to_string();
                            seq += 1;
                        } else if let Some(ref idx) = options.patch.series_index {
                            book.series_index = idx.trim().to_owned();
                        }
                        if let Some(ref tags) = options.patch.tags {
                            book.tags = tags.clone();
                        }
                        if let Some(ref p) = options.patch.publisher {
                            book.publisher = p.trim().to_owned();
                        }
                        if let Some(ref l) = options.patch.language {
                            book.language = l.trim().to_owned();
                        }
                        if let Some(ref asin) = options.patch.asin {
                            let normalized = normalize_asin(asin);
                            if normalized.is_some() {
                                book.cde_content_type = "EBOK".into();
                            }
                            book.asin = normalized;
                        }
                        report.updated += 1;
                    } else {
                        report.skipped += 1;
                    }
                }
                emit(
                    &events,
                    Event::DeviceBooksBatch {
                        books: state.device_books.clone(),
                        free_bytes: Some(11_470_000_000),
                        total_bytes: Some(14_500_000_000),
                        reset: true,
                        done: true,
                    },
                );
                emit(&events, Event::DeviceMetadataUpdated { report });
            }
            Request::UpdateDeviceBooksMetadataBatch { patches } => {
                if !state.detected {
                    emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Device,
                            message: "Connect your Kindle first.".into(),
                        },
                    );
                    continue;
                }
                let mut report = super::device::DeviceMetadataUpdateReport::default();
                for (target, patch) in &patches {
                    if let Some(book) = state.device_books.iter_mut().find(|b| {
                        b.documents_path.eq_ignore_ascii_case(target)
                            || b.relative_path.eq_ignore_ascii_case(target)
                            || b.filename.eq_ignore_ascii_case(target)
                    }) {
                        if let Some(ref s) = patch.series {
                            book.series = s.trim().to_owned();
                        }
                        if let Some(ref idx) = patch.series_index {
                            book.series_index = idx.trim().to_owned();
                        }
                        if let Some(ref t) = patch.title {
                            book.title = t.trim().to_owned();
                        }
                        if let Some(ref a) = patch.author {
                            book.author = a.trim().to_owned();
                        }
                        if let Some(ref p) = patch.publisher {
                            book.publisher = p.trim().to_owned();
                        }
                        if let Some(ref asin) = patch.asin {
                            let normalized = normalize_asin(asin);
                            if normalized.is_some() {
                                book.cde_content_type = "EBOK".into();
                            }
                            book.asin = normalized;
                        }
                        report.updated += 1;
                    } else {
                        report.skipped += 1;
                    }
                }
                emit(
                    &events,
                    Event::DeviceBooksBatch {
                        books: state.device_books.clone(),
                        free_bytes: Some(11_470_000_000),
                        total_bytes: Some(14_500_000_000),
                        reset: true,
                        done: true,
                    },
                );
                emit(&events, Event::DeviceMetadataUpdated { report });
            }
            Request::PreparePdocToEbokUpgrade {
                request_id,
                books,
                target_paths,
                local_hints,
            } => {
                let mut plan = super::pdoc_upgrade::build_pdoc_upgrade_plan_with_base(
                    &books,
                    target_paths.as_deref(),
                    &local_hints,
                    None,
                    None,
                    |_, _, _| {},
                );
                for item in &mut plan.items {
                    if item.proposed_asin.is_some() {
                        continue;
                    }
                    let lower = item.title.to_ascii_lowercase();
                    if lower.contains("berserk") && (lower.contains("01") || lower.ends_with(" 1"))
                    {
                        item.proposed_asin = Some("B073ZJV2VG".into());
                        item.matched_title = "Berserk Volume 1".into();
                        item.matched_author = "Kentaro Miura".into();
                        item.matched_publisher = "Dark Horse Manga".into();
                        item.source = "Open Library".into();
                        item.confidence = super::pdoc_upgrade::PdocMatchConfidence::High;
                        item.reason = "Kindle edition verified (volume 1 matched)".into();
                    } else if lower.contains("berserk")
                        && (lower.contains("02") || lower.ends_with(" 2"))
                    {
                        item.proposed_asin = Some("B073ZJJG45".into());
                        item.matched_title = "Berserk Volume 2".into();
                        item.matched_author = "Kentaro Miura".into();
                        item.matched_publisher = "Dark Horse Manga".into();
                        item.source = "Open Library".into();
                        item.confidence = super::pdoc_upgrade::PdocMatchConfidence::High;
                        item.reason = "Kindle edition verified (volume 2 matched)".into();
                    } else if lower.contains("akira") && lower.contains('1') {
                        item.proposed_asin = Some("B01N5M1K0W".into());
                        item.matched_title = "Akira, Vol. 1".into();
                        item.matched_author = "Katsuhiro Otomo".into();
                        item.matched_publisher = "Kodansha Comics".into();
                        item.source = "Open Library".into();
                        item.confidence = super::pdoc_upgrade::PdocMatchConfidence::High;
                        item.reason = "Kindle edition verified (volume 1 matched)".into();
                    } else {
                        item.confidence = super::pdoc_upgrade::PdocMatchConfidence::NoMatch;
                        item.reason =
                            "No Kindle B… ASIN matched — paste an ASIN or Amazon URL below".into();
                    }
                }
                super::pdoc_upgrade::finalize_pdoc_upgrade_plan(&mut plan, true);
                emit(&events, Event::PdocToEbokPlanReady { request_id, plan });
            }
            Request::SwapDeviceBookCover {
                documents_path,
                cover_bytes,
            } => {
                if !state.detected {
                    emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Cover,
                            message: "Connect your Kindle first.".into(),
                        },
                    );
                    continue;
                }
                let norm = crate::engine::covers::normalize_cover_bytes_to_jpeg(&cover_bytes)
                    .unwrap_or(cover_bytes);
                let mut meta = crate::engine::kfx::KfxBookMetadata::default();
                if let Some(book) = state.device_books.iter_mut().find(|b| {
                    b.documents_path.eq_ignore_ascii_case(&documents_path)
                        || b.relative_path.eq_ignore_ascii_case(&documents_path)
                        || b.filename.eq_ignore_ascii_case(&documents_path)
                }) {
                    book.cover_jpeg = Some(norm.clone());
                    meta.title = book.title.clone();
                    meta.asin = book.asin.clone().unwrap_or_default();
                }
                emit(
                    &events,
                    Event::DeviceBookCoverSwapped {
                        documents_path,
                        cover_jpeg: norm,
                        meta,
                    },
                );
            }
            Request::PullDeviceBooksForReprocess { targets } => {
                if !state.detected {
                    emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Device,
                            message: "Connect your Kindle first.".into(),
                        },
                    );
                    continue;
                }
                let dest_dir = root.join("device-reprocess");
                let _ = fs::create_dir_all(&dest_dir);
                let mut pulled = Vec::new();
                for target in &targets {
                    if let Some(entry) = state.device_books.iter().find(|b| {
                        b.documents_path.eq_ignore_ascii_case(target)
                            || b.relative_path.eq_ignore_ascii_case(target)
                            || b.filename.eq_ignore_ascii_case(target)
                    }) {
                        let ext = if entry.is_comic { "cbz" } else { "epub" };
                        let local_path = dest_dir.join(format!("{}.{ext}", entry.handle));
                        let _ = fs::write(&local_path, b"fake");
                        pulled.push(super::device::PulledDeviceBook {
                            local_path,
                            origin_documents_path: entry.documents_path.clone(),
                            meta: entry.clone(),
                        });
                    }
                }
                emit(
                    &events,
                    Event::DeviceBooksPulledForReprocess {
                        books: pulled,
                        errors: Vec::new(),
                    },
                );
            }
            Request::InstallDeviceFonts { paths } => {
                if !state.detected {
                    emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Device,
                            message: "Connect your Kindle first.".into(),
                        },
                    );
                    continue;
                }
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
                if !state.detected {
                    emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Device,
                            message: "Connect your Kindle first.".into(),
                        },
                    );
                    continue;
                }
                let sample_books = fake_sample_clippings();
                let count: usize = sample_books.iter().map(|b| b.entries.len()).sum();
                let book_count = sample_books.len();
                match export_clippings_to_dir(&sample_books, &dest_dir) {
                    Ok(_) => emit(
                        &events,
                        Event::ClippingsExported {
                            count,
                            book_count,
                            dest_dir,
                        },
                    ),
                    Err(err) => emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Device,
                            message: err.to_string(),
                        },
                    ),
                }
            }
            Request::ScanCalibreLibrary {
                scan_id,
                root: lib_root,
            } => {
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
                            sort_title: None,
                            cover_path: cov,
                        }
                    };
                    let seeded_dune = root.join("fake-sources").join("Dune.epub");
                    let seeded_dune_cov = covers_dir.join("dune.jpg");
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
                            sort_title: None,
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
                        scan_id,
                        root: lib_root,
                        books,
                        total_candidates,
                        reset: true,
                        done: true,
                    },
                );
            }
            Request::ZlibConfigure { .. } => {}
            Request::ZlibRefreshProfile => {
                emit(
                    &events,
                    Event::ZlibSessionUpdated {
                        session: super::zlibrary::ZlibSession {
                            domain: "https://z-lib.by".into(),
                            email: "reader@example.com".into(),
                            name: "Fake Reader".into(),
                            user_id: "fake-123".into(),
                            user_key: "fake-key".into(),
                            daily_used: Some(2),
                            daily_limit: Some(10),
                            personal_domains: Vec::new(),
                        },
                        notice: Some("2/10 daily downloads used (Fake UI)".into()),
                    },
                );
            }
            Request::CancelOnlineDownload { .. }
            | Request::CancelAllOnlineDownloads
            | Request::RetryOnlineDownload { .. }
            | Request::ClearFinishedOnlineDownloads => {
                emit(
                    &events,
                    Event::DownloadQueueUpdated {
                        snapshot: super::downloads::DownloadQueueSnapshot::default(),
                    },
                );
            }
            Request::ZlibLogin { email, domain, .. } => {
                emit(
                    &events,
                    Event::ZlibSessionUpdated {
                        session: super::zlibrary::ZlibSession {
                            domain: if domain.trim().is_empty() {
                                "https://z-lib.by".into()
                            } else {
                                domain
                            },
                            email: email.clone(),
                            name: "Fake Reader".into(),
                            user_id: "fake-123".into(),
                            user_key: "fake-key".into(),
                            daily_used: Some(2),
                            daily_limit: Some(10),
                            personal_domains: Vec::new(),
                        },
                        notice: Some(format!("Signed in to Z-Library as {email} (Fake UI)")),
                    },
                );
            }
            Request::ZlibLoginSessionKeys {
                user_id,
                user_key,
                domain,
            } => {
                emit(
                    &events,
                    Event::ZlibSessionUpdated {
                        session: super::zlibrary::ZlibSession {
                            domain: if domain.trim().is_empty() {
                                "https://z-lib.by".into()
                            } else {
                                domain
                            },
                            email: "session@example.com".into(),
                            name: "Session User".into(),
                            user_id,
                            user_key,
                            daily_used: Some(1),
                            daily_limit: Some(10),
                            personal_domains: Vec::new(),
                        },
                        notice: Some("Connected Z-Library session (Fake UI)".into()),
                    },
                );
            }
            Request::ZlibLogout => {
                emit(
                    &events,
                    Event::ZlibSessionUpdated {
                        session: super::zlibrary::ZlibSession::default(),
                        notice: Some("Signed out of Z-Library.".into()),
                    },
                );
            }
            Request::ZlibProbeDomains { .. } => {
                emit(
                    &events,
                    Event::ZlibDomainProbesReady {
                        probes: vec![super::zlibrary::ZlibDomainProbe {
                            domain: "https://z-lib.by".into(),
                            healthy: true,
                            detail: "EAPI reachable (Fake UI)".into(),
                        }],
                    },
                );
            }
            Request::OnlineSearch { search_id, query } => {
                let sample_books = vec![super::zlibrary::ZlibBook {
                    id: "1001".into(),
                    hash: "a1b2c3".into(),
                    title: format!("{query} (Sample Book)"),
                    author: "Frank Herbert".into(),
                    series: "Dune Saga".into(),
                    volume: "1".into(),
                    year: "1965".into(),
                    publisher: "Ace Books".into(),
                    language: "English".into(),
                    extension: "epub".into(),
                    filesize_bytes: 1_900_000,
                    filesize_label: "1.8 MB".into(),
                    description: "Sample Z-Library search result in Fake UI mode.".into(),
                    categories: vec!["Science Fiction".into()],
                    rating: "5.0".into(),
                    quality: "5.0".into(),
                    ..Default::default()
                }];
                let book_series = super::zlibrary::extract_book_series_groups(&sample_books);
                let comics = vec![super::comics_online::ComicSeriesResult {
                    id: "comic:fake:1".into(),
                    title: format!("{query} (Sample Manga)"),
                    author: "Kentaro Miura".into(),
                    description: "Sample comic series result in Fake UI mode.".into(),
                    year: "1989".into(),
                    status: "Ongoing".into(),
                    media_type: "Manga".into(),
                    direction: "rtl".into(),
                    language: "en".into(),
                    tags: vec!["Action".into(), "Fantasy".into()],
                    ..Default::default()
                }];
                emit(
                    &events,
                    Event::OnlineSearchReady {
                        results: super::downloads::UnifiedSearchResults {
                            search_id,
                            query,
                            books: sample_books,
                            book_series,
                            comics,
                            zlib_notice: None,
                            zlib_domain: Some("https://z-lib.by".into()),
                            done: true,
                            completed_sources: 10,
                            total_sources: 10,
                            status_text: String::new(),
                        },
                    },
                );
            }
            Request::LoadComicSeriesDetails { request_id, series } => {
                let chapters: Vec<super::comics_online::ComicChapter> = (1..=10)
                    .map(|n| super::comics_online::ComicChapter {
                        provider: super::comics_online::HiddenComicProvider::MangaDex,
                        chapter_id: format!("fake-ch-{n}"),
                        chapter_url: format!("https://example.test/ch/{n}"),
                        raw_title: format!("Chapter {n}"),
                        display_title: format!("Chapter {n}"),
                        key: super::comics_online::ChapterKey {
                            major: n,
                            minor_milli: 0,
                            sub_part: 0,
                            is_extra: false,
                        },
                        explicit_volume: Some("1".into()),
                        language: "en".into(),
                        page_count_hint: 20,
                        fallback_sources: Vec::new(),
                    })
                    .collect();
                let volumes = vec![super::comics_online::ComicVolume {
                    volume_number: "1".into(),
                    title: format!("{} Vol. 1", series.title),
                    chapter_range_label: "Ch. 1–10 · 10 chapters".into(),
                    is_estimated: false,
                    cover_url: None,
                    chapters,
                }];
                emit(
                    &events,
                    Event::ComicSeriesDetailsReady {
                        request_id,
                        details: super::comics_online::ComicSeriesDetails {
                            series,
                            volumes,
                            total_chapters: 10,
                        },
                    },
                );
            }
            Request::LoadBookSeriesDetails {
                request_id,
                series_name,
                author,
                language,
                seed_books,
            } => {
                emit(
                    &events,
                    Event::BookSeriesDetailsReady {
                        request_id,
                        series: super::zlibrary::BookSeriesGroup {
                            series_name,
                            author,
                            cover_url: None,
                            language,
                            sample_count: seed_books.len(),
                            books: seed_books,
                        },
                    },
                );
            }
            Request::DownloadBook { book } => {
                let task = super::downloads::DownloadTaskSnapshot {
                    id: uuid::Uuid::new_v4().to_string(),
                    dedupe_key: format!("book:{}", book.dedupe_key()),
                    kind: super::downloads::DownloadItemKind::Book,
                    title: book.title.clone(),
                    subtitle: format!("{} · {}", book.author, book.display_extension()),
                    series_title: book.series.clone(),
                    cover_url: book.cover_url.clone(),
                    fallback_isbn: (!book.isbn.trim().is_empty()).then(|| book.isbn.clone()),
                    status: super::downloads::DownloadTaskStatus::Completed,
                    progress: 1.0,
                    detail: "Added to queue (Fake UI)".into(),
                    output_path: None,
                    rate_limited: false,
                    auth_required: false,
                    bytes_downloaded: book.filesize_bytes,
                    bytes_total: Some(book.filesize_bytes),
                    speed_bps: 0,
                    eta_secs: None,
                    pages_done: 0,
                    pages_total: 0,
                };
                emit(
                    &events,
                    Event::DownloadQueueUpdated {
                        snapshot: super::downloads::DownloadQueueSnapshot {
                            tasks: vec![task],
                            max_parallel: 2,
                            completed_count: 1,
                            aggregate_progress: 1.0,
                            batch_completed: 1,
                            batch_total: 1,
                            ..Default::default()
                        },
                    },
                );
            }
            Request::DownloadBookSeries {
                series_name,
                seed_books,
                ..
            } => {
                let tasks: Vec<super::downloads::DownloadTaskSnapshot> = seed_books
                    .into_iter()
                    .map(|book| super::downloads::DownloadTaskSnapshot {
                        id: uuid::Uuid::new_v4().to_string(),
                        dedupe_key: format!("book:{}", book.dedupe_key()),
                        kind: super::downloads::DownloadItemKind::Book,
                        title: book.title.clone(),
                        subtitle: format!("{} · {}", book.author, book.display_extension()),
                        series_title: series_name.clone(),
                        cover_url: book.cover_url.clone(),
                        fallback_isbn: (!book.isbn.trim().is_empty()).then(|| book.isbn.clone()),
                        status: super::downloads::DownloadTaskStatus::Completed,
                        progress: 1.0,
                        detail: "Added to queue (Fake UI)".into(),
                        output_path: None,
                        rate_limited: false,
                        auth_required: false,
                        bytes_downloaded: book.filesize_bytes,
                        bytes_total: Some(book.filesize_bytes),
                        speed_bps: 0,
                        eta_secs: None,
                        pages_done: 0,
                        pages_total: 0,
                    })
                    .collect();
                let count = tasks.len();
                emit(
                    &events,
                    Event::DownloadQueueUpdated {
                        snapshot: super::downloads::DownloadQueueSnapshot {
                            tasks,
                            max_parallel: 2,
                            completed_count: count,
                            aggregate_progress: if count > 0 { 1.0 } else { 0.0 },
                            batch_completed: count,
                            batch_total: count,
                            ..Default::default()
                        },
                    },
                );
            }
            Request::DownloadComicVolume { series, volume } => {
                let task = super::downloads::DownloadTaskSnapshot {
                    id: uuid::Uuid::new_v4().to_string(),
                    dedupe_key: format!("comic:{}:vol:{}", series.id, volume.volume_number),
                    kind: super::downloads::DownloadItemKind::ComicVolume,
                    title: volume.title.clone(),
                    subtitle: volume.chapter_range_label.clone(),
                    series_title: series.title.clone(),
                    cover_url: volume.cover_url.clone().or(series.cover_url.clone()),
                    fallback_isbn: None,
                    status: super::downloads::DownloadTaskStatus::Completed,
                    progress: 1.0,
                    detail: "Added to queue (Fake UI)".into(),
                    output_path: None,
                    rate_limited: false,
                    auth_required: false,
                    bytes_downloaded: 0,
                    bytes_total: None,
                    speed_bps: 0,
                    eta_secs: None,
                    pages_done: 0,
                    pages_total: 0,
                };
                emit(
                    &events,
                    Event::DownloadQueueUpdated {
                        snapshot: super::downloads::DownloadQueueSnapshot {
                            tasks: vec![task],
                            max_parallel: 2,
                            completed_count: 1,
                            aggregate_progress: 1.0,
                            batch_completed: 1,
                            batch_total: 1,
                            ..Default::default()
                        },
                    },
                );
            }
            Request::DownloadComicSeries {
                series, volumes, ..
            } => {
                let tasks: Vec<super::downloads::DownloadTaskSnapshot> = volumes
                    .unwrap_or_else(|| {
                        vec![super::comics_online::ComicVolume {
                            volume_number: "1".into(),
                            title: format!("{} Vol. 1", series.title),
                            cover_url: series.cover_url.clone(),
                            chapters: Vec::new(),
                            chapter_range_label: "Ch. 1–6".into(),
                            is_estimated: true,
                        }]
                    })
                    .into_iter()
                    .map(|volume| super::downloads::DownloadTaskSnapshot {
                        id: uuid::Uuid::new_v4().to_string(),
                        dedupe_key: format!("comic:{}:vol:{}", series.id, volume.volume_number),
                        kind: super::downloads::DownloadItemKind::ComicVolume,
                        title: volume.title.clone(),
                        subtitle: volume.chapter_range_label.clone(),
                        series_title: series.title.clone(),
                        cover_url: volume.cover_url.clone().or(series.cover_url.clone()),
                        fallback_isbn: None,
                        status: super::downloads::DownloadTaskStatus::Completed,
                        progress: 1.0,
                        detail: "Added to queue (Fake UI)".into(),
                        output_path: None,
                        rate_limited: false,
                        auth_required: false,
                        bytes_downloaded: 0,
                        bytes_total: None,
                        speed_bps: 0,
                        eta_secs: None,
                        pages_done: 0,
                        pages_total: 0,
                    })
                    .collect();
                let count = tasks.len();
                emit(
                    &events,
                    Event::DownloadQueueUpdated {
                        snapshot: super::downloads::DownloadQueueSnapshot {
                            tasks,
                            max_parallel: 2,
                            completed_count: count,
                            aggregate_progress: if count > 0 { 1.0 } else { 0.0 },
                            batch_completed: count,
                            batch_total: count,
                            ..Default::default()
                        },
                    },
                );
            }
            Request::Run {
                job,
                copy,
                folder_layout,
            } => {
                let id = job.id.clone();
                let lower_title = job.title.to_ascii_lowercase();
                if lower_title.contains("drm") || lower_title.contains("fail") {
                    match state.sleep_or_cancel(250, Some(&id), &requests, &events) {
                        WaitOutcome::Shutdown => break,
                        WaitOutcome::Cancelled => {
                            emit(&events, Event::Cancelled { id });
                            continue;
                        }
                        WaitOutcome::Completed => {}
                    }
                    emit(
                        &events,
                        Event::Error {
                            id: Some(id),
                            scope: ErrorScope::Book,
                            message: "DRM-protected books are not supported.".into(),
                        },
                    );
                    continue;
                }

                let is_comic = is_comic_source(&job.source) || job.pdf_comic;
                let folder = root.join("books").join(&id);
                let _ = fs::create_dir_all(&folder);
                let output = folder.join("book.kfx");
                let meta_path = folder.join(".fake-meta");
                let meta_key = fake_meta_key(&job);
                let cached =
                    output.is_file() && fs::read_to_string(&meta_path).is_ok_and(|s| s == meta_key);

                let fake_bytes: u64 = if is_comic {
                    if job.compress {
                        72_351_744
                    } else {
                        192_937_984
                    }
                } else {
                    2_411_724
                };

                let mut wait_outcome = WaitOutcome::Completed;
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
                        wait_outcome = state.sleep_or_cancel(160, Some(&id), &requests, &events);
                    }
                } else {
                    let conv_scale = if copy { 0.70 } else { 1.0 };
                    let steps: &[(&str, f32)] = if is_comic {
                        &[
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
                        &[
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

                    for &(msg, frac) in steps {
                        emit(
                            &events,
                            Event::Progress {
                                id: id.clone(),
                                stage: Stage::Converting,
                                message: msg.into(),
                                progress: frac * conv_scale,
                            },
                        );
                        wait_outcome = state.sleep_or_cancel(130, Some(&id), &requests, &events);
                        if wait_outcome != WaitOutcome::Completed {
                            break;
                        }
                    }
                }

                match wait_outcome {
                    WaitOutcome::Shutdown => break,
                    WaitOutcome::Cancelled => {
                        emit(&events, Event::Cancelled { id });
                        continue;
                    }
                    WaitOutcome::Completed => {}
                }

                if !cached {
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

                if !state.detected {
                    emit(
                        &events,
                        Event::Error {
                            id: Some(id),
                            scope: ErrorScope::Book,
                            message: "Connect your Kindle with a USB data cable, then try again."
                                .into(),
                        },
                    );
                    continue;
                }

                if !state.connected {
                    emit(
                        &events,
                        Event::Progress {
                            id: id.clone(),
                            stage: Stage::Copying,
                            message: "Connecting to Kindle over USB…".into(),
                            progress: copy_start,
                        },
                    );
                    match state.sleep_or_cancel(200, Some(&id), &requests, &events) {
                        WaitOutcome::Shutdown => break,
                        WaitOutcome::Cancelled => {
                            emit(&events, Event::Cancelled { id });
                            continue;
                        }
                        WaitOutcome::Completed => {}
                    }
                    if !state.detected {
                        emit(
                            &events,
                            Event::Error {
                                id: Some(id),
                                scope: ErrorScope::Book,
                                message: "Kindle was unplugged while connecting.".into(),
                            },
                        );
                        continue;
                    }
                    state.connected = true;
                    state.emit_device(&events, false);
                }

                let total_mb = fake_bytes as f64 / 1_048_576.0;
                let mut unplugged_mid_copy = false;
                let mut copy_outcome = WaitOutcome::Completed;
                for step in 1..=8 {
                    if !state.detected {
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
                    copy_outcome = state.sleep_or_cancel(125, Some(&id), &requests, &events);
                    if copy_outcome != WaitOutcome::Completed {
                        break;
                    }
                }
                match copy_outcome {
                    WaitOutcome::Shutdown => break,
                    WaitOutcome::Cancelled => {
                        emit(&events, Event::Cancelled { id });
                        continue;
                    }
                    WaitOutcome::Completed => {}
                }
                if unplugged_mid_copy || !state.detected {
                    state.connected = false;
                    emit(
                        &events,
                        Event::Error {
                            id: Some(id),
                            scope: ErrorScope::Book,
                            message: "Kindle was unplugged during transfer.".into(),
                        },
                    );
                    continue;
                }

                let (effective_title, _) = super::metadata::resolve_series_kfx_metadata(
                    &job.title,
                    &job.sort_title,
                    &job.series,
                    &job.series_index,
                    job.series_title_format,
                );
                let slug = sanitize_fake_filename_stem(&effective_title);
                let hash_prefix = fake_hash_prefix(&id, &effective_title);
                let filename = format!("{slug}-{hash_prefix}.kfx");
                let subfolders = folder_layout.subfolders(&job.author, &job.series);
                let relative_path = if subfolders.is_empty() {
                    filename.clone()
                } else {
                    format!("{}/{filename}", subfolders.join("/"))
                };
                let cover_jpeg = generate_fake_cover_jpeg(state.cover_seq);
                state.cover_seq += 1;
                let remote_entry = RemoteBookEntry {
                    handle: state.next_device_handle,
                    filename,
                    size: fake_bytes,
                    relative_path: relative_path.clone(),
                    documents_path: format!("Kindle Thing/{relative_path}"),
                    in_kindle_thing: true,
                    title: effective_title,
                    author: job.author.clone(),
                    series: job.series.clone(),
                    series_index: job.series_index.clone(),
                    tags: job.tags.clone(),
                    publisher: job.publisher.clone(),
                    description: job.description.clone(),
                    pub_date: job.pub_date.clone(),
                    language: job.language.clone(),
                    format: "KFX".into(),
                    asin: normalize_asin(&job.asin),
                    cde_content_type: if normalize_asin(&job.asin).is_some() {
                        "EBOK".into()
                    } else {
                        "PDOC".into()
                    },
                    hash_prefix: Some(hash_prefix),
                    cover_jpeg,
                    ..Default::default()
                };
                state.next_device_handle += 1;
                if let Some(existing) = state
                    .device_books
                    .iter_mut()
                    .find(|b| b.relative_path == relative_path)
                {
                    *existing = remote_entry;
                } else {
                    state.device_books.push(remote_entry);
                }

                emit(&events, Event::Finished { id, copied: true });
            }
        }
    }

    emit(&events, Event::Closed);
}

fn fake_book_section_preview(
    source: &Path,
    req: &super::book_preview::BookPreviewRequest,
) -> super::book_preview::BookPreviewOutput {
    use super::book_preview::{
        BookPreviewBlock, BookPreviewContent, BookPreviewOutput, BookPreviewSectionSummary,
        BookPreviewSpan,
    };
    use super::typography::{CustomCssOverrides, ReadingPreset, parse_custom_css_overrides};
    use crate::settings::PdfMode;

    let book_title = if req.title.trim().is_empty() {
        source
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Sample Book")
            .to_owned()
    } else {
        req.title.trim().to_owned()
    };

    let is_pdf = source
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));

    if is_pdf && req.pdf_mode == PdfMode::PrintReplica {
        let total_sections = 12usize;
        let section_index = req.section_index.unwrap_or(0).min(total_sections - 1);
        let sections: Vec<BookPreviewSectionSummary> = (0..total_sections)
            .map(|i| BookPreviewSectionSummary {
                index: i,
                title: format!("Page {}", i + 1),
                is_cover: false,
            })
            .collect();
        let jpeg_bytes = generate_fake_cover_jpeg(section_index).unwrap_or_default();
        let badges = if req.apply_processing {
            vec![
                "Print Replica PDF".to_owned(),
                if req.kindle_model.is_color() {
                    "Color E-Ink".to_owned()
                } else {
                    "Monochrome E-Ink".to_owned()
                },
            ]
        } else {
            vec!["Original (unprocessed)".to_owned()]
        };
        return BookPreviewOutput {
            section_index,
            total_sections,
            sections,
            book_title,
            is_pdf_print_replica: true,
            is_fixed_layout: true,
            processing_badges: badges,
            content: BookPreviewContent::RasterPage {
                jpeg_bytes,
                caption: format!("Page {} of {total_sections}", section_index + 1),
                is_cover: false,
                is_generated_cover: false,
            },
        };
    }

    let sections = vec![
        BookPreviewSectionSummary {
            index: 0,
            title: "Cover".to_owned(),
            is_cover: true,
        },
        BookPreviewSectionSummary {
            index: 1,
            title: "Chapter 1 · Quiet Arrival".to_owned(),
            is_cover: false,
        },
        BookPreviewSectionSummary {
            index: 2,
            title: "Chapter 2 · Notes & Passages".to_owned(),
            is_cover: false,
        },
        BookPreviewSectionSummary {
            index: 3,
            title: "Chapter 3 · Epilogue".to_owned(),
            is_cover: false,
        },
    ];
    let section_index = req.section_index.unwrap_or(1).min(sections.len() - 1);

    let mut badges = if !req.apply_processing {
        vec!["Original (unprocessed)".to_owned()]
    } else {
        let mut b = Vec::new();
        if is_pdf {
            b.push("PDF Reflow".to_owned());
        }
        if req.typography.preset != ReadingPreset::Publisher {
            b.push(format!("{} preset", req.typography.preset.label()));
        } else if req.typography.is_noop() {
            b.push("Publisher typography".to_owned());
        }
        if req.typography.drop_caps {
            b.push("Drop caps".to_owned());
        }
        if !req.typography.custom_css.trim().is_empty() {
            b.push("Custom CSS".to_owned());
        }
        b.push(if req.kindle_model.is_color() {
            "Color E-Ink".to_owned()
        } else {
            "Monochrome E-Ink".to_owned()
        });
        b
    };

    if section_index == 0 {
        let series_badge = {
            let s = req.series.trim();
            if s.is_empty() {
                None
            } else if req.series_index.trim().is_empty() {
                Some(s.to_owned())
            } else {
                Some(format!("{s} #{}", req.series_index.trim()))
            }
        };
        let (jpeg_bytes, is_generated_cover, caption) = if req.apply_processing
            && req.custom_cover.is_none()
            && req.auto_generate_covers
            && let Ok(generated) = super::covers::generate_typographic_cover_jpeg(
                &book_title,
                &req.author,
                series_badge.as_deref(),
            ) {
            badges.push("Auto-generated cover".to_owned());
            (generated, true, "Auto-Generated Cover".to_owned())
        } else {
            (
                generate_fake_cover_jpeg(1).unwrap_or_default(),
                false,
                "Book Cover".to_owned(),
            )
        };
        return BookPreviewOutput {
            section_index,
            total_sections: sections.len(),
            sections,
            book_title,
            is_pdf_print_replica: false,
            is_fixed_layout: false,
            processing_badges: badges,
            content: BookPreviewContent::RasterPage {
                jpeg_bytes,
                caption,
                is_cover: true,
                is_generated_cover,
            },
        };
    }

    let plain_span = |text: &str| BookPreviewSpan {
        text: text.to_owned(),
        bold: false,
        italic: false,
        code: false,
        strike: false,
        underline: false,
    };

    let drop_caps = req.apply_processing && req.typography.drop_caps;
    let chapter_title = sections[section_index].title.clone();
    let blocks = match section_index {
        1 => vec![
            BookPreviewBlock::Heading {
                level: 1,
                text: chapter_title.clone(),
                align: None,
            },
            BookPreviewBlock::Paragraph {
                spans: vec![
                    plain_span("Through the tall library windows the "),
                    BookPreviewSpan {
                        text: "late afternoon light".to_owned(),
                        bold: false,
                        italic: true,
                        code: false,
                        strike: false,
                        underline: false,
                    },
                    plain_span(" fell across open folios, revealing how measured leading, clean paragraph indentation, and balanced margins turn dense prose into calm, effortless reading on e-ink glass."),
                ],
                align: None,
                is_chapter_lead: drop_caps,
            },
            BookPreviewBlock::Paragraph {
                spans: vec![plain_span(
                    "Each chapter in the book preview is loaded lazily on demand and rendered with the exact reading preset, custom CSS overrides, drop caps, and device display profile that will be applied during conversion to KFX.",
                )],
                align: None,
                is_chapter_lead: false,
            },
            BookPreviewBlock::Blockquote {
                text: "Typography exists to honor content — never to compete with it across the quiet surface of a page.".to_owned(),
            },
            BookPreviewBlock::Paragraph {
                spans: vec![plain_span(
                    "Toggle the Processed switch in the top bar at any time to compare the original publisher styling against your configured reading preset on the exact same page.",
                )],
                align: None,
                is_chapter_lead: false,
            },
            BookPreviewBlock::Paragraph {
                spans: vec![plain_span(
                    "As evening settled over the stacks, the lamp beside the reading desk threw a soft amber arc across the margins. Page after page turned without flicker, every line sitting cleanly at the same steady baseline so the eye could move without fatigue from the top of the folio to the running footer below.",
                )],
                align: None,
                is_chapter_lead: false,
            },
        ],
        2 => vec![
            BookPreviewBlock::Heading {
                level: 1,
                text: chapter_title.clone(),
                align: None,
            },
            BookPreviewBlock::Paragraph {
                spans: vec![plain_span(
                    "Technical books and essays often interleave narrative prose with structured lists, inline identifiers, and monospace code blocks that must remain legible at compact Kindle viewport widths.",
                )],
                align: None,
                is_chapter_lead: drop_caps,
            },
            BookPreviewBlock::CodeBlock {
                lines: vec![
                    "fn paginate_chapter(blocks: &[Block]) -> Vec<Page> {".to_owned(),
                    "    blocks.iter().fold(Vec::new(), pack_into_viewport)".to_owned(),
                    "}".to_owned(),
                ],
            },
            BookPreviewBlock::ListItem {
                marker: "•".to_owned(),
                spans: vec![plain_span("Lazy per-section EPUB, DOCX, MOBI, and PDF extraction.")],
            },
            BookPreviewBlock::ListItem {
                marker: "•".to_owned(),
                spans: vec![plain_span("Instant 0ms page turns within the loaded chapter.")],
            },
            BookPreviewBlock::HorizontalRule,
            BookPreviewBlock::Paragraph {
                spans: vec![plain_span(
                    "Switching presets or adjusting font size immediately re-paginates only the active chapter right inside the Kindle frame.",
                )],
                align: None,
                is_chapter_lead: false,
            },
        ],
        _ => vec![
            BookPreviewBlock::Heading {
                level: 1,
                text: chapter_title.clone(),
                align: None,
            },
            BookPreviewBlock::Paragraph {
                spans: vec![plain_span(
                    "When everything looks right — cover, typography, line height, drop caps, and margins — close the preview and send the book straight to your Kindle.",
                )],
                align: None,
                is_chapter_lead: drop_caps,
            },
        ],
    };

    let effective_css = if req.apply_processing {
        parse_custom_css_overrides(&req.typography.custom_css)
    } else {
        CustomCssOverrides::default()
    };

    BookPreviewOutput {
        section_index,
        total_sections: sections.len(),
        sections,
        book_title,
        is_pdf_print_replica: false,
        is_fixed_layout: false,
        processing_badges: badges,
        content: BookPreviewContent::Reflow {
            chapter_title,
            blocks,
            effective_css,
            publisher_sans: false,
            applied_drop_caps: drop_caps,
        },
    }
}
