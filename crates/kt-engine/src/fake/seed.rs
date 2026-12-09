//! Sample library seeding and extra virtual source creation for Fake UI mode.

use super::covers::{fake_meta_key, generate_fake_cover};
use kt_core::{
    model::{Book, BookOverrides, Status},
    settings::Settings,
};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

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
            split_volume_count: None,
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
            split_volume_count: None,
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
            split_volume_count: None,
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
            split_volume_count: None,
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
            split_volume_count: None,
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
            split_volume_count: None,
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
