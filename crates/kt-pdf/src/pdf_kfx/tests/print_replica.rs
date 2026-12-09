use crate::pdf_kfx::{compile_pdf_to_kfx, compile_pdf_to_kfx_with_overrides, inspect_pdf};
use kt_epub::epub_kfx::EpubCompileOverrides;
use kt_ion::IonValue;
use kt_kfx::kfx::KfxContainer;
use std::fs;
use uuid::Uuid;

fn sample_pdf() -> Vec<u8> {
    let raw = concat!(
        "%PDF-1.4\n",
        "1 0 obj << /Type /Catalog /Pages 2 0 R /Outlines 7 0 R >> endobj\n",
        "2 0 obj << /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /MediaBox [0 0 612 792] >> endobj\n",
        "3 0 obj << /Type /Page /Parent 2 0 R >> endobj\n",
        "4 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 500 700] /Rotate 90 >> endobj\n",
        "5 0 obj << /Type /Page /Parent 2 0 R /CropBox [10 10 410 610] >> endobj\n",
        "6 0 obj << /Title (Linear Algebra Notes) /Author (Ada Lovelace) /Subject (Math textbook) >> endobj\n",
        "7 0 obj << /Type /Outlines /First 8 0 R >> endobj\n",
        "8 0 obj << /Title (Chapter 1) /Dest [3 0 R /Fit] /Next 9 0 R >> endobj\n",
        "9 0 obj << /Title (Chapter 2) /Dest [5 0 R /Fit] >> endobj\n",
        "trailer << /Root 1 0 R /Info 6 0 R >>\n%%EOF\n"
    );
    raw.as_bytes().to_vec()
}

