//! Per-format fixture builders & assertions for FB2, DOCX, ODT, Markdown, and HTML KFX conversion.

use super::kfx_audit::{assert_kfx_spec_invariants, ion_has_field, ion_has_field_sym};
use crate::{
    books::{ConvertJob, convert, inspect_source},
    ion::IonValue,
    kfx::{EntityPayload, KfxContainer},
};
use std::{fs, io::Write as _, path::Path};
use uuid::Uuid;

pub(super) const RICH_PROSE: &str = "In the storm, Kaladin Stormblessed felt a profound melancholy yet remained tenacious. Later, Kaladin Stormblessed spoke with Dalinar Kholin about the ubiquitous threat. Even Kaladin Stormblessed saw Dalinar Kholin was magnanimous and sagacious across Roshar in ephemeral silence.";

pub(super) fn kfx_stories(kfx: &KfxContainer) -> Vec<&IonValue> {
    kfx.entities
        .iter()
        .filter(|e| e.ftype == 259)
        .filter_map(|e| match &e.payload {
            EntityPayload::Ion(v) => Some(v),
            _ => None,
        })
        .collect()
}

pub(super) fn kfx_styles(kfx: &KfxContainer) -> Vec<&IonValue> {
    kfx.entities
        .iter()
        .filter(|e| e.ftype == 157)
        .filter_map(|e| match &e.payload {
            EntityPayload::Ion(v) => Some(v),
            _ => None,
        })
        .collect()
}

pub(super) fn kfx_feat_names(kfx: &KfxContainer) -> Vec<&str> {
    kfx.root_ion(585)
        .unwrap()
        .field(590)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .filter_map(|f| f.field(492).and_then(IonValue::as_str))
        .collect()
}

pub(super) fn verify_fb2_and_fb2zip(
    root: &Path,
    jpg_b64: &str,
    zip_opts: zip::write::SimpleFileOptions,
) {
    let fb2_xml = format!(
        r##"<?xml version="1.0" encoding="UTF-8"?>
        <FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0" xmlns:l="http://www.w3.org/1999/xlink">
          <description>
            <title-info>
              <author><first-name>Fyodor</first-name><last-name>Dostoevsky</last-name></author>
              <book-title>Storm Chronicle FB2</book-title>
              <lang>en</lang>
              <coverpage><image l:href="#cov.jpg"/></coverpage>
            </title-info>
            <publish-info>
              <publisher>FB2 Press</publisher>
              <isbn>9780765326355</isbn>
            </publish-info>
          </description>
          <body>
            <section>
              <title><p>Chapter One</p></title>
              <epigraph><p>An opening epigraph.</p></epigraph>
              <p>{RICH_PROSE}<a l:href="#n1" type="note">[1]</a></p>
              <table><tr><th>Metric</th><th>Value</th></tr><tr><td>Wind</td><td>90 kt</td></tr></table>
            </section>
          </body>
          <body name="notes">
            <section id="n1"><p>Native FB2 popup footnote body.</p></section>
          </body>
          <binary id="cov.jpg" content-type="image/jpeg">{jpg_b64}</binary>
        </FictionBook>"##
    );
    let fb2_path = root.join("chronicle.fb2");
    fs::write(&fb2_path, fb2_xml.as_bytes()).unwrap();
    let fb2_zip_path = root.join("chronicle.fb2.zip");
    {
        let mut z = zip::ZipWriter::new(fs::File::create(&fb2_zip_path).unwrap());
        z.start_file("chronicle.fb2", zip_opts).unwrap();
        z.write_all(fb2_xml.as_bytes()).unwrap();
        z.finish().unwrap();
    }
    for (label, path) in [("fb2", &fb2_path), ("fb2zip", &fb2_zip_path)] {
        let info = inspect_source(path, &root.join(format!("insp-{label}"))).unwrap();
        assert_eq!(info.title, "Storm Chronicle FB2");
        assert_eq!(info.author, "Fyodor Dostoevsky");
        assert_eq!(info.isbn, "9780765326355");
        assert!(Path::new(&info.cover).is_file());
        let out = root.join(format!("out-{label}"));
        let res = convert(
            &ConvertJob {
                id: Uuid::new_v4().to_string(),
                source: path.clone(),
                title: info.title,
                author: info.author,
                asin: "B09FB2TEST".into(),
                ..Default::default()
            },
            &out,
            |_, _, _| {},
        )
        .unwrap();
        let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&kfx);
        let stories = kfx_stories(&kfx);
        assert!(
            stories.iter().any(|s| ion_has_field_sym(s, 616, 617)),
            "{label} missing popup noteref"
        );
        assert!(
            stories.iter().any(|s| ion_has_field_sym(s, 615, 281)),
            "{label} missing footnote target"
        );
        assert!(
            stories.iter().any(|s| ion_has_field(s, 821)),
            "{label} missing table metadata"
        );
        assert!(
            out.join("sidecars/thumbnail_B09FB2TEST_EBOK_portrait.jpg")
                .is_file()
        );
        assert!(out.join("sidecars/XRAY.entities.B09FB2TEST.asc").is_file());
        assert!(
            out.join("sidecars/LanguageLayer.en.B09FB2TEST.kll")
                .is_file()
        );
    }
}

