use super::{TestDir, write_file};
use crate::calibre::{
    CalibreBookEntry, is_calibre_library_root, scan_calibre_library, scan_calibre_library_batched,
    search_calibre_book_indices, search_calibre_books, sort_calibre_books,
};
use std::path::{Path, PathBuf};

#[test]
fn scans_multi_author_library_ignores_caltrash_blocks_escaping_symlink_and_sorts_naturally() {
    let tmp = TestDir::new("scan-lib");
    let lib = tmp.path().join("Calibre Library");
    let outside = tmp.path().join("Outside Secret Book");

    // Standard library marker
    write_file(&lib.join("metadata.db"), b"SQLite format 3\0");

    let make_book = |dir: &Path,
                     title: &str,
                     author: &str,
                     series: Option<(&str, &str)>,
                     ext: &str| {
        let series_xml = match series {
            Some((s, idx)) => format!(
                r#"<meta name="calibre:series" content="{s}"/><meta name="calibre:series_index" content="{idx}"/>"#
            ),
            None => String::new(),
        };
        let opf = format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
    <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
        <dc:title>{title}</dc:title>
        <dc:creator>{author}</dc:creator>
        {series_xml}
    </metadata>
</package>"#
        );
        write_file(&dir.join("metadata.opf"), opf.as_bytes());
        write_file(&dir.join(format!("book.{ext}")), b"dummy-book");
    };

    // Out-of-order multi-author books with numeric volumes 1, 2, 10 and standalone
    make_book(
        &lib.join("Isaac Asimov").join("Foundation 10 (3)"),
        "Foundation and Earth",
        "Isaac Asimov",
        Some(("Foundation", "10")),
        "epub",
    );
    make_book(
        &lib.join("Isaac Asimov").join("Foundation 2 (2)"),
        "Foundation and Empire",
        "Isaac Asimov",
        Some(("Foundation", "2")),
        "epub",
    );
    make_book(
        &lib.join("Isaac Asimov").join("Foundation 1 (1)"),
        "Foundation",
        "Isaac Asimov",
        Some(("Foundation", "1")),
        "epub",
    );
    make_book(
        &lib.join("Frank Herbert").join("Dune (10)"),
        "Dune",
        "Frank Herbert",
        Some(("Dune", "1")),
        "epub",
    );
    make_book(
        &lib.join("Frank Herbert").join("White Plague (11)"),
        "The White Plague",
        "Frank Herbert",
        None,
        "fb2",
    );

    // Hidden .caltrash directory must be ignored
    make_book(
        &lib.join(".caltrash").join("b").join("Deleted Book (99)"),
        "Deleted Book",
        "Frank Herbert",
        None,
        "epub",
    );

    // Outside book targeted by an escaping symlink inside the library
    make_book(&outside, "Escaped Secret", "Aardvark Author", None, "epub");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, lib.join("EscapeLink"))
            .expect("create escaping symlink");
    }

    assert!(is_calibre_library_root(&lib));

    let mut progress_log: Vec<(usize, usize)> = Vec::new();
    let books = scan_calibre_library(&lib, |scanned, total| {
        progress_log.push((scanned, total));
    })
    .expect("scan Calibre library");

    // Verify progress callback is non-empty, monotonic, and ends at (5, 5)
    assert!(!progress_log.is_empty());
    assert_eq!(progress_log.first(), Some(&(0, 5)));
    assert_eq!(progress_log.last(), Some(&(5, 5)));
    for pair in progress_log.windows(2) {
        assert!(pair[0].0 <= pair[1].0);
        assert_eq!(pair[0].1, pair[1].1);
        assert!(pair[1].0 <= pair[1].1);
    }

    // Verify .caltrash and escaping symlink were excluded, and natural sort order holds:
    // Frank Herbert (Dune #1, then standalone The White Plague) -> Isaac Asimov (Foundation #1, #2, #10)
    let titles: Vec<&str> = books.iter().map(|b| b.title.as_str()).collect();
    assert_eq!(
        titles,
        vec![
            "Dune",
            "The White Plague",
            "Foundation",
            "Foundation and Empire",
            "Foundation and Earth",
        ]
    );
}

#[test]
fn detects_library_root_without_metadata_db_via_shallow_probe() {
    let tmp = TestDir::new("shallow-root");
    let lib = tmp.path().join("Partial Library");
    let book_dir = lib.join("Author").join("Book (1)");
    let opf = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
    <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
        <dc:title>Book</dc:title>
    </metadata>
</package>"#;
    write_file(&book_dir.join("metadata.opf"), opf.as_bytes());
    write_file(&book_dir.join("Book.epub"), b"PK\x03\x04");

    assert!(is_calibre_library_root(&lib));
    assert!(!is_calibre_library_root(&tmp.path().join("nonexistent")));
}

