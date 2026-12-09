use super::{
    COVER_TARGET_MAX_DIM, DEFAULT_PAGE_RECT, MAX_INDEXED_PAGES,
    content::analyze_page_node,
    hayro_render::{
        normalize_cover_output, normalize_cover_rgb, parse_hayro_pdf, render_page_hayro_rgb,
    },
    tier1::{try_extract_largest_image_best_effort_output, try_extract_page_tier1_output},
    types::{ComicIndexSource, IndexedComicPage, PageNodeEntry, PdfPageOutput},
};
use crate::pdf_lowlevel::{
    PdfFileIndex, PdfPageNodeInfo, StreamSource, collect_page_nodes_from_source,
    extract_pdf_outlines_from_source, find_catalog_obj_num_from_source,
};
use anyhow::{Context, Result, bail};
use hayro::{RenderCache, hayro_syntax::Pdf};
use kt_media::images::{
    CustomPageSession, CustomPageSource, RenderedPageSource, encode_opaque_jpeg_rgb,
};
use std::{
    collections::HashMap,
    fs::{self, File},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

/// Reusable per-worker PDF extraction session keeping one open `File` handle (zero `File::open`
/// per strip/stream) and one warm `hayro::RenderCache` (reused across all Tier-2 pages).
pub struct PdfWorkerSession<'a> {
    doc: &'a PdfComicDocument,
    file: Option<File>,
    render_cache: RenderCache<'a>,
}

/// Lightweight, thread-safe (`Send + Sync`) handle for extracting/rendering comic PDF pages
/// without loading multi-GB files or holding decoded bitmaps in RAM.
pub struct PdfComicDocument {
    inner: Box<PdfComicDocumentInner>,
}

struct PdfComicDocumentInner {
    path: PathBuf,
    index: PdfFileIndex,
    page_nodes: Vec<PageNodeEntry>,
    pages: Vec<OnceLock<IndexedComicPage>>,
    chapters: HashMap<usize, String>,
    raw_bytes: OnceLock<std::result::Result<Arc<Vec<u8>>, String>>,
    hayro_pdf: OnceLock<std::result::Result<Arc<Pdf>, String>>,
}

