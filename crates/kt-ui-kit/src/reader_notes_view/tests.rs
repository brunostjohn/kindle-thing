use super::highlights::format_clipping_location;
use super::vocab::format_vocab_citation;
use super::*;
use kt_device::clippings::{BookClippings, ClippingEntry, ClippingKind};
use kt_device::vocab::VocabEntry;

fn sample_vocab() -> [VocabEntry; 3] {
    [
        VocabEntry {
            id: "en:ephemeral".to_owned(),
            word: "ephemeral".to_owned(),
            stem: "ephemeral".to_owned(),
            lang: "en".to_owned(),
            usage: "The ephemeral beauty of desert dawn.".to_owned(),
            book_title: "Dune".to_owned(),
            authors: "Frank Herbert".to_owned(),
            timestamp_ms: 1_704_099_600_000,
            mastered: true,
        },
        VocabEntry {
            id: "en:running".to_owned(),
            word: "running".to_owned(),
            stem: "run".to_owned(),
            lang: "en".to_owned(),
            usage: "Bilbo was running down the lane.".to_owned(),
            book_title: "The Hobbit".to_owned(),
            authors: "J. R. R. Tolkien".to_owned(),
            timestamp_ms: 1_704_099_200_000,
            mastered: false,
        },
        VocabEntry {
            id: "ja:無常".to_owned(),
            word: "無常".to_owned(),
            stem: "無常".to_owned(),
            lang: "ja".to_owned(),
            usage: "世の無常を感じる。".to_owned(),
            book_title: "方丈記".to_owned(),
            authors: "鴨長明".to_owned(),
            timestamp_ms: 0,
            mastered: false,
        },
    ]
}

#[::core::prelude::v1::test]
fn filters_vocab_by_query_and_mastery_status() {
    let entries = sample_vocab();
    assert_eq!(vocab_status_counts(&entries), (3, 2, 1));

    assert_eq!(
        filtered_vocab_indices(&entries, "", VocabFilter::All),
        [0, 1, 2]
    );
    assert_eq!(
        filtered_vocab_indices(&entries, "", VocabFilter::Learning),
        [1, 2]
    );
    assert_eq!(
        filtered_vocab_indices(&entries, "", VocabFilter::Mastered),
        [0]
    );

    // Multi-token search combined with status filter
    assert_eq!(
        filtered_vocab_indices(&entries, "en", VocabFilter::Learning),
        [1]
    );
    assert_eq!(
        filtered_vocab_indices(&entries, "herbert dune", VocabFilter::Mastered),
        [0]
    );
    assert!(filtered_vocab_indices(&entries, "herbert dune", VocabFilter::Learning).is_empty());
    assert_eq!(
        filtered_vocab_indices(&entries, "ja 無常", VocabFilter::All),
        [2]
    );
}

#[::core::prelude::v1::test]
fn counts_total_clippings_across_books() {
    assert_eq!(total_clippings_count(&[]), 0);

    let books = [
        BookClippings {
            title: "Dune".to_owned(),
            author: "Frank Herbert".to_owned(),
            entries: vec![
                ClippingEntry {
                    book_title: "Dune".to_owned(),
                    author: "Frank Herbert".to_owned(),
                    kind: ClippingKind::Highlight,
                    page: Some("12".to_owned()),
                    location: Some("210-215".to_owned()),
                    location_start: Some(210),
                    added_on: None,
                    body: "Fear is the mind-killer.".to_owned(),
                },
                ClippingEntry {
                    book_title: "Dune".to_owned(),
                    author: "Frank Herbert".to_owned(),
                    kind: ClippingKind::Note,
                    page: Some("12".to_owned()),
                    location: Some("215".to_owned()),
                    location_start: Some(215),
                    added_on: None,
                    body: "Litany.".to_owned(),
                },
            ],
        },
        BookClippings {
            title: "The Hobbit".to_owned(),
            author: "J. R. R. Tolkien".to_owned(),
            entries: vec![ClippingEntry {
                book_title: "The Hobbit".to_owned(),
                author: "J. R. R. Tolkien".to_owned(),
                kind: ClippingKind::Bookmark,
                page: None,
                location: Some("42".to_owned()),
                location_start: Some(42),
                added_on: None,
                body: String::new(),
            }],
        },
    ];

    assert_eq!(total_clippings_count(&books), 3);
    assert_eq!(
        format_clipping_location(&books[0].entries[0]),
        "Page 12 · Location 210-215"
    );
    assert_eq!(
        format_clipping_location(&books[1].entries[0]),
        "Location 42"
    );
}

#[::core::prelude::v1::test]
fn formats_vocab_citations_with_iso_dates() {
    let entries = sample_vocab();
    assert_eq!(
        format_vocab_citation(&entries[0]),
        "Dune · Frank Herbert · 2024-01-01T09:00:00Z"
    );
    assert_eq!(format_vocab_citation(&entries[2]), "方丈記 · 鴨長明");
}
