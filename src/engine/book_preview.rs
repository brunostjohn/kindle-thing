use crate::{
    engine::{
        calibre::{is_calibre_book_folder, parse_calibre_book_folder},
        covers::{generate_typographic_cover_jpeg, load_custom_cover_jpeg},
        doc_formats::{NormalizedBook, detect_doc_format, parse_doc_file},
        filters::resize_rgb_fast,
        fixed_epub::is_fixed_layout_epub_opf,
        images::{encode_opaque_jpeg_rgb, into_flatten_to_rgb, is_pdf_path},
        kfx::KfxContainer,
        mobi_kfx::{ExtractedMobi, extract_mobi_content},
        pdf_comic::{PdfComicDocument, PdfPageOutput},
        pdf_kfx::extract_pdf_text_as_book,
        typography::{
            CustomCssOverrides, LiveTextAlign, ReadingPreset, TypographyConfig,
            parse_custom_css_overrides,
        },
    },
    settings::{KindleModel, PdfMode},
};
use anyhow::{Context, Result, bail};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink};
use image::{ImageReader, RgbImage};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use pic_scale::ResamplingFunction;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Cursor, Read as _},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, PoisonError},
    time::UNIX_EPOCH,
};

const MAX_XML_ENTRY_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CHAPTER_BYTES: u64 = 8 * 1024 * 1024;
const MAX_CSS_BYTES: u64 = 1024 * 1024;
const MAX_IMAGE_ENTRY_BYTES: u64 = 16 * 1024 * 1024;
const MAX_INLINE_IMAGES_PER_SECTION: usize = 16;
const MAX_BLOCKS_PER_SECTION: usize = 450;
const INLINE_IMAGE_MAX_EDGE: u32 = 680;
const RASTER_PAGE_MAX_EDGE: u32 = 1100;
const COVER_PREVIEW_MAX_EDGE: u32 = 960;

#[derive(Clone, Debug)]
pub struct BookPreviewRequest {
    /// `None` opens at the default initial section (first reading chapter when
    /// available, or section 0). `Some(idx)` lazily loads that specific section.
    pub section_index: Option<usize>,
    pub typography: TypographyConfig,
    pub apply_processing: bool,
    pub kindle_model: KindleModel,
    pub pdf_mode: PdfMode,
    pub auto_generate_covers: bool,
    pub title: String,
    pub author: String,
    pub series: String,
    pub series_index: String,
    pub custom_cover: Option<PathBuf>,
}

