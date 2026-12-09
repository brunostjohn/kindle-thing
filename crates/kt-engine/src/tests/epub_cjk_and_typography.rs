//! Japanese vertical/mixed writing, Arabic RTL EPUBs, typography presets, and custom CSS tests.

use super::{
    kfx_audit::{assert_kfx_spec_invariants, ion_has_field, ion_has_field_sym},
    temp_dir,
};
use crate::{
    books::{ConvertJob, convert},
    typography,
};
use std::fs;
use uuid::Uuid;

#[test]
fn japanese_vertical_mixed_writing_and_arabic_rtl_epubs_compile_cleanly() {
    use crate::{ion::IonValue, kfx::KfxContainer};
    use std::io::Write as _;

    let root = temp_dir("cjk-rtl-epub");
    let opts =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);

    // 1. Japanese vertical + mixed horizontal writing + tate-chu-yoko + emphasis dots + ruby
    let ja_epub = root.join("japanese-vertical.epub");
    {
        let mut zip = zip::ZipWriter::new(fs::File::create(&ja_epub).unwrap());
        zip.start_file("META-INF/container.xml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
        )
        .unwrap();
        zip.start_file("OEBPS/content.opf", opts).unwrap();
        zip.write_all(
            r#"<?xml version="1.0"?>
            <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
              <metadata>
                <dc:title>縦書きの物語</dc:title>
                <dc:creator>夏目漱石</dc:creator>
                <dc:language>ja</dc:language>
              </metadata>
              <manifest>
                <item id="css" href="style.css" media-type="text/css"/>
                <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
              </manifest>
              <spine page-progression-direction="rtl">
                <itemref idref="ch1"/>
              </spine>
            </package>"#
                .as_bytes(),
        )
        .unwrap();
        zip.start_file("OEBPS/style.css", opts).unwrap();
        zip.write_all(
            br#"
            body { writing-mode: vertical-rl; }
            .horiz { writing-mode: horizontal-tb; }
            .tcy { text-combine-upright: all; }
            .emph { text-emphasis-style: filled sesame; }
            "#,
        )
        .unwrap();
        zip.start_file("OEBPS/ch1.xhtml", opts).unwrap();
        zip.write_all(
            r#"<?xml version="1.0" encoding="UTF-8"?>
            <html xmlns="http://www.w3.org/1999/xhtml">
            <head><link rel="stylesheet" href="style.css"/></head>
            <body>
              <p><ruby><rb>東京</rb><rt>とうきょう</rt></ruby>の<span class="tcy">24</span>時間は<span class="emph">静か</span>だった。</p>
              <p class="horiz">Horizontal English footnote inside vertical Japanese book.</p>
            </body></html>"#
                .as_bytes(),
        )
        .unwrap();
        zip.finish().unwrap();
    }

    let ja_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: ja_epub,
        title: "縦書きの物語".into(),
        author: "夏目漱石".into(),
        ..Default::default()
    };
    let ja_res = convert(&ja_job, &root.join("out-ja"), |_, _, _| {}).unwrap();
    let ja_kfx = KfxContainer::deserialize(&fs::read(&ja_res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&ja_kfx);

    let ja_feats: Vec<&str> = ja_kfx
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
        ja_feats.contains(&"jp-reflow-language"),
        "feats={ja_feats:?}"
    );
    assert!(
        ja_feats.contains(&"jpvertical-reflow-language"),
        "feats={ja_feats:?}"
    );
    assert!(
        ja_feats.contains(&"yj_mixed_writing_mode"),
        "feats={ja_feats:?}"
    );
    assert!(ja_feats.contains(&"yj_ruby"), "feats={ja_feats:?}");
    assert_eq!(
        ja_kfx
            .root_ion(538)
            .unwrap()
            .field(560)
            .and_then(IonValue::as_symbol),
        Some(559),
        "Japanese vertical book should have $560: $559 (vertical_rl)"
    );
    assert_eq!(
        ja_kfx
            .root_ion(538)
            .unwrap()
            .field(192)
            .and_then(IonValue::as_symbol),
        Some(376),
        "Japanese vertical book inline progression should be $192: $376 (ltr)"
    );
    let ja_styles: Vec<&IonValue> = ja_kfx
        .entities
        .iter()
        .filter(|e| e.ftype == 157)
        .filter_map(|e| match &e.payload {
            crate::kfx::EntityPayload::Ion(v) => Some(v),
            _ => None,
        })
        .collect();
    assert!(
        ja_styles.iter().any(|s| ion_has_field(s, 560)),
        "missing $560 writing_mode in Japanese vertical styles"
    );
    assert!(
        ja_styles.iter().any(|s| ion_has_field_sym(s, 707, 383)),
        "missing $707:$383 tate-chu-yoko in Japanese styles"
    );
    assert!(
        ja_styles.iter().any(|s| ion_has_field(s, 717)),
        "missing $717 text-emphasis-style in Japanese styles"
    );

    // 2. Arabic RTL EPUB
    let ar_epub = root.join("arabic-rtl.epub");
    {
        let mut zip = zip::ZipWriter::new(fs::File::create(&ar_epub).unwrap());
        zip.start_file("META-INF/container.xml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
        )
        .unwrap();
        zip.start_file("OEBPS/content.opf", opts).unwrap();
        zip.write_all(
            r#"<?xml version="1.0"?>
            <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
              <metadata>
                <dc:title>رحلة في الصحراء</dc:title>
                <dc:creator>كاتب تجريبي</dc:creator>
                <dc:language>ar</dc:language>
              </metadata>
              <manifest>
                <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
              </manifest>
              <spine page-progression-direction="rtl">
                <itemref idref="ch1"/>
              </spine>
            </package>"#
                .as_bytes(),
        )
        .unwrap();
        zip.start_file("OEBPS/ch1.xhtml", opts).unwrap();
        zip.write_all(
            r#"<?xml version="1.0" encoding="UTF-8"?>
            <html xmlns="http://www.w3.org/1999/xhtml" dir="rtl" lang="ar">
            <body><h1>الفصل الأول</h1><p dir="rtl">مرحبا بالعالم في هذا الكتاب الرقمي.</p></body></html>"#
                .as_bytes(),
        )
        .unwrap();
        zip.finish().unwrap();
    }

    let ar_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: ar_epub,
        title: "رحلة في الصحراء".into(),
        author: "كاتب تجريبي".into(),
        ..Default::default()
    };
    let ar_res = convert(&ar_job, &root.join("out-ar"), |_, _, _| {}).unwrap();
    let ar_kfx = KfxContainer::deserialize(&fs::read(&ar_res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&ar_kfx);

    let ar_feats: Vec<&str> = ar_kfx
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
        ar_feats.contains(&"ar-reflow-language"),
        "feats={ar_feats:?}"
    );
    assert_eq!(
        ar_kfx
            .root_ion(538)
            .unwrap()
            .field(192)
            .and_then(IonValue::as_symbol),
        Some(375),
        "Arabic RTL book should have $192: $375 (rtl)"
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn typography_presets_and_custom_css_compile_into_kfx_and_bust_cache() {
    use crate::kfx::{EntityPayload, KfxContainer};
    let root = temp_dir("typography-kfx");
    let md_path = root.join("chapter.md");
    fs::write(
        &md_path,
        "# Chapter One\n\n\
         Once upon a time in Arrakis, Paul Atreides walked across the endless golden desert.\n\n\
         The sand stretched beyond the horizon with remarkable stillness.\n\n\
         > Fear is the mind-killer.\n\n\
         Use `cargo test --locked` to check every invariant:\n\n\
         ```rust\nfn main() { println!(\"hello\"); }\n```\n",
    )
    .unwrap();

    let out_dir = root.join("out");
    let job_id = Uuid::new_v4().to_string();

    // 1. Novel preset: line-height 1.5, text-indent 1.2em, auto drop-caps on chapter opener
    let novel_job = ConvertJob {
        id: job_id.clone(),
        source: md_path.clone(),
        title: "Typography Novel".into(),
        author: "Frank Herbert".into(),
        direction: "ltr".into(),
        typography: typography::TypographyConfig::from_preset(typography::ReadingPreset::Novel),
        ..Default::default()
    };
    let res_novel = convert(&novel_job, &out_dir, |_, _, _| {}).unwrap();
    assert!(!res_novel.cached);
    let kfx_novel = KfxContainer::deserialize(&fs::read(&res_novel.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&kfx_novel);

    let mut has_lh_150 = false;
    let mut has_indent_120 = false;
    let mut has_dropcap = false;
    for ent in &kfx_novel.entities {
        if ent.ftype == 157
            && let EntityPayload::Ion(val) = &ent.payload
        {
            if let Some(lh) = val.field(42).and_then(|m| m.field(307))
                && format!("{lh:?}").contains("15")
            {
                has_lh_150 = true;
            }
            if let Some(ind) = val.field(36).and_then(|m| m.field(307))
                && format!("{ind:?}").contains("12")
            {
                has_indent_120 = true;
            }
            if val.field(125).is_some() && val.field(126).is_some() {
                has_dropcap = true;
            }
        }
    }
    assert!(
        has_lh_150,
        "Novel preset must emit line-height 1.5 into KFX $157"
    );
    assert!(
        has_indent_120,
        "Novel preset must emit text-indent 1.2em into KFX $157"
    );
    assert!(
        has_dropcap,
        "Novel preset must emit auto drop caps ($125/$126) on chapter opener"
    );

    // 2. Identical typography hits the cache
    let res_novel_cached = convert(&novel_job, &out_dir, |_, _, _| {}).unwrap();
    assert!(res_novel_cached.cached);

    // 3. Accessible preset + custom CSS busts the cache and emits letter-spacing ($32) & 1.75x lh
    let mut acc_typo =
        typography::TypographyConfig::from_preset(typography::ReadingPreset::Accessible);
    acc_typo.custom_css = "blockquote { font-style: italic; }".into();
    let acc_job = ConvertJob {
        typography: acc_typo,
        ..novel_job
    };
    let res_acc = convert(&acc_job, &out_dir, |_, _, _| {}).unwrap();
    assert!(
        !res_acc.cached,
        "Changing typography config must bust the KFX cache"
    );
    let kfx_acc = KfxContainer::deserialize(&fs::read(&res_acc.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&kfx_acc);
    let has_letter_spacing = kfx_acc.entities.iter().any(|e| {
        e.ftype == 157 && matches!(&e.payload, EntityPayload::Ion(v) if v.field(32).is_some())
    });
    assert!(
        has_letter_spacing,
        "Accessible preset must emit letter-spacing ($32) into KFX $157"
    );

    let _ = fs::remove_dir_all(root);
}
