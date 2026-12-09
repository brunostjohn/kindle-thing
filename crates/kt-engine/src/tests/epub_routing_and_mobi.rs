//! MOBI inspection/conversion and automatic routing for fixed-layout EPUB, dictionary EPUB, and PalmDOC MOBI.

use super::{kfx_audit::assert_kfx_spec_invariants, temp_dir};
use crate::books::{ConvertJob, convert, inspect_source};
use std::fs;
use uuid::Uuid;

#[test]
fn inspects_and_prepares_drm_free_mobi_without_external_tools() {
    let root = temp_dir("mobi");
    let mobi_path = root.join("sample.mobi");

    // Build a minimal valid PalmDB + MOBI + EXTH record 0 (DRM-free)
    let mut rec0 = vec![0u8; 16 + 232];
    rec0[12..14].copy_from_slice(&0u16.to_be_bytes()); // encryption = 0
    rec0[16..20].copy_from_slice(b"MOBI");
    rec0[20..24].copy_from_slice(&232u32.to_be_bytes()); // mobi_hdr_len
    rec0[108..112].copy_from_slice(&u32::MAX.to_be_bytes()); // no images
    rec0[128..132].copy_from_slice(&0x40u32.to_be_bytes()); // has EXTH

    let author_bytes = b"Jane Doe";
    let title_bytes = b"Standalone MOBI";
    let mut exth = Vec::new();
    exth.extend_from_slice(b"EXTH");
    let r1_len = (8 + author_bytes.len()) as u32;
    let r2_len = (8 + title_bytes.len()) as u32;
    let exth_len = 12 + r1_len + r2_len;
    exth.extend_from_slice(&exth_len.to_be_bytes());
    exth.extend_from_slice(&2u32.to_be_bytes());
    exth.extend_from_slice(&100u32.to_be_bytes());
    exth.extend_from_slice(&r1_len.to_be_bytes());
    exth.extend_from_slice(author_bytes);
    exth.extend_from_slice(&503u32.to_be_bytes());
    exth.extend_from_slice(&r2_len.to_be_bytes());
    exth.extend_from_slice(title_bytes);
    rec0.extend_from_slice(&exth);

    let mut pdb = vec![0u8; 78 + 8];
    pdb[0..11].copy_from_slice(b"Sample_MOBI");
    pdb[76..78].copy_from_slice(&1u16.to_be_bytes()); // 1 record
    pdb[78..82].copy_from_slice(&(86u32).to_be_bytes()); // record 0 offset
    pdb.extend_from_slice(&rec0);
    fs::write(&mobi_path, &pdb).unwrap();

    let info = inspect_source(&mobi_path, &root.join("inspect")).unwrap();
    assert_eq!(info.kind, "book");
    assert_eq!(info.title, "Standalone MOBI");
    assert_eq!(info.author, "Jane Doe");

    let job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: mobi_path.clone(),
        title: info.title.clone(),
        author: info.author.clone(),
        direction: "ltr".into(),
        compress: true,
        ..Default::default()
    };
    let res = convert(&job, &root.join("out"), |_, _, _| {}).unwrap();
    assert!(res.output.ends_with("book.mobi"));
    assert_eq!(res.bytes, pdb.len() as u64);
    assert_eq!(fs::read(&res.output).unwrap(), pdb);

    // Verify DRM-encrypted MOBI is rejected
    pdb[86 + 12..86 + 14].copy_from_slice(&2u16.to_be_bytes());
    fs::write(&mobi_path, &pdb).unwrap();
    let err = inspect_source(&mobi_path, &root.join("drm"))
        .unwrap_err()
        .to_string();
    assert!(err.contains("DRM"), "unexpected error: {err}");

    let _ = fs::remove_dir_all(root);
}