impl Default for BookPreviewRequest {
    fn default() -> Self {
        Self {
            section_index: None,
            typography: TypographyConfig::default(),
            apply_processing: true,
            kindle_model: KindleModel::Paperwhite12,
            pdf_mode: PdfMode::PrintReplica,
            auto_generate_covers: true,
            title: String::new(),
            author: String::new(),
            series: String::new(),
            series_index: String::new(),
            custom_cover: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookPreviewSectionSummary {
    pub index: usize,
    pub title: String,
    pub is_cover: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookPreviewSpan {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
    pub underline: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BookPreviewBlock {
    Heading {
        level: u8,
        text: String,
        align: Option<LiveTextAlign>,
    },
    Paragraph {
        spans: Vec<BookPreviewSpan>,
        align: Option<LiveTextAlign>,
        is_chapter_lead: bool,
    },
    Blockquote {
        text: String,
    },
    CodeBlock {
        lines: Vec<String>,
    },
    ListItem {
        marker: String,
        spans: Vec<BookPreviewSpan>,
    },
    HorizontalRule,
    Image {
        jpeg_bytes: Vec<u8>,
        width: u32,
        height: u32,
        alt: String,
    },
    Table {
        rows: Vec<Vec<String>>,
    },
}

#[derive(Clone, Debug)]
pub enum BookPreviewContent {
    Reflow {
        chapter_title: String,
        blocks: Vec<BookPreviewBlock>,
        effective_css: CustomCssOverrides,
        publisher_sans: bool,
        applied_drop_caps: bool,
    },
    RasterPage {
        jpeg_bytes: Vec<u8>,
        caption: String,
        is_cover: bool,
        #[cfg_attr(not(test), allow(dead_code))]
        is_generated_cover: bool,
    },
}

#[derive(Clone, Debug)]
pub struct BookPreviewOutput {
    pub section_index: usize,
    pub total_sections: usize,
    pub sections: Vec<BookPreviewSectionSummary>,
    pub book_title: String,
    pub is_pdf_print_replica: bool,
    pub is_fixed_layout: bool,
    pub processing_badges: Vec<String>,
    pub content: BookPreviewContent,
}

type BookCacheKey = (PathBuf, u64, u128, PdfMode);

enum CachedBookSource {
    Epub {
        archive: Box<zip::ZipArchive<File>>,
        spine_paths: Vec<String>,
        spine_titles: Vec<String>,
        cover_zip_path: Option<String>,
        is_fixed_layout: bool,
        book_title: String,
        css_cache: HashMap<String, String>,
    },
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

struct BookPreviewCache {
    key: BookCacheKey,
    calibre_fallback_cover: Option<PathBuf>,
    source: CachedBookSource,
}

static BOOK_PREVIEW_CACHE: OnceLock<Mutex<Option<BookPreviewCache>>> = OnceLock::new();

fn book_preview_cache() -> &'static Mutex<Option<BookPreviewCache>> {
    BOOK_PREVIEW_CACHE.get_or_init(|| Mutex::new(None))
}

/// Lazily load and process a single chapter/section (or single PDF page) of any
/// supported book format (`EPUB`, `DOCX`, `FB2`, `RTF`, `ODT`, `Markdown`, `TXT`,
/// `HTML`, `MOBI`, `AZW3`, `PDF` Reflow/Print Replica, `KFX`, or Calibre folder).
pub fn render_book_section_preview(
    source: &Path,
    req: &BookPreviewRequest,
) -> Result<BookPreviewOutput> {
    let raw_source = source
        .canonicalize()
        .with_context(|| format!("Couldn't open {}", source.display()))?;
    let (resolved_source, calibre_cover) =
        if raw_source.is_dir() && is_calibre_book_folder(&raw_source) {
            let entry = parse_calibre_book_folder(&raw_source)?;
            let primary = entry
                .primary_file
                .canonicalize()
                .with_context(|| format!("Couldn't open {}", entry.primary_file.display()))?;
            (primary, entry.cover_path)
        } else {
            (raw_source, None)
        };

    let meta = fs::metadata(&resolved_source)
        .with_context(|| format!("Couldn't inspect {}", resolved_source.display()))?;
    let file_len = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let cache_key: BookCacheKey = (resolved_source.clone(), file_len, mtime, req.pdf_mode);

    let mut guard = book_preview_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);

    let need_open = guard.as_ref().is_none_or(|entry| entry.key != cache_key);
    if need_open {
        let fallback_title = if req.title.trim().is_empty() {
            resolved_source
                .file_stem()
                .and_then(|s| s.to_str())
                .map(format_stem_title)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Untitled Book".to_owned())
        } else {
            req.title.trim().to_owned()
        };
        let opened = open_cached_book_source(&resolved_source, &fallback_title, req.pdf_mode)?;
        *guard = Some(BookPreviewCache {
            key: cache_key,
            calibre_fallback_cover: calibre_cover,
            source: opened,
        });
    }

    let cache = guard
        .as_mut()
        .context("Book preview cache failed to initialize.")?;

    let effective_custom_cover = req
        .custom_cover
        .as_deref()
        .or(cache.calibre_fallback_cover.as_deref());

    let monochrome = req.apply_processing && !req.kindle_model.is_color();
    let effective_typography = if req.apply_processing {
        req.typography.clone()
    } else {
        TypographyConfig::default()
    };

    match &mut cache.source {
        CachedBookSource::PdfPrintReplica {
            doc,
            page_count,
            book_title,
        } => render_pdf_print_replica_section(
            doc,
            *page_count,
            book_title,
            effective_custom_cover,
            req,
            monochrome,
        ),
        CachedBookSource::Epub {
            archive,
            spine_paths,
            spine_titles,
            cover_zip_path,
            is_fixed_layout,
            book_title,
            css_cache,
        } => render_epub_section(
            archive,
            spine_paths,
            spine_titles,
            cover_zip_path.as_deref(),
            *is_fixed_layout,
            book_title,
            css_cache,
            effective_custom_cover,
            req,
            &effective_typography,
            monochrome,
        ),
        CachedBookSource::Normalized { book, book_title } => render_normalized_section(
            book,
            book_title,
            effective_custom_cover,
            req,
            &effective_typography,
            monochrome,
            is_pdf_path(&resolved_source),
        ),
        CachedBookSource::Mobi { mobi, book_title } => render_mobi_section(
            mobi,
            book_title,
            effective_custom_cover,
            req,
            &effective_typography,
            monochrome,
        ),
        CachedBookSource::Kfx {
            sections,
            cover_bytes,
            book_title,
        } => render_kfx_section(
            sections,
            cover_bytes.as_deref(),
            book_title,
            effective_custom_cover,
            req,
            &effective_typography,
            monochrome,
        ),
    }
}

fn open_cached_book_source(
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

fn open_epub_lazy(path: &Path, fallback_title: &str) -> Result<CachedBookSource> {
    let file =
        File::open(path).with_context(|| format!("Couldn't open EPUB {}", path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("Couldn't open EPUB ZIP archive.")?;

    let container_bytes =
        read_zip_entry_bounded(&mut archive, "META-INF/container.xml", MAX_XML_ENTRY_BYTES)
            .context("Invalid EPUB: missing META-INF/container.xml.")?;
    let container_xml = String::from_utf8_lossy(&container_bytes);
    let container_doc =
        roxmltree::Document::parse(&container_xml).context("Invalid EPUB container.xml.")?;
    let opf_path = container_doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("Invalid EPUB: missing OPF rootfile path.")?
        .to_owned();

    let opf_bytes = read_zip_entry_bounded(&mut archive, &opf_path, MAX_XML_ENTRY_BYTES)
        .with_context(|| format!("Invalid EPUB: missing OPF file {opf_path}."))?;
    let opf_xml = String::from_utf8_lossy(&opf_bytes);
    let opf_doc = roxmltree::Document::parse(&opf_xml).context("Invalid EPUB OPF document.")?;

    let is_fixed_layout = is_fixed_layout_epub_opf(&opf_doc);

    let book_title = opf_doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "metadata")
        .and_then(|meta| {
            meta.children()
                .filter(|n| n.is_element() && n.tag_name().name() == "title")
                .find_map(|t| {
                    let clean = collapse_whitespace(t.text().unwrap_or(""));
                    (!clean.is_empty()).then_some(clean)
                })
        })
        .unwrap_or_else(|| fallback_title.to_owned());

    let cover_meta_id = opf_doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "meta")
        .find(|n| {
            n.attribute("name")
                .is_some_and(|v| v.eq_ignore_ascii_case("cover"))
        })
        .and_then(|n| n.attribute("content"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut manifest: HashMap<String, (String, String, String)> = HashMap::new();
    let mut nav_path: Option<String> = None;
    let mut fallback_ncx_path: Option<String> = None;
    let mut cover_zip_path: Option<String> = None;

    if let Some(manifest_node) = opf_doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "manifest")
    {
        for item in manifest_node
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "item")
        {
            let Some(id) = item
                .attribute("id")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(href) = item
                .attribute("href")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let resolved = resolve_zip_relative(&opf_path, href);
            let media_type = item.attribute("media-type").unwrap_or("").trim().to_owned();
            let properties = item.attribute("properties").unwrap_or("").trim().to_owned();

            let is_cover_item = properties
                .split_whitespace()
                .any(|p| p.eq_ignore_ascii_case("cover-image"))
                || (cover_zip_path.is_none()
                    && cover_meta_id.as_deref() == Some(id)
                    && media_type.to_ascii_lowercase().starts_with("image/"));
            if is_cover_item {
                cover_zip_path = Some(resolved.clone());
            }

            if nav_path.is_none()
                && properties
                    .split_whitespace()
                    .any(|p| p.eq_ignore_ascii_case("nav"))
            {
                nav_path = Some(resolved.clone());
            }
            if fallback_ncx_path.is_none()
                && (media_type.eq_ignore_ascii_case("application/x-dtbncx+xml")
                    || resolved.to_ascii_lowercase().ends_with(".ncx"))
            {
                fallback_ncx_path = Some(resolved.clone());
            }

            manifest.insert(id.to_owned(), (resolved, media_type, properties));
        }
    }

    let spine_node = opf_doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "spine");
    let ncx_path = spine_node
        .and_then(|s| s.attribute("toc"))
        .and_then(|toc_id| manifest.get(toc_id.trim()))
        .map(|(p, _, _)| p.clone())
        .or(fallback_ncx_path);

    // Lazily parse TOC titles from nav or toc.ncx (tiny single XML file)
    let mut path_to_title: HashMap<String, String> = HashMap::new();
    if let Some(ref np) = nav_path
        && let Ok(bytes) = read_zip_entry_bounded(&mut archive, np, MAX_XML_ENTRY_BYTES)
    {
        collect_nav_titles(np, &String::from_utf8_lossy(&bytes), &mut path_to_title);
    }
    if path_to_title.is_empty()
        && let Some(ref ncx) = ncx_path
        && let Ok(bytes) = read_zip_entry_bounded(&mut archive, ncx, MAX_XML_ENTRY_BYTES)
    {
        collect_ncx_titles(ncx, &String::from_utf8_lossy(&bytes), &mut path_to_title);
    }

    let mut spine_paths = Vec::new();
    let mut spine_titles = Vec::new();
    if let Some(spine) = spine_node {
        for itemref in spine
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "itemref")
        {
            let Some(idref) = itemref.attribute("idref").map(str::trim) else {
                continue;
            };
            let Some((resolved, media_type, _)) = manifest.get(idref) else {
                continue;
            };
            let mt_lower = media_type.to_ascii_lowercase();
            if !mt_lower.contains("html") && !mt_lower.contains("xml") && !mt_lower.is_empty() {
                continue;
            }
            let norm = normalize_lookup_key(resolved);
            let title = path_to_title
                .get(&norm)
                .cloned()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| {
                    let stem = Path::new(resolved)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(format_stem_title)
                        .unwrap_or_default();
                    if stem.is_empty() {
                        format!("Section {}", spine_paths.len() + 1)
                    } else {
                        stem
                    }
                });
            spine_paths.push(resolved.clone());
            spine_titles.push(title);
        }
    }

    if spine_paths.is_empty() {
        bail!("No readable chapters found in that EPUB.");
    }

    Ok(CachedBookSource::Epub {
        archive: Box::new(archive),
        spine_paths,
        spine_titles,
        cover_zip_path,
        is_fixed_layout,
        book_title,
        css_cache: HashMap::new(),
    })
}

fn open_kfx_preview(path: &Path, fallback_title: &str) -> Result<CachedBookSource> {
    let data = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    let container = KfxContainer::deserialize(&data)
        .with_context(|| format!("Couldn't parse KFX container {}", path.display()))?;
    let meta = container.extract_metadata();
    let book_title = if meta.title.trim().is_empty() {
        fallback_title.to_owned()
    } else {
        meta.title.trim().to_owned()
    };
    let cover_bytes = container.extract_cover_bytes().map(|(_, bytes)| bytes);

    // Extract readable paragraphs from KFX $145 content entities if present
    let mut paragraphs = Vec::new();
    if let Some(ion) = container.root_ion(145) {
        collect_kfx_strings(ion, &mut paragraphs);
    }
    let author_display = if meta.authors.is_empty() {
        "Unknown author".to_owned()
    } else {
        meta.authors.join(", ")
    };
    let sections = if paragraphs.is_empty() {
        vec![(
            "Book Info".to_owned(),
            vec![
                format!("Title: {book_title}"),
                format!("Author: {author_display}"),
                "This file is already compiled in Kindle KFX format.".to_owned(),
            ],
        )]
    } else {
        paragraphs
            .chunks(40)
            .enumerate()
            .map(|(i, chunk)| (format!("Section {}", i + 1), chunk.to_vec()))
            .collect()
    };

    Ok(CachedBookSource::Kfx {
        sections,
        cover_bytes,
        book_title,
    })
}

fn collect_kfx_strings(val: &crate::engine::ion::IonValue, out: &mut Vec<String>) {
    use crate::engine::ion::IonValue;
    if out.len() >= 400 {
        return;
    }
    match val {
        IonValue::String(s) => {
            let clean = collapse_whitespace(s);
            if clean.chars().count() >= 12 {
                out.push(clean);
            }
        }
        IonValue::List(items) | IonValue::SExp(items) => {
            for item in items {
                collect_kfx_strings(item, out);
            }
        }
        IonValue::Struct(fields) => {
            for (_, v) in fields {
                collect_kfx_strings(v, out);
            }
        }
        IonValue::Annotated(_, inner) => collect_kfx_strings(inner, out),
        _ => {}
    }
}

fn render_pdf_print_replica_section(
    doc: &PdfComicDocument,
    page_count: usize,
    book_title: &str,
    custom_cover: Option<&Path>,
    req: &BookPreviewRequest,
    monochrome: bool,
) -> Result<BookPreviewOutput> {
    let has_custom_cover = custom_cover.is_some();
    let cover_offset = usize::from(has_custom_cover);
    let total_sections = page_count + cover_offset;

    let mut sections = Vec::with_capacity(total_sections);
    if has_custom_cover {
        sections.push(BookPreviewSectionSummary {
            index: 0,
            title: "Cover".to_owned(),
            is_cover: true,
        });
    }
    for i in 0..page_count {
        sections.push(BookPreviewSectionSummary {
            index: i + cover_offset,
            title: format!("Page {}", i + 1),
            is_cover: false,
        });
    }

    let section_index = req
        .section_index
        .unwrap_or(cover_offset.min(total_sections - 1))
        .min(total_sections - 1);

    let effective_title = resolve_display_title(&req.title, book_title);
    let badges = build_processing_badges(req, true, false, false, has_custom_cover, false);

    if has_custom_cover && section_index == 0 {
        if req.apply_processing {
            let cover_path = custom_cover.context("Missing custom cover path.")?;
            let raw = load_custom_cover_jpeg(cover_path)?;
            let (jpeg_bytes, _, _) =
                process_raster_bytes(&raw, COVER_PREVIEW_MAX_EDGE, monochrome)?;
            return Ok(BookPreviewOutput {
                section_index,
                total_sections,
                sections,
                book_title: effective_title,
                is_pdf_print_replica: true,
                is_fixed_layout: true,
                processing_badges: badges,
                content: BookPreviewContent::RasterPage {
                    jpeg_bytes,
                    caption: "Custom Cover".to_owned(),
                    is_cover: true,
                    is_generated_cover: false,
                },
            });
        }
        let mut session = doc.new_worker_session()?;
        let rgb = match doc.extract_page_output(0, RASTER_PAGE_MAX_EDGE, &mut session)? {
            PdfPageOutput::RawJpeg(bytes) => decode_rgb_from_bytes(&bytes)?,
            PdfPageOutput::Rgb(rgb) => rgb,
        };
        let (jpeg_bytes, _, _) = process_rgb_image(rgb, RASTER_PAGE_MAX_EDGE, false)?;
        return Ok(BookPreviewOutput {
            section_index,
            total_sections,
            sections,
            book_title: effective_title,
            is_pdf_print_replica: true,
            is_fixed_layout: true,
            processing_badges: badges,
            content: BookPreviewContent::RasterPage {
                jpeg_bytes,
                caption: "Original PDF Cover (Page 1)".to_owned(),
                is_cover: true,
                is_generated_cover: false,
            },
        });
    }

    let pdf_page_idx = section_index - cover_offset;
    let mut session = doc.new_worker_session()?;
    let rgb = match doc.extract_page_output(pdf_page_idx, RASTER_PAGE_MAX_EDGE, &mut session)? {
        PdfPageOutput::RawJpeg(bytes) => decode_rgb_from_bytes(&bytes)?,
        PdfPageOutput::Rgb(rgb) => rgb,
    };
    let (jpeg_bytes, _, _) = process_rgb_image(rgb, RASTER_PAGE_MAX_EDGE, monochrome)?;

    Ok(BookPreviewOutput {
        section_index,
        total_sections,
        sections,
        book_title: effective_title,
        is_pdf_print_replica: true,
        is_fixed_layout: true,
        processing_badges: badges,
        content: BookPreviewContent::RasterPage {
            jpeg_bytes,
            caption: format!("Page {} of {page_count}", pdf_page_idx + 1),
            is_cover: false,
            is_generated_cover: false,
        },
    })
}

#[allow(clippy::too_many_arguments)]
fn render_epub_section(
    archive: &mut zip::ZipArchive<File>,
    spine_paths: &[String],
    spine_titles: &[String],
    cover_zip_path: Option<&str>,
    is_fixed_layout: bool,
    book_title: &str,
    css_cache: &mut HashMap<String, String>,
    custom_cover: Option<&Path>,
    req: &BookPreviewRequest,
    effective_typography: &TypographyConfig,
    monochrome: bool,
) -> Result<BookPreviewOutput> {
    let has_cover_section =
        custom_cover.is_some() || cover_zip_path.is_some() || req.auto_generate_covers;
    let cover_offset = usize::from(has_cover_section);
    let total_sections = spine_paths.len() + cover_offset;

    let mut sections = Vec::with_capacity(total_sections);
    if has_cover_section {
        sections.push(BookPreviewSectionSummary {
            index: 0,
            title: "Cover".to_owned(),
            is_cover: true,
        });
    }
    for (idx, title) in spine_titles.iter().enumerate() {
        sections.push(BookPreviewSectionSummary {
            index: idx + cover_offset,
            title: title.clone(),
            is_cover: false,
        });
    }

    let default_index = pick_default_reading_section(spine_titles, cover_offset, total_sections);
    let section_index = req
        .section_index
        .unwrap_or(default_index)
        .min(total_sections - 1);

    let effective_title = resolve_display_title(&req.title, book_title);

    if has_cover_section && section_index == 0 {
        let (jpeg_bytes, _, _, caption, is_generated) = resolve_cover_raster(
            if req.apply_processing {
                custom_cover
            } else {
                None
            },
            || {
                cover_zip_path
                    .and_then(|p| read_zip_entry_bounded(archive, p, MAX_IMAGE_ENTRY_BYTES).ok())
            },
            req,
            &effective_title,
            monochrome,
        )?;
        let badges = build_processing_badges(
            req,
            false,
            false,
            is_fixed_layout,
            custom_cover.is_some(),
            is_generated,
        );
        return Ok(BookPreviewOutput {
            section_index,
            total_sections,
            sections,
            book_title: effective_title,
            is_pdf_print_replica: false,
            is_fixed_layout,
            processing_badges: badges,
            content: BookPreviewContent::RasterPage {
                jpeg_bytes,
                caption,
                is_cover: true,
                is_generated_cover: is_generated,
            },
        });
    }

    let spine_idx = section_index - cover_offset;
    let spine_path = &spine_paths[spine_idx];
    let chapter_title = spine_titles[spine_idx].clone();

    let html_bytes = read_zip_entry_bounded(archive, spine_path, MAX_CHAPTER_BYTES)
        .with_context(|| format!("Couldn't read chapter {spine_path} from EPUB."))?;
    let html = String::from_utf8_lossy(&html_bytes);

    let dom = parse_document(RcDom::default(), ParseOpts::default()).one(html.as_ref());

    // Collect linked stylesheet paths + inline <style> blocks from THIS chapter only
    let mut css_links = Vec::new();
    let mut inline_css = String::new();
    collect_stylesheets(&dom.document, &mut css_links, &mut inline_css);

    let mut combined_publisher_css = String::new();
    for href in css_links {
        let resolved = resolve_zip_relative(spine_path, &href);
        let text = if let Some(cached) = css_cache.get(&resolved) {
            cached.clone()
        } else {
            let loaded = read_zip_entry_bounded(archive, &resolved, MAX_CSS_BYTES)
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            css_cache.insert(resolved, loaded.clone());
            loaded
        };
        if !text.is_empty() {
            combined_publisher_css.push_str(&text);
            combined_publisher_css.push('\n');
        }
    }
    if !inline_css.is_empty() {
        combined_publisher_css.push_str(&inline_css);
    }

    let mut loaded_images = 0usize;
    let mut image_loader = |raw_src: &str| -> Option<(Vec<u8>, u32, u32)> {
        if loaded_images >= MAX_INLINE_IMAGES_PER_SECTION {
            return None;
        }
        let resolved = resolve_zip_relative(spine_path, raw_src);
        let raw_bytes = read_zip_entry_bounded(archive, &resolved, MAX_IMAGE_ENTRY_BYTES).ok()?;
        let max_edge = if is_fixed_layout {
            RASTER_PAGE_MAX_EDGE
        } else {
            INLINE_IMAGE_MAX_EDGE
        };
        let processed = process_raster_bytes(&raw_bytes, max_edge, monochrome).ok()?;
        loaded_images += 1;
        Some(processed)
    };

    let mut blocks = extract_blocks_from_dom(&dom.document, &mut image_loader);

    // Fixed-layout EPUB page that consists solely of an image -> render as full-bleed RasterPage
    if is_fixed_layout
        && let Some(BookPreviewBlock::Image { jpeg_bytes, .. }) = blocks.first()
        && blocks.len() <= 2
        && blocks
            .iter()
            .all(|b| matches!(b, BookPreviewBlock::Image { .. }))
    {
        let badges =
            build_processing_badges(req, false, false, true, custom_cover.is_some(), false);
        return Ok(BookPreviewOutput {
            section_index,
            total_sections,
            sections,
            book_title: effective_title,
            is_pdf_print_replica: false,
            is_fixed_layout: true,
            processing_badges: badges,
            content: BookPreviewContent::RasterPage {
                jpeg_bytes: jpeg_bytes.clone(),
                caption: chapter_title,
                is_cover: false,
                is_generated_cover: false,
            },
        });
    }

    let applied_drop_caps = apply_chapter_lead_drop_cap(
        &mut blocks,
        req.apply_processing && effective_typography.drop_caps,
    );

    let publisher_css = parse_custom_css_overrides(&combined_publisher_css);
    let effective_css =
        compute_effective_css(&publisher_css, effective_typography, req.apply_processing);
    let publisher_sans = detect_css_sans_serif(&combined_publisher_css);

    let badges = build_processing_badges(
        req,
        false,
        false,
        is_fixed_layout,
        custom_cover.is_some(),
        false,
    );

    Ok(BookPreviewOutput {
        section_index,
        total_sections,
        sections,
        book_title: effective_title,
        is_pdf_print_replica: false,
        is_fixed_layout,
        processing_badges: badges,
        content: BookPreviewContent::Reflow {
            chapter_title,
            blocks,
            effective_css,
            publisher_sans,
            applied_drop_caps,
        },
    })
}

fn render_normalized_section(
    book: &NormalizedBook,
    book_title: &str,
    custom_cover: Option<&Path>,
    req: &BookPreviewRequest,
    effective_typography: &TypographyConfig,
    monochrome: bool,
    is_pdf_reflow: bool,
) -> Result<BookPreviewOutput> {
    let embedded_cover_bytes = book.cover_href.as_deref().and_then(|href| {
        book.images
            .iter()
            .find(|img| img.href == href)
            .map(|img| img.bytes.as_slice())
    });

    let has_cover_section =
        custom_cover.is_some() || embedded_cover_bytes.is_some() || req.auto_generate_covers;
    let cover_offset = usize::from(has_cover_section);

    let chapter_count = book.chapters.len();
    if chapter_count == 0 && !has_cover_section {
        bail!("No readable content found in that document.");
    }
    let total_sections = chapter_count + cover_offset;

    let mut sections = Vec::with_capacity(total_sections);
    if has_cover_section {
        sections.push(BookPreviewSectionSummary {
            index: 0,
            title: "Cover".to_owned(),
            is_cover: true,
        });
    }
    for (idx, ch) in book.chapters.iter().enumerate() {
        let title = if ch.title.trim().is_empty() {
            format!("Section {}", idx + 1)
        } else {
            ch.title.trim().to_owned()
        };
        sections.push(BookPreviewSectionSummary {
            index: idx + cover_offset,
            title,
            is_cover: false,
        });
    }

    let default_index = if chapter_count > 0 { cover_offset } else { 0 };
    let section_index = req
        .section_index
        .unwrap_or(default_index)
        .min(total_sections - 1);

    let effective_title = resolve_display_title(&req.title, book_title);

    if has_cover_section && section_index == 0 {
        let (jpeg_bytes, _, _, caption, is_generated) = resolve_cover_raster(
            if req.apply_processing {
                custom_cover
            } else {
                None
            },
            || embedded_cover_bytes.map(|b| b.to_vec()),
            req,
            &effective_title,
            monochrome,
        )?;
        let badges = build_processing_badges(
            req,
            false,
            is_pdf_reflow,
            false,
            custom_cover.is_some(),
            is_generated,
        );
        return Ok(BookPreviewOutput {
            section_index,
            total_sections,
            sections,
            book_title: effective_title,
            is_pdf_print_replica: false,
            is_fixed_layout: false,
            processing_badges: badges,
            content: BookPreviewContent::RasterPage {
                jpeg_bytes,
                caption,
                is_cover: true,
                is_generated_cover: is_generated,
            },
        });
    }

    let ch_idx = section_index - cover_offset;
    let ch = &book.chapters[ch_idx];
    let chapter_title = sections[section_index].title.clone();
    let wrapped = format!("<html><body>{}</body></html>", ch.body_xhtml);
    let dom = parse_document(RcDom::default(), ParseOpts::default()).one(wrapped.as_str());

    let mut loaded_images = 0usize;
    let mut image_loader = |raw_src: &str| -> Option<(Vec<u8>, u32, u32)> {
        if loaded_images >= MAX_INLINE_IMAGES_PER_SECTION {
            return None;
        }
        let target = raw_src.trim().trim_start_matches("./");
        let found = book.images.iter().find(|img| {
            img.href == target || img.href.ends_with(target) || target.ends_with(img.href.as_str())
        })?;
        let processed =
            process_raster_bytes(&found.bytes, INLINE_IMAGE_MAX_EDGE, monochrome).ok()?;
        loaded_images += 1;
        Some(processed)
    };

    let mut blocks = extract_blocks_from_dom(&dom.document, &mut image_loader);
    let applied_drop_caps = apply_chapter_lead_drop_cap(
        &mut blocks,
        req.apply_processing && effective_typography.drop_caps,
    );

    let publisher_css = parse_custom_css_overrides(&book.extra_css);
    let effective_css =
        compute_effective_css(&publisher_css, effective_typography, req.apply_processing);
    let publisher_sans = detect_css_sans_serif(&book.extra_css);
    let badges = build_processing_badges(
        req,
        false,
        is_pdf_reflow,
        false,
        custom_cover.is_some(),
        false,
    );

    Ok(BookPreviewOutput {
        section_index,
        total_sections,
        sections,
        book_title: effective_title,
        is_pdf_print_replica: false,
        is_fixed_layout: false,
        processing_badges: badges,
        content: BookPreviewContent::Reflow {
            chapter_title,
            blocks,
            effective_css,
            publisher_sans,
            applied_drop_caps,
        },
    })
}

fn render_mobi_section(
    mobi: &ExtractedMobi,
    book_title: &str,
    custom_cover: Option<&Path>,
    req: &BookPreviewRequest,
    effective_typography: &TypographyConfig,
    monochrome: bool,
) -> Result<BookPreviewOutput> {
    let embedded_cover_bytes = mobi.cover_image_name.as_deref().and_then(|name| {
        mobi.images
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, bytes)| bytes.as_slice())
    });

