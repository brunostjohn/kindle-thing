//! Synthetic source inspection and offline ISBN/ASIN lookup for Fake UI mode.

use super::covers::generate_fake_cover;
use crate::{
    books::InspectedSource,
    images::is_comic_source,
    metadata::{compute_author_sort, compute_sort_title, parse_filename_metadata},
};
use std::path::Path;

pub(super) fn fake_lookup_ids(
    title: &str,
    existing_isbn: &str,
    existing_asin: &str,
) -> (Option<String>, Option<String>) {
    let lower = title.to_ascii_lowercase();
    let (sample_isbn, sample_asin) = if lower.contains("three-body") {
        (Some("9780765382030"), Some("B00IQO403K"))
    } else if lower.contains("piranesi") {
        (Some("9781635575637"), Some("B084697B2T"))
    } else if lower.contains("chainsaw man") {
        (Some("9781974709939"), Some("B08K8X4X52"))
    } else if lower.contains("saga") {
        (Some("9781607066019"), Some("B015XE4620"))
    } else if lower.contains("dune") {
        (Some("9780441172719"), Some("B00B7NPRY8"))
    } else if lower.contains("nausicaa") {
        (Some("9781421550640"), Some("B00AK78D56"))
    } else if lower.contains("batman") {
        (Some("9781401207526"), Some("B0064W652A"))
    } else {
        (Some("9780143127741"), None)
    };
    let isbn = if existing_isbn.trim().is_empty() {
        sample_isbn.map(str::to_owned)
    } else {
        None
    };
    let asin = if existing_asin.trim().is_empty() {
        sample_asin.map(str::to_owned)
    } else {
        None
    };
    (isbn, asin)
}

