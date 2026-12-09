use crate::{
    pdf_kfx::{inspect_pdf, parse_pdf_bytes},
    pdf_lowlevel::{
        PdfDictIter, PdfFileIndex, apply_pdf_predictor_in_place, find_subslice, pdf_dict_get,
        predictor::{apply_pdf_predictor, paeth_predictor},
        rfind_subslice,
    },
};
use flate2::{Compression, write::ZlibEncoder};
use std::{fs, io::Write as _};
use uuid::Uuid;

#[test]
fn pdf_dict_iter_handles_nested_structures_and_last_key_wins() {
    let dict = "<< /Type /Page /MediaBox [0 0 612 792] /Title (Hello \\(World\\)) /Nested << /Type /Font /Sub [1 2 3] >> /Ref 12 0 R /Type /Pages >>";
    let entries: Vec<(&str, &str)> = PdfDictIter::new(dict).collect();
    assert_eq!(entries.len(), 6);
    assert_eq!(entries[0], ("/Type", "/Page"));
    assert_eq!(entries[1], ("/MediaBox", "[0 0 612 792]"));
    assert_eq!(entries[2], ("/Title", "(Hello \\(World\\))"));
    assert_eq!(entries[4], ("/Ref", "12 0 R"));
    assert_eq!(entries[5], ("/Type", "/Pages"));
    assert_eq!(pdf_dict_get(dict, "/Type"), Some("/Pages"));
    assert_eq!(pdf_dict_get(dict, "/Ref"), Some("12 0 R"));
    assert_eq!(pdf_dict_get(dict, "/Missing"), None);
}

#[test]
fn find_and_rfind_subslice_handle_edge_cases() {
    assert_eq!(find_subslice(b"aaab", b"aab"), Some(1));
    assert_eq!(rfind_subslice(b"aaab", b"aab"), Some(1));
    assert_eq!(find_subslice(b"ababa", b"aba"), Some(0));
    assert_eq!(rfind_subslice(b"ababa", b"aba"), Some(2));
    assert_eq!(find_subslice(b"hello", b"h"), Some(0));
    assert_eq!(rfind_subslice(b"hello", b"l"), Some(3));
    assert_eq!(find_subslice(b"abc", b"abcd"), None);
    assert_eq!(rfind_subslice(b"abc", b"abcd"), None);
    assert_eq!(find_subslice(b"abc", b""), None);
    assert_eq!(rfind_subslice(b"abc", b""), None);
}

#[test]
fn apply_pdf_predictor_in_place_reverses_all_png_filters_and_tiff2() {
    let cols = 7usize;
    let colors = 3usize;
    let bpc = 8usize;
    let row_bytes = cols * colors;
    let rows = 5usize;
    let mut original = Vec::with_capacity(row_bytes * rows);
    for r in 0..rows {
        for x in 0..row_bytes {
            original.push(((r * 53 + x * 17 + 11) & 0xFF) as u8);
        }
    }

    // Encode rows with filters 0 (None), 1 (Sub), 2 (Up), 3 (Average), 4 (Paeth)
    let mut encoded = Vec::with_capacity((row_bytes + 1) * rows);
    for r in 0..rows {
        let filter = r as u8;
        encoded.push(filter);
        let cur = &original[r * row_bytes..(r + 1) * row_bytes];
        let prev = if r > 0 {
            &original[(r - 1) * row_bytes..r * row_bytes]
        } else {
            &[]
        };
        for x in 0..row_bytes {
            let left = if x >= colors { cur[x - colors] } else { 0 };
            let up = if r > 0 { prev[x] } else { 0 };
            let up_left = if r > 0 && x >= colors {
                prev[x - colors]
            } else {
                0
            };
            let pred = match filter {
                0 => 0,
                1 => left,
                2 => up,
                3 => ((u16::from(left) + u16::from(up)) >> 1) as u8,
                4 => paeth_predictor(left, up, up_left),
                _ => 0,
            };
            encoded.push(cur[x].wrapping_sub(pred));
        }
    }

    let via_copy = apply_pdf_predictor(&encoded, 15, colors, bpc, cols, 64 * 1024).unwrap();
    assert_eq!(via_copy, original);
    apply_pdf_predictor_in_place(&mut encoded, 15, cols, colors, bpc).unwrap();
    assert_eq!(encoded, original);

    // Also test row 0 with Average (3) and Paeth (4) explicitly
    for f0 in [3u8, 4u8] {
        let mut single = Vec::with_capacity(row_bytes + 1);
        single.push(f0);
        let cur = &original[..row_bytes];
        for x in 0..row_bytes {
            let left = if x >= colors { cur[x - colors] } else { 0 };
            let pred = if f0 == 3 {
                left >> 1
            } else {
                paeth_predictor(left, 0, 0)
            };
            single.push(cur[x].wrapping_sub(pred));
        }
        apply_pdf_predictor_in_place(&mut single, 15, cols, colors, bpc).unwrap();
        assert_eq!(single, cur, "row-0 PNG filter {f0} mismatch");
    }

    // Test TIFF Predictor 2 (8-bpc RGB)
    let mut tiff8 = original.clone();
    for r in 0..rows {
        let row = &mut tiff8[r * row_bytes..(r + 1) * row_bytes];
        for x in (colors..row_bytes).rev() {
            row[x] = row[x].wrapping_sub(row[x - colors]);
        }
    }
    apply_pdf_predictor_in_place(&mut tiff8, 2, cols, colors, 8).unwrap();
    assert_eq!(tiff8, original);
}

