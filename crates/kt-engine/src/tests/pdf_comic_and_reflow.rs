//! PDF reflow (Flate streams/outlines/covers) and PDF comic detection/conversion/preview/split/merge tests.

use super::{kfx_audit::assert_kfx_spec_invariants, temp_dir};
use crate::books::{ConvertJob, convert, inspect_source};
use std::{fs, path::Path};
use uuid::Uuid;

#[test]
fn converts_pdf_reflow_with_flate_stream_outlines_and_embedded_cover() {
    use crate::kfx::KfxContainer;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write as _;

    let root = temp_dir("pdf-reflow");
    let pdf_path = root.join("paper.pdf");

    let cover_img = image::RgbImage::from_pixel(120, 180, image::Rgb([35, 85, 145]));
    let cover_jpg = crate::images::encode_opaque_jpeg_rgb(&cover_img, 85).unwrap();

    let stream_text = b"BT /F1 12 Tf 72 720 Td (Kaladin Stormblessed walked across Roshar in melancholy yet remained tenacious.) Tj 0 -30 Td (Later, Kaladin Stormblessed met Dalinar Kholin about the ubiquitous storm and ephemeral silence.) Tj 0 -30 Td (Even Kaladin Stormblessed knew Dalinar Kholin was magnanimous and sagacious.) Tj ET";
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(stream_text).unwrap();
    let flate_stream = encoder.finish().unwrap();

    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    pdf.extend_from_slice(b"1 0 obj << /Type /Catalog /Pages 2 0 R /Outlines 8 0 R >> endobj\n");
    pdf.extend_from_slice(
        b"2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >> endobj\n",
    );
    pdf.extend_from_slice(
        b"3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /XObject << /Im0 5 0 R >> >> >> endobj\n",
    );
    pdf.extend_from_slice(
        format!(
            "4 0 obj << /Filter /FlateDecode /Length {} >> stream\n",
            flate_stream.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&flate_stream);
    pdf.extend_from_slice(b"\nendstream endobj\n");
    pdf.extend_from_slice(
        format!(
            "5 0 obj << /Type /XObject /Subtype /Image /Width 120 /Height 180 /Filter /DCTDecode /Length {} >> stream\n",
            cover_jpg.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&cover_jpg);
    pdf.extend_from_slice(b"\nendstream endobj\n");
    pdf.extend_from_slice(
        b"6 0 obj << /Title (Stormlight Paper) /Author (Brandon Sanderson) >> endobj\n",
    );
    pdf.extend_from_slice(b"8 0 obj << /Type /Outlines /First 9 0 R >> endobj\n");
    pdf.extend_from_slice(b"9 0 obj << /Title (Chapter One) /Dest [3 0 R /Fit] >> endobj\n");
    pdf.extend_from_slice(b"trailer << /Root 1 0 R /Info 6 0 R >>\n%%EOF\n");
    fs::write(&pdf_path, &pdf).unwrap();

    // Inspect should extract embedded JPEG cover from Page 1
    let info = inspect_source(&pdf_path, &root.join("insp")).unwrap();
    assert_eq!(info.title, "Stormlight Paper");
    assert!(!info.cover.is_empty());
    assert!(Path::new(&info.cover).is_file());

    // Reflow mode should compile /FlateDecode text into Enhanced-Typesetting Reflowable KFX + sidecars
    let reflow_out = root.join("out-reflow");
    let res = convert(
        &ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: pdf_path.clone(),
            title: info.title.clone(),
            author: info.author.clone(),
            asin: "B09PDFRFL1".into(),
            pdf_reflow: true,
            auto_generate_covers: true,
            ..Default::default()
        },
        &reflow_out,
        |_, _, _| {},
    )
    .unwrap();
    let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&kfx);
    assert!(
        reflow_out
            .join("sidecars/XRAY.entities.B09PDFRFL1.asc")
            .is_file()
    );
    assert!(
        reflow_out
            .join("sidecars/LanguageLayer.en.B09PDFRFL1.kll")
            .is_file()
    );

    // Print Replica mode (pdf_reflow: false) should ALSO emit lockscreen cover thumbnail sidecar
    let pr_out = root.join("out-pr");
    let pr_res = convert(
        &ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: pdf_path,
            title: info.title,
            author: info.author,
            asin: "B09PDFPR01".into(),
            pdf_reflow: false,
            auto_generate_covers: true,
            ..Default::default()
        },
        &pr_out,
        |_, _, _| {},
    )
    .unwrap();
    assert!(Path::new(&pr_res.output).is_file());
    assert!(
        pr_out
            .join("sidecars/thumbnail_B09PDFPR01_EBOK_portrait.jpg")
            .is_file()
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn pdf_comic_autodetects_converts_previews_splits_and_merges() {
    use crate::{
        images::{cbz_image_entries, encode_opaque_jpeg_rgb},
        ion::IonValue,
        kfx::KfxContainer,
        merger::merge_comic_chapters_to_cbz,
        preview::{ComicPreviewRequest, render_comic_page_preview},
        splitter::{SplitMode, split_comic_into_cbz_volumes},
    };
    use image::{Rgb, RgbImage};
    use kt_core::settings::ComicPanelMode;

    let root = temp_dir("pdf-comic-e2e");
    let pdf_path = root.join("Humble Space Saga Issue 01.pdf");

    let make_stream_obj = |extra_dict: &str, data: &[u8]| -> Vec<u8> {
        let mut v = format!("<< {extra_dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        v.extend_from_slice(data);
        v.extend_from_slice(b"\nendstream");
        v
    };
    let build_pdf = |objs: &[(u32, Vec<u8>)], root_id: u32, info_id: Option<u32>| -> Vec<u8> {
        let max_id = objs.iter().map(|(id, _)| *id).max().unwrap_or(0) as usize;
        let mut offsets = vec![0usize; max_id + 1];
        let mut out = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
        for (id, body) in objs {
            offsets[*id as usize] = out.len();
            out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref_off = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", max_id + 1).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for &off in &offsets[1..] {
            if off == 0 {
                out.extend_from_slice(b"0000000000 65535 f \n");
            } else {
                out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
            }
        }
        let info_part = info_id.map_or(String::new(), |i| format!(" /Info {i} 0 R"));
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root {root_id} 0 R{info_part} >>\nstartxref\n{xref_off}\n%%EOF\n",
                max_id + 1
            )
            .as_bytes(),
        );
        out
    };

    // Draw 6 distinct colorful 4-panel comic pages (600x900) so Guided View & LTR detection trigger.
    let palette: [[u8; 3]; 6] = [
        [210, 55, 55],
        [50, 175, 80],
        [55, 95, 215],
        [225, 165, 45],
        [175, 65, 200],
        [45, 180, 190],
    ];
    let mut objs: Vec<(u32, Vec<u8>)> = vec![
        (
            1,
            b"<< /Type /Catalog /Pages 2 0 R /Outlines 3 0 R >>".to_vec(),
        ),
        (
            2,
            b"<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 15 0 R] /Count 6 /MediaBox [0 0 600 900] >>"
                .to_vec(),
        ),
        (3, b"<< /Type /Outlines /First 4 0 R >>".to_vec()),
        (
            4,
            b"<< /Title (Issue 1: Opening) /Dest [10 0 R /Fit] /Next 5 0 R >>".to_vec(),
        ),
        (
            5,
            b"<< /Title (Issue 2: Climax) /Dest [13 0 R /Fit] >>".to_vec(),
        ),
        (
            6,
            b"<< /Title (Humble Space Saga) /Author (Fiona Artist) >>".to_vec(),
        ),
    ];

    for (i, &accent) in palette.iter().enumerate() {
        let mut img = RgbImage::from_pixel(600, 900, Rgb([255, 255, 255]));
        for (px, py, pw, ph) in [
            (30u32, 30u32, 255u32, 405u32),
            (315, 30, 255, 405),
            (30, 465, 255, 405),
            (315, 465, 255, 405),
        ] {
            for y in py..py + ph {
                for x in px..px + pw {
                    let border = x < px + 5 || x >= px + pw - 5 || y < py + 5 || y >= py + ph - 5;
                    img.put_pixel(
                        x,
                        y,
                        if border {
                            Rgb([10, 10, 10])
                        } else {
                            Rgb(accent)
                        },
                    );
                }
            }
        }
        let jpg = encode_opaque_jpeg_rgb(&img, 88).unwrap();
        let page_obj = 10 + i as u32;
        let content_obj = 20 + i as u32;
        let img_obj = 30 + i as u32;
        objs.push((
            page_obj,
            format!(
                "<< /Type /Page /Parent 2 0 R /Contents {content_obj} 0 R /Resources << /XObject << /Im0 {img_obj} 0 R >> >> >>"
            )
            .into_bytes(),
        ));
        objs.push((
            content_obj,
            make_stream_obj("", b"q 600 0 0 900 0 0 cm /Im0 Do Q"),
        ));
        objs.push((
            img_obj,
            make_stream_obj(
                "/Type /XObject /Subtype /Image /Width 600 /Height 900 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                &jpg,
            ),
        ));
    }

    let pdf_bytes = build_pdf(&objs, 1, Some(6));
    fs::write(&pdf_path, &pdf_bytes).unwrap();

    // 1. Inspect auto-detects comic PDF, direction, page count, and cover JPEG
    let info = inspect_source(&pdf_path, &root.join("insp")).unwrap();
    assert_eq!(info.kind, "comic");
    assert!(info.pdf_detected_comic);
    assert_eq!(info.pages, 6);
    assert_eq!(info.direction, "ltr");
    assert_eq!(info.title, "Humble Space Saga");
    assert_eq!(info.author, "Fiona Artist");
    assert!(!info.cover.is_empty());
    assert!(Path::new(&info.cover).is_file());

    // 2. Convert with pdf_comic: true -> valid Comic KFX with Guided View & PDF outline chapters
    let out_dir = root.join("out");
    let comic_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: pdf_path.clone(),
        title: info.title.clone(),
        author: info.author.clone(),
        direction: info.direction.clone(),
        compress: true,
        panel_mode: ComicPanelMode::GuidedView,
        pdf_comic: true,
        ..Default::default()
    };
    let comic_res = convert(&comic_job, &out_dir, |_, _, _| {}).unwrap();
    assert!(comic_res.validated);
    assert_eq!(comic_res.pages, 6);

    let feat_names = |kfx: &KfxContainer| -> Vec<String> {
        kfx.root_ion(585)
            .and_then(|f| f.field(590))
            .and_then(IonValue::as_list)
            .map(|list| {
                list.iter()
                    .filter_map(|e| e.field(492).and_then(IonValue::as_str).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let comic_kfx = KfxContainer::deserialize(&fs::read(&comic_res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&comic_kfx);
    let comic_feats = feat_names(&comic_kfx);
    assert!(
        comic_feats.iter().any(|f| f == "yj_non_pdf_fixed_layout"),
        "expected comic KFX feature, got {comic_feats:?}"
    );
    assert!(
        !comic_feats.iter().any(|f| f == "yj_pdf_support"),
        "comic PDF must not compile as Print Replica: {comic_feats:?}"
    );
    assert!(
        comic_feats.iter().any(|f| f == "yj_publisher_panels"),
        "expected Guided View panels on comic PDF, got {comic_feats:?}"
    );

    fn unwrap_ann(v: &IonValue) -> &IonValue {
        match v {
            IonValue::Annotated(_, inner) => inner.as_ref(),
            other => other,
        }
    }
    let mut toc_labels = Vec::new();
    if let Some(IonValue::List(orders)) = comic_kfx.root_ion(389) {
        for order in orders {
            if let Some(IonValue::List(containers)) = order.field(392) {
                for cont in containers {
                    let cont = unwrap_ann(cont);
                    if cont.field(235).and_then(IonValue::as_symbol) == Some(212)
                        && let Some(IonValue::List(units)) = cont.field(247)
                    {
                        for unit in units {
                            if let Some(lbl) = unwrap_ann(unit)
                                .field(241)
                                .and_then(|r| r.field(244))
                                .and_then(IonValue::as_str)
                            {
                                toc_labels.push(lbl.to_owned());
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!(toc_labels, vec!["Issue 1: Opening", "Issue 2: Climax"]);

    // 3. Live preview renders page 0 and page 3 of the comic PDF
    let prev0 = render_comic_page_preview(
        &pdf_path,
        &ComicPreviewRequest {
            page_index: 0,
            rtl: false,
            panel_mode: ComicPanelMode::GuidedView,
            apply_filters: true,
            show_panel_boxes: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(prev0.page_index, 0);
    assert_eq!(prev0.total_pages, 6);
    assert!(prev0.preview_jpeg.starts_with(&[0xFF, 0xD8, 0xFF]));

    let prev3 = render_comic_page_preview(
        &pdf_path,
        &ComicPreviewRequest {
            page_index: 3,
            rtl: false,
            panel_mode: ComicPanelMode::GuidedView,
            apply_filters: true,
            show_panel_boxes: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(prev3.page_index, 3);
    assert_eq!(prev3.total_pages, 6);
    assert!(prev3.preview_jpeg.starts_with(&[0xFF, 0xD8, 0xFF]));
    assert_ne!(prev0.preview_jpeg, prev3.preview_jpeg);

    // 4. Splitter splits the 6-page comic PDF into two 3-page CBZ volumes
    let split_res = split_comic_into_cbz_volumes(
        &pdf_path,
        &root.join("split"),
        "Humble Space Saga",
        SplitMode::MaxPages(3),
        0,
        0,
        None,
        |_, _| {},
    )
    .unwrap();
    assert_eq!(split_res.output_paths.len(), 2);
    assert_eq!(split_res.part_page_counts, vec![3, 3]);
    for part in &split_res.output_paths {
        assert!(part.is_file());
        assert_eq!(cbz_image_entries(part).unwrap().len(), 3);
    }

    // 5. Merger merges two 6-page comic PDFs into one 12-page multi-chapter CBZ
    let pdf_path2 = root.join("Humble Space Saga Issue 02.pdf");
    fs::copy(&pdf_path, &pdf_path2).unwrap();
    let merged_cbz = root.join("Humble Space Saga Omnibus.cbz");
    let merged_pages = merge_comic_chapters_to_cbz(
        &[pdf_path.clone(), pdf_path2],
        &merged_cbz,
        "Humble Space Saga Omnibus",
        "Fiona Artist",
        Some("Humble Space Saga"),
        Some("1"),
        "ltr",
        |_, _| {},
    )
    .unwrap();
    assert_eq!(merged_pages, 12);
    let merged_entries = cbz_image_entries(&merged_cbz).unwrap();
    assert_eq!(merged_entries.len(), 12);
    assert!(merged_entries[0].starts_with("001 - "));
    assert!(merged_entries[6].starts_with("002 - "));

    // 6. Toggling pdf_comic: false on the same PDF busts cache and outputs Print Replica
    let mut pr_job = comic_job;
    pr_job.pdf_comic = false;
    let pr_res = convert(&pr_job, &out_dir, |_, _, _| {}).unwrap();
    assert!(!pr_res.cached, "toggling pdf_comic must bust cache");
    assert_ne!(pr_res.fingerprint, comic_res.fingerprint);
    assert_eq!(pr_res.pages, 6);
    let pr_kfx = KfxContainer::deserialize(&fs::read(&pr_res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&pr_kfx);
    let pr_feats = feat_names(&pr_kfx);
    assert!(
        pr_feats.iter().any(|f| f == "yj_pdf_support"),
        "expected Print Replica yj_pdf_support feature when pdf_comic=false, got {pr_feats:?}"
    );
    assert!(
        !pr_feats.iter().any(|f| f == "yj_pdf_backed_fixed_layout"),
        "Print Replica must not emit unsupported yj_pdf_backed_fixed_layout: {pr_feats:?}"
    );
    assert!(!pr_feats.iter().any(|f| f == "yj_non_pdf_fixed_layout"));

    let _ = fs::remove_dir_all(root);
}
