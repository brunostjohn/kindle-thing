use super::*;
use std::fs;

#[test]
fn parses_deduplicates_sorts_and_exports_kindle_clippings() {
    let raw = "\u{FEFF}Dune (Dune Chronicles, Book 1) (Frank Herbert)\r\n\
- Your Highlight on page 12 | Location 210-212 | Added on Monday, January 1, 2026 9:00:00 AM\r\n\
\r\n\
Fear is the mind-killer.\r\n\
==========\r\n\
Dune (Dune Chronicles, Book 1) (Frank Herbert)\r\n\
- Your Highlight on page 12 | Location 210-215 | Added on Monday, January 1, 2026 9:01:00 AM\r\n\
\r\n\
Fear is the mind-killer. Fear is the little-death.\r\n\
==========\r\n\
Dune (Dune Chronicles, Book 1) (Frank Herbert)\r\n\
- Your Note on page 12 | Location 215 | Added on Monday, January 1, 2026 9:02:00 AM\r\n\
\r\n\
Litany against fear.\r\n\
==========\r\n\
Der Prozess (Franz Kafka)\r\n\
- Ihre Markierung bei Position 45-48 | Hinzugefügt am Dienstag, 2. Januar 2026\r\n\
\r\n\
Jemand musste Josef K. verleumdet haben.\r\n\
==========\r\n";

    let books = parse_clippings(raw);
    assert_eq!(books.len(), 2);
    assert_eq!(books[0].title, "Der Prozess");
    assert_eq!(books[0].author, "Franz Kafka");
    assert_eq!(books[0].entries.len(), 1);
    assert_eq!(books[0].entries[0].location_start, Some(45));

    assert_eq!(books[1].title, "Dune (Dune Chronicles, Book 1)");
    assert_eq!(books[1].author, "Frank Herbert");
    // Overlapping adjusted highlight at Location 210 deduplicated to the longer revised version!
    assert_eq!(books[1].entries.len(), 2);
    assert_eq!(
        books[1].entries[0].body,
        "Fear is the mind-killer. Fear is the little-death."
    );
    assert_eq!(books[1].entries[1].kind, ClippingKind::Note);

    let md = export_clippings_markdown(&books);
    assert!(md.contains("## Dune (Dune Chronicles, Book 1)"));
    assert!(md.contains("> Fear is the mind-killer. Fear is the little-death."));
    assert!(md.contains("**Note:** Litany against fear."));

    let json = export_clippings_json(&books).unwrap();
    let rt: Vec<BookClippings> = serde_json::from_str(&json).unwrap();
    assert_eq!(rt, books);
}

#[test]
fn exports_readwise_csv_attaching_adjacent_notes_and_escaping_rfc4180() {
    let books = vec![BookClippings {
        title: "Dune, Book 1".into(),
        author: "Frank \"Arrakis\" Herbert".into(),
        entries: vec![
            ClippingEntry {
                book_title: "Dune, Book 1".into(),
                author: "Frank \"Arrakis\" Herbert".into(),
                kind: ClippingKind::Highlight,
                page: Some("12".into()),
                location: Some("210-215".into()),
                location_start: Some(210),
                added_on: Some("Monday, January 1, 2026 9:01:00 AM".into()),
                body: "Fear is the \"mind-killer\".".into(),
            },
            ClippingEntry {
                book_title: "Dune, Book 1".into(),
                author: "Frank \"Arrakis\" Herbert".into(),
                kind: ClippingKind::Note,
                page: Some("12".into()),
                location: Some("215".into()),
                location_start: Some(215),
                added_on: Some("Monday, January 1, 2026 9:02:00 AM".into()),
                body: "Litany against fear.".into(),
            },
            ClippingEntry {
                book_title: "Dune, Book 1".into(),
                author: "Frank \"Arrakis\" Herbert".into(),
                kind: ClippingKind::Highlight,
                page: Some("20".into()),
                location: Some("300-305".into()),
                location_start: Some(300),
                added_on: None,
                body: "The spice must flow.".into(),
            },
            ClippingEntry {
                book_title: "Dune, Book 1".into(),
                author: "Frank \"Arrakis\" Herbert".into(),
                kind: ClippingKind::Note,
                page: Some("20".into()),
                location: Some("308".into()),
                location_start: Some(308),
                added_on: None,
                body: "Nearby note within 5 locations.".into(),
            },
            ClippingEntry {
                book_title: "Dune, Book 1".into(),
                author: "Frank \"Arrakis\" Herbert".into(),
                kind: ClippingKind::Bookmark,
                page: Some("25".into()),
                location: Some("400".into()),
                location_start: Some(400),
                added_on: None,
                body: String::new(),
            },
            ClippingEntry {
                book_title: "Dune, Book 1".into(),
                author: "Frank \"Arrakis\" Herbert".into(),
                kind: ClippingKind::Note,
                page: Some("50".into()),
                location: Some("900".into()),
                location_start: Some(900),
                added_on: None,
                body: "Standalone note far from highlights.".into(),
            },
        ],
    }];

    let csv = export_clippings_readwise_csv(&books);
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines[0], "Highlight,Title,Author,URL,Note,Location,Date");
    // 3 data rows: highlight+attached note, highlight+nearby note, standalone note (bookmark skipped)
    assert_eq!(lines.len(), 4);

    assert_eq!(
        lines[1],
        "\"Fear is the \"\"mind-killer\"\".\",\"Dune, Book 1\",\"Frank \"\"Arrakis\"\" Herbert\",,Litany against fear.,210-215,\"Monday, January 1, 2026 9:01:00 AM\""
    );
    assert_eq!(
        lines[2],
        "The spice must flow.,\"Dune, Book 1\",\"Frank \"\"Arrakis\"\" Herbert\",,Nearby note within 5 locations.,300-305,"
    );
    assert_eq!(
        lines[3],
        "Standalone note far from highlights.,\"Dune, Book 1\",\"Frank \"\"Arrakis\"\" Herbert\",,,900,"
    );
}

