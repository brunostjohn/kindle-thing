use super::super::compile::{EpubCompileOverrides, compile_epub_to_kfx_with_overrides};
use super::super::css_parse::CssProps;
use super::super::inline_accum::{InlineAccum, InlineFormat};
use super::super::inline_walk::is_unsafe_href_scheme;
use super::super::style_key::StyleKey;
use crate::epub_rich::{RichCssProps, ShadowSpec};
use image::{Rgba, RgbaImage};
use kt_ion::IonValue;
use rustc_hash::FxHashMap;
use std::{
    fs::File,
    io::{Cursor, Write as _},
    rc::Rc,
};
use uuid::Uuid;

#[test]
fn boxed_rich_css_keeps_style_types_compact() {
    assert!(
        std::mem::size_of::<StyleKey>() <= 128,
        "StyleKey too large: {}",
        std::mem::size_of::<StyleKey>()
    );
    assert!(
        std::mem::size_of::<CssProps>() <= 128,
        "CssProps too large: {}",
        std::mem::size_of::<CssProps>()
    );
    assert!(
        std::mem::size_of::<InlineFormat>() <= 128,
        "InlineFormat too large: {}",
        std::mem::size_of::<InlineFormat>()
    );
}

#[test]
fn inline_accum_collapses_whitespace_and_merges_spans_deterministically() {
    let mut acc = InlineAccum::new(false, false, false);
    let plain = Rc::new(InlineFormat::default());
    let bold = Rc::new(InlineFormat {
        bold: true,
        ..Default::default()
    });
    let italic = Rc::new(InlineFormat {
        italic: true,
        ..Default::default()
    });

    acc.push_str("  hello   world  ", &plain);
    acc.push_str("  café   naïve ", &bold);
    acc.push_str("end", &italic);
    assert_eq!(acc.text, "hello world café naïve end");
    assert_eq!(acc.char_len, acc.text.chars().count());
    assert_eq!(acc.spans.len(), 2);
    // "café naïve " (including trailing bold space before italic)
    assert_eq!(acc.spans[0].offset, 12);
    assert_eq!(acc.spans[0].len, 11);
    assert!(acc.spans[0].style.as_ref().unwrap().bold == 2);
    // "end"
    assert_eq!(acc.spans[1].offset, 23);
    assert_eq!(acc.spans[1].len, 3);
    assert!(acc.spans[1].style.as_ref().unwrap().italic);
}

#[test]
fn unsafe_href_scheme_handles_obfuscation_and_unicode() {
    assert!(is_unsafe_href_scheme("  \tJaVa\nScRiPt:alert(1)"));
    assert!(is_unsafe_href_scheme("javascript:héllo"));
    assert!(is_unsafe_href_scheme("DATA:text/html,foo"));
    assert!(is_unsafe_href_scheme("vbscript:msgbox"));
    assert!(!is_unsafe_href_scheme("https://example.com"));
    assert!(!is_unsafe_href_scheme("éjavascript:foo"));
    assert!(!is_unsafe_href_scheme("#section-1"));
}

