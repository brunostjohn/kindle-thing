//! Synthetic TOC/excerpts, Kindle clippings, and Vocabulary Builder samples for Fake UI mode.

use crate::{
    clippings::{BookClippings, ClippingEntry, ClippingKind},
    typography::{LiveBookExcerpt, TocEntry},
    vocab::VocabEntry,
};
use std::path::Path;

pub(super) fn fake_toc_and_excerpt(source: &Path) -> (Vec<TocEntry>, Option<LiveBookExcerpt>) {
    let stem = source
        .file_stem()
        .or_else(|| source.file_name())
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let book_title = if stem.trim().is_empty() {
        "Sample Reflowable Book".to_owned()
    } else {
        stem
    };
    let lower = book_title.to_ascii_lowercase();

    let (part_one, ch1, ch2, ch3, part_two, ch4, excerpt) = if lower.contains("dune") {
        (
            "Part I — The Desert World",
            "Chapter 1 — Departure from the Sea Keep",
            "Chapter 2 — Wind Traps and Basin Maps",
            "Chapter 3 — Crossing the Red Ridge",
            "Part II — Deep Sand",
            "Chapter 4 — Stillwater Outpost",
            LiveBookExcerpt {
                book_title: book_title.clone(),
                chapter_title: "Chapter 1 — Departure from the Sea Keep".into(),
                paragraphs: vec![
                    "Before dawn the harbour lanterns dimmed along the stone quay while cargo tenders hauled sealed crates of survey instruments toward the waiting transport.".into(),
                    "Every chart laid across the map table told the same arid story: vast ochre basins, shifting dune ridges, and settlements built where wind traps could coax moisture from night air.".into(),
                    "By midday the engines hummed steady beneath the deck plates, carrying the household toward an equatorial outpost where water was measured with greater care than gold.".into(),
                ],
                code_sample: Some(
                    "fn wind_trap_yield(humidity: f32, airflow_m3: f32) -> f32 {\n    (humidity * airflow_m3 * 0.42).max(0.0)\n}".into(),
                ),
            },
        )
    } else if lower.contains("bakemonogatari") {
        (
            "Part I — Dusk Stairwell",
            "Chapter 1 — Paperweights and Hallways",
            "Chapter 2 — The Empty Classroom",
            "Chapter 3 — Footsteps After Rain",
            "Part II — Midnight Shrine",
            "Chapter 4 — Lanterns on the Hill",
            LiveBookExcerpt {
                book_title: book_title.clone(),
                chapter_title: "Chapter 1 — Paperweights and Hallways".into(),
                paragraphs: vec![
                    "Late May sunlight slanted across the third-floor landing, turning drifting chalk dust into tiny sparks above the wooden banister.".into(),
                    "An ordinary walk home after cram school rarely asks for quick reflexes, yet one unexpected slip on the stairwell changed the entire rhythm of that week.".into(),
                    "Between dry banter and old folk tales scribbled in notebook margins, the quiet neighborhood began revealing corners nobody remembered mapping.".into(),
                ],
                code_sample: Some(
                    "struct OddityNote {\n    chapter: &'static str,\n    resolved: bool,\n}".into(),
                ),
            },
        )
    } else if lower.contains("hail mary") {
        (
            "Part I — Wake Sequence",
            "Chapter 1 — Telemetry Check",
            "Chapter 2 — Pendulum Gravity Test",
            "Chapter 3 — Starfield Triangulation",
            "Part II — Distant Beacon",
            "Chapter 4 — First Signal Exchange",
            LiveBookExcerpt {
                book_title: book_title.clone(),
                chapter_title: "Chapter 1 — Telemetry Check".into(),
                paragraphs: vec![
                    "Three soft chimes echoed through the white laboratory bay as overhead panels brightened from amber standby to crisp daylight.".into(),
                    "A quick drop of a wrench proved the cabin gravity was slightly stronger than expected, pointing straight toward a centrifuge spin rather than planetary surface pull.".into(),
                    "Outside the viewport, unfamiliar constellations rotated past a faint hull shadow while automated sensors logged spectral curves on every console.".into(),
                ],
                code_sample: Some(
                    "fn centripetal_g(radius_m: f64, omega_rad_s: f64) -> f64 {\n    (omega_rad_s * omega_rad_s * radius_m) / 9.80665\n}".into(),
                ),
            },
        )
    } else {
        (
            "Part I — Foundations",
            "Chapter 1 — Opening Measures",
            "Chapter 2 — Paper, Ink, and Rhythm",
            "Chapter 3 — Quiet Margins",
            "Part II — Horizons",
            "Chapter 4 — Notes on Craft",
            LiveBookExcerpt {
                book_title: book_title.clone(),
                chapter_title: "Chapter 1 — Opening Measures".into(),
                paragraphs: vec![
                    "Through the tall reading-room windows, clear afternoon light settled across freshly bound pages where balanced line height and generous margins invited steady focus.".into(),
                    "Subtle adjustments to indentation, paragraph rhythm, and character tracking transform dense manuscripts into calm, effortless e-ink layouts.".into(),
                    "When structured examples sit beside flowing prose, crisp monospace styling keeps every symbol aligned without disrupting the cadence of the chapter.".into(),
                ],
                code_sample: Some(
                    "fn page_line_step(em_px: f32, line_height: f32) -> f32 {\n    (em_px * line_height).clamp(12.0, 36.0)\n}".into(),
                ),
            },
        )
    };

    let toc = vec![
        TocEntry {
            title: "Prologue".into(),
            href: "text/prologue.xhtml".into(),
            depth: 0,
        },
        TocEntry {
            title: part_one.into(),
            href: "text/part01.xhtml".into(),
            depth: 0,
        },
        TocEntry {
            title: ch1.into(),
            href: "text/ch01.xhtml".into(),
            depth: 1,
        },
        TocEntry {
            title: ch2.into(),
            href: "text/ch02.xhtml".into(),
            depth: 1,
        },
        TocEntry {
            title: ch3.into(),
            href: "text/ch03.xhtml".into(),
            depth: 1,
        },
        TocEntry {
            title: part_two.into(),
            href: "text/part02.xhtml".into(),
            depth: 0,
        },
        TocEntry {
            title: ch4.into(),
            href: "text/ch04.xhtml".into(),
            depth: 1,
        },
        TocEntry {
            title: "Epilogue".into(),
            href: "text/epilogue.xhtml".into(),
            depth: 0,
        },
    ];

    (toc, Some(excerpt))
}

