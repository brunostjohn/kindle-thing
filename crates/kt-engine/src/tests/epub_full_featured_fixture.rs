//! Kitchen-sink EPUB3 fixture builder for full-featured KFX extension & sidecar testing.

use image::{ImageFormat, Rgb, RgbImage};
use std::{
    fs,
    io::{Cursor, Write as _},
    path::{Path, PathBuf},
};

pub(super) fn build_kitchen_sink_epub(root: &Path) -> PathBuf {
    let epub_path = root.join("kitchen-sink.epub");

    // Build a synthetic JPEG cover + large figure + minimal valid TTF font header
    let cov_img = RgbImage::from_pixel(600, 900, Rgb([25, 60, 120]));
    let mut cov_bytes = Vec::new();
    cov_img
        .write_to(&mut Cursor::new(&mut cov_bytes), ImageFormat::Jpeg)
        .unwrap();
    let fig_img = RgbImage::from_pixel(640, 480, Rgb([180, 140, 80]));
    let mut fig_bytes = Vec::new();
    fig_img
        .write_to(&mut Cursor::new(&mut fig_bytes), ImageFormat::Jpeg)
        .unwrap();
    let mut fake_ttf = vec![0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x10];
    fake_ttf.extend_from_slice(&[0u8; 64]);

    let file = fs::File::create(&epub_path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("META-INF/container.xml", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0"?>
        <container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
          <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
        </container>"#,
    )
    .unwrap();

    zip.start_file("OEBPS/content.opf", opts).unwrap();
    zip.write_all(
        br##"<?xml version="1.0"?>
        <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
          <metadata>
            <dc:title id="t1">The Grand KFX Atlas</dc:title>
            <meta refines="#t1" property="file-as">Grand KFX Atlas, The</meta>
            <dc:creator id="a1">Elena Vance</dc:creator>
            <meta refines="#a1" property="file-as">Vance, Elena</meta>
            <dc:creator id="i1">Sora Takahashi</dc:creator>
            <meta refines="#i1" property="role">ill</meta>
            <dc:publisher>Kindle Thing Press</dc:publisher>
            <dc:description>&lt;p&gt;A &lt;b&gt;comprehensive&lt;/b&gt; KFX test volume.&lt;/p&gt;</dc:description>
            <dc:date>2026-05-01</dc:date>
            <dc:language>en-US</dc:language>
            <dc:identifier id="asin">amazon:B09TEST123</dc:identifier>
          </metadata>
          <manifest>
            <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
            <item id="css" href="style.css" media-type="text/css"/>
            <item id="font0" href="fonts/custom.ttf" media-type="font/ttf"/>
            <item id="cov" href="images/cover.jpg" media-type="image/jpeg" properties="cover-image"/>
            <item id="fig1" href="images/diagram.jpg" media-type="image/jpeg"/>
            <item id="title" href="title.xhtml" media-type="application/xhtml+xml"/>
            <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
          </manifest>
          <spine>
            <itemref idref="title"/>
            <itemref idref="ch1"/>
          </spine>
        </package>"##,
    )
    .unwrap();

    zip.start_file("OEBPS/style.css", opts).unwrap();
    zip.write_all(
        br#"
        @font-face {
          font-family: "Atlas Serif";
          font-weight: 400;
          font-style: normal;
          src: url("fonts/custom.ttf");
        }
        p.dropcap::first-letter { float: left; font-size: 3em; }
        p.lead::first-line { font-variant: small-caps; }
        .callout {
          font-family: "Atlas Serif", serif;
          color: #112233;
          background: linear-gradient(to bottom right, #eef2ff 0%, #c8d8ff 100%);
          border: 1.5pt solid #335599;
          border-radius: 6pt;
          padding: 8pt 10pt;
          box-shadow: 2pt 2pt 4pt rgba(0, 0, 0, 0.25);
          page-break-inside: avoid;
          hyphens: auto;
        }
        .sidebar {
          background-color: #f1f5f9;
          border: 1pt solid #64748b;
          border-radius: 5pt;
          padding: 6pt 8pt;
        }
        .fancy { font-variant: small-caps; letter-spacing: 0.08em; text-decoration: overline; white-space: nowrap; word-break: break-all; }
        .float-fig { float: left; }
        "#,
    )
    .unwrap();

    zip.start_file("OEBPS/nav.xhtml", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0"?>
        <html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
        <body>
          <nav epub:type="toc"><ol><li><a href="ch1.xhtml#c1">Chapter One</a></li></ol></nav>
          <nav epub:type="page-list"><ol>
            <li><a href="ch1.xhtml#p1">1</a></li>
            <li><a href="ch1.xhtml#p2">2</a></li>
          </ol></nav>
          <nav epub:type="landmarks"><ol>
            <li><a epub:type="titlepage" href="title.xhtml">Title Page</a></li>
            <li><a epub:type="bodymatter" href="ch1.xhtml#c1">Start Reading</a></li>
          </ol></nav>
        </body></html>"#,
    )
    .unwrap();

    zip.start_file("OEBPS/title.xhtml", opts).unwrap();
    zip.write_all(b"<html><body><h1>The Grand KFX Atlas</h1><p>By Elena Vance</p></body></html>")
        .unwrap();

    zip.start_file("OEBPS/ch1.xhtml", opts).unwrap();
    zip.write_all(
        r##"<?xml version="1.0"?>
        <html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
        <head><link rel="stylesheet" href="style.css"/></head>
        <body>
          <h1 id="c1" data-kindle-bg="images/diagram.jpg">Chapter One</h1>
          <p id="p1" class="dropcap lead">In the storm, Kaladin Stormblessed felt a profound melancholy yet remained tenacious<a epub:type="noteref" href="#fn1">1</a>. Later, Kaladin Stormblessed spoke with Dalinar Kholin about <ruby><rb>漢字</rb><rp>(</rp><rt>かんじ</rt><rp>)</rp></ruby> and the ubiquitous storm.</p>
          <p id="p2" class="callout">Even Kaladin Stormblessed saw Dalinar Kholin was <span class="fancy">magnanimous</span> and sagacious across Roshar in ephemeral silence. <bdi dir="rtl">سلام</bdi></p>
          <aside class="sidebar"><p>Sidebar note about Roshar.</p></aside>
          <figure>
            <img class="float-fig" src="images/diagram.jpg" alt="Atmospheric chart"/>
            <figcaption>Figure 1: Atmospheric Storm Chart</figcaption>
          </figure>
          <svg viewBox="0 0 100 60" width="100" height="60" aria-label="Triangle Diagram">
            <polygon points="10,50 50,10 90,50" fill="#224488" stroke="#000" stroke-width="2"/>
          </svg>
          <math display="block"><msup><mi>E</mi><mn>2</mn></msup><mo>=</mo><mfrac><mi>a</mi><mi>b</mi></mfrac></math>
          <ol type="I"><li>First Roman item</li><li>Second Roman item</li></ol>
          <table style="border-collapse: collapse">
            <caption>Table 1: Storm Metrics</caption>
            <thead><tr><th colspan="2">Summary</th></tr></thead>
            <tbody><tr><td>Wind</td><td>120 kt</td></tr></tbody>
          </table>
          <aside id="fn1" epub:type="footnote"><p>1. A native Kindle popup footnote.</p></aside>
        </body></html>"##
            .as_bytes(),
    )
    .unwrap();

    zip.start_file("OEBPS/fonts/custom.ttf", opts).unwrap();
    zip.write_all(&fake_ttf).unwrap();
    zip.start_file("OEBPS/images/cover.jpg", opts).unwrap();
    zip.write_all(&cov_bytes).unwrap();
    zip.start_file("OEBPS/images/diagram.jpg", opts).unwrap();
    zip.write_all(&fig_bytes).unwrap();
    zip.finish().unwrap();

    epub_path
}
