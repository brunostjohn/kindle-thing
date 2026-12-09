use super::{make_temp_dir, read_cbz_comic_info, sample_jpeg};
use crate::splitter::{SplitMode, split_comic_into_cbz_volumes};
use kt_media::images::{CANCELLED_ERROR_MARKER, cbz_image_entries};
use std::{
    fs::{self, File},
    io::Write as _,
    sync::atomic::{AtomicBool, Ordering},
};

#[test]
fn splits_folder_by_max_pages_and_parts_with_trim_and_comic_info() {
    let root = make_temp_dir("folder");
    let src = root.join("src");
    let dest_pages = root.join("out-pages");
    let dest_parts = root.join("out-parts");
    fs::create_dir_all(&src).unwrap();

    for i in 1..=7u8 {
        fs::write(
            src.join(format!("{i:03}.jpg")),
            sample_jpeg(i * 30, 100, 200),
        )
        .unwrap();
    }
    fs::write(
        src.join("ComicInfo.xml"),
        "<ComicInfo><Title>Epic</Title><Number>99</Number><Manga>Yes</Manga></ComicInfo>",
    )
    .unwrap();

    // Trim 1 leading & 1 trailing -> 5 pages kept -> MaxPages(2) => [2, 2, 1]
    let mut progress_log = Vec::new();
    let res = split_comic_into_cbz_volumes(
        &src,
        &dest_pages,
        "Epic: Vol/1",
        SplitMode::MaxPages(2),
        1,
        1,
        None,
        |done, total| progress_log.push((done, total)),
    )
    .unwrap();
    assert_eq!(res.part_page_counts, vec![2, 2, 1]);
    assert_eq!(res.output_paths.len(), 3);
    assert_eq!(progress_log.last().copied(), Some((5, 5)));
    assert_eq!(
        res.output_paths[0].file_name().unwrap().to_str().unwrap(),
        "Epic Vol 1 - Part 01.cbz"
    );
    assert_eq!(
        res.output_paths[2].file_name().unwrap().to_str().unwrap(),
        "Epic Vol 1 - Part 03.cbz"
    );

    assert_eq!(
        cbz_image_entries(&res.output_paths[0]).unwrap(),
        vec!["002.jpg", "003.jpg"]
    );
    assert_eq!(
        cbz_image_entries(&res.output_paths[1]).unwrap(),
        vec!["004.jpg", "005.jpg"]
    );
    assert_eq!(
        cbz_image_entries(&res.output_paths[2]).unwrap(),
        vec!["006.jpg"]
    );

    for (idx, path) in res.output_paths.iter().enumerate() {
        let xml = read_cbz_comic_info(path).unwrap();
        assert!(xml.contains("<Title>Epic</Title>"), "{xml}");
        assert!(xml.contains("<Manga>Yes</Manga>"), "{xml}");
        assert!(
            xml.contains(&format!("<Number>{}</Number>", idx + 1)),
            "{xml}"
        );
        assert!(xml.contains("<Count>3</Count>"), "{xml}");
    }

    // Split same trimmed range into 2 balanced parts -> [3, 2]
    let res_parts = split_comic_into_cbz_volumes(
        &src,
        &dest_parts,
        "Epic",
        SplitMode::Parts(2),
        1,
        1,
        None,
        |_, _| {},
    )
    .unwrap();
    assert_eq!(res_parts.part_page_counts, vec![3, 2]);
    let xml2 = read_cbz_comic_info(&res_parts.output_paths[1]).unwrap();
    assert!(xml2.contains("<Number>2</Number>") && xml2.contains("<Count>2</Count>"));

    // Excluding all pages returns a clear error
    let err = split_comic_into_cbz_volumes(
        &src,
        &dest_parts,
        "Epic",
        SplitMode::Parts(2),
        4,
        3,
        None,
        |_, _| {},
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("Trim settings exclude all pages"), "{err}");

    let _ = fs::remove_dir_all(root);
}