    let has_cover_section =
        custom_cover.is_some() || embedded_cover_bytes.is_some() || req.auto_generate_covers;
    let cover_offset = usize::from(has_cover_section);
    let chapter_count = mobi.chapters.len();
    if chapter_count == 0 && !has_cover_section {
        bail!("No readable chapters found in that MOBI/AZW3 file.");
    }
    let total_sections = chapter_count + cover_offset;

    let mut sections = Vec::with_capacity(total_sections);
    if has_cover_section {
        sections.push(BookPreviewSectionSummary {
            index: 0,
            title: "Cover".to_owned(),
            is_cover: true,
        });
    }
    for (idx, (title, _)) in mobi.chapters.iter().enumerate() {
        let label = if title.trim().is_empty() {
            format!("Chapter {}", idx + 1)
        } else {
            title.trim().to_owned()
        };
        sections.push(BookPreviewSectionSummary {
            index: idx + cover_offset,
            title: label,
            is_cover: false,
        });
    }

    let default_index = if chapter_count > 0 { cover_offset } else { 0 };
    let section_index = req
        .section_index
        .unwrap_or(default_index)
        .min(total_sections - 1);

    let effective_title = resolve_display_title(&req.title, book_title);

    if has_cover_section && section_index == 0 {
        let (jpeg_bytes, _, _, caption, is_generated) = resolve_cover_raster(
            if req.apply_processing {
                custom_cover
            } else {
                None
            },
            || embedded_cover_bytes.map(|b| b.to_vec()),
            req,
            &effective_title,
            monochrome,
        )?;
        let badges = build_processing_badges(
            req,
            false,
            false,
            false,
            custom_cover.is_some(),
            is_generated,
        );
        return Ok(BookPreviewOutput {
            section_index,
            total_sections,
            sections,
            book_title: effective_title,
            is_pdf_print_replica: false,
            is_fixed_layout: false,
            processing_badges: badges,
            content: BookPreviewContent::RasterPage {
                jpeg_bytes,
                caption,
                is_cover: true,
                is_generated_cover: is_generated,
            },
        });
    }

