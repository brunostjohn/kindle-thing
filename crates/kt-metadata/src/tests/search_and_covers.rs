use crate::{
    MetadataCandidate, MetadataSearchQuery, MetadataSource,
    covers::{collect_cover_candidates, validate_downloaded_cover_bytes},
    download_cover_image,
    search::{SearchEndpoints, search_metadata_candidates_with_endpoints},
    search_metadata_candidates,
};
use std::time::Duration;

#[test]
fn searches_all_five_providers_in_parallel_dedupes_and_scores_by_comic_mode() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    assert_eq!(MetadataSource::OpenLibrary.label(), "Open Library");
    assert_eq!(MetadataSource::AppleBooks.label(), "Apple Books");
    assert_eq!(MetadataSource::GoogleBooks.label(), "Google Books");
    assert_eq!(MetadataSource::AniList.label(), "AniList");
    assert_eq!(MetadataSource::MangaDex.label(), "MangaDex");

    // Empty query returns empty without hitting any endpoint
    assert!(search_metadata_candidates(&MetadataSearchQuery::default()).is_empty());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let server = std::thread::spawn(move || {
        for _ in 0..10 {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let mut raw_req = Vec::new();
            let mut tmp = [0u8; 4096];
            while let Ok(n) = stream.read(&mut tmp) {
                if n == 0 {
                    break;
                }
                raw_req.extend_from_slice(&tmp[..n]);
                if let Some(hdr_end) = raw_req.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers_str = String::from_utf8_lossy(&raw_req[..hdr_end]);
                    let content_len: usize = headers_str
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if raw_req.len() >= hdr_end + 4 + content_len {
                        break;
                    }
                }
            }
            let req = String::from_utf8_lossy(&raw_req);
            let first_line = req.lines().next().unwrap_or("");
            let mut parts = first_line.split_whitespace();
            let method = parts.next().unwrap_or("GET");
            let path = parts.next().unwrap_or("/");

            let body = if path.starts_with("/search.json") {
                r#"{"docs":[{"title":"Berserk","author_name":["Kentaro Miura"],"publisher":["Dark Horse"],"first_publish_year":1990,"language":["eng"],"subject":["Dark Fantasy","Action"],"isbn":["9781593070205"],"id_amazon":["B073ZJV2VG"],"cover_i":98765,"edition_count":14}]}"#
            } else if path.starts_with("/search?") {
                r#"{"resultCount":1,"results":[{"kind":"ebook","trackName":"Berserk","artistName":"Kentaro Miura","description":"<b>Guts</b> fights apostles.","releaseDate":"2003-11-04T08:00:00Z","genres":["Books","Manga","Dark Fantasy"],"artworkUrl100":"https://is1-ssl.mzstatic.com/image/thumb/Publication/9781593070205.jpg/100x100bb.jpg"}]}"#
            } else if path.starts_with("/volumes") {
                r#"{"items":[{"volumeInfo":{"title":"Berserk","authors":["Kentaro Miura"],"publisher":"Dark Horse","publishedDate":"2003-10-22","description":"<p>Guts seeks vengeance.</p>","categories":["Comics & Graphic Novels / Manga"],"language":"en","industryIdentifiers":[{"type":"ISBN_13","identifier":"9781593070205"}],"imageLinks":{"thumbnail":"http://books.google.com/books/content?id=abc&printsec=frontcover&img=1&zoom=1&edge=curl"}}},{"volumeInfo":{"title":"Berserk","authors":["Kentaro Miura"],"publisher":"Dark Horse","publishedDate":"2003-10-22","industryIdentifiers":[{"type":"ISBN_13","identifier":"9781593070205"}]}}]}"#
            } else if path.starts_with("/graphql")
                && method == "POST"
                && req.contains("type: MANGA")
            {
                r#"{"data":{"Page":{"media":[{"title":{"romaji":"Berserk","english":"Berserk"},"description":"<i>Guts</i>, the &quot;Black Swordsman&quot; &amp; mercenary.<br><br>Dark fantasy classic.","genres":["Action","Dark Fantasy"],"startDate":{"year":1989,"month":8,"day":25},"coverImage":{"extraLarge":"https://s4.anilist.co/file/anilistcdn/media/manga/cover/large/bx30002.jpg","large":"https://s4.anilist.co/file/anilistcdn/media/manga/cover/medium/bx30002.jpg"},"staff":{"edges":[{"role":"Story & Art","node":{"name":{"full":"Kentaro Miura"}}}]},"format":"MANGA"}]}}}"#
            } else if path.starts_with("/manga") {
                r#"{"data":[{"id":"801513ba-a712-498c-8f57-cae55b38cc92","attributes":{"title":{"en":"Berserk"},"description":{"en":"Guts wanders a medieval world."},"year":1989,"originalLanguage":"ja","status":"ongoing","tags":[{"attributes":{"name":{"en":"Action"}}},{"attributes":{"name":{"en":"Fantasy"}}}]},"relationships":[{"type":"author","attributes":{"name":"Kentaro Miura"}},{"type":"cover_art","attributes":{"fileName":"cover01.jpg"}}]}]}"#
            } else {
                "{}"
            };

            let body_len = body.len();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {body_len}\r\nConnection: close\r\n\r\n{body}"
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let ol_base = format!("http://{addr}");
    let ab_base = format!("http://{addr}");
    let gb_url = format!("http://{addr}/volumes");
    let al_url = format!("http://{addr}/graphql");
    let md_base = format!("http://{addr}");
    let endpoints = SearchEndpoints {
        open_library_base: &ol_base,
        apple_books_base: &ab_base,
        google_books_url: &gb_url,
        anilist_url: &al_url,
        mangadex_base: &md_base,
    };

    // 1. Book mode: boosts Apple Books / Google Books / Open Library, deduplicates Google Books duplicate
    let book_results = search_metadata_candidates_with_endpoints(
        &MetadataSearchQuery {
            title: "Berserk".into(),
            author: "Kentaro Miura".into(),
            isbn: String::new(),
            is_comic: false,
        },
        &endpoints,
    );
    assert_eq!(book_results.len(), 5);
    assert!(book_results.iter().all(|c| c.score <= 100));
    assert!(matches!(
        book_results[0].source.as_str(),
        "Apple Books" | "Google Books" | "Open Library"
    ));
    let ab = book_results
        .iter()
        .find(|c| c.source == "Apple Books")
        .unwrap();
    assert_eq!(ab.isbn, "9781593070205");
    assert_eq!(ab.description, "Guts fights apostles.");
    assert_eq!(ab.pub_date, "2003-11-04");
    assert_eq!(ab.tags, vec!["Manga", "Dark Fantasy"]);
    assert_eq!(
        ab.cover_url.as_deref(),
        Some(
            "https://is1-ssl.mzstatic.com/image/thumb/Publication/9781593070205.jpg/1000x1000bb.jpg"
        )
    );

    let gb = book_results
        .iter()
        .find(|c| c.source == "Google Books")
        .unwrap();
    assert_eq!(gb.isbn, "9781593070205");
    assert_eq!(gb.description, "Guts seeks vengeance.");
    let gb_cov = gb.cover_url.as_deref().unwrap();
    assert!(gb_cov.starts_with("https://books.google.com/"));
    assert!(gb_cov.contains("zoom=2"));
    assert!(!gb_cov.contains("edge=curl"));

    let al = book_results.iter().find(|c| c.source == "AniList").unwrap();
    assert_eq!(
        al.description,
        "Guts, the \"Black Swordsman\" & mercenary. Dark fantasy classic."
    );
    assert_eq!(al.pub_date, "1989-08-25");
    assert_eq!(al.author, "Kentaro Miura");
    assert_eq!(al.author_sort, "Miura, Kentaro");

    let md = book_results
        .iter()
        .find(|c| c.source == "MangaDex")
        .unwrap();
    assert_eq!(
        md.cover_url.as_deref(),
        Some(
            "https://uploads.mangadex.org/covers/801513ba-a712-498c-8f57-cae55b38cc92/cover01.jpg.512.jpg"
        )
    );
    assert_eq!(md.author, "Kentaro Miura");

    // 2. Comic mode: boosts AniList & MangaDex to the top
    let comic_results = search_metadata_candidates_with_endpoints(
        &MetadataSearchQuery {
            title: "Berserk v03".into(),
            author: String::new(),
            isbn: String::new(),
            is_comic: true,
        },
        &endpoints,
    );
    assert_eq!(comic_results.len(), 5);
    assert!(comic_results[0].source == "AniList" || comic_results[0].source == "MangaDex");
    assert!(comic_results[1].source == "AniList" || comic_results[1].source == "MangaDex");

    server.join().unwrap();
}

#[test]
fn meta_search_recovers_from_google_429_messy_titles_and_filters_unrelated_manga() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(false).unwrap();
    let addr = listener.local_addr().unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let done_srv = Arc::clone(&done);

    let server = std::thread::spawn(move || {
        let _ = listener.set_nonblocking(true);
        while !done_srv.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let mut raw_req = Vec::new();
            let mut tmp = [0u8; 4096];
            while let Ok(n) = stream.read(&mut tmp) {
                if n == 0 {
                    break;
                }
                raw_req.extend_from_slice(&tmp[..n]);
                if let Some(hdr_end) = raw_req.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers_str = String::from_utf8_lossy(&raw_req[..hdr_end]);
                    let content_len: usize = headers_str
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if raw_req.len() >= hdr_end + 4 + content_len {
                        break;
                    }
                }
            }
            let req = String::from_utf8_lossy(&raw_req);
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");

            let (status, body) = if path.starts_with("/volumes") {
                (
                    "429 Too Many Requests",
                    r#"{"error":{"code":429,"message":"Quota exceeded"}}"#,
                )
            } else if path.starts_with("/search.json") {
                if path.contains("title=The+Way+of+Kings")
                    && path.contains("author=Brandon+Sanderson")
                {
                    (
                        "200 OK",
                        r#"{"docs":[{"title":"The Way of Kings","author_name":["Brandon Sanderson"],"publisher":["Tor Books"],"first_publish_year":2010,"isbn":["9780765326355"],"id_amazon":["B003P2WO5E"],"cover_i":123456}]}"#,
                    )
                } else {
                    ("200 OK", r#"{"docs":[]}"#)
                }
            } else if path.starts_with("/search?") {
                (
                    "200 OK",
                    r#"{"resultCount":1,"results":[{"kind":"ebook","trackName":"The Way of Kings","artistName":"Brandon Sanderson","description":"Epic fantasy on Roshar.","releaseDate":"2010-08-31T07:00:00Z","genres":["Books","Epic Fantasy"],"artworkUrl100":"https://is1-ssl.mzstatic.com/image/thumb/Publication/9781429992800.jpg/100x100bb.jpg"}]}"#,
                )
            } else if path.starts_with("/graphql") {
                (
                    "200 OK",
                    r#"{"data":{"Page":{"media":[{"title":{"romaji":"Ou no Michi","english":"Road of the King"},"description":"Unrelated manga.","genres":["Action"],"staff":{"edges":[{"role":"Story","node":{"name":{"full":"Taro Yamada"}}}]},"format":"MANGA"}]}}}"#,
                )
            } else if path.starts_with("/manga") {
                (
                    "200 OK",
                    r#"{"data":[{"id":"1111","attributes":{"title":{"en":"Way of the Househusband"},"description":{"en":"Comedy manga."},"tags":[]},"relationships":[{"type":"author","attributes":{"name":"Kousuke Oono"}}]}]}"#,
                )
            } else {
                ("200 OK", "{}")
            };

            let body_len = body.len();
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {body_len}\r\nConnection: close\r\n\r\n{body}"
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let base = format!("http://{addr}");
    let gb_url = format!("http://{addr}/volumes");
    let al_url = format!("http://{addr}/graphql");
    let endpoints = SearchEndpoints {
        open_library_base: &base,
        apple_books_base: &base,
        google_books_url: &gb_url,
        anilist_url: &al_url,
        mangadex_base: &base,
    };

    let results = search_metadata_candidates_with_endpoints(
        &MetadataSearchQuery {
            title: "The Stormlight Archive 01 - The Way of Kings".into(),
            author: "Sanderson, Brandon".into(),
            isbn: String::new(),
            is_comic: false,
        },
        &endpoints,
    );
    done.store(true, Ordering::Relaxed);
    server.join().unwrap();

    assert_eq!(results.len(), 2, "got: {results:?}");
    assert!(
        results
            .iter()
            .any(|c| c.source == "Apple Books" && c.title == "The Way of Kings")
    );
    assert!(
        results
            .iter()
            .any(|c| c.source == "Open Library" && c.asin == "B003P2WO5E")
    );
    // Neither unrelated manga from AniList nor MangaDex should pollute novel search results!
    assert!(
        results
            .iter()
            .all(|c| c.source != "AniList" && c.source != "MangaDex"),
        "unrelated comic sources leaked into book search: {results:?}"
    );
}

#[test]
fn collects_cover_candidates_and_enforces_safe_https_download_validation() {
    let candidates = vec![
        MetadataCandidate {
            source: "Google Books".into(),
            title: "Dune".into(),
            pub_date: "1965".into(),
            isbn: "9780441172719".into(),
            cover_url: Some("https://books.google.com/books/content?id=1&zoom=2".into()),
            ..Default::default()
        },
        MetadataCandidate {
            source: "Google Books".into(),
            title: "Dune (Dup)".into(),
            cover_url: Some("https://books.google.com/books/content?id=1&zoom=2".into()),
            ..Default::default()
        },
        MetadataCandidate {
            source: "Unsafe".into(),
            title: "Local".into(),
            cover_url: Some("http://example.com/cover.jpg".into()),
            ..Default::default()
        },
        MetadataCandidate {
            source: "AniList".into(),
            title: "Dune Manga".into(),
            cover_url: Some("https://s4.anilist.co/cover.jpg".into()),
            ..Default::default()
        },
    ];

    let covers = collect_cover_candidates(&candidates, "978-0-441-17271-9");
    assert_eq!(covers.len(), 3);
    assert_eq!(
        covers[0].url,
        "https://covers.openlibrary.org/b/isbn/9780441172719-L.jpg?default=false"
    );
    assert_eq!(
        covers[1].url,
        "https://books.google.com/books/content?id=1&zoom=2"
    );
    assert_eq!(covers[1].label, "Dune (1965)");
    assert_eq!(covers[2].url, "https://s4.anilist.co/cover.jpg");

    // SSRF & non-HTTPS rejection in download_cover_image
    for bad_url in [
        "http://covers.openlibrary.org/b/id/1-L.jpg",
        "file:///etc/passwd",
        "ftp://example.com/cover.jpg",
        "https://localhost/cover.jpg",
        "https://foo.localhost/cover.jpg",
        "https://printer.local/cover.jpg",
        "https://metadata.internal/cover.jpg",
        "https://127.0.0.1/cover.jpg",
        "https://10.0.0.2/cover.jpg",
        "https://192.168.1.10/cover.jpg",
        "https://169.254.169.254/latest/meta-data/",
        "https://[::1]/cover.jpg",
        "https://[::ffff:127.0.0.1]/cover.jpg",
    ] {
        assert!(
            download_cover_image(bad_url).is_err(),
            "expected rejection for {bad_url}"
        );
    }

    // Byte sniffing validation (valid minimal 1x1 PNG + JPEG/GIF/WebP + invalid payloads)
    const TINY_PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, b'I', b'D', b'A', b'T', 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ];
    assert!(validate_downloaded_cover_bytes(TINY_PNG).is_ok());
    assert!(validate_downloaded_cover_bytes(&[0xFF, 0xD8, 0xFF, 0xE0]).is_ok());
    assert!(validate_downloaded_cover_bytes(b"GIF89a").is_ok());
    assert!(validate_downloaded_cover_bytes(b"RIFF\x00\x00\x00\x00WEBP").is_ok());
    assert!(validate_downloaded_cover_bytes(b"").is_err());
    assert!(validate_downloaded_cover_bytes(b"<html>not an image</html>").is_err());
}