#[test]
fn parallel_spine_and_image_transcoding_is_deterministic() {
    let dir = std::env::temp_dir().join(format!("kindle-epub-par-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let epub_path = dir.join("multi.epub");

    // Build two distinct PNG images so parallel non-baseline image transcoding runs!
    let mut png1 = Vec::new();
    let img1 = RgbaImage::from_pixel(48, 64, Rgba([220, 40, 40, 255]));
    image::DynamicImage::ImageRgba8(img1)
        .write_to(&mut Cursor::new(&mut png1), image::ImageFormat::Png)
        .unwrap();
    let mut png2 = Vec::new();
    let img2 = RgbaImage::from_pixel(64, 48, Rgba([40, 120, 220, 255]));
    image::DynamicImage::ImageRgba8(img2)
        .write_to(&mut Cursor::new(&mut png2), image::ImageFormat::Png)
        .unwrap();

    {
        let f = File::create(&epub_path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opt = zip::write::SimpleFileOptions::default();
        z.start_file("META-INF/container.xml", opt).unwrap();
        z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
        z.start_file("OEBPS/style.css", opt).unwrap();
        z.write_all(b"p.lead { color: #223344; font-style: italic; } h1 { text-align: center; }")
            .unwrap();
        z.start_file("OEBPS/nav.xhtml", opt).unwrap();
        z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="ch1.xhtml">Ch 1</a></li><li><a href="ch6.xhtml#end">Ch 6</a></li></ol></nav><nav epub:type="page-list"><ol><li><a href="ch1.xhtml">1</a></li></ol></nav></body></html>"#).unwrap();
        z.start_file("OEBPS/img1.png", opt).unwrap();
        z.write_all(&png1).unwrap();
        z.start_file("OEBPS/img2.png", opt).unwrap();
        z.write_all(&png2).unwrap();

        let mut manifest = String::from(
            r#"<item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
               <item id="css" href="style.css" media-type="text/css"/>
               <item id="i1" href="img1.png" media-type="image/png"/>
               <item id="i2" href="img2.png" media-type="image/png"/>"#,
        );
        let mut spine = String::new();
        for i in 1..=6 {
            manifest.push_str(&format!(
                r#"<item id="c{i}" href="ch{i}.xhtml" media-type="application/xhtml+xml"/>"#
            ));
            spine.push_str(&format!(r#"<itemref idref="c{i}"/>"#));
            z.start_file(format!("OEBPS/ch{i}.xhtml"), opt).unwrap();
            let img_tag = if i % 2 == 1 {
                r#"<img src="img1.png" alt="One"/>"#
            } else {
                r#"<img src="img2.png" alt="Two"/>"#
            };
            let extra_id = if i == 6 { r#" id="end""# } else { "" };
            let xhtml = format!(
                r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><link rel="stylesheet" href="style.css"/></head><body><h1{extra_id}>Chapter {i}</h1><p class="lead">Paragraph {i} with <em>emphasis</em> and <a href="ch1.xhtml">backlink</a>.</p>{img_tag}<math><msup><mi>x</mi><mn>{i}</mn></msup><mo>=</mo><mn>1</mn></math></body></html>"#
            );
            z.write_all(xhtml.as_bytes()).unwrap();
        }
        z.start_file("OEBPS/content.opf", opt).unwrap();
        let opf = format!(
            r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0"><metadata><dc:title>Parallel Book</dc:title><dc:language>en</dc:language></metadata><manifest>{manifest}</manifest><spine>{spine}</spine></package>"#
        );
        z.write_all(opf.as_bytes()).unwrap();
        z.finish().unwrap();
    }

    let id = Uuid::new_v4().to_string();
    let out1 = dir.join("out1.kfx");
    let out2 = dir.join("out2.kfx");
    let (s1, _) = compile_epub_to_kfx_with_overrides(
        &epub_path,
        &out1,
        "Parallel Book",
        "Author",
        &id,
        None,
        &EpubCompileOverrides::default(),
        |_, _| {},
    )
    .unwrap();
    let (s2, _) = compile_epub_to_kfx_with_overrides(
        &epub_path,
        &out2,
        "Parallel Book",
        "Author",
        &id,
        None,
        &EpubCompileOverrides::default(),
        |_, _| {},
    )
    .unwrap();
    // Byte-for-byte deterministic KFX output across parallel runs!
    assert_eq!(s1.content_hash, s2.content_hash);
    assert_eq!(std::fs::read(&out1).unwrap(), std::fs::read(&out2).unwrap());

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn wave2_style_shadows_use_symbol_498_color() {
    let rich = RichCssProps {
        box_shadow: Some(ShadowSpec {
            color: 0x8011_2233,
            offset_x_pt_x10: 25,
            offset_y_pt_x10: 50,
            blur_pt_x10: 35,
        }),
        text_shadow: Some(ShadowSpec {
            color: 0xFF44_5566,
            offset_x_pt_x10: 10,
            offset_y_pt_x10: 20,
            blur_pt_x10: 25,
        }),
        ..Default::default()
    };
    let key = StyleKey {
        rich: Some(Box::new(rich)),
        ..Default::default()
    };
    let ion = key.to_ion(1000, &FxHashMap::default(), &FxHashMap::default());

    // KP3 3.107.0 encodes $496 and $497 as single IonValue::Struct (NOT IonValue::List)
    let box_shadow = ion.field(496).unwrap();
    assert!(
        box_shadow.as_list().is_none(),
        "$496 must be Struct, not List"
    );
    assert_eq!(
        box_shadow.field(498).and_then(IonValue::as_i64),
        Some(0x8011_2233)
    );
    assert!(box_shadow.field(499).is_some());
    assert!(box_shadow.field(500).is_some());
    assert!(box_shadow.field(501).is_some());
    assert!(box_shadow.field(70).is_none());

    let text_shadow = ion.field(497).unwrap();
    assert!(
        text_shadow.as_list().is_none(),
        "$497 must be Struct, not List"
    );
    assert_eq!(
        text_shadow.field(498).and_then(IonValue::as_i64),
        Some(0xFF44_5566)
    );
    assert!(text_shadow.field(499).is_some());
    assert!(text_shadow.field(500).is_some());
    assert!(text_shadow.field(501).is_some());
    assert!(text_shadow.field(70).is_none());
}