impl PdfComicDocument {
    /// Open a comic PDF lazily backed by the seeking random-access [`PdfFileIndex`].
    /// Per-page content streams are analyzed on demand into lock-free `OnceLock` slots,
    /// and Tier-2 `hayro` bytes (`Arc<Vec<u8>>`) are loaded ONLY if a page actually needs Tier 2.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_lazy(path)
    }

    /// Explicitly open a comic PDF with lazy per-page indexing (`Vec<OnceLock<IndexedComicPage>>`),
    /// avoiding full-file reads and upfront per-page content stream parsing for instant single-page
    /// preview, cover extraction, and reading-direction sampling.
    pub fn open_lazy(path: &Path) -> Result<Self> {
        let index = PdfFileIndex::open(path)?;
        if index.is_encrypted() {
            bail!("Encrypted or DRM-protected PDFs are not supported.");
        }

        let mut file_opt = index.open_file_if_seeking()?;
        let (page_nodes_info, chapters) = {
            let mut reader = index.reader(file_opt.as_mut());
            let nodes = collect_page_nodes_from_source(&mut reader);
            let mut page_obj_to_idx: HashMap<u32, usize> = HashMap::with_capacity(nodes.len());
            for (idx, node) in nodes.iter().enumerate() {
                page_obj_to_idx.insert(node.obj_num, idx);
            }
            let catalog_num = find_catalog_obj_num_from_source(&mut reader);
            let outlines =
                extract_pdf_outlines_from_source(&mut reader, catalog_num, &page_obj_to_idx);
            let mut chapters: HashMap<usize, String> = HashMap::new();
            for item in outlines {
                if item.page_index < nodes.len() {
                    chapters.entry(item.page_index).or_insert(item.title);
                }
            }
            (nodes, chapters)
        };

        Self::from_indexed(path, index, &page_nodes_info, chapters, None)
    }

    /// Construct a lazy [`PdfComicDocument`] reusing an already-open [`PdfFileIndex`],
    /// pre-walked `page_nodes`, optional pre-extracted `chapters`, and optional pre-parsed
    /// `hayro` [`Pdf`] handle (avoiding duplicate file opens, XRef parses, and page-tree walks).
    pub fn from_indexed(
        path: &Path,
        index: PdfFileIndex,
        page_nodes_info: &[PdfPageNodeInfo],
        chapters: HashMap<usize, String>,
        preparsed_hayro: Option<Arc<Pdf>>,
    ) -> Result<Self> {
        if index.is_encrypted() {
            bail!("Encrypted or DRM-protected PDFs are not supported.");
        }
        let page_nodes: Vec<PageNodeEntry> =
            page_nodes_info.iter().map(PageNodeEntry::from).collect();
        let raw_bytes = OnceLock::new();
        if let Some(arc) = index.raw_bytes_arc() {
            let _ = raw_bytes.set(Ok(arc));
        }
        let mut pages: Vec<OnceLock<IndexedComicPage>> =
            (0..page_nodes.len()).map(|_| OnceLock::new()).collect();
        let hayro_pdf = OnceLock::new();
        if let Some(pdf) = preparsed_hayro {
            let _ = hayro_pdf.set(Ok(pdf));
        }

        if pages.is_empty() {
            let bytes_res = raw_bytes
                .get_or_init(|| {
                    fs::read(path)
                        .map(Arc::new)
                        .map_err(|e| format!("Couldn't read PDF {}: {e}", path.display()))
                })
                .clone();
            if let Ok(arc_bytes) = bytes_res
                && let Ok(pdf) = parse_hayro_pdf(arc_bytes)
            {
                let count = pdf.pages().len().min(MAX_INDEXED_PAGES);
                if count > 0 {
                    pages = (0..count)
                        .map(|_| {
                            let cell = OnceLock::new();
                            let _ = cell.set(IndexedComicPage {
                                page_box: DEFAULT_PAGE_RECT,
                                rotation: 0,
                                drawn_images: Vec::new(),
                                total_image_coverage: 0.0,
                                visible_text_chars: 0,
                                ocr_text_chars: 0,
                                vector_paint_ops: 0,
                                has_inline_image: false,
                            });
                            cell
                        })
                        .collect();
                    let _ = hayro_pdf.set(Ok(pdf));
                }
            }
        }

        if pages.is_empty() {
            bail!("This PDF contains no readable pages.");
        }

        Ok(Self {
            inner: Box::new(PdfComicDocumentInner {
                path: path.to_path_buf(),
                index,
                page_nodes,
                pages,
                chapters,
                raw_bytes,
                hayro_pdf,
            }),
        })
    }

    /// Extract page 0 as a cover JPEG only if page 0 actually contains a raster cover image,
    /// reusing this document's [`PdfFileIndex`], page-0 analysis cache, and lazy `hayro::Pdf`.
    pub fn extract_cover_jpeg_if_raster(&self) -> Option<Vec<u8>> {
        if self.inner.index.is_encrypted() || self.inner.pages.is_empty() {
            return None;
        }
        let mut owned_file = self.inner.index.open_file_if_seeking().ok().flatten();
        let page0 = self.get_or_analyze_page(0, owned_file.as_mut());
        let has_raster = page0.has_inline_image
            || page0.total_image_coverage >= 0.15
            || page0
                .drawn_images
                .iter()
                .any(|img| img.width >= 120 && img.height >= 160);
        if !has_raster {
            return None;
        }

        let tier1 = if let Some(raw) = self.inner.index.raw_bytes_slice() {
            let mut src = StreamSource::Slice(raw);
            try_extract_page_tier1_output(page0, &mut src)
        } else if let Some(f) = owned_file.as_mut() {
            let mut src = StreamSource::File(f);
            try_extract_page_tier1_output(page0, &mut src)
        } else {
            None
        };
        if let Some(output) = tier1 {
            return normalize_cover_output(output, COVER_TARGET_MAX_DIM);
        }

        if let Ok(pdf) = self.get_hayro_pdf() {
            let cache = RenderCache::new();
            if let Ok(rgb) = render_page_hayro_rgb(pdf, 0, COVER_TARGET_MAX_DIM, &cache) {
                return normalize_cover_rgb(rgb, COVER_TARGET_MAX_DIM);
            }
        }

        let best = if let Some(raw) = self.inner.index.raw_bytes_slice() {
            let mut src = StreamSource::Slice(raw);
            try_extract_largest_image_best_effort_output(page0, &mut src)
        } else if let Some(f) = owned_file.as_mut() {
            let mut src = StreamSource::File(f);
            try_extract_largest_image_best_effort_output(page0, &mut src)
        } else {
            None
        };
        best.and_then(|out| normalize_cover_output(out, COVER_TARGET_MAX_DIM))
    }

    pub fn file_index(&self) -> &PdfFileIndex {
        &self.inner.index
    }

    /// Pre-index all unanalyzed pages in parallel using `std::thread::scope` (ideal before bulk
    /// conversion), reusing one `File` handle per worker thread.
    pub fn prewarm_all_pages(&self) {
        let total = self.inner.page_nodes.len().min(self.inner.pages.len());
        if total == 0 {
            return;
        }
        if total < 4 {
            let mut file_opt = self.inner.index.open_file_if_seeking().ok().flatten();
            for idx in 0..total {
                let _ = self.get_or_analyze_page(idx, file_opt.as_mut());
            }
            return;
        }
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 16)
            .min(total)
            .max(1);
        let chunk_size = total.div_ceil(workers);
        std::thread::scope(|s| {
            for start in (0..total).step_by(chunk_size) {
                let end = (start + chunk_size).min(total);
                s.spawn(move || {
                    let mut file_opt = self.inner.index.open_file_if_seeking().ok().flatten();
                    for idx in start..end {
                        let _ = self.get_or_analyze_page(idx, file_opt.as_mut());
                    }
                });
            }
        });
    }

    pub fn page_count(&self) -> usize {
        self.inner.pages.len()
    }

    /// Map of 0-based page index -> outline/bookmark title (for KFX chapter TOC).
    pub fn chapter_map(&self) -> &HashMap<usize, String> {
        &self.inner.chapters
    }

    /// Open a reusable per-worker session holding one open `File` descriptor and one warm
    /// `hayro::RenderCache` for repeated calls to [`Self::extract_page_output`].
    pub fn new_worker_session(&self) -> Result<PdfWorkerSession<'_>> {
        let file = File::open(&self.inner.path)
            .with_context(|| format!("Couldn't open PDF {}", self.inner.path.display()))?;
        Ok(PdfWorkerSession {
            doc: self,
            file: Some(file),
            render_cache: RenderCache::new(),
        })
    }

    fn get_or_analyze_page(&self, page_index: usize, file: Option<&mut File>) -> &IndexedComicPage {
        self.inner.pages[page_index].get_or_init(|| {
            let Some(node) = self.inner.page_nodes.get(page_index) else {
                return IndexedComicPage {
                    page_box: DEFAULT_PAGE_RECT,
                    rotation: 0,
                    drawn_images: Vec::new(),
                    total_image_coverage: 0.0,
                    visible_text_chars: 0,
                    ocr_text_chars: 0,
                    vector_paint_ops: 0,
                    has_inline_image: false,
                };
            };
            let mut owned_file = if file.is_none() {
                self.inner.index.open_file_if_seeking().ok().flatten()
            } else {
                None
            };
            let active_file = file.or(owned_file.as_mut());
            let mut src = ComicIndexSource::FileIndex {
                index: &self.inner.index,
                file: active_file,
            };
            analyze_page_node(node, &mut src)
        })
    }

    fn get_raw_bytes(&self) -> Result<&Arc<Vec<u8>>> {
        let entry = self.inner.raw_bytes.get_or_init(|| {
            if let Some(arc) = self.inner.index.raw_bytes_arc() {
                return Ok(arc);
            }
            fs::read(&self.inner.path)
                .map(Arc::new)
                .map_err(|e| format!("Couldn't read PDF {}: {e}", self.inner.path.display()))
        });
        match entry {
            Ok(bytes) => Ok(bytes),
            Err(msg) => bail!("{msg}"),
        }
    }

    fn get_hayro_pdf(&self) -> Result<&Arc<Pdf>> {
        let entry = self.inner.hayro_pdf.get_or_init(|| {
            let bytes = match self.get_raw_bytes() {
                Ok(b) => Arc::clone(b),
                Err(e) => return Err(e.to_string()),
            };
            parse_hayro_pdf(bytes)
        });
        match entry {
            Ok(pdf) => Ok(pdf),
            Err(msg) => bail!("{msg}"),
        }
    }

    /// Extract or render 0-based `page_index` directly into [`PdfPageOutput::RawJpeg`] (unrotated
    /// single-image `/DCTDecode` passthrough) or [`PdfPageOutput::Rgb`] (Flate, rotated, multi-strip,
    /// or Tier-2 `hayro`), reusing `session.file` and `session.render_cache` across pages.
    pub fn extract_page_output<'a>(
        &'a self,
        page_index: usize,
        target_max_edge: u32,
        session: &mut PdfWorkerSession<'a>,
    ) -> Result<PdfPageOutput> {
        if page_index >= self.inner.pages.len() {
            bail!(
                "PDF page index {} out of range ({} pages).",
                page_index,
                self.inner.pages.len()
            );
        }

        if self.inner.index.raw_bytes_slice().is_none() && session.file.is_none() {
            session.file = Some(
                File::open(&self.inner.path)
                    .with_context(|| format!("Couldn't open PDF {}", self.inner.path.display()))?,
            );
        }

        let page = self.get_or_analyze_page(page_index, session.file.as_mut());

        // Tier 1: Fast lossless JPEG passthrough or pure-Rust RGB decode reusing `session.file`.
        let tier1_out = if let Some(raw) = self.inner.index.raw_bytes_slice() {
            let mut src = StreamSource::Slice(raw);
            try_extract_page_tier1_output(page, &mut src)
        } else if let Some(f) = session.file.as_mut() {
            let mut src = StreamSource::File(f);
            try_extract_page_tier1_output(page, &mut src)
        } else {
            None
        };
        if let Some(output) = tier1_out {
            return Ok(output);
        }

        // Tier 2: Pure-Rust cross-platform full-fidelity rasterization via `hayro`
        // reusing `session.render_cache` across all Tier-2 pages on this worker.
        match self.get_hayro_pdf().and_then(|pdf| {
            render_page_hayro_rgb(pdf, page_index, target_max_edge, &session.render_cache)
        }) {
            Ok(rgb) => Ok(PdfPageOutput::Rgb(rgb)),
            Err(hayro_err) => {
                let best_effort = if let Some(raw) = self.inner.index.raw_bytes_slice() {
                    let mut src = StreamSource::Slice(raw);
                    try_extract_largest_image_best_effort_output(page, &mut src)
                } else if let Some(f) = session.file.as_mut() {
                    let mut src = StreamSource::File(f);
                    try_extract_largest_image_best_effort_output(page, &mut src)
                } else {
                    None
                };
                best_effort.ok_or(hayro_err)
            }
        }
    }

    /// Extract or render 0-based `page_index` into encoded JPEG bytes.
    /// `target_max_dim`: target long-edge pixels when rendering via Tier-2 `hayro` rasterizer
    /// (e.g. `2400` for high-res KFX, `1200` for preview; `0` defaults to `2200`).
    pub fn extract_page_image_bytes(
        &self,
        page_index: usize,
        target_max_dim: u32,
    ) -> Result<Vec<u8>> {
        let mut session = self.new_worker_session()?;
        match self.extract_page_output(page_index, target_max_dim, &mut session)? {
            PdfPageOutput::RawJpeg(bytes) => Ok(bytes),
            PdfPageOutput::Rgb(rgb) => encode_opaque_jpeg_rgb(&rgb, 95),
        }
    }
}

