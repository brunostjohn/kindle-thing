use super::super::compile::{EpubCompileOverrides, compile_epub_to_kfx_with_overrides};
use kt_ion::IonValue;
use kt_kfx::kfx::{EntityPayload, KfxContainer};
use rustc_hash::FxHashMap;
use std::io::Write as _;
use uuid::Uuid;

#[test]
fn mixed_writing_mode_body_override_and_dropcap_hygiene_guard() {
    let tmp_dir = std::env::temp_dir().join(format!("kindle-mixed-dc-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    // 1. Mixed writing-mode EPUB: ja-JP RTL book with Ch1 vertical-rl and Ch2 horizontal-tb
    let epub = tmp_dir.join("mixed.epub");
    {
        let f = std::fs::File::create(&epub).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opt = zip::write::SimpleFileOptions::default();
        z.start_file("META-INF/container.xml", opt).unwrap();
        z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
        z.start_file("OEBPS/style.css", opt).unwrap();
        z.write_all(
            br#"
            body.v { writing-mode: vertical-rl; }
            body.h { writing-mode: horizontal-tb; }
            p.chapter-lead::first-letter { float: left; font-size: 2.8em; }
            p.cap { text-align: center; font-style: italic; }
            "#,
        )
        .unwrap();
        z.start_file("OEBPS/ch1.xhtml", opt).unwrap();
        z.write_all(r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><link rel="stylesheet" href="style.css"/></head><body class="v"><h1>第一章</h1><p>縦書きの本文です。</p></body></html>"#.as_bytes()).unwrap();
        z.start_file("OEBPS/ch2.xhtml", opt).unwrap();
        z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><head><link rel="stylesheet" href="style.css"/></head><body class="h"><h1>Appendix</h1><p class="chapter-lead">Below is a short colon lead-in:</p><p class="chapter-lead cap">Figure 1: Centered italic caption.</p><p class="chapter-lead">Short two-line opener under 140 chars.</p><p class="chapter-lead">This substantial literary opening paragraph easily exceeds one hundred and forty characters so that Kindle Enhanced Typesetting can wrap three full body lines cleanly beside the decorative drop cap without spilling into the following element.</p></body></html>"#).unwrap();
        z.start_file("OEBPS/content.opf", opt).unwrap();
        z.write_all(br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0" xml:lang="ja-JP"><metadata><dc:title>Mixed</dc:title><dc:language>ja-JP</dc:language></metadata><manifest><item id="css" href="style.css" media-type="text/css"/><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/><item id="c2" href="ch2.xhtml" media-type="application/xhtml+xml"/></manifest><spine page-progression-direction="rtl"><itemref idref="c1"/><itemref idref="c2"/></spine></package>"#).unwrap();
        z.finish().unwrap();
    }
    let out = tmp_dir.join("mixed.kfx");
    let id = Uuid::new_v4().to_string();
    compile_epub_to_kfx_with_overrides(
        &epub,
        &out,
        "Mixed",
        "Author",
        &id,
        None,
        &EpubCompileOverrides::default(),
        |_, _| {},
    )
    .unwrap();
    let c = KfxContainer::deserialize(&std::fs::read(&out).unwrap()).unwrap();
    assert_eq!(
        c.root_ion(538)
            .unwrap()
            .field(560)
            .and_then(IonValue::as_symbol),
        Some(559)
    );
    let mut styles: FxHashMap<u32, &IonValue> = FxHashMap::default();
    for e in &c.entities {
        if e.ftype == 157
            && let (Some(fid), EntityPayload::Ion(ion)) = (e.fid, &e.payload)
        {
            styles.insert(fid, ion);
        }
    }
    let mut found_horiz_template = false;
    for e in &c.entities {
        if e.ftype == 260
            && let EntityPayload::Ion(ion) = &e.payload
            && let Some(tpls) = ion.field(141).and_then(IonValue::as_list)
        {
            for tpl in tpls {
                if let Some(sid) = tpl.field(157).and_then(IonValue::as_symbol)
                    && let Some(st) = styles.get(&sid)
                    && st.field(560).and_then(IonValue::as_symbol) == Some(557)
                {
                    found_horiz_template = true;
                }
            }
        }
    }
    assert!(
        found_horiz_template,
        "Chapter 2 with body.horizontal must attach $560:$557 on its $260/$141 page template"
    );
    let mut dropcap_block_count = 0usize;
    fn count_dropcaps(node: &IonValue, styles: &FxHashMap<u32, &IonValue>, n: &mut usize) {
        if node.field(159).and_then(IonValue::as_symbol) == Some(269)
            && let Some(sid) = node.field(157).and_then(IonValue::as_symbol)
            && let Some(st) = styles.get(&sid)
            && st.field(125).is_some()
        {
            *n += 1;
        }
        if let Some(children) = node.field(146).and_then(IonValue::as_list) {
            for ch in children {
                count_dropcaps(ch, styles, n);
            }
        }
    }
    for e in &c.entities {
        if e.ftype == 259
            && let EntityPayload::Ion(ion) = &e.payload
        {
            count_dropcaps(ion, &styles, &mut dropcap_block_count);
        }
    }
    assert_eq!(
        dropcap_block_count, 1,
        "only the long prose opener should receive a drop cap, got {dropcap_block_count}"
    );
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn preserves_loi_and_lot_entries_when_landmarks_also_reference_them() {
    let tmp_dir =
        std::env::temp_dir().join(format!("kt-loi-lot-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let epub_path = tmp_dir.join("nav.epub");
    let f = std::fs::File::create(&epub_path).unwrap();
    let mut z = zip::ZipWriter::new(f);
    let opts = zip::write::SimpleFileOptions::default();
    z.start_file("mimetype", opts).unwrap();
    z.write_all(b"application/epub+zip").unwrap();
    z.start_file("META-INF/container.xml", opts).unwrap();
    z.write_all(
        br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
    )
    .unwrap();
    z.start_file("OEBPS/content.opf", opts).unwrap();
    z.write_all(
        br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Nav Test</dc:title><dc:creator>QA</dc:creator><dc:language>en</dc:language></metadata><manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/><item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
    )
    .unwrap();
    z.start_file("OEBPS/nav.xhtml", opts).unwrap();
    z.write_all(
        br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="c1.xhtml#c1">Chapter 1</a></li></ol></nav><nav epub:type="landmarks"><ol><li><a epub:type="loi" href="c1.xhtml#fig1">List of Illustrations</a></li><li><a epub:type="lot" href="c1.xhtml#tbl1">List of Tables</a></li></ol></nav><nav epub:type="loi"><ol><li><a href="c1.xhtml#fig1">Figure 1: Alpha</a></li><li><a href="c1.xhtml#fig2">Figure 2: Beta</a></li></ol></nav><nav epub:type="lot"><ol><li><a href="c1.xhtml#tbl1">Table 1: Metrics</a></li></ol></nav></body></html>"#,
    )
    .unwrap();
    z.start_file("OEBPS/c1.xhtml", opts).unwrap();
    z.write_all(
        br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><h1 id="c1">Chapter 1</h1><p id="fig1">Figure one placeholder.</p><p id="fig2">Figure two placeholder.</p><table id="tbl1"><tr><th>K</th><th>V</th></tr><tr><td>A</td><td>1</td></tr></table></body></html>"#,
    )
    .unwrap();
    z.finish().unwrap();

    let out_kfx = tmp_dir.join("out.kfx");
    let id = Uuid::new_v4().to_string();
    compile_epub_to_kfx_with_overrides(
        &epub_path,
        &out_kfx,
        "Nav Test",
        "QA",
        &id,
        None,
        &EpubCompileOverrides::default(),
        |_, _| {},
    )
    .unwrap();
    let bytes = std::fs::read(&out_kfx).unwrap();
    let c = KfxContainer::deserialize(&bytes).unwrap();
    fn unwrap_ann(v: &IonValue) -> &IonValue {
        match v {
            IonValue::Annotated(_, inner) => unwrap_ann(inner),
            other => other,
        }
    }
    let mut loi_children: Vec<String> = Vec::new();
    let mut lot_children: Vec<String> = Vec::new();
    for e in &c.entities {
        if e.ftype == 389
            && let EntityPayload::Ion(IonValue::List(ros)) = &e.payload
        {
            for ro in ros {
                if let Some(ctrs) = ro.field(392).and_then(IonValue::as_list) {
                    for ctr in ctrs {
                        let inner = unwrap_ann(ctr);
                        if inner.field(235).and_then(IonValue::as_symbol) == Some(236)
                            && let Some(units) = inner.field(247).and_then(IonValue::as_list)
                        {
                            for u in units {
                                let ui = unwrap_ann(u);
                                let ltype = ui.field(238).and_then(IonValue::as_symbol);
                                if let Some(kids) = ui.field(247).and_then(IonValue::as_list) {
                                    for k in kids {
                                        if let Some(lbl) = unwrap_ann(k)
                                            .field(241)
                                            .and_then(|r| r.field(244))
                                            .and_then(IonValue::as_str)
                                        {
                                            if ltype == Some(400) {
                                                loi_children.push(lbl.to_owned());
                                            } else if ltype == Some(401) {
                                                lot_children.push(lbl.to_owned());
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!(loi_children, vec!["Figure 1: Alpha", "Figure 2: Beta"]);
    assert_eq!(lot_children, vec!["Table 1: Metrics"]);
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