    let ch_idx = section_index - cover_offset;
    let (_, raw_html) = &mobi.chapters[ch_idx];
    let chapter_title = sections[section_index].title.clone();
    let dom = parse_document(RcDom::default(), ParseOpts::default()).one(raw_html.as_str());

    let mut loaded_images = 0usize;
    let mut image_loader = |raw_src: &str| -> Option<(Vec<u8>, u32, u32)> {
        if loaded_images >= MAX_INLINE_IMAGES_PER_SECTION {
            return None;
        }
        let fname = raw_src.rsplit('/').next().unwrap_or(raw_src);
        let (_, bytes) = mobi
            .images
            .iter()
            .find(|(name, _)| name == raw_src || name == fname || name.ends_with(fname))?;
        let processed = process_raster_bytes(bytes, INLINE_IMAGE_MAX_EDGE, monochrome).ok()?;
        loaded_images += 1;
        Some(processed)
    };

    let mut blocks = extract_blocks_from_dom(&dom.document, &mut image_loader);
    let applied_drop_caps = apply_chapter_lead_drop_cap(
        &mut blocks,
        req.apply_processing && effective_typography.drop_caps,
    );
    let effective_css = compute_effective_css(
        &CustomCssOverrides::default(),
        effective_typography,
        req.apply_processing,
    );
    let badges = build_processing_badges(req, false, false, false, custom_cover.is_some(), false);

    Ok(BookPreviewOutput {
        section_index,
        total_sections,
        sections,
        book_title: effective_title,
        is_pdf_print_replica: false,
        is_fixed_layout: false,
        processing_badges: badges,
        content: BookPreviewContent::Reflow {
            chapter_title,
            blocks,
            effective_css,
            publisher_sans: false,
            applied_drop_caps,
        },
    })
}

