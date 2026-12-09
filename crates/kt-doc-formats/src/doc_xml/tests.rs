use super::xml_util::decode_xml_bytes;
use super::{
    inspect_docx_file, inspect_fb2_file, inspect_odt_file, parse_docx_file, parse_fb2_file,
    parse_odt_file,
};
use image::{Rgb, RgbImage};
use kt_media::images::encode_opaque_jpeg_rgb;
use roxmltree::Document;
use std::{
    fs::{self, File},
    io::Write as _,
};
use uuid::Uuid;

fn sample_jpeg_b64() -> (Vec<u8>, String) {
    let img = RgbImage::from_pixel(40, 60, Rgb([40, 90, 180]));
    let jpg = encode_opaque_jpeg_rgb(&img, 80).unwrap();
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in jpg.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(CHARS[((n >> 18) & 63) as usize] as char);
        out.push(CHARS[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            CHARS[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            CHARS[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    (jpg, out)
}

#[test]
fn parses_fb2_with_cover_sequence_poem_and_popup_footnotes() {
    let dir = std::env::temp_dir().join(format!("kindle-fb2-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let (_, b64) = sample_jpeg_b64();
    let fb2 = format!(
        r##"<?xml version="1.0" encoding="UTF-8"?>
<FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0" xmlns:l="http://www.w3.org/1999/xlink">
  <description>
    <title-info>
      <author><first-name>Leo</first-name><last-name>Tolstoy</last-name></author>
      <book-title>War and Peace</book-title>
      <lang>en</lang>
      <sequence name="Russian Classics" number="1"/>
      <coverpage><image l:href="#cover.jpg"/></coverpage>
    </title-info>
    <publish-info><publisher>Classic Press</publisher><isbn>978-0-14-044793-4</isbn></publish-info>
  </description>
  <body>
    <section>
      <title><p>Book One</p></title>
      <epigraph><p>All happy families.</p></epigraph>
      <p>Prince Andrei spoke<a l:href="#n1" type="note">[1]</a> softly.</p>
      <poem><stanza><v>Line one</v><v>Line two</v></stanza></poem>
    </section>
  </body>
  <body name="notes">
    <section id="n1"><p>Historical footnote text.</p></section>
  </body>
  <binary id="cover.jpg" content-type="image/jpeg">{b64}</binary>
</FictionBook>"##
    );
    let p = dir.join("war.fb2");
    fs::write(&p, fb2.as_bytes()).unwrap();
    let book = parse_fb2_file(&p, "Fallback").unwrap();
    assert_eq!(book.title, "War and Peace");
    assert_eq!(book.authors, vec!["Leo Tolstoy"]);
    assert_eq!(book.series.as_deref(), Some("Russian Classics"));
    assert_eq!(book.series_index.as_deref(), Some("1"));
    assert!(book.cover_href.is_some());
    assert_eq!(book.footnotes.len(), 1);
    assert!(
        book.chapters[0]
            .body_xhtml
            .contains("epub:type=\"noteref\"")
    );
    assert!(book.chapters[0].body_xhtml.contains("notes.xhtml#n1"));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn parses_docx_with_headings_footnotes_images_and_colspan_tables() {
    let dir = std::env::temp_dir().join(format!("kindle-docx-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let docx_path = dir.join("spec.docx");
    let (jpg, _) = sample_jpeg_b64();
    {
        let f = File::create(&docx_path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opt = zip::write::SimpleFileOptions::default();
        z.start_file("docProps/core.xml", opt).unwrap();
        z.write_all(br#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Design Doc</dc:title><dc:creator>Ada</dc:creator></cp:coreProperties>"#).unwrap();
        z.start_file("word/_rels/document.xml.rels", opt).unwrap();
        z.write_all(br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rImg1" Target="media/fig1.jpg"/></Relationships>"#).unwrap();
        z.start_file("word/media/fig1.jpg", opt).unwrap();
        z.write_all(&jpg).unwrap();
        z.start_file("word/footnotes.xml", opt).unwrap();
        z.write_all(br#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:footnote w:id="1"><w:p><w:r><w:t>Foot note body.</w:t></w:r></w:p></w:footnote></w:footnotes>"#).unwrap();
        z.start_file("word/document.xml", opt).unwrap();
        z.write_all(br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Chapter One</w:t></w:r></w:p><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Hello</w:t></w:r><w:r><w:footnoteReference w:id="1"/></w:r></w:p><w:p><w:r><w:drawing><a:blip r:embed="rImg1"/></w:drawing></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>Col1</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Wide Header</w:t></w:r></w:p></w:tc></w:tr><w:tr><w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>Rowspan Cell</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>R1C2</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>R1C3</w:t></w:r></w:p></w:tc></w:tr><w:tr><w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc><w:tc><w:p><w:r><w:t>R2C2</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>R2C3</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:body></w:document>"#).unwrap();
        z.finish().unwrap();
    }
    let book = parse_docx_file(&docx_path, "Fallback").unwrap();
    assert_eq!(book.title, "Design Doc");
    assert_eq!(book.authors, vec!["Ada"]);
    assert_eq!(book.images.len(), 1);
    assert_eq!(book.footnotes.len(), 1);
    assert!(book.chapters[0].body_xhtml.contains("colspan=\"2\""));
    assert!(
        book.chapters[0]
            .body_xhtml
            .contains("<td rowspan=\"2\">Rowspan Cell</td>")
    );
    assert!(
        !book.chapters[0]
            .body_xhtml
            .contains("<tr><td></td><td>R2C2")
    );
    assert!(book.chapters[0].body_xhtml.contains("notes.xhtml#fn_1"));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn parses_odt_with_styles_notes_and_spanned_table() {
    let dir = std::env::temp_dir().join(format!("kindle-odt-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let odt_path = dir.join("memo.odt");
    {
        let f = File::create(&odt_path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opt = zip::write::SimpleFileOptions::default();
        z.start_file("meta.xml", opt).unwrap();
        z.write_all(br#"<office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/"><office:meta><dc:title>ODT Memo</dc:title><dc:creator>Grace</dc:creator></office:meta></office:document-meta>"#).unwrap();
        z.start_file("content.xml", opt).unwrap();
        z.write_all(br#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"><office:automatic-styles><style:style style:name="T1"><style:text-properties fo:font-weight="bold"/></style:style></office:automatic-styles><office:body><office:text><text:h text:outline-level="1">Overview</text:h><text:p><text:span text:style-name="T1">Bold</text:span> text<text:note text:id="ftn1"><text:note-citation>1</text:note-citation><text:note-body><text:p>ODT note!</text:p></text:note-body></text:note></text:p><table:table><table:table-row><table:table-cell table:number-columns-spanned="2"><text:p>Merged</text:p></table:table-cell></table:table-row></table:table></office:text></office:body></office:document-content>"#).unwrap();
        z.finish().unwrap();
    }
    let book = parse_odt_file(&odt_path, "Fallback").unwrap();
    assert_eq!(book.title, "ODT Memo");
    assert_eq!(book.authors, vec!["Grace"]);
    assert_eq!(book.footnotes.len(), 1);
    assert!(
        book.chapters[0]
            .body_xhtml
            .contains("<strong>Bold</strong>")
    );
    assert!(book.chapters[0].body_xhtml.contains("colspan=\"2\""));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn fast_inspect_fb2_docx_odt_extracts_metadata_and_cover_only() {
    let dir = std::env::temp_dir().join(format!("kindle-fast-inspect-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let (jpg, b64) = sample_jpeg_b64();

    // 1. FB2 with 2 binaries
    let fb2 = format!(
        r##"<?xml version="1.0" encoding="windows-1251"?>
<FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0" xmlns:l="http://www.w3.org/1999/xlink">
  <description>
    <title-info>
      <author><first-name>Fyodor</first-name><last-name>Dostoevsky</last-name></author>
      <book-title>Crime and Punishment</book-title>
      <lang>en</lang>
      <sequence name="Classics" number="2"/>
      <coverpage><image l:href="#cov.jpg"/></coverpage>
    </title-info>
    <publish-info><isbn>978-0-14-044913-6</isbn></publish-info>
  </description>
  <body><section><p>Body text</p></section></body>
  <binary id="other.jpg" content-type="image/jpeg">NOT_EVEN_AN_IMAGE</binary>
  <binary id="cov.jpg" content-type="image/jpeg">{b64}</binary>
</FictionBook>"##
    );
    let fb2_path = dir.join("crime.fb2");
    fs::write(&fb2_path, fb2.as_bytes()).unwrap();
    let fb2_meta = inspect_fb2_file(&fb2_path, "Fallback").unwrap();
    assert_eq!(fb2_meta.title, "Crime and Punishment");
    assert_eq!(fb2_meta.author, "Fyodor Dostoevsky");
    assert_eq!(fb2_meta.series, "Classics");
    assert_eq!(fb2_meta.series_index, "2");
    assert_eq!(fb2_meta.isbn, "9780140449136");
    assert_eq!(fb2_meta.cover.as_ref().map(|(ext, _)| *ext), Some("jpg"));
    assert_eq!(fb2_meta.cover.unwrap().1, jpg);

    // 2. DOCX with core.xml + cover image and huge/unparsed document.xml
    let docx_path = dir.join("fast.docx");
    {
        let f = File::create(&docx_path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opt = zip::write::SimpleFileOptions::default();
        z.start_file("docProps/core.xml", opt).unwrap();
        z.write_all(br#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Fast DOCX</dc:title><dc:creator>Alan Turing</dc:creator></cp:coreProperties>"#).unwrap();
        z.start_file("word/_rels/document.xml.rels", opt).unwrap();
        z.write_all(br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rImg1" Target="media/cover.jpg"/></Relationships>"#).unwrap();
        z.start_file("word/media/cover.jpg", opt).unwrap();
        z.write_all(&jpg).unwrap();
        z.start_file("word/document.xml", opt).unwrap();
        z.write_all(b"<w:document/>").unwrap();
        z.finish().unwrap();
    }
    let docx_meta = inspect_docx_file(&docx_path, "Fallback").unwrap();
    assert_eq!(docx_meta.title, "Fast DOCX");
    assert_eq!(docx_meta.author, "Alan Turing");
    assert_eq!(docx_meta.cover.as_ref().map(|(ext, _)| *ext), Some("jpg"));

    // 3. ODT with meta.xml + Pictures/cover.jpg
    let odt_path = dir.join("fast.odt");
    {
        let f = File::create(&odt_path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opt = zip::write::SimpleFileOptions::default();
        z.start_file("meta.xml", opt).unwrap();
        z.write_all(br#"<office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/"><office:meta><dc:title>Fast ODT</dc:title><dc:creator>Ada</dc:creator></office:meta></office:document-meta>"#).unwrap();
        z.start_file("Pictures/cover.jpg", opt).unwrap();
        z.write_all(&jpg).unwrap();
        z.start_file("content.xml", opt).unwrap();
        z.write_all(b"<office:document-content/>").unwrap();
        z.finish().unwrap();
    }
    let odt_meta = inspect_odt_file(&odt_path, "Fallback").unwrap();
    assert_eq!(odt_meta.title, "Fast ODT");
    assert_eq!(odt_meta.author, "Ada");
    assert_eq!(odt_meta.cover.as_ref().map(|(ext, _)| *ext), Some("jpg"));

    // 4. decode_xml_bytes keeps UTF-8 decl untouched and patches non-UTF-8 decl cleanly
    let utf8_xml = r#"<?xml version="1.0" encoding="UTF-8"?><root/>"#;
    assert_eq!(decode_xml_bytes(utf8_xml.as_bytes()), utf8_xml);
    let patched = decode_xml_bytes(br#"<?xml version="1.0" encoding="windows-1251"?><root/>"#);
    assert!(Document::parse(&patched).is_ok());

    let _ = fs::remove_dir_all(dir);
}