#[test]
fn filters_clippings_multi_token_case_insensitive() {
    let books = vec![
        BookClippings {
            title: "Dune".into(),
            author: "Frank Herbert".into(),
            entries: vec![
                ClippingEntry {
                    book_title: "Dune".into(),
                    author: "Frank Herbert".into(),
                    kind: ClippingKind::Highlight,
                    page: None,
                    location: Some("210".into()),
                    location_start: Some(210),
                    added_on: None,
                    body: "Fear is the mind-killer.".into(),
                },
                ClippingEntry {
                    book_title: "Dune".into(),
                    author: "Frank Herbert".into(),
                    kind: ClippingKind::Highlight,
                    page: None,
                    location: Some("300".into()),
                    location_start: Some(300),
                    added_on: None,
                    body: "The spice must flow.".into(),
                },
            ],
        },
        BookClippings {
            title: "Der Prozess".into(),
            author: "Franz Kafka".into(),
            entries: vec![ClippingEntry {
                book_title: "Der Prozess".into(),
                author: "Franz Kafka".into(),
                kind: ClippingKind::Highlight,
                page: None,
                location: Some("45".into()),
                location_start: Some(45),
                added_on: None,
                body: "Jemand musste Josef K. verleumdet haben.".into(),
            }],
        },
    ];

    assert_eq!(filter_clippings(&books, "").len(), 2);
    assert_eq!(filter_clippings(&books, "   ").len(), 2);

    // Matching book title keeps all entries in that book
    let by_title = filter_clippings(&books, "DUNE");
    assert_eq!(by_title.len(), 1);
    assert_eq!(by_title[0].entries.len(), 2);

    // Multi-token across author + highlight body narrows entries
    let narrow = filter_clippings(&books, "herbert SPICE");
    assert_eq!(narrow.len(), 1);
    assert_eq!(narrow[0].entries.len(), 1);
    assert_eq!(narrow[0].entries[0].body, "The spice must flow.");

    // Body-only match across another book
    let by_body = filter_clippings(&books, "josef verleumdet");
    assert_eq!(by_body.len(), 1);
    assert_eq!(by_body[0].title, "Der Prozess");

    assert!(filter_clippings(&books, "herbert kafka").is_empty());
}

#[test]
fn exports_clippings_to_dir_writes_md_json_and_readwise_csv() {
    let raw = "Dune (Frank Herbert)\r\n\
- Your Highlight on page 12 | Location 210-215 | Added on Monday, January 1, 2026 9:01:00 AM\r\n\
\r\n\
Fear is the mind-killer.\r\n\
==========\r\n\
Dune (Frank Herbert)\r\n\
- Your Note on page 12 | Location 215 | Added on Monday, January 1, 2026 9:02:00 AM\r\n\
\r\n\
Litany against fear.\r\n\
==========\r\n";

    let books = parse_clippings(raw);
    let dir = std::env::temp_dir().join(format!("kt-clippings-export-{}", uuid::Uuid::new_v4()));
    let md_path = export_clippings_to_dir(&books, &dir).unwrap();

    assert_eq!(md_path, dir.join("kindle-clippings.md"));
    assert!(dir.join("kindle-clippings.md").is_file());
    assert!(dir.join("kindle-clippings.json").is_file());
    let readwise_path = dir.join("Kindle Highlights (Readwise).csv");
    assert!(readwise_path.is_file());

    let csv = fs::read_to_string(&readwise_path).unwrap();
    assert!(csv.starts_with("Highlight,Title,Author,URL,Note,Location,Date\n"));
    assert!(
        csv.contains("Fear is the mind-killer.,Dune,Frank Herbert,,Litany against fear.,210-215,")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn strips_mid_file_bom_preserves_embedded_equals_and_keeps_distant_substrings() {
    let raw = "\u{FEFF}Dune (Frank Herbert)\r\n\
- Your Highlight on page 10 | Location 100-105 | Added on Monday, January 1, 2026 9:01:00 AM\r\n\
\r\n\
Header line ========== still part of highlight.\r\n\
==========\r\n\
\u{FEFF}Dune (Frank Herbert)\r\n\
- Your Highlight on page 90 | Location 900-905 | Added on Monday, January 1, 2026 9:05:00 AM\r\n\
\r\n\
still part of highlight.\r\n\
==========\r\n";

    let books = parse_clippings(raw);
    assert_eq!(books.len(), 1);
    assert_eq!(books[0].title, "Dune");
    // Both highlights must survive because location 100 and 900 are >50 apart,
    // and embedded `==========` inside text must not split the clipping.
    assert_eq!(books[0].entries.len(), 2);
    assert!(books[0].entries[0].body.contains("=========="));
    assert_eq!(books[0].entries[1].body, "still part of highlight.");
}
