use super::*;
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
use kt_core::dom_util::dom_tag;
use markup5ever_rcdom::{Handle, RcDom};
use std::{fs::File, io::Cursor};

#[test]
fn parses_rich_opf_metadata_and_pronunciation() {
    let opf = r##"<?xml version="1.0"?>
        <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
            <metadata>
                <dc:title id="t1">The Way of Kings</dc:title>
                <meta refines="#t1" property="file-as">Way of Kings, The</meta>
                <dc:creator id="a1">Brandon Sanderson</dc:creator>
                <meta refines="#a1" property="file-as">Sanderson, Brandon</meta>
                <dc:creator id="i1">Michael Whelan</dc:creator>
                <meta refines="#i1" property="role">ill</meta>
                <dc:publisher>Tor Books</dc:publisher>
                <dc:description>&lt;p&gt;Epic &lt;b&gt;fantasy&lt;/b&gt;.&lt;/p&gt;</dc:description>
                <dc:date>2010-08-31</dc:date>
                <meta property="rendition:layout">pre-paginated</meta>
            </metadata>
        </package>"##;
    let doc = roxmltree::Document::parse(opf).unwrap();
    let meta = parse_opf_rich_metadata(&doc);
    assert_eq!(meta.publisher.as_deref(), Some("Tor Books"));
    assert_eq!(meta.description.as_deref(), Some("Epic fantasy."));
    assert_eq!(meta.issue_date.as_deref(), Some("2010-08-31"));
    assert_eq!(meta.illustrator.as_deref(), Some("Michael Whelan"));
    assert_eq!(
        meta.title_pronunciation.as_deref(),
        Some("Way of Kings, The")
    );
    assert_eq!(
        meta.author_pronunciation.as_deref(),
        Some("Sanderson, Brandon")
    );
    assert!(meta.is_fixed_layout);
}

#[test]
fn parses_rich_css_colors_borders_typography_bidi_and_emphasis() {
    let css = r#"
        color: #112233;
        background-color: #edf2fa;
        border: 1.5pt solid #335599;
        border-radius: 4pt;
        padding: 6pt 12pt;
        font-variant: small-caps;
        letter-spacing: 0.08em;
        page-break-inside: avoid;
        hyphens: auto;
        writing-mode: vertical-rl;
        direction: rtl;
        unicode-bidi: isolate;
        text-combine-upright: all;
        text-emphasis-style: filled sesame;
        list-style-type: upper-roman;
    "#;
    let p = parse_rich_css_declarations(css);
    assert_eq!(p.text_color, Some(0xFF11_2233));
    assert_eq!(p.bg_color, Some(0xFFED_F2FA));
    assert_eq!(p.border_all.unwrap().style_sid, 328);
    assert_eq!(p.border_radius_pt_x10, Some(40));
    assert_eq!(p.padding_pt_x10, Some([60, 120, 60, 120]));
    assert_eq!(p.small_caps, Some(1));
    assert_eq!(p.letterspacing_milli_em, Some(80));
    assert_eq!(p.break_inside, Some(353));
    assert_eq!(p.keep_lines_together, Some(true));
    assert_eq!(p.hyphens, Some(true));
    assert_eq!(p.writing_mode_sid, Some(559));
    assert_eq!(p.direction_sid, Some(375));
    assert_eq!(p.bidi_unicode_sid, Some(676));
    assert_eq!(p.text_combine_upright, Some(true));
    assert_eq!(p.text_emphasis_style_sid, Some(734));
}

#[test]
fn parses_ruby_furigana_and_font_face_declarations() {
    let html = "<ruby><rb>漢字</rb><rp>(</rp><rt>かんじ</rt><rp>)</rp></ruby>";
    let dom = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(html.as_bytes()))
        .unwrap();
    fn find_ruby(n: &Handle) -> Option<Handle> {
        if dom_tag(n).as_deref() == Some("ruby") {
            return Some(n.clone());
        }
        for c in n.children.borrow().iter() {
            if let Some(f) = find_ruby(c) {
                return Some(f);
            }
        }
        None
    }
    let segs = parse_ruby_dom(&find_ruby(&dom.document).unwrap());
    assert_eq!(
        segs,
        vec![RubySegment {
            base_text: "漢字".into(),
            ruby_text: "かんじ".into()
        }]
    );

    let css = r#"@font-face { font-family: "Bookerly Custom"; font-style: italic; font-weight: 700; src: url('../fonts/bookerly.otf') format('opentype'); }"#;
    let specs = extract_font_face_declarations(css, "OEBPS/styles/main.css");
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].family, "Bookerly Custom");
    assert!(specs[0].italic && specs[0].bold);
    assert_eq!(specs[0].zip_path, "OEBPS/fonts/bookerly.otf");
}

