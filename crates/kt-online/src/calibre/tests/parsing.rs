use super::{TestDir, write_file};
use crate::calibre::{
    MAX_OPF_BYTES, find_sibling_calibre_sidecar, find_sibling_stem_opf_sidecar,
    html::strip_html_to_plain_text, is_calibre_book_folder, opf::parse_calibre_rating,
    parse_calibre_book_folder, scan_calibre_library, search_calibre_books,
};

#[test]
fn parses_full_calibre_metadata_opf_and_prioritizes_formats() {
    let tmp = TestDir::new("full-opf");
    let book_dir = tmp.path().join("Frank Herbert").join("Dune (42)");
    let opf = r#"<?xml version='1.0' encoding='utf-8'?>
<package xmlns="http://www.idpf.org/2007/opf" unique-identifier="uuid_id" version="2.0">
    <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
        <dc:identifier opf:scheme="calibre" id="calibre_id">42</dc:identifier>
        <dc:identifier opf:scheme="uuid" id="uuid_id">550e8400-e29b-41d4-a716-446655440000</dc:identifier>
        <dc:title>Dune</dc:title>
        <dc:creator opf:file-as="Herbert, Frank" opf:role="aut">Frank Herbert</dc:creator>
        <dc:creator opf:file-as="Anderson, Brian" opf:role="aut">Brian Herbert</dc:creator>
        <dc:contributor opf:file-as="calibre" opf:role="bkp">calibre (7.10.0)</dc:contributor>
        <dc:description>&lt;div&gt;&lt;p&gt;Set on the desert planet &lt;b&gt;Arrakis&lt;/b&gt;&amp;mdash;also called &lt;em&gt;Dune&lt;/em&gt;.&lt;/p&gt;&lt;p&gt;Spice &amp;amp; prophecy.&lt;/p&gt;&lt;/div&gt;</dc:description>
        <dc:publisher>Ace Books</dc:publisher>
        <dc:identifier opf:scheme="ISBN">978-0-441-17271-9</dc:identifier>
        <dc:identifier opf:scheme="MOBI-ASIN">b00b7npry8</dc:identifier>
        <dc:language>eng</dc:language>
        <dc:subject>Science Fiction</dc:subject>
        <dc:subject>Classic</dc:subject>
        <dc:subject>science fiction</dc:subject>
        <meta name="calibre:series" content="Dune Chronicles"/>
        <meta name="calibre:series_index" content="1.0"/>
        <meta name="calibre:rating" content="10"/>
    </metadata>
    <guide>
        <reference type="cover" title="Cover" href="cover.jpg"/>
    </guide>
</package>"#;

    write_file(&book_dir.join("metadata.opf"), opf.as_bytes());
    write_file(&book_dir.join("cover.jpg"), b"fake-jpeg-bytes");
    write_file(&book_dir.join("Dune - Frank Herbert.pdf"), b"%PDF-1.4");
    write_file(&book_dir.join("Dune - Frank Herbert.mobi"), b"BOOKMOBI");
    write_file(&book_dir.join("Dune - Frank Herbert.epub"), b"PK\x03\x04");
    // macOS AppleDouble file must be ignored
    write_file(
        &book_dir.join("._Dune - Frank Herbert.epub"),
        b"appledouble",
    );

    assert!(is_calibre_book_folder(&book_dir));

    let entry = parse_calibre_book_folder(&book_dir).expect("parse Dune");
    assert_eq!(entry.book_dir, book_dir);
    assert_eq!(entry.title, "Dune");
    assert_eq!(entry.authors, vec!["Frank Herbert", "Brian Herbert"]);
    assert_eq!(entry.author_display(), "Frank Herbert; Brian Herbert");
    assert_eq!(entry.series.as_deref(), Some("Dune Chronicles"));
    assert_eq!(entry.series_index.as_deref(), Some("1"));
    assert_eq!(entry.isbn.as_deref(), Some("9780441172719"));
    assert_eq!(entry.asin.as_deref(), Some("B00B7NPRY8"));
    assert_eq!(entry.tags, vec!["Science Fiction", "Classic"]);
    assert_eq!(entry.rating, Some(5));
    assert_eq!(entry.publisher.as_deref(), Some("Ace Books"));
    assert_eq!(
        entry.description.as_deref(),
        Some("Set on the desert planet Arrakis\u{2014}also called Dune. Spice & prophecy.")
    );
    assert_eq!(entry.language.as_deref(), Some("eng"));
    assert_eq!(
        entry.cover_path.as_deref(),
        Some(book_dir.join("cover.jpg").as_path())
    );

    // EPUB must be selected over MOBI and PDF, and available_formats ordered by priority.
    assert_eq!(entry.primary_format, "EPUB");
    assert_eq!(
        entry.primary_file,
        book_dir.join("Dune - Frank Herbert.epub")
    );
    let labels: Vec<&str> = entry
        .available_formats
        .iter()
        .map(|(fmt, _)| fmt.as_str())
        .collect();
    assert_eq!(labels, vec!["EPUB", "MOBI", "PDF"]);
}

