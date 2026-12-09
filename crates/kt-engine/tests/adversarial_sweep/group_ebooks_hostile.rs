use super::helpers::{
    SweepContext, has_format_capability, has_format_feature, job_from_inspected, title_metadata_val,
};
use kt_core::settings::ComicPanelMode;
use kt_engine::{
    books::{convert, inspect_source},
    calibre::scan_calibre_library,
};
use std::path::PathBuf;

pub fn run_group_03_ebooks_all_formats(ctx: &mut SweepContext) {
    // 15: Kitchen-sink EPUB 3.0 WITH EBOK ASIN + X-Ray + Word Wise sidecars!
    let f15 = ctx.fixture("03-ebooks-all-formats/15-kitchen-sink-adversarial.epub");
    let (_, _, kfx15) = ctx.convert_fixture("15_kitchen_sink_epub", &f15, |_, job| {
        job.asin = "B0ADV00015".into();
        job.generate_xray = true;
        job.generate_wordwise = true;
    });
    assert_eq!(title_metadata_val(&kfx15, "cde_content_type"), Some("EBOK"));
    assert_eq!(title_metadata_val(&kfx15, "ASIN"), Some("B0ADV00015"));
    let sc15 = ctx.job_dir("15_kitchen_sink_epub").join("sidecars");
    assert!(sc15.is_dir(), "15 must emit X-Ray & Word Wise sidecars");

    // 16: Fixed-layout illustrated EPUB 3 (Region Magnification)
    let f16 = ctx.fixture("03-ebooks-all-formats/16-fixed-layout-illustrated.epub");
    let (_, _, kfx16) = ctx.convert_fixture("16_fxl_illustrated_epub", &f16, |_, _| {});
    assert!(
        has_format_feature(&kfx16, "yj_fixed_layout")
            || has_format_feature(&kfx16, "yj_publisher_panels")
            || has_format_feature(&kfx16, "yj_has_text_popups"),
        "16 FXL EPUB must declare FXL/popup feature"
    );

    // 17: Mini dictionary EPUB -> native KFX dictionary ($697 / $597 `dictionary_rules`)
    let f17 = ctx.fixture("03-ebooks-all-formats/17-mini-dictionary.epub");
    let (_, _, kfx17) = ctx.convert_fixture("17_mini_dictionary_epub", &f17, |_, _| {});
    let dict_rules_sid = kfx17
        .symtab
        .lookup("dictionary_rules")
        .expect("17 dictionary EPUB must intern `dictionary_rules`");
    assert!(
        kfx17.entity_ion(597, dict_rules_sid).is_some(),
        "17 dictionary EPUB must emit $597 auxiliary_data (`dictionary_rules`)"
    );

    // 18a..28: All remaining ebook & document formats
    let doc_cases: &[(&str, &str)] = &[
        (
            "18a_fictionbook_fb2",
            "03-ebooks-all-formats/18-fictionbook-novel.fb2",
        ),
        (
            "18b_fictionbook_fb2zip",
            "03-ebooks-all-formats/18-fictionbook-novel.fb2.zip",
        ),
        (
            "19_word_docx",
            "03-ebooks-all-formats/19-word-document.docx",
        ),
        (
            "20_libreoffice_odt",
            "03-ebooks-all-formats/20-libreoffice-document.odt",
        ),
        (
            "21_markdown_md",
            "03-ebooks-all-formats/21-markdown-math-code.md",
        ),
        (
            "22_web_article_html",
            "03-ebooks-all-formats/22-standalone-web-article.html",
        ),
        (
            "23_richtext_rtf",
            "03-ebooks-all-formats/23-richtext-unicode.rtf",
        ),
        (
            "24_gutenberg_txt",
            "03-ebooks-all-formats/24-gutenberg-classic.txt",
        ),
        ("25_latex_tex", "03-ebooks-all-formats/25-latex-thesis.tex"),
        (
            "26_org_mode_org",
            "03-ebooks-all-formats/26-org-mode-handbook.org",
        ),
        (
            "27_asciidoc_adoc",
            "03-ebooks-all-formats/27-asciidoc-manual.adoc",
        ),
        (
            "28_palmdoc_mobi",
            "03-ebooks-all-formats/28-palmdoc-ebook.mobi",
        ),
    ];
    for (key, rel) in doc_cases {
        let path = ctx.fixture(rel);
        ctx.convert_fixture(key, &path, |_, _| {});
    }
}