#[test]
fn seeking_xref_stream_with_png_up_predictor_objstm_and_prev_update() {
    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    fn png_up_encode(raw: &[u8], cols: usize) -> Vec<u8> {
        let rows = raw.len() / cols;
        let mut out = Vec::with_capacity((cols + 1) * rows);
        for r in 0..rows {
            out.push(2u8); // PNG Up filter
            let cur = &raw[r * cols..(r + 1) * cols];
            if r == 0 {
                out.extend_from_slice(cur);
            } else {
                let prev = &raw[(r - 1) * cols..r * cols];
                for (c, p) in cur.iter().zip(prev.iter()) {
                    out.push(c.wrapping_sub(*p));
                }
            }
        }
        out
    }

    fn encode_xref_entry(t: u8, f1: u32, f2: u8) -> [u8; 5] {
        let b = f1.to_be_bytes();
        [t, b[1], b[2], b[3], f2]
    }

    let dir = std::env::temp_dir().join(format!("kindle-pdf-xref15-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let pdf_path = dir.join("xref15_incremental.pdf");

    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n");

    // Revision 1: pack Catalog (1), Pages (2), Info (6), Page1 (10), Page2 (11) in /ObjStm 50
    let embedded = [
        (1u32, "<< /Type /Catalog /Pages 2 0 R >>"),
        (
            2u32,
            "<< /Type /Pages /Kids [10 0 R 11 0 R] /Count 2 /MediaBox [0 0 600 800] >>",
        ),
        (6u32, "<< /Title (Draft Title) /Author (Original Author) >>"),
        (10u32, "<< /Type /Page /Parent 2 0 R >>"),
        (11u32, "<< /Type /Page /Parent 2 0 R /Rotate 90 >>"),
    ];
    let mut hdr = String::new();
    let mut body = Vec::new();
    for (num, txt) in embedded {
        let rel = body.len();
        hdr.push_str(&format!("{num} {rel} "));
        body.extend_from_slice(txt.as_bytes());
        body.push(b'\n');
    }
    let first = hdr.len();
    let mut objstm_plain = hdr.into_bytes();
    objstm_plain.extend_from_slice(&body);
    let objstm_comp = zlib(&objstm_plain);

    let obj50_off = pdf.len() as u32;
    pdf.extend_from_slice(
        format!(
            "50 0 obj\n<< /Type /ObjStm /N {} /First {first} /Filter /FlateDecode /Length {} >>\nstream\n",
            embedded.len(),
            objstm_comp.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&objstm_comp);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");

    // Revision 1 /Type /XRef stream (obj 60) with PNG Up predictor (/Predictor 12 /Columns 5)
    let xref1_off = pdf.len() as u32;
    let mut xref1_raw = Vec::new();
    xref1_raw.extend_from_slice(&encode_xref_entry(2, 50, 0));
    xref1_raw.extend_from_slice(&encode_xref_entry(2, 50, 1));
    xref1_raw.extend_from_slice(&encode_xref_entry(2, 50, 2));
    xref1_raw.extend_from_slice(&encode_xref_entry(2, 50, 3));
    xref1_raw.extend_from_slice(&encode_xref_entry(2, 50, 4));
    xref1_raw.extend_from_slice(&encode_xref_entry(1, obj50_off, 0));
    xref1_raw.extend_from_slice(&encode_xref_entry(1, xref1_off, 0));
    let xref1_comp = zlib(&png_up_encode(&xref1_raw, 5));

    pdf.extend_from_slice(
        format!(
            "60 0 obj\n<< /Type /XRef /Size 61 /W [1 3 1] /Index [1 2 6 1 10 2 50 1 60 1] /Root 1 0 R /Info 6 0 R /Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 5 >> /Length {} >>\nstream\n",
            xref1_comp.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&xref1_comp);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    pdf.extend_from_slice(format!("startxref\n{xref1_off}\n%%EOF\n").as_bytes());

    // Revision 2 (incremental update): update Pages (2) to 3 kids, update Info (6), add Page3 (12)
    let obj2_rev2_off = pdf.len() as u32;
    pdf.extend_from_slice(
        b"2 0 obj\n<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R] /Count 3 /MediaBox [0 0 600 800] >>\nendobj\n",
    );
    let obj6_rev2_off = pdf.len() as u32;
    pdf.extend_from_slice(
        b"6 0 obj\n<< /Title (Final Revised Title) /Author (Updated Author) >>\nendobj\n",
    );
    let obj12_rev2_off = pdf.len() as u32;
    pdf.extend_from_slice(
        b"12 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 700] >>\nendobj\n",
    );

    let xref2_off = pdf.len() as u32;
    let mut xref2_raw = Vec::new();
    xref2_raw.extend_from_slice(&encode_xref_entry(1, obj2_rev2_off, 0));
    xref2_raw.extend_from_slice(&encode_xref_entry(1, obj6_rev2_off, 0));
    xref2_raw.extend_from_slice(&encode_xref_entry(1, obj12_rev2_off, 0));
    xref2_raw.extend_from_slice(&encode_xref_entry(1, xref2_off, 0));
    let xref2_comp = zlib(&png_up_encode(&xref2_raw, 5));
    pdf.extend_from_slice(
        format!(
            "61 0 obj\n<< /Type /XRef /Size 62 /W [1 3 1] /Index [2 1 6 1 12 1 61 1] /Prev {xref1_off} /Root 1 0 R /Info 6 0 R /Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 5 >> /Length {} >>\nstream\n",
            xref2_comp.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&xref2_comp);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    pdf.extend_from_slice(format!("startxref\n{xref2_off}\n%%EOF\n").as_bytes());

    fs::write(&pdf_path, &pdf).unwrap();

    // Must use the fast Seeking backend (NOT InMemory fallback)!
    let index = PdfFileIndex::open(&pdf_path).unwrap();
    assert!(
        index.is_seeking_backend(),
        "spec-compliant PDF 1.5 XRef stream must use Seeking backend"
    );
    assert!(!index.is_encrypted());

    let meta = inspect_pdf(&pdf_path, "Fallback").unwrap();
    assert_eq!(meta.title, "Final Revised Title");
    assert_eq!(meta.author, "Updated Author");
    assert_eq!(meta.page_count, 3);
    assert_eq!(
        (meta.pages[0].width_pt, meta.pages[0].height_pt),
        (600.0, 800.0)
    );
    assert_eq!(
        (meta.pages[1].width_pt, meta.pages[1].height_pt),
        (800.0, 600.0)
    );
    assert_eq!(
        (meta.pages[2].width_pt, meta.pages[2].height_pt),
        (500.0, 700.0)
    );

    let byte_meta = parse_pdf_bytes(&pdf, "Fallback").unwrap();
    assert_eq!(byte_meta.title, meta.title);
    assert_eq!(byte_meta.pages, meta.pages);

    let _ = fs::remove_dir_all(dir);
}
