use crate::zlibrary::{
    ZlibBook, ZlibError, ZlibSession,
    filename::{clean_zlib_filename, parse_content_disposition_filename},
    http::classify_eapi_error,
    normalize_domain,
    parse::{clean_zlib_description, parse_eapi_book},
    select_best_series_editions,
};
use std::fs;
use uuid::Uuid;

#[test]
fn normalizes_valid_and_rejects_bad_domains() {
    assert_eq!(
        normalize_domain("z-lib.sk/"),
        Some("https://z-lib.sk".to_owned())
    );
    assert_eq!(
        normalize_domain("https://Z-Lib.BY/"),
        Some("https://z-lib.by".to_owned())
    );
    assert_eq!(normalize_domain(""), None);
    assert_eq!(normalize_domain("ftp://z-lib.sk"), None);
    assert_eq!(normalize_domain("https://user:pass@z-lib.sk"), None);
}

#[test]
fn parses_eapi_book_and_identifiers() {
    let sample = serde_json::json!({
        "id": 11735659,
        "hash": "7659fb",
        "title": "Dune",
        "author": "Frank Herbert",
        "series": "Dune Saga",
        "volume": "1",
        "year": 2019,
        "publisher": "Penguin",
        "identifier": "9780593099322,059309932X,B00B7NPRY8",
        "language": "English",
        "pages": 690,
        "cover": "https://covers.example.com/dune.jpg",
        "filesize": 1936779,
        "filesizeString": "1.85 MB",
        "extension": "epub",
        "dl": "/dl/abc123",
        "categories": { "577": "Science Fiction - Space Opera" },
        "description": "<p>Set on <i>Arrakis</i>&mdash;a desert world.</p>"
    });

    let book = parse_eapi_book("https://z-lib.by", &sample).unwrap();
    assert_eq!(book.id, "11735659");
    assert_eq!(book.hash, "7659fb");
    assert_eq!(book.title, "Dune");
    assert_eq!(book.series, "Dune Saga");
    assert_eq!(book.volume, "1");
    assert_eq!(book.isbn, "9780593099322");
    assert_eq!(book.asin, "B00B7NPRY8");
    assert_eq!(book.pages, Some(690));
    assert_eq!(book.description, "Set on Arrakis—a desert world.");
    assert!(book.categories.contains(&"Science Fiction".to_owned()));
}

#[test]
fn classifies_daily_limit_and_auth_errors() {
    assert!(classify_eapi_error("Daily limit reached (5/5)", false).is_daily_limit());
    assert!(classify_eapi_error("Please login", false).is_auth_required());
    assert!(matches!(
        classify_eapi_error("Invalid credentials", true),
        ZlibError::SessionExpired { .. }
    ));
}

#[test]
fn deduplicates_and_orders_book_series_preferring_epub() {
    let mk = |id: &str, title: &str, vol: &str, ext: &str, lang: &str| ZlibBook {
        id: id.into(),
        hash: "abc".into(),
        title: title.into(),
        author: "Frank Herbert".into(),
        series: "Dune Saga".into(),
        volume: vol.into(),
        language: lang.into(),
        extension: ext.into(),
        filesize_bytes: 1_000_000,
        ..Default::default()
    };
    let candidates = vec![
        mk("1", "Dune", "1", "pdf", "English"),
        mk("2", "Dune", "1", "epub", "English"),
        mk("3", "Dune Messiah", "2", "mobi", "English"),
        mk("4", "Dune Messiah", "2", "epub", "English"),
        mk("5", "Children of Dune", "3", "azw3", "English"),
        mk(
            "6",
            "Dune Complete Box Set (Books 1-6)",
            "",
            "epub",
            "English",
        ),
    ];

    let resolved = select_best_series_editions("Dune Saga", "Frank Herbert", "English", candidates);
    assert_eq!(resolved.len(), 3);
    assert_eq!(resolved[0].id, "2"); // EPUB beats PDF for Vol 1
    assert_eq!(resolved[1].id, "4"); // EPUB beats MOBI for Vol 2
    assert_eq!(resolved[2].id, "5"); // Vol 3 AZW3 kept, Box Set excluded
}

#[test]
fn cleans_zlib_domain_suffix_from_filenames() {
    assert_eq!(
        clean_zlib_filename("Dune (Frank Herbert) (z-library.sk, 1lib.sk).epub"),
        "Dune (Frank Herbert).epub"
    );
    assert_eq!(
        parse_content_disposition_filename("attachment; filename*=UTF-8''Dune%20Messiah.epub"),
        Some("Dune Messiah.epub".to_owned())
    );
}

#[test]
fn session_round_trip_persistence() {
    let dir = std::env::temp_dir().join(format!("kt-zlib-sess-{}", Uuid::new_v4()));
    let sess = ZlibSession {
        domain: "https://z-lib.by".into(),
        email: "reader@example.com".into(),
        name: "Reader".into(),
        user_id: "12345".into(),
        user_key: "secretkey".into(),
        daily_used: Some(2),
        daily_limit: Some(10),
        personal_domains: vec!["https://personal.z-lib.by".into()],
    };
    sess.save(&dir).unwrap();
    let loaded = ZlibSession::load(&dir);
    assert_eq!(loaded, sess);
    assert_eq!(loaded.daily_remaining(), Some(8));
    assert_eq!(
        loaded.quota_summary().as_deref(),
        Some("8 of 10 downloads remaining today")
    );
    ZlibSession::clear_file(&dir);
    assert!(!ZlibSession::load(&dir).is_authenticated());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cleans_marc_physical_dimensions_and_escapes_in_zlib_descriptions() {
    assert_eq!(
        clean_zlib_description(
            r#"195 p. : 19 cm, \"Shocked by the death of his foster father and the revelation that his real father is the demon lord.\"--P. [4] of cover."#
        ),
        "Shocked by the death of his foster father and the revelation that his real father is the demon lord."
    );
    assert_eq!(clean_zlib_description("1 v. (unpaged) : 20 cm"), "");
    assert_eq!(
        clean_zlib_description(r#"178, [3] p. : 19 cm, \"A new journey begins.\""#),
        "A new journey begins."
    );
}

#[test]
fn parse_eapi_book_dedupes_title_copied_into_author_and_drops_placeholder_covers() {
    let raw = serde_json::json!({
        "id": 999,
        "hash": "abc123",
        "title": "Blue Exorcist v16 (2016)",
        "author": "Blue Exorcist v16 (2016)",
        "extension": "cbz",
        "cover": "https://z-lib.by/img/cover-not-exists.png",
        "description": r#"195 p. : 19 cm, \"Shocked by the death...\""#
    });
    let book = parse_eapi_book("https://z-lib.by", &raw).expect("valid book");
    assert_eq!(book.title, "Blue Exorcist v16 (2016)");
    assert!(
        book.author.is_empty(),
        "duplicate title-as-author should be cleared"
    );
    assert!(
        book.cover_url.is_none(),
        "placeholder cover should be dropped"
    );
    assert_eq!(book.description, "Shocked by the death...");
}
