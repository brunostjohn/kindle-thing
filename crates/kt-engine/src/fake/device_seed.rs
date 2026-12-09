//! Seeded fake Kindle device books, synthetic volume splitting, and fake SDR backup creation.

use super::covers::{FAKE_DEVICE_NAME, generate_fake_cover_jpeg, sanitize_fake_filename_stem};
use crate::{
    device::RemoteBookEntry,
    doc_formats::xml_escape,
    sdr_backup::{SdrBackupSummary, list_sdr_backups},
    splitter::SplitMode,
};
use chrono::Utc;
use std::{
    fs::{self, File},
    io::Write as _,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(super) fn seed_fake_device_books() -> Vec<RemoteBookEntry> {
    vec![
        RemoteBookEntry {
            handle: 101,
            filename: "Project Hail Mary-9a8b7c6d01234567.kfx".into(),
            size: 2_333_955,
            relative_path: "Project Hail Mary-9a8b7c6d01234567.kfx".into(),
            documents_path: "Kindle Thing/Project Hail Mary-9a8b7c6d01234567.kfx".into(),
            in_kindle_thing: true,
            title: "Project Hail Mary".into(),
            author: "Andy Weir".into(),
            tags: vec!["Sci-Fi".into()],
            format: "KFX".into(),
            asin: Some("B08FHBV4ZX".into()),
            cde_content_type: "EBOK".into(),
            hash_prefix: Some("9a8b7c6d01234567".into()),
            reading_progress_pct: Some(100),
            is_finished: true,
            has_opened: true,
            has_sdr: true,
            cover_jpeg: generate_fake_cover_jpeg(5),
            ..Default::default()
        },
        RemoteBookEntry {
            handle: 102,
            filename: "Akira Vol. 1-4f3e2d1c89abcdef.kfx".into(),
            size: 72_351_744,
            relative_path: "Katsuhiro Otomo/Akira/Akira Vol. 1-4f3e2d1c89abcdef.kfx".into(),
            documents_path: "Kindle Thing/Katsuhiro Otomo/Akira/Akira Vol. 1-4f3e2d1c89abcdef.kfx"
                .into(),
            in_kindle_thing: true,
            title: "Akira Vol. 1".into(),
            author: "Katsuhiro Otomo".into(),
            series: "Akira".into(),
            series_index: "1".into(),
            tags: vec!["Manga".into(), "Cyberpunk".into()],
            format: "KFX".into(),
            asin: None,
            cde_content_type: "PDOC".into(),
            hash_prefix: Some("4f3e2d1c89abcdef".into()),
            is_comic: true,
            direction: "rtl".into(),
            reading_progress_pct: Some(38),
            is_finished: false,
            has_opened: true,
            has_sdr: true,
            cover_jpeg: generate_fake_cover_jpeg(0),
            ..Default::default()
        },
        RemoteBookEntry {
            handle: 103,
            filename: "Dune-1a2b3c4d5e6f7081.kfx".into(),
            size: 4_128_768,
            relative_path: "Frank Herbert/Dune Chronicles/Dune-1a2b3c4d5e6f7081.kfx".into(),
            documents_path: "Kindle Thing/Frank Herbert/Dune Chronicles/Dune-1a2b3c4d5e6f7081.kfx"
                .into(),
            in_kindle_thing: true,
            title: "Dune".into(),
            author: "Frank Herbert".into(),
            series: "Dune Chronicles".into(),
            series_index: "1".into(),
            tags: vec!["Sci-Fi".into(), "Classic".into()],
            format: "KFX".into(),
            asin: Some("B00B7NPRY8".into()),
            cde_content_type: "EBOK".into(),
            hash_prefix: Some("1a2b3c4d5e6f7081".into()),
            reading_progress_pct: Some(64),
            is_finished: false,
            has_opened: true,
            has_sdr: true,
            cover_jpeg: generate_fake_cover_jpeg(4),
            ..Default::default()
        },
        RemoteBookEntry {
            handle: 104,
            filename: "The Left Hand of Darkness-778899aabbccddee.kfx".into(),
            size: 1_945_600,
            relative_path: "Ursula K. Le Guin/The Left Hand of Darkness-778899aabbccddee.kfx"
                .into(),
            documents_path:
                "Kindle Thing/Ursula K. Le Guin/The Left Hand of Darkness-778899aabbccddee.kfx"
                    .into(),
            in_kindle_thing: true,
            title: "The Left Hand of Darkness".into(),
            author: "Ursula K. Le Guin".into(),
            format: "KFX".into(),
            asin: Some("B00YBA7PGW".into()),
            cde_content_type: "EBOK".into(),
            hash_prefix: Some("778899aabbccddee".into()),
            reading_progress_pct: Some(100),
            is_finished: true,
            has_opened: true,
            has_sdr: true,
            cover_jpeg: generate_fake_cover_jpeg(1),
            ..Default::default()
        },
        RemoteBookEntry {
            handle: 105,
            filename: "Berserk Vol 01.kfx".into(),
            size: 84_920_320,
            relative_path: "Downloads/Berserk Vol 01.kfx".into(),
            documents_path: "Downloads/Berserk Vol 01.kfx".into(),
            in_kindle_thing: false,
            title: "Berserk Vol 01".into(),
            author: "Kentaro Miura".into(),
            format: "KFX".into(),
            cde_content_type: "PDOC".into(),
            is_comic: true,
            direction: "rtl".into(),
            cover_jpeg: generate_fake_cover_jpeg(2),
            ..Default::default()
        },
        RemoteBookEntry {
            handle: 106,
            filename: "Berserk Vol 02.kfx".into(),
            size: 86_120_448,
            relative_path: "Downloads/Berserk Vol 02.kfx".into(),
            documents_path: "Downloads/Berserk Vol 02.kfx".into(),
            in_kindle_thing: false,
            title: "Berserk Vol 02".into(),
            author: "Kentaro Miura".into(),
            format: "KFX".into(),
            cde_content_type: "PDOC".into(),
            is_comic: true,
            direction: "rtl".into(),
            cover_jpeg: generate_fake_cover_jpeg(3),
            ..Default::default()
        },
        RemoteBookEntry {
            handle: 107,
            filename: "Bakemonogatari Vol. 1.mobi".into(),
            size: 2_610_400,
            relative_path: "Downloads/Bakemonogatari Vol. 1.mobi".into(),
            documents_path: "Downloads/Bakemonogatari Vol. 1.mobi".into(),
            in_kindle_thing: false,
            title: "Bakemonogatari Vol. 1".into(),
            author: "Nisio Isin".into(),
            format: "MOBI".into(),
            asin: Some("B01N25I983".into()),
            reading_progress_pct: Some(22),
            has_opened: true,
            has_sdr: true,
            cover_jpeg: generate_fake_cover_jpeg(3),
            ..Default::default()
        },
    ]
}

pub(super) fn create_fake_split_volumes(
    dest_dir: &Path,
    base_name: &str,
    mode: SplitMode,
    trim_leading: usize,
    trim_trailing: usize,
    cover_seq: &mut usize,
) -> anyhow::Result<(Vec<PathBuf>, Vec<usize>)> {
    fs::create_dir_all(dest_dir)?;
    let total_pages = 360usize
        .saturating_sub(trim_leading.saturating_add(trim_trailing))
        .max(24);
    let parts = match mode {
        SplitMode::Parts(n) => n.clamp(2, 6),
        SplitMode::MaxPages(per) => total_pages.div_ceil(per.max(1)).clamp(2, 6),
        SplitMode::MaxSizeMb(mb) => (192u64.div_ceil(mb.max(1)) as usize).clamp(2, 5),
    };
    let clean_base = sanitize_fake_filename_stem(base_name);
    let escaped_base = xml_escape(&clean_base);
    let base_count = total_pages / parts;
    let rem = total_pages % parts;

    let mut output_paths = Vec::with_capacity(parts);
    let mut part_page_counts = Vec::with_capacity(parts);
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);

    for idx in 0..parts {
        let part_num = idx + 1;
        let pages_in_part = base_count + usize::from(idx < rem);
        let part_path = dest_dir.join(format!("{clean_base} - Part {part_num:02}.cbz"));
        let file = File::create(&part_path)?;
        let mut zip = zip::ZipWriter::new(file);
        if let Some(jpeg) = generate_fake_cover_jpeg(*cover_seq) {
            zip.start_file("0001.jpg", stored)?;
            zip.write_all(&jpeg)?;
        }
        *cover_seq += 1;
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<ComicInfo><Title>{escaped_base} - Part {part_num:02}</Title><Number>{part_num}</Number><Count>{parts}</Count></ComicInfo>\n"
        );
        zip.start_file("ComicInfo.xml", stored)?;
        zip.write_all(xml.as_bytes())?;
        zip.finish()?;

        output_paths.push(part_path);
        part_page_counts.push(pages_in_part);
    }

    Ok((output_paths, part_page_counts))
}