pub(super) fn fake_sample_clippings() -> Vec<BookClippings> {
    vec![
        BookClippings {
            title: "Dune".into(),
            author: "Frank Herbert".into(),
            entries: vec![
                ClippingEntry {
                    book_title: "Dune".into(),
                    author: "Frank Herbert".into(),
                    kind: ClippingKind::Highlight,
                    page: Some("18".into()),
                    location: Some("240-246".into()),
                    location_start: Some(240),
                    added_on: Some("Monday, November 18, 2026 8:42:10 PM".into()),
                    body: "Calm focus outlasts panic when every variable in an unfamiliar terrain shifts at once.".into(),
                },
                ClippingEntry {
                    book_title: "Dune".into(),
                    author: "Frank Herbert".into(),
                    kind: ClippingKind::Note,
                    page: Some("18".into()),
                    location: Some("246".into()),
                    location_start: Some(246),
                    added_on: Some("Monday, November 18, 2026 8:43:02 PM".into()),
                    body: "Revisit this theme in Part II when desert survival discipline pays off.".into(),
                },
                ClippingEntry {
                    book_title: "Dune".into(),
                    author: "Frank Herbert".into(),
                    kind: ClippingKind::Highlight,
                    page: Some("114".into()),
                    location: Some("1620-1628".into()),
                    location_start: Some(1620),
                    added_on: Some("Wednesday, November 20, 2026 10:15:44 PM".into()),
                    body: "Long-term ecological design requires patience measured in generations rather than harvest seasons.".into(),
                },
            ],
        },
        BookClippings {
            title: "Project Hail Mary".into(),
            author: "Andy Weir".into(),
            entries: vec![
                ClippingEntry {
                    book_title: "Project Hail Mary".into(),
                    author: "Andy Weir".into(),
                    kind: ClippingKind::Highlight,
                    page: Some("42".into()),
                    location: Some("610-615".into()),
                    location_start: Some(610),
                    added_on: Some("Friday, November 22, 2026 7:19:05 AM".into()),
                    body: "When an instrument reading disagrees with intuition, check the calibration first and trust the repeatable measurement.".into(),
                },
                ClippingEntry {
                    book_title: "Project Hail Mary".into(),
                    author: "Andy Weir".into(),
                    kind: ClippingKind::Note,
                    page: Some("42".into()),
                    location: Some("615".into()),
                    location_start: Some(615),
                    added_on: Some("Friday, November 22, 2026 7:20:11 AM".into()),
                    body: "Great reminder for debugging experimental setups step by step.".into(),
                },
                ClippingEntry {
                    book_title: "Project Hail Mary".into(),
                    author: "Andy Weir".into(),
                    kind: ClippingKind::Highlight,
                    page: Some("208".into()),
                    location: Some("3140-3148".into()),
                    location_start: Some(3140),
                    added_on: Some("Sunday, November 24, 2026 9:04:30 PM".into()),
                    body: "Shared curiosity turns two completely different engineering traditions into a working partnership.".into(),
                },
            ],
        },
        BookClippings {
            title: "The Left Hand of Darkness".into(),
            author: "Ursula K. Le Guin".into(),
            entries: vec![
                ClippingEntry {
                    book_title: "The Left Hand of Darkness".into(),
                    author: "Ursula K. Le Guin".into(),
                    kind: ClippingKind::Highlight,
                    page: Some("67".into()),
                    location: Some("980-986".into()),
                    location_start: Some(980),
                    added_on: Some("Tuesday, December 1, 2026 11:02:18 PM".into()),
                    body: "Winter travel strips away every polite illusion until only endurance and mutual trust remain.".into(),
                },
                ClippingEntry {
                    book_title: "The Left Hand of Darkness".into(),
                    author: "Ursula K. Le Guin".into(),
                    kind: ClippingKind::Highlight,
                    page: Some("189".into()),
                    location: Some("2810-2816".into()),
                    location_start: Some(2810),
                    added_on: Some("Thursday, December 3, 2026 9:55:40 PM".into()),
                    body: "True diplomacy begins by listening closely to the questions a culture chooses not to ask.".into(),
                },
                ClippingEntry {
                    book_title: "The Left Hand of Darkness".into(),
                    author: "Ursula K. Le Guin".into(),
                    kind: ClippingKind::Bookmark,
                    page: Some("212".into()),
                    location: Some("3150".into()),
                    location_start: Some(3150),
                    added_on: Some("Thursday, December 3, 2026 10:12:00 PM".into()),
                    body: String::new(),
                },
            ],
        },
    ]
}