#[test]
fn classifies_footnotes_and_language_reflow_features() {
    assert!(is_footnote_ref_link(
        Some("noteref"),
        None,
        &[],
        "1",
        "ch1.xhtml#fn1"
    ));
    assert!(is_footnote_ref_link(
        None,
        None,
        &[],
        "[2]",
        "notes.xhtml#ftn2"
    ));
    assert_eq!(
        classify_footnote_target("aside", Some("rearnote"), None, &[], None),
        Some(FootnoteRole::Endnote)
    );
    let ja = language_reflow_features("ja-JP", true, true);
    assert!(ja.contains(&("jpvertical-reflow-language", 2)));
    assert!(ja.contains(&("yj_mixed_writing_mode", 1)));
    assert_eq!(
        language_reflow_features("zh-Hant", false, false),
        vec![("tcn-reflow-language", 1)]
    );
    assert_eq!(
        language_reflow_features("ar", false, false),
        vec![("ar-reflow-language", 1)]
    );
}

#[test]
fn maps_verified_yj_symbols_for_text_transform_clear_and_font_locations() {
    assert_eq!(
        parse_rich_css_declarations("text-transform: uppercase;").text_transform_sid,
        Some(372)
    );
    assert_eq!(
        parse_rich_css_declarations("text-transform: lowercase;").text_transform_sid,
        Some(373)
    );
    assert_eq!(
        parse_rich_css_declarations("text-transform: capitalize;").text_transform_sid,
        Some(374)
    );
    assert_eq!(
        parse_rich_css_declarations("text-transform: none;").text_transform_sid,
        Some(349)
    );
    assert_eq!(
        parse_rich_css_declarations("clear: left;").clear_sid,
        Some(59)
    );
    assert_eq!(
        parse_rich_css_declarations("clear: right;").clear_sid,
        Some(61)
    );
    assert_eq!(
        parse_rich_css_declarations("clear: both;").clear_sid,
        Some(421)
    );

    let tmp = std::env::temp_dir().join(format!("kindle-rich-fonts-{}.zip", uuid::Uuid::new_v4()));
    {
        use std::io::Write as _;
        let f = File::create(&tmp).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opt = zip::write::SimpleFileOptions::default();
        z.start_file("OEBPS/fonts/a.ttf", opt).unwrap();
        z.write_all(&[0x00, 0x01, 0x00, 0x00, 0, 1, 2, 3, 4, 5, 6, 7])
            .unwrap();
        z.start_file("OEBPS/fonts/b.otf", opt).unwrap();
        z.write_all(b"OTTO\x00\x01\x02\x03\x04\x05\x06\x07")
            .unwrap();
        z.start_file("OEBPS/fonts/bad.woff", opt).unwrap();
        z.write_all(b"wOFF\x00\x01\x02\x03\x04\x05\x06\x07")
            .unwrap();
        z.finish().unwrap();
    }
    let mut archive = zip::ZipArchive::new(File::open(&tmp).unwrap()).unwrap();
    let fonts = load_embedded_fonts(
        &mut archive,
        &[
            FontFaceSpec {
                family: "SerifA".into(),
                italic: false,
                bold: false,
                zip_path: "OEBPS/fonts/a.ttf".into(),
            },
            FontFaceSpec {
                family: "SerifB".into(),
                italic: true,
                bold: true,
                zip_path: "OEBPS/fonts/b.otf".into(),
            },
            FontFaceSpec {
                family: "BadFont".into(),
                italic: false,
                bold: false,
                zip_path: "OEBPS/fonts/bad.woff".into(),
            },
        ],
    );
    let _ = std::fs::remove_file(&tmp);
    assert_eq!(fonts.len(), 2);
    assert_eq!(fonts[0].kfx_location, "resource/font0.ttf");
    assert_eq!(fonts[1].kfx_location, "resource/font1.otf");
}

