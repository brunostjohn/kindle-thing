use crate::pdf_kfx::{
    compile_pdf_reflow_to_kfx_with_sidecars, compile_pdf_to_kfx, extract_pdf_text_as_book,
};
use kt_core::fs_util::workspace_fixtures_dir;
use kt_ion::IonValue;
use kt_kfx::kfx::KfxContainer;
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[test]
fn adversarial_pdf_fixtures_reflow_and_print_replica_end_to_end() {
    let workspace_root = workspace_fixtures_dir()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    let academic_pdf = workspace_root
        .join("adversarial-fixtures/01-pdf-comics/05-pdf-academic-paper-NOT-comic.pdf");
    let ocr_pdf = workspace_root
        .join("adversarial-fixtures/01-pdf-comics/06-pdf-scanned-ocr-book-NOT-comic.pdf");
    let onebit_pdf = workspace_root
        .join("adversarial-fixtures/05-kfx-complete-features/36-pdf-1bit-scanned-book.pdf");
    if !academic_pdf.exists() || !ocr_pdf.exists() {
        return;
    }

    let dir = std::env::temp_dir().join(format!("kindle-pdf-adv-hw6-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();

    // --- Part 1: Reflowable PDF reconstruction on 05-pdf-academic-paper-NOT-comic.pdf ---
    let book = extract_pdf_text_as_book(&academic_pdf, "Academic").unwrap();
    assert_eq!(book.chapters.len(), 5, "expected 5 outline chapters");
    let full_xhtml: String = book
        .chapters
        .iter()
        .map(|c| c.body_xhtml.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !full_xhtml.contains("Vance &amp; Sterling — Digital E-Ink"),
        "running header leaked into reflow output"
    );
    for n in 1..=8 {
        let folio = format!("- {n} -");
        assert!(
            !full_xhtml.contains(&folio),
            "folio '{folio}' leaked into reflow output"
        );
    }
    let ch2 = &book.chapters[2].body_xhtml;
    assert!(
        ch2.contains("<h1>2. Hierarchical Layout Trees and Figure Placement</h1>"),
        "expected deduped fuller <h1> in ch2:\n{ch2}"
    );
    assert_eq!(
        ch2.matches("2. Hierarchical Layout Trees").count(),
        1,
        "duplicate chapter title in ch2:\n{ch2}"
    );
    assert!(
        ch2.contains("<p class=\"chapter-lead\">Structured e-book containers encode reading order independently of physical pagination. Below, Figure 1 illustrates the four-stage transformation pipeline from raw input sources through optical cleanup, structural analysis, and binary container packaging.</p>"),
        "expected cleanly merged opening paragraph in ch2:\n{ch2}"
    );
    assert!(
        ch2.contains("<figure><img src=\"images/pdf_fig_2_0.jpg\""),
        "expected embedded Figure 1 in ch2:\n{ch2}"
    );
    assert!(
        ch2.contains("<figcaption>Figure 1: Four-stage E-Ink document pipeline"),
        "expected Figure 1 figcaption in ch2:\n{ch2}"
    );
    assert!(
        ch2.contains("<h2>2.1 Table Preservation and Mathematical Typesetting</h2>"),
        "expected <h2> subheading in ch2:\n{ch2}"
    );
    assert!(
        book.cover_href.is_none(),
        "Figure 1 from page 3 must not be stolen as book cover"
    );

    let reflow_kfx = dir.join("05b-reflow.kfx");
    let id_reflow = Uuid::new_v4().to_string();
    compile_pdf_reflow_to_kfx_with_sidecars(
        &academic_pdf,
        &reflow_kfx,
        "",
        "",
        &id_reflow,
        None,
        |_, _| {},
    )
    .unwrap();
    assert!(fs::metadata(&reflow_kfx).unwrap().len() > 10_000);

    // --- Part 2: Print Replica KFX high-DPI exact-integer canvas + white 3:4 side bars + thumbnails ---
    let mut cases: Vec<(&Path, i64, i64, i64, i64, i64, i64)> = vec![
        (academic_pdf.as_path(), 612, 792, 2448, 3168, 2448, 0),
        (ocr_pdf.as_path(), 500, 700, 2000, 2800, 2100, 50),
    ];
    if onebit_pdf.exists() {
        cases.push((onebit_pdf.as_path(), 600, 750, 2400, 3000, 2400, 0));
    }

    for (idx, (path, exp_pt_w, exp_pt_h, exp_cw, exp_ch, exp_fw, exp_pad)) in
        cases.into_iter().enumerate()
    {
        let out_kfx = dir.join(format!("print_replica_{idx}.kfx"));
        let id = Uuid::new_v4().to_string();
        let summary = compile_pdf_to_kfx(path, &out_kfx, "", "", &id, None, |_, _| {}).unwrap();
        assert!(summary.pages >= 6);

        let c = KfxContainer::deserialize(&fs::read(&out_kfx).unwrap()).unwrap();
        assert!(c.root_ion(550).is_none());

        let feats: Vec<&str> = c
            .root_ion(585)
            .unwrap()
            .field(590)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .filter_map(|f| f.field(492).and_then(IonValue::as_str))
            .collect();
        assert!(
            feats.contains(&"yj_thumbnails_present"),
            "missing yj_thumbnails_present in {feats:?}"
        );

        let ebook_cat = c
            .root_ion(490)
            .unwrap()
            .field(491)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .find(|cat| cat.field(495).and_then(IonValue::as_str) == Some("kindle_ebook_metadata"))
            .unwrap()
            .field(258)
            .unwrap()
            .as_list()
            .unwrap();
        assert!(ebook_cat.iter().any(|kv| {
            kv.field(492).and_then(IonValue::as_str) == Some("user_visible_labeling")
                && kv.field(307).and_then(IonValue::as_str) == Some("page_exclusive")
        }));

        let e0_sid = c.symtab.lookup("e0").unwrap();
        let e0 = c.entity_ion(164, e0_sid).unwrap();
        assert_eq!(e0.field(422).and_then(IonValue::as_i64), Some(exp_pt_w));
        assert_eq!(e0.field(423).and_then(IonValue::as_i64), Some(exp_pt_h));
        let thumb_ref = e0.field(214).expect("e0 must carry $214 thumbnail");
        let t0_sid = match thumb_ref {
            IonValue::Annotated(ann, inner) => {
                assert_eq!(ann.as_slice(), &[164]);
                inner.as_symbol().unwrap()
            }
            _ => panic!("$214 must be $164-annotated symbol"),
        };
        let t0 = c.entity_ion(164, t0_sid).unwrap();
        let tw = t0.field(422).and_then(IonValue::as_i64).unwrap();
        let th = t0.field(423).and_then(IonValue::as_i64).unwrap();
        assert!((1..=160).contains(&tw) && (1..=240).contains(&th));

        let c0_sid = c.symtab.lookup("c0").unwrap();
        let tpl0 = &c
            .entity_ion(260, c0_sid)
            .unwrap()
            .field(141)
            .unwrap()
            .as_list()
            .unwrap()[0];
        assert_eq!(tpl0.field(66).and_then(IonValue::as_i64), Some(exp_fw));
        assert_eq!(tpl0.field(67).and_then(IonValue::as_i64), Some(exp_ch));
        assert!(
            tpl0.field(434).is_none(),
            "Print Replica must not emit comic virtual_panel ($434)"
        );

        let l0_sid = c.symtab.lookup("l0").unwrap();
        let box0 = &c
            .entity_ion(259, l0_sid)
            .unwrap()
            .field(146)
            .unwrap()
            .as_list()
            .unwrap()[0];
        assert_eq!(box0.field(56).and_then(IonValue::as_i64), Some(exp_fw));
        assert_eq!(box0.field(57).and_then(IonValue::as_i64), Some(exp_ch));
        let img0 = &box0.field(146).unwrap().as_list().unwrap()[0];
        if exp_pad > 0 {
            let bg_sid = box0.field(157).and_then(IonValue::as_symbol).unwrap();
            let bg_st = c.entity_ion(157, bg_sid).unwrap();
            assert_eq!(
                bg_st.field(70).and_then(IonValue::as_i64),
                Some(0xFFFF_FFFF)
            );
            let pos_sid = img0.field(157).and_then(IonValue::as_symbol).unwrap();
            let pos_st = c.entity_ion(157, pos_sid).unwrap();
            assert_eq!(
                pos_st
                    .field(59)
                    .and_then(|v| v.field(307))
                    .and_then(IonValue::as_i64),
                Some(exp_pad)
            );
            assert_eq!(
                pos_st
                    .field(56)
                    .and_then(|v| v.field(307))
                    .and_then(IonValue::as_i64),
                Some(exp_cw)
            );
            assert_eq!(
                pos_st
                    .field(57)
                    .and_then(|v| v.field(307))
                    .and_then(IonValue::as_i64),
                Some(exp_ch)
            );
        } else {
            assert_eq!(img0.field(56).and_then(IonValue::as_i64), Some(exp_cw));
            assert_eq!(img0.field(57).and_then(IonValue::as_i64), Some(exp_ch));
        }
    }

    let _ = fs::remove_dir_all(dir);
}