#[test]
fn multi_token_search_filters_across_all_fields() {
    let books = vec![
        CalibreBookEntry {
            book_dir: PathBuf::from("/lib/Herbert/Dune (1)"),
            primary_file: PathBuf::from("/lib/Herbert/Dune (1)/Dune.epub"),
            primary_format: "EPUB".into(),
            available_formats: vec![(
                "EPUB".into(),
                PathBuf::from("/lib/Herbert/Dune (1)/Dune.epub"),
            )],
            title: "Dune".into(),
            authors: vec!["Frank Herbert".into()],
            series: Some("Dune Chronicles".into()),
            series_index: Some("1".into()),
            isbn: Some("9780441172719".into()),
            asin: Some("B00B7NPRY8".into()),
            tags: vec!["Science Fiction".into(), "Desert".into()],
            rating: Some(5),
            publisher: Some("Ace Books".into()),
            description: None,
            language: Some("eng".into()),
            sort_title: None,
            cover_path: None,
        },
        CalibreBookEntry {
            book_dir: PathBuf::from("/lib/Asimov/Foundation (2)"),
            primary_file: PathBuf::from("/lib/Asimov/Foundation (2)/Foundation.pdf"),
            primary_format: "PDF".into(),
            available_formats: vec![(
                "PDF".into(),
                PathBuf::from("/lib/Asimov/Foundation (2)/Foundation.pdf"),
            )],
            title: "Foundation".into(),
            authors: vec!["Isaac Asimov".into()],
            series: Some("Foundation Series".into()),
            series_index: Some("1".into()),
            isbn: Some("9780553293357".into()),
            asin: Some("B000FC1PWA".into()),
            tags: vec!["Science Fiction".into(), "Empire".into()],
            rating: Some(5),
            publisher: Some("Bantam Spectra".into()),
            description: None,
            language: Some("eng".into()),
            sort_title: None,
            cover_path: None,
        },
    ];

    // Empty query returns all books
    assert_eq!(search_calibre_books(&books, "   ").len(), 2);

    // Cross-field AND: author + series + tag
    let res = search_calibre_books(&books, "herbert chronicles desert");
    assert_eq!(res.len(), 1);
    assert_eq!(res[0].title, "Dune");

    // ASIN + format
    let res_asin = search_calibre_books(&books, "b000fc1pwa pdf");
    assert_eq!(res_asin.len(), 1);
    assert_eq!(res_asin[0].title, "Foundation");

    // Hyphenated ISBN + publisher
    let res_isbn = search_calibre_books(&books, "978-0-441-17271-9 ace");
    assert_eq!(res_isbn.len(), 1);
    assert_eq!(res_isbn[0].title, "Dune");

    // Tag shared by both narrowed by title
    let res_tag = search_calibre_books(&books, "science fiction");
    assert_eq!(res_tag.len(), 2);

    // Non-matching AND token rejects all
    assert!(search_calibre_books(&books, "herbert empire").is_empty());
}

#[test]
fn incremental_batched_scan_streams_in_chunks_and_matches_full_scan() {
    let tmp = TestDir::new("batched-scan");
    let lib = tmp.path().join("BatchLib");
    for i in 1..=5 {
        let dir = lib
            .join(format!("Author {i}"))
            .join(format!("Book {i} ({i})"));
        let opf = format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Book {i}</dc:title>
    <dc:creator>Author {i}</dc:creator>
  </metadata>
</package>"#
        );
        write_file(&dir.join("metadata.opf"), opf.as_bytes());
        write_file(&dir.join(format!("book-{i}.epub")), b"epub");
    }

    let mut batches = Vec::new();
    let mut collected = Vec::new();
    let total = scan_calibre_library_batched(&lib, 2, |batch, candidates, done| {
        batches.push((batch.len(), candidates, done));
        collected.extend(batch);
    })
    .expect("batched scan");

    assert_eq!(total, 5);
    assert_eq!(batches, vec![(2, 5, false), (2, 5, false), (1, 5, true)]);
    sort_calibre_books(&mut collected);
    assert_eq!(search_calibre_book_indices(&collected, "author 3"), vec![2]);
    assert_eq!(search_calibre_book_indices(&collected, "").len(), 5);
}

#[test]
fn parallel_scan_ordering_and_zero_alloc_search_parity() {
    let tmp = TestDir::new("parallel-calibre");
    let lib = tmp.path().join("ParallelLib");
    for i in 1..=16 {
        let author = if i == 16 {
            "René Descartes"
        } else {
            "Ursula K. Le Guin"
        };
        let title = if i == 16 {
            "Méditations 16"
        } else {
            &format!("Earthsea {i}")
        };
        let dir = lib
            .join(format!("Author {i}"))
            .join(format!("Book {i} ({i})"));
        let opf = format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>{title}</dc:title>
    <dc:creator>{author}</dc:creator>
    <dc:identifier opf:scheme="ISBN" xmlns:opf="http://www.idpf.org/2007/opf">978-0-547-72202-3</dc:identifier>
  </metadata>
</package>"#
        );
        write_file(&dir.join("metadata.opf"), opf.as_bytes());
        write_file(&dir.join(format!("book-{i}.epub")), b"epub");
    }

    let full = scan_calibre_library(&lib, |_, _| {}).expect("parallel full scan");
    let mut batched = Vec::new();
    scan_calibre_library_batched(&lib, 5, |batch, _, _| batched.extend(batch))
        .expect("parallel batched scan");
    sort_calibre_books(&mut batched);

    assert_eq!(full.len(), 16);
    let full_titles: Vec<&str> = full.iter().map(|b| b.title.as_str()).collect();
    let batched_titles: Vec<&str> = batched.iter().map(|b| b.title.as_str()).collect();
    assert_eq!(full_titles, batched_titles);
    // Natural numeric order: Earthsea 2 comes before Earthsea 10
    let pos2 = full_titles.iter().position(|&t| t == "Earthsea 2").unwrap();
    let pos10 = full_titles
        .iter()
        .position(|&t| t == "Earthsea 10")
        .unwrap();
    assert!(pos2 < pos10);

    // Unicode case-insensitive search + hyphenated ISBN search
    let rene = search_calibre_book_indices(&full, "rené MÉDITATIONS");
    assert_eq!(rene.len(), 1);
    assert_eq!(full[rene[0]].title, "Méditations 16");
    assert_eq!(
        search_calibre_book_indices(&full, "978-0-547-72202-3").len(),
        16
    );
}
