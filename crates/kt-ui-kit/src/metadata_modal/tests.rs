use super::*;
use kt_core::{
    model::{Book, Status},
    settings::ComicPanelMode,
};
use kt_metadata::MetadataCandidate;
use std::path::PathBuf;

fn make_book(id: &str, title: &str, kind: &str) -> Book {
    let mut book = Book::new(PathBuf::from(format!("/tmp/{id}.epub")));
    book.id = id.to_owned();
    book.title = title.to_owned();
    book.kind = kind.to_owned();
    book.status = Status::Ready;
    book.output = Some(PathBuf::from(format!("/tmp/{id}.kfx")));
    book.output_bytes = 4096;
    book
}

fn sample_candidate() -> MetadataCandidate {
    MetadataCandidate {
        source: "Open Library".to_owned(),
        title: "The Hobbit".to_owned(),
        author: "J. R. R. Tolkien".to_owned(),
        series: "Middle-earth".to_owned(),
        series_index: "1".to_owned(),
        description: "In a hole in the ground there lived a hobbit.".to_owned(),
        publisher: "George Allen & Unwin".to_owned(),
        pub_date: "1937".to_owned(),
        language: "en".to_owned(),
        tags: vec!["Fantasy".to_owned(), "Classic".to_owned()],
        isbn: "978-0-547-92822-7".to_owned(),
        asin: "b007978npg".to_owned(),
        sort_title: "Hobbit, The".to_owned(),
        author_sort: "Tolkien, J. R. R.".to_owned(),
        edition_note: "120 editions".to_owned(),
        cover_url: Some("https://covers.openlibrary.org/b/id/12345-L.jpg".to_owned()),
        score: 96,
    }
}

#[::core::prelude::v1::test]
fn field_selection_defaults_to_all_true_and_toggles_cleanly() {
    let mut fields = MetadataFieldSelection::default();
    assert!(fields.any_selected());
    for key in [
        "title",
        "author",
        "series",
        "description",
        "publisher",
        "pub_date",
        "language",
        "tags",
        "isbn",
        "asin",
        "sorts",
        "cover",
    ] {
        assert!(fields.is_selected(key));
        fields.toggle(key);
        assert!(!fields.is_selected(key));
    }
    assert!(!fields.any_selected());
}

#[::core::prelude::v1::test]
fn apply_candidate_respects_selected_fields_normalizes_ids_and_invalidates_output() {
    let mut book = make_book("b1", "Original Title", "book");
    let cand = sample_candidate();
    let fields = MetadataFieldSelection {
        title: false,
        author: true,
        series: true,
        description: true,
        publisher: false,
        pub_date: true,
        language: true,
        tags: true,
        isbn: true,
        asin: true,
        sorts: true,
        cover: true,
    };

    let cover_url = apply_candidate_to_book(&mut book, &cand, &fields);
    assert_eq!(
        cover_url.as_deref(),
        Some("https://covers.openlibrary.org/b/id/12345-L.jpg")
    );
    // Unchecked fields stayed untouched
    assert_eq!(book.title, "Original Title");
    assert_eq!(book.publisher, "");
    // Checked fields updated & normalized
    assert_eq!(book.author, "J. R. R. Tolkien");
    assert_eq!(book.series, "Middle-earth");
    assert_eq!(book.series_index, "1");
    assert_eq!(book.pub_date, "1937");
    assert_eq!(book.language, "en");
    assert_eq!(book.tags, ["Fantasy", "Classic"]);
    assert_eq!(book.isbn, "9780547928227");
    assert_eq!(book.asin, "B007978NPG");
    assert_eq!(book.sort_title, "Hobbit, The");
    assert_eq!(book.author_sort, "Tolkien, J. R. R.");
    // Stale output invalidated
    assert_eq!(book.status, Status::Queued);
    assert!(book.output.is_none());

    // When cover is unchecked, returns None
    let no_cover = MetadataFieldSelection {
        cover: false,
        ..MetadataFieldSelection::default()
    };
    assert_eq!(apply_candidate_to_book(&mut book, &cand, &no_cover), None);
}

