use crate::comics_online::{
    ChapterKey, ComicChapter, HiddenComicProvider, parse_chapter_label,
    reintegrate_chapters_into_volumes,
};
use std::collections::HashMap;

fn mk_chapter(
    provider: HiddenComicProvider,
    id: &str,
    raw_title: &str,
    explicit_vol: Option<&str>,
    pages: usize,
) -> ComicChapter {
    let (parsed_vol, key) = parse_chapter_label(raw_title, None, explicit_vol, 1);
    ComicChapter {
        provider,
        chapter_id: id.into(),
        chapter_url: format!("https://example.test/{id}"),
        raw_title: raw_title.into(),
        display_title: raw_title.into(),
        key,
        explicit_volume: parsed_vol,
        language: "en".into(),
        page_count_hint: pages,
        fallback_sources: Vec::new(),
    }
}

#[test]
fn parses_funny_hakuneko_chapter_numbers_and_orders_correctly() {
    let cases = [
        "Prologue",
        "Chapter 0.5",
        "Chapter 1",
        "Vol. 14 Ch. 125",
        "Chapter 125.1",
        "Chapter 125.5 - Omake",
        "Chapter 125a",
        "Chapter 125b",
        "Chapter 126",
        "Group 2 Chapter 386",
    ];
    let keys: Vec<ChapterKey> = cases
        .iter()
        .enumerate()
        .map(|(i, s)| parse_chapter_label(s, None, None, i + 1).1)
        .collect();

    assert_eq!(keys[0].major, 0);
    assert_eq!(keys[1].display_number(), "0.5");
    assert_eq!(keys[3].display_number(), "125");
    assert_eq!(keys[4].display_number(), "125.1");
    assert_eq!(keys[5].display_number(), "125.5");
    assert_eq!(keys[6].display_number(), "125a");
    assert_eq!(keys[7].display_number(), "125b");
    assert_eq!(keys[8].display_number(), "126");
    assert_eq!(keys[9].display_number(), "386");

    // Verify strict ascending ordering: 0 < 0.5 < 1 < 125 < 125a < 125b < 125.1 < 125.5 < 126 < 386
    assert!(keys[0] < keys[1]);
    assert!(keys[1] < keys[2]);
    assert!(keys[2] < keys[3]);
    assert!(keys[3] < keys[4]);
    assert!(keys[4] < keys[5]);
    assert!(keys[5] < keys[8]);
    assert!(keys[6] < keys[7]);
    assert!(keys[8] < keys[9]);
}

#[test]
fn reintegrates_decimal_chapter_into_preceding_volume_and_deduplicates_providers() {
    let chapters = vec![
        mk_chapter(
            HiddenComicProvider::WeebCentral,
            "wc-124",
            "Chapter 124",
            None,
            20,
        ),
        mk_chapter(
            HiddenComicProvider::WeebCentral,
            "wc-125",
            "Chapter 125",
            None,
            20,
        ),
        mk_chapter(
            HiddenComicProvider::MangaDex,
            "md-125",
            "Ch. 125",
            Some("14"),
            20,
        ),
        // Untagged fractional chapter at the boundary between Vol 14 (125) and Vol 15 (126).
        mk_chapter(
            HiddenComicProvider::WeebCentral,
            "wc-125.5",
            "Chapter 125.5 - Side Story",
            None,
            8,
        ),
        mk_chapter(
            HiddenComicProvider::MangaDex,
            "md-126",
            "Ch. 126",
            Some("15"),
            20,
        ),
        mk_chapter(
            HiddenComicProvider::MangaDex,
            "md-127",
            "Ch. 127",
            Some("15"),
            20,
        ),
    ];

    let mut vol_map = HashMap::new();
    vol_map.insert("124".to_owned(), "14".to_owned());
    vol_map.insert("125".to_owned(), "14".to_owned());
    vol_map.insert("126".to_owned(), "15".to_owned());
    vol_map.insert("127".to_owned(), "15".to_owned());

    let vols = reintegrate_chapters_into_volumes(
        "Test Manga",
        None,
        chapters,
        &vol_map,
        &HashMap::new(),
        None,
    );
    assert_eq!(vols.len(), 2);
    assert_eq!(vols[0].volume_number, "14");
    let v14_nums: Vec<String> = vols[0]
        .chapters
        .iter()
        .map(|c| c.key.display_number())
        .collect();
    assert_eq!(v14_nums, vec!["124", "125", "125.5"]);
    // Chapter 125 should prefer highest-priority connector with secondary source as fallback.
    assert_eq!(
        vols[0].chapters[1].provider,
        HiddenComicProvider::WeebCentral
    );
    assert_eq!(vols[0].chapters[1].fallback_sources.len(), 1);
    assert_eq!(
        vols[0].chapters[1].fallback_sources[0].0,
        HiddenComicProvider::MangaDex
    );

    assert_eq!(vols[1].volume_number, "15");
    let v15_nums: Vec<String> = vols[1]
        .chapters
        .iter()
        .map(|c| c.key.display_number())
        .collect();
    assert_eq!(v15_nums, vec!["126", "127"]);
}