pub(super) fn verify_docx(root: &Path, jpg_bytes: &[u8], zip_opts: zip::write::SimpleFileOptions) {
    let docx_path = root.join("manuscript.docx");
    {
        let mut z = zip::ZipWriter::new(fs::File::create(&docx_path).unwrap());
        z.start_file("docProps/core.xml", zip_opts).unwrap();
        z.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
            <cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/">
              <dc:title>DOCX Manuscript</dc:title>
              <dc:creator>Ada Vance</dc:creator>
            </cp:coreProperties>"#,
        )
        .unwrap();
        z.start_file("word/_rels/document.xml.rels", zip_opts)
            .unwrap();
        z.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
            <Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
              <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/cover.jpg"/>
            </Relationships>"#,
        )
        .unwrap();
        z.start_file("word/footnotes.xml", zip_opts).unwrap();
        z.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
            <w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
              <w:footnote w:id="1"><w:p><w:r><w:t>Word native popup footnote.</w:t></w:r></w:p></w:footnote>
            </w:footnotes>"#,
        )
        .unwrap();
        z.start_file("word/document.xml", zip_opts).unwrap();
        let doc_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
            <w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
              <w:body>
                <w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Chapter One</w:t></w:r></w:p>
                <w:p><w:r><w:t>{RICH_PROSE}</w:t></w:r><w:r><w:footnoteReference w:id="1"/></w:r></w:p>
                <w:p><w:r><w:drawing><a:blip r:embed="rId1"/></w:drawing></w:r></w:p>
                <w:tbl>
                  <w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Merged Header</w:t></w:r></w:p></w:tc></w:tr>
                  <w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr>
                </w:tbl>
              </w:body>
            </w:document>"#
        );
        z.write_all(doc_xml.as_bytes()).unwrap();
        z.start_file("word/media/cover.jpg", zip_opts).unwrap();
        z.write_all(jpg_bytes).unwrap();
        z.finish().unwrap();
    }
    let docx_info = inspect_source(&docx_path, &root.join("insp-docx")).unwrap();
    assert_eq!(docx_info.title, "DOCX Manuscript");
    assert_eq!(docx_info.author, "Ada Vance");
    assert!(Path::new(&docx_info.cover).is_file());
    let docx_out = root.join("out-docx");
    let docx_res = convert(
        &ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: docx_path,
            title: docx_info.title,
            author: docx_info.author,
            asin: "B09DOCXTST".into(),
            ..Default::default()
        },
        &docx_out,
        |_, _, _| {},
    )
    .unwrap();
    let docx_kfx = KfxContainer::deserialize(&fs::read(&docx_res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&docx_kfx);
    assert!(
        kfx_stories(&docx_kfx)
            .iter()
            .any(|s| ion_has_field_sym(s, 616, 617))
    );
    assert!(
        kfx_stories(&docx_kfx)
            .iter()
            .any(|s| ion_has_field_sym(s, 615, 281))
    );
    assert!(
        kfx_styles(&docx_kfx)
            .iter()
            .any(|s| s.field(148).and_then(IonValue::as_i64) == Some(2))
    );
    assert!(
        docx_out
            .join("sidecars/XRAY.entities.B09DOCXTST.asc")
            .is_file()
    );
    assert!(
        docx_out
            .join("sidecars/LanguageLayer.en.B09DOCXTST.kll")
            .is_file()
    );
}

