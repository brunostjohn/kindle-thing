//! Core EPUB inspection, rich reflowable KFX compilation, RTL/tables/emoji, covers, and deep DOM safety.

use super::{fixtures_dir, temp_dir};
use crate::books::{self, ConvertJob, convert, inspect_source};
use std::{fs, path::Path};
use uuid::Uuid;

#[test]
fn inspects_epub_metadata_and_cover() {
    let root = temp_dir("epub");
    let info = inspect_source(&fixtures_dir().join("ordinary-book.epub"), &root).unwrap();
    assert_eq!(info.kind, "book");
    assert_eq!(info.title, "A Small Book for Kindle Thing");
    assert_eq!(info.author, "Kindle Thing");
    assert!(!info.cover.is_empty());
    assert!(Path::new(&info.cover).is_file());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn epub_converts_to_validated_kfx_standalone() {
    let root = temp_dir("epub-kfx");
    let job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: fixtures_dir().join("ordinary-book.epub"),
        title: "Custom Title for Kindle".into(),
        author: "Author One; Author Two".into(),
        direction: "ltr".into(),
        compress: true,
        ..Default::default()
    };
    let res = convert(&job, &root.join("out"), |_, _, _| {}).unwrap();
    assert!(res.validated);
    let kfx = crate::kfx::KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
    let meta = kfx.extract_metadata();
    assert_eq!(meta.title, "Custom Title for Kindle");
    assert_eq!(meta.authors, vec!["Author One", "Author Two"]);
    assert_eq!(meta.cde_content_type, "PDOC");
    assert!(kfx.extract_cover_bytes().is_some());

    // Also test inspecting the generated .kfx directly
    let inspected = inspect_source(Path::new(&res.output), &root.join("re-inspect")).unwrap();
    assert_eq!(inspected.title, "Custom Title for Kindle");
    assert_eq!(inspected.author, "Author One; Author Two");
    assert!(!inspected.cover.is_empty());

    let _ = fs::remove_dir_all(root);
}