pub fn run_group_04_calibre_and_edge_cases(ctx: &mut SweepContext) {
    // 29: Mini Calibre library (3 books: EPUB, Comic PDF, Manga CBZ)
    let cal_root = ctx.fixture("04-calibre-and-edge-cases/29-mini-calibre-library");
    let cal_books =
        scan_calibre_library(&cal_root, |_, _| {}).expect("29 scan_calibre_library failed");
    assert_eq!(cal_books.len(), 3, "29 expected 3 Calibre books");
    for (idx, entry) in cal_books.iter().enumerate() {
        assert!(
            entry.cover_path.as_ref().is_some_and(|p| p.exists()),
            "29 Calibre book '{}' missing cover",
            entry.title
        );
        let insp = inspect_source(&entry.book_dir, &ctx.job_dir(&format!("29_cal_{idx}")))
            .expect("inspect Calibre book dir");
        if entry.primary_format.eq_ignore_ascii_case("pdf") {
            assert!(
                insp.pdf_detected_comic,
                "29 Calibre comic PDF '{}' must auto-detect as comic",
                entry.title
            );
        }
        if entry.primary_format.eq_ignore_ascii_case("cbz") {
            assert_eq!(
                insp.direction, "rtl",
                "29 Calibre manga CBZ '{}' must detect RTL",
                entry.title
            );
        }
    }

    // 30a: Tricky Unicode/CJK/bracket/ampersand filename parser + RTL autodetection
    let f30a = ctx.fixture(
        "04-calibre-and-edge-cases/30-edge-cases/[ScanGroup] テスト・マンガ — Vol. 03 (2025) [Digital & HQ].cbz",
    );
    ctx.convert_fixture("30a_unicode_manga_cbz", &f30a, |insp, _| {
        assert!(
            !insp.title.contains("[ScanGroup]") && !insp.title.contains("[Digital"),
            "30a must strip scan group brackets, got '{}'",
            insp.title
        );
        assert_eq!(insp.series_index, "3", "30a series_index expected 3");
        assert_eq!(insp.direction, "rtl", "30a CJK manga must detect RTL");
    });

    // 30b: Coverless EPUB with auto_generate_covers=true -> must embed generated cover
    let f30b =
        ctx.fixture("04-calibre-and-edge-cases/30-edge-cases/Coverless Literary Novella.epub");
    let (_, res30b, kfx30b) = ctx.convert_fixture("30b_coverless_epub", &f30b, |_, job| {
        job.auto_generate_covers = true;
    });
    assert!(
        res30b.cover.is_some() || title_metadata_val(&kfx30b, "cover_image").is_some(),
        "30b auto_generate_covers must generate a cover"
    );

    // 30c: Illegal FAT32/MTP chars in filename
    let f30c = ctx.fixture(
        "04-calibre-and-edge-cases/30-edge-cases/Dune & The Art of \"Testing\" — Special Chars.txt",
    );
    let (_, res30c, _) = ctx.convert_fixture("30c_special_chars_txt", &f30c, |_, _| {});
    let out_name = PathBuf::from(&res30c.output)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(
        !out_name.contains('"'),
        "30c output filename must sanitize quotes: {out_name}"
    );
}

pub fn run_group_05_ebook_and_fxl_features(ctx: &mut SweepContext) {
    // 31: Japanese vertical-rl + horizontal-tb mixed writing + ruby + tate-chu-yoko + bouten + TTF
    let f31 = ctx.fixture("05-kfx-complete-features/31-japanese-vertical-mixed-writing.epub");
    let (_, _, kfx31) = ctx.convert_fixture("31_japanese_vertical_epub", &f31, |insp, _| {
        assert_eq!(
            insp.direction, "rtl",
            "31 Japanese vertical EPUB must be RTL"
        );
    });
    assert!(
        has_format_feature(&kfx31, "yj_mixed_writing_mode")
            || has_format_feature(&kfx31, "jpvertical-reflow-language"),
        "31 must declare vertical/mixed writing feature"
    );

    // 32: Max reflowable KFX (5 nav lists, illustrated layout, CSS gradients, multi-script, SVG/MathML, table)
    let f32 = ctx.fixture("05-kfx-complete-features/32-kfx-css-nav-illustrated-max.epub");
    let (_, _, kfx32) = ctx.convert_fixture("32_kfx_css_nav_max", &f32, |_, _| {});
    assert!(
        has_format_feature(&kfx32, "yj.illustrated_layout"),
        "32 must emit yj.illustrated_layout feature"
    );
    assert!(
        has_format_capability(&kfx32, "yj_illustrated_layout"),
        "32 must emit yj_illustrated_layout format capability"
    );
    assert!(
        kfx32.root_ion(389).is_some(),
        "32 must contain $389 book_navigation"
    );

    // 33: FXL Illustrated + Facing Spreads + Text Popups (non-magazine FXL invariant:
    // emits `yj_has_text_popups` + `e_popup_0` + `e_panel_0`, never `$702` / `yj_publisher_panels`
    // unless `is_magazine: true`).
    let f33 = ctx.fixture("05-kfx-complete-features/33-fxl-dual-reading-order-popups.epub");
    let (_, _, kfx33) = ctx.convert_fixture("33_fxl_dual_reading_order", &f33, |_, _| {});
    assert!(
        has_format_feature(&kfx33, "yj_has_text_popups"),
        "33 must emit yj_has_text_popups"
    );
    assert!(
        !has_format_feature(&kfx33, "yj_publisher_panels"),
        "33 must not emit yj_publisher_panels alongside text popups"
    );
    assert!(
        !has_format_feature(&kfx33, "multiple_reading_orders-switchable"),
        "33 non-magazine FXL must not emit magazine dual reading orders"
    );
    assert!(
        kfx33.root_ion(538).and_then(|d| d.field(702)).is_none(),
        "33 non-magazine FXL must not emit $702 switch map"
    );
    assert!(
        kfx33.symtab.lookup("e_popup_0").is_some() && kfx33.symtab.lookup("e_panel_0").is_some(),
        "33 must emit e_popup_0 and e_panel_0 region magnification entities"
    );

    // 38: DRM-free dual-format KF8 (.azw3) with EXTH 121
    let f38 = ctx.fixture("05-kfx-complete-features/38-kf8-ebook.azw3");
    let (_, _, kfx38) = ctx.convert_fixture("38_kf8_ebook_azw3", &f38, |_, _| {});
    assert!(
        title_metadata_val(&kfx38, "title")
            .unwrap_or("")
            .contains("Meridian"),
        "38 KF8 must preserve 'Meridian Engine' title"
    );
}

