use kt_core::fs_util::workspace_fixtures_dir;
use kt_epub::epub_kfx::{EpubCompileOverrides, compile_epub_to_kfx_with_overrides};
use kt_ion::{IonValue, SID_NAME};
use kt_kfx::kfx::{EntityPayload, KfxContainer};
use rustc_hash::FxHashMap;
use std::io::Write as _;
use uuid::Uuid;

#[test]
fn hw7_syntax_highlighting_latex_fixes_and_inline_table_mathml() {
    let fixtures = workspace_fixtures_dir();
    let root = fixtures.parent().unwrap_or(&fixtures);
    let tmp_dir = std::env::temp_dir().join(format!("kt_hw7_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    fn collect_content_and_styles(
        c: &KfxContainer,
    ) -> (FxHashMap<u32, Vec<String>>, FxHashMap<u32, &IonValue>) {
        let mut content_lists: FxHashMap<u32, Vec<String>> = FxHashMap::default();
        let mut styles: FxHashMap<u32, &IonValue> = FxHashMap::default();
        for e in &c.entities {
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
            } else if e.ftype == 157
                && let (Some(fid), EntityPayload::Ion(ion)) = (e.fid, &e.payload)
            {
                styles.insert(fid, ion);
            }
        }
        (content_lists, styles)
    }

    fn resolve_text(
        node: &IonValue,
        content_lists: &FxHashMap<u32, Vec<String>>,
    ) -> Option<String> {
        let cref = node.field(145)?;
        let c_name = cref.field(SID_NAME).and_then(IonValue::as_symbol)?;
        let c_idx = cref.field(403).and_then(IonValue::as_i64)? as usize;
        content_lists.get(&c_name)?.get(c_idx).cloned()
    }

    // 1. Validate Book 21 (Markdown Math + Rust/Python syntax highlighting)
    let md21_src = root.join("adversarial-fixtures/03-ebooks-all-formats/21-markdown-math-code.md");
    if md21_src.exists() {
        let out21 = tmp_dir.join("book21_hw7.kfx");
        let id = Uuid::new_v4().to_string();
        crate::doc_formats::compile_doc_to_kfx_with_overrides(
            &md21_src,
            &out21,
            "Markdown Math+Code",
            "Fixture Suite",
            &id,
            None,
            &EpubCompileOverrides::default(),
            |_, _| {},
        )
        .unwrap();
        let c = KfxContainer::deserialize(&std::fs::read(&out21).unwrap()).unwrap();
        let (content_lists, styles) = collect_content_and_styles(&c);
        let all_text: String = content_lists
            .values()
            .flat_map(|v| v.iter())
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            all_text.contains("Inline LaTeX such as E = mc2 and"),
            "Book 21 inline math must be spliced directly into paragraph text"
        );
        let mut found_kw = false;
        let mut found_fn = false;
        let mut found_ty = false;
        let mut found_num = false;
        let mut found_display_math = false;
        fn scan_nodes(
            node: &IonValue,
            styles: &FxHashMap<u32, &IonValue>,
            found_kw: &mut bool,
            found_fn: &mut bool,
            found_ty: &mut bool,
            found_num: &mut bool,
            found_display_math: &mut bool,
        ) {
            if node.field(615).and_then(IonValue::as_symbol) == Some(688) {
                *found_display_math = true;
            }
            if let Some(evts) = node.field(142).and_then(IonValue::as_list) {
                for ev in evts {
                    if let Some(sid) = ev.field(157).and_then(IonValue::as_symbol)
                        && let Some(st) = styles.get(&sid)
                    {
                        let color = st.field(19).and_then(IonValue::as_i64);
                        let bold = st.field(13).and_then(IonValue::as_symbol);
                        if color == Some(0xFF6B_21A8) && bold == Some(361) {
                            *found_kw = true;
                        }
                        if color == Some(0xFF1D_4ED8) {
                            *found_fn = true;
                        }
                        if color == Some(0xFF0F_766E) {
                            *found_ty = true;
                        }
                        if color == Some(0xFFB4_5309) {
                            *found_num = true;
                        }
                    }
                }
            }
            if let Some(children) = node.field(146).and_then(IonValue::as_list) {
                for ch in children {
                    scan_nodes(
                        ch,
                        styles,
                        found_kw,
                        found_fn,
                        found_ty,
                        found_num,
                        found_display_math,
                    );
                }
            }
        }
        for e in &c.entities {
            if e.ftype == 259
                && let EntityPayload::Ion(ion) = &e.payload
            {
                scan_nodes(
                    ion,
                    &styles,
                    &mut found_kw,
                    &mut found_fn,
                    &mut found_ty,
                    &mut found_num,
                    &mut found_display_math,
                );
            }
        }
        assert!(
            found_kw,
            "Book 21 code must have bold purple Keyword $142 spans"
        );
        assert!(found_fn, "Book 21 code must have blue Function $142 spans");
        assert!(found_ty, "Book 21 code must have teal Type $142 spans");
        assert!(found_num, "Book 21 code must have amber Number $142 spans");
        assert!(
            found_display_math,
            "Book 21 must retain 2D KVG display math $688"
        );
    }

    // 2. Validate Book 25 (LaTeX thesis)
    let tex25_src = root.join("adversarial-fixtures/03-ebooks-all-formats/25-latex-thesis.tex");
    if tex25_src.exists() {
        let out25 = tmp_dir.join("book25_hw7.kfx");
        let id = Uuid::new_v4().to_string();
        crate::doc_formats::compile_doc_to_kfx_with_overrides(
            &tex25_src,
            &out25,
            "Spectral Methods",
            "Dr. Henrik Lindstrom",
            &id,
            None,
            &EpubCompileOverrides::default(),
            |_, _| {},
        )
        .unwrap();
        let c = KfxContainer::deserialize(&std::fs::read(&out25).unwrap()).unwrap();
        let (content_lists, styles) = collect_content_and_styles(&c);
        let all_strings: Vec<String> = content_lists
            .values()
            .flat_map(|v| v.iter())
            .cloned()
            .collect();
        let joined = all_strings.join("\n");

        assert!(joined.contains("moir\u{00E9}"), "Book 25 must decode moiré");
        assert!(!joined.contains("moir'e"), "Book 25 must not leak moir'e");
        assert!(
            !joined.contains("[language=Rust]"),
            "Book 25 must strip [language=Rust] from lstlisting"
        );
        assert!(
            joined
                .contains("luminance field L(x, y) sampled across a square tile of side N = 256."),
            "Book 25 must inline L(x, y) and N = 256 seamlessly in prose"
        );
        assert!(
            joined.contains("Horizontal (0\u{00B0}) and vertical (90\u{00B0}) frequencies"),
            "Book 25 footnote must inline 0° and 90° seamlessly"
        );
        assert!(
            joined.contains("aligns along the 45\u{00B0} diagonal"),
            "Book 25 must inline 45° seamlessly"
        );
        assert!(
            joined.contains("bounded O(N2 log N) memory."),
            "Book 25 list item must inline O(N² log N) seamlessly"
        );
        assert!(all_strings.iter().any(|s| s == "O(N2 log N)"));
        assert!(all_strings.iter().any(|s| s == "O(W \u{22C5} H)"));
        assert!(all_strings.iter().any(|s| s == "O(P)"));

        #[derive(Default)]
        struct Book25Stats {
            math_688_count: usize,
            found_rust_kw: bool,
            found_rust_ty: bool,
            found_rust_fn: bool,
            seq: Vec<String>,
        }
        fn walk_story(
            node: &IonValue,
            content_lists: &FxHashMap<u32, Vec<String>>,
            styles: &FxHashMap<u32, &IonValue>,
            stats: &mut Book25Stats,
        ) {
            if node.field(615).and_then(IonValue::as_symbol) == Some(688) {
                stats.math_688_count += 1;
                stats.seq.push("<MATH688>".into());
                return;
            }
            if node.field(159).and_then(IonValue::as_symbol) == Some(269)
                && let Some(t) = resolve_text(node, content_lists)
            {
                stats.seq.push(t);
            }
            if let Some(evts) = node.field(142).and_then(IonValue::as_list) {
                for ev in evts {
                    if let Some(sid) = ev.field(157).and_then(IonValue::as_symbol)
                        && let Some(st) = styles.get(&sid)
                    {
                        let color = st.field(19).and_then(IonValue::as_i64);
                        if color == Some(0xFF6B_21A8) {
                            stats.found_rust_kw = true;
                        }
                        if color == Some(0xFF0F_766E) {
                            stats.found_rust_ty = true;
                        }
                        if color == Some(0xFF1D_4ED8) {
                            stats.found_rust_fn = true;
                        }
                    }
                }
            }
            if let Some(children) = node.field(146).and_then(IonValue::as_list) {
                for ch in children {
                    walk_story(ch, content_lists, styles, stats);
                }
            }
        }
        let mut stats = Book25Stats::default();
        for e in &c.entities {
            if e.ftype == 259
                && let EntityPayload::Ion(ion) = &e.payload
            {
                walk_story(ion, &content_lists, &styles, &mut stats);
            }
        }
        assert_eq!(
            stats.math_688_count, 2,
            "Book 25 should emit 2 KVG $688 blocks (Fourier equation + sqrt criterion)"
        );
        assert!(stats.found_rust_kw && stats.found_rust_ty && stats.found_rust_fn);
        let radius_idx = stats
            .seq
            .iter()
            .position(|s| s == "When spatial frequency radius")
            .expect("expected split prefix before sqrt");
        assert_eq!(stats.seq[radius_idx + 1], "<MATH688>");
        assert!(stats.seq[radius_idx + 2].starts_with("aligns along the 45\u{00B0}"));
    }

    // 3. Verify hintless <pre><code> auto-detection AND complex 2D MathML inside <td> fallback
    let synth_epub = tmp_dir.join("hw7_edge.epub");
    {
        let f = std::fs::File::create(&synth_epub).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opt = zip::write::SimpleFileOptions::default();
        z.start_file("META-INF/container.xml", opt).unwrap();
        z.write_all(
            br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
        )
        .unwrap();
        z.start_file("OEBPS/ch1.xhtml", opt).unwrap();
        z.write_all(
            br#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <pre><code>pub fn auto_detect(x: u32) -> u32 {
    let mut y = x + 42;
    y
}</code></pre>
            <table><tr><th>Expr</th></tr><tr><td><math display="inline"><mfrac><mrow><mi>a</mi><mo>+</mo><mi>b</mi></mrow><mn>2</mn></mfrac></math></td></tr></table>
            </body></html>"#,
        )
        .unwrap();
        z.start_file("OEBPS/content.opf", opt).unwrap();
        z.write_all(
            br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0"><metadata><dc:title>HW7 Edge</dc:title><dc:language>en</dc:language></metadata><manifest><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="ch1"/></spine></package>"#,
        )
        .unwrap();
        z.finish().unwrap();
    }
    let synth_out = tmp_dir.join("hw7_edge.kfx");
    let id = Uuid::new_v4().to_string();
    compile_epub_to_kfx_with_overrides(
        &synth_epub,
        &synth_out,
        "HW7 Edge",
        "Author",
        &id,
        None,
        &EpubCompileOverrides::default(),
        |_, _| {},
    )
    .unwrap();
    let sc = KfxContainer::deserialize(&std::fs::read(&synth_out).unwrap()).unwrap();
    let (s_content, s_styles) = collect_content_and_styles(&sc);
    let s_all: Vec<String> = s_content.values().flat_map(|v| v.iter()).cloned().collect();
    assert!(
        s_all.iter().any(|s| s == "(a + b)/2"),
        "2D <mfrac> inside <td> must fall back to readable inline text, got {s_all:?}"
    );
    assert!(
        s_styles
            .values()
            .any(|st| st.field(19).and_then(IonValue::as_i64) == Some(0xFF6B_21A8)),
        "hintless Rust <pre><code> must auto-detect and emit Keyword color #6B21A8"
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