#[test]
fn rounds_calibre_rating_and_supports_epub3_collection_fallback() {
    let tmp = TestDir::new("rating-epub3");
    let book_dir = tmp.path().join("Ursula K. Le Guin").join("Left Hand (7)");
    let opf = r##"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
    <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
        <dc:title>The Left Hand of Darkness</dc:title>
        <dc:creator>Ursula K. Le Guin</dc:creator>
        <dc:identifier>AMAZON:B00YBA7PGW</dc:identifier>
        <meta name="calibre:rating" content="7"/>
        <meta property="belongs-to-collection" id="c01">Hainish Cycle</meta>
        <meta refines="#c01" property="collection-type">series</meta>
        <meta refines="#c01" property="group-position">4</meta>
    </metadata>
</package>"##;

    write_file(&book_dir.join("metadata.opf"), opf.as_bytes());
    write_file(&book_dir.join("Left Hand.azw3"), b"azw3-data");
    write_file(&book_dir.join("Left Hand.fb2.zip"), b"fb2zip-data");
    write_file(&book_dir.join("cover.webp"), b"webp");

    let entry = parse_calibre_book_folder(&book_dir).expect("parse EPUB 3 OPF");
    assert_eq!(entry.rating, Some(4)); // 7 / 2 = 3.5 -> rounds to 4 stars
    assert_eq!(entry.series.as_deref(), Some("Hainish Cycle"));
    assert_eq!(entry.series_index.as_deref(), Some("4"));
    assert_eq!(entry.asin.as_deref(), Some("B00YBA7PGW"));
    assert_eq!(entry.primary_format, "AZW3");
    assert_eq!(
        entry.cover_path.as_deref(),
        Some(book_dir.join("cover.webp").as_path())
    );
}