#[test]
fn splits_cbz_by_max_size_mb_with_inserted_comic_info_counts() {
    let root = make_temp_dir("maxsize");
    let src_cbz = root.join("big.cbz");
    let dest = root.join("parts");

    // 5 stored pages of ~450 KiB each -> 2 pages fit inside 1 MiB, 3 pages exceed 1 MiB
    let payload = vec![0xABu8; 450 * 1024];
    {
        let f = File::create(&src_cbz).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file("ComicInfo.xml", stored).unwrap();
        z.write_all(b"<ComicInfo><Series>Big Series</Series></ComicInfo>")
            .unwrap();
        for i in 1..=5 {
            z.start_file(format!("{i:03}.jpg"), stored).unwrap();
            z.write_all(&payload).unwrap();
        }
        z.finish().unwrap();
    }

    let res = split_comic_into_cbz_volumes(
        &src_cbz,
        &dest,
        "Big Series",
        SplitMode::MaxSizeMb(1),
        0,
        0,
        None,
        |_, _| {},
    )
    .unwrap();
    assert_eq!(res.part_page_counts, vec![2, 2, 1]);
    for (idx, p) in res.output_paths.iter().enumerate() {
        let len = fs::metadata(p).unwrap().len();
        assert!(len <= 1024 * 1024, "part {} exceeded 1 MiB: {len}", idx + 1);
        let xml = read_cbz_comic_info(p).unwrap();
        assert!(xml.contains(&format!("<Number>{}</Number>", idx + 1)));
        assert!(xml.contains("<Count>3</Count>"));
    }

    let _ = fs::remove_dir_all(root);
}

#[test]
fn cancellation_deletes_partial_cbz_outputs() {
    let root = make_temp_dir("cancel");
    let src = root.join("src");
    let dest = root.join("out");
    fs::create_dir_all(&src).unwrap();
    for i in 1..=6u8 {
        fs::write(
            src.join(format!("{i:03}.jpg")),
            sample_jpeg(i * 35, 80, 120),
        )
        .unwrap();
    }

    let cancel = AtomicBool::new(false);
    let err = split_comic_into_cbz_volumes(
        &src,
        &dest,
        "CancelledBook",
        SplitMode::MaxPages(2),
        0,
        0,
        Some(&cancel),
        |done, _| {
            // Cancel mid-way through Part 02 (after Part 01 was already written!)
            if done >= 3 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains(CANCELLED_ERROR_MARKER), "{err}");

    // Every created or partial .cbz must be cleaned up
    let remaining: Vec<_> = fs::read_dir(&dest)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    assert!(
        remaining.is_empty(),
        "expected partial CBZs to be deleted, found: {remaining:?}"
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn avoids_overwriting_source_cbz_and_remaps_comic_info_pages() {
    let root = make_temp_dir("collision-remap");
    // Name the source file identically to what Part 01 would otherwise pick!
    let src_cbz = root.join("Manga - Part 01.cbz");
    {
        let file = File::create(&src_cbz).unwrap();
        let mut zw = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for i in 1..=6u8 {
            zw.start_file(format!("{i:03}.jpg"), opts).unwrap();
            zw.write_all(&sample_jpeg(i * 35, 60, 110)).unwrap();
        }
        let ci = r#"<ComicInfo>
  <Series>Manga</Series>
  <PageCount>6</PageCount>
  <Pages>
    <Page Image="0" Type="FrontCover" />
    <Page Image="3" DoublePage="true" />
    <Page Image="5" Type="BackCover" />
  </Pages>
</ComicInfo>"#;
        zw.start_file("ComicInfo.xml", opts).unwrap();
        zw.write_all(ci.as_bytes()).unwrap();
        zw.finish().unwrap();
    }
    let original_bytes = fs::read(&src_cbz).unwrap();

    let res = split_comic_into_cbz_volumes(
        &src_cbz,
        &root,
        "Manga",
        SplitMode::MaxPages(3),
        0,
        0,
        None,
        |_, _| {},
    )
    .unwrap();

    assert_eq!(res.output_paths.len(), 2);
    // Source file must remain untouched and distinct from all outputs
    assert!(res.output_paths.iter().all(|p| p != &src_cbz));
    assert_eq!(fs::read(&src_cbz).unwrap(), original_bytes);

    let ci1 = read_cbz_comic_info(&res.output_paths[0]).unwrap();
    assert!(ci1.contains("<PageCount>3</PageCount>"), "{ci1}");
    assert!(ci1.contains(r#"Image="0" Type="FrontCover""#), "{ci1}");
    assert!(!ci1.contains(r#"Image="3""#), "{ci1}");

    let ci2 = read_cbz_comic_info(&res.output_paths[1]).unwrap();
    assert!(ci2.contains("<PageCount>3</PageCount>"), "{ci2}");
    // Page 3 in source becomes Image="0" in Part 2; Page 5 becomes Image="2"
    assert!(ci2.contains(r#"Image="0" DoublePage="true""#), "{ci2}");
    assert!(ci2.contains(r#"Image="2" Type="BackCover""#), "{ci2}");

    let _ = fs::remove_dir_all(root);
}