#[test]
fn pure_rust_rich_epub_compiles_with_formatting_links_lists_images_and_toc() {
    use std::io::Write;
    let root = temp_dir("rich-epub");
    let epub = root.join("rich.epub");
    {
        let f = fs::File::create(&epub).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let deflated = zip::write::SimpleFileOptions::default();

        z.start_file("mimetype", stored).unwrap();
        z.write_all(b"application/epub+zip").unwrap();
        z.start_file("META-INF/container.xml", deflated).unwrap();
        z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
        z.start_file("OEBPS/content.opf", deflated).unwrap();
        z.write_all(br#"<?xml version="1.0" encoding="utf-8"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">rich-rust</dc:identifier><dc:title>Rich Rust Book</dc:title><dc:creator>Rust Author</dc:creator><dc:language>en</dc:language></metadata><manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/><item id="css" href="style.css" media-type="text/css"/><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/><item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/><item id="cover" href="cover.jpg" media-type="image/jpeg" properties="cover-image"/></manifest><spine><itemref idref="ch1"/><itemref idref="ch2"/></spine></package>"#).unwrap();
        z.start_file("OEBPS/style.css", deflated).unwrap();
        z.write_all(b"p { text-indent: 1.5em; } .center { text-align: center; text-indent: 0; } blockquote { font-style: italic; }").unwrap();
        z.start_file("OEBPS/nav.xhtml", deflated).unwrap();
        z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="ch1.xhtml">Chapter One</a></li><li><a href="ch2.xhtml">Chapter Two</a></li></ol></nav></body></html>"#).unwrap();
        z.start_file("OEBPS/ch1.xhtml", deflated).unwrap();
        z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><head><link rel="stylesheet" href="style.css"/></head><body><h1 id="top">Chapter One</h1><p>Normal with <em>italic</em>, <strong>bold</strong>, <b><i>both</i></b>, <u>under</u>, <s>strike</s>, x<sup>2</sup>, H<sub>2</sub>O, <code>code()</code>, <a href="ch2.xhtml#n1">internal</a> and <a href="https://example.com">external</a>.</p><p class="center">Centered<br/>line</p><blockquote><p>Quoted text.</p></blockquote><hr/><ul><li>Bullet A</li><li>Bullet B</li></ul><ol><li>Num 1</li><li>Num 2</li></ol><pre>pre  line 1
pre  line 2</pre><p><img src="cover.jpg" alt="pic"/></p></body></html>"#).unwrap();
        z.start_file("OEBPS/ch2.xhtml", deflated).unwrap();
        z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><head><link rel="stylesheet" href="style.css"/></head><body><h2>Chapter Two</h2><p id="n1">Back to <a href="ch1.xhtml#top">top</a>.</p></body></html>"#).unwrap();
        z.start_file("OEBPS/cover.jpg", deflated).unwrap();
        z.write_all(&fs::read(fixtures_dir().join("comic-pages/page-1.jpg")).unwrap())
            .unwrap();
        z.finish().unwrap();
    }

    let job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: epub,
        title: "Rich Rust Book".into(),
        author: "Rust Author".into(),
        direction: "ltr".into(),
        compress: true,
        ..Default::default()
    };
    let res = convert(&job, &root.join("out"), |_, _, _| {}).unwrap();
    assert!(res.validated);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn adversarial_rtl_nested_lists_tables_mixed_divs_and_emoji_offsets() {
    use crate::ion::IonValue;
    use crate::kfx::{EntityPayload, KfxContainer};
    use std::io::Write;

    let root = temp_dir("adversarial-epub");
    let epub = root.join("adversarial.epub");
    {
        let f = fs::File::create(&epub).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let deflated = zip::write::SimpleFileOptions::default();

        z.start_file("mimetype", stored).unwrap();
        z.write_all(b"application/epub+zip").unwrap();
        z.start_file("META-INF/container.xml", deflated).unwrap();
        z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
        z.start_file("OEBPS/content.opf", deflated).unwrap();
        z.write_all(r#"<?xml version="1.0" encoding="utf-8"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">adv-1</dc:identifier><dc:title>日本語と絵文字テスト</dc:title><dc:creator>夏目漱石</dc:creator><dc:language>ja</dc:language></metadata><manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine page-progression-direction="rtl"><itemref idref="ch1"/></spine></package>"#.as_bytes()).unwrap();
        z.start_file("OEBPS/nav.xhtml", deflated).unwrap();
        z.write_all(r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="ch1.xhtml#target-a">第一章</a></li></ol></nav></body></html>"#.as_bytes()).unwrap();
        z.start_file("OEBPS/ch1.xhtml", deflated).unwrap();
        z.write_all("\u{feff}<html xmlns=\"http://www.w3.org/1999/xhtml\"><body><a id=\"target-a\"></a><h1>第一章</h1><p>Emoji test 📚✨ <em>after emoji</em> and <strong>bold</strong>.</p><ul><li>Outer one<ul><li>Inner A</li><li>Inner B</li></ul></li><li>Outer two</li></ul><table><tr><td>Cell A</td><td><em>Cell B</em></td></tr><tr><td></td><td><a href=\"#target-a\">Jump top</a></td></tr></table><div>Bare leading text with <em>emphasis</em> inside div.<p>Middle paragraph.</p>Bare trailing <strong>bold text</strong> after paragraph.</div><p><img src=\"missing.png\" alt=\"missing\"/></p></body></html>".as_bytes()).unwrap();
        z.finish().unwrap();
    }

    let job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: epub,
        title: "日本語と絵文字テスト".into(),
        author: "夏目漱石".into(),
        direction: "rtl".into(),
        compress: true,
        ..Default::default()
    };
    let res = convert(&job, &root.join("out"), |_, _, _| {}).unwrap();
    assert!(res.validated);

    let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
    // Verify Japanese vertical RTL document_data & content_features
    let doc_data = kfx.root_ion(538).expect("missing $538 document_data");
    assert_eq!(doc_data.field(560).and_then(IonValue::as_symbol), Some(559));
    assert_eq!(doc_data.field(192).and_then(IonValue::as_symbol), Some(376));

    let features = kfx
        .root_ion(585)
        .and_then(|f| f.field(590))
        .and_then(IonValue::as_list)
        .expect("missing $585 features");
    let feature_names: Vec<&str> = features
        .iter()
        .filter_map(|f| f.field(492).and_then(IonValue::as_str))
        .collect();
    assert!(feature_names.contains(&"yj_table"));
    assert!(feature_names.contains(&"yj_table_viewer"));
    assert!(feature_names.contains(&"jpvertical-reflow-language"));

    // Verify all text strings & emoji/mixed-div style events
    let mut texts = Vec::new();
    for ent in &kfx.entities {
        if ent.ftype == 145
            && let EntityPayload::Ion(v) = &ent.payload
            && let Some(list) = v.field(146).and_then(IonValue::as_list)
        {
            for item in list {
                if let Some(s) = item.as_str() {
                    texts.push(s.to_owned());
                }
            }
        }
    }
    assert_eq!(
        texts,
        vec![
            "第一章",
            "Emoji test 📚✨ after emoji and bold.",
            "Outer one",
            "Inner A",
            "Inner B",
            "Outer two",
            "Cell A",
            "Cell B",
            "Jump top",
            "Bare leading text with emphasis inside div.",
            "Middle paragraph.",
            "Bare trailing bold text after paragraph.",
        ]
    );

    fn walk_story_counts(
        val: &IonValue,
        lists: &mut usize,
        tables: &mut usize,
        events: &mut Vec<(i128, i128, bool, bool)>,
    ) {
        if let Some(fields) = val.as_struct() {
            if let Some(t) = val.field(159).and_then(IonValue::as_symbol) {
                if t == 276 {
                    *lists += 1;
                } else if t == 278 {
                    *tables += 1;
                }
            }
            if let Some(ev_list) = val.field(142).and_then(IonValue::as_list) {
                for ev in ev_list {
                    let off = ev.field(143).and_then(IonValue::as_i64).unwrap_or(0) as i128;
                    let len = ev.field(144).and_then(IonValue::as_i64).unwrap_or(0) as i128;
                    events.push((off, len, ev.field(157).is_some(), ev.field(179).is_some()));
                }
            }
            for (_, v) in fields {
                walk_story_counts(v, lists, tables, events);
            }
        } else if let Some(items) = val.as_list() {
            for item in items {
                walk_story_counts(item, lists, tables, events);
            }
        }
    }
    let mut lists = 0;
    let mut tables = 0;
    let mut style_events = Vec::new();
    for ent in &kfx.entities {
        if ent.ftype == 259
            && let EntityPayload::Ion(v) = &ent.payload
        {
            walk_story_counts(v, &mut lists, &mut tables, &mut style_events);
        }
    }
    assert_eq!(lists, 2, "nested <ul> must produce 2 $276 list nodes");
    assert_eq!(tables, 1, "native table must produce 1 $278 table node");
    // Notice: <td><em>Cell B</em></td> promoted full-block italic onto block style (no (0, 6) event)
    assert_eq!(
        style_events,
        vec![
            (14, 11, true, false), // "after emoji" after 2 4-byte emojis
            (30, 4, true, false),  // "bold"
            (0, 8, false, true),   // "Jump top" link
            (23, 8, true, false),  // "emphasis" in bare leading div text
            (14, 9, true, false),  // "bold text" in bare trailing div text
        ]
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn epub_with_guide_xhtml_svg_cover_produces_pdoc_baseline_rgb_cover() {
    use crate::{images::is_baseline_jpeg, kfx::KfxContainer};
    use image::{DynamicImage, Rgb, RgbImage};
    use std::io::Write;

    let root = temp_dir("epub-svg-cover");
    let epub = root.join("svg-cover.epub");

    // Vibrant colorful PNG cover whose filename does NOT contain "cover"
    let mut art = RgbImage::new(300, 450);
    for y in 0..450u32 {
        for x in 0..300u32 {
            art.put_pixel(
                x,
                y,
                Rgb([((x * 255) / 299) as u8, ((y * 255) / 449) as u8, 210]),
            );
        }
    }
    let png_path = root.join("art.png");
    DynamicImage::ImageRgb8(art).save(&png_path).unwrap();
    let png_bytes = fs::read(&png_path).unwrap();

    {
        let f = fs::File::create(&epub).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let deflated = zip::write::SimpleFileOptions::default();

        z.start_file("mimetype", stored).unwrap();
        z.write_all(b"application/epub+zip").unwrap();
        z.start_file("META-INF/container.xml", deflated).unwrap();
        z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
        // <meta name="cover"> points to XHTML wrapper (common in real-world EPUB2), image filename has no "cover"
        z.start_file("OEBPS/content.opf", deflated).unwrap();
        z.write_all(br#"<?xml version="1.0" encoding="utf-8"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">svg-cover-1</dc:identifier><dc:title>SVG Cover Book</dc:title><dc:creator>Test</dc:creator><dc:language>en</dc:language><meta name="cover" content="titlepage"/></metadata><manifest><item id="titlepage" href="titlepage.xhtml" media-type="application/xhtml+xml"/><item id="img1" href="images/0001.png" media-type="image/png"/><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="titlepage"/><itemref idref="ch1"/></spine><guide><reference type="cover" href="titlepage.xhtml"/></guide></package>"#).unwrap();
        z.start_file("OEBPS/titlepage.xhtml", deflated).unwrap();
        z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><body xmlns:xlink="http://www.w3.org/1999/xlink"><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 450"><image width="300" height="450" xlink:href="images/0001.png"/></svg></body></html>"#).unwrap();
        z.start_file("OEBPS/ch1.xhtml", deflated).unwrap();
        z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter One</h1><p>Hello world.</p></body></html>"#).unwrap();
        z.start_file("OEBPS/images/0001.png", deflated).unwrap();
        z.write_all(&png_bytes).unwrap();
        z.finish().unwrap();
    }

    let job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: epub,
        title: "SVG Cover Book".into(),
        author: "Test".into(),
        direction: "ltr".into(),
        compress: true,
        ..Default::default()
    };
    let res = convert(&job, &root.join("out"), |_, _, _| {}).unwrap();
    let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
    let meta = kfx.extract_metadata();
    assert_eq!(meta.cde_content_type, "PDOC");
    assert!(meta.cover_resource.is_some());
    let (ext, cov_bytes) = kfx.extract_cover_bytes().expect("expected extracted cover");
    assert_eq!(ext, "jpg");
    assert!(is_baseline_jpeg(&cov_bytes));
    let img = image::load_from_memory(&cov_bytes).unwrap();
    assert_eq!(img.color(), image::ColorType::Rgb8);
    assert_eq!((img.width(), img.height()), (300, 450));

    let _ = fs::remove_dir_all(root);
}

#[test]
fn epub_deeply_nested_dom_does_not_overflow_stack_and_strips_unsafe_links() {
    use std::io::Write as _;
    let root = temp_dir("deep-dom-regression");
    let epub_path = root.join("deep.epub");

    let mut body = String::from("<h1>Deep Nesting Test</h1>");
    for _ in 0..400 {
        body.push_str("<div>");
    }
    body.push_str(
        r#"<p>Leaf survives 400 nested divs with <a href="javascript:alert(1)">unsafe</a> link.</p>"#,
    );
    for _ in 0..400 {
        body.push_str("</div>");
    }
    for _ in 0..32 {
        body.push_str("<ul><li>");
    }
    body.push_str("Deep list leaf item");
    for _ in 0..32 {
        body.push_str("</li></ul>");
    }
    let ch1 = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Deep</title></head><body>{body}</body></html>"#
    );

    let file = fs::File::create(&epub_path).unwrap();
    let mut zw = zip::ZipWriter::new(file);
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zw.start_file("mimetype", stored).unwrap();
    zw.write_all(b"application/epub+zip").unwrap();
    let defl = zip::write::SimpleFileOptions::default();
    zw.start_file("META-INF/container.xml", defl).unwrap();
    zw.write_all(
        br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
    )
    .unwrap();
    zw.start_file("OEBPS/content.opf", defl).unwrap();
    zw.write_all(
        br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">deep-dom</dc:identifier><dc:title>Deep DOM</dc:title><dc:language>en</dc:language></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
    )
    .unwrap();
    zw.start_file("OEBPS/ch1.xhtml", defl).unwrap();
    zw.write_all(ch1.as_bytes()).unwrap();
    zw.finish().unwrap();

    let job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: epub_path,
        title: "Deep DOM".into(),
        author: "Tester".into(),
        direction: "ltr".into(),
        ..Default::default()
    };
    let res = books::convert(&job, &root, |_, _, _| {}).unwrap();
    let kfx_bytes = fs::read(&res.output).unwrap();
    let lossy = String::from_utf8_lossy(&kfx_bytes);
    assert!(lossy.contains("Leaf survives 400 nested divs"));
    assert!(lossy.contains("Deep list leaf item"));
    assert!(!lossy.contains("javascript:"));

    let _ = fs::remove_dir_all(root);
}