pub(super) fn fake_inspect_source(
    source: &Path,
    folder: &Path,
    cover_seq: &mut usize,
) -> InspectedSource {
    let raw_title = source
        .file_stem()
        .or_else(|| source.file_name())
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let lower = raw_title.to_ascii_lowercase();
    let is_pdf = source
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
    let pdf_detected_comic =
        is_pdf && (lower.contains("comic") || lower.contains("manga") || lower.contains("humble"));
    let is_comic = is_comic_source(source) || pdf_detected_comic;
    let cover_path = folder.join("cover-thumb.jpg");
    let cover = generate_fake_cover(&cover_path, *cover_seq)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    *cover_seq += 1;

    let is_ltr_comic = lower.contains("western")
        || lower.contains("dc comics")
        || lower.contains("manhwa")
        || lower.contains("saga")
        || lower.contains("batman")
        || lower.contains("humble")
        || (pdf_detected_comic && !lower.contains("manga"));
    let direction = if is_comic && !is_ltr_comic {
        "rtl"
    } else {
        "ltr"
    };

    let parsed = parse_filename_metadata(&raw_title);
    let (title, author, series, series_index, description, publisher, pub_date, language, tags) =
        if lower.contains("akira") {
            (
                raw_title.clone(),
                "Katsuhiro Otomo".to_owned(),
                "Akira".to_owned(),
                if parsed.series_index.is_empty() {
                    "1".to_owned()
                } else {
                    parsed.series_index
                },
                "Sample cyberpunk manga volume set in a rebuilt futuristic metropolis with dense architectural inkwork.".to_owned(),
                "Kodansha Comics".to_owned(),
                "1984".to_owned(),
                "en".to_owned(),
                vec!["Manga".into(), "Cyberpunk".into(), "Science Fiction".into()],
            )
        } else if lower.contains("dune") {
            (
                raw_title.clone(),
                "Frank Herbert".to_owned(),
                "Dune Chronicles".to_owned(),
                if parsed.series_index.is_empty() {
                    "1".to_owned()
                } else {
                    parsed.series_index
                },
                "Sample desert-world science fiction classic examining arid ecology, diplomacy, and planetary stewardship.".to_owned(),
                "Ace Books".to_owned(),
                "1965".to_owned(),
                "en".to_owned(),
                vec!["Science Fiction".into(), "Classic".into(), "Space Opera".into()],
            )
        } else if lower.contains("bakemonogatari") {
            (
                raw_title.clone(),
                "Nisio Isin".to_owned(),
                "Monogatari".to_owned(),
                if parsed.series_index.is_empty() {
                    "1".to_owned()
                } else {
                    parsed.series_index
                },
                "Sample supernatural light novel featuring sharp dialogue and folklore-inspired mysteries.".to_owned(),
                "Vertical".to_owned(),
                "2016-12-20".to_owned(),
                "en".to_owned(),
                vec!["Light Novel".into(), "Supernatural".into(), "Mystery".into()],
            )
        } else if lower.contains("chainsaw man") {
            (
                raw_title.clone(),
                "Tatsuki Fujimoto".to_owned(),
                "Chainsaw Man".to_owned(),
                if parsed.series_index.is_empty() {
                    "1".to_owned()
                } else {
                    parsed.series_index
                },
                "Sample dark-action shonen manga featuring kinetic ink brushwork and fast-paced supernatural battles.".to_owned(),
                "VIZ Media".to_owned(),
                "2020-10-06".to_owned(),
                "en".to_owned(),
                vec!["Manga".into(), "Action".into(), "Dark Fantasy".into()],
            )
        } else if lower.contains("saga") {
            (
                raw_title.clone(),
                "Brian K. Vaughan; Fiona Staples".to_owned(),
                "Saga".to_owned(),
                if parsed.series_index.is_empty() {
                    "1".to_owned()
                } else {
                    parsed.series_index
                },
                "Sample full-color space-fantasy graphic novel formatted in left-to-right western comic layout.".to_owned(),
                "Image Comics".to_owned(),
                "2012-10-10".to_owned(),
                "en".to_owned(),
                vec!["Graphic Novel".into(), "Science Fiction".into(), "Fantasy".into()],
            )
        } else if lower.contains("three-body") {
            (
                "The Three-Body Problem".to_owned(),
                "Cixin Liu".to_owned(),
                "Remembrance of Earth's Past".to_owned(),
                "1".to_owned(),
                "Sample hard science fiction novel spanning orbital mechanics, astrophysics, and interstellar contact.".to_owned(),
                "Tor Books".to_owned(),
                "2014-11-11".to_owned(),
                "en".to_owned(),
                vec!["Science Fiction".into(), "Hard Sci-Fi".into(), "First Contact".into()],
            )
        } else if lower.contains("nausicaa") {
            (
                raw_title.clone(),
                "Hayao Miyazaki".to_owned(),
                "Nausicaä of the Valley of the Wind".to_owned(),
                if parsed.series_index.is_empty() {
                    "1".to_owned()
                } else {
                    parsed.series_index
                },
                "Sample hand-inked ecological fantasy manga exploring ancient forests, gliders, and fragile frontier kingdoms.".to_owned(),
                "VIZ Media".to_owned(),
                "1984".to_owned(),
                "en".to_owned(),
                vec!["Manga".into(), "Fantasy".into(), "Adventure".into()],
            )
        } else if lower.contains("batman") {
            (
                "Batman: Year One".to_owned(),
                "Frank Miller; David Mazzucchelli".to_owned(),
                "Batman".to_owned(),
                "1".to_owned(),
                "Sample noir graphic novel with stark shadow work and grounded urban detective storytelling.".to_owned(),
                "DC Comics".to_owned(),
                "1987".to_owned(),
                "en".to_owned(),
                vec!["Comics".into(), "Noir".into(), "Mystery".into()],
            )
        } else if lower.contains("piranesi") {
            (
                raw_title.clone(),
                "Susanna Clarke".to_owned(),
                String::new(),
                String::new(),
                "Sample atmospheric fantasy novel chronicling tide-swept marble halls, statues, and quiet journal entries.".to_owned(),
                "Bloomsbury Publishing".to_owned(),
                "2020-09-15".to_owned(),
                "en".to_owned(),
                vec!["Fantasy".into(), "Mystery".into(), "Literary Fiction".into()],
            )
        } else if lower.contains("left hand of darkness") {
            (
                raw_title.clone(),
                "Ursula K. Le Guin".to_owned(),
                "Hainish Cycle".to_owned(),
                "4".to_owned(),
                "Sample anthropological science fiction novel set on an ice-bound planet during an envoy's winter crossing.".to_owned(),
                "Ace Books".to_owned(),
                "1969".to_owned(),
                "en".to_owned(),
                vec!["Science Fiction".into(), "Classic".into()],
            )
        } else if lower.contains("data-intensive") {
            (
                raw_title.clone(),
                "Martin Kleppmann".to_owned(),
                String::new(),
                String::new(),
                "Sample technical handbook covering replication, partitioning, consensus, and reliable storage engines.".to_owned(),
                "O'Reilly Media".to_owned(),
                "2017-03-16".to_owned(),
                "en".to_owned(),
                vec!["Technical".into(), "Distributed Systems".into(), "Databases".into()],
            )
        } else {
            let clean_title = if parsed.title.is_empty() {
                raw_title
            } else {
                parsed.title
            };
            let fallback_author = if !parsed.author.is_empty() {
                parsed.author
            } else if is_comic {
                if is_ltr_comic {
                    "Sample Writer".to_owned()
                } else {
                    "Sample Mangaka".to_owned()
                }
            } else {
                "Sample Author".to_owned()
            };
            let fallback_desc = if is_comic {
                "Sample comic volume prepared in Fake UI mode for testing page layout, panel detection, and metadata editing.".to_owned()
            } else {
                "Sample reflowable e-book prepared in Fake UI mode for testing typography presets, metadata, and Kindle transfer.".to_owned()
            };
            let fallback_tags = if is_comic {
                vec!["Comic".into(), "Illustrated".into()]
            } else {
                vec!["Fiction".into(), "Sample".into()]
            };
            (
                clean_title,
                fallback_author,
                parsed.series,
                parsed.series_index,
                fallback_desc,
                "Kindle Thing Sample Press".to_owned(),
                if parsed.year.is_empty() {
                    "2024".to_owned()
                } else {
                    parsed.year
                },
                "en".to_owned(),
                fallback_tags,
            )
        };

    let sort_title = compute_sort_title(&title);
    let author_sort = compute_author_sort(&author);

    InspectedSource {
        kind: if is_comic {
            "comic".into()
        } else {
            "book".into()
        },
        title,
        author,
        series,
        series_index,
        isbn: String::new(),
        asin: String::new(),
        description,
        publisher,
        pub_date,
        language,
        tags,
        sort_title,
        author_sort,
        direction: direction.into(),
        pages: if is_comic { 196 } else { 0 },
        source_bytes: if is_comic { 128_450_560 } else { 3_460_300 },
        cover,
        custom_cover: None,
        pdf_detected_comic,
    }
}
