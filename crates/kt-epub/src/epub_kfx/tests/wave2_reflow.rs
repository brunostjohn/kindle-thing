use super::super::SID_RAW_FONT;
use super::super::compile::{EpubCompileOverrides, compile_epub_to_kfx_with_overrides};
use super::{find_feature_major, has_ion_type};
use image::{Rgba, RgbaImage};
use kt_ion::IonValue;
use kt_kfx::kfx::{EntityPayload, KfxContainer};
use rustc_hash::FxHashMap;
use std::{
    fs::File,
    io::{Cursor, Write as _},
};
use uuid::Uuid;

#[test]
fn wave2_reflowable_fonts_nested_tables_mathml_illustrated_and_metadata() {
    let dir = std::env::temp_dir().join(format!("kindle-epub-wave2-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let epub_path = dir.join("wave2.epub");

    let mut png1 = Vec::new();
    image::DynamicImage::ImageRgba8(RgbaImage::from_pixel(32, 32, Rgba([200, 60, 40, 255])))
        .write_to(&mut Cursor::new(&mut png1), image::ImageFormat::Png)
        .unwrap();
    let mut png2 = Vec::new();
    image::DynamicImage::ImageRgba8(RgbaImage::from_pixel(32, 32, Rgba([40, 100, 200, 255])))
        .write_to(&mut Cursor::new(&mut png2), image::ImageFormat::Png)
        .unwrap();
    let mut fake_ttf = vec![0x00, 0x01, 0x00, 0x00];
    fake_ttf.extend_from_slice(&[0u8; 32]);

    {
        let f = File::create(&epub_path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opt = zip::write::SimpleFileOptions::default();
        z.start_file("META-INF/container.xml", opt).unwrap();
        z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
        z.start_file("OEBPS/style.css", opt).unwrap();
        z.write_all(
            br#"@font-face { font-family: "TestSerif"; src: url("fonts/test.ttf"); font-weight: bold; font-style: italic; }"#,
        )
        .unwrap();
        z.start_file("OEBPS/fonts/test.ttf", opt).unwrap();
        z.write_all(&fake_ttf).unwrap();
        z.start_file("OEBPS/bg1.png", opt).unwrap();
        z.write_all(&png1).unwrap();
        z.start_file("OEBPS/bg2.png", opt).unwrap();
        z.write_all(&png2).unwrap();
        z.start_file("OEBPS/nav.xhtml", opt).unwrap();
        z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="ch1.xhtml">Ch 1</a></li></ol></nav><nav epub:type="page-list"><ol><li><a href="ch1.xhtml#p1">1</a></li><li><a href="ch1.xhtml#p2">2</a></li></ol></nav></body></html>"#).unwrap();
        z.start_file("OEBPS/ch1.xhtml", opt).unwrap();
        z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><head><link rel="stylesheet" href="style.css"/></head><body>
            <p id="p1">Opening paragraph before any trigger.</p>
            <div data-kindle-bg="bg1.png"><p id="p2">First illustrated trigger paragraph.</p></div>
            <ul>
              <li>
                <p>Item intro</p>
                <table><caption>Nested Table Cap</caption><thead><tr><th>Col</th></tr></thead><tbody><tr><td>Val</td></tr></tbody></table>
                <math><msup><mi>a</mi><mn>2</mn></msup></math>
              </li>
            </ul>
            <math><msup><mi>x</mi><mn>2</mn></msup><mo>+</mo><mn>1</mn></math>
            <div data-kindle-bg="bg2.png"><p id="p3">Second illustrated trigger paragraph.</p></div>
        </body></html>"#).unwrap();
        z.start_file("OEBPS/content.opf", opt).unwrap();
        z.write_all(br##"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
  <metadata>
    <dc:title id="t1">Wave Two Test</dc:title>
    <meta refines="#t1" property="file-as">Wave Two, Test</meta>
    <dc:creator id="c1">Ada Lovelace</dc:creator>
    <meta refines="#c1" property="file-as">Lovelace, Ada</meta>
    <dc:contributor id="ill1">Grace Hopper</dc:contributor>
    <meta refines="#ill1" property="role" scheme="marc:relators">ill</meta>
    <dc:publisher>Test Press</dc:publisher>
    <dc:description>Summary text</dc:description>
    <dc:date>2026-05-01</dc:date>
    <dc:subject>Fiction</dc:subject>
    <dc:language>en</dc:language>
    <meta property="belongs-to-collection" id="col1">Test Series</meta>
    <meta refines="#col1" property="group-position">2</meta>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="css" href="style.css" media-type="text/css"/>
    <item id="f1" href="fonts/test.ttf" media-type="font/ttf"/>
    <item id="b1" href="bg1.png" media-type="image/png"/>
    <item id="b2" href="bg2.png" media-type="image/png"/>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine><itemref idref="ch1"/></spine>
</package>"##).unwrap();
        z.finish().unwrap();
    }

    let out_path = dir.join("wave2.kfx");
    let id = Uuid::new_v4().to_string();
    compile_epub_to_kfx_with_overrides(
        &epub_path,
        &out_path,
        "Wave Two Test",
        "Ada Lovelace",
        &id,
        None,
        &EpubCompileOverrides::default(),
        |_, _| {},
    )
    .unwrap();

    let bytes = std::fs::read(&out_path).unwrap();
    let container = KfxContainer::deserialize(&bytes).unwrap();

    // C1: $262 embedded font schema & resource/font0.ttf location
    let font_ent = container
        .entities
        .iter()
        .find(|e| e.ftype == 262)
        .expect("expected $262 font entity");
    assert!(font_ent.fid.is_none());
    let EntityPayload::Ion(font_ion) = &font_ent.payload else {
        panic!("$262 payload must be Ion");
    };
    assert_eq!(
        font_ion.field(11).and_then(IonValue::as_str),
        Some("TestSerif")
    );
    assert_eq!(font_ion.field(12).and_then(IonValue::as_symbol), Some(382));
    assert_eq!(font_ion.field(13).and_then(IonValue::as_symbol), Some(362));
    assert_eq!(
        font_ion.field(165).and_then(IonValue::as_str),
        Some("resource/font0.ttf")
    );
    assert!(font_ion.field(160).is_none());
    assert!(font_ion.field(161).is_none());
    let raw_font_ent = container
        .entities
        .iter()
        .find(|e| e.ftype == SID_RAW_FONT)
        .expect("expected $418 raw font entity");
    assert_eq!(
        raw_font_ent.fid,
        container.symtab.lookup("resource/font0.ttf")
    );

    // C8: Nested <table> inside <li> emits $278 inside $277 + yj_table/yj_table_viewer in $585
    let story_ent = container
        .entities
        .iter()
        .find(|e| e.ftype == 259)
        .expect("expected $259 storyline");
    let EntityPayload::Ion(story_ion) = &story_ent.payload else {
        panic!("$259 must be Ion");
    };
    let list_node = story_ion
        .field(146)
        .and_then(IonValue::as_list)
        .unwrap()
        .iter()
        .find(|n| n.field(159).and_then(IonValue::as_symbol) == Some(276))
        .expect("expected $276 list node");
    assert!(
        has_ion_type(list_node, 278),
        "expected nested $278 table inside $276 list"
    );
    assert_eq!(
        find_feature_major(&container, "com.amazon.yjconversion", "yj_table"),
        Some(7)
    );
    assert_eq!(
        find_feature_major(&container, "com.amazon.yjconversion", "yj_table_viewer"),
        Some(1)
    );

    // C9: Illustrated Layout conditional templates FIRST, base template LAST + yj.conditional_structure + CanonicalFormat 2.0
    assert_eq!(
        find_feature_major(
            &container,
            "com.amazon.yjconversion",
            "yj.illustrated_layout"
        ),
        Some(1)
    );
    assert_eq!(
        find_feature_major(
            &container,
            "com.amazon.yjconversion",
            "yj.conditional_structure"
        ),
        Some(1)
    );
    assert_eq!(
        find_feature_major(&container, "SDK.Marker", "CanonicalFormat"),
        Some(2)
    );

    let sec_ent = container
        .entities
        .iter()
        .find(|e| e.ftype == 260)
        .expect("expected $260 section");
    let EntityPayload::Ion(sec_ion) = &sec_ent.payload else {
        panic!("$260 must be Ion");
    };
    let tpls = sec_ion.field(141).and_then(IonValue::as_list).unwrap();
    assert_eq!(
        tpls.len(),
        3,
        "1 pre-trigger plain template + 1 range illustrated template + 1 unconditional illustrated fallback"
    );
    assert_eq!(tpls[0].field(159).and_then(IonValue::as_symbol), Some(269));
    let pre_tpl_eid = tpls[0].field(155).and_then(IonValue::as_i64).unwrap();
    let il_body_sid = container
        .symtab
        .lookup("s_il_body")
        .expect("expected s_il_body style");
    let il_body_ion = container
        .entities
        .iter()
        .find(|e| e.ftype == 157 && e.fid == Some(il_body_sid))
        .and_then(|e| match &e.payload {
            EntityPayload::Ion(ion) => Some(ion),
            _ => None,
        })
        .expect("expected $157 entity for s_il_body");
    assert_eq!(il_body_ion.field(639), Some(&IonValue::dec_int(100)));
    assert!(il_body_ion.field(52).is_some());
    for tpl in &tpls[1..] {
        assert_eq!(tpl.field(159).and_then(IonValue::as_symbol), Some(270));
        assert_eq!(tpl.field(156).and_then(IonValue::as_symbol), Some(324));
        assert!(tpl.field(56).is_some());
        assert!(tpl.field(57).is_some());
        assert!(tpl.field(645).is_some());
        let inner = &tpl.field(146).and_then(IonValue::as_list).unwrap()[0];
        assert_eq!(inner.field(159).and_then(IonValue::as_symbol), Some(269));
        assert_eq!(
            inner.field(157).and_then(IonValue::as_symbol),
            Some(il_body_sid)
        );
        assert!(inner.field(639).is_none());
    }
    assert!(
        tpls[2].field(171).is_none(),
        "last template must be unconditional fallback"
    );

    let anchor_to_eid: FxHashMap<u32, i64> = container
        .entities
        .iter()
        .filter(|e| e.ftype == 266)
        .filter_map(|e| {
            let EntityPayload::Ion(ion) = &e.payload else {
                return None;
            };
            let sid = ion.field(180)?.as_symbol()?;
            let eid = ion.field(183)?.field(155)?.as_i64()?;
            Some((sid, eid))
        })
        .collect();

    let mut range_anchor_eids = Vec::new();
    for tpl in &tpls[..2] {
        let IonValue::SExp(cond) = tpl.field(171).unwrap() else {
            panic!("expected SExp $171 condition");
        };
        assert_eq!(cond[0].as_symbol(), Some(298)); // LESS_THAN
        let IonValue::SExp(anc_expr) = &cond[2] else {
            panic!("expected nested ($266 anchor_sid) SExp");
        };
        let anc_sid = anc_expr[1].as_symbol().unwrap();
        range_anchor_eids.push(anchor_to_eid[&anc_sid]);
    }

    let pos_map_ent = container.entities.iter().find(|e| e.ftype == 264).unwrap();
    let EntityPayload::Ion(IonValue::List(pm_entries)) = &pos_map_ent.payload else {
        panic!("$264 must be list");
    };
    let sec_eids: Vec<i64> = pm_entries[0]
        .field(181)
        .and_then(IonValue::as_list)
        .unwrap()
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect();
    assert_eq!(sec_eids[0], pre_tpl_eid);

    let pid_ent = container.entities.iter().find(|e| e.ftype == 265).unwrap();
    let EntityPayload::Ion(IonValue::List(pid_entries)) = &pid_ent.payload else {
        panic!("$265 must be list");
    };
    let pid_pairs: Vec<(i64, i64)> = pid_entries
        .iter()
        .map(|e| {
            (
                e.field(184).and_then(IonValue::as_i64).unwrap(),
                e.field(185).and_then(IonValue::as_i64).unwrap(),
            )
        })
        .collect();

    for (tpl, anc_eid) in tpls[1..].iter().zip(range_anchor_eids) {
        let outer_eid = tpl.field(155).and_then(IonValue::as_i64).unwrap();
        let inner_eid = tpl.field(146).and_then(IonValue::as_list).unwrap()[0]
            .field(155)
            .and_then(IonValue::as_i64)
            .unwrap();
        let outer_idx = sec_eids.iter().position(|&e| e == outer_eid).unwrap();
        assert!(
            outer_idx > 1,
            "mid-section illustrated template {outer_eid} must not be clustered at section start"
        );
        assert_eq!(sec_eids[outer_idx + 1], inner_eid);
        assert_eq!(
            sec_eids[outer_idx + 2],
            anc_eid,
            "illustrated template [{outer_eid}, {inner_eid}] must splice immediately before anchor {anc_eid}"
        );
        let pid_idx = pid_pairs.iter().position(|&(_, e)| e == outer_eid).unwrap();
        assert_eq!(pid_pairs[pid_idx + 1].1, inner_eid);
        assert_eq!(pid_pairs[pid_idx + 2].1, anc_eid);
        assert_eq!(pid_pairs[pid_idx + 1].0 - pid_pairs[pid_idx].0, 1);
        assert_eq!(pid_pairs[pid_idx + 2].0 - pid_pairs[pid_idx + 1].0, 1);
    }

    fn collect_math_triples(node: &IonValue, out: &mut Vec<(i64, i64, i64)>) {
        if node.field(615).and_then(IonValue::as_symbol) == Some(688) {
            let m_eid = node.field(155).and_then(IonValue::as_i64).unwrap();
            let seg = &node.field(146).and_then(IonValue::as_list).unwrap()[0];
            let seg_eid = seg.field(155).and_then(IonValue::as_i64).unwrap();
            let kvg = &seg.field(146).and_then(IonValue::as_list).unwrap()[0];
            let kvg_eid = kvg.field(155).and_then(IonValue::as_i64).unwrap();
            out.push((m_eid, seg_eid, kvg_eid));
            return;
        }
        if let Some(children) = node.field(146).and_then(IonValue::as_list) {
            for c in children {
                collect_math_triples(c, out);
            }
        }
    }
    let mut math_triples = Vec::new();
    collect_math_triples(story_ion, &mut math_triples);
    assert_eq!(
        math_triples.len(),
        2,
        "expected 2 math blocks (nested + top-level)"
    );
    for (m_eid, seg_eid, kvg_eid) in math_triples {
        let idx = pid_pairs.iter().position(|&(_, e)| e == m_eid).unwrap();
        assert_eq!(pid_pairs[idx + 1].1, seg_eid);
        assert_eq!(pid_pairs[idx + 2].1, kvg_eid);
        assert_eq!(pid_pairs[idx + 1].0 - pid_pairs[idx].0, 1);
        assert_eq!(pid_pairs[idx + 2].0 - pid_pairs[idx + 1].0, 1);
        assert_eq!(pid_pairs[idx + 3].0 - pid_pairs[idx + 2].0, 1);
    }

    let meta_ent = container.entities.iter().find(|e| e.ftype == 490).unwrap();
    let EntityPayload::Ion(meta_ion) = &meta_ent.payload else {
        panic!("$490 must be Ion");
    };
    let cats = meta_ion.field(491).and_then(IonValue::as_list).unwrap();
    assert!(
        !cats
            .iter()
            .any(|c| c.field(495).and_then(IonValue::as_str) == Some("book_navigation")),
        "M6: synthetic book_navigation category must not be emitted in $490"
    );
    let title_cat = cats
        .iter()
        .find(|c| c.field(495).and_then(IonValue::as_str) == Some("kindle_title_metadata"))
        .unwrap();
    let title_keys: Vec<&str> = title_cat
        .field(258)
        .and_then(IonValue::as_list)
        .unwrap()
        .iter()
        .filter_map(|e| e.field(492).and_then(IonValue::as_str))
        .collect();
    for forbidden in [
        "title_sort",
        "author_sort",
        "series_name",
        "series_position",
        "subject",
    ] {
        assert!(
            !title_keys.contains(&forbidden),
            "M7: non-standard key '{forbidden}' must not appear in kindle_title_metadata"
        );
    }
    for kept in [
        "title_pronunciation",
        "author_pronunciation",
        "illustrator",
        "publisher",
        "description",
        "issue_date",
    ] {
        assert!(
            title_keys.contains(&kept),
            "expected standard key '{kept}' in kindle_title_metadata"
        );
    }

    let nav_ent = container.entities.iter().find(|e| e.ftype == 389).unwrap();
    let EntityPayload::Ion(IonValue::List(nav_roots)) = &nav_ent.payload else {
        panic!("$389 must be list");
    };
    let nav_containers = nav_roots[0].field(392).and_then(IonValue::as_list).unwrap();
    assert!(
        nav_containers.iter().any(|c| {
            let inner = match c {
                IonValue::Annotated(_, b) => b.as_ref(),
                other => other,
            };
            inner.field(235).and_then(IonValue::as_symbol) == Some(237)
        }),
        "expected $237 page_list container in $389"
    );

    let _ = std::fs::remove_dir_all(dir);
}