fn render_kfx_section(
    kfx_sections: &[(String, Vec<String>)],
    embedded_cover: Option<&[u8]>,
    book_title: &str,
    custom_cover: Option<&Path>,
    req: &BookPreviewRequest,
    effective_typography: &TypographyConfig,
    monochrome: bool,
) -> Result<BookPreviewOutput> {
    let has_cover = custom_cover.is_some() || embedded_cover.is_some() || req.auto_generate_covers;
    let cover_offset = usize::from(has_cover);
    let total_sections = kfx_sections.len() + cover_offset;

    let mut sections = Vec::with_capacity(total_sections);
    if has_cover {
        sections.push(BookPreviewSectionSummary {
            index: 0,
            title: "Cover".to_owned(),
            is_cover: true,
        });
    }
    for (i, (title, _)) in kfx_sections.iter().enumerate() {
        sections.push(BookPreviewSectionSummary {
            index: i + cover_offset,
            title: title.clone(),
            is_cover: false,
        });
    }

    let default_index = if !kfx_sections.is_empty() {
        cover_offset
    } else {
        0
    };
    let section_index = req
        .section_index
        .unwrap_or(default_index)
        .min(total_sections - 1);
    let effective_title = resolve_display_title(&req.title, book_title);

    if has_cover && section_index == 0 {
        let (jpeg_bytes, _, _, caption, is_generated) = resolve_cover_raster(
            if req.apply_processing {
                custom_cover
            } else {
                None
            },
            || embedded_cover.map(|b| b.to_vec()),
            req,
            &effective_title,
            monochrome,
        )?;
        let badges = build_processing_badges(
            req,
            false,
            false,
            false,
            custom_cover.is_some(),
            is_generated,
        );
        return Ok(BookPreviewOutput {
            section_index,
            total_sections,
            sections,
            book_title: effective_title,
            is_pdf_print_replica: false,
            is_fixed_layout: false,
            processing_badges: badges,
            content: BookPreviewContent::RasterPage {
                jpeg_bytes,
                caption,
                is_cover: true,
                is_generated_cover: is_generated,
            },
        });
    }

    let (chapter_title, paras) = &kfx_sections[section_index - cover_offset];
    let mut blocks: Vec<BookPreviewBlock> = paras
        .iter()
        .map(|p| BookPreviewBlock::Paragraph {
            spans: vec![BookPreviewSpan {
                text: p.clone(),
                bold: false,
                italic: false,
                code: false,
                strike: false,
                underline: false,
            }],
            align: None,
            is_chapter_lead: false,
        })
        .collect();
    let applied_drop_caps = apply_chapter_lead_drop_cap(
        &mut blocks,
        req.apply_processing && effective_typography.drop_caps,
    );
    let effective_css = compute_effective_css(
        &CustomCssOverrides::default(),
        effective_typography,
        req.apply_processing,
    );
    let badges = build_processing_badges(req, false, false, false, custom_cover.is_some(), false);

    Ok(BookPreviewOutput {
        section_index,
        total_sections,
        sections,
        book_title: effective_title,
        is_pdf_print_replica: false,
        is_fixed_layout: false,
        processing_badges: badges,
        content: BookPreviewContent::Reflow {
            chapter_title: chapter_title.clone(),
            blocks,
            effective_css,
            publisher_sans: false,
            applied_drop_caps,
        },
    })
}

fn resolve_cover_raster<F>(
    custom_cover: Option<&Path>,
    read_embedded: F,
    req: &BookPreviewRequest,
    effective_title: &str,
    monochrome: bool,
) -> Result<(Vec<u8>, u32, u32, String, bool)>
where
    F: FnOnce() -> Option<Vec<u8>>,
{
    if let Some(path) = custom_cover
        && let Ok(bytes) = load_custom_cover_jpeg(path)
    {
        let (jpeg, w, h) = process_raster_bytes(&bytes, COVER_PREVIEW_MAX_EDGE, monochrome)?;
        return Ok((jpeg, w, h, "Custom Cover".to_owned(), false));
    }
    if let Some(embedded) = read_embedded()
        && let Ok((jpeg, w, h)) =
            process_raster_bytes(&embedded, COVER_PREVIEW_MAX_EDGE, monochrome)
    {
        return Ok((jpeg, w, h, "Book Cover".to_owned(), false));
    }
    let series_badge = format_series_badge(&req.series, &req.series_index);
    let generated =
        generate_typographic_cover_jpeg(effective_title, &req.author, series_badge.as_deref())?;
    let (jpeg, w, h) = process_raster_bytes(&generated, COVER_PREVIEW_MAX_EDGE, monochrome)?;
    Ok((jpeg, w, h, "Auto-Generated Cover".to_owned(), true))
}

fn resolve_display_title(override_title: &str, fallback_title: &str) -> String {
    let trimmed = override_title.trim();
    if !trimmed.is_empty() {
        trimmed.to_owned()
    } else if !fallback_title.trim().is_empty() {
        fallback_title.trim().to_owned()
    } else {
        "Untitled Book".to_owned()
    }
}

fn format_series_badge(series: &str, series_index: &str) -> Option<String> {
    let s = series.trim();
    if s.is_empty() {
        return None;
    }
    let idx = series_index.trim();
    if idx.is_empty() {
        Some(s.to_owned())
    } else {
        Some(format!("{s} #{idx}"))
    }
}

fn pick_default_reading_section(
    spine_titles: &[String],
    cover_offset: usize,
    total_sections: usize,
) -> usize {
    if spine_titles.is_empty() {
        return 0;
    }
    // Skip obvious cover-wrapper XHTML pages when opening at the initial reading page
    for (idx, title) in spine_titles.iter().enumerate() {
        let lower = title.to_ascii_lowercase();
        let is_frontmatter_wrapper = lower == "cover"
            || lower == "cover page"
            || lower == "titlepage"
            || lower == "title page";
        if !is_frontmatter_wrapper {
            return (idx + cover_offset).min(total_sections - 1);
        }
    }
    cover_offset.min(total_sections - 1)
}

fn compute_effective_css(
    publisher_css: &CustomCssOverrides,
    typography: &TypographyConfig,
    apply_processing: bool,
) -> CustomCssOverrides {
    if !apply_processing {
        return publisher_css.clone();
    }
    let user_css = parse_custom_css_overrides(&typography.custom_css);
    publisher_css.merged_with(&user_css)
}

fn build_processing_badges(
    req: &BookPreviewRequest,
    is_pdf_replica: bool,
    is_pdf_reflow: bool,
    is_fixed_layout: bool,
    has_custom_cover: bool,
    is_generated_cover: bool,
) -> Vec<String> {
    if !req.apply_processing {
        return vec!["Original (unprocessed)".to_owned()];
    }
    let mut badges = Vec::new();
    if is_pdf_replica {
        badges.push("Print Replica PDF".to_owned());
    } else if is_pdf_reflow {
        badges.push("PDF Reflow".to_owned());
    } else if is_fixed_layout {
        badges.push("Fixed Layout".to_owned());
    }

    if !is_pdf_replica && !is_fixed_layout {
        let t = &req.typography;
        if t.preset != ReadingPreset::Publisher {
            badges.push(format!("{} preset", t.preset.label()));
        } else if t.is_noop() {
            badges.push("Publisher typography".to_owned());
        }
        if t.drop_caps {
            badges.push("Drop caps".to_owned());
        }
        if !t.custom_css.trim().is_empty() {
            badges.push("Custom CSS".to_owned());
        }
    }

    if has_custom_cover {
        badges.push("Custom cover".to_owned());
    } else if is_generated_cover {
        badges.push("Auto-generated cover".to_owned());
    }

    if req.kindle_model.is_color() {
        badges.push("Color E-Ink".to_owned());
    } else {
        badges.push("Monochrome E-Ink".to_owned());
    }
    badges
}

fn apply_chapter_lead_drop_cap(blocks: &mut [BookPreviewBlock], enabled: bool) -> bool {
    if !enabled {
        return false;
    }
    for block in blocks.iter_mut() {
        if let BookPreviewBlock::Paragraph {
            spans,
            is_chapter_lead,
            ..
        } = block
        {
            let plain: String = spans.iter().map(|s| s.text.as_str()).collect();
            let trimmed = plain.trim();
            if trimmed.chars().count() >= 24
                && trimmed.chars().next().is_some_and(char::is_alphabetic)
            {
                *is_chapter_lead = true;
                return true;
            }
        }
    }
    false
}

fn decode_rgb_from_bytes(bytes: &[u8]) -> Result<RgbImage> {
    let img = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .context("Couldn't detect image format.")?
        .decode()
        .context("Couldn't decode image.")?;
    Ok(into_flatten_to_rgb(img))
}

fn process_raster_bytes(
    bytes: &[u8],
    max_edge: u32,
    monochrome: bool,
) -> Result<(Vec<u8>, u32, u32)> {
    let rgb = decode_rgb_from_bytes(bytes)?;
    process_rgb_image(rgb, max_edge, monochrome)
}

fn process_rgb_image(
    mut rgb: RgbImage,
    max_edge: u32,
    monochrome: bool,
) -> Result<(Vec<u8>, u32, u32)> {
    let (w, h) = (rgb.width(), rgb.height());
    if w == 0 || h == 0 {
        bail!("Preview image has zero dimensions.");
    }
    if w > max_edge || h > max_edge {
        let scale = (f64::from(max_edge) / f64::from(w.max(h))).min(1.0);
        let nw = ((f64::from(w) * scale).round() as u32).max(1);
        let nh = ((f64::from(h) * scale).round() as u32).max(1);
        rgb = resize_rgb_fast(&rgb, nw, nh, ResamplingFunction::Lanczos3);
    }
    if monochrome {
        for px in rgb.pixels_mut() {
            let [r, g, b] = px.0;
            let luma = ((u32::from(r) * 77 + u32::from(g) * 150 + u32::from(b) * 29) >> 8) as u8;
            px.0 = [luma, luma, luma];
        }
    }
    let (out_w, out_h) = (rgb.width(), rgb.height());
    let jpeg = encode_opaque_jpeg_rgb(&rgb, 84)?;
    Ok((jpeg, out_w, out_h))
}

fn detect_css_sans_serif(css: &str) -> bool {
    let lower = css.to_ascii_lowercase();
    for line in lower.lines() {
        let trimmed = line.trim();
        if trimmed.contains("font-family")
            && (trimmed.contains("sans-serif")
                || trimmed.contains("helvetica")
                || trimmed.contains("arial")
                || trimmed.contains("inter"))
            && !trimmed.contains("monospace")
        {
            return true;
        }
    }
    false
}

// ============================================================================
// HTML5 DOM -> Structured BookPreviewBlock Extraction
// ============================================================================

#[derive(Clone, Copy, Default)]
struct InlineFlags {
    bold: bool,
    italic: bool,
    code: bool,
    strike: bool,
    underline: bool,
}

