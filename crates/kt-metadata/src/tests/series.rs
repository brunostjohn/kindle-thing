use crate::{
    compute_author_sort, compute_sort_title, format_series_badge, format_series_display_index,
    format_series_sort_index, normalize_series_index, resolve_series_kfx_metadata,
};
use kt_core::settings::SeriesTitleFormat;

#[test]
fn computes_sort_title_and_author_sort() {
    assert_eq!(compute_sort_title("The Hobbit"), "Hobbit, The");
    assert_eq!(
        compute_sort_title("A Game of Thrones"),
        "Game of Thrones, A"
    );
    assert_eq!(
        compute_sort_title("An American Tragedy"),
        "American Tragedy, An"
    );
    assert_eq!(compute_sort_title("the great gatsby"), "great gatsby, the");
    assert_eq!(compute_sort_title("The"), "The");
    assert_eq!(compute_sort_title("A "), "A");
    assert_eq!(compute_sort_title("Theology"), "Theology");
    assert_eq!(compute_sort_title("日本語"), "日本語");
    assert_eq!(compute_sort_title("   "), "");

    assert_eq!(compute_author_sort("Frank Herbert"), "Herbert, Frank");
    assert_eq!(compute_author_sort("Herbert, Frank"), "Herbert, Frank");
    assert_eq!(compute_author_sort("Plato"), "Plato");
    assert_eq!(
        compute_author_sort("Frank Herbert; Brian Herbert"),
        "Herbert, Frank; Herbert, Brian"
    );
    assert_eq!(compute_author_sort("J. R. R. Tolkien"), "Tolkien, J. R. R.");
    assert_eq!(
        compute_author_sort("Walter M. Miller Jr."),
        "Miller, Walter M. Jr."
    );
}

#[test]
fn normalizes_and_formats_series_indices_for_sorting_and_display() {
    assert_eq!(normalize_series_index(""), "");
    assert_eq!(normalize_series_index("   "), "");
    assert_eq!(normalize_series_index("#"), "");
    assert_eq!(normalize_series_index("0"), "0");
    assert_eq!(normalize_series_index("00"), "0");
    assert_eq!(normalize_series_index("01"), "1");
    assert_eq!(normalize_series_index("#03"), "3");
    assert_eq!(normalize_series_index("1.0"), "1");
    assert_eq!(normalize_series_index("01.50"), "1.5");
    assert_eq!(normalize_series_index(".5"), "0.5");
    assert_eq!(normalize_series_index("10.25"), "10.25");
    assert_eq!(normalize_series_index("1-3"), "1-3");
    assert_eq!(normalize_series_index("Prologue"), "Prologue");

    assert_eq!(format_series_sort_index(""), "9999.00");
    assert_eq!(format_series_sort_index("0"), "0000.00");
    assert_eq!(format_series_sort_index("0.5"), "0000.50");
    assert_eq!(format_series_sort_index("1"), "0001.00");
    assert_eq!(format_series_sort_index("01.0"), "0001.00");
    assert_eq!(format_series_sort_index("1.5"), "0001.50");
    assert_eq!(format_series_sort_index("2"), "0002.00");
    assert_eq!(format_series_sort_index("10"), "0010.00");
    assert_eq!(format_series_sort_index("100"), "0100.00");
    assert_eq!(format_series_sort_index("1-3"), "0001.00-3");
    assert_eq!(format_series_sort_index("Prologue"), "9999.00 Prologue");

    // Strict lexicographic ordering across integers, decimals, and unnumbered entries
    let ordered = [
        "0", "0.5", "1", "1.05", "1.5", "2", "9", "10", "10.5", "100", "",
    ];
    let keys: Vec<String> = ordered
        .iter()
        .map(|idx| format_series_sort_index(idx))
        .collect();
    for pair in keys.windows(2) {
        assert!(pair[0] < pair[1], "expected {} < {}", pair[0], pair[1]);
    }

    assert_eq!(format_series_display_index("1", true), "01");
    assert_eq!(format_series_display_index("1.5", true), "01.5");
    assert_eq!(format_series_display_index("10", true), "10");
    assert_eq!(format_series_display_index("1", false), "1");
    assert_eq!(format_series_display_index("", true), "");

    assert_eq!(
        format_series_badge("The Stormlight Archive", "01.0").as_deref(),
        Some("The Stormlight Archive #1")
    );
    assert_eq!(format_series_badge("Dune", "").as_deref(), Some("Dune"));
    assert_eq!(format_series_badge("   ", "1"), None);
}

