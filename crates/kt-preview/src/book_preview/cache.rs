use super::{epub_open::open_epub_lazy, kfx::open_kfx_preview};
use anyhow::{Result, bail};
use kt_core::{
    doc_format::{NormalizedBook, detect_doc_format},
    settings::PdfMode,
};
use kt_doc_formats::{
    doc_formats::parse_doc_file,
    mobi_kfx::{ExtractedMobi, extract_mobi_content},
};
use kt_pdf::{pdf_comic::PdfComicDocument, pdf_kfx::extract_pdf_text_as_book};
use std::{
    collections::HashMap,
    fs::File,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

pub(super) type BookCacheKey = (PathBuf, u64, u128, PdfMode);

pub(super) struct CachedEpub {
    pub(super) archive: Box<zip::ZipArchive<File>>,
    pub(super) spine_paths: Vec<String>,
    pub(super) spine_titles: Vec<String>,
    pub(super) cover_zip_path: Option<String>,
    pub(super) is_fixed_layout: bool,
    pub(super) book_title: String,
    pub(super) css_cache: HashMap<String, String>,
}

pub(super) enum CachedBookSource {
    Epub(CachedEpub),
    Normalized {
        book: Arc<NormalizedBook>,
        book_title: String,
    },
    Mobi {
        mobi: Arc<ExtractedMobi>,
        book_title: String,
    },
    PdfPrintReplica {
        doc: Arc<PdfComicDocument>,
        page_count: usize,
        book_title: String,
    },
    Kfx {
        sections: Vec<(String, Vec<String>)>,
        cover_bytes: Option<Vec<u8>>,
        book_title: String,
    },
}

pub(super) struct BookPreviewCache {
    pub(super) key: BookCacheKey,
    pub(super) calibre_fallback_cover: Option<PathBuf>,
    pub(super) source: CachedBookSource,
}

static BOOK_PREVIEW_CACHE: OnceLock<Mutex<Option<BookPreviewCache>>> = OnceLock::new();

pub(super) fn book_preview_cache() -> &'static Mutex<Option<BookPreviewCache>> {
    BOOK_PREVIEW_CACHE.get_or_init(|| Mutex::new(None))
}

pub(super) fn open_cached_book_source(
    source: &Path,
    fallback_title: &str,
    pdf_mode: PdfMode,
) -> Result<CachedBookSource> {
    if detect_doc_format(source).is_some() {
        let book = Arc::new(parse_doc_file(source, fallback_title)?);
        let book_title = if book.title.trim().is_empty() {
            fallback_title.to_owned()
        } else {
            book.title.trim().to_owned()
        };
        return Ok(CachedBookSource::Normalized { book, book_title });
    }

    let ext = source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    match ext.as_str() {
        "epub" => open_epub_lazy(source, fallback_title),
        "pdf" => {
            if pdf_mode == PdfMode::Reflow {
                let book = Arc::new(extract_pdf_text_as_book(source, fallback_title)?);
                let book_title = if book.title.trim().is_empty() {
                    fallback_title.to_owned()
                } else {
                    book.title.trim().to_owned()
                };
                Ok(CachedBookSource::Normalized { book, book_title })
            } else {
                let doc = Arc::new(PdfComicDocument::open_lazy(source)?);
                let page_count = doc.page_count();
                if page_count == 0 {
                    bail!("That PDF has no pages to preview.");
                }
                Ok(CachedBookSource::PdfPrintReplica {
                    doc,
                    page_count,
                    book_title: fallback_title.to_owned(),
                })
            }
        }
        "mobi" | "prc" | "azw" | "azw3" => {
            let mobi = Arc::new(extract_mobi_content(source)?);
            let book_title = if mobi.title.trim().is_empty() {
                fallback_title.to_owned()
            } else {
                mobi.title.trim().to_owned()
            };
            Ok(CachedBookSource::Mobi { mobi, book_title })
        }
        "kfx" | "azw8" => open_kfx_preview(source, fallback_title),
        _ => bail!("Book preview isn't available for .{ext} files yet."),
    }
}
