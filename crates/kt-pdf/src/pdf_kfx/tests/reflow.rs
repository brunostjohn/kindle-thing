use crate::pdf_kfx::extract_pdf_text_as_book;
use flate2::{Compression, write::ZlibEncoder};
use std::{collections::HashMap, fs, io::Write as _};
use uuid::Uuid;

fn zlib(data: &[u8]) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

#[test]
fn parallel_reflow_extraction_preserves_order_over_twenty_four_pages() {
    let dir = std::env::temp_dir().join(format!("kindle-pdf-par-reflow-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let pdf_path = dir.join("parallel_reflow.pdf");

    let total_pages = 24u32;
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets: HashMap<u32, usize> = HashMap::new();

    let mut push_obj = |pdf: &mut Vec<u8>, num: u32, body: &[u8]| {
        offsets.insert(num, pdf.len());
        pdf.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    };

    push_obj(&mut pdf, 1, b"<< /Type /Catalog /Pages 2 0 R >>");
    let kids: String = (0..total_pages)
        .map(|i| format!("{} 0 R", 10 + i))
        .collect::<Vec<_>>()
        .join(" ");
    push_obj(
        &mut pdf,
        2,
        format!("<< /Type /Pages /Kids [{kids}] /Count {total_pages} /MediaBox [0 0 612 792] >>")
            .as_bytes(),
    );
    push_obj(
        &mut pdf,
        3,
        b"<< /Title (Parallel Book) /Author (Test Author) >>",
    );

    for i in 0..total_pages {
        let page_obj = 10 + i;
        let content_obj = 100 + i;
        push_obj(
            &mut pdf,
            page_obj,
            format!("<< /Type /Page /Parent 2 0 R /Contents {content_obj} 0 R >>").as_bytes(),
        );
        let raw_cs = if i % 3 == 2 {
            format!(
                "BT /F1 12 Tf 72 720 Td [<FEFF0050006100670065> -250 ({:02} narrative text.)] TJ ET",
                i + 1
            )
        } else {
            format!(
                "BT /F1 12 Tf 72 720 Td (Page {:02} narrative text for parallel extraction.) Tj ET",
                i + 1
            )
        };
        if i % 2 == 0 {
            let comp = zlib(raw_cs.as_bytes());
            let mut stream_body = format!(
                "<< /Filter /FlateDecode /Length {} >>\nstream\n",
                comp.len()
            )
            .into_bytes();
            stream_body.extend_from_slice(&comp);
            stream_body.extend_from_slice(b"\nendstream");
            push_obj(&mut pdf, content_obj, &stream_body);
        } else {
            let mut stream_body = format!("<< /Length {} >>\nstream\n", raw_cs.len()).into_bytes();
            stream_body.extend_from_slice(raw_cs.as_bytes());
            stream_body.extend_from_slice(b"\nendstream");
            push_obj(&mut pdf, content_obj, &stream_body);
        }
    }

    let max_num = 100 + total_pages - 1;
    let xref_off = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", max_num + 1).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for num in 1..=max_num {
        if let Some(&off) = offsets.get(&num) {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        } else {
            pdf.extend_from_slice(b"0000000000 65535 f \n");
        }
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R /Info 3 0 R >>\nstartxref\n{xref_off}\n%%EOF\n",
            max_num + 1
        )
        .as_bytes(),
    );
    fs::write(&pdf_path, &pdf).unwrap();

    let book = extract_pdf_text_as_book(&pdf_path, "Fallback").unwrap();
    assert_eq!(book.title, "Parallel Book");
    assert_eq!(book.chapters.len(), 3); // 24 pages in 10-page chunks: 1-10, 11-20, 21-24
    let combined: String = book
        .chapters
        .iter()
        .map(|c| c.body_xhtml.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let mut last_pos = 0usize;
    for i in 1..=total_pages {
        let needle = format!("Page {i:02}");
        let pos = combined[last_pos..]
            .find(&needle)
            .unwrap_or_else(|| panic!("missing {needle} in exact order"));
        last_pos += pos + needle.len();
    }

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn reflow_reconstructs_paragraphs_strips_headers_folios_dehyphenates_and_embeds_figures() {
    let dir = std::env::temp_dir().join(format!("kindle-pdf-reflow-hw6-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let pdf_path = dir.join("academic_torture.pdf");

    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets: HashMap<u32, usize> = HashMap::new();
    let mut push_obj = |pdf: &mut Vec<u8>, num: u32, body: &[u8]| {
        offsets.insert(num, pdf.len());
        pdf.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    };

    push_obj(
        &mut pdf,
        1,
        b"<< /Type /Catalog /Pages 2 0 R /Outlines 30 0 R >>",
    );
    push_obj(
        &mut pdf,
        2,
        b"<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R] /Count 4 /MediaBox [0 0 612 792] >>",
    );
    push_obj(
        &mut pdf,
        3,
        b"<< /Title (Reflow Torture Monograph) /Author (Dr. Elena Vance) >>",
    );
    push_obj(
        &mut pdf,
        4,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman >>",
    );
    push_obj(
        &mut pdf,
        5,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Times-Bold >>",
    );
    push_obj(
        &mut pdf,
        6,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Times-Italic >>",
    );

    // Embedded 120x90 Flate RGB figure XObject (obj 7)
    let mut rgb_raw = vec![0u8; 120 * 90 * 3];
    for (idx, px) in rgb_raw.as_chunks_mut::<3>().0.iter_mut().enumerate() {
        px[0] = (idx % 251) as u8;
        px[1] = 120;
        px[2] = 200;
    }
    let img_comp = zlib(&rgb_raw);
    let mut img_obj = format!(
        "<< /Type /XObject /Subtype /Image /Width 120 /Height 90 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
        img_comp.len()
    )
    .into_bytes();
    img_obj.extend_from_slice(&img_comp);
    img_obj.extend_from_slice(b"\nendstream");
    push_obj(&mut pdf, 7, &img_obj);

    let p1 = concat!(
        "BT /F3 9 Tf 72 756 Td (Vance & Sterling - Reflow Torture Monograph) Tj ET\n",
        "BT /F2 14 Tf 72 716 Td (2. Hierarchical Layout Trees and Figure Placement) Tj ET\n",
        "BT /F1 11 Tf 72 692 Td (Structured containers decode multi-col-) Tj ET\n",
        "BT /F1 11 Tf 72 677 Td (umn text occu-) Tj ET\n",
        "BT /F1 11 Tf 72 662 Td (pying Re-) Tj ET\n",
        "BT /F1 11 Tf 72 647 Td (flowable pages cleanly.) Tj ET\n",
        "q 240 0 0 180 186 450 cm /Im0 Do Q\n",
        "BT /F3 9.5 Tf 150 432 Td (Figure 1: Four-stage layout pipeline.) Tj ET\n",
        "BT /F1 11 Tf 72 404 Td (Running headers and folio numerals) Tj ET\n",
        "BT /F1 10 Tf 296 42 Td (- 1 -) Tj ET\n",
    );
    let p2 = concat!(
        "BT /F3 9 Tf 72 756 Td (Vance & Sterling - Reflow Torture Monograph) Tj ET\n",
        "BT /F1 11 Tf 72 716 Td (are stripped seamlessly across page boundaries.) Tj ET\n",
        "BT /F2 14 Tf 72 680 Td (2.1 Table Preservation and Mathematical Typesetting) Tj ET\n",
        "BT /F1 11 Tf 72 656 Td (First paragraph under subheading with normal margin and long line width to test indent breaks.) Tj ET\n",
        "BT /F1 11 Tf 96 641 Td (Second paragraph signaled strictly by first-line indent.) Tj ET\n",
        "BT /F2 12 Tf 72 612 Td (2.1.1 Nested Subsection Heading) Tj ET\n",
        "BT /F1 11 Tf 72 590 Td (Body prose inside nested subsection.) Tj ET\n",
        "BT /F1 10 Tf 296 42 Td (- 2 -) Tj ET\n",
    );
    let p3 = concat!(
        "BT /F3 9 Tf 72 756 Td (Vance & Sterling - Reflow Torture Monograph) Tj ET\n",
        "BT /F2 14 Tf 54 716 Td (3. Two-Column Layout) Tj ET\n",
        "BT /F1 11 Tf 54 680 Td (LEFT_ONE alpha beta gamma) Tj ET\n",
        "BT /F1 11 Tf 54 665 Td (LEFT_TWO delta epsilon zeta) Tj ET\n",
        "BT /F1 11 Tf 54 650 Td (LEFT_THREE eta theta iota) Tj ET\n",
        "BT /F1 11 Tf 54 635 Td (LEFT_FOUR kappa lambda mu) Tj ET\n",
        "BT /F1 11 Tf 54 620 Td (LEFT_FIVE nu xi omicron) Tj ET\n",
        "BT /F1 11 Tf 54 605 Td (LEFT_SIX pi rho sigma.) Tj ET\n",
        "BT /F1 11 Tf 330 680 Td (RIGHT_ONE tau upsilon phi) Tj ET\n",
        "BT /F1 11 Tf 330 665 Td (RIGHT_TWO chi psi omega) Tj ET\n",
        "BT /F1 11 Tf 330 650 Td (RIGHT_THREE first second) Tj ET\n",
        "BT /F1 11 Tf 330 635 Td (RIGHT_FOUR third fourth) Tj ET\n",
        "BT /F1 11 Tf 330 620 Td (RIGHT_FIVE fifth sixth) Tj ET\n",
        "BT /F1 11 Tf 330 605 Td (RIGHT_SIX seventh eighth.) Tj ET\n",
        "BT /F1 10 Tf 280 42 Td (Page 3 of 4) Tj ET\n",
    );
    let p4 = concat!(
        "BT /F3 9 Tf 72 756 Td (Vance & Sterling - Reflow Torture Monograph) Tj ET\n",
        "BT /F1 11 Tf 72 716 Td (Closing remarks on page four.) Tj ET\n",
        "BT /F1 11 Tf 72 701 Td (Still part) Tj 60 0 Td (of the closing) Tj 80 0 Td (remarks paragraph.) Tj ET\n",
        "BT /F1 10 Tf 296 42 Td (iv) Tj ET\n",
    );

    for (idx, content) in [p1, p2, p3, p4].iter().enumerate() {
        let page_obj = 10 + idx as u32;
        let cs_obj = 20 + idx as u32;
        let res = if idx == 0 {
            "<< /Font << /F1 4 0 R /F2 5 0 R /F3 6 0 R >> /XObject << /Im0 7 0 R >> >>"
        } else {
            "<< /Font << /F1 4 0 R /F2 5 0 R /F3 6 0 R >> >>"
        };
        push_obj(
            &mut pdf,
            page_obj,
            format!("<< /Type /Page /Parent 2 0 R /Resources {res} /Contents {cs_obj} 0 R >>")
                .as_bytes(),
        );
        let comp = zlib(content.as_bytes());
        let mut body = format!(
            "<< /Filter /FlateDecode /Length {} >>\nstream\n",
            comp.len()
        )
        .into_bytes();
        body.extend_from_slice(&comp);
        body.extend_from_slice(b"\nendstream");
        push_obj(&mut pdf, cs_obj, &body);
    }

    push_obj(
        &mut pdf,
        30,
        b"<< /Type /Outlines /First 31 0 R /Last 32 0 R /Count 2 >>",
    );
    push_obj(
        &mut pdf,
        31,
        b"<< /Title (2. Hierarchical Layout Trees) /Parent 30 0 R /Next 32 0 R /Dest [10 0 R /Fit] >>",
    );
    push_obj(
        &mut pdf,
        32,
        b"<< /Title (3. Two-Column Layout) /Parent 30 0 R /Prev 31 0 R /Dest [12 0 R /Fit] >>",
    );

    let max_num = 32u32;
    let xref_off = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", max_num + 1).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for num in 1..=max_num {
        if let Some(&off) = offsets.get(&num) {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        } else {
            pdf.extend_from_slice(b"0000000000 65535 f \n");
        }
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R /Info 3 0 R >>\nstartxref\n{xref_off}\n%%EOF\n",
            max_num + 1
        )
        .as_bytes(),
    );
    fs::write(&pdf_path, &pdf).unwrap();

    let book = extract_pdf_text_as_book(&pdf_path, "Fallback").unwrap();
    assert_eq!(book.chapters.len(), 2);

    let ch1 = &book.chapters[0].body_xhtml;
    let ch2 = &book.chapters[1].body_xhtml;
    let all_xhtml = format!("{ch1}\n{ch2}");

    assert!(
        !all_xhtml.contains("Vance &amp; Sterling"),
        "running header leaked:\n{all_xhtml}"
    );
    assert!(!all_xhtml.contains("- 1 -"), "folio 1 leaked:\n{all_xhtml}");
    assert!(!all_xhtml.contains("- 2 -"), "folio 2 leaked:\n{all_xhtml}");
    assert!(
        !all_xhtml.contains("Page 3 of 4"),
        "folio 3 leaked:\n{all_xhtml}"
    );
    assert!(
        !all_xhtml.contains("<p>iv</p>"),
        "roman folio leaked:\n{all_xhtml}"
    );

    assert!(
        ch1.contains("<h1>2. Hierarchical Layout Trees and Figure Placement</h1>"),
        "expected promoted fuller <h1>:\n{ch1}"
    );
    assert_eq!(
        ch1.matches("Hierarchical Layout Trees").count(),
        1,
        "chapter heading must not be duplicated:\n{ch1}"
    );

    assert!(
        ch1.contains("<p class=\"chapter-lead\">Structured containers decode multi-column text occupying Reflowable pages cleanly.</p>"),
        "expected dehyphenated merged paragraph:\n{ch1}"
    );

    assert!(
        ch1.contains("<figure><img src=\"images/pdf_fig_0_0.jpg\" alt=\"Figure 1: Four-stage layout pipeline.\"/><figcaption>Figure 1: Four-stage layout pipeline.</figcaption></figure>"),
        "expected embedded <figure> with <figcaption>:\n{ch1}"
    );
    assert!(
        book.images
            .iter()
            .any(|img| img.href == "images/pdf_fig_0_0.jpg" && !img.bytes.is_empty()),
        "missing extracted figure bytes in book.images"
    );
    assert!(
        book.cover_href.is_none(),
        "interior figure must not be stolen as book cover"
    );

    assert!(
        ch1.contains("<p>Running headers and folio numerals are stripped seamlessly across page boundaries.</p>"),
        "expected cross-page merged sentence:\n{ch1}"
    );

    assert!(
        ch1.contains("<h2>2.1 Table Preservation and Mathematical Typesetting</h2>"),
        "expected <h2> subheading:\n{ch1}"
    );
    assert!(
        ch1.contains("<p>Second paragraph signaled strictly by first-line indent.</p>"),
        "expected indent paragraph break:\n{ch1}"
    );
    assert!(
        ch1.contains("<h3>2.1.1 Nested Subsection Heading</h3>"),
        "expected <h3> sub-subheading:\n{ch1}"
    );

    let left_end = ch2.find("LEFT_SIX").expect("missing LEFT_SIX");
    let right_start = ch2.find("RIGHT_ONE").expect("missing RIGHT_ONE");
    assert!(
        left_end < right_start,
        "two-column layout must read left column before right column:\n{ch2}"
    );
    assert!(
        ch2.contains("Still part of the closing remarks paragraph."),
        "same-baseline multi-span Tj calls must join with spaces:\n{ch2}"
    );

    let _ = fs::remove_dir_all(dir);
}