#[test]
fn auto_routes_fixed_layout_epub_dictionary_epub_and_palmdoc_mobi_through_books_convert() {
    use crate::{images::encode_opaque_jpeg_rgb, ion::IonValue, kfx::KfxContainer};
    use image::{Rgb, RgbImage};
    use std::io::Write as _;

    let root = temp_dir("auto-route");
    let opts =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let page_jpg =
        encode_opaque_jpeg_rgb(&RgbImage::from_pixel(600, 800, Rgb([210, 225, 240])), 85).unwrap();

    // 1. Fixed-Layout EPUB (pre-paginated + Region Magnification)
    let fxl_epub = root.join("fxl.epub");
    {
        let mut zip = zip::ZipWriter::new(fs::File::create(&fxl_epub).unwrap());
        zip.start_file("META-INF/container.xml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
        )
        .unwrap();
        zip.start_file("OEBPS/content.opf", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0"?>
            <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
              <metadata>
                <dc:title>Fixed Layout Kids Book</dc:title>
                <dc:creator>Visual Artist</dc:creator>
                <dc:language>en</dc:language>
                <meta property="rendition:layout">pre-paginated</meta>
                <meta name="RegionMagnification" content="true"/>
              </metadata>
              <manifest>
                <item id="p1" href="p1.xhtml" media-type="application/xhtml+xml"/>
                <item id="img1" href="img1.jpg" media-type="image/jpeg"/>
              </manifest>
              <spine><itemref idref="p1"/></spine>
            </package>"#,
        )
        .unwrap();
        zip.start_file("OEBPS/p1.xhtml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0"?>
            <html xmlns="http://www.w3.org/1999/xhtml">
            <head><meta name="viewport" content="width=600, height=800"/></head>
            <body>
              <img src="img1.jpg" width="600" height="800"/>
              <a class="app-amzn-magnify" data-app-amzn-magnify='{"targetId":"pop1","sourceId":"pop1","ordinal":1}' style="left:50px;top:50px;width:240px;height:120px;"></a>
              <div id="pop1" style="left:50px;top:50px;width:240px;height:120px;">Hello, zoomed world!</div>
            </body></html>"#,
        )
        .unwrap();
        zip.start_file("OEBPS/img1.jpg", opts).unwrap();
        zip.write_all(&page_jpg).unwrap();
        zip.finish().unwrap();
    }
    let fxl_info = inspect_source(&fxl_epub, &root.join("insp-fxl")).unwrap();
    let fxl_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: fxl_epub,
        title: fxl_info.title,
        author: fxl_info.author,
        ..Default::default()
    };
    let mut fxl_prog = Vec::new();
    let fxl_res = convert(&fxl_job, &root.join("out-fxl"), |_, _, p| fxl_prog.push(p)).unwrap();
    assert!(fxl_res.output.ends_with("book.kfx"));
    assert!((fxl_prog.last().copied().unwrap_or(0.0) - 1.0).abs() < 1e-5);
    for w in fxl_prog.windows(2) {
        assert!(w[1] >= w[0], "FXL progress moved backward: {w:?}");
    }
    let fxl_kfx = KfxContainer::deserialize(&fs::read(&fxl_res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&fxl_kfx);
    let fxl_feats: Vec<&str> = fxl_kfx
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
        fxl_feats.iter().any(|f| f.contains("fixed_layout")),
        "expected fixed layout feature, got {fxl_feats:?}"
    );

    // 2. Kindle Dictionary EPUB (<DictionaryInLanguage> + <idx:entry>)
    let dict_epub = root.join("lexicon.epub");
    {
        let mut zip = zip::ZipWriter::new(fs::File::create(&dict_epub).unwrap());
        zip.start_file("META-INF/container.xml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
        )
        .unwrap();
        zip.start_file("OEBPS/content.opf", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0"?>
            <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
              <metadata>
                <dc:title>Mini Pocket Lexicon</dc:title>
                <dc:creator>Lexicographer</dc:creator>
                <dc:language>en</dc:language>
                <x-metadata>
                  <DictionaryInLanguage>en</DictionaryInLanguage>
                  <DictionaryOutLanguage>en</DictionaryOutLanguage>
                </x-metadata>
              </metadata>
              <manifest>
                <item id="d1" href="entries.xhtml" media-type="application/xhtml+xml"/>
              </manifest>
              <spine><itemref idref="d1"/></spine>
            </package>"#,
        )
        .unwrap();
        zip.start_file("OEBPS/entries.xhtml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0"?>
            <html xmlns="http://www.w3.org/1999/xhtml" xmlns:idx="www.mobipocket.com">
            <body>
              <idx:entry>
                <idx:orth value="luminescent">luminescent
                  <idx:infl><idx:iform value="luminescence"/></idx:infl>
                </idx:orth>
                <p>Emitting light not caused by heat.</p>
              </idx:entry>
              <idx:entry>
                <idx:orth value="zephyr">zephyr
                  <idx:infl><idx:iform value="zephyrs"/></idx:infl>
                </idx:orth>
                <p>A soft, gentle breeze.</p>
              </idx:entry>
            </body></html>"#,
        )
        .unwrap();
        zip.finish().unwrap();
    }
    let dict_info = inspect_source(&dict_epub, &root.join("insp-dict")).unwrap();
    let dict_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: dict_epub,
        title: dict_info.title,
        author: dict_info.author,
        ..Default::default()
    };
    let mut dict_prog = Vec::new();
    let dict_res = convert(&dict_job, &root.join("out-dict"), |_, _, p| {
        dict_prog.push(p)
    })
    .unwrap();
    assert!(dict_res.output.ends_with("book.kfx"));
    assert!((dict_prog.last().copied().unwrap_or(0.0) - 1.0).abs() < 1e-5);
    for w in dict_prog.windows(2) {
        assert!(w[1] >= w[0], "Dict progress moved backward: {w:?}");
    }
    let dict_kfx = KfxContainer::deserialize(&fs::read(&dict_res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&dict_kfx);
    let dict_rules_sid = dict_kfx
        .symtab
        .lookup("dictionary_rules")
        .expect("missing dictionary_rules symbol");
    assert!(
        dict_kfx
            .entities
            .iter()
            .any(|e| e.ftype == 597 && e.fid == Some(dict_rules_sid))
    );
    assert!(dict_kfx.root_ion(264).is_some());
    assert!(dict_kfx.root_ion(265).is_some());
    assert!(dict_kfx.root_ion(550).is_some());
    assert!(dict_kfx.symtab.lookup("yj.dictionary.term").is_some());
    assert!(!dict_kfx.entities.iter().any(|e| e.ftype == 266));
    let dict_feats: Vec<&str> = dict_kfx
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
        dict_feats.contains(&"yj_dictionary"),
        "feats={dict_feats:?}"
    );

    // 3. PalmDOC-compressed MOBI with real HTML + embedded JPEG compiles all the way to book.kfx
    let mobi_path = root.join("palmdoc-novel.mobi");
    {
        let html = "<html><body><h1>Chapter 1</h1><p>Beneath the waves.</p><img recindex=\"00001\"/><mbp:pagebreak/><h1>Chapter 2</h1><p>The coral reef.</p></body></html>";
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
        push_exth(503, b"Nautilus Journal");
        let mut exth = Vec::new();
        exth.extend_from_slice(b"EXTH");
        exth.extend_from_slice(&((12 + exth_body.len()) as u32).to_be_bytes());
        exth.extend_from_slice(&3u32.to_be_bytes());
        exth.extend_from_slice(&exth_body);

        let mut rec0 = vec![0u8; 16 + 232];
        rec0[0..2].copy_from_slice(&2u16.to_be_bytes()); // PalmDOC
        rec0[4..8].copy_from_slice(&(html.len() as u32).to_be_bytes());
        rec0[8..10].copy_from_slice(&1u16.to_be_bytes());
        rec0[10..12].copy_from_slice(&4096u16.to_be_bytes());
        rec0[16..20].copy_from_slice(b"MOBI");
        rec0[20..24].copy_from_slice(&232u32.to_be_bytes());
        rec0[28..32].copy_from_slice(&65001u32.to_be_bytes());
        rec0[108..112].copy_from_slice(&2u32.to_be_bytes());
        rec0[128..132].copy_from_slice(&0x40u32.to_be_bytes());
        rec0.extend_from_slice(&exth);

        let records: [&[u8]; 3] = [&rec0, &compressed, &page_jpg];
        let mut pdb = vec![0u8; 78 + records.len() * 8];
        pdb[0..10].copy_from_slice(b"Nautilus\0\0");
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
        fs::write(&mobi_path, &pdb).unwrap();
    }
    let mobi_info = inspect_source(&mobi_path, &root.join("insp-mobi")).unwrap();
    assert_eq!(mobi_info.title, "Nautilus Journal");
    assert_eq!(mobi_info.author, "Jules Verne");
    let mobi_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: mobi_path,
        title: mobi_info.title,
        author: mobi_info.author,
        ..Default::default()
    };
    let mut mobi_prog = Vec::new();
    let mobi_res = convert(&mobi_job, &root.join("out-mobi"), |_, _, p| {
        mobi_prog.push(p)
    })
    .unwrap();
    assert!(
        mobi_res.output.ends_with("book.kfx"),
        "PalmDOC MOBI should compile to native KFX, got {}",
        mobi_res.output
    );
    assert!((mobi_prog.last().copied().unwrap_or(0.0) - 1.0).abs() < 1e-5);
    for w in mobi_prog.windows(2) {
        assert!(w[1] >= w[0], "MOBI->KFX progress moved backward: {w:?}");
    }
    let mobi_kfx = KfxContainer::deserialize(&fs::read(&mobi_res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&mobi_kfx);

    let _ = fs::remove_dir_all(root);
}
