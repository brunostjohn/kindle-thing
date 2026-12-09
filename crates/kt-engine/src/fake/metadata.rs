//! Synthetic metadata search and cover gallery candidates for Fake UI mode.

use super::{covers::sanitize_url_slug, inspect::fake_lookup_ids};
use crate::metadata::{
    CoverCandidate, MetadataCandidate, MetadataSearchQuery, clean_search_title,
    compute_author_sort, compute_sort_title, normalize_isbn, parse_filename_metadata,
};

pub(super) fn fake_metadata_candidates(query: &MetadataSearchQuery) -> Vec<MetadataCandidate> {
    let cleaned = clean_search_title(&query.title);
    let parsed = parse_filename_metadata(&cleaned);
    let display_title = if !cleaned.is_empty() {
        cleaned
    } else if !query.isbn.trim().is_empty() {
        format!("Catalog Edition ({})", query.isbn.trim())
    } else {
        "Untitled Sample Book".to_owned()
    };
    let primary_author = if !query.author.trim().is_empty() {
        query.author.trim().to_owned()
    } else if !parsed.author.is_empty() {
        parsed.author.clone()
    } else if query.is_comic {
        "Katsuhiro Otomo".to_owned()
    } else {
        "Frank Herbert".to_owned()
    };
    let series_name = if !parsed.series.is_empty() {
        parsed.series.clone()
    } else if query.is_comic {
        display_title.clone()
    } else {
        String::new()
    };
    let series_idx = if !parsed.series_index.is_empty() {
        parsed.series_index.clone()
    } else if !series_name.is_empty() {
        "1".to_owned()
    } else {
        String::new()
    };

    let (looked_isbn, looked_asin) = fake_lookup_ids(&display_title, &query.isbn, "");
    let base_isbn = normalize_isbn(&query.isbn)
        .or(looked_isbn)
        .unwrap_or_else(|| "9780441172719".to_owned());
    let base_asin = looked_asin.unwrap_or_else(|| "B00B7NPRY8".to_owned());
    let slug = sanitize_url_slug(&display_title);

    let sort_title = compute_sort_title(&display_title);
    let author_sort = compute_author_sort(&primary_author);

    if query.is_comic {
        vec![
            MetadataCandidate {
                source: "AniList".into(),
                title: display_title.clone(),
                author: primary_author.clone(),
                series: series_name.clone(),
                series_index: series_idx.clone(),
                description: format!(
                    "Annotated catalog summary for {display_title}, detailing serialization history, art style, and volume structure."
                ),
                publisher: "Kodansha Comics".into(),
                pub_date: if parsed.year.is_empty() {
                    "2020-04-15".into()
                } else {
                    parsed.year.clone()
                },
                language: "ja".into(),
                tags: vec![
                    "Manga".into(),
                    "Action".into(),
                    "Science Fiction".into(),
                    "Seinen".into(),
                ],
                isbn: base_isbn.clone(),
                asin: base_asin.clone(),
                sort_title: sort_title.clone(),
                author_sort: author_sort.clone(),
                edition_note: "Manga · Completed".into(),
                cover_url: Some(format!(
                    "https://s4.anilist.co/file/anilistcdn/media/manga/cover/large/{slug}.jpg"
                )),
                score: 96,
            },
            MetadataCandidate {
                source: "MangaDex".into(),
                title: format!("{display_title} (Digital Tankōbon)"),
                author: primary_author.clone(),
                series: series_name.clone(),
                series_index: series_idx.clone(),
                description: format!(
                    "High-resolution digital tankōbon metadata record for {display_title} with genre classifications and original publication year."
                ),
                publisher: "VIZ Media".into(),
                pub_date: "2021".into(),
                language: "en".into(),
                tags: vec!["Manga".into(), "Adventure".into(), "Drama".into()],
                isbn: String::new(),
                asin: String::new(),
                sort_title: compute_sort_title(&format!("{display_title} (Digital Tankōbon)")),
                author_sort: author_sort.clone(),
                edition_note: "Ongoing · Official English".into(),
                cover_url: Some(format!(
                    "https://uploads.mangadex.org/covers/{slug}/volume-1.512.jpg"
                )),
                score: 89,
            },
            MetadataCandidate {
                source: "Open Library".into(),
                title: format!("{display_title}: Collector's Edition"),
                author: primary_author,
                series: series_name,
                series_index: series_idx,
                description: format!(
                    "Omnibus and hardcover bibliographic record for {display_title}, including ISBN and Kindle digital identifiers."
                ),
                publisher: "Vertical Comics".into(),
                pub_date: "2022".into(),
                language: "en".into(),
                tags: vec!["Graphic Novels".into(), "Comics".into()],
                isbn: base_isbn,
                asin: base_asin,
                sort_title,
                author_sort,
                edition_note: "14 editions".into(),
                cover_url: Some(format!(
                    "https://covers.openlibrary.org/b/id/{}-L.jpg",
                    10_521_200 + (slug.len() % 70)
                )),
                score: 82,
            },
        ]
    } else {
        vec![
            MetadataCandidate {
                source: "Open Library".into(),
                title: display_title.clone(),
                author: primary_author.clone(),
                series: series_name.clone(),
                series_index: series_idx.clone(),
                description: format!(
                    "Authoritative bibliographic record for {display_title} by {primary_author}, matched with ISBN-13 and Kindle Store ASIN."
                ),
                publisher: "Ace Books".into(),
                pub_date: if parsed.year.is_empty() {
                    "2019".into()
                } else {
                    parsed.year.clone()
                },
                language: "en".into(),
                tags: vec!["Science Fiction".into(), "Classic".into(), "Fiction".into()],
                isbn: base_isbn.clone(),
                asin: base_asin.clone(),
                sort_title: sort_title.clone(),
                author_sort: author_sort.clone(),
                edition_note: "Kindle eBook · 28 editions".into(),
                cover_url: Some(format!(
                    "https://covers.openlibrary.org/b/isbn/{base_isbn}-L.jpg?default=false"
                )),
                score: 97,
            },
            MetadataCandidate {
                source: "Google Books".into(),
                title: format!("{display_title} (Deluxe Edition)"),
                author: primary_author.clone(),
                series: series_name.clone(),
                series_index: series_idx.clone(),
                description: format!(
                    "Expanded publisher synopsis for {display_title}, covering major story arcs, edition notes, and editorial reviews."
                ),
                publisher: "Ballantine Books".into(),
                pub_date: "2021-05-04".into(),
                language: "en".into(),
                tags: vec!["Fiction".into(), "Speculative".into(), "Bestseller".into()],
                isbn: base_isbn.clone(),
                asin: String::new(),
                sort_title: compute_sort_title(&format!("{display_title} (Deluxe Edition)")),
                author_sort: author_sort.clone(),
                edition_note: "496 pp.".into(),
                cover_url: Some(format!(
                    "https://books.google.com/books/content?id={slug}&printsec=frontcover&img=1&zoom=2"
                )),
                score: 90,
            },
            MetadataCandidate {
                source: "Open Library".into(),
                title: format!("{display_title}: Annotated Trade Paperback"),
                author: primary_author,
                series: series_name,
                series_index: series_idx,
                description: format!(
                    "Annotated trade edition of {display_title} featuring appendix notes, glossary, and updated typesetting."
                ),
                publisher: "Tor Books".into(),
                pub_date: "2023".into(),
                language: "en".into(),
                tags: vec!["Literature".into(), "Annotated".into()],
                isbn: base_isbn,
                asin: base_asin,
                sort_title,
                author_sort,
                edition_note: "Trade Paperback · 9 editions".into(),
                cover_url: Some(format!(
                    "https://covers.openlibrary.org/b/id/{}-L.jpg",
                    12_400_100 + (slug.len() % 90)
                )),
                score: 83,
            },
        ]
    }
}

