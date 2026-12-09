use super::{
    BookPreviewBlock, BookPreviewContent, BookPreviewRequest, render_book_section_preview,
};
use kt_core::settings::KindleModel;
use kt_epub::typography::{ReadingPreset, TypographyConfig};
use std::{
    fs::{self, File},
    io::Write as _,
    path::Path,
};
use zip::write::SimpleFileOptions;

fn write_test_epub(path: &Path) {
    let file = File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default();

    zip.start_file("META-INF/container.xml", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0"?>
            <container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
              <rootfiles>
                <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
              </rootfiles>
            </container>"#,
    )
    .unwrap();

    zip.start_file("OEBPS/content.opf", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
            <package xmlns="http://www.idpf.org/2007/opf" version="3.0">
              <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
                <dc:title>Lazy Preview Test Book</dc:title>
                <dc:creator>Ada Lovelace</dc:creator>
              </metadata>
              <manifest>
                <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
                <item id="css" href="style.css" media-type="text/css"/>
                <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
                <item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
              </manifest>
              <spine>
                <itemref idref="ch1"/>
                <itemref idref="ch2"/>
              </spine>
            </package>"#,
    )
    .unwrap();

    zip.start_file("OEBPS/nav.xhtml", opts).unwrap();
    zip.write_all(
        br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><nav><ol>
                <li><a href="ch1.xhtml">Chapter One: Arrival</a></li>
                <li><a href="ch2.xhtml">Chapter Two: Departure</a></li>
            </ol></nav></body></html>"#,
    )
    .unwrap();

    zip.start_file("OEBPS/style.css", opts).unwrap();
    zip.write_all(b"body { line-height: 1.4; } p { text-align: left; }")
        .unwrap();

    zip.start_file("OEBPS/ch1.xhtml", opts).unwrap();
    zip.write_all(
        br#"<html xmlns="http://www.w3.org/1999/xhtml">
              <head><link rel="stylesheet" href="style.css"/></head>
              <body>
                <h1>Chapter One: Arrival</h1>
                <p>Through the tall library windows the <em>late afternoon</em> light fell across <strong>open folios</strong>.</p>
                <blockquote>A quiet quote for testing.</blockquote>
                <pre>fn main() { println!("hi"); }</pre>
              </body>
            </html>"#,
    )
    .unwrap();

    zip.start_file("OEBPS/ch2.xhtml", opts).unwrap();
    zip.write_all(
        br#"<html xmlns="http://www.w3.org/1999/xhtml">
              <head><link rel="stylesheet" href="style.css"/></head>
              <body>
                <h1>Chapter Two: Departure</h1>
                <p>Second chapter prose that is only read when section index advances lazily.</p>
              </body>
            </html>"#,
    )
    .unwrap();

    zip.finish().unwrap();
}