#[test]
fn sibling_sidecar_enriches_dropped_file_and_ignores_comic_image_folders() {
    let tmp = TestDir::new("sidecar-and-comic");

    // 1. Plain folder of comic page images must NOT be mistaken for a Calibre book folder
    let comic_dir = tmp.path().join("Akira Vol 1");
    write_file(&comic_dir.join("001.jpg"), b"\xFF\xD8\xFF\xE0");
    write_file(&comic_dir.join("002.jpg"), b"\xFF\xD8\xFF\xE0");
    write_file(&comic_dir.join("ComicInfo.xml"), b"<ComicInfo/>");
    assert!(!is_calibre_book_folder(&comic_dir));
    assert!(find_sibling_calibre_sidecar(&comic_dir.join("001.jpg")).is_none());

    // Even a comic folder with a stray metadata.opf but ONLY image pages is NOT a Calibre book folder
    write_file(
        &comic_dir.join("metadata.opf"),
        br#"<package><metadata/></package>"#,
    );
    assert!(!is_calibre_book_folder(&comic_dir));
    assert!(find_sibling_calibre_sidecar(&comic_dir.join("001.jpg")).is_none());

    // 2. Single book dropped from a Calibre folder gets enriched via sibling metadata.opf
    let book_dir = tmp.path().join("Calibre").join("Neuromancer (5)");
    let opf = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
    <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
        <dc:title>Neuromancer</dc:title>
        <dc:creator>William Gibson</dc:creator>
        <dc:identifier opf:scheme="ISBN">9780441569595</dc:identifier>
        <dc:identifier opf:scheme="ASIN">B000O76ON6</dc:identifier>
        <meta name="calibre:series" content="Sprawl"/>
        <meta name="calibre:series_index" content="1"/>
    </metadata>
</package>"#;
    let epub = book_dir.join("Neuromancer.epub");
    let cover = book_dir.join("cover.png");
    write_file(&book_dir.join("metadata.opf"), opf.as_bytes());
    write_file(&epub, b"PK\x03\x04");
    write_file(&cover, b"\x89PNG\r\n\x1a\n");

    let sidecar = find_sibling_calibre_sidecar(&epub).expect("should find sibling Calibre sidecar");
    assert_eq!(sidecar.title, "Neuromancer");
    assert_eq!(sidecar.author_display(), "William Gibson");
    assert_eq!(sidecar.series.as_deref(), Some("Sprawl"));
    assert_eq!(sidecar.series_index.as_deref(), Some("1"));
    assert_eq!(sidecar.isbn.as_deref(), Some("9780441569595"));
    assert_eq!(sidecar.asin.as_deref(), Some("B000O76ON6"));
    assert_eq!(sidecar.cover_path.as_deref(), Some(cover.as_path()));

    // Standalone EPUB outside any Calibre folder returns None
    let standalone = tmp.path().join("Standalone.epub");
    write_file(&standalone, b"PK\x03\x04");
    assert!(find_sibling_calibre_sidecar(&standalone).is_none());
}

