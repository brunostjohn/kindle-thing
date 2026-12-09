use super::chapters::{extract_chunk_heading_title, split_mobi_html_into_chapters};
use super::html_scan::rewrite_recindex_images;
use super::*;
use image::{Rgb, RgbImage};
use kt_media::images::encode_opaque_jpeg_rgb;
use std::{
    borrow::Cow,
    fs::{self, File},
    io::Read,
};
use uuid::Uuid;

fn build_synthetic_palmdoc_mobi(html: &str, img_bytes: &[u8]) -> Vec<u8> {
    // Simple PalmDOC compression: emit literal runs of up to 8 bytes
    let mut compressed = Vec::new();
    for chunk in html.as_bytes().chunks(8) {
        compressed.push(chunk.len() as u8);
        compressed.extend_from_slice(chunk);
    }

    // Build EXTH header with author (100), publisher (101), description (103), cover offset (201), title (503)
    let mut exth_body = Vec::new();
    let mut push_exth = |rtype: u32, val: &[u8]| {
        exth_body.extend_from_slice(&rtype.to_be_bytes());
        exth_body.extend_from_slice(&((8 + val.len()) as u32).to_be_bytes());
        exth_body.extend_from_slice(val);
    };
    push_exth(100, b"Jules Verne");
    push_exth(101, b"Hetzel Press");
    push_exth(103, b"Classic voyage.");
    push_exth(201, &0u32.to_be_bytes());
    push_exth(503, b"Twenty Thousand Leagues");
    let mut exth = Vec::new();
    exth.extend_from_slice(b"EXTH");
    exth.extend_from_slice(&((12 + exth_body.len()) as u32).to_be_bytes());
    exth.extend_from_slice(&5u32.to_be_bytes());
    exth.extend_from_slice(&exth_body);

    // Record 0: 16-byte PalmDOC + 232-byte MOBI header + EXTH
    let mut rec0 = vec![0u8; 16 + 232];
    rec0[0..2].copy_from_slice(&2u16.to_be_bytes()); // PalmDOC compression
    rec0[4..8].copy_from_slice(&(html.len() as u32).to_be_bytes());
    rec0[8..10].copy_from_slice(&1u16.to_be_bytes()); // 1 text record
    rec0[10..12].copy_from_slice(&4096u16.to_be_bytes());
    rec0[12..14].copy_from_slice(&0u16.to_be_bytes()); // unencrypted
    rec0[16..20].copy_from_slice(b"MOBI");
    rec0[20..24].copy_from_slice(&232u32.to_be_bytes());
    rec0[28..32].copy_from_slice(&65001u32.to_be_bytes()); // UTF-8
    rec0[108..112].copy_from_slice(&2u32.to_be_bytes()); // first_image_index = record 2
    rec0[128..132].copy_from_slice(&0x40u32.to_be_bytes()); // EXTH flag
    rec0.extend_from_slice(&exth);

    let records: [&[u8]; 3] = [&rec0, &compressed, img_bytes];
    let mut pdb = vec![0u8; 78 + records.len() * 8];
    pdb[0..9].copy_from_slice(b"TestMobi\0");
    pdb[76..78].copy_from_slice(&(records.len() as u16).to_be_bytes());
    let mut offset = pdb.len() as u32;
    for (i, rec) in records.iter().enumerate() {
        let base = 78 + i * 8;
        pdb[base..base + 4].copy_from_slice(&offset.to_be_bytes());
        offset += rec.len() as u32;
    }
    for rec in records {
        pdb.extend_from_slice(rec);
    }
    pdb
}