#[::core::prelude::v1::test]
fn build_diff_rows_detects_changes_and_truncates_long_descriptions() {
    let mut book = make_book("b1", "The Hobbit", "book");
    book.author = "Old Author".to_owned();
    let mut cand = sample_candidate();
    cand.description = "Long description ".repeat(20);

    let rows = build_diff_rows(&book, &cand);
    assert_eq!(rows.len(), 12);

    let title_row = rows.iter().find(|r| r.field_key == "title").unwrap();
    assert!(!title_row.changed);

    let author_row = rows.iter().find(|r| r.field_key == "author").unwrap();
    assert!(author_row.changed);
    assert_eq!(author_row.before, "Old Author");
    assert_eq!(author_row.after, "J. R. R. Tolkien");

    let desc_row = rows.iter().find(|r| r.field_key == "description").unwrap();
    assert!(desc_row.changed);
    assert!(desc_row.after.ends_with('…'));
    assert!(desc_row.after.chars().count() <= 121);

    let cover_row = rows.iter().find(|r| r.field_key == "cover").unwrap();
    assert!(cover_row.changed);
}

#[::core::prelude::v1::test]
fn bulk_metadata_auto_numbers_in_queue_order_and_respects_book_vs_comic_fields() {
    let mut c1 = make_book("c1", "Akira 1", "comic");
    c1.direction = "ltr".to_owned();
    let mut b1 = make_book("b1", "Dune", "book");
    b1.typography_preset_id = None;
    let mut c2 = make_book("c2", "Akira 2", "comic");
    c2.direction = "ltr".to_owned();
    let mut completed = make_book("done", "Already Done", "comic");
    completed.status = Status::Complete;
    let mut untouched = make_book("other", "Untouched", "book");
    untouched.author = "Keep Me".to_owned();

    let mut queue = [c1, b1, c2, completed, untouched];
    // Pass target_ids out of queue order to verify numbering still follows queue order!
    let targets = [
        "c2".to_owned(),
        "b1".to_owned(),
        "c1".to_owned(),
        "done".to_owned(),
    ];

    let modified = apply_bulk_metadata_to_books(
        &mut queue,
        &targets,
        Some("Katsuhiro Otomo"),
        Some("Akira"),
        Some(5),
        Some("rtl"),
        Some(ComicPanelMode::GuidedView),
        Some(Some("preset-novel".to_owned())),
    );

    assert_eq!(modified, 3);

    // c1 is first in queue -> vol 5, comic fields applied, preset ignored
    assert_eq!(queue[0].author, "Katsuhiro Otomo");
    assert_eq!(queue[0].author_sort, "Otomo, Katsuhiro");
    assert_eq!(queue[0].series, "Akira");
    assert_eq!(queue[0].series_index, "5");
    assert_eq!(queue[0].direction, "rtl");
    assert_eq!(queue[0].panel_mode, Some(ComicPanelMode::GuidedView));
    assert_eq!(queue[0].typography_preset_id, None);
    assert_eq!(queue[0].status, Status::Queued);
    assert!(queue[0].output.is_none());

    // b1 is second in queue -> vol 6, preset applied, comic panel_mode ignored
    assert_eq!(queue[1].series_index, "6");
    assert_eq!(
        queue[1].typography_preset_id.as_deref(),
        Some("preset-novel")
    );
    assert_eq!(queue[1].panel_mode, None);
    assert_eq!(queue[1].status, Status::Queued);

    // c2 is third in queue -> vol 7
    assert_eq!(queue[2].series_index, "7");
    assert_eq!(queue[2].direction, "rtl");
    assert_eq!(queue[2].panel_mode, Some(ComicPanelMode::GuidedView));

    // Completed book skipped
    assert_eq!(queue[3].status, Status::Complete);
    assert_eq!(queue[3].series_index, "");

    // Non-targeted book untouched
    assert_eq!(queue[4].author, "Keep Me");
    assert_eq!(queue[4].status, Status::Ready);

    // Clearing series in bulk edit also clears stale series_index when auto-number is off
    let cleared = apply_bulk_metadata_to_books(
        &mut queue,
        &["c1".to_owned()],
        None,
        Some(""),
        None,
        None,
        None,
        None,
    );
    assert_eq!(cleared, 1);
    assert_eq!(queue[0].series, "");
    assert_eq!(queue[0].series_index, "");
}