#[test]
fn parses_pdf_and_compiles_print_replica_kfx() {
    let dir = std::env::temp_dir().join(format!("kindle-pdf-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let pdf_path = dir.join("notes.pdf");
    let kfx_path = dir.join("notes.kfx");
    fs::write(&pdf_path, sample_pdf()).unwrap();

    let meta = inspect_pdf(&pdf_path, "Fallback").unwrap();
    assert_eq!(meta.title, "Linear Algebra Notes");
    assert_eq!(meta.author, "Ada Lovelace");
    assert_eq!(meta.page_count, 3);
    // Page 2 rotated 90 degrees swaps 500x700 -> 700x500
    assert_eq!(meta.pages[1].width_pt, 700.0);
    assert_eq!(meta.pages[1].height_pt, 500.0);
    assert_eq!(meta.outlines.len(), 2);
    assert_eq!(meta.outlines[1].page_index, 2);

    let id = Uuid::new_v4().to_string();
    let summary = compile_pdf_to_kfx(&pdf_path, &kfx_path, "", "", &id, None, |_, _| {}).unwrap();
    assert_eq!(summary.pages, 3);

    let c = KfxContainer::deserialize(&fs::read(&kfx_path).unwrap()).unwrap();
    let e2_sid = c.symtab.lookup("e2").unwrap();
    let e2 = c.entity_ion(164, e2_sid).unwrap();
    assert_eq!(e2.field(161).and_then(IonValue::as_symbol), Some(565));
    assert_eq!(e2.field(564).and_then(IonValue::as_i64), Some(2));

    // C4: Print Replica (yj_fixed_layout: 2) must not emit yj_pdf_backed_fixed_layout v2.0
    let feat_names: Vec<&str> = c
        .root_ion(585)
        .unwrap()
        .field(590)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .filter_map(|f| f.field(492).and_then(IonValue::as_str))
        .collect();
    assert!(feat_names.contains(&"yj_fixed_layout"));
    assert!(feat_names.contains(&"yj_pdf_support"));
    assert!(feat_names.contains(&"yj_textbook"));
    assert!(!feat_names.contains(&"yj_pdf_backed_fixed_layout"));

    // M6: $490 must not emit synthetic book_navigation category
    let cats = c
        .root_ion(490)
        .unwrap()
        .field(491)
        .unwrap()
        .as_list()
        .unwrap();
    assert!(
        !cats
            .iter()
            .any(|cat| cat.field(495).and_then(IonValue::as_str) == Some("book_navigation"))
    );

    // M7: $490 kindle_title_metadata must omit non-standard keys even when overrides set them
    let kfx_ov_path = dir.join("notes-overrides.kfx");
    let ov_tags = vec!["Mathematics".to_owned()];
    let ov = EpubCompileOverrides {
        publisher: Some("Kindle Press"),
        pub_date: Some("2026-06-01"),
        sort_title: Some("Linear Algebra Notes"),
        author_sort: Some("Lovelace, Ada"),
        series: Some("Math Series"),
        series_index: Some("1"),
        tags: &ov_tags,
        ..Default::default()
    };
    compile_pdf_to_kfx_with_overrides(&pdf_path, &kfx_ov_path, "", "", &id, None, &ov, |_, _| {})
        .unwrap();
    let c_ov = KfxContainer::deserialize(&fs::read(&kfx_ov_path).unwrap()).unwrap();
    let title_keys: Vec<&str> = c_ov
        .root_ion(490)
        .unwrap()
        .field(491)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .find(|cat| cat.field(495).and_then(IonValue::as_str) == Some("kindle_title_metadata"))
        .unwrap()
        .field(258)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .filter_map(|e| e.field(492).and_then(IonValue::as_str))
        .collect();
    assert!(title_keys.contains(&"title_pronunciation"));
    assert!(title_keys.contains(&"author_pronunciation"));
    for bad in [
        "title_sort",
        "author_sort",
        "series_name",
        "series_position",
        "subject",
    ] {
        assert!(
            !title_keys.contains(&bad),
            "unexpected non-standard $490 key: {bad}"
        );
    }

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn handles_nested_pages_tree_and_rejects_corrupt_or_encrypted_pdf() {
    let dir = std::env::temp_dir().join(format!("kindle-pdf-edge-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();

    // Nested /Pages tree where leaf pages inherit /MediaBox from intermediate /Pages node
    let nested_path = dir.join("nested.pdf");
    let nested_pdf = concat!(
        "%PDF-1.7\n",
        "1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n",
        "2 0 obj << /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >> endobj\n",
        "3 0 obj << /Type /Pages /Parent 2 0 R /Kids [5 0 R] /Count 1 /MediaBox [0 0 420 595] >> endobj\n",
        "4 0 obj << /Type /Pages /Parent 2 0 R /Kids [6 0 R] /Count 1 /MediaBox [0 0 612 792] >> endobj\n",
        "5 0 obj << /Type /Page /Parent 3 0 R >> endobj\n",
        "6 0 obj << /Type /Page /Parent 4 0 R /Rotate 270 >> endobj\n",
        "trailer << /Root 1 0 R >>\n%%EOF\n"
    );
    fs::write(&nested_path, nested_pdf.as_bytes()).unwrap();
    let meta = inspect_pdf(&nested_path, "Fallback").unwrap();
    assert_eq!(meta.page_count, 2);
    assert_eq!(
        (meta.pages[0].width_pt, meta.pages[0].height_pt),
        (420.0, 595.0)
    );
    assert_eq!(
        (meta.pages[1].width_pt, meta.pages[1].height_pt),
        (792.0, 612.0)
    );

    // Encrypted PDF (even with a valid page tree) must be rejected specifically for encryption
    let enc_path = dir.join("encrypted.pdf");
    fs::write(
        &enc_path,
        concat!(
            "%PDF-1.5\n",
            "1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n",
            "2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n",
            "3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >> endobj\n",
            "trailer << /Root 1 0 R /Encrypt 9 0 R >>\n%%EOF\n"
        )
        .as_bytes(),
    )
    .unwrap();
    let enc_err = inspect_pdf(&enc_path, "Enc").unwrap_err().to_string();
    assert!(
        enc_err.contains("Encrypted") || enc_err.contains("DRM"),
        "expected encryption error, got: {enc_err}"
    );

    // Garbage/truncated file must fail cleanly without panic
    let bad_path = dir.join("corrupt.pdf");
    fs::write(&bad_path, b"not a pdf at all").unwrap();
    assert!(inspect_pdf(&bad_path, "Bad").is_err());

    let _ = fs::remove_dir_all(dir);
}
