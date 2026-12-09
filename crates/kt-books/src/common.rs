//! Shared internal helpers across `books`, `merger`, and `splitter`.

use anyhow::Result;
use kt_media::images::encode_opaque_jpeg_rgb;
use kt_pdf::pdf_comic::{PdfComicDocument, PdfPageOutput, PdfWorkerSession};
use std::{fs, path::PathBuf};

pub(crate) const COPY_BUF_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_CBT_ENTRY_BYTES: u64 = 128 * 1024 * 1024;
pub(crate) const MAX_COMIC_INFO_BYTES: u64 = 1024 * 1024;
pub(crate) const PDF_ARCHIVE_TARGET_MAX_EDGE: u32 = 2400;

/// RAII guard that recursively deletes a temporary staging directory on drop.
pub(crate) struct TempDirGuard(pub(crate) Option<PathBuf>);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fs::remove_dir_all(p);
        }
    }
}

pub(crate) fn has_supported_image_ext(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        ext.eq_ignore_ascii_case("jpg")
            || ext.eq_ignore_ascii_case("jpeg")
            || ext.eq_ignore_ascii_case("png")
            || ext.eq_ignore_ascii_case("webp")
            || ext.eq_ignore_ascii_case("gif")
    })
}

pub(crate) fn extract_pdf_page_bytes<'a>(
    doc: &'a PdfComicDocument,
    page_idx: usize,
    session: &mut PdfWorkerSession<'a>,
) -> Result<Vec<u8>> {
    match doc.extract_page_output(page_idx, PDF_ARCHIVE_TARGET_MAX_EDGE, session)? {
        PdfPageOutput::RawJpeg(bytes) => Ok(bytes),
        PdfPageOutput::Rgb(rgb) => encode_opaque_jpeg_rgb(&rgb, 95),
    }
}
