use super::*;

fn make_entry(
    filename: &str,
    title: &str,
    author: &str,
    series: &str,
    series_index: &str,
    format: &str,
    is_drm_protected: bool,
) -> RemoteBookEntry {
    RemoteBookEntry {
        filename: filename.to_owned(),
        relative_path: filename.to_owned(),
        documents_path: format!("Kindle Thing/{filename}"),
        in_kindle_thing: true,
        title: title.to_owned(),
        author: author.to_owned(),
        series: series.to_owned(),
        series_index: series_index.to_owned(),
        format: format.to_owned(),
        is_drm_protected,
        ..RemoteBookEntry::default()
    }
}

#[test]
fn groups_ungrouped_manga_volumes_sorted_naturally() {
    let books = vec![
        make_entry(
            "Death Note 07.kfx",
            "Death Note 07",
            "",
            "",
            "",
            "KFX",
            false,
        ),
        make_entry(
            "Death Note 01.kfx",
            "Death Note 01",
            "Tsugumi Ohba",
            "",
            "",
            "KFX",
            false,
        ),
        make_entry(
            "Death Note 02.kfx",
            "Death Note 02",
            "Tsugumi Ohba",
            "",
            "",
            "KFX",
            false,
        ),
    ];

    let plan = build_auto_group_plan(&books, SeriesTitleFormat::SortOnly);
    assert_eq!(plan.skipped_non_kfx, 0);
    assert_eq!(plan.skipped_drm, 0);
    assert_eq!(plan.already_grouped, 0);
    assert_eq!(plan.proposals.len(), 1);

    let prop = &plan.proposals[0];
    assert!(prop.enabled);
    assert_eq!(prop.series_name, "Death Note");
    assert_eq!(prop.author, "Tsugumi Ohba");
    let indices: Vec<&str> = prop
        .members
        .iter()
        .map(|m| m.proposed_index.as_str())
        .collect();
    assert_eq!(indices, vec!["1", "2", "7"]);
    assert_eq!(prop.members[0].patch.author, None);
    assert_eq!(prop.members[1].patch.author, None);
    assert_eq!(
        prop.members[2].patch.author.as_deref(),
        Some("Tsugumi Ohba")
    );

    let patches = collect_selected_patches(&plan);
    assert_eq!(patches.len(), 3);
    assert_eq!(patches[0].0, "Kindle Thing/Death Note 01.kfx");
    assert_eq!(patches[2].1.series_index.as_deref(), Some("7"));
}

#[test]
fn skips_already_grouped_series() {
    let books = vec![
        make_entry(
            "Berserk 01.kfx",
            "Berserk 01",
            "Kentaro Miura",
            "Berserk",
            "1",
            "KFX",
            false,
        ),
        make_entry(
            "Berserk 02.kfx",
            "Berserk 02",
            "Kentaro Miura",
            "Berserk",
            "02",
            "KFX",
            false,
        ),
    ];

    let plan = build_auto_group_plan(&books, SeriesTitleFormat::PrefixSeries);
    assert!(plan.proposals.is_empty());
    assert_eq!(plan.already_grouped, 2);
}

#[test]
fn skips_drm_kfx_and_non_kfx_formats() {
    let books = vec![
        make_entry(
            "Dune (Book 1).kfx",
            "Dune (Book 1)",
            "Frank Herbert",
            "",
            "",
            "KFX",
            true,
        ),
        make_entry(
            "Dune (Book 2).kfx",
            "Dune (Book 2)",
            "Frank Herbert",
            "",
            "",
            "KFX",
            false,
        ),
        make_entry(
            "Dune (Book 3).mobi",
            "Dune (Book 3)",
            "Frank Herbert",
            "",
            "",
            "MOBI",
            false,
        ),
        make_entry(
            "Dune (Book 4).epub",
            "Dune (Book 4)",
            "Frank Herbert",
            "",
            "",
            "EPUB",
            false,
        ),
    ];

    let plan = build_auto_group_plan(&books, SeriesTitleFormat::SortOnly);
    assert_eq!(plan.skipped_drm, 1);
    assert_eq!(plan.skipped_non_kfx, 2);
    assert!(plan.proposals.is_empty());
}

#[test]
fn never_falsely_groups_standalone_numeric_books() {
    let books = vec![
        make_entry("1984.kfx", "1984", "George Orwell", "", "", "KFX", false),
        make_entry(
            "2001 A Space Odyssey.kfx",
            "2001 A Space Odyssey",
            "Arthur C. Clarke",
            "",
            "",
            "KFX",
            false,
        ),
        make_entry(
            "Fahrenheit 451.kfx",
            "Fahrenheit 451",
            "Ray Bradbury",
            "",
            "",
            "KFX",
            false,
        ),
    ];

    let plan = build_auto_group_plan(&books, SeriesTitleFormat::PrefixSeries);
    assert!(plan.proposals.is_empty());
    assert_eq!(plan.already_grouped, 0);
    assert_eq!(plan.skipped_drm, 0);
    assert_eq!(plan.skipped_non_kfx, 0);
}

#[test]
fn handles_parenthetical_book_markers_and_disabled_proposals() {
    let books = vec![
        make_entry(
            "Dune (Book 1).kfx",
            "Dune (Book 1)",
            "Frank Herbert",
            "",
            "",
            "KFX",
            false,
        ),
        make_entry(
            "Dune (Book 2).kfx",
            "Dune (Book 2)",
            "Frank Herbert",
            "",
            "",
            "KFX",
            false,
        ),
    ];

    let mut plan = build_auto_group_plan(&books, SeriesTitleFormat::SortOnly);
    assert_eq!(plan.proposals.len(), 1);
    assert_eq!(plan.proposals[0].series_name, "Dune");
    assert_eq!(plan.proposals[0].members[0].proposed_index, "1");
    assert_eq!(plan.proposals[0].members[1].proposed_index, "2");

    plan.proposals[0].enabled = false;
    assert!(collect_selected_patches(&plan).is_empty());
}

#[test]
fn groups_comma_vol_subtitle_manga_and_hyphen_slugs() {
    let books = vec![
        make_entry(
            "Chainsaw-Man-01.kfx",
            "Chainsaw Man, Vol. 01: Dog & Chainsaw",
            "Tatsuki Fujimoto",
            "",
            "",
            "KFX",
            false,
        ),
        make_entry(
            "Chainsaw-Man-02.kfx",
            "Chainsaw Man, Vol. 02: Chainsaw vs. Bat",
            "Tatsuki Fujimoto",
            "",
            "",
            "KFX",
            false,
        ),
        make_entry(
            "Chainsaw-Man-07.kfx",
            "",
            "Tatsuki Fujimoto",
            "",
            "",
            "KFX",
            false,
        ),
    ];

    let plan = build_auto_group_plan(&books, SeriesTitleFormat::PrefixSeries);
    assert_eq!(plan.proposals.len(), 1);
    assert_eq!(plan.proposals[0].series_name, "Chainsaw Man");
    let indices: Vec<&str> = plan.proposals[0]
        .members
        .iter()
        .map(|m| m.proposed_index.as_str())
        .collect();
    assert_eq!(indices, vec!["1", "2", "7"]);
}
