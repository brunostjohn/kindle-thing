use super::{make_tar_bytes, make_temp_dir, read_cbz_comic_info, sample_jpeg};
use crate::splitter::{SplitMode, split_comic_into_cbz_volumes};
use kt_media::images::{cbz_image_entries, read_cbz_entry};
use std::{
    fs::{self, File},
    io::{Cursor, Write as _},
};

#[test]
fn splits_cbt_cbr_and_cb7_archives() {
    let root = make_temp_dir("archives");
    let p1 = sample_jpeg(200, 40, 40);
    let p2 = sample_jpeg(40, 200, 40);
    let p3 = sample_jpeg(40, 40, 200);
    let p4 = sample_jpeg(200, 200, 40);
    let xml = b"<ComicInfo><Title>Archive Test</Title></ComicInfo>";

    // 1. CBT (TAR)
    let cbt = root.join("vol.cbt");
    fs::write(
        &cbt,
        make_tar_bytes(&[
            ("ComicInfo.xml", xml),
            ("001.jpg", &p1),
            ("002.jpg", &p2),
            ("003.jpg", &p3),
            ("004.jpg", &p4),
        ]),
    )
    .unwrap();
    let cbt_res = split_comic_into_cbz_volumes(
        &cbt,
        &root.join("out-cbt"),
        "TarVol",
        SplitMode::Parts(2),
        0,
        0,
        None,
        |_, _| {},
    )
    .unwrap();
    assert_eq!(cbt_res.part_page_counts, vec![2, 2]);
    assert!(
        read_cbz_comic_info(&cbt_res.output_paths[0])
            .unwrap()
            .contains("<Number>1</Number>")
    );
    // Also exercise MaxSizeMb header-only size scanning on CBT
    let cbt_sz = split_comic_into_cbz_volumes(
        &cbt,
        &root.join("out-cbt-sz"),
        "TarVolSz",
        SplitMode::MaxSizeMb(1),
        0,
        0,
        None,
        |_, _| {},
    )
    .unwrap();
    assert_eq!(cbt_sz.part_page_counts, vec![4]);

    // 2. CBR (RAR5)
    let cbr = root.join("vol.cbr");
    {
        let mut b = rars::Builder::new(rars::ArchiveVersion::Rar50).solid(true);
        b.add_bytes(b"ComicInfo.xml".to_vec(), xml.to_vec(), None, None)
            .unwrap();
        b.add_bytes(b"001.jpg".to_vec(), p1.clone(), None, None)
            .unwrap();
        b.add_bytes(b"002.jpg".to_vec(), p2.clone(), None, None)
            .unwrap();
        b.add_bytes(b"003.jpg".to_vec(), p3.clone(), None, None)
            .unwrap();
        b.add_bytes(b"004.jpg".to_vec(), p4.clone(), None, None)
            .unwrap();
        b.write_to_path(&cbr, None).unwrap();
    }
    let cbr_res = split_comic_into_cbz_volumes(
        &cbr,
        &root.join("out-cbr"),
        "RarVol",
        SplitMode::Parts(2),
        0,
        0,
        None,
        |_, _| {},
    )
    .unwrap();
    assert_eq!(cbr_res.part_page_counts, vec![2, 2]);
    assert!(
        read_cbz_comic_info(&cbr_res.output_paths[1])
            .unwrap()
            .contains("<Number>2</Number>")
    );

    // 3. CB7 (7z)
    let cb7 = root.join("vol.cb7");
    {
        let mut sz = sevenz_rust2::ArchiveWriter::create(&cb7).unwrap();
        sz.push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("ComicInfo.xml"),
            Some(Cursor::new(&xml[..])),
        )
        .unwrap();
        for (name, bytes) in [
            ("001.jpg", &p1),
            ("002.jpg", &p2),
            ("003.jpg", &p3),
            ("004.jpg", &p4),
        ] {
            sz.push_archive_entry(
                sevenz_rust2::ArchiveEntry::new_file(name),
                Some(Cursor::new(bytes.as_slice())),
            )
            .unwrap();
        }
        sz.finish().unwrap();
    }
    let cb7_res = split_comic_into_cbz_volumes(
        &cb7,
        &root.join("out-cb7"),
        "SevenZVol",
        SplitMode::Parts(2),
        0,
        0,
        None,
        |_, _| {},
    )
    .unwrap();
    assert_eq!(cb7_res.part_page_counts, vec![2, 2]);
    assert!(
        read_cbz_comic_info(&cb7_res.output_paths[0])
            .unwrap()
            .contains("<Count>2</Count>")
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn splits_mixed_stored_and_deflated_cbz_and_parallel_pdf_preserving_exact_order() {
    let root = make_temp_dir("mixed-cbz-pdf");

    // 1. Mixed Stored + Deflated CBZ exercises both raw_copy_file_rename and 256 KiB streaming
    let cbz = root.join("mixed.cbz");
    let pages: Vec<Vec<u8>> = (0..6u8)
        .map(|i| sample_jpeg(30 + i * 35, 220 - i * 25, 90 + i * 20))
        .collect();
    {
        let mut z = zip::ZipWriter::new(File::create(&cbz).unwrap());
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let deflated = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (i, bytes) in pages.iter().enumerate() {
            let opts = if i % 2 == 0 { stored } else { deflated };
            z.start_file(format!("{:03}.jpg", i + 1), opts).unwrap();
            z.write_all(bytes).unwrap();
        }
        z.finish().unwrap();
    }
    let cbz_res = split_comic_into_cbz_volumes(
        &cbz,
        &root.join("out-cbz"),
        "Mixed",
        SplitMode::Parts(2),
        0,
        0,
        None,
        |_, _| {},
    )
    .unwrap();
    assert_eq!(cbz_res.part_page_counts, vec![3, 3]);
    assert_eq!(
        read_cbz_entry(&cbz_res.output_paths[0], "001.jpg").unwrap(),
        pages[0]
    );
    assert_eq!(
        read_cbz_entry(&cbz_res.output_paths[0], "002.jpg").unwrap(),
        pages[1]
    );
    assert_eq!(
        read_cbz_entry(&cbz_res.output_paths[1], "006.jpg").unwrap(),
        pages[5]
    );

    // 2. 10-page comic PDF split with MaxSizeMb (sampling + caching + parallel >= 4-page part)
    let pdf_path = root.join("ten-pages.pdf");
    let make_stream_obj = |extra_dict: &str, data: &[u8]| -> Vec<u8> {
        let mut v = format!("<< {extra_dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        v.extend_from_slice(data);
        v.extend_from_slice(b"\nendstream");
        v
    };
    let mut objs: Vec<(u32, Vec<u8>)> = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (
            2,
            b"<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 15 0 R 16 0 R 17 0 R 18 0 R 19 0 R] /Count 10 /MediaBox [0 0 64 96] >>"
                .to_vec(),
        ),
    ];
    let mut expected_jpegs = Vec::new();
    for i in 0..10u8 {
        let jpg = sample_jpeg(20 + i * 22, 40 + i * 18, 200 - i * 15);
        expected_jpegs.push(jpg.clone());
        let page_obj = 10 + i as u32;
        let content_obj = 30 + i as u32;
        let img_obj = 50 + i as u32;
        objs.push((
            page_obj,
            format!(
                "<< /Type /Page /Parent 2 0 R /Contents {content_obj} 0 R /Resources << /XObject << /Im0 {img_obj} 0 R >> >> >>"
            )
            .into_bytes(),
        ));
        objs.push((
            content_obj,
            make_stream_obj("", b"q 64 0 0 96 0 0 cm /Im0 Do Q"),
        ));
        objs.push((
            img_obj,
            make_stream_obj(
                "/Type /XObject /Subtype /Image /Width 64 /Height 96 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                &jpg,
            ),
        ));
    }
    let max_id = objs.iter().map(|(id, _)| *id).max().unwrap() as usize;
    let mut offsets = vec![0usize; max_id + 1];
    let mut pdf_bytes = b"%PDF-1.4\n".to_vec();
    for (id, body) in &objs {
        offsets[*id as usize] = pdf_bytes.len();
        pdf_bytes.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        pdf_bytes.extend_from_slice(body);
        pdf_bytes.extend_from_slice(b"\nendobj\n");
    }
    let xref_off = pdf_bytes.len();
    pdf_bytes
        .extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", max_id + 1).as_bytes());
    for &off in &offsets[1..] {
        if off == 0 {
            pdf_bytes.extend_from_slice(b"0000000000 65535 f \n");
        } else {
            pdf_bytes.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
    }
    pdf_bytes.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n",
            max_id + 1
        )
        .as_bytes(),
    );
    fs::write(&pdf_path, &pdf_bytes).unwrap();

    let mut progress_steps = Vec::new();
    let pdf_res = split_comic_into_cbz_volumes(
        &pdf_path,
        &root.join("out-pdf"),
        "ParallelPdf",
        SplitMode::MaxSizeMb(5),
        1,
        1,
        None,
        |done, total| progress_steps.push((done, total)),
    )
    .unwrap();
    assert_eq!(pdf_res.part_page_counts, vec![8]);
    assert_eq!(progress_steps.len(), 8);
    assert_eq!(progress_steps.last().copied(), Some((8, 8)));

    let out_entries = cbz_image_entries(&pdf_res.output_paths[0]).unwrap();
    assert_eq!(out_entries.len(), 8);
    // Trimmed page 0 and page 9 -> pages 1..=8 (0002.jpg .. 0009.jpg) in exact order
    for (i, entry_name) in out_entries.iter().enumerate() {
        assert_eq!(
            read_cbz_entry(&pdf_res.output_paths[0], entry_name).unwrap(),
            expected_jpegs[i + 1],
            "mismatch at output page {i} ({entry_name})"
        );
    }

    let _ = fs::remove_dir_all(root);
}