fn collect_stylesheets(node: &Handle, links: &mut Vec<String>, inline_css: &mut String) {
    if let NodeData::Element { name, attrs, .. } = &node.data {
        let tag = name.local.as_ref();
        if tag.eq_ignore_ascii_case("link") {
            let attrs = attrs.borrow();
            let is_sheet = attrs.iter().any(|a| {
                a.name.local.as_ref().eq_ignore_ascii_case("rel")
                    && a.value.to_ascii_lowercase().contains("stylesheet")
            });
            if is_sheet
                && let Some(href) = attrs
                    .iter()
                    .find(|a| a.name.local.as_ref().eq_ignore_ascii_case("href"))
                    .map(|a| a.value.trim().to_owned())
                    .filter(|s| !s.is_empty())
            {
                links.push(href);
            }
        } else if tag.eq_ignore_ascii_case("style") {
            let text = collect_plain_text(node);
            if !text.trim().is_empty() {
                inline_css.push_str(&text);
                inline_css.push('\n');
            }
            return;
        }
    }
    for child in node.children.borrow().iter() {
        collect_stylesheets(child, links, inline_css);
    }
}

fn extract_blocks_from_dom<F>(root: &Handle, load_image: &mut F) -> Vec<BookPreviewBlock>
where
    F: FnMut(&str) -> Option<(Vec<u8>, u32, u32)>,
{
    let body = find_element_by_tag(root, "body").unwrap_or_else(|| root.clone());
    let mut blocks = Vec::new();
    walk_block_node(&body, &mut blocks, load_image, None, 0);
    blocks
}

fn find_element_by_tag(node: &Handle, target: &str) -> Option<Handle> {
    if let NodeData::Element { name, .. } = &node.data
        && name.local.as_ref().eq_ignore_ascii_case(target)
    {
        return Some(node.clone());
    }
    for child in node.children.borrow().iter() {
        if let Some(found) = find_element_by_tag(child, target) {
            return Some(found);
        }
    }
    None
}

fn walk_block_node<F>(
    node: &Handle,
    out: &mut Vec<BookPreviewBlock>,
    load_image: &mut F,
    list_counter: Option<&mut usize>,
    depth: usize,
) where
    F: FnMut(&str) -> Option<(Vec<u8>, u32, u32)>,
{
    if out.len() >= MAX_BLOCKS_PER_SECTION || depth > 48 {
        return;
    }

    let NodeData::Element { name, attrs, .. } = &node.data else {
        for child in node.children.borrow().iter() {
            walk_block_node(child, out, load_image, None, depth + 1);
        }
        return;
    };

    let tag = name.local.as_ref().to_ascii_lowercase();
    match tag.as_str() {
        "head" | "script" | "style" | "noscript" | "template" => return,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = tag.as_bytes()[1].saturating_sub(b'0').clamp(1, 6);
            let text = collapse_whitespace(&collect_plain_text(node));
            if !text.is_empty() {
                let align = inline_style_text_align(&attrs.borrow());
                out.push(BookPreviewBlock::Heading { level, text, align });
            }
            return;
        }
        "hr" => {
            out.push(BookPreviewBlock::HorizontalRule);
            return;
        }
        "pre" => {
            let raw = collect_plain_text(node);
            let lines: Vec<String> = raw
                .lines()
                .map(|l| l.replace('\t', "  "))
                .take(40)
                .collect();
            if lines.iter().any(|l| !l.trim().is_empty()) {
                out.push(BookPreviewBlock::CodeBlock { lines });
            }
            return;
        }
        "blockquote" => {
            let text = collapse_whitespace(&collect_plain_text(node));
            if !text.is_empty() {
                out.push(BookPreviewBlock::Blockquote { text });
            }
            return;
        }
        "img" => {
            let attrs_ref = attrs.borrow();
            if let Some(src) = get_attr(&attrs_ref, "src")
                && let Some((jpeg_bytes, width, height)) = load_image(src)
            {
                let alt = get_attr(&attrs_ref, "alt").unwrap_or("").trim().to_owned();
                out.push(BookPreviewBlock::Image {
                    jpeg_bytes,
                    width,
                    height,
                    alt,
                });
            }
            return;
        }
        "svg" => {
            if let Some(href) = find_svg_image_href(node)
                && let Some((jpeg_bytes, width, height)) = load_image(&href)
            {
                out.push(BookPreviewBlock::Image {
                    jpeg_bytes,
                    width,
                    height,
                    alt: String::new(),
                });
            }
            return;
        }
        "ul" => {
            for child in node.children.borrow().iter() {
                walk_block_node(child, out, load_image, None, depth + 1);
            }
            return;
        }
        "ol" => {
            let mut counter = 1usize;
            for child in node.children.borrow().iter() {
                walk_block_node(child, out, load_image, Some(&mut counter), depth + 1);
            }
            return;
        }
        "li" => {
            let marker = match list_counter {
                Some(n) => {
                    let cur = *n;
                    *n += 1;
                    format!("{cur}.")
                }
                None => "•".to_owned(),
            };
            let mut spans = Vec::new();
            collect_inline_spans(node, InlineFlags::default(), &mut spans);
            let spans = normalize_spans(spans);
            if !spans.is_empty() {
                out.push(BookPreviewBlock::ListItem { marker, spans });
            }
            return;
        }
        "table" => {
            let rows = extract_table_rows(node);
            if !rows.is_empty() {
                let max_cols = rows.iter().map(Vec::len).max().unwrap_or(0);
                if max_cols >= 2 {
                    out.push(BookPreviewBlock::Table { rows });
                } else {
                    for row in rows {
                        for cell in row {
                            if !cell.is_empty() {
                                out.push(BookPreviewBlock::Paragraph {
                                    spans: vec![BookPreviewSpan {
                                        text: cell,
                                        bold: false,
                                        italic: false,
                                        code: false,
                                        strike: false,
                                        underline: false,
                                    }],
                                    align: None,
                                    is_chapter_lead: false,
                                });
                            }
                        }
                    }
                }
            }
            return;
        }
        "p" => {
            emit_paragraph_or_images(node, &attrs.borrow(), out, load_image);
            return;
        }
        _ => {}
    }

    // Generic container (`body`, `div`, `section`, `article`, `figure`, `figcaption`, etc.):
    // If it contains no nested block elements, treat its inline content as a paragraph;
    // otherwise walk its children, grouping adjacent inline runs into paragraphs.
    let children: Vec<Handle> = node.children.borrow().iter().cloned().collect();
    let has_block_child = children.iter().any(is_block_element);
    if !has_block_child {
        emit_paragraph_or_images(node, &attrs.borrow(), out, load_image);
        return;
    }

    let mut pending_inline: Vec<BookPreviewSpan> = Vec::new();
    for child in children {
        if out.len() >= MAX_BLOCKS_PER_SECTION {
            break;
        }
        if is_block_element(&child) {
            flush_pending_inline(&mut pending_inline, out);
            walk_block_node(&child, out, load_image, None, depth + 1);
        } else {
            collect_inline_spans(&child, InlineFlags::default(), &mut pending_inline);
        }
    }
    flush_pending_inline(&mut pending_inline, out);
}

fn emit_paragraph_or_images<F>(
    node: &Handle,
    attrs: &[html5ever::Attribute],
    out: &mut Vec<BookPreviewBlock>,
    load_image: &mut F,
) where
    F: FnMut(&str) -> Option<(Vec<u8>, u32, u32)>,
{
    // Emit any embedded images first if this paragraph/container holds them
    let mut img_sources = Vec::new();
    collect_descendant_images(node, &mut img_sources);
    for (src, alt) in img_sources {
        if out.len() >= MAX_BLOCKS_PER_SECTION {
            break;
        }
        if let Some((jpeg_bytes, width, height)) = load_image(&src) {
            out.push(BookPreviewBlock::Image {
                jpeg_bytes,
                width,
                height,
                alt,
            });
        }
    }

    let mut spans = Vec::new();
    collect_inline_spans(node, InlineFlags::default(), &mut spans);
    let spans = normalize_spans(spans);
    if !spans.is_empty() && out.len() < MAX_BLOCKS_PER_SECTION {
        let align = inline_style_text_align(attrs);
        out.push(BookPreviewBlock::Paragraph {
            spans,
            align,
            is_chapter_lead: false,
        });
    }
}

fn flush_pending_inline(pending: &mut Vec<BookPreviewSpan>, out: &mut Vec<BookPreviewBlock>) {
    if pending.is_empty() {
        return;
    }
    let spans = normalize_spans(std::mem::take(pending));
    if !spans.is_empty() && out.len() < MAX_BLOCKS_PER_SECTION {
        out.push(BookPreviewBlock::Paragraph {
            spans,
            align: None,
            is_chapter_lead: false,
        });
    }
}

fn is_block_element(node: &Handle) -> bool {
    let NodeData::Element { name, .. } = &node.data else {
        return false;
    };
    matches!(
        name.local.as_ref().to_ascii_lowercase().as_str(),
        "div"
            | "section"
            | "article"
            | "aside"
            | "header"
            | "footer"
            | "main"
            | "nav"
            | "figure"
            | "figcaption"
            | "p"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "blockquote"
            | "pre"
            | "ul"
            | "ol"
            | "li"
            | "dl"
            | "dt"
            | "dd"
            | "table"
            | "hr"
            | "img"
            | "svg"
    )
}

