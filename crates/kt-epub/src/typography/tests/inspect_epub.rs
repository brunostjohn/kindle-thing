use crate::typography::*;
use kt_core::fs_util::TempFileGuard;
use std::fs::File;

fn write_synthetic_epub(entries: &[(&str, &str)]) -> TempFileGuard {
    use std::io::Write as _;
    let path = std::env::temp_dir().join(format!("kt-typo-{}.epub", uuid::Uuid::new_v4()));
    let file = File::create(&path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let deflated = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("mimetype", stored).unwrap();
    zip.write_all(b"application/epub+zip").unwrap();
    for &(name, body) in entries {
        zip.start_file(name, deflated).unwrap();
        zip.write_all(body.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    TempFileGuard::new(path)
}

#[test]
fn inspects_epub3_nested_toc_and_skips_cover_for_real_excerpt() {
    let container_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;

    let opf_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
  <metadata>
    <dc:title>Signals in Glass</dc:title>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="cover" href="cover.xhtml" media-type="application/xhtml+xml"/>
    <item id="title" href="title.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch1" href="Text/ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="Text/ch2.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine>
    <itemref idref="cover"/>
    <itemref idref="title"/>
    <itemref idref="ch1"/>
    <itemref idref="ch2"/>
  </spine>
</package>"#;

    let nav_xhtml = r#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
  <body>
    <nav epub:type="landmarks">
      <ol><li><a epub:type="bodymatter" href="Text/ch1.xhtml">Start</a></li></ol>
    </nav>
    <nav epub:type="toc">
      <h1>Contents</h1>
      <ol>
        <li>
          <span>Part I: Light</span>
          <ol>
            <li>
              <a href="Text/ch1.xhtml">Chapter 1: The Observatory</a>
              <ol>
                <li><a href="Text/ch1.xhtml#instruments">Instruments</a></li>
              </ol>
            </li>
          </ol>
        </li>
        <li><a href="Text/ch2.xhtml">Chapter 2: Refraction</a></li>
      </ol>
    </nav>
  </body>
</html>"#;

    let cover_xhtml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><img src="cover.jpg" alt="Cover"/></body></html>"#;
    let title_xhtml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Signals in Glass</h1><p>By A. Lens</p></body></html>"#;
    let ch1_xhtml = r#"<html xmlns="http://www.w3.org/1999/xhtml">
  <head><title>Ch 1</title></head>
  <body>
    <h1>Chapter 1: The Observatory</h1>
    <p>High above the harbor mist, the <em>brass meridian circle</em> clicked softly as the dome shutters parted to reveal a band of cold winter stars.</p>
    <p>Every measurement recorded in the ledger depended on <strong>clean glass</strong>, steady hands, and patient calibration across three consecutive nights.</p>
    <p id="instruments">Beside the eyepiece sat a pocket notebook filled with optical tables and short formulas for correcting atmospheric drift.</p>
    <p>A fourth paragraph completes the opening page excerpt while demonstrating multi-paragraph pacing and indentation.</p>
    <p>A fifth paragraph should not be included beyond the four-paragraph cap.</p>
    <pre><code>fn refract(angle: f32) -&gt; f32 {
    angle * 1.00029
}</code></pre>
  </body>
</html>"#;
    let ch2_xhtml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter 2</h1><p>Later that week the lenses arrived.</p></body></html>"#;

    let guard = write_synthetic_epub(&[
        ("META-INF/container.xml", container_xml),
        ("OEBPS/content.opf", opf_xml),
        ("OEBPS/nav.xhtml", nav_xhtml),
        ("OEBPS/cover.xhtml", cover_xhtml),
        ("OEBPS/title.xhtml", title_xhtml),
        ("OEBPS/Text/ch1.xhtml", ch1_xhtml),
        ("OEBPS/Text/ch2.xhtml", ch2_xhtml),
    ]);

    let (toc, excerpt_opt) = inspect_epub_toc_and_excerpt(guard.path().unwrap()).unwrap();
    assert_eq!(
        toc,
        vec![
            TocEntry {
                title: "Part I: Light".to_owned(),
                href: String::new(),
                depth: 0,
            },
            TocEntry {
                title: "Chapter 1: The Observatory".to_owned(),
                href: "OEBPS/Text/ch1.xhtml".to_owned(),
                depth: 1,
            },
            TocEntry {
                title: "Instruments".to_owned(),
                href: "OEBPS/Text/ch1.xhtml#instruments".to_owned(),
                depth: 2,
            },
            TocEntry {
                title: "Chapter 2: Refraction".to_owned(),
                href: "OEBPS/Text/ch2.xhtml".to_owned(),
                depth: 0,
            },
        ]
    );

    let excerpt = excerpt_opt.expect("must extract real chapter excerpt");
    assert_eq!(excerpt.book_title, "Signals in Glass");
    assert_eq!(excerpt.chapter_title, "Chapter 1: The Observatory");
    assert_eq!(excerpt.paragraphs.len(), 4);
    assert!(excerpt.paragraphs[0].contains("brass meridian circle"));
    assert!(!excerpt.paragraphs[0].contains("<em>"));
    assert!(
        excerpt
            .code_sample
            .as_deref()
            .is_some_and(|c| c.contains("fn refract(angle: f32) -> f32"))
    );

    // Rendering the extracted real book excerpt succeeds and differs from default excerpt
    let default_img = render_live_typography_preview(
        &TypographyConfig::from_preset(ReadingPreset::Novel),
        &PreviewRenderOptions::default(),
    );
    let real_img = render_live_typography_preview(
        &TypographyConfig::from_preset(ReadingPreset::Novel),
        &PreviewRenderOptions {
            custom_excerpt: Some(excerpt),
            ..Default::default()
        },
    );
    assert_eq!((real_img.width(), real_img.height()), (420, 560));
    assert_ne!(real_img.as_raw(), default_img.as_raw());
}

#[test]
fn inspects_epub2_ncx_and_spine_fallbacks() {
    let container_xml = r#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles><rootfile full-path="content.opf"/></rootfiles>
</container>"#;

    let opf_ncx = r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="2.0">
  <metadata><dc:title>Classic Monograph</dc:title></metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="c1" href="ch01.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine toc="ncx"><itemref idref="c1"/></spine>
</package>"#;

    let ncx_xml = r#"<?xml version="1.0"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/">
  <navMap>
    <navPoint id="np1" playOrder="1">
      <navLabel><text>Book One</text></navLabel>
      <content src="ch01.xhtml"/>
      <navPoint id="np2" playOrder="2">
        <navLabel><text>Section 1.1</text></navLabel>
        <content src="ch01.xhtml#s1"/>
      </navPoint>
    </navPoint>
  </navMap>
</ncx>"#;

    let ch01 = r#"<html><body><h2>Introduction</h2><p>In the early years of movable type, punchcutters shaped every counter and serif by hand so printed pages remained effortless to scan under candlelight.</p></body></html>"#;

    let guard_ncx = write_synthetic_epub(&[
        ("META-INF/container.xml", container_xml),
        ("content.opf", opf_ncx),
        ("toc.ncx", ncx_xml),
        ("ch01.xhtml", ch01),
    ]);

    let (toc, excerpt) = inspect_epub_toc_and_excerpt(guard_ncx.path().unwrap()).unwrap();
    assert_eq!(toc.len(), 2);
    assert_eq!(toc[0].title, "Book One");
    assert_eq!(toc[0].depth, 0);
    assert_eq!(toc[1].title, "Section 1.1");
    assert_eq!(toc[1].href, "ch01.xhtml#s1");
    assert_eq!(toc[1].depth, 1);
    let ex = excerpt.expect("must extract excerpt from EPUB 2 chapter");
    assert_eq!(ex.chapter_title, "Introduction");
    assert!(ex.code_sample.is_none());

    // Spine fallback when neither nav nor toc.ncx exists
    let opf_plain = r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="2.0">
  <metadata><dc:title>Plain Spine Book</dc:title></metadata>
  <manifest>
    <item id="s1" href="text/chapter_01.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine><itemref idref="s1"/></spine>
</package>"#;

    let guard_plain = write_synthetic_epub(&[
        ("META-INF/container.xml", container_xml),
        ("content.opf", opf_plain),
        ("text/chapter_01.xhtml", ch01),
    ]);
    let (spine_toc, _) = inspect_epub_toc_and_excerpt(guard_plain.path().unwrap()).unwrap();
    assert_eq!(
        spine_toc,
        vec![TocEntry {
            title: "Chapter 01".to_owned(),
            href: "text/chapter_01.xhtml".to_owned(),
            depth: 0,
        }]
    );
}