pub(super) fn fake_sample_vocab() -> Vec<VocabEntry> {
    vec![
        VocabEntry {
            id: "en:prescience".into(),
            word: "prescience".into(),
            stem: "prescience".into(),
            lang: "en".into(),
            usage: "The council debated whether prescience clarifies duty or narrows every remaining choice.".into(),
            book_title: "Dune".into(),
            authors: "Frank Herbert".into(),
            timestamp_ms: 1_795_812_000_000,
            mastered: true,
        },
        VocabEntry {
            id: "en:inexorable".into(),
            word: "inexorable".into(),
            stem: "inexorable".into(),
            lang: "en".into(),
            usage: "An inexorable dry wind swept fine quartz dust across the outer landing field.".into(),
            book_title: "Dune".into(),
            authors: "Frank Herbert".into(),
            timestamp_ms: 1_795_725_600_000,
            mastered: false,
        },
        VocabEntry {
            id: "en:heliocentric".into(),
            word: "heliocentric".into(),
            stem: "heliocentric".into(),
            lang: "en".into(),
            usage: "The navigation computer recalculated their heliocentric transfer orbit after the thruster burn.".into(),
            book_title: "Project Hail Mary".into(),
            authors: "Andy Weir".into(),
            timestamp_ms: 1_795_639_200_000,
            mastered: true,
        },
        VocabEntry {
            id: "en:ephemeral".into(),
            word: "ephemeral".into(),
            stem: "ephemeral".into(),
            lang: "en".into(),
            usage: "The bright ice halo around the midday sun proved ephemeral as clouds gathered over the glacier.".into(),
            book_title: "The Left Hand of Darkness".into(),
            authors: "Ursula K. Le Guin".into(),
            timestamp_ms: 1_795_552_800_000,
            mastered: false,
        },
        VocabEntry {
            id: "en:equinox".into(),
            word: "equinox".into(),
            stem: "equinox".into(),
            lang: "en".into(),
            usage: "Caravans waited for the spring equinox before attempting the high mountain pass.".into(),
            book_title: "The Left Hand of Darkness".into(),
            authors: "Ursula K. Le Guin".into(),
            timestamp_ms: 1_795_466_400_000,
            mastered: true,
        },
        VocabEntry {
            id: "ja:怪異".into(),
            word: "怪異".into(),
            stem: "怪異".into(),
            lang: "ja".into(),
            usage: "放課後の静かな校舎で、説明のつかない怪異の噂がささやかれていた。".into(),
            book_title: "Bakemonogatari Vol. 1".into(),
            authors: "Nisio Isin".into(),
            timestamp_ms: 1_795_380_000_000,
            mastered: false,
        },
        VocabEntry {
            id: "ja:無常".into(),
            word: "無常".into(),
            stem: "無常".into(),
            lang: "ja".into(),
            usage: "夕暮れの坂道を歩きながら、移ろう季節の無常をふと感じた。".into(),
            book_title: "Bakemonogatari Vol. 1".into(),
            authors: "Nisio Isin".into(),
            timestamp_ms: 1_795_293_600_000,
            mastered: true,
        },
        VocabEntry {
            id: "ja:邂逅".into(),
            word: "邂逅".into(),
            stem: "邂逅".into(),
            lang: "ja".into(),
            usage: "古い街角での思いがけない邂逅が、長い物語の始まりとなった。".into(),
            book_title: "Akira Vol. 1".into(),
            authors: "Katsuhiro Otomo".into(),
            timestamp_ms: 1_795_207_200_000,
            mastered: false,
        },
    ]
}