pub(super) fn verify_odt(root: &Path, jpg_bytes: &[u8], zip_opts: zip::write::SimpleFileOptions) {
    let odt_path = root.join("essay.odt");
    {
        let mut z = zip::ZipWriter::new(fs::File::create(&odt_path).unwrap());
        z.start_file("meta.xml", zip_opts).unwrap();
        z.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
            <office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/">
              <office:meta><dc:title>ODT Essay</dc:title><dc:creator>Linus Reader</dc:creator></office:meta>
            </office:document-meta>"#,
        )
        .unwrap();
        z.start_file("content.xml", zip_opts).unwrap();
        let odt_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
            <office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:xlink="http://www.w3.org/1999/xlink">
              <office:body><office:text>
                <text:h text:outline-level="1">Part One</text:h>
                <text:p>{RICH_PROSE}<text:note text:id="ftn1" text:note-class="footnote"><text:note-citation>1</text:note-citation><text:note-body><text:p>ODT popup footnote.</text:p></text:note-body></text:note></text:p>
                <text:p><draw:frame><draw:image xlink:href="Pictures/fig.jpg"/></draw:frame></text:p>
                <table:table>
                  <table:table-row><table:table-cell table:number-columns-spanned="2"><text:p>Span</text:p></table:table-cell></table:table-row>
                  <table:table-row><table:table-cell><text:p>1</text:p></table:table-cell><table:table-cell><text:p>2</text:p></table:table-cell></table:table-row>
                </table:table>
              </office:text></office:body>
            </office:document-content>"#
        );
        z.write_all(odt_xml.as_bytes()).unwrap();
        z.start_file("Pictures/fig.jpg", zip_opts).unwrap();
        z.write_all(jpg_bytes).unwrap();
        z.finish().unwrap();
    }
    let odt_info = inspect_source(&odt_path, &root.join("insp-odt")).unwrap();
    assert_eq!(odt_info.title, "ODT Essay");
    assert_eq!(odt_info.author, "Linus Reader");
    let odt_res = convert(
        &ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: odt_path,
            title: odt_info.title,
            author: odt_info.author,
            ..Default::default()
        },
        &root.join("out-odt"),
        |_, _, _| {},
    )
    .unwrap();
    let odt_kfx = KfxContainer::deserialize(&fs::read(&odt_res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&odt_kfx);
    assert!(
        kfx_stories(&odt_kfx)
            .iter()
            .any(|s| ion_has_field_sym(s, 616, 617))
    );
    assert!(
        kfx_styles(&odt_kfx)
            .iter()
            .any(|s| s.field(148).and_then(IonValue::as_i64) == Some(2))
    );
}

