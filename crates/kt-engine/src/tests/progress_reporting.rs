//! Granular monotonic progress reporting tests across every conversion pipeline.

use super::{fixtures_dir, temp_dir};
use crate::books::{ConvertJob, convert};
use std::{fs, path::PathBuf};
use uuid::Uuid;

#[test]
fn comic_and_epub_conversion_emit_granular_monotonic_progress_to_100_percent() {
    let root = temp_dir("progress");

    // 1. Comic conversion emits granular monotonic progress across all phases up to 1.0
    let comic_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: fixtures_dir().join("comic-pages"),
        title: "Progress Comic".into(),
        author: "Author".into(),
        direction: "rtl".into(),
        compress: true,
        ..Default::default()
    };
    let mut comic_events: Vec<(String, String, f32)> = Vec::new();
    let comic_res = convert(&comic_job, &root.join("comic-out"), |stage, msg, p| {
        comic_events.push((stage.to_owned(), msg.to_owned(), p));
    })
    .unwrap();
    assert!(!comic_res.cached);
    assert!(
        comic_events.len() >= 8,
        "expected granular comic progress updates, got {comic_events:?}"
    );
    assert!(
        comic_events
            .iter()
            .any(|(_, m, _)| m.contains("Scanning original"))
    );
    assert!(
        comic_events
            .iter()
            .any(|(_, m, _)| m.contains("Preparing page"))
    );
    assert!(
        comic_events
            .iter()
            .any(|(_, m, _)| m.contains("Building the comic"))
    );
    for win in comic_events.windows(2) {
        assert!(
            win[1].2 >= win[0].2,
            "comic progress went backward: {:?} -> {:?}",
            win[0],
            win[1]
        );
    }
    assert!((comic_events.last().unwrap().2 - 1.0).abs() < 1e-5);

    // Cache hit sets cached=true
    let cached_res = convert(&comic_job, &root.join("comic-out"), |_, _, _| {}).unwrap();
    assert!(cached_res.cached);

    // 2. EPUB conversion emits granular monotonic progress across chapters up to 1.0
    let epub_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: fixtures_dir().join("ordinary-book.epub"),
        title: "Progress EPUB".into(),
        author: "Author".into(),
        direction: "ltr".into(),
        compress: true,
        ..Default::default()
    };
    let mut epub_events: Vec<(String, String, f32)> = Vec::new();
    convert(&epub_job, &root.join("epub-out"), |stage, msg, p| {
        epub_events.push((stage.to_owned(), msg.to_owned(), p));
    })
    .unwrap();
    assert!(
        epub_events.len() >= 6,
        "expected granular epub progress updates, got {epub_events:?}"
    );
    assert!(
        epub_events
            .iter()
            .any(|(_, m, _)| m.contains("Converting chapter"))
    );
    assert!(
        epub_events
            .iter()
            .any(|(_, m, _)| m.contains("Assembling reflowable KFX"))
    );
    for win in epub_events.windows(2) {
        assert!(
            win[1].2 >= win[0].2,
            "epub progress went backward: {:?} -> {:?}",
            win[0],
            win[1]
        );
    }
    assert!((epub_events.last().unwrap().2 - 1.0).abs() < 1e-5);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn every_conversion_pipeline_emits_granular_monotonic_progress() {
    let root = std::env::temp_dir().join(format!("kt-progress-vis-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();

    let assert_monotonic = |label: &str, events: &[(String, String, f32)]| {
        assert!(
            events.len() >= 5,
            "{label}: expected rich progress updates, got {events:?}"
        );
        for w in events.windows(2) {
            assert!(
                w[1].2 >= w[0].2,
                "{label}: progress moved backward: {:?} -> {:?}",
                w[0],
                w[1]
            );
        }
        assert!(
            (events.last().unwrap().2 - 1.0).abs() < 1e-5,
            "{label}: expected final progress 1.0, got {:?}",
            events.last()
        );
    };

    // 1. Reflowable EPUB (with chapters, sidecars, streaming KFX)
    let mut epub_events = Vec::new();
    let epub_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: fixtures_dir().join("ordinary-book.epub"),
        title: "Progress EPUB".into(),
        author: "Tester".into(),
        direction: "ltr".into(),
        compress: true,
        ..Default::default()
    };
    let epub_res = convert(&epub_job, &root.join("epub-out"), |st, msg, frac| {
        epub_events.push((st.to_owned(), msg.to_owned(), frac));
    })
    .unwrap();
    assert_monotonic("epub", &epub_events);
    assert!(
        epub_events
            .iter()
            .any(|(_, m, _)| m.contains("Converting chapter"))
    );
    assert!(
        epub_events
            .iter()
            .any(|(_, m, _)| m.contains("Finalizing chapter"))
    );
    assert!(
        epub_events
            .iter()
            .any(|(_, m, _)| m.contains("Streaming KFX"))
    );

    // 2. KFX passthrough
    let mut kfx_events = Vec::new();
    let kfx_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: PathBuf::from(&epub_res.output),
        title: "Progress KFX".into(),
        author: "Tester".into(),
        direction: "ltr".into(),
        compress: true,
        ..Default::default()
    };
    convert(&kfx_job, &root.join("kfx-out"), |st, msg, frac| {
        kfx_events.push((st.to_owned(), msg.to_owned(), frac));
    })
    .unwrap();
    assert_monotonic("kfx", &kfx_events);
    assert!(
        kfx_events
            .iter()
            .any(|(_, m, _)| m.contains("Checking KFX structure"))
    );
    assert!(
        kfx_events
            .iter()
            .any(|(_, m, _)| m.contains("Staging KFX book"))
    );

    // 3. Markdown document -> staged EPUB -> KFX
    let md_path = root.join("sample.md");
    fs::write(
        &md_path,
        "# Chapter One\n\nSome prose with *emphasis* and details.\n\n# Chapter Two\n\nMore content here.\n",
    )
    .unwrap();
    let mut doc_events = Vec::new();
    let doc_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: md_path,
        title: "Progress MD".into(),
        author: "Tester".into(),
        direction: "ltr".into(),
        compress: true,
        ..Default::default()
    };
    convert(&doc_job, &root.join("doc-out"), |st, msg, frac| {
        doc_events.push((st.to_owned(), msg.to_owned(), frac));
    })
    .unwrap();
    assert_monotonic("markdown", &doc_events);
    assert!(
        doc_events
            .iter()
            .any(|(_, m, _)| m.contains("Parsing Markdown"))
    );
    assert!(doc_events.iter().any(|(_, m, _)| m.contains("Staging")));
    assert!(
        doc_events
            .iter()
            .any(|(_, m, _)| m.contains("Streaming KFX"))
    );

    // 4. Synthetic 2-page PDF: both Print Replica AND Reflowable PDF modes
    let pdf_path = root.join("sample.pdf");
    let build_two_page_pdf = || -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"%PDF-1.4\n");
        let mut offs = Vec::new();
        let push_obj = |b: &mut Vec<u8>, o: &mut Vec<usize>, body: &str| {
            o.push(b.len());
            b.extend_from_slice(body.as_bytes());
        };
        push_obj(
            &mut buf,
            &mut offs,
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
        );
        push_obj(
            &mut buf,
            &mut offs,
            "2 0 obj\n<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>\nendobj\n",
        );
        push_obj(
            &mut buf,
            &mut offs,
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 7 0 R >> >> /Contents 4 0 R >>\nendobj\n",
        );
        let s1 = "BT /F1 12 Tf 72 720 Td (Chapter One: First page of synthetic PDF text.) Tj ET";
        push_obj(
            &mut buf,
            &mut offs,
            &format!(
                "4 0 obj\n<< /Length {} >>\nstream\n{s1}\nendstream\nendobj\n",
                s1.len()
            ),
        );
        push_obj(
            &mut buf,
            &mut offs,
            "5 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 7 0 R >> >> /Contents 6 0 R >>\nendobj\n",
        );
        let s2 =
            "BT /F1 12 Tf 72 720 Td (Second page of synthetic PDF text for reflowable mode.) Tj ET";
        push_obj(
            &mut buf,
            &mut offs,
            &format!(
                "6 0 obj\n<< /Length {} >>\nstream\n{s2}\nendstream\nendobj\n",
                s2.len()
            ),
        );
        push_obj(
            &mut buf,
            &mut offs,
            "7 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
        );
        let xref_pos = buf.len();
        buf.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offs.len() + 1).as_bytes(),
        );
        for o in &offs {
            buf.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        buf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
                offs.len() + 1
            )
            .as_bytes(),
        );
        buf
    };
    fs::write(&pdf_path, build_two_page_pdf()).unwrap();

    let mut pr_events = Vec::new();
    let pr_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: pdf_path.clone(),
        title: "Progress Print Replica".into(),
        author: "Tester".into(),
        direction: "ltr".into(),
        compress: true,
        pdf_comic: false,
        pdf_reflow: false,
        ..Default::default()
    };
    convert(&pr_job, &root.join("pr-out"), |st, msg, frac| {
        pr_events.push((st.to_owned(), msg.to_owned(), frac));
    })
    .unwrap();
    assert_monotonic("print_replica_pdf", &pr_events);
    assert!(
        pr_events
            .iter()
            .any(|(_, m, _)| m.contains("Rendering Print Replica"))
    );
    assert!(
        pr_events
            .iter()
            .any(|(_, m, _)| m.contains("Building Print Replica PDF"))
    );
    assert!(
        pr_events
            .iter()
            .any(|(_, m, _)| m.contains("Streaming Print Replica KFX"))
    );

    let mut rf_events = Vec::new();
    let rf_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: pdf_path,
        title: "Progress Reflow PDF".into(),
        author: "Tester".into(),
        direction: "ltr".into(),
        compress: true,
        pdf_comic: false,
        pdf_reflow: true,
        ..Default::default()
    };
    convert(&rf_job, &root.join("rf-out"), |st, msg, frac| {
        rf_events.push((st.to_owned(), msg.to_owned(), frac));
    })
    .unwrap();
    assert_monotonic("reflow_pdf", &rf_events);
    assert!(
        rf_events
            .iter()
            .any(|(_, m, _)| m.contains("Extracting PDF text"))
    );
    assert!(
        rf_events
            .iter()
            .any(|(_, m, _)| m.contains("Reconstructing PDF"))
    );
    assert!(
        rf_events
            .iter()
            .any(|(_, m, _)| m.contains("Streaming KFX"))
    );

    let _ = fs::remove_dir_all(root);
}
