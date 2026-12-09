use super::{Book, Status, human_bytes, restore_books};
use crate::settings::{KindleModel, PdfMode, Settings};
use std::path::PathBuf;

#[test]
fn interrupted_work_is_recoverable_but_completion_is_retained() {
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("queue.json");
    let mut interrupted = Book::new("/tmp/book.epub".into());
    interrupted.status = Status::Copying;
    let mut complete = Book::new("/tmp/done.epub".into());
    complete.status = Status::Complete;
    std::fs::write(&path, serde_json::to_vec(&[interrupted, complete]).unwrap()).unwrap();
    let restored = restore_books(&path).unwrap();
    assert_eq!(restored[0].status, Status::Failed);
    assert_eq!(restored[1].status, Status::Complete);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn converted_books_stay_editable_and_invalidate_stale_output_on_edit() {
    let mut book = Book::new("/tmp/comic".into());
    assert!(!book.editable());
    book.kind = "comic".into();
    book.status = Status::Ready;
    book.output = Some(PathBuf::from("/tmp/book.kfx"));
    book.output_bytes = 12345;
    assert!(book.editable());

    book.invalidate_output_on_edit();
    assert_eq!(book.status, Status::Queued);
    assert!(book.output.is_none());
    assert_eq!(book.output_bytes, 0);

    book.status = Status::Complete;
    assert!(!book.editable());
}

#[test]
fn human_bytes_formats_small_and_large_sizes() {
    assert_eq!(human_bytes(512), "512 B");
    assert_eq!(human_bytes(4_096), "4.0 KB");
    assert_eq!(human_bytes(256 * 1024), "256 KB");
    assert_eq!(human_bytes(5 * 1024 * 1024), "5.0 MB");
    assert_eq!(human_bytes(2 * 1024 * 1024 * 1024), "2.00 GB");
}

#[test]
fn pdf_mode_resolution_and_overrides_avoid_double_counting() {
    let mut settings = Settings::default();
    let mut book = Book::new(PathBuf::from("/tmp/comic.pdf"));
    assert!(book.overrides.is_empty());
    assert_eq!(book.overrides.count(), 0);
    assert_eq!(book.effective_pdf_mode(&settings), PdfMode::PrintReplica);

    book.pdf_detected_comic = true;
    assert_eq!(book.effective_pdf_mode(&settings), PdfMode::Comic);
    let job = book.to_convert_job_for_model(&settings, None);
    assert!(job.pdf_comic);
    assert!(!job.pdf_reflow);
    assert!(job.clean_scans);

    settings.auto_detect_pdf_comics = false;
    assert_eq!(book.effective_pdf_mode(&settings), PdfMode::PrintReplica);
    settings.pdf_reflow = true;
    assert_eq!(book.effective_pdf_mode(&settings), PdfMode::Reflow);

    book.overrides.pdf_reflow = Some(false);
    assert_eq!(book.overrides.count(), 1);
    assert_eq!(book.effective_pdf_mode(&settings), PdfMode::PrintReplica);

    book.overrides.pdf_mode = Some(PdfMode::Comic);
    book.overrides.clean_scans = Some(false);
    assert!(!book.overrides.is_empty());
    assert_eq!(book.overrides.count(), 2);
    assert_eq!(book.effective_pdf_mode(&settings), PdfMode::Comic);

    let overridden_job = book.to_convert_job_for_model(&settings, None);
    assert!(overridden_job.pdf_comic);
    assert!(!overridden_job.pdf_reflow);
    assert!(!overridden_job.clean_scans);

    book.overrides.clear();
    assert!(book.overrides.is_empty());
    assert_eq!(book.overrides.count(), 0);
}

#[test]
fn rainbow_eraser_only_defaults_on_for_color_kindles() {
    let settings = Settings::default();
    assert!(settings.rainbow_eraser);
    let book = Book::new(PathBuf::from("/tmp/manga.cbz"));

    let bw_job = book.to_convert_job_for_model(&settings, Some(KindleModel::Paperwhite12));
    assert!(!bw_job.rainbow_eraser);

    let color_job = book.to_convert_job_for_model(&settings, Some(KindleModel::Colorsoft));
    assert!(color_job.rainbow_eraser);

    let mut forced = book.clone();
    forced.overrides.rainbow_eraser = Some(true);
    let forced_job = forced.to_convert_job_for_model(&settings, Some(KindleModel::Paperwhite12));
    assert!(forced_job.rainbow_eraser);
}
