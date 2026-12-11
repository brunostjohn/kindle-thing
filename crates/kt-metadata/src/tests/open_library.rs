use crate::{
    LookupResult, lookup_open_library,
    matching::{normalize_volume_lookup_query, pick_best_isbn, text_matches_exact_volume},
    open_library::{
        editions::{
            OlEditionEntry, OlEditionIdentifiers, OlSearchDoc, pick_best_search_doc,
            pick_edition_kindle_asin,
        },
        lookup::lookup_open_library_with_base,
    },
};

#[test]
fn prefers_ebook_over_audible_and_print_editions() {
    let entries = vec![
        OlEditionEntry {
            physical_format: Some("paperback".into()),
            publishers: vec!["Suma".into()],
            identifiers: Some(OlEditionIdentifiers {
                amazon: vec!["855651121X".into()],
            }),
            isbn_13: vec![],
            isbn_10: vec![],
            languages: vec![],
        },
        OlEditionEntry {
            physical_format: Some("Audible eAudiobook".into()),
            publishers: vec!["Audible Studios".into()],
            identifiers: Some(OlEditionIdentifiers {
                amazon: vec!["B08GB58KD5".into()],
            }),
            isbn_13: vec![],
            isbn_10: vec![],
            languages: vec![],
        },
        OlEditionEntry {
            physical_format: Some("eBook".into()),
            publishers: vec!["Ballantine Books".into()],
            identifiers: Some(OlEditionIdentifiers {
                amazon: vec!["B08FHBV4ZX".into()],
            }),
            isbn_13: vec![],
            isbn_10: vec![],
            languages: vec![],
        },
    ];

    let (best, disqualified) = pick_edition_kindle_asin(&entries);
    assert_eq!(best.map(|(_, a)| a).as_deref(), Some("B08FHBV4ZX"));
    assert_eq!(disqualified, vec!["B08GB58KD5".to_owned()]);

    // Amazon Digital Services with missing physical_format beats generic Neutral editions
    let publisher_entries = vec![
        OlEditionEntry {
            physical_format: None,
            publishers: vec!["Unknown".into()],
            identifiers: Some(OlEditionIdentifiers {
                amazon: vec!["B000000001".into()],
            }),
            isbn_13: vec![],
            isbn_10: vec![],
            languages: vec![],
        },
        OlEditionEntry {
            physical_format: None,
            publishers: vec!["Amazon Digital Services".into()],
            identifiers: Some(OlEditionIdentifiers {
                amazon: vec!["B00B7NPRY8".into()],
            }),
            isbn_13: vec![],
            isbn_10: vec![],
            languages: vec![],
        },
    ];
    let (best_pub, _) = pick_edition_kindle_asin(&publisher_entries);
    assert_eq!(best_pub.map(|(_, a)| a).as_deref(), Some("B00B7NPRY8"));
}

#[test]
fn matches_search_doc_strictly_by_title_and_author() {
    let docs = vec![
        OlSearchDoc {
            key: "/works/OL36735881W".into(),
            title: "The Martian / Artemis / Project Hail Mary".into(),
            alternative_title: vec![],
            author_name: vec!["Andy Weir".into()],
            isbn: vec![],
            id_amazon: vec![],
            editions: None,
        },
        OlSearchDoc {
            key: "/works/OL21745884W".into(),
            title: "Project Hail Mary".into(),
            alternative_title: vec![],
            author_name: vec!["Andy Weir".into()],
            isbn: vec!["9780593135204".into()],
            id_amazon: vec!["B08FHBV4ZX".into()],
            editions: None,
        },
    ];
    let matched = pick_best_search_doc(&docs, "Project Hail Mary", "Andy Weir").unwrap();
    assert_eq!(matched.key, "/works/OL21745884W");
    assert!(pick_best_search_doc(&docs, "Completely Unrelated Book", "Andy Weir").is_none());
}

#[test]
fn open_library_lookup_resolves_kindle_asin_and_skips_when_complete() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    // Short-circuits offline without any HTTP request when both ISBN and Kindle ASIN exist
    assert_eq!(
        lookup_open_library("Dune", "Frank Herbert", "9780441172719", "B00B7NPRY8"),
        LookupResult::default()
    );

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("/");
            let body = if path.starts_with("/search.json") {
                r#"{"docs":[{"key":"/works/OL21745884W","title":"Project Hail Mary","author_name":["Andy Weir"],"isbn":["9780593135204"],"id_amazon":["B08GB58KD5","B08FHBV4ZX"]}]}"#
            } else if path.starts_with("/works/OL21745884W/editions.json") {
                r#"{"entries":[{"physical_format":"Audible eAudiobook","publishers":["Audible Studios"],"identifiers":{"amazon":["B08GB58KD5"]}},{"physical_format":"eBook","publishers":["Ballantine Books"],"isbn_13":["9780593135204"],"identifiers":{"amazon":["B08FHBV4ZX"]}}]}"#
            } else {
                "{}"
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let res =
        lookup_open_library_with_base(&format!("http://{addr}"), "Project Hail Mary", "", "", "");
    server.join().unwrap();
    assert_eq!(res.isbn.as_deref(), Some("9780593135204"));
    assert_eq!(res.asin.as_deref(), Some("B08FHBV4ZX"));
    assert_eq!(res.author.as_deref(), Some("Andy Weir"));
}

#[test]
fn broad_manga_volume_matching_prefers_english_isbn_and_rejects_omnibus() {
    assert_eq!(
        normalize_volume_lookup_query("Fullmetal Alchemist Vol. 1"),
        ("Fullmetal Alchemist 1".to_owned(), Some("1".to_owned()))
    );
    assert!(text_matches_exact_volume("鋼の錬金術師 1", "1"));
    assert!(text_matches_exact_volume(
        "Fullmetal Alchemist, Vol. 1",
        "1"
    ));
    assert!(!text_matches_exact_volume("Fullmetal Alchemist 1-3", "1"));
    assert!(!text_matches_exact_volume(
        "Fullmetal Alchemist Vol. 10",
        "1"
    ));

    let isbns = vec!["9784757506206".to_owned(), "9781421519777".to_owned()];
    assert_eq!(pick_best_isbn(&isbns).as_deref(), Some("9781421519777"));
}