fn collect_descendant_images(node: &Handle, out: &mut Vec<(String, String)>) {
    if let NodeData::Element { name, attrs, .. } = &node.data {
        let tag = name.local.as_ref();
        if tag.eq_ignore_ascii_case("img") {
            let attrs_ref = attrs.borrow();
            if let Some(src) = get_attr(&attrs_ref, "src") {
                let alt = get_attr(&attrs_ref, "alt").unwrap_or("").trim().to_owned();
                out.push((src.to_owned(), alt));
            }
            return;
        }
        if tag.eq_ignore_ascii_case("svg") {
            if let Some(href) = find_svg_image_href(node) {
                out.push((href, String::new()));
            }
            return;
        }
    }
    for child in node.children.borrow().iter() {
        collect_descendant_images(child, out);
    }
}

fn find_svg_image_href(node: &Handle) -> Option<String> {
    if let NodeData::Element { name, attrs, .. } = &node.data
        && name.local.as_ref().eq_ignore_ascii_case("image")
    {
        let attrs_ref = attrs.borrow();
        for a in attrs_ref.iter() {
            let local = a.name.local.as_ref();
            if local.eq_ignore_ascii_case("href") {
                let v = a.value.trim();
                if !v.is_empty() {
                    return Some(v.to_owned());
                }
            }
        }
    }
    for child in node.children.borrow().iter() {
        if let Some(found) = find_svg_image_href(child) {
            return Some(found);
        }
    }
    None
}

fn collect_inline_spans(node: &Handle, mut flags: InlineFlags, out: &mut Vec<BookPreviewSpan>) {
    match &node.data {
        NodeData::Text { contents } => {
            let raw = contents.borrow();
            if !raw.is_empty() {
                push_span(out, &raw, flags);
            }
        }
        NodeData::Element { name, attrs, .. } => {
            let tag = name.local.as_ref().to_ascii_lowercase();
            match tag.as_str() {
                "script" | "style" | "img" | "svg" => return,
                "br" => {
                    push_span(out, " ", flags);
                    return;
                }
                "b" | "strong" => flags.bold = true,
                "i" | "em" | "cite" | "dfn" | "var" => flags.italic = true,
                "code" | "tt" | "kbd" | "samp" => flags.code = true,
                "s" | "del" | "strike" => flags.strike = true,
                "u" | "ins" => flags.underline = true,
                _ => {}
            }
            if let Some(style) = get_attr(&attrs.borrow(), "style") {
                let sl = style.to_ascii_lowercase();
                if sl.contains("font-weight") && (sl.contains("bold") || sl.contains("700")) {
                    flags.bold = true;
                }
                if sl.contains("font-style") && (sl.contains("italic") || sl.contains("oblique")) {
                    flags.italic = true;
                }
                if sl.contains("line-through") {
                    flags.strike = true;
                }
                if sl.contains("underline") {
                    flags.underline = true;
                }
            }
            for child in node.children.borrow().iter() {
                collect_inline_spans(child, flags, out);
            }
        }
        NodeData::Document => {
            for child in node.children.borrow().iter() {
                collect_inline_spans(child, flags, out);
            }
        }
        _ => {}
    }
}

fn push_span(out: &mut Vec<BookPreviewSpan>, text: &str, flags: InlineFlags) {
    if let Some(last) = out.last_mut()
        && last.bold == flags.bold
        && last.italic == flags.italic
        && last.code == flags.code
        && last.strike == flags.strike
        && last.underline == flags.underline
    {
        last.text.push_str(text);
        return;
    }
    out.push(BookPreviewSpan {
        text: text.to_owned(),
        bold: flags.bold,
        italic: flags.italic,
        code: flags.code,
        strike: flags.strike,
        underline: flags.underline,
    });
}

fn normalize_spans(raw: Vec<BookPreviewSpan>) -> Vec<BookPreviewSpan> {
    let mut out = Vec::with_capacity(raw.len());
    let mut prev_ended_space = true;
    for mut span in raw {
        let mut collapsed = String::with_capacity(span.text.len());
        for ch in span.text.chars() {
            if ch.is_whitespace() {
                if !prev_ended_space {
                    collapsed.push(' ');
                    prev_ended_space = true;
                }
            } else {
                collapsed.push(ch);
                prev_ended_space = false;
            }
        }
        if !collapsed.is_empty() {
            span.text = collapsed;
            out.push(span);
        }
    }
    while let Some(last) = out.last_mut() {
        let trimmed = last.text.trim_end();
        if trimmed.is_empty() {
            out.pop();
        } else {
            last.text = trimmed.to_owned();
            break;
        }
    }
    out
}

fn extract_table_rows(table: &Handle) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    collect_table_rows_rec(table, &mut rows);
    rows
}

fn collect_table_rows_rec(node: &Handle, out: &mut Vec<Vec<String>>) {
    if out.len() >= 24 {
        return;
    }
    if let NodeData::Element { name, .. } = &node.data
        && name.local.as_ref().eq_ignore_ascii_case("tr")
    {
        let mut cells = Vec::new();
        for child in node.children.borrow().iter() {
            if let NodeData::Element { name: cn, .. } = &child.data {
                let tag = cn.local.as_ref();
                if tag.eq_ignore_ascii_case("td") || tag.eq_ignore_ascii_case("th") {
                    cells.push(collapse_whitespace(&collect_plain_text(child)));
                }
            }
        }
        if !cells.is_empty() {
            out.push(cells);
        }
        return;
    }
    for child in node.children.borrow().iter() {
        collect_table_rows_rec(child, out);
    }
}

fn collect_plain_text(node: &Handle) -> String {
    let mut out = String::new();
    collect_plain_text_rec(node, &mut out);
    out
}

fn collect_plain_text_rec(node: &Handle, out: &mut String) {
    match &node.data {
        NodeData::Text { contents } => out.push_str(&contents.borrow()),
        NodeData::Element { name, .. } => {
            let tag = name.local.as_ref();
            if tag.eq_ignore_ascii_case("script") || tag.eq_ignore_ascii_case("style") {
                return;
            }
            if tag.eq_ignore_ascii_case("br") {
                out.push('\n');
                return;
            }
            for child in node.children.borrow().iter() {
                collect_plain_text_rec(child, out);
            }
        }
        NodeData::Document => {
            for child in node.children.borrow().iter() {
                collect_plain_text_rec(child, out);
            }
        }
        _ => {}
    }
}

fn get_attr<'a>(attrs: &'a [html5ever::Attribute], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|a| a.name.local.as_ref().eq_ignore_ascii_case(key))
        .map(|a| a.value.as_ref())
}

fn inline_style_text_align(attrs: &[html5ever::Attribute]) -> Option<LiveTextAlign> {
    let style = get_attr(attrs, "style")?;
    for decl in style.split(';') {
        let Some((k, v)) = decl.split_once(':') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case("text-align") {
            let val = v.split("!important").next().unwrap_or(v).trim();
            return match val.to_ascii_lowercase().as_str() {
                "left" | "start" => Some(LiveTextAlign::Left),
                "right" | "end" => Some(LiveTextAlign::Right),
                "center" => Some(LiveTextAlign::Center),
                "justify" => Some(LiveTextAlign::Justify),
                _ => None,
            };
        }
    }
    None
}

// ============================================================================
// EPUB TOC & ZIP Utilities
// ============================================================================

fn collect_nav_titles(nav_path: &str, nav_html: &str, out: &mut HashMap<String, String>) {
    let dom = parse_document(RcDom::default(), ParseOpts::default()).one(nav_html);
    collect_nav_links(&dom.document, nav_path, out);
}

fn collect_nav_links(node: &Handle, base_path: &str, out: &mut HashMap<String, String>) {
    if let NodeData::Element { name, attrs, .. } = &node.data
        && name.local.as_ref().eq_ignore_ascii_case("a")
        && let Some(href) = get_attr(&attrs.borrow(), "href")
    {
        let clean_href = href.split('#').next().unwrap_or("").trim();
        if !clean_href.is_empty() {
            let resolved = resolve_zip_relative(base_path, clean_href);
            let title = collapse_whitespace(&collect_plain_text(node));
            if !title.is_empty() {
                out.entry(normalize_lookup_key(&resolved)).or_insert(title);
            }
        }
    }
    for child in node.children.borrow().iter() {
        collect_nav_links(child, base_path, out);
    }
}

fn collect_ncx_titles(ncx_path: &str, ncx_xml: &str, out: &mut HashMap<String, String>) {
    let Ok(doc) = roxmltree::Document::parse(ncx_xml) else {
        return;
    };
    for np in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "navPoint")
    {
        let label = np
            .children()
            .find(|c| c.is_element() && c.tag_name().name() == "navLabel")
            .and_then(|l| {
                l.children()
                    .find(|t| t.is_element() && t.tag_name().name() == "text")
            })
            .and_then(|t| t.text())
            .map(collapse_whitespace)
            .unwrap_or_default();
        let src = np
            .children()
            .find(|c| c.is_element() && c.tag_name().name() == "content")
            .and_then(|c| c.attribute("src"))
            .map(|s| s.split('#').next().unwrap_or("").trim())
            .unwrap_or("");
        if !label.is_empty() && !src.is_empty() {
            let resolved = resolve_zip_relative(ncx_path, src);
            out.entry(normalize_lookup_key(&resolved)).or_insert(label);
        }
    }
}