pub(super) fn create_fake_sdr_backup(
    root: &Path,
    device_books: &[RemoteBookEntry],
) -> anyhow::Result<(SdrBackupSummary, Vec<SdrBackupSummary>)> {
    let backups_root = root.join("sdr-backups");
    let now = Utc::now();
    let created_at = now.to_rfc3339();
    let suffix = &Uuid::new_v4().simple().to_string()[..6];
    let id = format!("sdr-{}-{suffix}", now.format("%Y%m%d-%H%M%S"));
    let backup_dir = backups_root.join(&id);
    let files_dir = backup_dir.join("files");
    fs::create_dir_all(&files_dir)?;

    let mut book_count = 0usize;
    let mut file_count = 0usize;
    let mut total_bytes = 0u64;

    for book in device_books {
        let rel = if book.relative_path.is_empty() {
            &book.filename
        } else {
            &book.relative_path
        };
        let stem = Path::new(rel)
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("book");
        let parent_rel = Path::new(rel).parent().unwrap_or_else(|| Path::new(""));
        let sdr_dir = files_dir.join(parent_rel).join(format!("{stem}.sdr"));
        fs::create_dir_all(&sdr_dir)?;

        let payload = serde_json::json!({
            "title": book.title,
            "asin": book.asin.as_deref().unwrap_or(""),
            "progress": 0.42,
        })
        .to_string();
        let yjr_path = sdr_dir.join(format!("{stem}.kfx-yjr"));
        fs::write(&yjr_path, payload.as_bytes())?;
        book_count += 1;
        file_count += 1;
        total_bytes = total_bytes.saturating_add(payload.len() as u64);
    }

    let summary = SdrBackupSummary {
        id,
        created_at,
        device_name: FAKE_DEVICE_NAME.into(),
        book_count,
        file_count,
        total_bytes,
        path: backup_dir.clone(),
    };
    fs::write(
        backup_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&summary)?,
    )?;

    let all_backups = list_sdr_backups(&backups_root);
    Ok((summary, all_backups))
}