#[test]
fn decompresses_palmdoc_and_extracts_mobi_to_epub() {
    let dir = std::env::temp_dir().join(format!("kindle-mobi-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let mobi_path = dir.join("voyage.mobi");
    let epub_path = dir.join("voyage.epub");

    let img = RgbImage::from_pixel(120, 180, Rgb([20, 90, 160]));
    let jpg = encode_opaque_jpeg_rgb(&img, 85).unwrap();
    let html = "<html><body><h1>Chapter 1</h1><p>Under the sea.</p><img recindex=\"00001\"/><mbp:pagebreak/><h1>Chapter 2</h1><p>The Nautilus.</p></body></html>";
    fs::write(&mobi_path, build_synthetic_palmdoc_mobi(html, &jpg)).unwrap();

    let extracted = extract_mobi_content(&mobi_path).unwrap();
    assert_eq!(extracted.title, "Twenty Thousand Leagues");
    assert_eq!(extracted.authors, vec!["Jules Verne"]);
    assert_eq!(extracted.publisher.as_deref(), Some("Hetzel Press"));
    assert_eq!(extracted.chapters.len(), 2);
    assert_eq!(extracted.chapters[0].0, "Chapter 1");
    assert_eq!(extracted.chapters[1].0, "Chapter 2");
    assert!(
        extracted.chapters[0]
            .1
            .contains("src=\"images/img_00001.jpg\"")
    );
    assert_eq!(extracted.cover_image_name.as_deref(), Some("img_00001.jpg"));

    write_extracted_mobi_as_epub(&extracted, &epub_path, "", "").unwrap();
    assert!(epub_path.exists());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn extracts_real_chapter_headings_and_writes_them_to_nav_xhtml() {
    let html = concat!(
        "<html><body>",
        "<h1 class=\"ch\">Chapter 3: Verification &amp; Summary</h1><p>Body A.</p>",
        "<mbp:pagebreak/>",
        "<h2><span>Part II</span> &mdash; <em>The Nautilus</em></h2><p>Body B.</p>",
        "<mbp:pagebreak/>",
        "<h1>Ch&#32;&#x49;&#x49;</h1><p>Body C.</p>",
        "<mbp:pagebreak/>",
        "<p>An untitled epilogue with no heading tag.</p>",
        "</body></html>",
    );

    let chapters = split_mobi_html_into_chapters(html);
    assert_eq!(chapters.len(), 4);
    assert_eq!(chapters[0].0, "Chapter 3: Verification & Summary");
    assert_eq!(chapters[1].0, "Part II — The Nautilus");
    assert_eq!(chapters[2].0, "Ch II");
    assert_eq!(chapters[3].0, "Section 4");

    let dir = std::env::temp_dir().join(format!("kindle-mobi-toc-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let epub_path = dir.join("toc.epub");
    let extracted = ExtractedMobi {
        title: "Verification Book".to_owned(),
        authors: vec!["Test Author".to_owned()],
        publisher: None,
        description: None,
        issue_date: None,
        language: "en".to_owned(),
        chapters,
        images: Vec::new(),
        cover_image_name: None,
    };
    write_extracted_mobi_as_epub(&extracted, &epub_path, "", "").unwrap();

    let mut archive = zip::ZipArchive::new(File::open(&epub_path).unwrap()).unwrap();
    let mut nav_xhtml = String::new();
    archive
        .by_name("OEBPS/nav.xhtml")
        .unwrap()
        .read_to_string(&mut nav_xhtml)
        .unwrap();

    let doc = roxmltree::Document::parse(&nav_xhtml).unwrap();
    let toc_labels: Vec<String> = doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "a")
        .map(|n| n.text().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(
        toc_labels,
        vec![
            "Chapter 3: Verification & Summary",
            "Part II — The Nautilus",
            "Ch II",
            "Section 4",
        ]
    );
    assert!(nav_xhtml.contains("Chapter 3: Verification &amp; Summary"));
    assert!(nav_xhtml.contains("Part II — The Nautilus"));
    assert!(nav_xhtml.contains("Ch II"));
    assert!(nav_xhtml.contains("Section 4"));

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn heading_extraction_handles_edge_cases_and_empty_chunks() {
    // Attributes with '>' inside quotes, custom tag guard, empty heading skipped, <br/> -> space
    assert_eq!(
        extract_chunk_heading_title(
            "<h10>Ignore</h10><header>Ignore</header><h1>  &nbsp; </h1><h1/>"
        ),
        None
    );
    assert_eq!(
        extract_chunk_heading_title(
            "<!-- <h1>Commented</h1> --><h1 class=\"x\" data-cmp=\"a > b\">Part I<br/>The &ldquo;Deep&rdquo; &ndash; &lsquo;Sea&rsquo;&hellip; &lt;1&gt; &#39;ok&#39; &quot;q&quot; &apos;a&apos;</h1>"
        )
        .as_deref(),
        Some("Part I The “Deep” – ‘Sea’… <1> 'ok' \"q\" 'a'")
    );

    // <title> fallback when no h1..h6 exists
    assert_eq!(
        extract_chunk_heading_title("<title>Prologue &amp; Notes</title><p>Hello</p>").as_deref(),
        Some("Prologue & Notes")
    );

    // Graceful truncation at 120 chars on a multi-byte UTF-8 boundary
    let long_unicode = format!("<h3>{}</h3>", "é".repeat(140));
    let truncated = extract_chunk_heading_title(&long_unicode).unwrap();
    assert_eq!(truncated.chars().count(), 120);
    assert_eq!(truncated, "é".repeat(120));

    // Skip empty / tag-only / &nbsp;-only chunks while preserving image-only and SVG-only chunks
    let html = concat!(
        "<html><body>",
        "<div class=\"spacer\"></div><a id=\"top\"></a>",
        "<mbp:pagebreak/>",
        "<p>&nbsp;   &#160;</p>",
        "<mbp:pagebreak/>",
        "<p><img src=\"images/img_00001.jpg\"/></p>",
        "<mbp:pagebreak/>",
        "<h1>Chapter 1</h1><p>Text.</p>",
        "<mbp:pagebreak/>",
        "<div><svg viewBox=\"0 0 10 10\"><rect width=\"10\" height=\"10\"/></svg></div>",
        "<mbp:pagebreak/>",
        "<br/><!-- trailing empty -->",
        "</body></html>",
    );
    let chapters = split_mobi_html_into_chapters(html);
    assert_eq!(chapters.len(), 3);
    assert_eq!(chapters[0].0, "Section 1");
    assert!(
        chapters[0]
            .1
            .contains("<img src=\"images/img_00001.jpg\"/>")
    );
    assert_eq!(chapters[1].0, "Chapter 1");
    assert_eq!(chapters[2].0, "Section 3");
    assert!(chapters[2].1.contains("<svg"));
}

#[test]
fn rewrite_recindex_handles_all_quote_and_padding_forms() {
    let map = vec![
        (1usize, "img_00001.jpg".to_owned()),
        (12usize, "img_00012.png".to_owned()),
    ];
    let html = concat!(
        "<img recindex=\"00001\"/>",
        "<img recindex='00001'/>",
        "<img recindex=\"1\"/>",
        "<img recindex='12'/>",
        "<img recindex=00012>",
        "<img recindex=\"999\"/>"
    );
    let rewritten = rewrite_recindex_images(html, &map);
    assert!(matches!(rewritten, Cow::Owned(_)));
    assert_eq!(
        rewritten.as_ref(),
        concat!(
            "<img src=\"images/img_00001.jpg\"/>",
            "<img src=\"images/img_00001.jpg\"/>",
            "<img src=\"images/img_00001.jpg\"/>",
            "<img src=\"images/img_00012.png\"/>",
            "<img src=\"images/img_00012.png\">",
            "<img recindex=\"999\"/>"
        )
    );

    let untouched = rewrite_recindex_images("<p>No images here</p>", &map);
    assert!(matches!(untouched, Cow::Borrowed(_)));
}

#[test]
fn splits_mobi_html_case_insensitively_with_unicode() {
    let html = "<html><HEAD><title>T</title></HEAD><BODY class='x'><p>Café — 第一章</p><MBP:PageBreak /><p>Second — 第二章</p></BoDy></html>";
    let chapters = split_mobi_html_into_chapters(html);
    assert_eq!(chapters.len(), 2);
    assert_eq!(chapters[0].0, "Section 1");
    assert_eq!(chapters[0].1, "<p>Café — 第一章</p>");
    assert_eq!(chapters[1].0, "Section 2");
    assert_eq!(chapters[1].1, "<p>Second — 第二章</p>");
}