#[test]
fn resolves_series_kfx_title_and_sort_plugboard_without_duplication() {
    // SortOnly: clean title + zero-padded series sort key
    let (t, s) = resolve_series_kfx_metadata(
        "The Way of Kings",
        "Way of Kings, The",
        "The Stormlight Archive",
        "1",
        SeriesTitleFormat::SortOnly,
    );
    assert_eq!(t, "The Way of Kings");
    assert_eq!(
        s.as_deref(),
        Some("Stormlight Archive, The 0001.00 - Way of Kings, The")
    );

    // PrefixSeries: prefixes both display title and sort key
    let (t_pre, s_pre) = resolve_series_kfx_metadata(
        "The Way of Kings",
        "Way of Kings, The",
        "The Stormlight Archive",
        "1",
        SeriesTitleFormat::PrefixSeries,
    );
    assert_eq!(t_pre, "The Stormlight Archive 01 - The Way of Kings");
    assert_eq!(
        s_pre.as_deref(),
        Some("Stormlight Archive, The 0001.00 - Way of Kings, The")
    );

    // SuffixSeries: appends (Series #N) + series sort key
    let (t_suf, s_suf) = resolve_series_kfx_metadata(
        "Edgedancer",
        "Edgedancer",
        "The Stormlight Archive",
        "2.5",
        SeriesTitleFormat::SuffixSeries,
    );
    assert_eq!(t_suf, "Edgedancer (The Stormlight Archive #2.5)");
    assert_eq!(
        s_suf.as_deref(),
        Some("Stormlight Archive, The 0002.50 - Edgedancer")
    );

    // Off: leaves title and sort_title untouched
    let (t_off, s_off) = resolve_series_kfx_metadata(
        "The Way of Kings",
        "Way of Kings, The",
        "The Stormlight Archive",
        "1",
        SeriesTitleFormat::Off,
    );
    assert_eq!(t_off, "The Way of Kings");
    assert_eq!(s_off.as_deref(), Some("Way of Kings, The"));

    // Manual sort_title override must never be clobbered
    let (t_man, s_man) = resolve_series_kfx_metadata(
        "The Way of Kings",
        "Cosmere 001",
        "The Stormlight Archive",
        "1",
        SeriesTitleFormat::PrefixSeries,
    );
    assert_eq!(t_man, "The Stormlight Archive 01 - The Way of Kings");
    assert_eq!(s_man.as_deref(), Some("Cosmere 001"));

    // Duplicate-series avoidance: "Akira Vol. 1" must NOT become "Akira 01 - Akira Vol. 1"
    for fmt in [
        SeriesTitleFormat::SortOnly,
        SeriesTitleFormat::PrefixSeries,
        SeriesTitleFormat::SuffixSeries,
    ] {
        let (ak_t, ak_s) =
            resolve_series_kfx_metadata("Akira Vol. 1", "Akira Vol. 1", "Akira", "1", fmt);
        assert_eq!(ak_t, "Akira Vol. 1", "duplication for {fmt:?}");
        assert_eq!(ak_s.as_deref(), Some("Akira 0001.00 - Akira Vol. 1"));
    }
    let (_, ak2_s) = resolve_series_kfx_metadata(
        "Akira Vol. 2",
        "Akira Vol. 2",
        "Akira",
        "2",
        SeriesTitleFormat::SortOnly,
    );
    let (_, ak10_s) = resolve_series_kfx_metadata(
        "Akira Vol. 10",
        "Akira Vol. 10",
        "Akira",
        "10",
        SeriesTitleFormat::SortOnly,
    );
    assert!(ak2_s < ak10_s);

    // Title equal to series name (e.g. after AniList lookup)
    let (eq_pre, _) =
        resolve_series_kfx_metadata("Akira", "", "Akira", "3", SeriesTitleFormat::PrefixSeries);
    assert_eq!(eq_pre, "Akira 03");
    let (eq_suf, _) =
        resolve_series_kfx_metadata("Akira", "", "Akira", "3", SeriesTitleFormat::SuffixSeries);
    assert_eq!(eq_suf, "Akira #3");

    // Title starting with "Series: Subtitle"
    let (sub_pre, _) = resolve_series_kfx_metadata(
        "Mistborn: The Final Empire",
        "",
        "Mistborn",
        "1",
        SeriesTitleFormat::PrefixSeries,
    );
    assert_eq!(sub_pre, "Mistborn 01 - The Final Empire");
    let (sub_suf, _) = resolve_series_kfx_metadata(
        "Mistborn: The Final Empire",
        "",
        "Mistborn",
        "1",
        SeriesTitleFormat::SuffixSeries,
    );
    assert_eq!(sub_suf, "Mistborn: The Final Empire (#1)");

    // Phrase title starting with series name (no delimiter) avoids repeating series name
    let (hp_pre, _) = resolve_series_kfx_metadata(
        "Harry Potter and the Chamber of Secrets",
        "",
        "Harry Potter",
        "2",
        SeriesTitleFormat::PrefixSeries,
    );
    assert_eq!(hp_pre, "Harry Potter and the Chamber of Secrets (#2)");

    // Already-suffixed title must not double-suffix
    let (dup_suf, _) = resolve_series_kfx_metadata(
        "The Way of Kings (The Stormlight Archive #1)",
        "",
        "The Stormlight Archive",
        "1",
        SeriesTitleFormat::SuffixSeries,
    );
    assert_eq!(dup_suf, "The Way of Kings (The Stormlight Archive #1)");

    // Unnumbered series entry
    let (un_pre, un_s) = resolve_series_kfx_metadata(
        "Dawnshard",
        "",
        "The Stormlight Archive",
        "",
        SeriesTitleFormat::PrefixSeries,
    );
    assert_eq!(un_pre, "The Stormlight Archive - Dawnshard");
    assert_eq!(
        un_s.as_deref(),
        Some("Stormlight Archive, The 9999.00 - Dawnshard")
    );
}
