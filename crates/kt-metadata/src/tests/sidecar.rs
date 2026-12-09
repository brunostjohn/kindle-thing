use crate::{
    SidecarMetadata, http::is_forbidden_ip, sidecar::build_metadata_opf_merging,
    write_metadata_sidecar,
};
use std::fs;

#[test]
fn writes_valid_xml_escaped_comicinfo_and_opf_sidecars_atomically() {
    let dir = std::env::temp_dir().join(format!("kt-sidecar-{}", uuid::Uuid::new_v4()));
    let comic_dir = dir.join("Berserk_v03");
    let book_dir = dir.join("Dune_Calibre");
    fs::create_dir_all(&comic_dir).unwrap();
    fs::create_dir_all(&book_dir).unwrap();

    let comic_meta = SidecarMetadata {
        title: "Berserk <Deluxe> & More".into(),
        author: "Kentaro Miura".into(),
        series: "Berserk".into(),
        series_index: "3".into(),
        isbn: "978-1-59307-020-5".into(),
        asin: "b073zjv2vg".into(),
        description: "Guts \"The Black Swordsman\" & Puck.".into(),
        publisher: "Dark Horse".into(),
        pub_date: "2003-10-22".into(),
        language: "en".into(),
        tags: vec![
            "Dark Fantasy".into(),
            "Action".into(),
            "Seinen".into(),
            "Horror".into(),
        ],
        sort_title: String::new(),
        author_sort: String::new(),
        direction: "rtl".into(),
    };

    // 1. Comic folder -> {folder}/ComicInfo.xml
    let ci_path = write_metadata_sidecar(&comic_dir, true, &comic_meta).unwrap();
    assert_eq!(ci_path, comic_dir.join("ComicInfo.xml"));
    let ci_xml = fs::read_to_string(&ci_path).unwrap();
    let ci_doc = roxmltree::Document::parse(&ci_xml).unwrap();
    let find_tag = |doc: &roxmltree::Document<'_>, name: &str| {
        doc.descendants()
            .find(|n| n.is_element() && n.tag_name().name() == name)
            .and_then(|n| n.text())
            .map(str::to_owned)
    };
    assert_eq!(
        find_tag(&ci_doc, "Title").as_deref(),
        Some("Berserk <Deluxe> & More")
    );
    assert_eq!(find_tag(&ci_doc, "Series").as_deref(), Some("Berserk"));
    assert_eq!(find_tag(&ci_doc, "Number").as_deref(), Some("3"));
    assert_eq!(
        find_tag(&ci_doc, "Writer").as_deref(),
        Some("Kentaro Miura")
    );
    assert_eq!(find_tag(&ci_doc, "Year").as_deref(), Some("2003"));
    assert_eq!(find_tag(&ci_doc, "Month").as_deref(), Some("10"));
    assert_eq!(find_tag(&ci_doc, "Day").as_deref(), Some("22"));
    assert_eq!(find_tag(&ci_doc, "LanguageISO").as_deref(), Some("en"));
    assert_eq!(
        find_tag(&ci_doc, "Manga").as_deref(),
        Some("YesAndRightToLeft")
    );
    assert_eq!(
        find_tag(&ci_doc, "Genre").as_deref(),
        Some("Dark Fantasy, Action, Seinen")
    );
    assert_eq!(
        find_tag(&ci_doc, "Tags").as_deref(),
        Some("Dark Fantasy, Action, Seinen, Horror")
    );
    let notes = find_tag(&ci_doc, "Notes").unwrap();
    assert!(notes.contains("ISBN: 9781593070205"));
    assert!(notes.contains("ASIN: B073ZJV2VG"));

    // 2. Comic archive file -> sibling {stem}.ComicInfo.xml
    let cbz_path = dir.join("Berserk v03.cbz");
    fs::write(&cbz_path, b"fake").unwrap();
    let cbz_ci = write_metadata_sidecar(&cbz_path, true, &comic_meta).unwrap();
    assert_eq!(cbz_ci, dir.join("Berserk v03.ComicInfo.xml"));
    assert!(cbz_ci.is_file());

    // 3. Book file -> sibling {stem}.opf
    let book_meta = SidecarMetadata {
        title: "The Hobbit & There Again".into(),
        author: "J. R. R. Tolkien; Christopher Tolkien".into(),
        series: "Middle-earth".into(),
        series_index: "1".into(),
        isbn: "978-0-547-92822-7".into(),
        asin: "B0079KT81G".into(),
        description: "In a hole in the ground there lived a hobbit.".into(),
        publisher: "Houghton Mifflin".into(),
        pub_date: "1937-09-21".into(),
        language: "en".into(),
        tags: vec!["Fantasy".into(), "Classics".into()],
        sort_title: String::new(),
        author_sort: String::new(),
        direction: "ltr".into(),
    };
    let epub_path = dir.join("The Hobbit.epub");
    fs::write(&epub_path, b"fake").unwrap();
    let opf_path = write_metadata_sidecar(&epub_path, false, &book_meta).unwrap();
    assert_eq!(opf_path, dir.join("The Hobbit.opf"));
    let opf_xml = fs::read_to_string(&opf_path).unwrap();
    let opf_doc = roxmltree::Document::parse(&opf_xml).unwrap();
    assert_eq!(
        find_tag(&opf_doc, "title").as_deref(),
        Some("The Hobbit & There Again")
    );
    let creators: Vec<(String, Option<String>)> = opf_doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "creator")
        .map(|n| {
            let file_as = n
                .attributes()
                .find(|a| a.name() == "file-as")
                .map(|a| a.value().to_owned());
            (n.text().unwrap_or("").to_owned(), file_as)
        })
        .collect();
    assert_eq!(
        creators,
        vec![
            ("J. R. R. Tolkien".into(), Some("Tolkien, J. R. R.".into())),
            (
                "Christopher Tolkien".into(),
                Some("Tolkien, Christopher".into())
            ),
        ]
    );
    let meta_content = |name: &str| {
        opf_doc
            .descendants()
            .find(|n| {
                n.is_element() && n.tag_name().name() == "meta" && n.attribute("name") == Some(name)
            })
            .and_then(|n| n.attribute("content"))
            .map(str::to_owned)
    };
    assert_eq!(
        meta_content("calibre:title_sort").as_deref(),
        Some("Hobbit & There Again, The")
    );
    assert_eq!(
        meta_content("calibre:series").as_deref(),
        Some("Middle-earth")
    );
    assert_eq!(meta_content("calibre:series_index").as_deref(), Some("1"));
    assert!(opf_xml.contains("opf:scheme=\"ISBN\">9780547928227<"));
    assert!(opf_xml.contains("opf:scheme=\"AMAZON\">B0079KT81G<"));

    // 4. Book directory -> {dir}/metadata.opf + atomic overwrite
    let dir_opf = write_metadata_sidecar(&book_dir, false, &book_meta).unwrap();
    assert_eq!(dir_opf, book_dir.join("metadata.opf"));
    let dir_opf2 = write_metadata_sidecar(&book_dir, false, &book_meta).unwrap();
    assert_eq!(dir_opf2, dir_opf);

    // Ensure no temporary files leaked
    let leftovers: Vec<_> = fs::read_dir(&book_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty());

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn sidecar_merge_preserves_calibre_metadata_and_ssrf_blocks_special_ips() {
    let existing_opf = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" unique-identifier="uuid_id" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
    <dc:identifier opf:scheme="calibre" id="calibre_id">42</dc:identifier>
    <dc:identifier opf:scheme="uuid" id="uuid_id">11111111-2222-3333-4444-555555555555</dc:identifier>
    <dc:title>Old Title</dc:title>
    <meta name="calibre:timestamp" content="2024-01-01T00:00:00+00:00" />
    <meta name="calibre:user_metadata:#shelf" content="{&quot;#value#&quot;: &quot;Sci-Fi&quot;}" />
  </metadata>
  <guide>
    <reference type="cover" title="Cover" href="cover.jpg" />
  </guide>
</package>"#;

    let meta = SidecarMetadata {
        title: "New Title".into(),
        author: "Frank Herbert".into(),
        series: "Dune".into(),
        series_index: "1".into(),
        ..Default::default()
    };
    let merged = build_metadata_opf_merging(&meta, Some(existing_opf));
    assert!(
        merged.contains("<dc:title>New Title</dc:title>"),
        "{merged}"
    );
    assert!(merged.contains("id=\"calibre_id\">42<"), "{merged}");
    assert!(
        merged.contains("11111111-2222-3333-4444-555555555555"),
        "{merged}"
    );
    assert!(merged.contains("calibre:timestamp"), "{merged}");
    assert!(merged.contains("calibre:user_metadata:#shelf"), "{merged}");
    assert!(merged.contains("<guide>"), "{merged}");

    // Fresh OPF without existing XML must still emit a valid `uuid_id` identifier
    let fresh = build_metadata_opf_merging(&meta, None);
    assert!(fresh.contains("id=\"uuid_id\""), "{fresh}");

    // SSRF IP filter coverage for 0.0.0.0/8, IPv4-compatible IPv6, and NAT64
    assert!(is_forbidden_ip("0.0.0.0".parse().unwrap()));
    assert!(is_forbidden_ip("0.1.2.3".parse().unwrap()));
    assert!(is_forbidden_ip("::127.0.0.1".parse().unwrap()));
    assert!(is_forbidden_ip("64:ff9b::127.0.0.1".parse().unwrap()));
    assert!(is_forbidden_ip("64:ff9b::10.0.0.1".parse().unwrap()));
    assert!(!is_forbidden_ip("93.184.216.34".parse().unwrap()));
}

#[test]
fn sidecar_merge_drops_stale_epub3_collection_tags() {
    let existing = r##"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Book</dc:title>
    <meta property="belongs-to-collection" id="c1">Old Series</meta>
    <meta refines="#c1" property="collection-type">series</meta>
    <meta refines="#c1" property="group-position">2</meta>
    <meta name="calibre:rating" content="8"/>
  </metadata>
</package>"##;
    let cleared = SidecarMetadata {
        title: "Book".into(),
        ..Default::default()
    };
    let merged = build_metadata_opf_merging(&cleared, Some(existing));
    assert!(!merged.contains("belongs-to-collection"), "{merged}");
    assert!(!merged.contains("group-position"), "{merged}");
    assert!(!merged.contains("collection-type"), "{merged}");
    assert!(merged.contains("calibre:rating"), "{merged}");
}