#[test]
fn auto_chunking_never_splits_fractional_chapter_from_parent_chapter() {
    let mut chapters = Vec::new();
    for i in 1..=22 {
        chapters.push(mk_chapter(
            HiddenComicProvider::WeebCentral,
            &format!("c-{i}"),
            &format!("Chapter {i}"),
            None,
            18,
        ));
        if i == 10 {
            chapters.push(mk_chapter(
                HiddenComicProvider::WeebCentral,
                "c-10.5",
                "Chapter 10.5 - Bonus",
                None,
                6,
            ));
        }
    }

    let vols = reintegrate_chapters_into_volumes(
        "Webtoon Saga",
        None,
        chapters,
        &HashMap::new(),
        &HashMap::new(),
        None,
    );
    assert_eq!(vols.len(), 2);
    // Volume 1 must contain 1..=10 AND 10.5 together.
    assert_eq!(
        vols[0].chapters.last().unwrap().key.display_number(),
        "10.5"
    );
    assert_eq!(vols[1].chapters.first().unwrap().key.display_number(), "11");
}

#[test]
fn groups_trailing_uncollected_chapters_into_sequential_volumes() {
    let mut chapters = Vec::new();
    for i in 1..=8 {
        chapters.push(mk_chapter(
            HiddenComicProvider::MangaDex,
            &format!("c-{i}"),
            &format!("Ch. {i}"),
            Some("1"),
            20,
        ));
    }
    // 12 uncollected chapters after Vol. 1
    for i in 9..=20 {
        chapters.push(mk_chapter(
            HiddenComicProvider::MangaDex,
            &format!("c-{i}"),
            &format!("Ch. {i}"),
            None,
            20,
        ));
    }

    let vols = reintegrate_chapters_into_volumes(
        "Ongoing Hit",
        None,
        chapters,
        &HashMap::new(),
        &HashMap::new(),
        None,
    );
    assert_eq!(vols.len(), 3);
    assert_eq!(vols[0].volume_number, "1");
    assert!(!vols[0].is_estimated);
    assert_eq!(vols[1].volume_number, "2");
    assert!(vols[1].is_estimated);
    assert_eq!(vols[2].volume_number, "3");
    assert!(vols[2].is_estimated);
}

#[test]
fn chapter_label_ignores_parenthesized_release_year_in_fallback() {
    let (_, key) = parse_chapter_label("Special Story (2024)", None, None, 15);
    assert_eq!(key.major, 15);
    assert!(key.is_extra);
}

#[test]
fn expected_volume_count_guides_monthly_manga_auto_chunking() {
    // Monthly manga with 108 chapters and 27 expected volumes -> ~4 chapters/vol (~27 volumes).
    let chapters: Vec<ComicChapter> = (1..=108)
        .map(|i| {
            mk_chapter(
                HiddenComicProvider::WeebCentral,
                &format!("c-{i}"),
                &format!("Chapter {i}"),
                None,
                40,
            )
        })
        .collect();
    let vols = reintegrate_chapters_into_volumes(
        "Monthly Epic",
        None,
        chapters,
        &HashMap::new(),
        &HashMap::new(),
        Some(27),
    );
    assert!((26..=28).contains(&vols.len()), "got {} vols", vols.len());
}
