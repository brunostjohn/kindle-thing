use super::{
    RemoteDeviceIndex, book_matches_tokens, matches_remote_device_books, preset_matches_tokens,
    search_tokens,
};
use crate::{
    engine::{
        device::RemoteBookEntry,
        typography::{ReadingPreset, TypographyConfig},
    },
    model::Book,
    settings::SavedTypographyPreset,
};
use std::path::PathBuf;

#[test]
fn book_and_preset_search_support_multi_token_matching() {
    let mut book = Book::new(PathBuf::from("/tmp/dune.epub"));
    book.kind = "book".into();
    book.title = "Dune".into();
    book.author = "Frank Herbert".into();
    book.series = "Dune Chronicles".into();
    book.isbn = "9780441172719".into();
    book.asin = "B00B7NPRY8".into();
    book.publisher = "Ace Books".into();
    book.language = "en".into();
    book.tags = vec!["Science Fiction".into(), "Space Opera".into()];

    assert!(book_matches_tokens(&book, Some("Classic Novel"), &[]));
    assert!(book_matches_tokens(
        &book,
        Some("Classic Novel"),
        &search_tokens("frank novel")
    ));
    assert!(book_matches_tokens(
        &book,
        None,
        &search_tokens("b00b7npry8 chronicles")
    ));
    assert!(book_matches_tokens(
        &book,
        None,
        &search_tokens("ace opera")
    ));
    assert!(book_matches_tokens(
        &book,
        None,
        &search_tokens("science en")
    ));
    assert!(!book_matches_tokens(
        &book,
        Some("Classic Novel"),
        &search_tokens("frank manga")
    ));
    assert!(!book_matches_tokens(
        &book,
        None,
        &search_tokens("ace fantasy")
    ));

    let preset = SavedTypographyPreset::new(
        "Late Night Sci-Fi",
        TypographyConfig::from_preset(ReadingPreset::Novel),
    );
    assert!(preset_matches_tokens(
        &preset,
        &search_tokens("night novel")
    ));
    assert!(!preset_matches_tokens(&preset, &search_tokens("technical")));
}

#[test]
fn matches_remote_device_books_handles_asin_title_author_filename_and_empty_guards() {
    let remote = vec![
        RemoteBookEntry {
            handle: 1,
            filename: "Dune-0123456789abcdef.kfx".into(),
            size: 1024,
            relative_path: "Frank Herbert/Dune-0123456789abcdef.kfx".into(),
            title: "Dune".into(),
            author: "Herbert, Frank".into(),
            format: "KFX".into(),
            asin: Some("B00B7NPRY8".into()),
            hash_prefix: Some("0123456789abcdef".into()),
            cover_jpeg: None,
            ..Default::default()
        },
        RemoteBookEntry {
            handle: 2,
            filename: "The_Hobbit-fedcba9876543210.kfx".into(),
            size: 2048,
            relative_path: "The_Hobbit-fedcba9876543210.kfx".into(),
            title: String::new(),
            author: String::new(),
            format: "KFX".into(),
            asin: None,
            hash_prefix: Some("fedcba9876543210".into()),
            cover_jpeg: None,
            ..Default::default()
        },
        RemoteBookEntry {
            handle: 3,
            filename: "Foundation.kfx".into(),
            size: 1500,
            relative_path: "Foundation.kfx".into(),
            title: "Foundation".into(),
            author: "Isaac Asimov".into(),
            format: "KFX".into(),
            asin: None,
            hash_prefix: None,
            cover_jpeg: None,
            ..Default::default()
        },
    ];

    // ASIN match (case-insensitive & even if title differs)
    assert!(matches_remote_device_books(
        "Dune (Deluxe Edition)",
        "Someone Else",
        "b00b7npry8",
        &remote
    ));

    // Title + author match across "First Last" vs "Last, First"
    assert!(matches_remote_device_books(
        "Dune!",
        "Frank Herbert",
        "",
        &remote
    ));

    // Filename stem fallback when remote title is empty (stripping Kindle Thing hash suffix)
    assert!(matches_remote_device_books(
        "The Hobbit",
        "J. R. R. Tolkien",
        "",
        &remote
    ));

    // Non-match when same title has a different author
    assert!(!matches_remote_device_books(
        "Foundation",
        "Jane Doe",
        "",
        &remote
    ));
    assert!(!matches_remote_device_books(
        "Dune",
        "Brian Herbert",
        "",
        &remote
    ));

    // Empty guards
    assert!(!matches_remote_device_books("", "", "", &remote));
    assert!(!matches_remote_device_books(
        "Dune",
        "Frank Herbert",
        "B00B7NPRY8",
        &[]
    ));

    // Matches formatted PrefixSeries and SuffixSeries KFX titles on Kindle
    let series_remote = vec![
        RemoteBookEntry {
            handle: 10,
            filename: "The Stormlight Archive 01 - The Way of Kings-aaaaaaaaaaaaaaaa.kfx".into(),
            size: 2048,
            relative_path: "The Stormlight Archive 01 - The Way of Kings-aaaaaaaaaaaaaaaa.kfx"
                .into(),
            title: "The Stormlight Archive 01 - The Way of Kings".into(),
            author: "Brandon Sanderson".into(),
            format: "KFX".into(),
            asin: None,
            hash_prefix: None,
            cover_jpeg: None,
            ..Default::default()
        },
        RemoteBookEntry {
            handle: 11,
            filename: "Words of Radiance (The Stormlight Archive #2)-bbbbbbbbbbbbbbbb.kfx".into(),
            size: 2048,
            relative_path: "Words of Radiance (The Stormlight Archive #2)-bbbbbbbbbbbbbbbb.kfx"
                .into(),
            title: "Words of Radiance (The Stormlight Archive #2)".into(),
            author: "Brandon Sanderson".into(),
            format: "KFX".into(),
            asin: None,
            hash_prefix: None,
            cover_jpeg: None,
            ..Default::default()
        },
    ];
    let idx = RemoteDeviceIndex::from_books(&series_remote);
    assert!(idx.matches_with_series(
        "The Way of Kings",
        "Brandon Sanderson",
        "",
        "The Stormlight Archive",
        "1",
    ));
    assert!(idx.matches_with_series(
        "Words of Radiance",
        "Brandon Sanderson",
        "",
        "The Stormlight Archive",
        "2",
    ));
    assert!(!idx.matches_with_series(
        "Oathbringer",
        "Brandon Sanderson",
        "",
        "The Stormlight Archive",
        "3",
    ));

    // Queue search also matches series_index tokens (`#3` and `3`)
    let mut s_book = Book::new(PathBuf::from("/tmp/oath.epub"));
    s_book.kind = "book".into();
    s_book.title = "Oathbringer".into();
    s_book.series = "The Stormlight Archive".into();
    s_book.series_index = "03.0".into();
    assert!(book_matches_tokens(
        &s_book,
        None,
        &search_tokens("stormlight #3")
    ));
    assert!(book_matches_tokens(
        &s_book,
        None,
        &search_tokens("stormlight 3")
    ));
    assert!(!book_matches_tokens(
        &s_book,
        None,
        &search_tokens("stormlight #4")
    ));
}
