//! Synthetic Calibre library scanning for Fake UI mode.

use super::covers::generate_fake_cover;
use crate::{
    calibre::{CalibreBookEntry, is_calibre_library_root, scan_calibre_library},
    event::{Event, emit},
};
use async_channel::Sender;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(super) fn handle_scan_calibre_library(
    root: &Path,
    events: &Sender<Event>,
    scan_id: u64,
    lib_root: PathBuf,
) {
    let books = if is_calibre_library_root(&lib_root)
        && let Ok(real_books) = scan_calibre_library(&lib_root, |_, _| {})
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
            let cov = generate_fake_cover(&covers_dir.join(format!("calibre-{idx}.png")), idx + 2);
            CalibreBookEntry {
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
            list.push(CalibreBookEntry {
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
                    .or_else(|| generate_fake_cover(&covers_dir.join("calibre-0.png"), 1)),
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
        events,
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