#[test]
fn epub_preview_loads_sections_lazily_and_applies_processing_overrides() {
    let dir = std::env::temp_dir().join(format!("kt-book-preview-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let epub_path = dir.join("sample.epub");
    write_test_epub(&epub_path);

    let mut req = BookPreviewRequest {
        section_index: None,
        typography: TypographyConfig {
            preset: ReadingPreset::Novel,
            drop_caps: true,
            custom_css: "p { line-height: 1.8; }".to_owned(),
            ..TypographyConfig::from_preset(ReadingPreset::Novel)
        },
        apply_processing: true,
        kindle_model: KindleModel::Paperwhite12,
        auto_generate_covers: true,
        title: "Lazy Preview Test Book".to_owned(),
        author: "Ada Lovelace".to_owned(),
        ..Default::default()
    };

    // Default opens at Ch 1 (section 1, after auto-generated Cover at section 0)
    let ch1 = render_book_section_preview(&epub_path, &req).unwrap();
    assert_eq!(ch1.total_sections, 3);
    assert_eq!(ch1.section_index, 1);
    assert_eq!(ch1.sections[0].title, "Cover");
    assert!(ch1.sections[0].is_cover);
    assert_eq!(ch1.sections[1].title, "Chapter One: Arrival");
    assert_eq!(ch1.sections[2].title, "Chapter Two: Departure");
    assert!(
        ch1.processing_badges
            .iter()
            .any(|b| b.contains("Drop caps"))
    );

    match &ch1.content {
        BookPreviewContent::Reflow {
            chapter_title,
            blocks,
            effective_css,
            applied_drop_caps,
            ..
        } => {
            assert_eq!(chapter_title, "Chapter One: Arrival");
            assert!(*applied_drop_caps);
            assert_eq!(effective_css.line_height, Some(1.8));
            assert!(
                blocks
                    .iter()
                    .any(|b| matches!(b, BookPreviewBlock::Blockquote { .. }))
            );
            assert!(
                blocks
                    .iter()
                    .any(|b| matches!(b, BookPreviewBlock::CodeBlock { .. }))
            );
        }
        _ => panic!("Expected reflow content for EPUB chapter"),
    }

    // Request Cover lazily (section 0) -> auto-generated typographic cover JPEG
    req.section_index = Some(0);
    let cover = render_book_section_preview(&epub_path, &req).unwrap();
    assert_eq!(cover.section_index, 0);
    match cover.content {
        BookPreviewContent::RasterPage {
            jpeg_bytes,
            is_cover,
            is_generated_cover,
            ..
        } => {
            assert!(is_cover);
            assert!(is_generated_cover);
            assert!(jpeg_bytes.len() > 200);
        }
        _ => panic!("Expected raster cover page"),
    }

    // Request Ch 2 lazily with processing OFF -> stable section indices, publisher CSS only, no drop caps
    req.section_index = Some(2);
    req.apply_processing = false;
    let ch2_raw = render_book_section_preview(&epub_path, &req).unwrap();
    assert_eq!(ch2_raw.total_sections, 3);
    assert_eq!(ch2_raw.processing_badges, vec!["Original (unprocessed)"]);
    match ch2_raw.content {
        BookPreviewContent::Reflow {
            chapter_title,
            effective_css,
            applied_drop_caps,
            ..
        } => {
            assert_eq!(chapter_title, "Chapter Two: Departure");
            assert!(!applied_drop_caps);
            assert_eq!(effective_css.line_height, Some(1.4));
        }
        _ => panic!("Expected reflow content for Ch 2"),
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn markdown_doc_preview_applies_typography_and_auto_cover() {
    let dir = std::env::temp_dir().join(format!("kt-md-preview-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let md_path = dir.join("notes.md");
    fs::write(
        &md_path,
        "# Architecture Notes\n\nA long opening paragraph explaining how per-page lazy book previews keep memory usage tiny while faithfully applying presets.\n\n- Bullet one\n- Bullet two\n",
    )
    .unwrap();

    let req = BookPreviewRequest {
        section_index: None,
        typography: TypographyConfig {
            preset: ReadingPreset::Technical,
            drop_caps: true,
            ..TypographyConfig::from_preset(ReadingPreset::Technical)
        },
        apply_processing: true,
        kindle_model: KindleModel::Colorsoft,
        auto_generate_covers: true,
        title: "Architecture Notes".to_owned(),
        author: "Jane Doe".to_owned(),
        ..Default::default()
    };

    let out = render_book_section_preview(&md_path, &req).unwrap();
    assert!(out.total_sections >= 2);
    assert!(out.processing_badges.iter().any(|b| b == "Color E-Ink"));
    match out.content {
        BookPreviewContent::Reflow {
            blocks,
            applied_drop_caps,
            ..
        } => {
            assert!(applied_drop_caps);
            assert!(
                blocks
                    .iter()
                    .any(|b| matches!(b, BookPreviewBlock::ListItem { .. }))
            );
        }
        _ => panic!("Expected reflow blocks for Markdown doc"),
    }

    let _ = fs::remove_dir_all(&dir);
}
