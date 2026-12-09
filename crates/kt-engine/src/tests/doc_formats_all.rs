//! Full document-format matrix test (FB2, DOCX, ODT, MD, HTML, RTF, TXT, AZW, TeX, Org, AsciiDoc).

use super::{
    doc_formats_builders::{
        RICH_PROSE, kfx_feat_names, kfx_stories, kfx_styles, verify_docx, verify_fb2_and_fb2zip,
        verify_markdown_and_html, verify_odt,
    },
    kfx_audit::{assert_kfx_spec_invariants, ion_has_field, ion_has_field_sym},
    temp_dir,
};
use crate::{
    books::{ConvertJob, convert, inspect_source},
    images::encode_opaque_jpeg_rgb,
    kfx::KfxContainer,
};
use image::{Rgb, RgbImage};
use std::{fs, path::Path};
use uuid::Uuid;

fn b64_encode(data: &[u8]) -> String {
    const TBL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TBL[((n >> 18) & 63) as usize] as char);
        out.push(TBL[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TBL[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TBL[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn verify_rtf_txt_azw(root: &Path, jpg_bytes: &[u8]) {
    // 6. RTF (.rtf) -> \info metadata, \scaps, \footnote popup, \pict\jpegblip image
    let hex_jpg: String = jpg_bytes.iter().map(|b| format!("{b:02x}")).collect();
    let rtf_path = root.join("draft.rtf");
    fs::write(
        &rtf_path,
        format!(
            r#"{{\rtf1\ansi\deff0{{\info{{\title RTF Novel}}{{\author Clara Quill}}}}\fs36\b Chapter 1\b0\fs24\par {RICH_PROSE}{{\*\footnote RTF popup note.}}\par {{\scaps Small Caps Text}}\par {{\pict\jpegblip {hex_jpg}}}\par }}"#
        ),
    )
    .unwrap();
    let rtf_info = inspect_source(&rtf_path, &root.join("insp-rtf")).unwrap();
    assert_eq!(rtf_info.title, "RTF Novel");
    assert_eq!(rtf_info.author, "Clara Quill");
    let rtf_res = convert(
        &ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: rtf_path,
            title: rtf_info.title,
            author: rtf_info.author,
            ..Default::default()
        },
        &root.join("out-rtf"),
        |_, _, _| {},
    )
    .unwrap();
    let rtf_kfx = KfxContainer::deserialize(&fs::read(&rtf_res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&rtf_kfx);
    assert!(
        kfx_stories(&rtf_kfx)
            .iter()
            .any(|s| ion_has_field_sym(s, 616, 617))
    );
    assert!(rtf_kfx.entities.iter().any(|e| e.ftype == 164));

    // 7. Plain Text (.txt) -> Gutenberg header, chapter detection, drop caps, X-Ray + Word Wise
    let txt_path = root.join("gutenberg.txt");
    fs::write(
        &txt_path,
        format!(
            "Title: Plain Text Odyssey\nAuthor: Homer Classic\nLanguage: English\n\n*** START OF THE PROJECT GUTENBERG EBOOK ***\n\nCHAPTER 1\n\n{RICH_PROSE}\n\n***\n\nSecond scene paragraph.\n\nCHAPTER 2\n\nThe journey continued across the wide sea.\n\n*** END OF THE PROJECT GUTENBERG EBOOK ***\n"
        ),
    )
    .unwrap();
    let txt_info = inspect_source(&txt_path, &root.join("insp-txt")).unwrap();
    assert_eq!(txt_info.title, "Plain Text Odyssey");
    assert_eq!(txt_info.author, "Homer Classic");
    let txt_out = root.join("out-txt");
    let txt_res = convert(
        &ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: txt_path,
            title: txt_info.title,
            author: txt_info.author,
            asin: "B09TXTTST1".into(),
            ..Default::default()
        },
        &txt_out,
        |_, _, _| {},
    )
    .unwrap();
    let txt_kfx = KfxContainer::deserialize(&fs::read(&txt_res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&txt_kfx);
    assert!(kfx_styles(&txt_kfx).iter().any(|s| ion_has_field(s, 125)));
    assert!(
        txt_out
            .join("sidecars/XRAY.entities.B09TXTTST1.asc")
            .is_file()
    );
    assert!(
        txt_out
            .join("sidecars/LanguageLayer.en.B09TXTTST1.kll")
            .is_file()
    );

    // 8. AZW/MOBI sidecar parity -> book.kfx + X-Ray + Word Wise + Lockscreen Cover
    let azw_path = root.join("voyage.azw");
    {
        let html = format!(
            "<html><body><h1>Chapter 1</h1><p>{RICH_PROSE}</p><img recindex=\"00001\"/></body></html>"
        );
        let mut compressed = Vec::new();
        for chunk in html.as_bytes().chunks(8) {
            compressed.push(chunk.len() as u8);
            compressed.extend_from_slice(chunk);
        }
        let mut exth_body = Vec::new();
        let mut push_exth = |rtype: u32, val: &[u8]| {
            exth_body.extend_from_slice(&rtype.to_be_bytes());
            exth_body.extend_from_slice(&((8 + val.len()) as u32).to_be_bytes());
            exth_body.extend_from_slice(val);
        };
        push_exth(100, b"Jules Verne");
        push_exth(201, &0u32.to_be_bytes());
        push_exth(503, b"AZW Sidecar Test");
        let mut exth = Vec::new();
        exth.extend_from_slice(b"EXTH");
        exth.extend_from_slice(&((12 + exth_body.len()) as u32).to_be_bytes());
        exth.extend_from_slice(&3u32.to_be_bytes());
        exth.extend_from_slice(&exth_body);
        let mut rec0 = vec![0u8; 16 + 232];
        rec0[0..2].copy_from_slice(&2u16.to_be_bytes());
        rec0[4..8].copy_from_slice(&(html.len() as u32).to_be_bytes());
        rec0[8..10].copy_from_slice(&1u16.to_be_bytes());
        rec0[10..12].copy_from_slice(&4096u16.to_be_bytes());
        rec0[16..20].copy_from_slice(b"MOBI");
        rec0[20..24].copy_from_slice(&232u32.to_be_bytes());
        rec0[28..32].copy_from_slice(&65001u32.to_be_bytes());
        rec0[108..112].copy_from_slice(&2u32.to_be_bytes());
        rec0[128..132].copy_from_slice(&0x40u32.to_be_bytes());
        rec0.extend_from_slice(&exth);
        let records: [&[u8]; 3] = [&rec0, &compressed, jpg_bytes];
        let mut pdb = vec![0u8; 78 + records.len() * 8];
        pdb[0..8].copy_from_slice(b"AZWTest\0");
        pdb[76..78].copy_from_slice(&(records.len() as u16).to_be_bytes());
        let mut off = pdb.len() as u32;
        for (i, rec) in records.iter().enumerate() {
            let b = 78 + i * 8;
            pdb[b..b + 4].copy_from_slice(&off.to_be_bytes());
            off += rec.len() as u32;
        }
        for rec in records {
            pdb.extend_from_slice(rec);
        }
        fs::write(&azw_path, &pdb).unwrap();
    }
    let azw_out = root.join("out-azw");
    let azw_res = convert(
        &ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: azw_path,
            title: "AZW Sidecar Test".into(),
            author: "Jules Verne".into(),
            asin: "B09AZWTST1".into(),
            ..Default::default()
        },
        &azw_out,
        |_, _, _| {},
    )
    .unwrap();
    assert!(azw_res.output.ends_with("book.kfx"));
    assert_kfx_spec_invariants(
        &KfxContainer::deserialize(&fs::read(&azw_res.output).unwrap()).unwrap(),
    );
    assert!(
        azw_out
            .join("sidecars/thumbnail_B09AZWTST1_EBOK_portrait.jpg")
            .is_file()
    );
    assert!(
        azw_out
            .join("sidecars/XRAY.entities.B09AZWTST1.asc")
            .is_file()
    );
    assert!(
        azw_out
            .join("sidecars/LanguageLayer.en.B09AZWTST1.kll")
            .is_file()
    );
}

fn verify_tex_org_adoc(root: &Path) {
    // 9. LaTeX (.tex), Org-mode (.org), AsciiDoc (.adoc) -> MathML, popup footnotes, tables, auto-covers, X-Ray, Word Wise
    let tex_path = root.join("relativity.tex");
    fs::write(
        &tex_path,
        format!(
            "\\documentclass{{book}}\n\\title{{Relativity Notes}}\n\\author{{Albert Einstein}}\n\\begin{{document}}\n\\chapter{{Spacetime}}\n{RICH_PROSE} Energy satisfies $E = mc^2$\\footnote{{Mass-energy equivalence.}}.\n\\begin{{equation}}\n\\frac{{dx}}{{dt}} = v\n\\end{{equation}}\n\\begin{{tabular}}{{ll}}\nTerm & Value \\\\\nSpeed & c \\\\\n\\end{{tabular}}\n\\end{{document}}\n"
        ),
    )
    .unwrap();
    let org_path = root.join("handbook.org");
    fs::write(
        &org_path,
        format!(
            "#+TITLE: Systems Notes\n#+AUTHOR: Ada Lovelace\n#+SERIES: Engineering\n#+VOLUME: 2\n\n* Architecture\n{RICH_PROSE} *Important* idea[fn:o1] with $\\alpha + \\beta$.\n\n| Layer | Role |\n|-------+------|\n| Core  | KFX  |\n\n[fn:o1] Org mode popup footnote.\n"
        ),
    )
    .unwrap();
    let adoc_path = root.join("compilers.adoc");
    fs::write(
        &adoc_path,
        format!(
            "= Compiler Craft\nGrace Hopper\n:series: Systems Craft\n:volume: 1\n\n== Scanners\n\n{RICH_PROSE} Uses *finite* automatafootnote:[Deterministic transitions.] and stem:[\\frac{{1}}{{n}}].\n\nNOTE: Keep parsers streaming.\n\n|===\n| Stage | Output\n| Lexer | Tokens\n|===\n"
        ),
    )
    .unwrap();

    for (label, path, expected_title, asin_code) in [
        ("tex", tex_path, "Relativity Notes", "B09TEXTST1"),
        ("org", org_path, "Systems Notes", "B09ORGTST1"),
        ("adoc", adoc_path, "Compiler Craft", "B09ADOCTST"),
    ] {
        let info = inspect_source(&path, &root.join(format!("insp-{label}"))).unwrap();
        assert_eq!(info.title, expected_title, "{label} title");
        assert!(
            !info.cover.is_empty(),
            "{label} should auto-generate preview cover"
        );
        let out_dir = root.join(format!("out-{label}"));
        let res = convert(
            &ConvertJob {
                id: Uuid::new_v4().to_string(),
                source: path,
                title: info.title,
                author: info.author,
                series: info.series,
                series_index: info.series_index,
                asin: asin_code.into(),
                auto_generate_covers: true,
                ..Default::default()
            },
            &out_dir,
            |_, _, _| {},
        )
        .unwrap();
        let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&kfx);
        assert!(
            kfx_stories(&kfx)
                .iter()
                .any(|s| ion_has_field_sym(s, 616, 617)),
            "{label} must emit popup footnote trigger"
        );
        assert!(
            kfx_stories(&kfx).iter().any(|s| ion_has_field(s, 821)),
            "{label} must emit KVG MathML"
        );
        assert!(
            kfx_feat_names(&kfx).contains(&"yj_table"),
            "{label} must declare yj_table"
        );
        assert!(
            out_dir
                .join(format!("sidecars/thumbnail_{asin_code}_EBOK_portrait.jpg"))
                .is_file(),
            "{label} must emit auto-generated lockscreen cover thumbnail"
        );
        assert!(
            out_dir
                .join(format!("sidecars/XRAY.entities.{asin_code}.asc"))
                .is_file(),
            "{label} must emit X-Ray sidecar"
        );
        assert!(
            out_dir
                .join(format!("sidecars/LanguageLayer.en.{asin_code}.kll"))
                .is_file(),
            "{label} must emit Word Wise sidecar"
        );
    }
}

#[test]
fn converts_fb2_docx_odt_markdown_html_rtf_txt_and_azw_to_full_featured_kfx_with_sidecars() {
    let root = temp_dir("all-doc-formats");
    let jpg_bytes =
        encode_opaque_jpeg_rgb(&RgbImage::from_pixel(300, 450, Rgb([45, 95, 165])), 85).unwrap();
    let jpg_b64 = b64_encode(&jpg_bytes);
    let zip_opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    verify_fb2_and_fb2zip(&root, &jpg_b64, zip_opts);
    verify_docx(&root, &jpg_bytes, zip_opts);
    verify_odt(&root, &jpg_bytes, zip_opts);
    verify_markdown_and_html(&root, &jpg_bytes, &jpg_b64);
    verify_rtf_txt_azw(&root, &jpg_bytes);
    verify_tex_org_adoc(&root);

    let _ = fs::remove_dir_all(root);
}