#[test]
fn format_priority_order_matches_full_specification() {
    let tmp = TestDir::new("format-prio");
    let dir = tmp.path().join("Priority Book (1)");
    let ordered_exts = [
        "epub", "azw3", "fb2", "fb2.zip", "mobi", "azw", "prc", "docx", "odt", "md", "markdown",
        "html", "htm", "xhtml", "rtf", "txt", "tex", "org", "adoc", "asciidoc", "pdf", "cbz",
        "cbr", "cb7", "cbt", "kfx",
    ];
    write_file(
        &dir.join("metadata.opf"),
        br#"<package xmlns="http://www.idpf.org/2007/opf"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Formats</dc:title></metadata></package>"#,
    );
    for ext in ordered_exts {
        write_file(&dir.join(format!("book.{ext}")), b"placeholder");
    }

    let entry = parse_calibre_book_folder(&dir).expect("parse format ladder");
    let actual_names: Vec<String> = entry
        .available_formats
        .iter()
        .map(|(_, p)| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    let expected_names: Vec<String> = ordered_exts.iter().map(|e| format!("book.{e}")).collect();
    assert_eq!(actual_names, expected_names);
    assert_eq!(entry.primary_format, "EPUB");
}

#[test]
fn enforces_opf_size_limit_depth_cap_and_html_sanitization() {
    let tmp = TestDir::new("limits-and-html");

    // 1. Oversized metadata.opf (> 4 MB) must be rejected
    let big_dir = tmp.path().join("Oversized (1)");
    write_file(
        &big_dir.join("metadata.opf"),
        &vec![b' '; (MAX_OPF_BYTES as usize) + 1],
    );
    write_file(&big_dir.join("book.epub"), b"PK\x03\x04");
    assert!(!is_calibre_book_folder(&big_dir));
    assert!(parse_calibre_book_folder(&big_dir).is_err());

    // 2. Depth 1, 2, 3 are scanned; depth 4 is skipped; broken OPF does not abort scan
    let lib = tmp.path().join("DeepLib");
    let valid_opf = |title: &str| {
        format!(
            r#"<package xmlns="http://www.idpf.org/2007/opf"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>{title}</dc:title><dc:creator>Author</dc:creator></metadata></package>"#
        )
    };
    write_file(
        &lib.join("Flat (1)").join("metadata.opf"),
        valid_opf("Flat").as_bytes(),
    );
    write_file(&lib.join("Flat (1)").join("a.epub"), b"data");

    write_file(
        &lib.join("Shelf")
            .join("Author")
            .join("Level3 (3)")
            .join("metadata.opf"),
        valid_opf("Level3").as_bytes(),
    );
    write_file(
        &lib.join("Shelf")
            .join("Author")
            .join("Level3 (3)")
            .join("a.epub"),
        b"data",
    );

    write_file(
        &lib.join("A")
            .join("B")
            .join("C")
            .join("TooDeep (4)")
            .join("metadata.opf"),
        valid_opf("TooDeep").as_bytes(),
    );
    write_file(
        &lib.join("A")
            .join("B")
            .join("C")
            .join("TooDeep (4)")
            .join("a.epub"),
        b"data",
    );

    // Malformed OPF at depth 1
    write_file(
        &lib.join("Broken (2)").join("metadata.opf"),
        b"<package><unclosed",
    );
    write_file(&lib.join("Broken (2)").join("a.epub"), b"data");

    let mut log = Vec::new();
    let scanned = scan_calibre_library(&lib, |s, t| log.push((s, t))).expect("scan DeepLib");
    let titles: Vec<&str> = scanned.iter().map(|b| b.title.as_str()).collect();
    assert_eq!(titles, vec!["Flat", "Level3"]);
    assert_eq!(log.first(), Some(&(0, 3)));
    assert_eq!(log.last(), Some(&(3, 3)));

    // 3. HTML stripping edge cases & rating conversions
    assert_eq!(
        strip_html_to_plain_text(
            "<style>p{color:red}</style><!-- hidden --><p>2 &lt; 3 &amp; 5 &gt; 4</p><script>bad()</script><p>Don&#39;t panic&#x2026;</p>"
        ),
        "2 < 3 & 5 > 4 Don't panic\u{2026}"
    );
    assert_eq!(parse_calibre_rating("0"), Some(0));
    assert_eq!(parse_calibre_rating("7"), Some(4));
    assert_eq!(parse_calibre_rating("10.0"), Some(5));
    assert_eq!(parse_calibre_rating("-2"), None);
    assert_eq!(parse_calibre_rating("nope"), None);
}

#[test]
fn reads_sibling_stem_opf_sidecar_and_matches_series_index_search() {
    let tmp = TestDir::new("stem-opf-sidecar");
    let epub = tmp.path().join("Words of Radiance.epub");
    let sidecar = tmp.path().join("Words of Radiance.opf");
    write_file(&epub, b"epub");
    let opf = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Words of Radiance</dc:title>
    <dc:creator>Brandon Sanderson</dc:creator>
    <meta name="calibre:series" content="The Stormlight Archive"/>
    <meta name="calibre:series_index" content="02.0"/>
    <meta name="calibre:title_sort" content="Words of Radiance"/>
  </metadata>
</package>"#;
    write_file(&sidecar, opf.as_bytes());

    let parsed = find_sibling_stem_opf_sidecar(&epub).expect("sibling {stem}.opf must load");
    assert_eq!(parsed.title, "Words of Radiance");
    assert_eq!(parsed.series.as_deref(), Some("The Stormlight Archive"));
    assert_eq!(parsed.series_index.as_deref(), Some("2"));
    assert_eq!(parsed.sort_title.as_deref(), Some("Words of Radiance"));

    // Search must also match series index tokens (both `2` and `#2`)
    let books = [parsed];
    assert_eq!(search_calibre_books(&books, "stormlight #2").len(), 1);
    assert_eq!(search_calibre_books(&books, "stormlight 2").len(), 1);
    assert_eq!(search_calibre_books(&books, "stormlight 9").len(), 0);
}