fn read_zip_entry_bounded(
    archive: &mut zip::ZipArchive<File>,
    path: &str,
    max_bytes: u64,
) -> Result<Vec<u8>> {
    let trimmed = path.trim_start_matches('/');
    let decoded = percent_decode(trimmed);
    let mut entry = if let Ok(e) = archive.by_name(trimmed) {
        e
    } else if decoded != trimmed
        && let Ok(e) = archive.by_name(&decoded)
    {
        e
    } else {
        let lower_target = decoded.to_ascii_lowercase();
        let matched = (0..archive.len()).find_map(|i| {
            let e = archive.by_index_raw(i).ok()?;
            let raw_name = e.name().ok()?.into_owned();
            let trimmed_name = raw_name.trim_start_matches('/');
            (trimmed_name.eq_ignore_ascii_case(&lower_target)
                || percent_decode(trimmed_name).eq_ignore_ascii_case(&lower_target))
            .then_some(raw_name)
        });
        let Some(matched_name) = matched else {
            bail!("Missing archive entry {path}");
        };
        archive.by_name(&matched_name)?
    };

    let mut out = Vec::with_capacity(entry.size().min(max_bytes) as usize);
    (&mut entry).take(max_bytes + 1).read_to_end(&mut out)?;
    if out.len() as u64 > max_bytes {
        out.truncate(max_bytes as usize);
    }
    Ok(out)
}

fn resolve_zip_relative(base_file: &str, rel: &str) -> String {
    let clean_rel = rel.split('#').next().unwrap_or(rel).trim();
    let base_dir = base_file.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let joined = if clean_rel.starts_with('/') {
        clean_rel.trim_start_matches('/').to_owned()
    } else if base_dir.is_empty() {
        clean_rel.to_owned()
    } else {
        format!("{base_dir}/{clean_rel}")
    };

    let mut parts: Vec<&str> = Vec::new();
    for seg in joined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn normalize_lookup_key(path: &str) -> String {
    percent_decode(path.trim_start_matches('/')).to_ascii_lowercase()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn collapse_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn format_stem_title(stem: &str) -> String {
    let cleaned = stem.replace(['_', '-'], " ");
    collapse_whitespace(&cleaned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use zip::write::SimpleFileOptions;

    fn write_test_epub(path: &Path) {
        let file = File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default();

        zip.start_file("META-INF/container.xml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0"?>
            <container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
              <rootfiles>
                <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
              </rootfiles>
            </container>"#,
        )
        .unwrap();

        zip.start_file("OEBPS/content.opf", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="utf-8"?>
            <package xmlns="http://www.idpf.org/2007/opf" version="3.0">
              <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
                <dc:title>Lazy Preview Test Book</dc:title>
                <dc:creator>Ada Lovelace</dc:creator>
              </metadata>
              <manifest>
                <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
                <item id="css" href="style.css" media-type="text/css"/>
                <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
                <item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
              </manifest>
              <spine>
                <itemref idref="ch1"/>
                <itemref idref="ch2"/>
              </spine>
            </package>"#,
        )
        .unwrap();

        zip.start_file("OEBPS/nav.xhtml", opts).unwrap();
        zip.write_all(
            br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><nav><ol>
                <li><a href="ch1.xhtml">Chapter One: Arrival</a></li>
                <li><a href="ch2.xhtml">Chapter Two: Departure</a></li>
            </ol></nav></body></html>"#,
        )
        .unwrap();

        zip.start_file("OEBPS/style.css", opts).unwrap();
        zip.write_all(b"body { line-height: 1.4; } p { text-align: left; }")
            .unwrap();

        zip.start_file("OEBPS/ch1.xhtml", opts).unwrap();
        zip.write_all(
            br#"<html xmlns="http://www.w3.org/1999/xhtml">
              <head><link rel="stylesheet" href="style.css"/></head>
              <body>
                <h1>Chapter One: Arrival</h1>
                <p>Through the tall library windows the <em>late afternoon</em> light fell across <strong>open folios</strong>.</p>
                <blockquote>A quiet quote for testing.</blockquote>
                <pre>fn main() { println!("hi"); }</pre>
              </body>
            </html>"#,
        )
        .unwrap();

        zip.start_file("OEBPS/ch2.xhtml", opts).unwrap();
        zip.write_all(
            br#"<html xmlns="http://www.w3.org/1999/xhtml">
              <head><link rel="stylesheet" href="style.css"/></head>
              <body>
                <h1>Chapter Two: Departure</h1>
                <p>Second chapter prose that is only read when section index advances lazily.</p>
              </body>
            </html>"#,
        )
        .unwrap();

        zip.finish().unwrap();
    }

    #[::core::prelude::v1::test]
    fn epub_preview_loads_sections_lazily_and_applies_processing_overrides() {
        let dir = std::env::temp_dir().join(format!("kt-book-preview-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let epub_path = dir.join("sample.epub");
        write_test_epub(&epub_path);

        let mut req = BookPreviewRequest {
            section_index: None,
            typography: TypographyConfig {
                preset: ReadingPreset::Novel,
                drop_caps: true,
                custom_css: "p { line-height: 1.8; }".to_owned(),
                ..TypographyConfig::from_preset(ReadingPreset::Novel)
            },
            apply_processing: true,
            kindle_model: KindleModel::Paperwhite12,
            auto_generate_covers: true,
            title: "Lazy Preview Test Book".to_owned(),
            author: "Ada Lovelace".to_owned(),
            ..Default::default()
        };

        // Default opens at Ch 1 (section 1, after auto-generated Cover at section 0)
        let ch1 = render_book_section_preview(&epub_path, &req).unwrap();
        assert_eq!(ch1.total_sections, 3);
        assert_eq!(ch1.section_index, 1);
        assert_eq!(ch1.sections[0].title, "Cover");
        assert!(ch1.sections[0].is_cover);
        assert_eq!(ch1.sections[1].title, "Chapter One: Arrival");
        assert_eq!(ch1.sections[2].title, "Chapter Two: Departure");
        assert!(
            ch1.processing_badges
                .iter()
                .any(|b| b.contains("Drop caps"))
        );

        match &ch1.content {
            BookPreviewContent::Reflow {
                chapter_title,
                blocks,
                effective_css,
                applied_drop_caps,
                ..
            } => {
                assert_eq!(chapter_title, "Chapter One: Arrival");
                assert!(*applied_drop_caps);
                assert_eq!(effective_css.line_height, Some(1.8));
                assert!(
                    blocks
                        .iter()
                        .any(|b| matches!(b, BookPreviewBlock::Blockquote { .. }))
                );
                assert!(
                    blocks
                        .iter()
                        .any(|b| matches!(b, BookPreviewBlock::CodeBlock { .. }))
                );
            }
            _ => panic!("Expected reflow content for EPUB chapter"),
        }

        // Request Cover lazily (section 0) -> auto-generated typographic cover JPEG
        req.section_index = Some(0);
        let cover = render_book_section_preview(&epub_path, &req).unwrap();
        assert_eq!(cover.section_index, 0);
        match cover.content {
            BookPreviewContent::RasterPage {
                jpeg_bytes,
                is_cover,
                is_generated_cover,
                ..
            } => {
                assert!(is_cover);
                assert!(is_generated_cover);
                assert!(jpeg_bytes.len() > 200);
            }
            _ => panic!("Expected raster cover page"),
        }

        // Request Ch 2 lazily with processing OFF -> stable section indices, publisher CSS only, no drop caps
        req.section_index = Some(2);
        req.apply_processing = false;
        let ch2_raw = render_book_section_preview(&epub_path, &req).unwrap();
        assert_eq!(ch2_raw.total_sections, 3);
        assert_eq!(ch2_raw.processing_badges, vec!["Original (unprocessed)"]);
        match ch2_raw.content {
            BookPreviewContent::Reflow {
                chapter_title,
                effective_css,
                applied_drop_caps,
                ..
            } => {
                assert_eq!(chapter_title, "Chapter Two: Departure");
                assert!(!applied_drop_caps);
                assert_eq!(effective_css.line_height, Some(1.4));
            }
            _ => panic!("Expected reflow content for Ch 2"),
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[::core::prelude::v1::test]
    fn markdown_doc_preview_applies_typography_and_auto_cover() {
        let dir = std::env::temp_dir().join(format!("kt-md-preview-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let md_path = dir.join("notes.md");
        fs::write(
            &md_path,
            "# Architecture Notes\n\nA long opening paragraph explaining how per-page lazy book previews keep memory usage tiny while faithfully applying presets.\n\n- Bullet one\n- Bullet two\n",
        )
        .unwrap();

        let req = BookPreviewRequest {
            section_index: None,
            typography: TypographyConfig {
                preset: ReadingPreset::Technical,
                drop_caps: true,
                ..TypographyConfig::from_preset(ReadingPreset::Technical)
            },
            apply_processing: true,
            kindle_model: KindleModel::Colorsoft,
            auto_generate_covers: true,
            title: "Architecture Notes".to_owned(),
            author: "Jane Doe".to_owned(),
            ..Default::default()
        };

        let out = render_book_section_preview(&md_path, &req).unwrap();
        assert!(out.total_sections >= 2);
        assert!(out.processing_badges.iter().any(|b| b == "Color E-Ink"));
        match out.content {
            BookPreviewContent::Reflow {
                blocks,
                applied_drop_caps,
                ..
            } => {
                assert!(applied_drop_caps);
                assert!(
                    blocks
                        .iter()
                        .any(|b| matches!(b, BookPreviewBlock::ListItem { .. }))
                );
            }
            _ => panic!("Expected reflow blocks for Markdown doc"),
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