pub(super) fn fake_cover_candidates(
    title: &str,
    isbn: &str,
    is_comic: bool,
) -> Vec<CoverCandidate> {
    let display_title = {
        let clean = clean_search_title(title);
        if clean.is_empty() {
            "Sample Book".to_owned()
        } else {
            clean
        }
    };
    let slug = sanitize_url_slug(&display_title);
    let clean_isbn = normalize_isbn(isbn).unwrap_or_else(|| "9780441172719".to_owned());

    if is_comic {
        vec![
            CoverCandidate {
                source: "AniList".into(),
                url: format!(
                    "https://s4.anilist.co/file/anilistcdn/media/manga/cover/large/{slug}-1.jpg"
                ),
                label: format!("{display_title} — Japanese Tankōbon Cover"),
            },
            CoverCandidate {
                source: "MangaDex".into(),
                url: format!("https://uploads.mangadex.org/covers/{slug}/vol1.512.jpg"),
                label: format!("{display_title} — Full-Art Volume Cover"),
            },
            CoverCandidate {
                source: "Open Library".into(),
                url: format!("https://covers.openlibrary.org/b/isbn/{clean_isbn}-L.jpg"),
                label: format!("{display_title} — Hardcover Collector's Edition"),
            },
        ]
    } else {
        vec![
            CoverCandidate {
                source: "Open Library".into(),
                url: format!("https://covers.openlibrary.org/b/isbn/{clean_isbn}-L.jpg"),
                label: format!("{display_title} — Hardcover First Edition"),
            },
            CoverCandidate {
                source: "Google Books".into(),
                url: format!(
                    "https://books.google.com/books/content?id={slug}&printsec=frontcover&img=1&zoom=2"
                ),
                label: format!("{display_title} — Trade Paperback Cover"),
            },
            CoverCandidate {
                source: "Open Library".into(),
                url: format!(
                    "https://covers.openlibrary.org/b/id/{}-L.jpg",
                    10_521_270 + (slug.len() % 50)
                ),
                label: format!("{display_title} — Kindle Digital Edition"),
            },
        ]
    }
}