pub(super) fn verify_markdown_and_html(root: &Path, jpg_bytes: &[u8], jpg_b64: &str) {
    // 4. Markdown (.md) -> YAML frontmatter, MathML $$...$$, GFM table, popup footnote, cover, sidecars
    let md_dir = root.join("md-src");
    fs::create_dir_all(&md_dir).unwrap();
    fs::write(md_dir.join("cover.jpg"), jpg_bytes).unwrap();
    let md_path = md_dir.join("notes.md");
    fs::write(
        &md_path,
        format!(
            "---\ntitle: Markdown Physics\nauthor: Richard Guide\npublisher: MD Press\ncover: cover.jpg\n---\n\n# Chapter 1\n\n{RICH_PROSE}[^1]\n\n$$E^2 = \\frac{{a}}{{b}}$$\n\n| Var | Meaning |\n| --- | --- |\n| E | Energy |\n\n[^1]: Native Markdown popup footnote.\n"
        ),
    )
    .unwrap();
    let md_info = inspect_source(&md_path, &root.join("insp-md")).unwrap();
    assert_eq!(md_info.title, "Markdown Physics");
    assert_eq!(md_info.author, "Richard Guide");
    assert!(Path::new(&md_info.cover).is_file());
    let md_out = root.join("out-md");
    let md_res = convert(
        &ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: md_path,
            title: md_info.title,
            author: md_info.author,
            asin: "B09MDTEST1".into(),
            ..Default::default()
        },
        &md_out,
        |_, _, _| {},
    )
    .unwrap();
    let md_kfx = KfxContainer::deserialize(&fs::read(&md_res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&md_kfx);
    assert!(kfx_feat_names(&md_kfx).contains(&"yj_mathml"));
    assert!(
        kfx_stories(&md_kfx)
            .iter()
            .any(|s| ion_has_field_sym(s, 616, 617))
    );
    assert!(kfx_stories(&md_kfx).iter().any(|s| ion_has_field(s, 821)));
    assert!(
        md_out
            .join("sidecars/thumbnail_B09MDTEST1_EBOK_portrait.jpg")
            .is_file()
    );
    assert!(
        md_out
            .join("sidecars/XRAY.entities.B09MDTEST1.asc")
            .is_file()
    );
    assert!(
        md_out
            .join("sidecars/LanguageLayer.en.B09MDTEST1.kll")
            .is_file()
    );

    // 5. HTML (.html) -> inline SVG (KVG), MathML, Ruby, data-URI image, popup footnote
    let html_path = root.join("article.html");
    fs::write(
        &html_path,
        format!(
            r##"<!DOCTYPE html>
            <html lang="en" xmlns:epub="http://www.idpf.org/2007/ops">
            <head><title>Rich Web Article</title><meta name="author" content="Web Author"/></head>
            <body>
              <h1>Introduction</h1>
              <p>{RICH_PROSE} <ruby><rb>漢字</rb><rt>かんじ</rt></ruby><a epub:type="noteref" href="#hfn1">1</a></p>
              <img src="data:image/jpeg;base64,{jpg_b64}" alt="Cover"/>
              <svg viewBox="0 0 100 50" width="100" height="50"><rect x="5" y="5" width="90" height="40" fill="#224488"/></svg>
              <math display="block"><mfrac><mi>x</mi><mi>y</mi></mfrac></math>
              <aside id="hfn1" epub:type="footnote"><p>HTML popup note.</p></aside>
            </body></html>"##
        ),
    )
    .unwrap();
    let html_info = inspect_source(&html_path, &root.join("insp-html")).unwrap();
    assert_eq!(html_info.title, "Rich Web Article");
    assert_eq!(html_info.author, "Web Author");
    let html_res = convert(
        &ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: html_path,
            title: html_info.title,
            author: html_info.author,
            ..Default::default()
        },
        &root.join("out-html"),
        |_, _, _| {},
    )
    .unwrap();
    let html_kfx = KfxContainer::deserialize(&fs::read(&html_res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&html_kfx);
    assert!(kfx_feat_names(&html_kfx).contains(&"yj_ruby"));
    assert!(kfx_feat_names(&html_kfx).contains(&"yj_mathml"));
    assert!(
        kfx_stories(&html_kfx)
            .iter()
            .any(|s| ion_has_field_sym(s, 159, 272))
    );
    assert!(
        kfx_stories(&html_kfx)
            .iter()
            .any(|s| ion_has_field_sym(s, 616, 617))
    );
}
