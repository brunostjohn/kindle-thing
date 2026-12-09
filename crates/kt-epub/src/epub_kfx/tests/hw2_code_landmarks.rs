use super::super::compile::{EpubCompileOverrides, compile_epub_to_kfx_with_overrides};
use kt_ion::{IonValue, SID_NAME};
use kt_kfx::kfx::{EntityPayload, KfxContainer};
use rustc_hash::FxHashMap;
use std::io::Write as _;
use uuid::Uuid;

#[test]
fn hw2_pre_code_blocks_emit_container_and_per_line_nodes_without_715_716() {
    let dir = std::env::temp_dir().join(format!("kt_hw2_pre_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let epub_path = dir.join("code.epub");
    {
        let f = std::fs::File::create(&epub_path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opt = zip::write::SimpleFileOptions::default();
        z.start_file("META-INF/container.xml", opt).unwrap();
        z.write_all(
            br#"<?xml version="1.0"?>
            <container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
              <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
            </container>"#,
        )
        .unwrap();
        z.start_file("OEBPS/style.css", opt).unwrap();
        z.write_all(
            br#"
            pre { white-space: pre; }
            .nowrap { white-space: nowrap; }
            "#,
        )
        .unwrap();
        z.start_file("OEBPS/ch1.xhtml", opt).unwrap();
        z.write_all(
            br#"<html xmlns="http://www.w3.org/1999/xhtml">
            <head><link rel="stylesheet" href="style.css"/></head>
            <body>
              <h1>Code Chapter</h1>
              <pre id="code1"><code>def quadratic_roots(a, b, c):
    disc = b * b - 4 * a * c

    return   (-b + disc) / (2 * a)
</code></pre>
              <p class="nowrap">Keep together</p>
            </body></html>"#,
        )
        .unwrap();
        z.start_file("OEBPS/content.opf", opt).unwrap();
        z.write_all(
            br#"<?xml version="1.0"?>
            <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
              <metadata><dc:title>Code Test</dc:title><dc:language>en</dc:language></metadata>
              <manifest>
                <item id="css" href="style.css" media-type="text/css"/>
                <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
              </manifest>
              <spine><itemref idref="ch1"/></spine>
            </package>"#,
        )
        .unwrap();
        z.finish().unwrap();
    }

    let out_path = dir.join("code.kfx");
    let id = Uuid::new_v4().to_string();
    compile_epub_to_kfx_with_overrides(
        &epub_path,
        &out_path,
        "Code Test",
        "Author",
        &id,
        None,
        &EpubCompileOverrides::default(),
        |_, _| {},
    )
    .unwrap();

    let container = KfxContainer::deserialize(&std::fs::read(&out_path).unwrap()).unwrap();

    fn assert_no_715_716(v: &IonValue) {
        match v {
            IonValue::Symbol(s) => {
                assert!(*s != 715 && *s != 716, "unexpected invalid KFX symbol ${s}")
            }
            IonValue::Struct(fields) => {
                for (k, val) in fields {
                    assert!(*k != 715 && *k != 716, "unexpected invalid KFX field ${k}");
                    assert_no_715_716(val);
                }
            }
            IonValue::List(items) | IonValue::SExp(items) => {
                for it in items {
                    assert_no_715_716(it);
                }
            }
            IonValue::Annotated(anns, inner) => {
                for a in anns {
                    assert!(*a != 715 && *a != 716);
                }
                assert_no_715_716(inner);
            }
            _ => {}
        }
    }
    for e in &container.entities {
        if let EntityPayload::Ion(ion) = &e.payload {
            assert_no_715_716(ion);
        }
    }

    let styles: FxHashMap<u32, &IonValue> = container
        .entities
        .iter()
        .filter(|e| e.ftype == 157)
        .filter_map(|e| match (&e.fid, &e.payload) {
            (Some(fid), EntityPayload::Ion(ion)) => Some((*fid, ion)),
            _ => None,
        })
        .collect();
    assert!(
        styles
            .values()
            .any(|s| s.field(45) == Some(&IonValue::Bool(true))),
        "white-space: nowrap should emit $45: true"
    );

    let mut content_lists: FxHashMap<u32, Vec<String>> = FxHashMap::default();
    for e in &container.entities {
        if e.ftype == 145
            && let (Some(fid), EntityPayload::Ion(ion)) = (e.fid, &e.payload)
            && let Some(list) = ion.field(146).and_then(IonValue::as_list)
        {
            let strs = list
                .iter()
                .filter_map(|v| match v {
                    IonValue::String(s) => Some(s.clone()),
                    _ => None,
                })
                .collect();
            content_lists.insert(fid, strs);
        }
    }

    let story = container.entities.iter().find(|e| e.ftype == 259).unwrap();
    let EntityPayload::Ion(story_ion) = &story.payload else {
        panic!("$259 must be Ion");
    };
    let top_nodes = story_ion.field(146).and_then(IonValue::as_list).unwrap();
    let code_box = top_nodes
        .iter()
        .find(|n| n.field(159).and_then(IonValue::as_symbol) == Some(270))
        .expect("expected $270 container for <pre><code>");
    assert_eq!(code_box.field(156).and_then(IonValue::as_symbol), Some(323));

    let box_style_sid = code_box.field(157).and_then(IonValue::as_symbol).unwrap();
    let box_style = styles[&box_style_sid];
    assert_eq!(
        box_style.field(70).and_then(IonValue::as_i64),
        Some(0xFFF4_F4F4)
    );
    assert_eq!(
        box_style.field(83).and_then(IonValue::as_i64),
        Some(0xFFCC_CCCC)
    );
    assert_eq!(box_style.field(88).and_then(IonValue::as_symbol), Some(328));
    assert!(box_style.field(93).is_some());
    assert!(box_style.field(52).is_some() && box_style.field(53).is_some());
    assert!(box_style.field(47).is_some() && box_style.field(49).is_some());

    let code_lines = code_box.field(146).and_then(IonValue::as_list).unwrap();
    assert_eq!(
        code_lines.len(),
        4,
        "expected 4 $269 lines inside <pre> $270"
    );
    let mut line_texts = Vec::new();
    let mut line_eids = Vec::new();
    for line_node in code_lines {
        assert_eq!(
            line_node.field(159).and_then(IonValue::as_symbol),
            Some(269)
        );
        let eid = line_node.field(155).and_then(IonValue::as_i64).unwrap();
        line_eids.push(eid);
        let lsid = line_node.field(157).and_then(IonValue::as_symbol).unwrap();
        let lstyle = styles[&lsid];
        assert_eq!(
            lstyle.field(11),
            Some(&IonValue::String("monospace".into())),
            "code line must use monospace font"
        );
        assert!(
            lstyle.field(16).is_some(),
            "code line must set font_size 0.85rem"
        );
        assert_eq!(
            lstyle.field(34).and_then(IonValue::as_symbol),
            Some(59),
            "code line must be left-aligned ($34: $59), NEVER justified"
        );
        assert!(
            lstyle.field(42).is_some(),
            "code line must set line_height 1.2lh"
        );
        assert!(
            lstyle.field(47).is_none() && lstyle.field(49).is_none(),
            "code lines must have NO top/bottom margins ($47/$49)"
        );
        let cref = line_node.field(145).unwrap();
        let c_name = cref.field(SID_NAME).and_then(IonValue::as_symbol).unwrap();
        let c_idx = cref.field(403).and_then(IonValue::as_i64).unwrap() as usize;
        line_texts.push(content_lists[&c_name][c_idx].clone());
    }
    assert_eq!(
        line_texts,
        vec![
            "def quadratic_roots(a, b, c):",
            "\u{00A0}\u{00A0}\u{00A0}\u{00A0}disc = b * b - 4 * a * c",
            "\u{00A0}",
            "\u{00A0}\u{00A0}\u{00A0}\u{00A0}return\u{00A0}\u{00A0}\u{00A0}(-b + disc) / (2 * a)",
        ]
    );

    let box_eid = code_box.field(155).and_then(IonValue::as_i64).unwrap();
    let pid_ent = container.entities.iter().find(|e| e.ftype == 265).unwrap();
    let EntityPayload::Ion(pid_ion) = &pid_ent.payload else {
        panic!("$265 must be Ion");
    };
    let pid_entries = pid_ion.as_list().unwrap();
    let box_pid_idx = pid_entries
        .iter()
        .position(|e| e.field(185).and_then(IonValue::as_i64) == Some(box_eid))
        .expect("code $270 box must have a $265 PID entry");
    let box_pid = pid_entries[box_pid_idx]
        .field(184)
        .and_then(IonValue::as_i64)
        .unwrap();
    let first_line_pid = pid_entries[box_pid_idx + 1]
        .field(184)
        .and_then(IonValue::as_i64)
        .unwrap();
    let first_line_eid = pid_entries[box_pid_idx + 1]
        .field(185)
        .and_then(IonValue::as_i64)
        .unwrap();
    assert_eq!(first_line_eid, line_eids[0]);
    assert_eq!(
        first_line_pid,
        box_pid + 1,
        "$270 must occupy exactly +1 PID"
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn hw2_landmarks_never_emit_invalid_408_end_of_book() {
    let dir = std::env::temp_dir().join(format!("kt_hw2_lm_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let epub_path = dir.join("lm.epub");
    {
        let f = std::fs::File::create(&epub_path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opt = zip::write::SimpleFileOptions::default();
        z.start_file("META-INF/container.xml", opt).unwrap();
        z.write_all(
            br#"<?xml version="1.0"?>
            <container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
              <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
            </container>"#,
        )
        .unwrap();
        z.start_file("OEBPS/nav.xhtml", opt).unwrap();
        z.write_all(
            br#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
            <body>
              <nav epub:type="toc"><ol>
                <li><a href="ch1.xhtml">Chapter 1</a></li>
                <li><a href="ch2.xhtml">Chapter 2</a></li>
              </ol></nav>
              <nav epub:type="landmarks"><ol>
                <li><a epub:type="bodymatter" href="ch1.xhtml">Start Reading</a></li>
                <li><a epub:type="erl" href="ch2.xhtml">End of Book</a></li>
              </ol></nav>
            </body></html>"#,
        )
        .unwrap();
        z.start_file("OEBPS/ch1.xhtml", opt).unwrap();
        z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter 1</h1><p>First chapter text.</p></body></html>"#).unwrap();
        z.start_file("OEBPS/ch2.xhtml", opt).unwrap();
        z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter 2</h1><p>Last chapter text.</p></body></html>"#).unwrap();
        z.start_file("OEBPS/content.opf", opt).unwrap();
        z.write_all(
            br#"<?xml version="1.0"?>
            <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
              <metadata><dc:title>Landmark Test</dc:title><dc:language>en</dc:language></metadata>
              <manifest>
                <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
                <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
                <item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
              </manifest>
              <spine><itemref idref="ch1"/><itemref idref="ch2"/></spine>
            </package>"#,
        )
        .unwrap();
        z.finish().unwrap();
    }

    let out_path = dir.join("lm.kfx");
    let id = Uuid::new_v4().to_string();
    compile_epub_to_kfx_with_overrides(
        &epub_path,
        &out_path,
        "Landmark Test",
        "Author",
        &id,
        None,
        &EpubCompileOverrides::default(),
        |_, _| {},
    )
    .unwrap();

    let container = KfxContainer::deserialize(&std::fs::read(&out_path).unwrap()).unwrap();
    let nav_ent = container.entities.iter().find(|e| e.ftype == 389).unwrap();
    let EntityPayload::Ion(nav_ion) = &nav_ent.payload else {
        panic!("$389 must be Ion");
    };

    fn collect_landmark_syms(v: &IonValue, out: &mut Vec<u32>) {
        match v {
            IonValue::Struct(fields) => {
                for (k, val) in fields {
                    if *k == 238
                        && let Some(sym) = val.as_symbol()
                    {
                        out.push(sym);
                    }
                    collect_landmark_syms(val, out);
                }
            }
            IonValue::List(items) | IonValue::SExp(items) => {
                for it in items {
                    collect_landmark_syms(it, out);
                }
            }
            IonValue::Annotated(_, inner) => collect_landmark_syms(inner, out),
            _ => {}
        }
    }
    let mut lm_syms = Vec::new();
    collect_landmark_syms(nav_ion, &mut lm_syms);
    assert!(
        !lm_syms.contains(&408),
        "invalid landmark $408 must never be emitted, found {:?}",
        lm_syms
    );
    assert!(
        lm_syms.contains(&396),
        "valid bodymatter landmark $396 must still be emitted, found {:?}",
        lm_syms
    );

    let _ = std::fs::remove_dir_all(dir);
}
