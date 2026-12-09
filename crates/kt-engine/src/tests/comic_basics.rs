//! Core comic ordering, symlink safety, compression, KFX round-trip, cache, and CBZ path checks.

use super::{copy_dir, fixtures_dir, temp_dir};
use crate::{
    books::{ConvertJob, convert},
    images::{self, image_paths, prepare_pages},
    kfx::validate_comic,
};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[test]
fn natural_order_ignores_hidden_files() {
    let root = temp_dir("nat");
    let comic = root.join("comic");
    copy_dir(&fixtures_dir().join("comic-pages"), &comic);
    fs::copy(comic.join("page-1.jpg"), comic.join(".hidden.jpg")).unwrap();
    let names: Vec<String> = image_paths(&comic)
        .unwrap()
        .into_iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["page-1.jpg", "page-2.jpg", "page-10.jpg"]);
    let _ = fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn symlink_cannot_escape_selected_folder() {
    let root = temp_dir("symlink");
    let comic = root.join("comic");
    copy_dir(&fixtures_dir().join("comic-pages"), &comic);
    std::os::unix::fs::symlink(
        fixtures_dir().join("comic-pages/page-1.jpg"),
        comic.join("outside.jpg"),
    )
    .unwrap();
    let err = image_paths(&comic).unwrap_err().to_string();
    assert!(err.contains("outside"), "unexpected error: {err}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn compression_preserves_color_dimensions_and_originals() {
    let root = temp_dir("compress");
    let comic = root.join("comic");
    copy_dir(&fixtures_dir().join("comic-pages"), &comic);
    let paths = image_paths(&comic).unwrap();
    let before: Vec<Vec<u8>> = paths.iter().map(|p| fs::read(p).unwrap()).collect();

    let pages = prepare_pages(&paths, true, |_, _| {}).unwrap();
    let dims: Vec<(u32, u32)> = pages.iter().map(|p| (p.width, p.height)).collect();
    assert_eq!(dims, vec![(1200, 1600), (1200, 1600), (2400, 1600)]);
    assert!(pages[0].color);
    assert!(!pages[1].color);
    let out_total: u64 = pages.iter().map(|p| p.bytes).sum();
    let src_total: u64 = pages.iter().map(|p| p.source_bytes).sum();
    assert!(
        out_total < src_total,
        "expected compression: {out_total} < {src_total}"
    );
    let after: Vec<Vec<u8>> = paths.iter().map(|p| fs::read(p).unwrap()).collect();
    assert_eq!(before, after);
    for page in &pages {
        assert!(page.psnr >= 33.0, "psnr was {}", page.psnr);
        let bytes = page.blob.read_bytes().unwrap();
        let img = image::load_from_memory(&bytes).unwrap();
        assert_eq!((img.width(), img.height()), (page.width, page.height));
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn keep_original_jpegs_is_byte_exact() {
    let root = temp_dir("exact");
    let comic = root.join("comic");
    copy_dir(&fixtures_dir().join("comic-pages"), &comic);
    let paths = image_paths(&comic).unwrap();
    let originals: Vec<Vec<u8>> = paths.iter().map(|p| fs::read(p).unwrap()).collect();
    let pages = prepare_pages(&paths, false, |_, _| {}).unwrap();
    for (page, orig) in pages.iter().zip(originals.iter()) {
        assert_eq!(&page.blob.read_bytes().unwrap(), orig);
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn kfx_round_trip_both_directions_and_order_rejection() {
    let root = temp_dir("kfx-rt");
    let comic = root.join("comic");
    copy_dir(&fixtures_dir().join("comic-pages"), &comic);
    let job_id = Uuid::new_v4().to_string();

    for direction in ["rtl", "ltr"] {
        let job = ConvertJob {
            id: job_id.clone(),
            source: comic.clone(),
            title: "Original comic – test".into(),
            author: "Test Author".into(),
            direction: direction.into(),
            compress: true,
            ..Default::default()
        };
        let res = convert(&job, &root.join("output"), |_, _, _| {}).unwrap();
        let verify_pages = prepare_pages(&image_paths(&comic).unwrap(), true, |_, _| {}).unwrap();
        assert!(
            validate_comic(Path::new(&res.output), &verify_pages, &job.title, direction).is_ok()
        );

        let wrong_dir = if direction == "rtl" { "ltr" } else { "rtl" };
        let err = validate_comic(Path::new(&res.output), &verify_pages, &job.title, wrong_dir)
            .unwrap_err()
            .to_string();
        assert!(err.contains("direction"), "unexpected: {err}");

        let reversed: Vec<_> = verify_pages.into_iter().rev().collect();
        let err = validate_comic(Path::new(&res.output), &reversed, &job.title, direction)
            .unwrap_err()
            .to_string();
        assert!(err.contains("out of order"), "unexpected: {err}");
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn cache_reuse_corruption_repair_source_change_and_broken_page() {
    let root = temp_dir("cache");
    let comic = root.join("comic");
    copy_dir(&fixtures_dir().join("comic-pages"), &comic);
    let out_dir = root.join("output");
    let job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: comic.clone(),
        title: "Cache Test".into(),
        author: String::new(),
        direction: "rtl".into(),
        compress: true,
        ..Default::default()
    };

    let first = convert(&job, &out_dir, |_, _, _| {}).unwrap();
    let output = PathBuf::from(&first.output);
    let mtime = fs::metadata(&output).unwrap().modified().unwrap();
    let second = convert(&job, &out_dir, |_, _, _| {}).unwrap();
    assert_eq!(second.sha256, first.sha256);
    assert!(second.cached);
    assert_eq!(fs::metadata(&output).unwrap().modified().unwrap(), mtime);

    // Corrupt output -> automatically rebuilt
    fs::write(&output, b"corrupted").unwrap();
    let repaired = convert(&job, &out_dir, |_, _, _| {}).unwrap();
    assert!(repaired.validated);
    assert!(!repaired.cached);
    assert_eq!(fs::metadata(&output).unwrap().len(), repaired.bytes);
    assert_eq!(repaired.sha256, first.sha256);

    // Damaged manifest -> automatically rebuilt
    fs::write(out_dir.join("manifest.json"), "{broken").unwrap();
    assert!(convert(&job, &out_dir, |_, _, _| {}).unwrap().validated);

    // New source page -> invalidates cache
    fs::copy(comic.join("page-2.jpg"), comic.join("page-3.jpg")).unwrap();
    let added = convert(&job, &out_dir, |_, _, _| {}).unwrap();
    assert_ne!(added.fingerprint, first.fingerprint);
    assert_eq!(added.pages, 4);

    // Source modified mid-conversion -> rejected
    let mid_dir = root.join("mid-output");
    let comic_clone = comic.clone();
    let err = convert(&job, &mid_dir, move |_, message, _| {
        if message.starts_with("Building the comic") {
            let _ = fs::copy(
                comic_clone.join("page-2.jpg"),
                comic_clone.join("page-4.jpg"),
            );
        }
    })
    .unwrap_err()
    .to_string();
    assert!(err.contains("source changed"), "unexpected: {err}");
    assert!(!mid_dir.join("book.kfx").exists());

    // Broken page -> rejected with no output
    let broken_dir = root.join("broken-output");
    fs::write(comic.join("page-2.jpg"), b"broken jpeg").unwrap();
    assert!(convert(&job, &broken_dir, |_, _, _| {}).is_err());
    assert!(!broken_dir.join("book.kfx").exists());

    let _ = fs::remove_dir_all(root);
}

#[test]
fn cbz_image_entries_rejects_windows_drive_and_traversal_paths() {
    use std::io::Write as _;
    let root = temp_dir("cbz-traversal-regression");
    let cbz_path = root.join("traversal.cbz");
    let file = fs::File::create(&cbz_path).unwrap();
    let mut zw = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    for name in [
        "../../etc/evil.jpg",
        "/abs/evil.jpg",
        r"C:\windows\evil.jpg",
        "sub/../../../escape.png",
        "__MACOSX/._01.jpg",
        ".hidden/02.jpg",
        "safe/01.jpg",
        "safe/02.png",
    ] {
        zw.start_file(name, opts).unwrap();
        zw.write_all(b"dummy").unwrap();
    }
    zw.finish().unwrap();

    let entries = images::cbz_image_entries(&cbz_path).unwrap();
    assert_eq!(entries, vec!["safe/01.jpg", "safe/02.png"]);

    let _ = fs::remove_dir_all(root);
}