pub fn run_group_06_hostile_break_it(ctx: &mut SweepContext) {
    // Subgroup A — must survive & convert cleanly (zero panics, zero injection, zero traversal)
    let h01 = ctx.fixture("06-hostile-break-it/H01-dom-css-svg-math-fuzzer.epub");
    let (_, res_h01, _) = ctx.convert_fixture("H01_dom_css_svg_math_fuzzer", &h01, |_, _| {});
    let h01_raw = std::fs::read(&res_h01.output).unwrap();
    assert!(
        !h01_raw
            .windows(8)
            .any(|w| w.eq_ignore_ascii_case(b"<script>")),
        "H01 must never leak <script> into KFX"
    );

    let h02 = ctx.fixture("06-hostile-break-it/H02-image-codec-and-xml-torture.cbz");
    let (_, res_h02, _) = ctx.convert_fixture("H02_image_codec_xml_torture", &h02, |_, _| {});
    assert_eq!(res_h02.pages, 11, "H02 must convert all 11 exotic pages");

    let h03 = ctx.fixture("06-hostile-break-it/H03-borderless-speech-bubble-panels.cbz");
    let (_, res_h03, _) = ctx.convert_fixture("H03_borderless_panels", &h03, |_, job| {
        job.panel_mode = ComicPanelMode::GuidedView;
    });
    assert_eq!(res_h03.pages, 6, "H03 must convert all 6 GV torture pages");

    let h04 = ctx.fixture("06-hostile-break-it/H04-zip-path-traversal-safe.cbz");
    let (_, res_h04, _) = ctx.convert_fixture("H04_zip_path_traversal", &h04, |_, _| {});
    assert_eq!(
        res_h04.pages, 4,
        "H04 ZIP traversal must convert ONLY the 4 safe pages"
    );

    let h05 = ctx.fixture("06-hostile-break-it/H05-tar-path-traversal-safe.cbt");
    let (_, res_h05, _) = ctx.convert_fixture("H05_tar_path_traversal", &h05, |_, _| {});
    assert_eq!(
        res_h05.pages, 4,
        "H05 TAR traversal must convert ONLY the 4 safe pages"
    );

    // Subgroup B — must reject cleanly with actionable Err (NEVER panic or hang)
    let reject_cases: &[(&str, &str)] = &[
        (
            "H06_encrypted_pdf",
            "06-hostile-break-it/H06-REJECT-encrypted-password.pdf",
        ),
        (
            "H07_drm_epub",
            "06-hostile-break-it/H07-REJECT-drm-adobe-adept.epub",
        ),
        (
            "H08_corrupt_jpeg_cbz",
            "06-hostile-break-it/H08-REJECT-corrupt-truncated-jpeg.cbz",
        ),
        (
            "H09_malformed_objstm_pdf",
            "06-hostile-break-it/H09-REJECT-malformed-objstm.pdf",
        ),
        (
            "H10_zero_byte_epub",
            "06-hostile-break-it/H10-REJECT-zero-byte.epub",
        ),
    ];
    for (key, rel) in reject_cases {
        let path = ctx.fixture(rel);
        let folder = ctx.job_dir(key);
        let outcome = inspect_source(&path, &folder).and_then(|insp| {
            let job = job_from_inspected(key, &path, &insp);
            convert(&job, &folder, |_, _, _| {})
        });
        assert!(
            outcome.is_err(),
            "[{key}] hostile fixture MUST fail cleanly, but unexpectedly succeeded"
        );
        let msg = format!("{:#}", outcome.unwrap_err());
        assert!(
            !msg.trim().is_empty(),
            "[{key}] error message must not be empty"
        );
    }
}
