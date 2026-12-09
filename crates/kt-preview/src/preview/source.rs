use anyhow::{Context, Result, bail};
use image::{DynamicImage, ImageDecoder as _, ImageReader, RgbImage, metadata::Orientation};
use kt_media::{
    archives::{CbtArchiveIndex, ComicArchiveKind, detect_comic_archive_kind, inspect_cbr_or_cb7},
    filters::convert_icc_to_srgb_in_place,
    images::{
        cbz_scan_central_dir, image_paths, into_flatten_to_rgb, is_pdf_path,
        try_decode_simple_jpeg_rgb,
    },
};
use kt_pdf::pdf_comic::{PdfComicDocument, PdfPageOutput};
use std::{
    fs::{self, File},
    io::{Cursor, Read as _},
    path::{Path, PathBuf},
    sync::Arc,
    time::UNIX_EPOCH,
};

pub(super) enum CachedPreviewSource {
    Folder(Vec<PathBuf>),
    Cbz {
        entries: Vec<String>,
        archive: Box<zip::ZipArchive<File>>,
    },
    Cbt {
        entries: Vec<String>,
        index: CbtArchiveIndex,
        file: File,
    },
    Pdf {
        doc: Arc<PdfComicDocument>,
        page_count: usize,
    },
    CbrCb7 {
        entries: Vec<String>,
    },
}

impl CachedPreviewSource {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Folder(paths) => paths.len(),
            Self::Cbz { entries, .. } | Self::Cbt { entries, .. } | Self::CbrCb7 { entries } => {
                entries.len()
            }
            Self::Pdf { page_count, .. } => *page_count,
        }
    }
}

pub(super) fn file_stamp(path: &Path) -> Result<(u64, u128)> {
    let meta = fs::metadata(path)
        .with_context(|| format!("Couldn't inspect comic source {}", path.display()))?;
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Ok((meta.len(), mtime_nanos))
}

pub(super) fn decode_image_bytes_to_rgb(raw_bytes: &[u8]) -> Result<RgbImage> {
    if let Some(mut rgb) = try_decode_simple_jpeg_rgb(raw_bytes)
        && rgb.width() > 0
        && rgb.height() > 0
    {
        convert_icc_to_srgb_in_place(&mut rgb, raw_bytes);
        return Ok(rgb);
    }
    let reader = ImageReader::new(Cursor::new(raw_bytes))
        .with_guessed_format()
        .context("Couldn't detect comic page image format.")?;
    let mut decoder = reader
        .into_decoder()
        .context("Couldn't decode comic page.")?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut decoded = DynamicImage::from_decoder(decoder).context("Couldn't decode comic page.")?;
    if orientation != Orientation::NoTransforms {
        decoded.apply_orientation(orientation);
    }
    let mut rgb = into_flatten_to_rgb(decoded);
    if rgb.width() == 0 || rgb.height() == 0 {
        bail!("Comic page has zero dimensions.");
    }
    convert_icc_to_srgb_in_place(&mut rgb, raw_bytes);
    Ok(rgb)
}

pub(super) fn decode_pdf_page_to_rgb(
    doc: &PdfComicDocument,
    page_index: usize,
    target_max_edge: u32,
) -> Result<RgbImage> {
    let mut session = doc.new_worker_session()?;
    let rgb = match doc.extract_page_output(page_index, target_max_edge, &mut session)? {
        PdfPageOutput::RawJpeg(bytes) => decode_image_bytes_to_rgb(&bytes)?,
        PdfPageOutput::Rgb(rgb) => rgb,
    };
    if rgb.width() == 0 || rgb.height() == 0 {
        bail!("Comic page has zero dimensions.");
    }
    Ok(rgb)
}

pub(super) fn read_cbz_entry_from_archive(
    archive: &mut zip::ZipArchive<File>,
    entry_name: &str,
) -> Result<Vec<u8>> {
    let mut entry = archive
        .by_name(entry_name)
        .with_context(|| format!("Couldn't read {entry_name} from comic archive."))?;
    let mut buf = Vec::with_capacity(entry.size().min(64 * 1024 * 1024) as usize);
    entry.read_to_end(&mut buf)?;
    Ok(buf)
}

pub(super) fn open_preview_source(source: &Path) -> Result<(CachedPreviewSource, Option<Vec<u8>>)> {
    if is_pdf_path(source) {
        let doc = Arc::new(PdfComicDocument::open_lazy(source)?);
        let page_count = doc.page_count();
        if page_count == 0 {
            bail!("No comic pages found in that PDF.");
        }
        return Ok((CachedPreviewSource::Pdf { doc, page_count }, None));
    }

    match detect_comic_archive_kind(source) {
        Some(ComicArchiveKind::Cbz) => {
            let file = File::open(source)
                .with_context(|| format!("Couldn't open CBZ archive {}", source.display()))?;
            let archive = zip::ZipArchive::new(file)
                .with_context(|| format!("Couldn't read CBZ archive {}", source.display()))?;
            let (entries, _) = cbz_scan_central_dir(&archive)
                .map_err(|_| anyhow::anyhow!("No comic images found in that archive."))?;
            Ok((
                CachedPreviewSource::Cbz {
                    entries,
                    archive: Box::new(archive),
                },
                None,
            ))
        }
        Some(ComicArchiveKind::Cbt) => {
            let index = CbtArchiveIndex::open(source)?;
            let entries = index.image_entries()?;
            if entries.is_empty() {
                bail!("No comic images found in that archive.");
            }
            let file = File::open(source)
                .with_context(|| format!("Couldn't open CBT archive {}", source.display()))?;
            Ok((
                CachedPreviewSource::Cbt {
                    entries,
                    index,
                    file,
                },
                None,
            ))
        }
        Some(ComicArchiveKind::Cbr | ComicArchiveKind::Cb7) => {
            let inspected = inspect_cbr_or_cb7(source)?;
            if inspected.entries.is_empty() {
                bail!("No comic images found in that archive.");
            }
            Ok((
                CachedPreviewSource::CbrCb7 {
                    entries: inspected.entries,
                },
                inspected.first_image_bytes,
            ))
        }
        None => {
            let paths = image_paths(source)?;
            if paths.is_empty() {
                bail!("No comic images found in that folder.");
            }
            Ok((CachedPreviewSource::Folder(paths), None))
        }
    }
}