impl CustomPageSession for PdfWorkerSession<'_> {
    fn extract_page(&mut self, index: usize, target_max_dim: u32) -> Result<RenderedPageSource> {
        let doc = self.doc;
        match doc.extract_page_output(index, target_max_dim, self)? {
            PdfPageOutput::RawJpeg(bytes) => Ok(RenderedPageSource::RawJpeg(bytes)),
            PdfPageOutput::Rgb(rgb) => Ok(RenderedPageSource::Rgb(rgb)),
        }
    }
}

impl CustomPageSource for PdfComicDocument {
    fn page_count(&self) -> usize {
        Self::page_count(self)
    }

    fn prewarm_all_pages(&self) {
        Self::prewarm_all_pages(self);
    }

    fn page_label(&self, index: usize) -> String {
        format!("page-{:04}.jpg", index + 1)
    }

    fn chapter_for_page(&self, index: usize) -> Option<String> {
        self.chapter_map().get(&index).cloned()
    }

    fn create_worker_session(&self) -> Box<dyn CustomPageSession + '_> {
        let file = File::open(&self.inner.path).ok();
        Box::new(PdfWorkerSession {
            doc: self,
            file,
            render_cache: RenderCache::new(),
        })
    }
}

/// Convenience helper for single-page extraction (cover, preview, page-as-cover).
/// Returns `(image_bytes, total_pages)`.
pub fn extract_pdf_page_image_bytes(
    path: &Path,
    page_index: usize,
    target_max_dim: u32,
) -> Result<(Vec<u8>, usize)> {
    let doc = PdfComicDocument::open_lazy(path)?;
    let total = doc.page_count();
    let bytes = doc.extract_page_image_bytes(page_index, target_max_dim)?;
    Ok((bytes, total))
}