#[test]
fn parses_radial_gradient_bg_image_url_rgba_shadows_and_column_count() {
    let radial_css = r#"
        background: radial-gradient(circle, #fde047 0%, #ea580c 100%);
        background-color: #fed7aa;
        box-shadow: 3pt 3pt 6pt rgba(15, 23, 42, 0.35);
        text-shadow: 1pt 1pt 2pt rgba(0, 0, 0, 0.45);
        column-count: 2;
    "#;
    let p = parse_rich_css_declarations(radial_css);
    assert_eq!(
        p.bg_gradient.as_ref().map(|g| g.kind),
        Some(crate::kfx_extras::GradientKind::Radial)
    );
    assert_eq!(p.bg_color, Some(0xFFFE_D7AA));
    let bsh = p.box_shadow.expect("parsed box-shadow");
    assert_eq!(bsh.offset_x_pt_x10, 30);
    assert_eq!(bsh.offset_y_pt_x10, 30);
    assert_eq!(bsh.blur_pt_x10, 60);
    assert_eq!(bsh.color & 0x00FF_FFFF, 0x000F_172A);
    assert_ne!(bsh.color >> 24, 0xFF);
    let tsh = p.text_shadow.expect("parsed text-shadow");
    assert_eq!(tsh.color & 0x00FF_FFFF, 0x0000_0000);
    assert!(tsh.color >> 24 > 100 && tsh.color >> 24 < 130);
    assert_eq!(p.column_count, Some(2));

    let url_css = r#"
        background-image: url("images/backdrop1.jpg");
        background-color: rgba(37, 99, 235, 0.12);
    "#;
    let u = parse_rich_css_declarations(url_css);
    assert_eq!(
        u.background_image_href.as_deref(),
        Some("images/backdrop1.jpg")
    );
    assert_eq!(u.bg_color.unwrap() & 0x00FF_FFFF, 0x0025_63EB);
    assert!(u.bg_color.unwrap() >> 24 < 40);

    let shorthand = parse_rich_css_declarations(
        "background: url('../images/hero.png') no-repeat center #f1f5f9;",
    );
    assert_eq!(
        shorthand.background_image_href.as_deref(),
        Some("../images/hero.png")
    );
    assert_eq!(shorthand.bg_color, Some(0xFFF1_F5F9));

    // Invalid KFX landmark $408 (EndOfContent / erl) must not emit a KFX symbol
    assert_eq!(LandmarkKind::EndOfContent.kfx_symbol(), None);
    assert_eq!(LandmarkKind::from_epub_type("erl"), None);
    assert_eq!(LandmarkKind::Cover.kfx_symbol(), Some(233));
    assert_eq!(LandmarkKind::Toc.kfx_symbol(), Some(212));
    assert_eq!(LandmarkKind::StartOfContent.kfx_symbol(), Some(396));
}

#[test]
fn parses_epub3_collections_with_refines_and_prefers_series_over_set() {
    let opf = r##"<?xml version="1.0"?>
        <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
            <metadata>
                <dc:title>Edgedancer</dc:title>
                <meta property="belongs-to-collection" id="c1">Tor Box Set</meta>
                <meta refines="#c1" property="collection-type">set</meta>
                <meta refines="#c1" property="group-position">99</meta>
                <meta property="belongs-to-collection" id="c2">The Stormlight Archive</meta>
                <meta refines="#c2" property="collection-type">series</meta>
                <meta refines="#c2" property="group-position">02.50</meta>
            </metadata>
        </package>"##;
    let doc = roxmltree::Document::parse(opf).unwrap();
    let meta = parse_opf_rich_metadata(&doc);
    assert_eq!(meta.series_name.as_deref(), Some("The Stormlight Archive"));
    assert_eq!(meta.series_position.as_deref(), Some("2.5"));

    // Must not steal group-position from an unrelated `set` collection when `series` has none
    let opf_no_pos = r##"<?xml version="1.0"?>
        <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
            <metadata>
                <dc:title>Dawnshard</dc:title>
                <meta property="belongs-to-collection" id="c1">Tor Box Set</meta>
                <meta refines="#c1" property="collection-type">set</meta>
                <meta refines="#c1" property="group-position">99</meta>
                <meta property="belongs-to-collection" id="c2">The Stormlight Archive</meta>
                <meta refines="#c2" property="collection-type">series</meta>
            </metadata>
        </package>"##;
    let doc2 = roxmltree::Document::parse(opf_no_pos).unwrap();
    let meta2 = parse_opf_rich_metadata(&doc2);
    assert_eq!(meta2.series_name.as_deref(), Some("The Stormlight Archive"));
    assert_eq!(meta2.series_position, None);

    // EPUB 2 calibre:series + calibre:series_index normalization
    let opf_v2 = r##"<?xml version="1.0"?>
        <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="2.0">
            <metadata>
                <dc:title>The Way of Kings</dc:title>
                <meta name="calibre:series" content="The Stormlight Archive"/>
                <meta name="calibre:series_index" content="01.0"/>
            </metadata>
        </package>"##;
    let doc3 = roxmltree::Document::parse(opf_v2).unwrap();
    let meta3 = parse_opf_rich_metadata(&doc3);
    assert_eq!(meta3.series_name.as_deref(), Some("The Stormlight Archive"));
    assert_eq!(meta3.series_position.as_deref(), Some("1"));
}
