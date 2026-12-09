use super::super::SID_ENTITY_MAP;
use super::super::compile::{EpubCompileOverrides, compile_epub_to_kfx_with_overrides};
use super::find_feature_major;
use kt_ion::IonValue;
use kt_kfx::kfx::{EntityPayload, KfxContainer};
use rustc_hash::FxHashMap;
use std::{
    fs::File,
    io::{Cursor, Write as _},
};
use uuid::Uuid;

#[test]
fn wave_hw2_styled_containers_gradients_shadows_and_illustrated_layout() {
    let dir = std::env::temp_dir().join(format!("kindle-epub-hw2-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let epub_path = dir.join("hw2.epub");

    let mut jpg_bg = Vec::new();
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
        64,
        64,
        image::Rgb([20, 40, 90]),
    ))
    .write_to(&mut Cursor::new(&mut jpg_bg), image::ImageFormat::Jpeg)
    .unwrap();

    {
        let f = File::create(&epub_path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opt = zip::write::SimpleFileOptions::default();
        z.start_file("META-INF/container.xml", opt).unwrap();
        z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
        z.start_file("OEBPS/images/bg1.jpg", opt).unwrap();
        z.write_all(&jpg_bg).unwrap();
        z.start_file("OEBPS/style.css", opt).unwrap();
        z.write_all(
            br#"
            body { color: #111827; }
            .grad-linear {
                background: linear-gradient(135deg, #1e3a8a 0%, #7c3aed 50%, #ec4899 100%);
                color: #ffffff;
                border-radius: 8pt;
                padding: 10pt 14pt;
                margin: 12pt 0;
                box-shadow: 3pt 3pt 6pt rgba(15, 23, 42, 0.35);
                text-shadow: 1pt 1pt 2pt rgba(0, 0, 0, 0.45);
                break-inside: avoid;
            }
            .grad-dir {
                background: linear-gradient(to bottom right, #ecfeff 0%, #bfdbfe 100%);
                border-left: 4px solid #2563eb;
                border-radius: 6pt;
                padding: 10pt 12pt;
            }
            .grad-conic {
                background: conic-gradient(45deg, #f59e0b 0%, #10b981 50%, #3b82f6 100%);
                color: #ffffff;
                border-radius: 8pt;
                padding: 10pt 14pt;
            }
            .grad-radial {
                background: radial-gradient(circle, #fde047 0%, #ea580c 100%);
                background-color: #fed7aa;
                border: 1.5pt solid #c2410c;
                border-radius: 8pt;
                padding: 10pt 14pt;
            }
            .callout-box {
                background-color: rgba(37, 99, 235, 0.12);
                border-left: 4px solid #2563eb;
                border-radius: 6pt;
                padding: 10pt 12pt;
                box-shadow: 2pt 2pt 5pt rgba(0, 0, 0, 0.25);
            }
            .sidebar {
                background-color: #f1f5f9;
                border: 1pt solid #64748b;
                border-radius: 5pt;
                padding: 8pt 10pt;
            }
            .rtl-box {
                direction: rtl;
                unicode-bidi: isolate;
                background-color: #fefce8;
                border-right: 4px solid #ca8a04;
                padding: 8pt 12pt;
            }
            .bg-url {
                background-image: url("images/bg1.jpg");
                padding: 8pt;
            }
        "#,
        )
        .unwrap();
        z.start_file("OEBPS/ch1.xhtml", opt).unwrap();
        z.write_all(
            br#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
            <head><link rel="stylesheet" href="style.css"/></head>
            <body>
              <section id="c1" data-kindle-bg="images/bg1.jpg">
                <h1>Chapter 1</h1>
                <div class="grad-linear"><p>Linear card text</p></div>
                <div class="grad-dir"><p>Dir card text</p></div>
                <div class="grad-conic"><p>Conic card text</p></div>
                <div class="grad-radial"><p>Radial card text</p></div>
                <div class="callout-box"><p>Callout text</p></div>
                <aside class="sidebar" epub:type="sidebar"><p>Sidebar text</p></aside>
                <div dir="rtl" class="rtl-box"><p>RTL text</p></div>
                <ul><li><div class="bg-url"><p>Box inside list item</p></div></li></ul>
              </section>
            </body></html>"#,
        )
        .unwrap();
        z.start_file("OEBPS/content.opf", opt).unwrap();
        z.write_all(
            br#"<?xml version="1.0"?>
            <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
              <metadata><dc:title>HW2 Test</dc:title><dc:language>en</dc:language></metadata>
              <manifest>
                <item id="css" href="style.css" media-type="text/css"/>
                <item id="bg1" href="images/bg1.jpg" media-type="image/jpeg"/>
                <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
              </manifest>
              <spine><itemref idref="ch1"/></spine>
            </package>"#,
        )
        .unwrap();
        z.finish().unwrap();
    }

    let out_path = dir.join("hw2.kfx");
    let id = Uuid::new_v4().to_string();
    compile_epub_to_kfx_with_overrides(
        &epub_path,
        &out_path,
        "HW2 Test",
        "Author",
        &id,
        None,
        &EpubCompileOverrides::default(),
        |_, _| {},
    )
    .unwrap();

    let container = KfxContainer::deserialize(&std::fs::read(&out_path).unwrap()).unwrap();

    assert_eq!(
        find_feature_major(&container, "com.amazon.yjconversion", "reflow-style"),
        Some(14)
    );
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
        None
    );

    let styles: FxHashMap<u32, &IonValue> = container
        .entities
        .iter()
        .filter(|e| e.ftype == 157)
        .filter_map(|e| match (&e.fid, &e.payload) {
            (Some(fid), EntityPayload::Ion(ion)) => Some((*fid, ion)),
            _ => None,
        })
        .collect();

    assert!(container.symtab.lookup("s_il_body").is_some());
    for i in 0..3 {
        let gsid = container
            .symtab
            .lookup(&format!("g_{i}"))
            .unwrap_or_else(|| panic!("missing native $263 gradient g_{i}"));
        let grad_ent = container
            .entities
            .iter()
            .find(|e| e.ftype == 263 && e.fid == Some(gsid))
            .expect("missing $263 gradient entity");
        let EntityPayload::Ion(ion) = &grad_ent.payload else {
            panic!("$263 must be Ion");
        };
        assert_eq!(ion.field(177).and_then(IonValue::as_symbol), Some(gsid));
        let gtype = ion.field(109).and_then(IonValue::as_symbol).unwrap();
        assert!(
            matches!(gtype, 322 | 323 | 327),
            "native $263 gradient_type must be $322/$323/$327, got {gtype}"
        );
        let stops = ion.field(110).and_then(IonValue::as_list).unwrap();
        assert!(stops.len() >= 2);
    }
    let conic_gsid = container
        .symtab
        .lookup("e_grad_0")
        .expect("missing e_grad_0 conic fallback");
    assert!(
        container.symtab.lookup("e_grad_1").is_none(),
        "only conic-gradient should rasterize to $479 e_grad_*"
    );
    let conic_res = container
        .entities
        .iter()
        .find(|e| e.ftype == 164 && e.fid == Some(conic_gsid))
        .expect("missing $164 for conic gradient");
    let EntityPayload::Ion(conic_ion) = &conic_res.payload else {
        panic!("$164 must be Ion");
    };
    assert_eq!(
        conic_ion.field(161).and_then(IonValue::as_symbol),
        Some(285),
        "gradient $164 must be opaque baseline JPEG ($285), not PNG ($284)"
    );
    let native_grad_styles: Vec<&&IonValue> =
        styles.values().filter(|s| s.field(71).is_some()).collect();
    assert_eq!(
        native_grad_styles.len(),
        3,
        "expected 3 styles with native $71 fill_gradient (linear 135deg, dir, radial)"
    );
    for st in &native_grad_styles {
        assert!(
            st.field(70).is_none() && st.field(479).is_none(),
            "native $71 style must not mix $70 or $479"
        );
        assert!(
            st.field(459).is_some(),
            "native $71 style must preserve $459..$462 border-radius"
        );
    }
    assert!(
        native_grad_styles.iter().any(|s| s.field(496).is_some()),
        "linear-gradient card must keep $496 box_shadow on the same $157 style as $71"
    );
    for st in styles.values() {
        if st.field(479).is_some() {
            assert!(
                st.field(70).is_none(),
                "must NOT emit $70 alongside $479 on the same $157 style"
            );
            for forbidden in [83u32, 84, 85, 86, 87, 459, 460, 461, 462, 496] {
                assert!(
                    st.field(forbidden).is_none(),
                    "frame property ${forbidden} must be split onto an outer $270 wrapper, not combined with $479"
                );
            }
        }
    }
    let stretched_grad_styles: Vec<&&IonValue> = styles
        .values()
        .filter(|s| {
            s.field(479).is_some()
                && s.field(480).is_none()
                && s.field(481).is_none()
                && s.field(482).is_some()
                && s.field(483).is_some()
                && s.field(484).and_then(IonValue::as_symbol) == Some(487)
        })
        .collect();
    assert_eq!(
        stretched_grad_styles.len(),
        1,
        "expected 1 stretched raster gradient style (conic fallback) with $479/$482/$483/$484, got {}",
        stretched_grad_styles.len()
    );
    let cover_bg_styles: Vec<&&IonValue> = styles
        .values()
        .filter(|s| {
            s.field(479).is_some()
                && s.field(480).is_some()
                && s.field(481).is_some()
                && s.field(482).is_some()
                && s.field(483).is_some()
                && s.field(484).and_then(IonValue::as_symbol) == Some(487)
                && s.field(639) == Some(&IonValue::dec_int(-100))
        })
        .collect();
    assert_eq!(
        cover_bg_styles.len(),
        1,
        "expected 1 full-bleed illustrated page-template style (`s_il_0`), got {}",
        cover_bg_styles.len()
    );
    let aspect_bg_styles: Vec<&&IonValue> = styles
        .values()
        .filter(|s| {
            s.field(479).is_some()
                && s.field(482).is_some()
                && s.field(483).is_none()
                && s.field(484).and_then(IonValue::as_symbol) == Some(487)
        })
        .collect();
    assert_eq!(
        aspect_bg_styles.len(),
        1,
        "expected 1 aspect-preserving background-image style (.bg-url), got {}",
        aspect_bg_styles.len()
    );

    let ent_map = container
        .entities
        .iter()
        .find(|e| e.ftype == SID_ENTITY_MAP)
        .unwrap();
    let EntityPayload::Ion(em_ion) = &ent_map.payload else {
        panic!("$419 must be Ion");
    };
    let deps = em_ion.field(253).and_then(IonValue::as_list).unwrap();
    let sec_sid = container.symtab.lookup("c0").unwrap();
    let sec_dep = deps
        .iter()
        .find(|d| d.field(155).and_then(IonValue::as_symbol) == Some(sec_sid))
        .expect("expected section $419 dependency entry");
    let sec_dep_list: Vec<u32> = sec_dep
        .field(254)
        .and_then(IonValue::as_list)
        .unwrap()
        .iter()
        .filter_map(IonValue::as_symbol)
        .collect();
    assert!(
        sec_dep_list.contains(&conic_gsid),
        "section $419 deps missing rasterized conic gradient sid {conic_gsid}"
    );
    let em_contains: Vec<u32> = em_ion.field(252).and_then(IonValue::as_list).unwrap()[0]
        .field(181)
        .and_then(IonValue::as_list)
        .unwrap()
        .iter()
        .filter_map(IonValue::as_symbol)
        .collect();
    for i in 0..3 {
        let gsid = container.symtab.lookup(&format!("g_{i}")).unwrap();
        assert!(
            em_contains.contains(&gsid),
            "$419 contains missing native gradient sid g_{i} ({gsid})"
        );
    }

    let shadow_styles: Vec<&&IonValue> =
        styles.values().filter(|s| s.field(496).is_some()).collect();
    assert!(shadow_styles.len() >= 2);
    for st in shadow_styles {
        let sh = st.field(496).unwrap();
        assert!(sh.as_list().is_none(), "$496 must be Struct");
        assert!(sh.field(498).and_then(IonValue::as_i64).is_some());
    }

    let story = container.entities.iter().find(|e| e.ftype == 259).unwrap();
    let EntityPayload::Ion(story_ion) = &story.payload else {
        panic!("$259 must be Ion");
    };
    fn count_containers_and_sidebars(
        node: &IonValue,
        containers: &mut usize,
        sidebar_boxes: &mut usize,
        sidebar_texts: &mut usize,
    ) {
        let ty = node.field(159).and_then(IonValue::as_symbol);
        let cls = node.field(615).and_then(IonValue::as_symbol);
        if ty == Some(270) {
            *containers += 1;
            assert_eq!(node.field(156).and_then(IonValue::as_symbol), Some(323));
            if cls == Some(280) {
                *sidebar_boxes += 1;
            }
        } else if ty == Some(269) && cls == Some(280) {
            *sidebar_texts += 1;
        }
        if let Some(children) = node.field(146).and_then(IonValue::as_list) {
            for ch in children {
                count_containers_and_sidebars(ch, containers, sidebar_boxes, sidebar_texts);
            }
        }
    }
    let mut containers = 0;
    let mut sidebar_boxes = 0;
    let mut sidebar_texts = 0;
    count_containers_and_sidebars(
        story_ion,
        &mut containers,
        &mut sidebar_boxes,
        &mut sidebar_texts,
    );
    assert!(
        containers >= 8,
        "expected >= 8 $270 containers (7 styled boxes + li box; native $71 gradients stay single $270), got {containers}"
    );
    assert_eq!(sidebar_boxes, 1, "sidebar $270 box must carry $615: $280");
    assert_eq!(
        sidebar_texts, 0,
        "child <p> inside sidebar $270 box must not be double-tagged with $615: $280"
    );

    let _ = std::fs::remove_dir_all(dir);
}
