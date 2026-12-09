use crate::{extract_series_from_text, parse_filename_metadata};

#[test]
fn parses_filename_metadata_for_books_and_scanlations() {
    let p1 = parse_filename_metadata(
        "Frank Herbert - Dune Chronicles #03 - Children of Dune (1976) [Digital]",
    );
    assert_eq!(p1.author, "Frank Herbert");
    assert_eq!(p1.author_sort, "Herbert, Frank");
    assert_eq!(p1.series, "Dune Chronicles");
    assert_eq!(p1.series_index, "3");
    assert_eq!(p1.title, "Children of Dune");
    assert_eq!(p1.sort_title, "Children of Dune");
    assert_eq!(p1.year, "1976");

    let p2 = parse_filename_metadata(
        "J._R._R._Tolkien_-_The_Lord_of_the_Rings_02_-_The_Two_Towers_(1954)_[Retail]",
    );
    assert_eq!(p2.author, "J. R. R. Tolkien");
    assert_eq!(p2.author_sort, "Tolkien, J. R. R.");
    assert_eq!(p2.series, "The Lord of the Rings");
    assert_eq!(p2.series_index, "2");
    assert_eq!(p2.title, "The Two Towers");
    assert_eq!(p2.sort_title, "Two Towers, The");
    assert_eq!(p2.year, "1954");

    let p3 = parse_filename_metadata("Frank Herbert - Dune (1965)");
    assert_eq!(p3.author, "Frank Herbert");
    assert_eq!(p3.title, "Dune");
    assert_eq!(p3.series, "");
    assert_eq!(p3.series_index, "");
    assert_eq!(p3.year, "1965");

    let p4 = parse_filename_metadata(
        "[danke-Empire] Berserk v03 (2019) (Digital) [1r0n] (c2c) (v2) (Fixed)",
    );
    assert_eq!(p4.title, "Berserk v03");
    assert_eq!(p4.series, "Berserk");
    assert_eq!(p4.series_index, "3");
    assert_eq!(p4.year, "2019");
    assert_eq!(p4.author, "");

    for (raw, exp_series, exp_idx) in [
        ("One Piece Vol. 12 [1r0n]", "One Piece", "12"),
        ("Chainsaw Man Vol 3 (Retail)", "Chainsaw Man", "3"),
        ("Chainsaw Man #04 (2020)", "Chainsaw Man", "4"),
        ("Vinland Saga Tome 5", "Vinland Saga", "5"),
        ("Mistborn Book 2", "Mistborn", "2"),
        ("Made in Abyss v1.5 [Digital]", "Made in Abyss", "1.5"),
        ("Berserk - Vol. 07", "Berserk", "7"),
    ] {
        let parsed = parse_filename_metadata(raw);
        assert_eq!(parsed.series, exp_series, "series mismatch for {raw}");
        assert_eq!(parsed.series_index, exp_idx, "index mismatch for {raw}");
        assert!(!parsed.title.is_empty(), "empty title for {raw}");
    }

    // Numeric titles must not be misparsed as years or series numbers
    let orwell = parse_filename_metadata("George Orwell - 1984");
    assert_eq!(orwell.author, "George Orwell");
    assert_eq!(orwell.title, "1984");
    assert_eq!(orwell.year, "");
    assert_eq!(orwell.series, "");

    let bradbury = parse_filename_metadata("Fahrenheit 451");
    assert_eq!(bradbury.title, "Fahrenheit 451");
    assert_eq!(bradbury.series, "");
    assert_eq!(bradbury.series_index, "");
}

#[test]
fn parses_parenthetical_bracket_and_multi_segment_series_filenames() {
    let cases = [
        (
            "The Way of Kings (The Stormlight Archive, Book 1)",
            "The Way of Kings",
            "",
            "The Stormlight Archive",
            "1",
        ),
        (
            "Words of Radiance (The Stormlight Archive #2)",
            "Words of Radiance",
            "",
            "The Stormlight Archive",
            "2",
        ),
        (
            "Edgedancer (The Stormlight Archive #2.5)",
            "Edgedancer",
            "",
            "The Stormlight Archive",
            "2.5",
        ),
        (
            "Brandon Sanderson - Oathbringer (The Stormlight Archive, Book 3) [Retail]",
            "Oathbringer",
            "Brandon Sanderson",
            "The Stormlight Archive",
            "3",
        ),
        (
            "The Final Empire [Mistborn 01] (2006)",
            "The Final Empire",
            "",
            "Mistborn",
            "1",
        ),
        (
            "Dune Chronicles - 02 - Dune Messiah",
            "Dune Messiah",
            "",
            "Dune Chronicles",
            "2",
        ),
        (
            "Frank Herbert - Dune Chronicles - Book 3 - Children of Dune",
            "Children of Dune",
            "Frank Herbert",
            "Dune Chronicles",
            "3",
        ),
        (
            "Mistborn 01 - The Final Empire",
            "The Final Empire",
            "",
            "Mistborn",
            "1",
        ),
        (
            "The Way of Kings (Book One of The Stormlight Archive)",
            "The Way of Kings",
            "",
            "The Stormlight Archive",
            "1",
        ),
    ];
    for (raw, exp_title, exp_author, exp_series, exp_idx) in cases {
        let parsed = parse_filename_metadata(raw);
        assert_eq!(parsed.title, exp_title, "title for {raw}");
        assert_eq!(parsed.author, exp_author, "author for {raw}");
        assert_eq!(parsed.series, exp_series, "series for {raw}");
        assert_eq!(parsed.series_index, exp_idx, "index for {raw}");
    }

    assert_eq!(
        extract_series_from_text("The Way of Kings: Book One of the Stormlight Archive"),
        Some(("the Stormlight Archive".into(), "1".into()))
    );
    assert_eq!(
        extract_series_from_text("The Stormlight Archive: Book 1"),
        Some(("The Stormlight Archive".into(), "1".into()))
    );
    assert_eq!(extract_series_from_text("Fahrenheit 451"), None);
    assert_eq!(extract_series_from_text("1984"), None);
}
