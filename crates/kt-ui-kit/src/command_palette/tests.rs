use super::{items::SHORTCUT_SETTINGS, state::ease_out_cubic, *};
use kt_core::{
    model::{Book, Status},
    settings::SavedTypographyPreset,
};
use kt_epub::typography::{ReadingPreset, TypographyConfig};
use std::path::PathBuf;

fn sample_book(id: &str, title: &str, author: &str, kind: &str, status: Status) -> Book {
    let mut book = Book::new(PathBuf::from(format!("/tmp/{id}.epub")));
    book.id = id.to_owned();
    book.title = title.to_owned();
    book.author = author.to_owned();
    book.kind = kind.to_owned();
    book.status = status;
    book.pages = if kind == "comic" { 180 } else { 0 };
    book
}

#[::core::prelude::v1::test]
fn selection_navigation_wraps_cleanly() {
    assert_eq!(step_selection_up(0, 0), 0);
    assert_eq!(step_selection_down(0, 0), 0);

    assert_eq!(step_selection_up(0, 3), 2);
    assert_eq!(step_selection_up(2, 3), 1);
    assert_eq!(step_selection_up(1, 3), 0);
    assert_eq!(step_selection_up(9, 3), 2);

    assert_eq!(step_selection_down(0, 3), 1);
    assert_eq!(step_selection_down(1, 3), 2);
    assert_eq!(step_selection_down(2, 3), 0);
    assert_eq!(step_selection_down(9, 3), 0);
}

#[::core::prelude::v1::test]
fn builds_contextual_commands_for_device_jobs_selection_presets_and_books() {
    let books = [
        sample_book("b1", "Dune", "Frank Herbert", "book", Status::Queued),
        sample_book(
            "c1",
            "Akira Vol. 1",
            "Katsuhiro Otomo",
            "comic",
            Status::Queued,
        ),
        sample_book(
            "done1",
            "Finished Novel",
            "Jane Doe",
            "book",
            Status::Complete,
        ),
    ];
    let presets = [SavedTypographyPreset::new(
        "Classic Novel",
        TypographyConfig::from_preset(ReadingPreset::Novel),
    )];
    let preset_id = presets[0].id.clone();

    let items = build_palette_items(&books, &presets, true, false, 2);
    let actions: Vec<&PaletteAction> = items.iter().map(|item| &item.action).collect();

    assert!(actions.contains(&&PaletteAction::BulkEditSelected));
    assert!(actions.contains(&&PaletteAction::ConvertAndCopyAll));
    assert!(actions.contains(&&PaletteAction::ConvertOnlyAll));
    assert!(!actions.contains(&&PaletteAction::CancelActiveJob));
    assert!(actions.contains(&&PaletteAction::BackupSdrs));
    assert!(actions.contains(&&PaletteAction::LoadHighlightsAndVocab));
    assert!(actions.contains(&&PaletteAction::EditPreset(preset_id)));
    assert!(actions.contains(&&PaletteAction::OpenBookDetails("b1".into())));
    assert!(actions.contains(&&PaletteAction::MatchBookMetadata("b1".into())));
    assert!(actions.contains(&&PaletteAction::PreviewBook("b1".into())));
    assert!(actions.contains(&&PaletteAction::PreviewComicBook("c1".into())));
    // Completed books are not editable, so no MatchBookMetadata action is emitted for done1
    assert!(actions.contains(&&PaletteAction::OpenBookDetails("done1".into())));
    assert!(actions.contains(&&PaletteAction::PreviewBook("done1".into())));
    assert!(!actions.contains(&&PaletteAction::MatchBookMetadata("done1".into())));

    // When device is offline, active job running, and nothing selected:
    let active_items = build_palette_items(&books, &presets, false, true, 0);
    let active_actions: Vec<&PaletteAction> =
        active_items.iter().map(|item| &item.action).collect();
    assert!(!active_actions.contains(&&PaletteAction::BulkEditSelected));
    assert!(active_actions.contains(&&PaletteAction::CancelActiveJob));
    assert!(!active_actions.contains(&&PaletteAction::ConvertAndCopyAll));
    assert!(!active_actions.contains(&&PaletteAction::BackupSdrs));
    assert!(!active_actions.contains(&&PaletteAction::LoadHighlightsAndVocab));
}

#[::core::prelude::v1::test]
fn filters_multi_token_and_ranks_prefix_over_boundary_over_substring() {
    let items = [
        PaletteItem {
            title: "Sandunes".to_owned(),
            subtitle: "Substring match".to_owned(),
            category: "Book",
            shortcut: None,
            action: PaletteAction::OpenBookDetails("sub".into()),
        },
        PaletteItem {
            title: "Children of Dune".to_owned(),
            subtitle: "Word boundary match".to_owned(),
            category: "Book",
            shortcut: None,
            action: PaletteAction::OpenBookDetails("boundary".into()),
        },
        PaletteItem {
            title: "Dune Messiah".to_owned(),
            subtitle: "Prefix match".to_owned(),
            category: "Book",
            shortcut: None,
            action: PaletteAction::OpenBookDetails("prefix".into()),
        },
        PaletteItem {
            title: "Dune".to_owned(),
            subtitle: "Frank Herbert".to_owned(),
            category: "Book",
            shortcut: None,
            action: PaletteAction::OpenBookDetails("exact".into()),
        },
        PaletteItem {
            title: "Open Settings".to_owned(),
            subtitle: "Configure preferences".to_owned(),
            category: "Navigate",
            shortcut: Some(SHORTCUT_SETTINGS),
            action: PaletteAction::OpenSettings,
        },
    ];

    assert_eq!(filter_palette_items(&items, "   ").len(), items.len());

    let ranked = filter_palette_items(&items, "DUNE");
    let ranked_titles: Vec<&str> = ranked.iter().map(|i| i.title.as_str()).collect();
    assert_eq!(
        ranked_titles,
        ["Dune", "Dune Messiah", "Children of Dune", "Sandunes"]
    );

    let multi = filter_palette_items(&items, "herbert book");
    assert_eq!(multi.len(), 1);
    assert_eq!(multi[0].title, "Dune");

    assert!(filter_palette_items(&items, "dune settings").is_empty());
}

#[::core::prelude::v1::test]
fn ease_out_cubic_is_bounded_and_monotonic() {
    assert_eq!(ease_out_cubic(-0.5), 0.0);
    assert_eq!(ease_out_cubic(0.0), 0.0);
    assert_eq!(ease_out_cubic(1.0), 1.0);
    assert_eq!(ease_out_cubic(1.5), 1.0);
    let q1 = ease_out_cubic(0.25);
    let q2 = ease_out_cubic(0.50);
    let q3 = ease_out_cubic(0.75);
    assert!(q1 > 0.25 && q1 < q2 && q2 < q3 && q3 < 1.0);
}
