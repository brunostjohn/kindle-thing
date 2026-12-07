use crate::engine::{
    images::encode_opaque_jpeg_rgb,
    pdf_kfx::{
        PdfDictIter, PdfFileIndex, PdfObjectSource, PdfPageNodeInfo, PdfParsedObject,
        PdfSliceIndex, apply_pdf_predictor_in_place, decode_flate_bytes, effective_page_rect,
        extract_pdf_int, extract_pdf_outlines_from_source, extract_pdf_rect_from_raw,
        extract_pdf_string_field_from_source, find_catalog_obj_num_from_source, find_ref_after,
        has_pdf_name_value, is_pdf_whitespace, is_pdf_ws_or_delim, parse_contents_refs_from_source,
        parse_exact_indirect_ref, parse_kids_refs_from_raw, pdf_dict_get, resolve_pdf_value_cow,
        scan_pdf_dict_end, slice_pdf_stream_range,
    },
};
use anyhow::{Context, Result, bail};
use hayro::{
    PixmapSettings, RenderCache, RenderSettings,
    hayro_interpret::InterpreterSettings,
    hayro_syntax::{LoadPdfError, Pdf},
    vello_cpu::color::palette::css::WHITE,
};
use image::{
    ImageFormat, ImageReader, Rgb, RgbImage,
    imageops::{self, FilterType},
};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{Cursor, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

const MAX_CONTENT_STREAM_BYTES: usize = 16 * 1024 * 1024;
const MAX_IMAGE_STREAM_BYTES: usize = 64 * 1024 * 1024;
const MAX_DECODED_IMAGE_BYTES: usize = 128 * 1024 * 1024;
const MAX_PALETTE_BYTES: usize = 64 * 1024;
const MAX_IMAGE_DIM: u32 = 16_384;
const MAX_IMAGE_PIXELS: u64 = 64_000_000;
const MAX_CANVAS_DIM: u32 = 4_096;
const MAX_FORM_DEPTH: usize = 8;
const MAX_GSTATE_DEPTH: usize = 64;
const MAX_INDEXED_PAGES: usize = 20_000;
const MAX_UNION_RECTS: usize = 256;
const DEFAULT_TARGET_MAX_DIM: u32 = 2_200;
const COVER_TARGET_MAX_DIM: u32 = 960;
const DEFAULT_PAGE_RECT: PdfRect = PdfRect {
    x0: 0.0,
    y0: 0.0,
    x1: 612.0,
    y1: 792.0,
};

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, Default)]
pub struct PdfComicAnalysis {
    pub is_comic: bool,
    pub page_count: usize,
    pub sampled_pages: usize,
    pub image_dominant_pages: usize,
    pub median_text_chars: usize,
    pub has_color_images: bool,
    pub all_one_bit_scans: bool,
}

/// Direct extraction result for a comic PDF page: either untouched single-image JPEG bytes
/// (zero-reencode `/DCTDecode` passthrough) or a decoded RGB bitmap ready for filtering/resizing
/// without an intermediate JPEG encode → decode roundtrip.
#[cfg_attr(not(test), allow(dead_code))]
pub enum PdfPageOutput {
    RawJpeg(Vec<u8>),
    Rgb(RgbImage),
}

/// Reusable per-worker PDF extraction session keeping one open `File` handle (zero `File::open`
/// per strip/stream) and one warm `hayro::RenderCache` (reused across all Tier-2 pages).
#[cfg_attr(not(test), allow(dead_code))]
pub struct PdfWorkerSession<'a> {
    file: File,
    render_cache: RenderCache<'a>,
}

/// Lightweight, thread-safe (`Send + Sync`) handle for extracting/rendering comic PDF pages
/// without loading multi-GB files or holding decoded bitmaps in RAM.
#[cfg_attr(not(test), allow(dead_code))]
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

#[derive(Clone, Copy, Debug)]
struct PdfRect {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl PdfRect {
    fn from_arr(a: [f64; 4]) -> Self {
        Self {
            x0: a[0].min(a[2]),
            y0: a[1].min(a[3]),
            x1: a[0].max(a[2]),
            y1: a[1].max(a[3]),
        }
    }

    fn width(self) -> f64 {
        (self.x1 - self.x0).max(0.0)
    }

    fn height(self) -> f64 {
        (self.y1 - self.y0).max(0.0)
    }

    fn area(self) -> f64 {
        self.width() * self.height()
    }

    fn clip_to(self, other: Self) -> Self {
        let x0 = self.x0.max(other.x0);
        let y0 = self.y0.max(other.y0);
        let x1 = self.x1.min(other.x1).max(x0);
        let y1 = self.y1.min(other.y1).max(y0);
        Self { x0, y0, x1, y1 }
    }
}

#[derive(Clone, Copy, Debug)]
struct Matrix {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Matrix {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    fn is_finite(self) -> bool {
        self.a.is_finite()
            && self.b.is_finite()
            && self.c.is_finite()
            && self.d.is_finite()
            && self.e.is_finite()
            && self.f.is_finite()
    }

    /// PDF affine matrix concatenation: `self * rhs` (row-vector convention: `[x y 1] * self * rhs`).
    fn concat(self, rhs: Self) -> Self {
        Self {
            a: self.a * rhs.a + self.b * rhs.c,
            b: self.a * rhs.b + self.b * rhs.d,
            c: self.c * rhs.a + self.d * rhs.c,
            d: self.c * rhs.b + self.d * rhs.d,
            e: self.e * rhs.a + self.f * rhs.c + rhs.e,
            f: self.e * rhs.b + self.f * rhs.d + rhs.f,
        }
    }

    fn apply(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    fn det_abs(self) -> f64 {
        (self.a * self.d - self.b * self.c).abs()
    }

    fn axis_orientation(self) -> Option<AxisOrientation> {
        if !self.is_finite() {
            return None;
        }
        let scale = self
            .a
            .abs()
            .max(self.b.abs())
            .max(self.c.abs())
            .max(self.d.abs());
        if scale <= 1e-6 {
            return None;
        }
        let eps = scale * 1e-3;
        if self.b.abs() <= eps && self.c.abs() <= eps && self.a.abs() > eps && self.d.abs() > eps {
            return Some(match (self.a > 0.0, self.d > 0.0) {
                (true, true) => AxisOrientation {
                    rot_cw: 0,
                    flip_h: false,
                    flip_v: false,
                },
                (false, false) => AxisOrientation {
                    rot_cw: 180,
                    flip_h: false,
                    flip_v: false,
                },
                (false, true) => AxisOrientation {
                    rot_cw: 0,
                    flip_h: true,
                    flip_v: false,
                },
                (true, false) => AxisOrientation {
                    rot_cw: 0,
                    flip_h: false,
                    flip_v: true,
                },
            });
        }
        if self.a.abs() <= eps && self.d.abs() <= eps && self.b.abs() > eps && self.c.abs() > eps {
            return Some(match (self.b < 0.0, self.c > 0.0) {
                (true, true) => AxisOrientation {
                    rot_cw: 90,
                    flip_h: false,
                    flip_v: false,
                },
                (false, false) => AxisOrientation {
                    rot_cw: 270,
                    flip_h: false,
                    flip_v: false,
                },
                (true, false) => AxisOrientation {
                    rot_cw: 90,
                    flip_h: true,
                    flip_v: false,
                },
                (false, true) => AxisOrientation {
                    rot_cw: 270,
                    flip_h: true,
                    flip_v: false,
                },
            });
        }
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AxisOrientation {
    rot_cw: u16,
    flip_h: bool,
    flip_v: bool,
}

impl AxisOrientation {
    fn is_identity(self) -> bool {
        self.rot_cw == 0 && !self.flip_h && !self.flip_v
    }

    fn swaps_axes(self) -> bool {
        self.rot_cw == 90 || self.rot_cw == 270
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PdfFilterKind {
    FlateDecode,
    DctDecode,
    AsciiHexDecode,
    Ascii85Decode,
    RunLengthDecode,
    OneBitCodec,
    Unsupported,
}

#[derive(Clone, Debug)]
struct PdfFilterSpec {
    kind: PdfFilterKind,
    predictor: i64,
    colors: Option<usize>,
    bpc: Option<usize>,
    columns: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BaseColorSpace {
    Gray,
    Rgb,
    Cmyk,
}

#[derive(Clone, Debug)]
enum IndexedPaletteSource {
    Inline(Vec<u8>),
    Stream {
        range: (u64, u64),
        filters: Vec<PdfFilterSpec>,
    },
}

#[derive(Clone, Debug)]
enum PdfColorSpace {
    DeviceGray,
    DeviceRgb,
    DeviceCmyk,
    Indexed {
        base: BaseColorSpace,
        hival: u8,
        lookup: IndexedPaletteSource,
    },
    Other {
        is_color: bool,
    },
}

impl PdfColorSpace {
    fn is_color(&self) -> bool {
        match self {
            Self::DeviceGray => false,
            Self::DeviceRgb | Self::DeviceCmyk => true,
            Self::Indexed { base, .. } => *base != BaseColorSpace::Gray,
            Self::Other { is_color } => *is_color,
        }
    }

    fn is_dct_passthrough_safe(&self) -> bool {
        matches!(self, Self::DeviceGray | Self::DeviceRgb)
    }

    fn is_pure_rust_raw_decodable(&self) -> bool {
        matches!(
            self,
            Self::DeviceGray | Self::DeviceRgb | Self::DeviceCmyk | Self::Indexed { .. }
        )
    }

    fn components(&self) -> usize {
        match self {
            Self::DeviceGray | Self::Indexed { .. } => 1,
            Self::DeviceRgb => 3,
            Self::DeviceCmyk => 4,
            Self::Other { .. } => 0,
        }
    }
}

#[derive(Clone, Debug)]
struct DrawnImage {
    width: u32,
    height: u32,
    bpc: u8,
    color_space: PdfColorSpace,
    filters: Vec<PdfFilterSpec>,
    has_smask: bool,
    has_mask: bool,
    is_image_mask: bool,
    has_custom_decode: bool,
    stream_range: Option<(u64, u64)>,
    unclipped_rect: PdfRect,
    clipped_rect: PdfRect,
    coverage: f64,
    axis_orient: Option<AxisOrientation>,
}

impl DrawnImage {
    fn is_one_bit(&self) -> bool {
        self.bpc == 1
            || self.is_image_mask
            || self
                .filters
                .iter()
                .any(|f| f.kind == PdfFilterKind::OneBitCodec)
    }

    fn is_pure_rust_decodable(&self) -> bool {
        if self.has_smask
            || self.has_mask
            || self.is_image_mask
            || self.has_custom_decode
            || self.axis_orient.is_none()
            || self.width == 0
            || self.height == 0
            || self.width > MAX_IMAGE_DIM
            || self.height > MAX_IMAGE_DIM
        {
            return false;
        }
        let Some((_off, len)) = self.stream_range else {
            return false;
        };
        if len == 0 || len as usize > MAX_IMAGE_STREAM_BYTES {
            return false;
        }
        let Some(pixels) = u64::from(self.width).checked_mul(u64::from(self.height)) else {
            return false;
        };
        if pixels > MAX_IMAGE_PIXELS {
            return false;
        }
        if let Some(last) = self.filters.last()
            && last.kind == PdfFilterKind::DctDecode
        {
            let transport_ok = self.filters[..self.filters.len() - 1].iter().all(|f| {
                matches!(
                    f.kind,
                    PdfFilterKind::FlateDecode
                        | PdfFilterKind::AsciiHexDecode
                        | PdfFilterKind::Ascii85Decode
                        | PdfFilterKind::RunLengthDecode
                )
            });
            return transport_ok && self.color_space.is_dct_passthrough_safe();
        }
        let all_supported = self.filters.iter().all(|f| {
            matches!(
                f.kind,
                PdfFilterKind::FlateDecode
                    | PdfFilterKind::AsciiHexDecode
                    | PdfFilterKind::Ascii85Decode
                    | PdfFilterKind::RunLengthDecode
            )
        });
        if !all_supported || !self.color_space.is_pure_rust_raw_decodable() {
            return false;
        }
        match self.color_space {
            PdfColorSpace::Indexed { .. } => matches!(self.bpc, 1 | 2 | 4 | 8),
            PdfColorSpace::DeviceGray | PdfColorSpace::DeviceRgb | PdfColorSpace::DeviceCmyk => {
                matches!(self.bpc, 1 | 2 | 4 | 8 | 16)
            }
            PdfColorSpace::Other { .. } => false,
        }
    }
}

#[derive(Clone, Debug)]
struct IndexedComicPage {
    page_box: PdfRect,
    rotation: i32,
    drawn_images: Vec<DrawnImage>,
    total_image_coverage: f64,
    visible_text_chars: usize,
    ocr_text_chars: usize,
    vector_paint_ops: usize,
    has_inline_image: bool,
}

#[derive(Clone, Debug)]
struct PageNodeEntry {
    obj_num: u32,
    page_box: PdfRect,
    rotation: i32,
    resources_raw: Option<Arc<str>>,
}

impl From<&PdfPageNodeInfo> for PageNodeEntry {
    fn from(info: &PdfPageNodeInfo) -> Self {
        Self {
            obj_num: info.obj_num,
            page_box: PdfRect::from_arr(info.page_box),
            rotation: info.rotation,
            resources_raw: info.resources_raw.clone(),
        }
    }
}

enum StreamSource<'a> {
    Slice(&'a [u8]),
    File(&'a mut File),
}

enum ComicIndexSource<'a, 'b> {
    FileIndex {
        index: &'a PdfFileIndex,
        file: Option<&'a mut File>,
    },
    SliceIndex {
        index: &'a mut PdfSliceIndex<'b>,
        data: &'b [u8],
    },
}

impl ComicIndexSource<'_, '_> {
    fn read_stream_bytes(&mut self, range: (u64, u64), max_bytes: usize) -> Result<Vec<u8>> {
        match self {
            Self::FileIndex { index, file } => {
                if let Some(raw) = index.raw_bytes_slice() {
                    let mut src = StreamSource::Slice(raw);
                    read_stream_bytes(&mut src, range, max_bytes)
                } else if let Some(f) = file.as_deref_mut() {
                    let mut src = StreamSource::File(f);
                    read_stream_bytes(&mut src, range, max_bytes)
                } else {
                    bail!("No file handle available for seeking PDF stream read")
                }
            }
            Self::SliceIndex { data, .. } => {
                let mut src = StreamSource::Slice(data);
                read_stream_bytes(&mut src, range, max_bytes)
            }
        }
    }

    fn decode_stream_with_filters(
        &mut self,
        range: (u64, u64),
        filters: &[PdfFilterSpec],
        max_out_bytes: usize,
    ) -> Result<Vec<u8>> {
        let buf = self.read_stream_bytes(range, MAX_IMAGE_STREAM_BYTES)?;
        apply_filters_to_buffer(buf, filters, None, max_out_bytes)
    }
}

impl PdfObjectSource for ComicIndexSource<'_, '_> {
    fn is_encrypted(&self) -> bool {
        match self {
            Self::FileIndex { index, .. } => index.is_encrypted(),
            Self::SliceIndex { index, .. } => index.is_encrypted(),
        }
    }

    fn root_obj(&self) -> Option<u32> {
        match self {
            Self::FileIndex { index, .. } => index.root_obj(),
            Self::SliceIndex { index, .. } => index.root_obj(),
        }
    }

    fn info_obj(&self) -> Option<u32> {
        match self {
            Self::FileIndex { index, .. } => index.info_obj(),
            Self::SliceIndex { index, .. } => index.info_obj(),
        }
    }

    fn get_object(&mut self, obj_num: u32) -> Option<Arc<PdfParsedObject>> {
        match self {
            Self::FileIndex { index, file } => {
                index.get_object_with_file(obj_num, file.as_deref_mut())
            }
            Self::SliceIndex { index, .. } => index.get_object(obj_num),
        }
    }

    fn all_object_nums(&self) -> Vec<u32> {
        match self {
            Self::FileIndex { index, .. } => index.all_object_nums(),
            Self::SliceIndex { index, .. } => index.all_object_nums(),
        }
    }
}

/// Inspect a PDF file and classify whether it is a comic/manga PDF (e.g., Humble Bundle,
/// Image/Dark Horse/IDW/Kodansha/Viz PDFs) vs a standard text/academic/scanned-text PDF.
/// Uses the seeking random-access [`PdfFileIndex`] so large 500 MB–2 GB PDFs are never loaded into RAM.
#[cfg_attr(not(test), allow(dead_code))]
pub fn analyze_pdf_is_comic(path: &Path) -> Result<PdfComicAnalysis> {
    let index = PdfFileIndex::open(path)?;
    if index.is_encrypted() {
        return Ok(PdfComicAnalysis::default());
    }
    let mut file_opt = index.open_file_if_seeking()?;
    let mut src = ComicIndexSource::FileIndex {
        index: &index,
        file: file_opt.as_mut(),
    };
    let page_nodes = collect_page_nodes_from_source(&mut src);
    Ok(analyze_comic_pages(&page_nodes, &mut src, Some(path)))
}

/// Fast variant operating on already-read PDF bytes + optional file path (for filename hints).
/// Uses seeking XRef parsing directly on `data` with automatic fallback to linear scanning.
#[cfg_attr(not(test), allow(dead_code))]
pub fn analyze_pdf_bytes_is_comic(
    data: &[u8],
    path_hint: Option<&Path>,
) -> Result<PdfComicAnalysis> {
    let mut slice_index = PdfSliceIndex::from_bytes(data)?;
    if slice_index.is_encrypted() {
        return Ok(PdfComicAnalysis::default());
    }
    let mut src = ComicIndexSource::SliceIndex {
        index: &mut slice_index,
        data,
    };
    let page_nodes = collect_page_nodes_from_source(&mut src);
    Ok(analyze_comic_pages(&page_nodes, &mut src, path_hint))
}

/// Reuse an already-open [`PdfFileIndex`] and pre-walked `page_nodes` for single-pass
/// [`crate::engine::pdf_kfx::inspect_pdf_full`]. Parallelizes per-page content stream analysis
/// across the up-to-10 sampled interior pages when `page_count >= 5`.
pub(crate) fn analyze_pdf_is_comic_indexed(
    index: &PdfFileIndex,
    page_nodes: &[PdfPageNodeInfo],
    path_hint: Option<&Path>,
    mut file: Option<&mut File>,
) -> PdfComicAnalysis {
    if index.is_encrypted() {
        return PdfComicAnalysis::default();
    }
    let nodes: Vec<PageNodeEntry> = page_nodes.iter().map(PageNodeEntry::from).collect();
    let page_count = nodes.len();
    if page_count < 3 {
        return PdfComicAnalysis {
            is_comic: false,
            page_count,
            ..Default::default()
        };
    }
    let has_hint = {
        let mut src = ComicIndexSource::FileIndex {
            index,
            file: file.as_deref_mut(),
        };
        detect_comic_hint_from_source(&mut src, path_hint)
    };
    let (lo, hi) = if page_count >= 5 {
        (1usize, page_count - 2)
    } else {
        (0usize, page_count - 1)
    };
    let span = hi - lo + 1;
    let sample_indices: Vec<usize> = if span <= 10 {
        (lo..=hi).collect()
    } else {
        (0..10).map(|k| lo + (k * (span - 1)) / 9).collect()
    };

    if sample_indices.len() >= 4 {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8)
            .min(sample_indices.len());
        let next = std::sync::atomic::AtomicUsize::new(0);
        let slots: Vec<std::sync::Mutex<Option<IndexedComicPage>>> = (0..sample_indices.len())
            .map(|_| std::sync::Mutex::new(None))
            .collect();
        std::thread::scope(|s| {
            let next_ref = &next;
            let indices_ref = &sample_indices;
            let nodes_ref = &nodes;
            let slots_ref = &slots;
            for _ in 0..workers {
                s.spawn(move || {
                    let mut owned_file = index.open_file_if_seeking().ok().flatten();
                    let mut src = ComicIndexSource::FileIndex {
                        index,
                        file: owned_file.as_mut(),
                    };
                    loop {
                        let k = next_ref.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if k >= indices_ref.len() {
                            break;
                        }
                        let analyzed = analyze_page_node(&nodes_ref[indices_ref[k]], &mut src);
                        if let Ok(mut g) = slots_ref[k].lock() {
                            *g = Some(analyzed);
                        }
                    }
                });
            }
        });
        let analyzed_pages: Vec<IndexedComicPage> = slots
            .into_iter()
            .filter_map(|m| m.into_inner().ok().flatten())
            .collect();
        return finalize_comic_analysis(page_count, has_hint, &analyzed_pages);
    }

    let mut src = ComicIndexSource::FileIndex { index, file };
    let analyzed_pages: Vec<IndexedComicPage> = sample_indices
        .iter()
        .map(|&idx| analyze_page_node(&nodes[idx], &mut src))
        .collect();
    finalize_comic_analysis(page_count, has_hint, &analyzed_pages)
}

fn analyze_comic_pages(
    page_nodes: &[PageNodeEntry],
    src: &mut ComicIndexSource<'_, '_>,
    path_hint: Option<&Path>,
) -> PdfComicAnalysis {
    let page_count = page_nodes.len();
    if page_count < 3 {
        return PdfComicAnalysis {
            is_comic: false,
            page_count,
            ..Default::default()
        };
    }

    let has_hint = detect_comic_hint_from_source(src, path_hint);

    // Sample up to 10 evenly spaced interior pages (skip page 0 & last page when page_count >= 5).
    let (lo, hi) = if page_count >= 5 {
        (1usize, page_count - 2)
    } else {
        (0usize, page_count - 1)
    };
    let span = hi - lo + 1;
    let sample_indices: Vec<usize> = if span <= 10 {
        (lo..=hi).collect()
    } else {
        (0..10).map(|k| lo + (k * (span - 1)) / 9).collect()
    };

    let analyzed_pages: Vec<IndexedComicPage> = sample_indices
        .into_iter()
        .map(|idx| analyze_page_node(&page_nodes[idx], src))
        .collect();
    finalize_comic_analysis(page_count, has_hint, &analyzed_pages)
}

fn finalize_comic_analysis(
    page_count: usize,
    has_hint: bool,
    analyzed_pages: &[IndexedComicPage],
) -> PdfComicAnalysis {
    let sampled_pages = analyzed_pages.len();
    let mut image_dominant_pages = 0usize;
    let mut heavy_prose_pages = 0usize;
    let mut one_bit_dom_pages = 0usize;
    let mut has_color_images = false;
    let mut visible_counts = Vec::with_capacity(sampled_pages);
    let mut ocr_counts = Vec::with_capacity(sampled_pages);
    let mut total_text_counts = Vec::with_capacity(sampled_pages);

    for analyzed in analyzed_pages {
        let has_400x400 = analyzed
            .drawn_images
            .iter()
            .any(|img| img.width >= 400 && img.height >= 400);
        let is_img_dom = analyzed.total_image_coverage >= 0.65
            || (analyzed.total_image_coverage >= 0.55
                && has_400x400
                && analyzed.visible_text_chars <= 80);
        let is_heavy_prose = analyzed.visible_text_chars >= 600
            || (analyzed.visible_text_chars >= 300 && analyzed.total_image_coverage < 0.50);

        if is_img_dom {
            image_dominant_pages += 1;
            let mut has_substantial = false;
            let mut all_sub_one_bit = true;
            for img in &analyzed.drawn_images {
                if img.coverage >= 0.05 {
                    has_substantial = true;
                    if !img.is_one_bit() {
                        all_sub_one_bit = false;
                    }
                    if img.color_space.is_color() {
                        has_color_images = true;
                    }
                }
            }
            if has_substantial && all_sub_one_bit {
                one_bit_dom_pages += 1;
            }
        }
        if is_heavy_prose {
            heavy_prose_pages += 1;
        }
        visible_counts.push(analyzed.visible_text_chars);
        ocr_counts.push(analyzed.ocr_text_chars);
        total_text_counts.push(
            analyzed
                .visible_text_chars
                .saturating_add(analyzed.ocr_text_chars),
        );
    }

    let median_visible_text = median_usize(&mut visible_counts);
    let median_ocr_chars = median_usize(&mut ocr_counts);
    let median_text_chars = median_usize(&mut total_text_counts);
    let image_dominant_ratio = if sampled_pages > 0 {
        image_dominant_pages as f64 / sampled_pages as f64
    } else {
        0.0
    };
    let heavy_prose_ratio = if sampled_pages > 0 {
        heavy_prose_pages as f64 / sampled_pages as f64
    } else {
        0.0
    };
    let one_bit_ratio = if image_dominant_pages > 0 {
        one_bit_dom_pages as f64 / image_dominant_pages as f64
    } else {
        0.0
    };
    let all_one_bit_scans = image_dominant_pages > 0 && one_bit_ratio >= 0.80;

    let is_comic = if median_ocr_chars >= 400 {
        // Scanned book with invisible OCR text layer
        false
    } else if all_one_bit_scans && !has_hint {
        // 1-bit monochrome document scans without strong comic/manga hint
        false
    } else {
        let standard_raster =
            image_dominant_ratio >= 0.70 && heavy_prose_ratio <= 0.25 && median_visible_text <= 180;
        let vector_lettered = image_dominant_ratio >= 0.85
            && heavy_prose_ratio <= 0.30
            && median_visible_text <= 450
            && (has_color_images || has_hint);
        let hinted_comic = has_hint && image_dominant_ratio >= 0.60 && heavy_prose_ratio <= 0.30;
        standard_raster || vector_lettered || hinted_comic
    };

    PdfComicAnalysis {
        is_comic,
        page_count,
        sampled_pages,
        image_dominant_pages,
        median_text_chars,
        has_color_images,
        all_one_bit_scans,
    }
}

#[cfg_attr(not(test), allow(dead_code))]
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
        let (page_nodes, chapters) = {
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

        let raw_bytes = OnceLock::new();
        if let Some(arc) = index.raw_bytes_arc() {
            let _ = raw_bytes.set(Ok(arc));
        }

        let mut pages: Vec<OnceLock<IndexedComicPage>> =
            (0..page_nodes.len()).map(|_| OnceLock::new()).collect();
        let hayro_pdf = OnceLock::new();

        // Fallback if our page tree walk found 0 pages: try `hayro` once via shared `Arc<Vec<u8>>`.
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

    /// Construct a lazy [`PdfComicDocument`] reusing an already-open [`PdfFileIndex`],
    /// pre-walked `page_nodes`, optional pre-extracted `chapters`, and optional pre-parsed
    /// `hayro` [`Pdf`] handle (avoiding duplicate file opens, XRef parses, and page-tree walks).
    pub(crate) fn from_indexed(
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
    pub(crate) fn extract_cover_jpeg_if_raster(&self) -> Option<Vec<u8>> {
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

    pub(crate) fn file_index(&self) -> &PdfFileIndex {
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
            file,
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

        let page = self.get_or_analyze_page(page_index, Some(&mut session.file));

        // Tier 1: Fast lossless JPEG passthrough or pure-Rust RGB decode reusing `session.file`.
        let tier1_out = if let Some(raw) = self.inner.index.raw_bytes_slice() {
            let mut src = StreamSource::Slice(raw);
            try_extract_page_tier1_output(page, &mut src)
        } else {
            let mut src = StreamSource::File(&mut session.file);
            try_extract_page_tier1_output(page, &mut src)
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
                } else {
                    let mut src = StreamSource::File(&mut session.file);
                    try_extract_largest_image_best_effort_output(page, &mut src)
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

/// Convenience helper for single-page extraction (cover, preview, page-as-cover).
/// Returns `(image_bytes, total_pages)`.
#[cfg_attr(not(test), allow(dead_code))]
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

/// Raw cover output helper reusing an already-open [`PdfFileIndex`] and `page_nodes` with a
/// caller-specified `target_max_dim` for Tier-2 `hayro` rendering. Returns the raw [`PdfPageOutput`]
/// directly without re-encoding to an intermediate JPEG, plus any lazily parsed `hayro::Pdf`.
pub(crate) fn extract_pdf_cover_output_if_raster_indexed_with_hayro(
    path: &Path,
    index: &PdfFileIndex,
    page_nodes: &[PdfPageNodeInfo],
    mut file: Option<&mut File>,
    target_max_dim: u32,
) -> (Option<PdfPageOutput>, Option<Arc<Pdf>>) {
    if index.is_encrypted() {
        return (None, None);
    }
    let Some(first_info) = page_nodes.first() else {
        return (None, None);
    };
    let first_node = PageNodeEntry::from(first_info);
    let mut owned_file = if file.is_none() {
        index.open_file_if_seeking().ok().flatten()
    } else {
        None
    };
    let page0 = {
        let active_file = file.as_deref_mut().or(owned_file.as_mut());
        let mut src = ComicIndexSource::FileIndex {
            index,
            file: active_file,
        };
        analyze_page_node(&first_node, &mut src)
    };

    let has_raster = page0.has_inline_image
        || page0.total_image_coverage >= 0.15
        || page0
            .drawn_images
            .iter()
            .any(|img| img.width >= 120 && img.height >= 160);
    if !has_raster {
        return (None, None);
    }

    // Tier 1: extract directly via seeking File or in-memory slice without encoding/decoding twice.
    let tier1 = if let Some(raw) = index.raw_bytes_slice() {
        let mut src = StreamSource::Slice(raw);
        try_extract_page_tier1_output(&page0, &mut src)
    } else if let Some(f) = file.as_deref_mut().or(owned_file.as_mut()) {
        let mut src = StreamSource::File(f);
        try_extract_page_tier1_output(&page0, &mut src)
    } else {
        None
    };
    if let Some(output) = tier1 {
        return (Some(output), None);
    }

    // Tier 2 (`hayro`): lazily share `Arc<Vec<u8>>` zero-copy with `parse_hayro_pdf`.
    let mut parsed_hayro: Option<Arc<Pdf>> = None;
    let arc_bytes = index
        .raw_bytes_arc()
        .or_else(|| fs::read(path).ok().map(Arc::new));
    if let Some(bytes) = arc_bytes
        && let Ok(pdf) = parse_hayro_pdf(bytes)
    {
        let cache = RenderCache::new();
        let res = render_page_hayro_rgb(&pdf, 0, target_max_dim, &cache)
            .ok()
            .map(PdfPageOutput::Rgb);
        parsed_hayro = Some(pdf);
        if res.is_some() {
            return (res, parsed_hayro);
        }
    }

    let best = if let Some(raw) = index.raw_bytes_slice() {
        let mut src = StreamSource::Slice(raw);
        try_extract_largest_image_best_effort_output(&page0, &mut src)
    } else if let Some(f) = file.or(owned_file.as_mut()) {
        let mut src = StreamSource::File(f);
        try_extract_largest_image_best_effort_output(&page0, &mut src)
    } else {
        None
    };
    (best, parsed_hayro)
}

/// Cover helper reusing an already-open [`PdfFileIndex`] and `page_nodes` (zero full-file read
/// for Tier-1 covers; lazy `Arc<Vec<u8>>` sharing for Tier-2 `hayro` covers). Also returns the
/// lazily parsed `hayro::Pdf` if Tier-2 was invoked so callers can reuse it without re-parsing.
pub(crate) fn extract_pdf_cover_jpeg_if_raster_indexed_with_hayro(
    path: &Path,
    index: &PdfFileIndex,
    page_nodes: &[PdfPageNodeInfo],
    file: Option<&mut File>,
) -> (Option<Vec<u8>>, Option<Arc<Pdf>>) {
    let (out, parsed_hayro) = extract_pdf_cover_output_if_raster_indexed_with_hayro(
        path,
        index,
        page_nodes,
        file,
        COVER_TARGET_MAX_DIM,
    );
    (
        out.and_then(|o| normalize_cover_output(o, COVER_TARGET_MAX_DIM)),
        parsed_hayro,
    )
}

/// Cover helper reusing an already-open [`PdfFileIndex`] and `page_nodes` (zero full-file read
/// for Tier-1 covers; lazy `Arc<Vec<u8>>` sharing for Tier-2 `hayro` covers).
pub(crate) fn extract_pdf_cover_jpeg_if_raster_indexed(
    path: &Path,
    index: &PdfFileIndex,
    page_nodes: &[PdfPageNodeInfo],
    file: Option<&mut File>,
) -> Option<Vec<u8>> {
    extract_pdf_cover_jpeg_if_raster_indexed_with_hayro(path, index, page_nodes, file).0
}

/// Zero-copy `Arc<Vec<u8>>` cover helper sharing the buffer directly with `hayro::hayro_syntax::Pdf`.
#[allow(dead_code)]
pub(crate) fn extract_pdf_cover_jpeg_if_raster_arc(
    _path: &Path,
    data: Arc<Vec<u8>>,
) -> Option<Vec<u8>> {
    extract_pdf_cover_jpeg_from_slice(&data, Some(data.clone()))
}

/// Cover helper for `pdf_kfx::inspect_pdf_with_cover` / `books.rs`: extracts page 0 as JPEG only
/// when page 0 actually contains raster image content (never rasterizes plain text-only PDFs).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn extract_pdf_cover_jpeg_if_raster(_path: &Path, data: &[u8]) -> Option<Vec<u8>> {
    extract_pdf_cover_jpeg_from_slice(data, None)
}

fn extract_pdf_cover_jpeg_from_slice(
    data: &[u8],
    shared_arc: Option<Arc<Vec<u8>>>,
) -> Option<Vec<u8>> {
    let mut slice_index = PdfSliceIndex::from_bytes(data).ok()?;
    if slice_index.is_encrypted() {
        return None;
    }
    let page0 = {
        let mut src = ComicIndexSource::SliceIndex {
            index: &mut slice_index,
            data,
        };
        let page_nodes = collect_page_nodes_from_source(&mut src);
        let first_node = page_nodes.first()?;
        analyze_page_node(first_node, &mut src)
    };

    let has_raster = page0.has_inline_image
        || page0.total_image_coverage >= 0.15
        || page0
            .drawn_images
            .iter()
            .any(|img| img.width >= 120 && img.height >= 160);
    if !has_raster {
        return None;
    }

    let mut stream_src = StreamSource::Slice(data);
    if let Some(output) = try_extract_page_tier1_output(&page0, &mut stream_src) {
        return normalize_cover_output(output, COVER_TARGET_MAX_DIM);
    }

    // Fall through to pure-Rust Tier 2 (`hayro`) full-fidelity rendering at cover size (~960px),
    // sharing `Arc<Vec<u8>>` zero-copy when provided.
    let hayro_bytes = shared_arc.unwrap_or_else(|| Arc::new(data.to_vec()));
    if let Ok(pdf) = parse_hayro_pdf(hayro_bytes) {
        let cache = RenderCache::new();
        if let Ok(rgb) = render_page_hayro_rgb(&pdf, 0, COVER_TARGET_MAX_DIM, &cache) {
            return normalize_cover_rgb(rgb, COVER_TARGET_MAX_DIM);
        }
    }
    try_extract_largest_image_best_effort_output(&page0, &mut stream_src)
        .and_then(|out| normalize_cover_output(out, COVER_TARGET_MAX_DIM))
}

fn normalize_cover_output(output: PdfPageOutput, max_dim: u32) -> Option<Vec<u8>> {
    match output {
        PdfPageOutput::RawJpeg(bytes) => normalize_cover_jpeg(&bytes, max_dim),
        PdfPageOutput::Rgb(rgb) => normalize_cover_rgb(rgb, max_dim),
    }
}

fn normalize_cover_rgb(img: RgbImage, max_dim: u32) -> Option<Vec<u8>> {
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return None;
    }
    let resized = if w.max(h) > max_dim {
        let scale = max_dim as f64 / w.max(h) as f64;
        let nw = ((w as f64 * scale).round() as u32).clamp(1, max_dim);
        let nh = ((h as f64 * scale).round() as u32).clamp(1, max_dim);
        imageops::resize(&img, nw, nh, FilterType::CatmullRom)
    } else {
        img
    };
    encode_opaque_jpeg_rgb(&resized, 90).ok()
}

fn normalize_cover_jpeg(bytes: &[u8], max_dim: u32) -> Option<Vec<u8>> {
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let fmt = reader.format();
    let (w, h) = reader.into_dimensions().ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    if fmt == Some(ImageFormat::Jpeg) && w.max(h) <= max_dim.saturating_add(240) {
        return Some(bytes.to_vec());
    }
    let img = image::load_from_memory(bytes).ok()?.to_rgb8();
    normalize_cover_rgb(img, max_dim)
}

// ============================================================================
// Page Tree Walking & Per-Page Content Stream Analysis
// ============================================================================

fn collect_page_nodes_from_source(src: &mut impl PdfObjectSource) -> Vec<PageNodeEntry> {
    let mut nodes = Vec::new();
    let catalog_num = find_catalog_obj_num_from_source(src);
    if let Some(cat_num) = catalog_num
        && let Some(cat_obj) = src.get_object(cat_num)
        && let Some(pages_root) = find_ref_after(&cat_obj.dict, "/Pages")
    {
        let mut visited = HashSet::new();
        let inherited = InheritedPageState {
            media: [
                DEFAULT_PAGE_RECT.x0,
                DEFAULT_PAGE_RECT.y0,
                DEFAULT_PAGE_RECT.x1,
                DEFAULT_PAGE_RECT.y1,
            ],
            crop: None,
            rotation: 0,
            resources_raw: None,
        };
        walk_page_nodes(pages_root, src, &inherited, &mut visited, &mut nodes);
    }

    if nodes.is_empty() {
        let mut obj_nums = src.all_object_nums();
        obj_nums.sort_unstable();
        for num in obj_nums {
            if nodes.len() >= MAX_INDEXED_PAGES {
                break;
            }
            let Some(obj) = src.get_object(num) else {
                continue;
            };
            let body = &obj.dict;
            let mut node_type: Option<&str> = None;
            let mut media_raw: Option<&str> = None;
            let mut crop_raw: Option<&str> = None;
            let mut rot_raw: Option<&str> = None;
            let mut res_raw: Option<&str> = None;
            for (k, v) in PdfDictIter::new(body) {
                match k {
                    "/Type" => node_type = Some(v),
                    "/MediaBox" => media_raw = Some(v),
                    "/CropBox" => crop_raw = Some(v),
                    "/Rotate" => rot_raw = Some(v),
                    "/Resources" => res_raw = Some(v),
                    _ => {}
                }
            }
            if node_type != Some("/Page") {
                continue;
            }
            let media = media_raw
                .and_then(|r| extract_pdf_rect_from_raw(r, src))
                .unwrap_or([
                    DEFAULT_PAGE_RECT.x0,
                    DEFAULT_PAGE_RECT.y0,
                    DEFAULT_PAGE_RECT.x1,
                    DEFAULT_PAGE_RECT.y1,
                ]);
            let crop = crop_raw.and_then(|r| extract_pdf_rect_from_raw(r, src));
            let page_box = PdfRect::from_arr(effective_page_rect(media, crop));
            let rotation = rot_raw
                .and_then(|r| r.trim().parse::<i64>().ok())
                .unwrap_or(0) as i32;
            let resources_raw = res_raw.map(Arc::<str>::from);
            nodes.push(PageNodeEntry {
                obj_num: num,
                page_box,
                rotation,
                resources_raw,
            });
        }
    }
    nodes
}

struct InheritedPageState {
    media: [f64; 4],
    crop: Option<[f64; 4]>,
    rotation: i32,
    resources_raw: Option<Arc<str>>,
}

fn walk_page_nodes(
    node_num: u32,
    src: &mut impl PdfObjectSource,
    inherited: &InheritedPageState,
    visited: &mut HashSet<u32>,
    out: &mut Vec<PageNodeEntry>,
) {
    if out.len() >= MAX_INDEXED_PAGES || !visited.insert(node_num) {
        return;
    }
    let Some(obj) = src.get_object(node_num) else {
        return;
    };
    let body = &obj.dict;
    let mut node_type: Option<&str> = None;
    let mut media_raw: Option<&str> = None;
    let mut crop_raw: Option<&str> = None;
    let mut rot_raw: Option<&str> = None;
    let mut res_raw: Option<&str> = None;
    let mut kids_raw: Option<&str> = None;
    for (k, v) in PdfDictIter::new(body) {
        match k {
            "/Type" => node_type = Some(v),
            "/MediaBox" => media_raw = Some(v),
            "/CropBox" => crop_raw = Some(v),
            "/Rotate" => rot_raw = Some(v),
            "/Resources" => res_raw = Some(v),
            "/Kids" => kids_raw = Some(v),
            _ => {}
        }
    }

    let cur_media = media_raw
        .and_then(|r| extract_pdf_rect_from_raw(r, src))
        .unwrap_or(inherited.media);
    let cur_crop = crop_raw
        .and_then(|r| extract_pdf_rect_from_raw(r, src))
        .or(inherited.crop);
    let cur_rot = rot_raw
        .and_then(|r| r.trim().parse::<i64>().ok())
        .map(|v| v as i32)
        .unwrap_or(inherited.rotation);
    let cur_res: Option<Arc<str>> = res_raw
        .map(Arc::<str>::from)
        .or_else(|| inherited.resources_raw.clone());

    if node_type == Some("/Pages") {
        let next_state = InheritedPageState {
            media: cur_media,
            crop: cur_crop,
            rotation: cur_rot,
            resources_raw: cur_res,
        };
        let kids = kids_raw
            .map(|r| parse_kids_refs_from_raw(r, src))
            .unwrap_or_default();
        for kid in kids {
            if out.len() >= MAX_INDEXED_PAGES {
                break;
            }
            walk_page_nodes(kid, src, &next_state, visited, out);
        }
    } else if node_type == Some("/Page") {
        let page_box = PdfRect::from_arr(effective_page_rect(cur_media, cur_crop));
        out.push(PageNodeEntry {
            obj_num: node_num,
            page_box,
            rotation: cur_rot,
            resources_raw: cur_res,
        });
    }
}

fn resolve_xobject_map(
    resources_raw: Option<&str>,
    src: &mut impl PdfObjectSource,
) -> HashMap<String, u32> {
    let mut map = HashMap::new();
    let Some(raw) = resources_raw else {
        return map;
    };
    let res_dict = resolve_pdf_value_cow(raw, src);
    let Some(xobj_raw) = pdf_dict_get(&res_dict, "/XObject") else {
        return map;
    };
    let xobj_dict = resolve_pdf_value_cow(xobj_raw, src);
    for (name, val) in PdfDictIter::new(&xobj_dict) {
        if let Some(obj_num) = parse_exact_indirect_ref(val) {
            map.insert(unescape_pdf_name(name), obj_num);
        }
    }
    map
}

fn unescape_pdf_name(name: &str) -> String {
    if !name.contains('#') {
        return name.to_owned();
    }
    let bytes = name.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'#'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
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

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn analyze_page_node(node: &PageNodeEntry, src: &mut ComicIndexSource<'_, '_>) -> IndexedComicPage {
    let mut result = IndexedComicPage {
        page_box: node.page_box,
        rotation: node.rotation,
        drawn_images: Vec::new(),
        total_image_coverage: 0.0,
        visible_text_chars: 0,
        ocr_text_chars: 0,
        vector_paint_ops: 0,
        has_inline_image: false,
    };

    let Some(page_obj) = src.get_object(node.obj_num) else {
        return result;
    };
    let content_refs = parse_contents_refs_from_source(&page_obj.dict, src);
    if content_refs.is_empty() {
        return result;
    }

    let xobjects = resolve_xobject_map(node.resources_raw.as_deref(), src);
    let mut combined = Vec::new();
    for cref in content_refs {
        let Some(stream_obj) = src.get_object(cref) else {
            continue;
        };
        let Some(range) = stream_obj.stream_range else {
            continue;
        };
        let filters = parse_filters_for_dict(&stream_obj.dict, src);
        if let Ok(decoded) =
            src.decode_stream_with_filters(range, &filters, MAX_CONTENT_STREAM_BYTES)
        {
            if !combined.is_empty() {
                combined.push(b'\n');
            }
            if combined.len().saturating_add(decoded.len()) <= MAX_CONTENT_STREAM_BYTES {
                combined.extend_from_slice(&decoded);
            }
        }
    }

    if !combined.is_empty() {
        let mut active_forms = HashSet::new();
        let mut ctx = ContentExecCtx {
            src,
            page_box: node.page_box,
            result: &mut result,
            active_forms: &mut active_forms,
        };
        execute_content_stream(&combined, Matrix::IDENTITY, 0, &xobjects, 0, &mut ctx);
    }

    let rects: Vec<PdfRect> = result
        .drawn_images
        .iter()
        .map(|img| img.clipped_rect)
        .filter(|r| r.area() > 0.0)
        .collect();
    let page_area = node.page_box.area();
    if page_area > 1.0 && !rects.is_empty() {
        result.total_image_coverage = (union_rect_area(&rects) / page_area).clamp(0.0, 1.0);
    }

    result
}

struct ContentExecCtx<'a, 'b, 'c> {
    src: &'a mut ComicIndexSource<'b, 'c>,
    page_box: PdfRect,
    result: &'a mut IndexedComicPage,
    active_forms: &'a mut HashSet<u32>,
}

#[derive(Clone, Copy, Debug)]
enum CsToken<'a> {
    Num(f64),
    Name(&'a [u8]),
    TextChars(usize),
}

fn lookup_xobject_name(xobjects: &HashMap<String, u32>, raw_name: &[u8]) -> Option<u32> {
    if !raw_name.contains(&b'#')
        && let Ok(s) = std::str::from_utf8(raw_name)
    {
        return xobjects.get(s).copied();
    }
    let unescaped = unescape_pdf_name(&String::from_utf8_lossy(raw_name));
    xobjects.get(&unescaped).copied()
}

fn execute_content_stream(
    stream: &[u8],
    initial_ctm: Matrix,
    initial_tr: i32,
    xobjects: &HashMap<String, u32>,
    form_depth: usize,
    ctx: &mut ContentExecCtx<'_, '_, '_>,
) {
    let mut ctm = initial_ctm;
    let mut text_render_mode = initial_tr;
    let mut gstate_stack: Vec<(Matrix, i32)> = Vec::new();
    let mut in_text = false;
    let mut operands: Vec<CsToken<'_>> = Vec::new();
    let mut text_scratch: Vec<u8> = Vec::new();

    let mut i = 0usize;
    while i < stream.len() {
        let b = stream[i];
        if is_pdf_whitespace(b) {
            i += 1;
            continue;
        }
        if b == b'%' {
            while i < stream.len() && stream[i] != b'\n' && stream[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if b == b'(' {
            let (chars, next) = count_pdf_literal_chars(stream, i, &mut text_scratch);
            operands.push(CsToken::TextChars(chars));
            i = next;
            continue;
        }
        if b == b'<' {
            if stream.get(i + 1) == Some(&b'<') {
                i = scan_pdf_dict_end(stream, i).unwrap_or(stream.len());
                continue;
            }
            let (chars, next) = count_pdf_hex_chars(stream, i, &mut text_scratch);
            operands.push(CsToken::TextChars(chars));
            i = next;
            continue;
        }
        if b == b'[' {
            let (chars, next) = count_pdf_array_text_chars(stream, i, &mut text_scratch);
            operands.push(CsToken::TextChars(chars));
            i = next;
            continue;
        }
        if b == b'/' {
            let start = i;
            i += 1;
            while i < stream.len() && !is_pdf_ws_or_delim(stream[i]) {
                i += 1;
            }
            operands.push(CsToken::Name(&stream[start..i]));
            continue;
        }
        if b == b'-' || b == b'+' || b == b'.' || b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < stream.len() && !is_pdf_ws_or_delim(stream[i]) {
                i += 1;
            }
            if let Ok(s) = std::str::from_utf8(&stream[start..i])
                && let Ok(n) = s.parse::<f64>()
                && n.is_finite()
            {
                operands.push(CsToken::Num(n));
            }
            continue;
        }
        if b.is_ascii_alphabetic() || matches!(b, b'\'' | b'"' | b'*') {
            let start = i;
            i += 1;
            while i < stream.len() && !is_pdf_ws_or_delim(stream[i]) {
                i += 1;
            }
            let op = std::str::from_utf8(&stream[start..i]).unwrap_or("");
            match op {
                "BI" => {
                    ctx.result.has_inline_image = true;
                    i = skip_inline_image(stream, i);
                    operands.clear();
                    continue;
                }
                "q" => {
                    if gstate_stack.len() < MAX_GSTATE_DEPTH {
                        gstate_stack.push((ctm, text_render_mode));
                    }
                }
                "Q" => {
                    if let Some((saved_ctm, saved_tr)) = gstate_stack.pop() {
                        ctm = saved_ctm;
                        text_render_mode = saved_tr;
                    }
                }
                "cm" => {
                    if operands.len() >= 6 {
                        let tail = &operands[operands.len() - 6..];
                        if let (
                            CsToken::Num(a),
                            CsToken::Num(b_val),
                            CsToken::Num(c),
                            CsToken::Num(d),
                            CsToken::Num(e),
                            CsToken::Num(f),
                        ) = (tail[0], tail[1], tail[2], tail[3], tail[4], tail[5])
                        {
                            let m = Matrix {
                                a,
                                b: b_val,
                                c,
                                d,
                                e,
                                f,
                            };
                            let next_ctm = m.concat(ctm);
                            if next_ctm.is_finite() {
                                ctm = next_ctm;
                            }
                        }
                    }
                }
                "BT" => {
                    in_text = true;
                }
                "ET" => {
                    in_text = false;
                }
                "Tr" => {
                    if let Some(CsToken::Num(mode)) = operands.last() {
                        text_render_mode = mode.round() as i32;
                    }
                }
                "Tj" | "TJ" | "'" | "\"" if in_text => {
                    let chars = operands
                        .iter()
                        .rev()
                        .find_map(|tok| match tok {
                            CsToken::TextChars(c) => Some(*c),
                            _ => None,
                        })
                        .unwrap_or(0);
                    if text_render_mode == 3 {
                        ctx.result.ocr_text_chars = ctx.result.ocr_text_chars.saturating_add(chars);
                    } else {
                        ctx.result.visible_text_chars =
                            ctx.result.visible_text_chars.saturating_add(chars);
                    }
                }
                "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "sh" => {
                    ctx.result.vector_paint_ops = ctx.result.vector_paint_ops.saturating_add(1);
                }
                "Do" => {
                    if let Some(CsToken::Name(raw_name)) = operands.last()
                        && let Some(obj_num) = lookup_xobject_name(xobjects, raw_name)
                        && let Some(xobj) = ctx.src.get_object(obj_num)
                    {
                        if has_pdf_name_value(&xobj.dict, "/Subtype", "/Image") {
                            if let Some(drawn) = build_drawn_image(&xobj, ctm, ctx) {
                                ctx.result.drawn_images.push(drawn);
                            }
                        } else if has_pdf_name_value(&xobj.dict, "/Subtype", "/Form")
                            && form_depth < MAX_FORM_DEPTH
                            && ctx.active_forms.insert(obj_num)
                        {
                            let form_matrix = parse_pdf_matrix(&xobj.dict, "/Matrix", ctx.src)
                                .unwrap_or(Matrix::IDENTITY);
                            let form_ctm = form_matrix.concat(ctm);
                            let form_res_raw = pdf_dict_get(&xobj.dict, "/Resources");
                            let owned_form_xobjects =
                                form_res_raw.map(|raw| resolve_xobject_map(Some(raw), ctx.src));
                            let form_xobjects = owned_form_xobjects.as_ref().unwrap_or(xobjects);
                            if let Some(range) = xobj.stream_range {
                                let filters = parse_filters_for_dict(&xobj.dict, ctx.src);
                                if let Ok(form_bytes) = ctx.src.decode_stream_with_filters(
                                    range,
                                    &filters,
                                    MAX_CONTENT_STREAM_BYTES,
                                ) {
                                    execute_content_stream(
                                        &form_bytes,
                                        form_ctm,
                                        text_render_mode,
                                        form_xobjects,
                                        form_depth + 1,
                                        ctx,
                                    );
                                }
                            }
                            ctx.active_forms.remove(&obj_num);
                        }
                    }
                }
                _ => {}
            }
            operands.clear();
            continue;
        }
        i += 1;
    }
}

fn skip_inline_image(stream: &[u8], mut i: usize) -> usize {
    // Scan from after BI to ID, then past binary data to EI delimited by whitespace/EOF.
    while i + 2 <= stream.len() {
        if &stream[i..i + 2] == b"ID"
            && (i == 0 || is_pdf_ws_or_delim(stream[i - 1]))
            && stream.get(i + 2).is_some_and(|&b| is_pdf_whitespace(b))
        {
            i += 3;
            while i + 2 <= stream.len() {
                if &stream[i..i + 2] == b"EI"
                    && is_pdf_whitespace(stream[i - 1])
                    && stream.get(i + 2).is_none_or(|&b| is_pdf_ws_or_delim(b))
                {
                    return i + 2;
                }
                i += 1;
            }
            return stream.len();
        }
        i += 1;
    }
    stream.len()
}

fn count_pdf_literal_chars(stream: &[u8], start: usize, raw: &mut Vec<u8>) -> (usize, usize) {
    let mut i = start.saturating_add(1);
    let mut depth = 1usize;
    raw.clear();
    while i < stream.len() && depth > 0 {
        match stream[i] {
            b'\\' if i + 1 < stream.len() => {
                i += 1;
                match stream[i] {
                    b'n' => raw.push(b'\n'),
                    b'r' => raw.push(b'\r'),
                    b't' => raw.push(b'\t'),
                    b'b' | b'f' => {}
                    b'\n' => {}
                    b'\r' => {
                        if stream.get(i + 1) == Some(&b'\n') {
                            i += 1;
                        }
                    }
                    b'0'..=b'7' => {
                        let mut oct = (stream[i] - b'0') as u16;
                        for _ in 0..2 {
                            if stream.get(i + 1).is_some_and(|b| (b'0'..=b'7').contains(b)) {
                                i += 1;
                                oct = (oct << 3) | ((stream[i] - b'0') as u16);
                            } else {
                                break;
                            }
                        }
                        raw.push((oct & 0xFF) as u8);
                    }
                    other => raw.push(other),
                }
            }
            b'(' => {
                depth += 1;
                raw.push(b'(');
            }
            b')' => {
                depth -= 1;
                if depth > 0 {
                    raw.push(b')');
                }
            }
            other => raw.push(other),
        }
        i += 1;
    }
    (count_decoded_pdf_text_bytes(raw), i)
}

fn count_pdf_hex_chars(stream: &[u8], start: usize, raw: &mut Vec<u8>) -> (usize, usize) {
    let mut i = start.saturating_add(1);
    raw.clear();
    let mut hi: Option<u8> = None;
    while i < stream.len() && stream[i] != b'>' {
        if let Some(n) = hex_nibble(stream[i]) {
            if let Some(h) = hi.take() {
                raw.push((h << 4) | n);
            } else {
                hi = Some(n);
            }
        }
        i += 1;
    }
    if let Some(h) = hi {
        raw.push(h << 4);
    }
    if i < stream.len() {
        i += 1;
    }
    (count_decoded_pdf_text_bytes(raw), i)
}

fn count_decoded_pdf_text_bytes(raw: &[u8]) -> usize {
    if raw.starts_with(&[0xFE, 0xFF]) && raw.len() >= 4 {
        return raw[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .filter(|&&c| {
                let u = u16::from_be_bytes(c);
                u > 0x20
            })
            .count();
    }
    // Heuristic for 2-byte Identity-H CID glyph IDs like <0028 0041 004C>:
    if raw.len() >= 2 && raw.len().is_multiple_of(2) {
        let pairs = raw.as_chunks::<2>().0;
        let zero_hi = pairs.iter().filter(|c| c[0] == 0x00).count();
        if zero_hi * 2 >= pairs.len() {
            return pairs
                .iter()
                .filter(|&&c| u16::from_be_bytes(c) > 0x0003 && c != [0x00, 0x20])
                .count();
        }
    }
    raw.iter().filter(|&&b| b > 0x20).count()
}

fn count_pdf_array_text_chars(
    stream: &[u8],
    start: usize,
    scratch: &mut Vec<u8>,
) -> (usize, usize) {
    let mut i = start.saturating_add(1);
    let mut total = 0usize;
    let mut depth = 1usize;
    while i < stream.len() && depth > 0 {
        match stream[i] {
            b'%' => {
                while i < stream.len() && stream[i] != b'\n' && stream[i] != b'\r' {
                    i += 1;
                }
            }
            b'(' => {
                let (c, next) = count_pdf_literal_chars(stream, i, scratch);
                total = total.saturating_add(c);
                i = next;
            }
            b'<' if stream.get(i + 1) != Some(&b'<') => {
                let (c, next) = count_pdf_hex_chars(stream, i, scratch);
                total = total.saturating_add(c);
                i = next;
            }
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                depth -= 1;
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    (total, i)
}

fn parse_pdf_matrix(dict: &str, key: &str, src: &mut impl PdfObjectSource) -> Option<Matrix> {
    let raw = pdf_dict_get(dict, key)?;
    let resolved = resolve_pdf_value_cow(raw, src);
    let inner = resolved.strip_prefix('[')?.strip_suffix(']')?;
    let mut nums = [0.0_f64; 6];
    let mut count = 0usize;
    for t in inner.split_whitespace() {
        if let Ok(v) = t.parse::<f64>()
            && v.is_finite()
        {
            nums[count] = v;
            count += 1;
            if count == 6 {
                return Some(Matrix {
                    a: nums[0],
                    b: nums[1],
                    c: nums[2],
                    d: nums[3],
                    e: nums[4],
                    f: nums[5],
                });
            }
        }
    }
    None
}

fn build_drawn_image(
    xobj: &PdfParsedObject,
    ctm: Matrix,
    ctx: &mut ContentExecCtx<'_, '_, '_>,
) -> Option<DrawnImage> {
    if !ctm.is_finite() {
        return None;
    }
    let dict = &xobj.dict;
    let mut width_raw: Option<&str> = None;
    let mut height_raw: Option<&str> = None;
    let mut image_mask_raw: Option<&str> = None;
    let mut filter_raw: Option<&str> = None;
    let mut decode_parms_raw: Option<&str> = None;
    let mut bpc_raw: Option<&str> = None;
    let mut color_space_raw: Option<&str> = None;
    let mut smask_raw: Option<&str> = None;
    let mut mask_raw: Option<&str> = None;
    let mut decode_raw: Option<&str> = None;

    for (k, v) in PdfDictIter::new(dict) {
        match k {
            "/Width" => width_raw = Some(v),
            "/Height" => height_raw = Some(v),
            "/ImageMask" => image_mask_raw = Some(v),
            "/Filter" => filter_raw = Some(v),
            "/DecodeParms" => decode_parms_raw = Some(v),
            "/BitsPerComponent" => bpc_raw = Some(v),
            "/ColorSpace" => color_space_raw = Some(v),
            "/SMask" => smask_raw = Some(v),
            "/Mask" => mask_raw = Some(v),
            "/Decode" => decode_raw = Some(v),
            _ => {}
        }
    }

    let width = width_raw
        .and_then(|r| resolve_pdf_int_from_raw(r, ctx.src))
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let height = height_raw
        .and_then(|r| resolve_pdf_int_from_raw(r, ctx.src))
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let is_image_mask = image_mask_raw
        .map(|v| resolve_pdf_value_cow(v, ctx.src) == "true")
        .unwrap_or(false);
    let filters = parse_filters_from_parts(filter_raw, decode_parms_raw, ctx.src);
    let is_one_bit_filter = filters.iter().any(|f| f.kind == PdfFilterKind::OneBitCodec);
    let bpc = bpc_raw
        .and_then(|r| resolve_pdf_int_from_raw(r, ctx.src))
        .and_then(|v| u8::try_from(v).ok())
        .unwrap_or(if is_image_mask || is_one_bit_filter {
            1
        } else {
            8
        });
    let color_space =
        parse_image_color_space_from_raw(color_space_raw, is_image_mask, &filters, ctx.src);
    let has_smask = smask_raw.is_some_and(|v| v != "null");
    let has_mask = mask_raw.is_some_and(|v| v != "null");
    let has_custom_decode = has_non_default_decode_from_raw(decode_raw, &color_space, bpc, ctx.src);

    let p0 = ctm.apply(0.0, 0.0);
    let p1 = ctm.apply(1.0, 0.0);
    let p2 = ctm.apply(0.0, 1.0);
    let p3 = ctm.apply(1.0, 1.0);
    let unclipped_rect = PdfRect {
        x0: p0.0.min(p1.0).min(p2.0).min(p3.0),
        y0: p0.1.min(p1.1).min(p2.1).min(p3.1),
        x1: p0.0.max(p1.0).max(p2.0).max(p3.0),
        y1: p0.1.max(p1.1).max(p2.1).max(p3.1),
    };
    let clipped_rect = unclipped_rect.clip_to(ctx.page_box);
    let page_area = ctx.page_box.area();
    let effective_area = clipped_rect.area().min(ctm.det_abs());
    let coverage = if page_area > 1.0 {
        (effective_area / page_area).clamp(0.0, 1.0)
    } else {
        0.0
    };

    Some(DrawnImage {
        width,
        height,
        bpc,
        color_space,
        filters,
        has_smask,
        has_mask,
        is_image_mask,
        has_custom_decode,
        stream_range: xobj.stream_range,
        unclipped_rect,
        clipped_rect,
        coverage,
        axis_orient: ctm.axis_orientation(),
    })
}

fn resolve_pdf_int_from_raw(raw: &str, src: &mut impl PdfObjectSource) -> Option<i64> {
    let resolved = resolve_pdf_value_cow(raw, src);
    resolved.trim().parse::<i64>().ok()
}

fn parse_image_color_space_from_raw(
    raw_opt: Option<&str>,
    is_image_mask: bool,
    filters: &[PdfFilterSpec],
    src: &mut impl PdfObjectSource,
) -> PdfColorSpace {
    if is_image_mask {
        return PdfColorSpace::DeviceGray;
    }
    let Some(raw) = raw_opt else {
        if filters
            .last()
            .is_some_and(|f| f.kind == PdfFilterKind::DctDecode)
        {
            return PdfColorSpace::DeviceRgb;
        }
        return PdfColorSpace::Other { is_color: false };
    };
    let resolved = resolve_pdf_value_cow(raw, src);
    let trimmed = resolved.trim();
    match trimmed {
        "/DeviceGray" | "/G" => PdfColorSpace::DeviceGray,
        "/DeviceRGB" | "/RGB" => PdfColorSpace::DeviceRgb,
        "/DeviceCMYK" | "/CMYK" => PdfColorSpace::DeviceCmyk,
        _ if trimmed.starts_with('[') => parse_color_space_array(trimmed, src),
        _ => PdfColorSpace::Other { is_color: false },
    }
}

fn parse_color_space_array(arr_str: &str, src: &mut impl PdfObjectSource) -> PdfColorSpace {
    let elems = split_pdf_array_elements(arr_str);
    let Some(first) = elems.first().copied() else {
        return PdfColorSpace::Other { is_color: false };
    };
    match first {
        "/DeviceGray" | "/G" => PdfColorSpace::DeviceGray,
        "/DeviceRGB" | "/RGB" => PdfColorSpace::DeviceRgb,
        "/DeviceCMYK" | "/CMYK" => PdfColorSpace::DeviceCmyk,
        "/CalGray" => PdfColorSpace::Other { is_color: false },
        "/CalRGB" | "/Lab" | "/DeviceN" | "/Separation" => PdfColorSpace::Other { is_color: true },
        "/ICCBased" => {
            let is_color = elems
                .get(1)
                .and_then(|s| parse_exact_indirect_ref(s))
                .and_then(|num| src.get_object(num))
                .and_then(|obj| extract_pdf_int(&obj.dict, "/N"))
                .map(|n| n >= 3)
                .unwrap_or(true);
            PdfColorSpace::Other { is_color }
        }
        "/Indexed" | "/I" => {
            if elems.len() < 4 {
                return PdfColorSpace::Other { is_color: false };
            }
            let base_resolved = resolve_pdf_value_cow(elems[1], src);
            let base_trimmed = base_resolved.trim();
            let base = match base_trimmed {
                "/DeviceGray" | "/G" => BaseColorSpace::Gray,
                "/DeviceRGB" | "/RGB" => BaseColorSpace::Rgb,
                "/DeviceCMYK" | "/CMYK" => BaseColorSpace::Cmyk,
                _ => {
                    let is_color = if base_trimmed.starts_with('[') {
                        parse_color_space_array(base_trimmed, src).is_color()
                    } else {
                        false
                    };
                    return PdfColorSpace::Other { is_color };
                }
            };
            let Some(hival) = resolve_pdf_value_cow(elems[2], src)
                .trim()
                .parse::<u8>()
                .ok()
            else {
                return PdfColorSpace::Other {
                    is_color: base != BaseColorSpace::Gray,
                };
            };
            let lookup_raw = elems[3].trim();
            let lookup = if let Some(obj_num) = parse_exact_indirect_ref(lookup_raw) {
                if let Some(obj) = src.get_object(obj_num) {
                    if let Some(range) = obj.stream_range {
                        IndexedPaletteSource::Stream {
                            range,
                            filters: parse_filters_for_dict(&obj.dict, src),
                        }
                    } else if let Some(bytes) = parse_pdf_raw_string_bytes(&obj.dict) {
                        IndexedPaletteSource::Inline(bytes)
                    } else {
                        return PdfColorSpace::Other {
                            is_color: base != BaseColorSpace::Gray,
                        };
                    }
                } else {
                    return PdfColorSpace::Other {
                        is_color: base != BaseColorSpace::Gray,
                    };
                }
            } else if let Some(bytes) = parse_pdf_raw_string_bytes(lookup_raw) {
                IndexedPaletteSource::Inline(bytes)
            } else {
                return PdfColorSpace::Other {
                    is_color: base != BaseColorSpace::Gray,
                };
            };
            PdfColorSpace::Indexed {
                base,
                hival,
                lookup,
            }
        }
        _ => PdfColorSpace::Other { is_color: false },
    }
}

fn has_non_default_decode_from_raw(
    raw_opt: Option<&str>,
    cs: &PdfColorSpace,
    bpc: u8,
    src: &mut impl PdfObjectSource,
) -> bool {
    let Some(raw) = raw_opt else {
        return false;
    };
    let resolved = resolve_pdf_value_cow(raw, src);
    let Some(inner) = resolved.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return true;
    };
    let (expected_buf, expected_len): ([f64; 8], usize) = match cs {
        PdfColorSpace::DeviceGray => ([0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], 2),
        PdfColorSpace::DeviceRgb => ([0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0], 6),
        PdfColorSpace::DeviceCmyk => ([0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0], 8),
        PdfColorSpace::Indexed { .. } => {
            let max_idx = if bpc >= 8 {
                255.0
            } else {
                ((1u32 << bpc) - 1) as f64
            };
            ([0.0, max_idx, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], 2)
        }
        PdfColorSpace::Other { .. } => return true,
    };
    let expected = &expected_buf[..expected_len];
    let mut count = 0usize;
    for t in inner.split_whitespace() {
        if let Ok(v) = t.parse::<f64>() {
            if count >= expected.len() || (v - expected[count]).abs() > 1e-4 {
                return true;
            }
            count += 1;
        }
    }
    count != expected.len()
}

fn parse_filters_for_dict(dict: &str, src: &mut impl PdfObjectSource) -> Vec<PdfFilterSpec> {
    let mut filter_raw: Option<&str> = None;
    let mut parms_raw: Option<&str> = None;
    for (k, v) in PdfDictIter::new(dict) {
        match k {
            "/Filter" => filter_raw = Some(v),
            "/DecodeParms" => parms_raw = Some(v),
            _ => {}
        }
    }
    parse_filters_from_parts(filter_raw, parms_raw, src)
}

fn parse_filters_from_parts(
    filter_raw_opt: Option<&str>,
    parms_raw_opt: Option<&str>,
    src: &mut impl PdfObjectSource,
) -> Vec<PdfFilterSpec> {
    let Some(filter_raw) = filter_raw_opt else {
        return Vec::new();
    };
    let filter_resolved = resolve_pdf_value_cow(filter_raw, src);
    let filter_trimmed = filter_resolved.trim();
    let filter_names: Vec<&str> = if filter_trimmed.starts_with('[') {
        split_pdf_array_elements(filter_trimmed)
    } else {
        vec![filter_trimmed]
    };

    let parms_list: Vec<Option<String>> = if let Some(parms_raw) = parms_raw_opt {
        let parms_resolved = resolve_pdf_value_cow(parms_raw, src);
        let parms_trimmed = parms_resolved.trim();
        if parms_trimmed.starts_with('[') {
            split_pdf_array_elements(parms_trimmed)
                .into_iter()
                .map(|elem| {
                    let r = resolve_pdf_value_cow(elem, src);
                    let rt = r.trim();
                    (rt != "null" && rt.starts_with("<<")).then(|| rt.to_owned())
                })
                .collect()
        } else if parms_trimmed != "null" && parms_trimmed.starts_with("<<") {
            vec![Some(parms_trimmed.to_owned())]
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    filter_names
        .into_iter()
        .enumerate()
        .map(|(idx, name)| {
            let kind = match name {
                "/FlateDecode" | "/Fl" => PdfFilterKind::FlateDecode,
                "/DCTDecode" | "/DCT" => PdfFilterKind::DctDecode,
                "/ASCIIHexDecode" | "/AHx" => PdfFilterKind::AsciiHexDecode,
                "/ASCII85Decode" | "/A85" => PdfFilterKind::Ascii85Decode,
                "/RunLengthDecode" | "/RL" => PdfFilterKind::RunLengthDecode,
                "/CCITTFaxDecode" | "/CCF" | "/JBIG2Decode" => PdfFilterKind::OneBitCodec,
                _ => PdfFilterKind::Unsupported,
            };
            let mut predictor = 1i64;
            let mut colors: Option<usize> = None;
            let mut bpc: Option<usize> = None;
            let mut columns: Option<usize> = None;
            if let Some(pdict) = parms_list.get(idx).and_then(|o| o.as_deref()) {
                let mut pred_raw: Option<&str> = None;
                let mut colors_raw: Option<&str> = None;
                let mut bpc_raw: Option<&str> = None;
                let mut cols_raw: Option<&str> = None;
                for (k, v) in PdfDictIter::new(pdict) {
                    match k {
                        "/Predictor" => pred_raw = Some(v),
                        "/Colors" => colors_raw = Some(v),
                        "/BitsPerComponent" => bpc_raw = Some(v),
                        "/Columns" => cols_raw = Some(v),
                        _ => {}
                    }
                }
                if let Some(r) = pred_raw
                    && let Some(v) = resolve_pdf_int_from_raw(r, src)
                {
                    predictor = v;
                }
                colors = colors_raw
                    .and_then(|r| resolve_pdf_int_from_raw(r, src))
                    .and_then(|v| usize::try_from(v).ok());
                bpc = bpc_raw
                    .and_then(|r| resolve_pdf_int_from_raw(r, src))
                    .and_then(|v| usize::try_from(v).ok());
                columns = cols_raw
                    .and_then(|r| resolve_pdf_int_from_raw(r, src))
                    .and_then(|v| usize::try_from(v).ok());
            }
            PdfFilterSpec {
                kind,
                predictor,
                colors,
                bpc,
                columns,
            }
        })
        .collect()
}

fn split_pdf_array_elements(arr_str: &str) -> Vec<&str> {
    let trimmed = arr_str.trim();
    let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return Vec::new();
    };
    let bytes = inner.as_bytes();
    let mut elems = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && is_pdf_whitespace(bytes[i]) {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'%' {
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        let start = i;
        let end = match bytes[i] {
            b'<' if bytes.get(i + 1) == Some(&b'<') => {
                scan_pdf_dict_end(bytes, i).unwrap_or(bytes.len())
            }
            b'<' => {
                let mut k = i + 1;
                while k < bytes.len() && bytes[k] != b'>' {
                    k += 1;
                }
                if k < bytes.len() { k + 1 } else { k }
            }
            b'(' => {
                let mut k = i + 1;
                let mut depth = 1usize;
                while k < bytes.len() && depth > 0 {
                    match bytes[k] {
                        b'\\' => {
                            k = k.saturating_add(2).min(bytes.len());
                            continue;
                        }
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    k += 1;
                }
                k
            }
            b'[' => {
                let mut k = i + 1;
                let mut depth = 1usize;
                while k < bytes.len() && depth > 0 {
                    match bytes[k] {
                        b'[' => depth += 1,
                        b']' => depth -= 1,
                        _ => {}
                    }
                    k += 1;
                }
                k
            }
            b'/' => {
                let mut k = i + 1;
                while k < bytes.len() && !is_pdf_ws_or_delim(bytes[k]) {
                    k += 1;
                }
                k
            }
            _ => {
                let mut k = i;
                while k < bytes.len() && !is_pdf_ws_or_delim(bytes[k]) {
                    k += 1;
                }
                // Check for indirect ref `N G R`
                if k > i && bytes[i..k].iter().all(|b| b.is_ascii_digit()) {
                    let mut g = k;
                    while g < bytes.len() && is_pdf_whitespace(bytes[g]) {
                        g += 1;
                    }
                    let g_start = g;
                    while g < bytes.len() && bytes[g].is_ascii_digit() {
                        g += 1;
                    }
                    if g > g_start && bytes.get(g).is_some_and(|&b| is_pdf_ws_or_delim(b)) {
                        let mut r = g;
                        while r < bytes.len() && is_pdf_whitespace(bytes[r]) {
                            r += 1;
                        }
                        if bytes.get(r) == Some(&b'R')
                            && bytes.get(r + 1).is_none_or(|&b| is_pdf_ws_or_delim(b))
                        {
                            k = r + 1;
                        }
                    }
                }
                k.max(i + 1)
            }
        };
        if let Some(tok) = inner.get(start..end) {
            elems.push(tok.trim());
        }
        i = if end > start { end } else { start + 1 };
    }
    elems
}

fn parse_pdf_raw_string_bytes(val: &str) -> Option<Vec<u8>> {
    let trimmed = val.trim();
    if let Some(rest) = trimmed.strip_prefix('(') {
        let bytes = rest.as_bytes();
        let mut out = Vec::new();
        let mut i = 0usize;
        let mut depth = 1usize;
        while i < bytes.len() && depth > 0 {
            match bytes[i] {
                b'\\' if i + 1 < bytes.len() => {
                    i += 1;
                    match bytes[i] {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'\n' => {}
                        b'\r' => {
                            if bytes.get(i + 1) == Some(&b'\n') {
                                i += 1;
                            }
                        }
                        b'0'..=b'7' => {
                            let mut oct = (bytes[i] - b'0') as u16;
                            for _ in 0..2 {
                                if bytes.get(i + 1).is_some_and(|b| (b'0'..=b'7').contains(b)) {
                                    i += 1;
                                    oct = (oct << 3) | ((bytes[i] - b'0') as u16);
                                } else {
                                    break;
                                }
                            }
                            out.push((oct & 0xFF) as u8);
                        }
                        other => out.push(other),
                    }
                }
                b'(' => {
                    depth += 1;
                    out.push(b'(');
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    out.push(b')');
                }
                other => out.push(other),
            }
            i += 1;
        }
        Some(out)
    } else if let Some(rest) = trimmed.strip_prefix('<')
        && !rest.starts_with('<')
    {
        let end = rest.find('>')?;
        let hex_bytes = &rest.as_bytes()[..end];
        let mut out = Vec::with_capacity(hex_bytes.len().div_ceil(2));
        let mut hi: Option<u8> = None;
        for &b in hex_bytes {
            if let Some(n) = hex_nibble(b) {
                if let Some(h) = hi.take() {
                    out.push((h << 4) | n);
                } else {
                    hi = Some(n);
                }
            }
        }
        if let Some(h) = hi {
            out.push(h << 4);
        }
        Some(out)
    } else {
        None
    }
}

/// Exact union area of axis-aligned rectangles via X-coordinate sweep (zero-alloc fast path for 1 rect).
fn union_rect_area(rects: &[PdfRect]) -> f64 {
    if rects.is_empty() {
        return 0.0;
    }
    if rects.len() == 1 {
        return rects[0].area();
    }
    let slice = &rects[..rects.len().min(MAX_UNION_RECTS)];
    let mut xs: Vec<f64> = Vec::with_capacity(slice.len() * 2);
    for r in slice {
        if r.width() > 0.0 && r.height() > 0.0 {
            xs.push(r.x0);
            xs.push(r.x1);
        }
    }
    if xs.len() < 2 {
        return 0.0;
    }
    xs.sort_by(|a, b| a.total_cmp(b));
    let mut dedup_xs: Vec<f64> = Vec::with_capacity(xs.len());
    for x in xs {
        if dedup_xs.last().is_none_or(|&prev| (x - prev) > 1e-6) {
            dedup_xs.push(x);
        }
    }

    let mut total_area = 0.0_f64;
    let mut ys: Vec<(f64, f64)> = Vec::new();
    for pair in dedup_xs.windows(2) {
        let x_lo = pair[0];
        let x_hi = pair[1];
        let dx = x_hi - x_lo;
        if dx <= 1e-6 {
            continue;
        }
        let x_mid = 0.5 * (x_lo + x_hi);
        ys.clear();
        for r in slice {
            if r.x0 <= x_mid && r.x1 >= x_mid && r.y1 > r.y0 {
                ys.push((r.y0, r.y1));
            }
        }
        if ys.is_empty() {
            continue;
        }
        ys.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut cur_y0 = ys[0].0;
        let mut cur_y1 = ys[0].1;
        let mut covered_y = 0.0_f64;
        for &(y0, y1) in &ys[1..] {
            if y0 <= cur_y1 {
                cur_y1 = cur_y1.max(y1);
            } else {
                covered_y += cur_y1 - cur_y0;
                cur_y0 = y0;
                cur_y1 = y1;
            }
        }
        covered_y += cur_y1 - cur_y0;
        total_area += dx * covered_y;
    }
    total_area
}

fn median_usize(values: &mut [usize]) -> usize {
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    let mid = values.len() / 2;
    if values.len().is_multiple_of(2) {
        (values[mid - 1] + values[mid]) / 2
    } else {
        values[mid]
    }
}

fn detect_comic_hint_from_source(src: &mut impl PdfObjectSource, path_hint: Option<&Path>) -> bool {
    let mut haystack = String::new();
    if let Some(p) = path_hint
        && let Some(name) = p.file_stem().and_then(|s| s.to_str())
    {
        haystack.push_str(&name.to_ascii_lowercase());
        haystack.push(' ');
    }
    if let Some(info_num) = src.info_obj()
        && let Some(info_obj) = src.get_object(info_num)
    {
        for key in ["/Title", "/Subject", "/Creator", "/Producer", "/Keywords"] {
            if let Some(val) = extract_pdf_string_field_from_source(&info_obj.dict, key, src) {
                haystack.push_str(&val.to_ascii_lowercase());
                haystack.push(' ');
            }
        }
    }
    if haystack.is_empty() {
        return false;
    }

    // Unambiguous substring hints
    for kw in ["comic", "manga", "omnibus", "graphic novel", "humble"] {
        if haystack.contains(kw) {
            return true;
        }
    }
    // Issue number marker `#0`, `#1`, ..., `#9`
    if haystack
        .as_bytes()
        .windows(2)
        .any(|w| w[0] == b'#' && w[1].is_ascii_digit())
    {
        return true;
    }
    // Boundary-checked short tokens to avoid false positives like "evolution" / "tissue" / "httpbin"
    contains_bounded_token(&haystack, "vol", true)
        || contains_bounded_token(&haystack, "issue", false)
        || contains_bounded_token(&haystack, "tpb", false)
        || contains_bounded_prefix(&haystack, "ch.")
}

fn contains_bounded_token(haystack: &str, token: &str, allow_trailing_digit: bool) -> bool {
    let hb = haystack.as_bytes();
    let tb = token.as_bytes();
    if tb.is_empty() || tb.len() > hb.len() {
        return false;
    }
    let mut pos = 0usize;
    while pos + tb.len() <= hb.len() {
        if let Some(rel) = haystack[pos..].find(token) {
            let start = pos + rel;
            let end = start + tb.len();
            let left_ok = start == 0 || !hb[start - 1].is_ascii_alphabetic();
            let right_ok = end == hb.len()
                || !hb[end].is_ascii_alphanumeric()
                || (allow_trailing_digit && hb[end].is_ascii_digit());
            if left_ok && right_ok {
                return true;
            }
            pos = start + 1;
        } else {
            break;
        }
    }
    false
}

fn contains_bounded_prefix(haystack: &str, prefix: &str) -> bool {
    let hb = haystack.as_bytes();
    let mut pos = 0usize;
    while let Some(rel) = haystack[pos..].find(prefix) {
        let start = pos + rel;
        if start == 0 || !hb[start - 1].is_ascii_alphabetic() {
            return true;
        }
        pos = start + 1;
    }
    false
}

// ============================================================================
// Stream Filter Decoders (Flate + Predictors, ASCIIHex, ASCII85, RunLength)
// ============================================================================

fn read_stream_bytes(
    source: &mut StreamSource<'_>,
    range: (u64, u64),
    max_bytes: usize,
) -> Result<Vec<u8>> {
    let size = usize::try_from(range.1).context("PDF stream size overflow")?;
    if size > max_bytes {
        bail!("PDF stream exceeds safety limit ({max_bytes} bytes)");
    }
    match source {
        StreamSource::Slice(data) => slice_pdf_stream_range(data, range.0, range.1)
            .map(|s| s.to_vec())
            .context("PDF stream range out of bounds"),
        StreamSource::File(file) => {
            file.seek(SeekFrom::Start(range.0))?;
            let mut buf = vec![0u8; size];
            file.read_exact(&mut buf)?;
            Ok(buf)
        }
    }
}

struct ImagePredictorHint {
    width: usize,
    height: usize,
    colors: usize,
    bpc: usize,
}

fn decode_stream_with_filters(
    source: &mut StreamSource<'_>,
    range: (u64, u64),
    filters: &[PdfFilterSpec],
    img_hint: Option<ImagePredictorHint>,
    max_out_bytes: usize,
) -> Result<Vec<u8>> {
    let buf = read_stream_bytes(source, range, MAX_IMAGE_STREAM_BYTES)?;
    apply_filters_to_buffer(buf, filters, img_hint, max_out_bytes)
}

fn apply_filters_to_buffer(
    mut buf: Vec<u8>,
    filters: &[PdfFilterSpec],
    img_hint: Option<ImagePredictorHint>,
    max_out_bytes: usize,
) -> Result<Vec<u8>> {
    for spec in filters {
        buf = match spec.kind {
            PdfFilterKind::FlateDecode => {
                let mut inflated = decode_flate_bytes(&buf, max_out_bytes)
                    .context("Failed to inflate PDF /FlateDecode stream")?;
                if spec.predictor > 1 {
                    let mut colors = spec.colors.unwrap_or(1);
                    let mut bpc = spec.bpc.unwrap_or(8);
                    let mut columns = spec.columns.unwrap_or(1);
                    if spec.columns.is_none()
                        && let Some(ref hint) = img_hint
                        && hint.width > 0
                        && hint.height > 0
                    {
                        let img_row_bytes = hint
                            .width
                            .saturating_mul(hint.colors)
                            .saturating_mul(hint.bpc)
                            .div_ceil(8);
                        let expected_png =
                            img_row_bytes.saturating_add(1).saturating_mul(hint.height);
                        let expected_tiff = img_row_bytes.saturating_mul(hint.height);
                        if ((10..=15).contains(&spec.predictor) && inflated.len() == expected_png)
                            || (spec.predictor == 2 && inflated.len() == expected_tiff)
                        {
                            columns = hint.width;
                            colors = spec.colors.unwrap_or(hint.colors);
                            bpc = spec.bpc.unwrap_or(hint.bpc);
                        }
                    }
                    let pred_u32 =
                        u32::try_from(spec.predictor).context("Invalid negative PDF predictor")?;
                    apply_pdf_predictor_in_place(&mut inflated, pred_u32, columns, colors, bpc)
                        .context("Failed to reverse PDF /DecodeParms predictor")?;
                    if inflated.len() > max_out_bytes {
                        bail!("PDF predictor output exceeds safety limit ({max_out_bytes} bytes)");
                    }
                }
                inflated
            }
            PdfFilterKind::AsciiHexDecode => decode_ascii_hex(&buf, max_out_bytes)?,
            PdfFilterKind::Ascii85Decode => decode_ascii85(&buf, max_out_bytes)?,
            PdfFilterKind::RunLengthDecode => decode_run_length(&buf, max_out_bytes)?,
            PdfFilterKind::DctDecode | PdfFilterKind::OneBitCodec | PdfFilterKind::Unsupported => {
                bail!("Unsupported non-transport PDF stream filter");
            }
        };
    }
    Ok(buf)
}

fn decode_ascii_hex(input: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() / 2).min(max_bytes));
    let mut hi: Option<u8> = None;
    for &b in input {
        if b == b'>' {
            break;
        }
        if let Some(n) = hex_nibble(b) {
            if let Some(h) = hi.take() {
                if out.len() >= max_bytes {
                    bail!("ASCIIHexDecode stream exceeds limit");
                }
                out.push((h << 4) | n);
            } else {
                hi = Some(n);
            }
        }
    }
    if let Some(h) = hi {
        if out.len() >= max_bytes {
            bail!("ASCIIHexDecode stream exceeds limit");
        }
        out.push(h << 4);
    }
    Ok(out)
}

fn decode_ascii85(input: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() * 4 / 5).min(max_bytes));
    let mut group = [0u8; 5];
    let mut count = 0usize;
    let mut i = 0usize;
    while i < input.len() {
        let b = input[i];
        if is_pdf_whitespace(b) {
            i += 1;
            continue;
        }
        if b == b'~' && input.get(i + 1) == Some(&b'>') {
            break;
        }
        if b == b'z' && count == 0 {
            if out.len().saturating_add(4) > max_bytes {
                bail!("ASCII85Decode stream exceeds limit");
            }
            out.extend_from_slice(&[0, 0, 0, 0]);
            i += 1;
            continue;
        }
        if (b'!'..=b'u').contains(&b) {
            group[count] = b - b'!';
            count += 1;
            if count == 5 {
                let mut val = 0u64;
                for &d in &group {
                    val = val * 85 + u64::from(d);
                }
                let word = u32::try_from(val).context("ASCII85Decode overflow")?;
                if out.len().saturating_add(4) > max_bytes {
                    bail!("ASCII85Decode stream exceeds limit");
                }
                out.extend_from_slice(&word.to_be_bytes());
                count = 0;
            }
        }
        i += 1;
    }
    if count >= 2 {
        for slot in &mut group[count..5] {
            *slot = 84;
        }
        let mut val = 0u64;
        for &d in &group {
            val = val * 85 + u64::from(d);
        }
        let word = u32::try_from(val).context("ASCII85Decode tail overflow")?;
        let bytes = word.to_be_bytes();
        let take = count - 1;
        if out.len().saturating_add(take) > max_bytes {
            bail!("ASCII85Decode stream exceeds limit");
        }
        out.extend_from_slice(&bytes[..take]);
    }
    Ok(out)
}

fn decode_run_length(input: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < input.len() {
        let ctrl = input[i];
        i += 1;
        if ctrl == 128 {
            break;
        }
        if ctrl <= 127 {
            let count = (ctrl as usize) + 1;
            let avail = input.len().saturating_sub(i);
            let take = count.min(avail);
            if out.len().saturating_add(take) > max_bytes {
                bail!("RunLengthDecode stream exceeds limit");
            }
            out.extend_from_slice(&input[i..i + take]);
            i += take;
        } else {
            let repeat = 257usize - (ctrl as usize);
            let Some(&val) = input.get(i) else {
                break;
            };
            i += 1;
            if out.len().saturating_add(repeat) > max_bytes {
                bail!("RunLengthDecode stream exceeds limit");
            }
            out.resize(out.len() + repeat, val);
        }
    }
    Ok(out)
}

// ============================================================================
// Tier 1: Fast Lossless & Pure-Rust Raster Page Extraction
// ============================================================================

fn try_extract_page_tier1_output(
    page: &IndexedComicPage,
    source: &mut StreamSource<'_>,
) -> Option<PdfPageOutput> {
    if page.visible_text_chars > 0 || page.vector_paint_ops > 0 || page.has_inline_image {
        return None;
    }

    // Path A: Single full-page image (lossless JPEG passthrough or pure-Rust Flate/raw decode).
    if page.drawn_images.len() == 1 {
        let img = &page.drawn_images[0];
        if img.coverage >= 0.90 && img.is_pure_rust_decodable() {
            return extract_single_image_tier1_output(img, page.rotation, source);
        }
        return None;
    }

    // Path B: Multi-strip tiled raster page (2..=64 axis-aligned strips covering >= 85%).
    if (2..=64).contains(&page.drawn_images.len())
        && page.total_image_coverage >= 0.85
        && page
            .drawn_images
            .iter()
            .all(DrawnImage::is_pure_rust_decodable)
    {
        return stitch_multi_strip_page_tier1_output(page, source).map(PdfPageOutput::Rgb);
    }

    None
}

fn try_extract_largest_image_best_effort_output(
    page: &IndexedComicPage,
    source: &mut StreamSource<'_>,
) -> Option<PdfPageOutput> {
    let best = page
        .drawn_images
        .iter()
        .filter(|img| img.is_pure_rust_decodable())
        .max_by(|a, b| a.coverage.total_cmp(&b.coverage))?;
    extract_single_image_tier1_output(best, page.rotation, source)
}

fn extract_single_image_tier1_output(
    img: &DrawnImage,
    page_rotation: i32,
    source: &mut StreamSource<'_>,
) -> Option<PdfPageOutput> {
    let orient = img.axis_orient?;
    let range = img.stream_range?;
    let page_rot = page_rotation.rem_euclid(360);

    // Lossless /DCTDecode JPEG fast path
    if let Some(last) = img.filters.last()
        && last.kind == PdfFilterKind::DctDecode
    {
        let outer = &img.filters[..img.filters.len() - 1];
        let jpeg_bytes = if outer.is_empty() {
            read_stream_bytes(source, range, MAX_IMAGE_STREAM_BYTES).ok()?
        } else {
            decode_stream_with_filters(source, range, outer, None, MAX_IMAGE_STREAM_BYTES).ok()?
        };
        if !jpeg_bytes.starts_with(&[0xFF, 0xD8]) {
            return None;
        }
        let comps = jpeg_sof_components(&jpeg_bytes)?;
        if !matches!(comps, 1 | 3) {
            // CMYK/YCCK JPEG must fall through to Tier 2.
            return None;
        }
        if orient.is_identity() && page_rot == 0 {
            return Some(PdfPageOutput::RawJpeg(jpeg_bytes));
        }
        let decoded = image::load_from_memory_with_format(&jpeg_bytes, ImageFormat::Jpeg)
            .ok()?
            .to_rgb8();
        let oriented = apply_page_rotation(apply_axis_orientation(decoded, orient), page_rot);
        return Some(PdfPageOutput::Rgb(oriented));
    }

    // Pure-Rust decoded raster image (Flate + PNG/TIFF predictor, raw, RGB/Gray/CMYK/Indexed)
    let rgb = decode_drawn_image_to_rgb(img, source)?;
    let oriented = apply_page_rotation(apply_axis_orientation(rgb, orient), page_rot);
    Some(PdfPageOutput::Rgb(oriented))
}

fn stitch_multi_strip_page_tier1_output(
    page: &IndexedComicPage,
    source: &mut StreamSource<'_>,
) -> Option<RgbImage> {
    let pw = page.page_box.width();
    let ph = page.page_box.height();
    if pw <= 1.0 || ph <= 1.0 {
        return None;
    }

    // Estimate native page resolution (pixels per point) from strips.
    let mut px_per_pt = 0.0_f64;
    for img in &page.drawn_images {
        let orient = img.axis_orient?;
        let sw_pt = img.unclipped_rect.width();
        let sh_pt = img.unclipped_rect.height();
        if sw_pt > 1.0 && sh_pt > 1.0 {
            let (eff_w, eff_h) = if orient.swaps_axes() {
                (img.height as f64, img.width as f64)
            } else {
                (img.width as f64, img.height as f64)
            };
            px_per_pt = px_per_pt.max(eff_w / sw_pt).max(eff_h / sh_pt);
        }
    }
    if px_per_pt <= 0.0 || !px_per_pt.is_finite() {
        return None;
    }

    let raw_w = (pw * px_per_pt).round();
    let raw_h = (ph * px_per_pt).round();
    let clamp_scale = (MAX_CANVAS_DIM as f64 / raw_w.max(1.0))
        .min(MAX_CANVAS_DIM as f64 / raw_h.max(1.0))
        .min(1.0);
    let canvas_w = ((raw_w * clamp_scale).round() as u32).clamp(1, MAX_CANVAS_DIM);
    let canvas_h = ((raw_h * clamp_scale).round() as u32).clamp(1, MAX_CANVAS_DIM);

    let mut canvas = RgbImage::from_pixel(canvas_w, canvas_h, Rgb([255, 255, 255]));
    for img in &page.drawn_images {
        let orient = img.axis_orient?;
        let strip_rgb = apply_axis_orientation(decode_drawn_image_to_rgb(img, source)?, orient);
        let r = img.unclipped_rect;
        let dst_x0 = ((r.x0 - page.page_box.x0) / pw * canvas_w as f64).round() as i64;
        let dst_x1 = ((r.x1 - page.page_box.x0) / pw * canvas_w as f64).round() as i64;
        let dst_y0 = ((page.page_box.y1 - r.y1) / ph * canvas_h as f64).round() as i64;
        let dst_y1 = ((page.page_box.y1 - r.y0) / ph * canvas_h as f64).round() as i64;
        let dst_w = (dst_x1 - dst_x0).max(0) as u32;
        let dst_h = (dst_y1 - dst_y0).max(0) as u32;
        if dst_w == 0 || dst_h == 0 || dst_w > MAX_CANVAS_DIM * 2 || dst_h > MAX_CANVAS_DIM * 2 {
            continue;
        }
        let placed = if strip_rgb.width() == dst_w && strip_rgb.height() == dst_h {
            strip_rgb
        } else {
            imageops::resize(&strip_rgb, dst_w, dst_h, FilterType::CatmullRom)
        };
        blit_rgb_clamped(&mut canvas, &placed, dst_x0, dst_y0);
    }

    Some(apply_page_rotation(canvas, page.rotation))
}

fn blit_rgb_clamped(dst: &mut RgbImage, src: &RgbImage, dst_x0: i64, dst_y0: i64) {
    let dw = dst.width() as i64;
    let dh = dst.height() as i64;
    let sw = src.width() as i64;
    let sh = src.height() as i64;

    let x_start = dst_x0.max(0);
    let y_start = dst_y0.max(0);
    let x_end = (dst_x0 + sw).min(dw);
    let y_end = (dst_y0 + sh).min(dh);
    if x_start >= x_end || y_start >= y_end {
        return;
    }

    let copy_cols = (x_end - x_start) as usize;
    let src_x0 = (x_start - dst_x0) as usize;
    let dst_row_stride = (dst.width() as usize) * 3;
    let src_row_stride = (src.width() as usize) * 3;
    let dst_raw: &mut [u8] = dst.as_mut();
    let src_raw = src.as_raw();

    for y in y_start..y_end {
        let dy = y as usize;
        let sy = (y - dst_y0) as usize;
        let d_off = dy * dst_row_stride + (x_start as usize) * 3;
        let s_off = sy * src_row_stride + src_x0 * 3;
        let bytes = copy_cols * 3;
        dst_raw[d_off..d_off + bytes].copy_from_slice(&src_raw[s_off..s_off + bytes]);
    }
}

fn decode_drawn_image_to_rgb(img: &DrawnImage, source: &mut StreamSource<'_>) -> Option<RgbImage> {
    let range = img.stream_range?;
    if let Some(last) = img.filters.last()
        && last.kind == PdfFilterKind::DctDecode
    {
        let outer = &img.filters[..img.filters.len() - 1];
        let jpeg_bytes = if outer.is_empty() {
            read_stream_bytes(source, range, MAX_IMAGE_STREAM_BYTES).ok()?
        } else {
            decode_stream_with_filters(source, range, outer, None, MAX_IMAGE_STREAM_BYTES).ok()?
        };
        if !jpeg_bytes.starts_with(&[0xFF, 0xD8]) {
            return None;
        }
        let comps = jpeg_sof_components(&jpeg_bytes)?;
        if !matches!(comps, 1 | 3) {
            return None;
        }
        return image::load_from_memory_with_format(&jpeg_bytes, ImageFormat::Jpeg)
            .ok()
            .map(|d| d.to_rgb8());
    }

    let hint = ImagePredictorHint {
        width: img.width as usize,
        height: img.height as usize,
        colors: img.color_space.components().max(1),
        bpc: usize::from(img.bpc),
    };
    let decoded = decode_stream_with_filters(
        source,
        range,
        &img.filters,
        Some(hint),
        MAX_DECODED_IMAGE_BYTES,
    )
    .ok()?;
    unpack_raw_samples_to_rgb(
        decoded,
        img.width,
        img.height,
        img.bpc,
        &img.color_space,
        source,
    )
}

fn unpack_raw_samples_to_rgb(
    mut pixels: Vec<u8>,
    width: u32,
    height: u32,
    bpc: u8,
    cs: &PdfColorSpace,
    source: &mut StreamSource<'_>,
) -> Option<RgbImage> {
    if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        return None;
    }
    let w = width as usize;
    let h = height as usize;
    let comps = cs.components();
    if comps == 0 {
        return None;
    }
    let row_bits = w.checked_mul(comps)?.checked_mul(usize::from(bpc))?;
    let row_bytes = row_bits.div_ceil(8);
    let expected = row_bytes.checked_mul(h)?;
    if pixels.len() < expected {
        return None;
    }

    let out_len = w.checked_mul(h)?.checked_mul(3)?;

    // Zero-copy fast path for tight-stride 8-bpc DeviceRgb (saves 27 MB copy per 4K page).
    if matches!(cs, PdfColorSpace::DeviceRgb) && bpc == 8 && row_bytes == w * 3 {
        pixels.truncate(out_len);
        return RgbImage::from_raw(width, height, pixels);
    }

    let mut out = vec![0u8; out_len];

    match cs {
        PdfColorSpace::DeviceRgb if bpc == 8 => {
            for y in 0..h {
                let s_off = y * row_bytes;
                let d_off = y * w * 3;
                out[d_off..d_off + w * 3].copy_from_slice(&pixels[s_off..s_off + w * 3]);
            }
        }
        PdfColorSpace::DeviceGray if bpc == 8 => {
            for y in 0..h {
                let row = &pixels[y * row_bytes..y * row_bytes + w];
                let d_row = &mut out[y * w * 3..(y + 1) * w * 3];
                for (dst, &g) in d_row.as_chunks_mut::<3>().0.iter_mut().zip(row.iter()) {
                    *dst = [g, g, g];
                }
            }
        }
        PdfColorSpace::DeviceCmyk if bpc == 8 => {
            for y in 0..h {
                let row = &pixels[y * row_bytes..y * row_bytes + w * 4];
                let d_row = &mut out[y * w * 3..(y + 1) * w * 3];
                for (dst, src) in d_row
                    .as_chunks_mut::<3>()
                    .0
                    .iter_mut()
                    .zip(row.as_chunks::<4>().0.iter())
                {
                    *dst = cmyk_to_rgb(src[0], src[1], src[2], src[3]);
                }
            }
        }
        PdfColorSpace::Indexed {
            base,
            hival,
            lookup,
        } => {
            let palette = resolve_indexed_palette(lookup, source)?;
            let stride = match base {
                BaseColorSpace::Gray => 1usize,
                BaseColorSpace::Rgb => 3usize,
                BaseColorSpace::Cmyk => 4usize,
            };
            let max_idx = usize::from(*hival);
            let available = (palette.len() / stride).min(max_idx + 1);
            if available == 0 {
                return None;
            }
            // Pre-expand palette once into a 256-entry RGB lookup table before the pixel loop.
            let mut lut = [[0u8; 3]; 256];
            for (i, slot) in lut.iter_mut().enumerate().take(available) {
                let p_off = i * stride;
                *slot = match base {
                    BaseColorSpace::Gray => {
                        let g = palette[p_off];
                        [g, g, g]
                    }
                    BaseColorSpace::Rgb => [palette[p_off], palette[p_off + 1], palette[p_off + 2]],
                    BaseColorSpace::Cmyk => cmyk_to_rgb(
                        palette[p_off],
                        palette[p_off + 1],
                        palette[p_off + 2],
                        palette[p_off + 3],
                    ),
                };
            }
            let full_palette = available > max_idx;
            if bpc == 8 && full_palette {
                for y in 0..h {
                    let row = &pixels[y * row_bytes..y * row_bytes + w];
                    let d_row = &mut out[y * w * 3..(y + 1) * w * 3];
                    for (dst, &raw_idx) in d_row.as_chunks_mut::<3>().0.iter_mut().zip(row.iter()) {
                        *dst = lut[usize::from(raw_idx).min(max_idx)];
                    }
                }
            } else {
                let bpc_usize = usize::from(bpc);
                for y in 0..h {
                    let row = &pixels[y * row_bytes..(y + 1) * row_bytes];
                    let d_row = &mut out[y * w * 3..(y + 1) * w * 3];
                    for (x, dst) in d_row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                        let idx = (read_sample_bits(row, x, bpc_usize) as usize).min(max_idx);
                        if idx >= available {
                            return None;
                        }
                        *dst = lut[idx];
                    }
                }
            }
        }
        PdfColorSpace::DeviceGray | PdfColorSpace::DeviceRgb | PdfColorSpace::DeviceCmyk => {
            let bpc_usize = usize::from(bpc);
            for y in 0..h {
                let row = &pixels[y * row_bytes..(y + 1) * row_bytes];
                let d_row = &mut out[y * w * 3..(y + 1) * w * 3];
                for (x, dst) in d_row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    *dst = match cs {
                        PdfColorSpace::DeviceGray => {
                            let g = scale_sample_to_u8(read_sample_bits(row, x, bpc_usize), bpc);
                            [g, g, g]
                        }
                        PdfColorSpace::DeviceRgb => {
                            let r =
                                scale_sample_to_u8(read_sample_bits(row, x * 3, bpc_usize), bpc);
                            let g = scale_sample_to_u8(
                                read_sample_bits(row, x * 3 + 1, bpc_usize),
                                bpc,
                            );
                            let b = scale_sample_to_u8(
                                read_sample_bits(row, x * 3 + 2, bpc_usize),
                                bpc,
                            );
                            [r, g, b]
                        }
                        PdfColorSpace::DeviceCmyk => {
                            let c =
                                scale_sample_to_u8(read_sample_bits(row, x * 4, bpc_usize), bpc);
                            let m = scale_sample_to_u8(
                                read_sample_bits(row, x * 4 + 1, bpc_usize),
                                bpc,
                            );
                            let yv = scale_sample_to_u8(
                                read_sample_bits(row, x * 4 + 2, bpc_usize),
                                bpc,
                            );
                            let k = scale_sample_to_u8(
                                read_sample_bits(row, x * 4 + 3, bpc_usize),
                                bpc,
                            );
                            cmyk_to_rgb(c, m, yv, k)
                        }
                        _ => return None,
                    };
                }
            }
        }
        PdfColorSpace::Other { .. } => return None,
    }

    RgbImage::from_raw(width, height, out)
}

fn resolve_indexed_palette<'a>(
    lookup: &'a IndexedPaletteSource,
    source: &mut StreamSource<'_>,
) -> Option<Cow<'a, [u8]>> {
    match lookup {
        IndexedPaletteSource::Inline(bytes) => Some(Cow::Borrowed(bytes.as_slice())),
        IndexedPaletteSource::Stream { range, filters } => {
            decode_stream_with_filters(source, *range, filters, None, MAX_PALETTE_BYTES)
                .ok()
                .map(Cow::Owned)
        }
    }
}

#[inline]
fn read_sample_bits(row: &[u8], sample_idx: usize, bpc: usize) -> u16 {
    match bpc {
        1 => u16::from((row[sample_idx / 8] >> (7 - (sample_idx % 8))) & 1),
        2 => u16::from((row[sample_idx / 4] >> (6 - (sample_idx % 4) * 2)) & 0x03),
        4 => u16::from((row[sample_idx / 2] >> (4 - (sample_idx % 2) * 4)) & 0x0F),
        8 => u16::from(row[sample_idx]),
        16 => u16::from_be_bytes([row[sample_idx * 2], row[sample_idx * 2 + 1]]),
        _ => 0,
    }
}

#[inline]
fn scale_sample_to_u8(val: u16, bpc: u8) -> u8 {
    match bpc {
        1 => {
            if val != 0 {
                255
            } else {
                0
            }
        }
        2 => (val as u8).saturating_mul(85),
        4 => (val as u8).saturating_mul(17),
        8 => val as u8,
        16 => (val >> 8) as u8,
        _ => 0,
    }
}

#[inline(always)]
fn cmyk_to_rgb(c: u8, m: u8, y: u8, k: u8) -> [u8; 3] {
    let k_inv = 255u32 - u32::from(k);
    let pr = (255u32 - u32::from(c)) * k_inv;
    let pg = (255u32 - u32::from(m)) * k_inv;
    let pb = (255u32 - u32::from(y)) * k_inv;
    // Exact `/ 255` for all products in `0..=65025` without hardware division (SIMD-vectorizable).
    [
        ((pr + 1 + (pr >> 8)) >> 8) as u8,
        ((pg + 1 + (pg >> 8)) >> 8) as u8,
        ((pb + 1 + (pb >> 8)) >> 8) as u8,
    ]
}

fn jpeg_sof_components(data: &[u8]) -> Option<u8> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i < data.len() {
        if data[i] != 0xFF {
            return None;
        }
        while i < data.len() && data[i] == 0xFF {
            i += 1;
        }
        if i >= data.len() {
            return None;
        }
        let marker = data[i];
        i += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if i + 2 > data.len() {
            return None;
        }
        let seg_len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > data.len() {
            return None;
        }
        if matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        ) {
            return data.get(i + 7).copied();
        }
        i += seg_len;
    }
    None
}

fn apply_axis_orientation(mut img: RgbImage, orient: AxisOrientation) -> RgbImage {
    img = match orient.rot_cw {
        90 => imageops::rotate90(&img),
        180 => imageops::rotate180(&img),
        270 => imageops::rotate270(&img),
        _ => img,
    };
    if orient.flip_h {
        img = imageops::flip_horizontal(&img);
    }
    if orient.flip_v {
        img = imageops::flip_vertical(&img);
    }
    img
}

fn apply_page_rotation(img: RgbImage, rotation: i32) -> RgbImage {
    match rotation.rem_euclid(360) {
        90 => imageops::rotate90(&img),
        180 => imageops::rotate180(&img),
        270 => imageops::rotate270(&img),
        _ => img,
    }
}

// ============================================================================
// Tier 2: Pure-Rust Cross-Platform Full-Fidelity Rasterizer (`hayro`)
// ============================================================================

fn parse_hayro_pdf(bytes: Arc<Vec<u8>>) -> std::result::Result<Arc<Pdf>, String> {
    Pdf::new(bytes).map(Arc::new).map_err(|err| match err {
        LoadPdfError::Decryption(_) => {
            "Encrypted or DRM-protected PDFs are not supported.".to_owned()
        }
        LoadPdfError::Invalid => "Could not parse PDF for rasterization.".to_owned(),
    })
}

fn render_page_hayro_rgb<'a>(
    pdf: &'a Pdf,
    page_index: usize,
    target_max_dim: u32,
    cache: &RenderCache<'a>,
) -> Result<RgbImage> {
    let pages = pdf.pages();
    let Some(page) = pages.get(page_index) else {
        bail!(
            "PDF page index {} out of range ({} pages).",
            page_index,
            pages.len()
        );
    };

    let (raw_w, raw_h) = page.render_dimensions();
    if !raw_w.is_finite() || !raw_h.is_finite() || raw_w <= 0.5 || raw_h <= 0.5 {
        bail!("PDF page {} has invalid dimensions.", page_index + 1);
    }

    let w = f64::from(raw_w);
    let h = f64::from(raw_h);
    let base_max = if target_max_dim == 0 {
        DEFAULT_TARGET_MAX_DIM
    } else {
        target_max_dim.clamp(64, MAX_CANVAS_DIM)
    } as f64;
    let is_spread = (w / h) >= 1.25;
    let mut scale = if is_spread {
        let max_w = (base_max * 2.0).min(MAX_CANVAS_DIM as f64);
        let max_h = base_max.min(MAX_CANVAS_DIM as f64);
        (max_w / w).min(max_h / h)
    } else {
        base_max / w.max(h)
    };
    scale = scale
        .min(MAX_CANVAS_DIM as f64 / w)
        .min(MAX_CANVAS_DIM as f64 / h);

    let scale_f32 = scale as f32;
    let est_w = (raw_w * scale_f32) as u16;
    let est_h = (raw_h * scale_f32) as u16;
    let (x_scale, y_scale) = if est_w >= 32
        && est_h >= 32
        && est_w <= MAX_CANVAS_DIM as u16
        && est_h <= MAX_CANVAS_DIM as u16
    {
        (scale_f32, scale_f32)
    } else {
        let tw = (w * scale).round().clamp(32.0, MAX_CANVAS_DIM as f64);
        let th = (h * scale).round().clamp(32.0, MAX_CANVAS_DIM as f64);
        let xs = ((tw + 0.001) / w).min(MAX_CANVAS_DIM as f64 / w) as f32;
        let ys = ((th + 0.001) / h).min(MAX_CANVAS_DIM as f64 / h) as f32;
        (xs, ys)
    };

    let pixmap = hayro::render(
        page,
        cache,
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &PixmapSettings {
            x_scale,
            y_scale,
            bg_color: WHITE,
        },
    );

    let px_w = u32::from(pixmap.width());
    let px_h = u32::from(pixmap.height());
    if px_w == 0 || px_h == 0 {
        bail!("Rasterized PDF page {} is empty.", page_index + 1);
    }

    let rgba = pixmap.data_as_u8_slice();
    let rgb_len = (px_w as usize)
        .checked_mul(px_h as usize)
        .and_then(|p| p.checked_mul(3))
        .context("RGB render buffer overflow")?;
    let mut rgb = vec![0u8; rgb_len];
    for (dst, src) in rgb
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .zip(rgba.as_chunks::<4>().0.iter())
    {
        // Composite premultiplied RGBA8 onto opaque white (exact identity when alpha == 255).
        let inv_a = 255u8.saturating_sub(src[3]);
        dst[0] = src[0].saturating_add(inv_a);
        dst[1] = src[1].saturating_add(inv_a);
        dst[2] = src[2].saturating_add(inv_a);
    }

    RgbImage::from_raw(px_w, px_h, rgb).context("Failed to assemble rendered RGB image")
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::pdf_kfx::{inspect_pdf_with_cover, parse_pdf_bytes};
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write as _;
    use uuid::Uuid;

    fn temp_pdf_path(tag: &str, name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("kindle-pdf-comic-{tag}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        (dir, path)
    }

    fn zlib_compress(data: &[u8]) -> Vec<u8> {
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    fn make_solid_jpeg(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
        let img = RgbImage::from_pixel(w, h, Rgb(rgb));
        encode_opaque_jpeg_rgb(&img, 90).unwrap()
    }

    /// Build a spec-compliant PDF with valid byte-offset `xref` table and `startxref`,
    /// readable by both our pure-Rust parser and macOS CoreGraphics.
    fn build_valid_pdf_with_xref(
        objects: &[(u32, Vec<u8>)],
        root_obj: u32,
        info_obj: Option<u32>,
    ) -> Vec<u8> {
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n");
        let max_num = objects.iter().map(|(n, _)| *n).max().unwrap_or(0);
        let mut offsets: HashMap<u32, usize> = HashMap::new();
        for (num, body) in objects {
            offsets.insert(*num, pdf.len());
            pdf.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
            pdf.extend_from_slice(body);
            if !body.ends_with(b"\n") {
                pdf.push(b'\n');
            }
            pdf.extend_from_slice(b"endobj\n");
        }
        let xref_off = pdf.len();
        let size = max_num + 1;
        pdf.extend_from_slice(format!("xref\n0 {size}\n").as_bytes());
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for num in 1..=max_num {
            if let Some(&off) = offsets.get(&num) {
                pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
            } else {
                pdf.extend_from_slice(b"0000000000 65535 f \n");
            }
        }
        let info_part = info_obj
            .map(|n| format!(" /Info {n} 0 R"))
            .unwrap_or_default();
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {size} /Root {root_obj} 0 R{info_part} >>\nstartxref\n{xref_off}\n%%EOF\n"
            )
            .as_bytes(),
        );
        pdf
    }

    fn make_stream_obj(dict_inner: &str, stream_bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(
            format!(
                "<< {dict_inner} /Length {} >>\nstream\n",
                stream_bytes.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(stream_bytes);
        out.extend_from_slice(b"\nendstream");
        out
    }

    #[test]
    fn pdf_comic_document_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<PdfComicDocument>();
    }

    #[test]
    fn detects_and_extracts_six_page_jpeg_comic_with_outlines() {
        let (dir, path) = temp_pdf_path("jpeg6", "saga_issue.pdf");
        let palette = [
            [210, 40, 40],
            [40, 190, 60],
            [40, 80, 215],
            [220, 180, 40],
            [180, 60, 200],
            [40, 185, 195],
        ];
        // 1: Catalog, 2: Pages, 3: Outlines, 4: Ch1, 5: Ch2, 6: Info
        let mut objs: Vec<(u32, Vec<u8>)> = vec![
            (
                1,
                b"<< /Type /Catalog /Pages 2 0 R /Outlines 3 0 R >>".to_vec(),
            ),
            (
                2,
                b"<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 15 0 R] /Count 6 /MediaBox [0 0 600 900] >>"
                    .to_vec(),
            ),
            (3, b"<< /Type /Outlines /First 4 0 R >>".to_vec()),
            (
                4,
                b"<< /Title (Issue 1: Opening) /Dest [10 0 R /Fit] /Next 5 0 R >>".to_vec(),
            ),
            (
                5,
                b"<< /Title (Issue 2: Climax) /Dest [13 0 R /Fit] >>".to_vec(),
            ),
            (
                6,
                b"<< /Title (Space Adventure) /Author (Artist) >>".to_vec(),
            ),
        ];

        for (i, &rgb) in palette.iter().enumerate() {
            let page_obj = 10 + i as u32;
            let content_obj = 20 + i as u32;
            let img_obj = 30 + i as u32;
            let jpg = make_solid_jpeg(600, 900, rgb);
            objs.push((
                page_obj,
                format!(
                    "<< /Type /Page /Parent 2 0 R /Contents {content_obj} 0 R /Resources << /XObject << /Im0 {img_obj} 0 R >> >> >>"
                )
                .into_bytes(),
            ));
            let cs = b"q 600 0 0 900 0 0 cm /Im0 Do Q";
            objs.push((content_obj, make_stream_obj("", cs)));
            objs.push((
                img_obj,
                make_stream_obj(
                    "/Type /XObject /Subtype /Image /Width 600 /Height 900 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                    &jpg,
                ),
            ));
        }

        let pdf = build_valid_pdf_with_xref(&objs, 1, Some(6));
        fs::write(&path, &pdf).unwrap();

        let analysis = analyze_pdf_is_comic(&path).unwrap();
        assert!(analysis.is_comic, "expected comic: {analysis:?}");
        assert_eq!(analysis.page_count, 6);
        assert_eq!(analysis.sampled_pages, 4); // interior pages 1..=4
        assert_eq!(analysis.image_dominant_pages, 4);
        assert_eq!(analysis.median_text_chars, 0);
        assert!(analysis.has_color_images);
        assert!(!analysis.all_one_bit_scans);

        let doc = PdfComicDocument::open(&path).unwrap();
        assert_eq!(doc.page_count(), 6);
        assert_eq!(
            doc.chapter_map().get(&0).map(String::as_str),
            Some("Issue 1: Opening")
        );
        assert_eq!(
            doc.chapter_map().get(&3).map(String::as_str),
            Some("Issue 2: Climax")
        );
        for p in 0..6 {
            let bytes = doc.extract_page_image_bytes(p, 2200).unwrap();
            let decoded = image::load_from_memory(&bytes).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (600, 900));
        }

        let (_meta, cover) = inspect_pdf_with_cover(&path, "Fallback").unwrap();
        assert!(cover.is_some(), "comic PDF should extract page-0 cover");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parses_pdf15_objstm_five_page_comic_and_extracts_all_pages() {
        let (dir, path) = temp_pdf_path("objstm5", "humble_objstm.pdf");

        // Pack Catalog (1), Pages (2), Info (3), and all 5 Page objects (10..=14) inside /ObjStm (50)!
        let embedded_objs: Vec<(u32, String)> = vec![
            (1, "<< /Type /Catalog /Pages 2 0 R >>".into()),
            (
                2,
                "<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R 14 0 R] /Count 5 /MediaBox [0 0 500 750] >>".into(),
            ),
            (3, "<< /Title (Compressed ObjStm Comic) /Author (Jane Doe) >>".into()),
            (
                10,
                "<< /Type /Page /Parent 2 0 R /Contents 20 0 R /Resources << /XObject << /Im0 30 0 R >> >> >>".into(),
            ),
            (
                11,
                "<< /Type /Page /Parent 2 0 R /Contents 21 0 R /Resources << /XObject << /Im0 31 0 R >> >> >>".into(),
            ),
            (
                12,
                "<< /Type /Page /Parent 2 0 R /Contents 22 0 R /Resources << /XObject << /Im0 32 0 R >> >> >>".into(),
            ),
            (
                13,
                "<< /Type /Page /Parent 2 0 R /Contents 23 0 R /Resources << /XObject << /Im0 33 0 R >> >> >>".into(),
            ),
            (
                14,
                "<< /Type /Page /Parent 2 0 R /Contents 24 0 R /Resources << /XObject << /Im0 34 0 R >> >> >>".into(),
            ),
        ];

        let mut header = String::new();
        let mut body = Vec::new();
        for (obj_num, text) in &embedded_objs {
            let rel_off = body.len();
            header.push_str(&format!("{obj_num} {rel_off} "));
            body.extend_from_slice(text.as_bytes());
            body.push(b'\n');
        }
        let first = header.len();
        let mut objstm_plain = header.into_bytes();
        objstm_plain.extend_from_slice(&body);
        let objstm_compressed = zlib_compress(&objstm_plain);

        let mut top_objs: Vec<(u32, Vec<u8>)> = Vec::new();
        top_objs.push((
            50,
            make_stream_obj(
                &format!(
                    "/Type /ObjStm /N {} /First {first} /Filter /FlateDecode",
                    embedded_objs.len()
                ),
                &objstm_compressed,
            ),
        ));
        for i in 0..5u32 {
            let jpg = make_solid_jpeg(500, 750, [60 + (i * 35) as u8, 120, 200]);
            let cs = zlib_compress(b"q 500 0 0 750 0 0 cm /Im0 Do Q");
            top_objs.push((20 + i, make_stream_obj("/Filter /FlateDecode", &cs)));
            top_objs.push((
                30 + i,
                make_stream_obj(
                    "/Type /XObject /Subtype /Image /Width 500 /Height 750 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                    &jpg,
                ),
            ));
        }

        let pdf = build_valid_pdf_with_xref(&top_objs, 1, Some(3));
        fs::write(&path, &pdf).unwrap();

        let meta = parse_pdf_bytes(&pdf, "Fallback").unwrap();
        assert_eq!(meta.title, "Compressed ObjStm Comic");
        assert_eq!(meta.page_count, 5);

        let analysis = analyze_pdf_bytes_is_comic(&pdf, Some(&path)).unwrap();
        assert!(
            analysis.is_comic,
            "ObjStm comic should be detected: {analysis:?}"
        );
        assert_eq!(analysis.page_count, 5);

        let doc = PdfComicDocument::open(&path).unwrap();
        assert_eq!(doc.page_count(), 5);
        for p in 0..5 {
            let bytes = doc.extract_page_image_bytes(p, 2200).unwrap();
            let img = image::load_from_memory(&bytes).unwrap();
            assert_eq!((img.width(), img.height()), (500, 750));
        }

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn stitches_four_page_multi_strip_flate_png_sub_predictor_comic() {
        let (dir, path) = temp_pdf_path("multistrip", "tiled_strips.pdf");

        fn encode_png_sub_rgb(w: usize, h: usize, color: [u8; 3]) -> Vec<u8> {
            let row_bytes = w * 3;
            let mut filtered = Vec::with_capacity((row_bytes + 1) * h);
            for _ in 0..h {
                filtered.push(1u8); // PNG Sub filter
                let mut raw = Vec::with_capacity(row_bytes);
                for _ in 0..w {
                    raw.extend_from_slice(&color);
                }
                for x in 0..row_bytes {
                    let left = if x >= 3 { raw[x - 3] } else { 0 };
                    filtered.push(raw[x].wrapping_sub(left));
                }
            }
            zlib_compress(&filtered)
        }

        let top_strip = encode_png_sub_rgb(400, 200, [220, 40, 40]);
        let mid_strip = encode_png_sub_rgb(400, 200, [40, 200, 60]);
        let bot_strip = encode_png_sub_rgb(400, 200, [40, 80, 220]);

        let mut objs: Vec<(u32, Vec<u8>)> = vec![
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (
                2,
                b"<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R] /Count 4 /MediaBox [0 0 400 600] >>"
                    .to_vec(),
            ),
            (
                30,
                make_stream_obj(
                    "/Type /XObject /Subtype /Image /Width 400 /Height 200 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /FlateDecode /DecodeParms << /Predictor 11 /Colors 3 /BitsPerComponent 8 /Columns 400 >>",
                    &top_strip,
                ),
            ),
            (
                31,
                make_stream_obj(
                    "/Type /XObject /Subtype /Image /Width 400 /Height 200 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /FlateDecode /DecodeParms << /Predictor 11 /Colors 3 /BitsPerComponent 8 /Columns 400 >>",
                    &mid_strip,
                ),
            ),
            (
                32,
                make_stream_obj(
                    "/Type /XObject /Subtype /Image /Width 400 /Height 200 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /FlateDecode /DecodeParms << /Predictor 11 /Colors 3 /BitsPerComponent 8 /Columns 400 >>",
                    &bot_strip,
                ),
            ),
            (
                20,
                make_stream_obj(
                    "",
                    b"q 400 0 0 200 0 400 cm /Im0 Do Q q 400 0 0 200 0 200 cm /Im1 Do Q q 400 0 0 200 0 0 cm /Im2 Do Q",
                ),
            ),
        ];

        for i in 0..4u32 {
            objs.push((
                10 + i,
                b"<< /Type /Page /Parent 2 0 R /Contents 20 0 R /Resources << /XObject << /Im0 30 0 R /Im1 31 0 R /Im2 32 0 R >> >> >>"
                    .to_vec(),
            ));
        }

        let pdf = build_valid_pdf_with_xref(&objs, 1, None);
        fs::write(&path, &pdf).unwrap();

        let analysis = analyze_pdf_bytes_is_comic(&pdf, Some(&path)).unwrap();
        assert!(
            analysis.is_comic,
            "multi-strip comic should be detected: {analysis:?}"
        );

        let (bytes, total) = extract_pdf_page_image_bytes(&path, 0, 2200).unwrap();
        assert_eq!(total, 4);
        let stitched = image::load_from_memory(&bytes).unwrap().to_rgb8();
        assert_eq!((stitched.width(), stitched.height()), (400, 600));

        let top_px = stitched.get_pixel(200, 100).0;
        let mid_px = stitched.get_pixel(200, 300).0;
        let bot_px = stitched.get_pixel(200, 500).0;
        assert!(
            top_px[0] > 180 && top_px[1] < 80 && top_px[2] < 80,
            "top={top_px:?}"
        );
        assert!(
            mid_px[1] > 160 && mid_px[0] < 80 && mid_px[2] < 100,
            "mid={mid_px:?}"
        );
        assert!(
            bot_px[2] > 180 && bot_px[0] < 80 && bot_px[1] < 110,
            "bot={bot_px:?}"
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_academic_text_pdf_with_small_figure() {
        let (dir, path) = temp_pdf_path("academic", "linear_algebra_paper.pdf");
        let small_fig = make_solid_jpeg(200, 150, [90, 120, 160]);
        let prose = "The singular value decomposition factorizes every real matrix into orthogonal bases and nonnegative singular values. ".repeat(12);
        let text_stream =
            format!("BT /F1 11 Tf 72 720 Td ({prose}) Tj ET q 180 0 0 120 72 100 cm /Im0 Do Q");
        let mut objs: Vec<(u32, Vec<u8>)> = vec![
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (
                2,
                b"<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 15 0 R] /Count 6 /MediaBox [0 0 612 792] >>"
                    .to_vec(),
            ),
            (20, make_stream_obj("", text_stream.as_bytes())),
            (
                30,
                make_stream_obj(
                    "/Type /XObject /Subtype /Image /Width 200 /Height 150 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                    &small_fig,
                ),
            ),
        ];
        for i in 0..6u32 {
            objs.push((
                10 + i,
                b"<< /Type /Page /Parent 2 0 R /Contents 20 0 R /Resources << /XObject << /Im0 30 0 R >> >> >>"
                    .to_vec(),
            ));
        }

        let pdf = build_valid_pdf_with_xref(&objs, 1, None);
        fs::write(&path, &pdf).unwrap();

        let analysis = analyze_pdf_is_comic(&path).unwrap();
        assert!(
            !analysis.is_comic,
            "academic text PDF must not be comic: {analysis:?}"
        );
        assert!(analysis.median_text_chars >= 500);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_scanned_book_with_invisible_3tr_ocr_layer() {
        let (dir, path) = temp_pdf_path("ocr", "scanned_history_book.pdf");
        let scan_jpg = make_solid_jpeg(600, 900, [242, 240, 232]);
        let ocr_text = "Chapter text recognized by optical character recognition engine on a scanned book page. ".repeat(10);
        let cs = format!("q 600 0 0 900 0 0 cm /Im0 Do Q BT /F1 10 Tf 3 Tr ({ocr_text}) Tj ET");
        let mut objs: Vec<(u32, Vec<u8>)> = vec![
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (
                2,
                b"<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 15 0 R] /Count 6 /MediaBox [0 0 600 900] >>"
                    .to_vec(),
            ),
            (20, make_stream_obj("", cs.as_bytes())),
            (
                30,
                make_stream_obj(
                    "/Type /XObject /Subtype /Image /Width 600 /Height 900 /BitsPerComponent 8 /ColorSpace /DeviceGray /Filter /DCTDecode",
                    &scan_jpg,
                ),
            ),
        ];
        for i in 0..6u32 {
            objs.push((
                10 + i,
                b"<< /Type /Page /Parent 2 0 R /Contents 20 0 R /Resources << /XObject << /Im0 30 0 R >> >> >>"
                    .to_vec(),
            ));
        }

        let pdf = build_valid_pdf_with_xref(&objs, 1, None);
        fs::write(&path, &pdf).unwrap();

        let analysis = analyze_pdf_is_comic(&path).unwrap();
        assert!(
            !analysis.is_comic,
            "OCR scanned text book must be rejected: {analysis:?}"
        );
        assert!(analysis.median_text_chars >= 400);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_one_bit_bw_document_scans_unless_comic_hint_present() {
        let one_bit_raw = zlib_compress(&vec![0xFFu8; (800 / 8) * 1000]);
        let cs = b"q 600 0 0 800 0 0 cm /Im0 Do Q";
        let mut objs: Vec<(u32, Vec<u8>)> = vec![
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (
                2,
                b"<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 15 0 R] /Count 6 /MediaBox [0 0 600 800] >>"
                    .to_vec(),
            ),
            (20, make_stream_obj("", cs)),
            (
                30,
                make_stream_obj(
                    "/Type /XObject /Subtype /Image /Width 800 /Height 1000 /BitsPerComponent 1 /ColorSpace /DeviceGray /Filter /FlateDecode",
                    &one_bit_raw,
                ),
            ),
        ];
        for i in 0..6u32 {
            objs.push((
                10 + i,
                b"<< /Type /Page /Parent 2 0 R /Contents 20 0 R /Resources << /XObject << /Im0 30 0 R >> >> >>"
                    .to_vec(),
            ));
        }
        let pdf = build_valid_pdf_with_xref(&objs, 1, None);

        // Without comic hint -> rejected as 1-bit document scan
        let scan_analysis =
            analyze_pdf_bytes_is_comic(&pdf, Some(Path::new("tax_return_2025.pdf"))).unwrap();
        assert!(
            !scan_analysis.is_comic,
            "1-bit scan must not be comic: {scan_analysis:?}"
        );
        assert!(scan_analysis.all_one_bit_scans);

        // Word-boundary false-positive check ("evolution" contains "vol")
        let evo_analysis =
            analyze_pdf_bytes_is_comic(&pdf, Some(Path::new("evolution_of_species.pdf"))).unwrap();
        assert!(!evo_analysis.is_comic);

        // With explicit manga hint -> accepted!
        let manga_analysis =
            analyze_pdf_bytes_is_comic(&pdf, Some(Path::new("Blame_Manga_Vol01.pdf"))).unwrap();
        assert!(
            manga_analysis.is_comic,
            "hinted 1-bit manga should be comic: {manga_analysis:?}"
        );
    }

    #[test]
    fn rejects_single_page_pdfs_and_pure_text_cover_returns_none() {
        let (dir, text_path) = temp_pdf_path("onepage", "manual.pdf");
        let text_pdf = build_valid_pdf_with_xref(
            &[
                (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
                (
                    2,
                    b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_vec(),
                ),
                (
                    3,
                    b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec(),
                ),
                (
                    4,
                    make_stream_obj("", b"BT /F1 12 Tf 72 720 Td (Pure text manual.) Tj ET"),
                ),
            ],
            1,
            None,
        );
        fs::write(&text_path, &text_pdf).unwrap();

        let analysis = analyze_pdf_is_comic(&text_path).unwrap();
        assert!(!analysis.is_comic);
        assert_eq!(analysis.page_count, 1);
        assert!(extract_pdf_cover_jpeg_if_raster(&text_path, &text_pdf).is_none());

        // Even a 1-page full-bleed JPEG PDF must stay is_comic == false (page_count < 3)
        let img_path = dir.join("poster.pdf");
        let jpg = make_solid_jpeg(600, 900, [180, 60, 60]);
        let img_pdf = build_valid_pdf_with_xref(
            &[
                (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
                (
                    2,
                    b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 600 900] >>".to_vec(),
                ),
                (
                    3,
                    b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /XObject << /Im0 5 0 R >> >> >>"
                        .to_vec(),
                ),
                (4, make_stream_obj("", b"q 600 0 0 900 0 0 cm /Im0 Do Q")),
                (
                    5,
                    make_stream_obj(
                        "/Type /XObject /Subtype /Image /Width 600 /Height 900 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                        &jpg,
                    ),
                ),
            ],
            1,
            None,
        );
        fs::write(&img_path, &img_pdf).unwrap();

        let img_analysis = analyze_pdf_is_comic(&img_path).unwrap();
        assert!(!img_analysis.is_comic);
        assert_eq!(img_analysis.page_count, 1);
        assert!(extract_pdf_cover_jpeg_if_raster(&img_path, &img_pdf).is_some());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn malformed_objstm_never_panics() {
        let bad_pdf = concat!(
            "%PDF-1.5\n",
            "1 0 obj << /Type /ObjStm /N 999999999 /First 50000 /Filter /FlateDecode /Length 6 >>\n",
            "stream\n",
            "notzlb\n",
            "endstream\n",
            "endobj\n",
            "2 0 obj << /Type /Catalog /Pages 3 0 R >> endobj\n",
            "3 0 obj << /Type /Pages /Kids [4 0 R] /Count 1 /MediaBox [0 0 612 792] >> endobj\n",
            "4 0 obj << /Type /Page /Parent 3 0 R >> endobj\n",
            "trailer << /Root 2 0 R >>\n%%EOF\n"
        );
        let analysis = analyze_pdf_bytes_is_comic(bad_pdf.as_bytes(), None).unwrap();
        assert!(!analysis.is_comic);
        assert_eq!(analysis.page_count, 1);
    }

    #[test]
    fn renders_rotated_vector_and_text_page_via_hayro_tier2() {
        let (dir, path) = temp_pdf_path("hayro-tier2", "vector_rotated.pdf");
        // Page is 400x600 pt with /Rotate 90 -> effective 600x400 landscape.
        // Vector red fill + visible Helvetica text guarantees Tier 1 skips and Tier 2 `hayro` runs.
        let cs =
            b"0.88 0.12 0.12 rg 40 40 320 520 re f BT /F1 36 Tf 1 1 1 rg 80 300 Td (HELLO) Tj ET";
        let pdf = build_valid_pdf_with_xref(
            &[
                (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
                (
                    2,
                    b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 400 600] >>".to_vec(),
                ),
                (
                    3,
                    b"<< /Type /Page /Parent 2 0 R /Rotate 90 /Contents 4 0 R /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> >>"
                        .to_vec(),
                ),
                (4, make_stream_obj("", cs)),
            ],
            1,
            None,
        );
        fs::write(&path, &pdf).unwrap();

        let doc = PdfComicDocument::open(&path).unwrap();
        assert_eq!(doc.page_count(), 1);
        let jpeg = doc.extract_page_image_bytes(0, 1200).unwrap();
        let img = image::load_from_memory_with_format(&jpeg, ImageFormat::Jpeg)
            .unwrap()
            .to_rgb8();

        // /Rotate 90 flips 400x600 -> landscape 600x400, upscaled cleanly past 600pt!
        assert!(
            img.width() > img.height(),
            "expected landscape rotated render, got {}x{}",
            img.width(),
            img.height()
        );
        assert!(
            img.width() >= 1100,
            "expected hayro upscaling past 600pt, got {}x{}",
            img.width(),
            img.height()
        );

        // Outer margin should be crisp opaque white background
        let corner = img.get_pixel(4, 4).0;
        assert!(
            corner[0] > 240 && corner[1] > 240 && corner[2] > 240,
            "expected white border, got {corner:?}"
        );

        // Interior should contain strong red pixels from the vector rectangle
        let mut saw_red = false;
        let cy = img.height() / 2;
        for x in (img.width() / 4)..(img.width() * 3 / 4) {
            let p = img.get_pixel(x, cy).0;
            if p[0] > 180 && p[1] < 80 && p[2] < 80 {
                saw_red = true;
                break;
            }
        }
        assert!(saw_red, "expected rendered red vector fill on page");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn inspect_pdf_full_and_worker_session_extract_raw_jpeg_and_rgb_outputs() {
        use crate::engine::pdf_kfx::inspect_pdf_full;

        let (dir, path) = temp_pdf_path("worker-session", "mixed_comic_issue1.pdf");

        let jpg_p0 = make_solid_jpeg(500, 750, [215, 45, 45]);
        let jpg_p1 = make_solid_jpeg(500, 750, [45, 200, 70]);
        // Page 2: raw 8-bpc DeviceRGB FlateDecode (exercises zero-copy RgbImage::from_raw path)
        let mut raw_rgb_p2 = Vec::with_capacity(400 * 600 * 3);
        for _ in 0..(400 * 600) {
            raw_rgb_p2.extend_from_slice(&[30, 90, 225]);
        }
        let flate_p2 = zlib_compress(&raw_rgb_p2);
        // Page 3: Indexed CMYK palette (entry 0 = pure Cyan -> RGB [0, 255, 255], entry 1 = Yellow -> RGB [255, 255, 0])
        let indexed_pixels_p3 = zlib_compress(&vec![1u8; 400 * 600]);
        // Page 4 & 5: image + visible vector/text -> hits Tier-2 hayro reusing session.render_cache!
        let jpg_p4 = make_solid_jpeg(500, 750, [190, 90, 210]);
        let jpg_p5 = make_solid_jpeg(500, 750, [230, 170, 40]);

        let objs: Vec<(u32, Vec<u8>)> = vec![
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (
                2,
                b"<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 15 0 R] /Count 6 /MediaBox [0 0 500 750] >>"
                    .to_vec(),
            ),
            (
                3,
                b"<< /Title (Worker Session Comic) /Author (Test Artist) >>".to_vec(),
            ),
            // Page 0: unrotated /DCTDecode -> PdfPageOutput::RawJpeg
            (
                10,
                b"<< /Type /Page /Parent 2 0 R /Contents 20 0 R /Resources << /XObject << /Im0 30 0 R >> >> >>"
                    .to_vec(),
            ),
            (20, make_stream_obj("", b"q 500 0 0 750 0 0 cm /Im0 Do Q")),
            (
                30,
                make_stream_obj(
                    "/Type /XObject /Subtype /Image /Width 500 /Height 750 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                    &jpg_p0,
                ),
            ),
            // Page 1: /Rotate 90 /DCTDecode -> PdfPageOutput::Rgb with swapped 750x500 dims
            (
                11,
                b"<< /Type /Page /Parent 2 0 R /Rotate 90 /Contents 21 0 R /Resources << /XObject << /Im0 31 0 R >> >> >>"
                    .to_vec(),
            ),
            (21, make_stream_obj("", b"q 500 0 0 750 0 0 cm /Im0 Do Q")),
            (
                31,
                make_stream_obj(
                    "/Type /XObject /Subtype /Image /Width 500 /Height 750 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                    &jpg_p1,
                ),
            ),
            // Page 2: FlateDecode DeviceRGB -> PdfPageOutput::Rgb
            (
                12,
                b"<< /Type /Page /Parent 2 0 R /Contents 22 0 R /Resources << /XObject << /Im0 32 0 R >> >> >>"
                    .to_vec(),
            ),
            (22, make_stream_obj("", b"q 500 0 0 750 0 0 cm /Im0 Do Q")),
            (
                32,
                make_stream_obj(
                    "/Type /XObject /Subtype /Image /Width 400 /Height 600 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /FlateDecode",
                    &flate_p2,
                ),
            ),
            // Page 3: Indexed CMYK palette -> PdfPageOutput::Rgb (pure yellow [255, 255, 0])
            (
                13,
                b"<< /Type /Page /Parent 2 0 R /Contents 23 0 R /Resources << /XObject << /Im0 33 0 R >> >> >>"
                    .to_vec(),
            ),
            (23, make_stream_obj("", b"q 500 0 0 750 0 0 cm /Im0 Do Q")),
            (
                33,
                make_stream_obj(
                    "/Type /XObject /Subtype /Image /Width 400 /Height 600 /BitsPerComponent 8 /ColorSpace [/Indexed /DeviceCMYK 1 <FF000000 0000FF00>] /Filter /FlateDecode",
                    &indexed_pixels_p3,
                ),
            ),
            // Page 4: full-bleed image + vector speech bubble -> Tier 2 hayro
            (
                14,
                b"<< /Type /Page /Parent 2 0 R /Contents 24 0 R /Resources << /XObject << /Im0 34 0 R >> /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> >>"
                    .to_vec(),
            ),
            (
                24,
                make_stream_obj(
                    "",
                    b"q 500 0 0 750 0 0 cm /Im0 Do Q BT /F1 18 Tf 40 680 Td (POW!) Tj ET",
                ),
            ),
            (
                34,
                make_stream_obj(
                    "/Type /XObject /Subtype /Image /Width 500 /Height 750 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                    &jpg_p4,
                ),
            ),
            // Page 5: second Tier-2 hayro page (verifies warm RenderCache reuse!)
            (
                15,
                b"<< /Type /Page /Parent 2 0 R /Contents 25 0 R /Resources << /XObject << /Im0 35 0 R >> /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> >>"
                    .to_vec(),
            ),
            (
                25,
                make_stream_obj(
                    "",
                    b"q 500 0 0 750 0 0 cm /Im0 Do Q BT /F1 18 Tf 40 680 Td (ZAP!) Tj ET",
                ),
            ),
            (
                35,
                make_stream_obj(
                    "/Type /XObject /Subtype /Image /Width 500 /Height 750 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                    &jpg_p5,
                ),
            ),
        ];

        let pdf = build_valid_pdf_with_xref(&objs, 1, Some(3));
        fs::write(&path, &pdf).unwrap();

        // Single-pass `inspect_pdf_full`
        let full = inspect_pdf_full(&path).unwrap();
        assert_eq!(full.info.title, "Worker Session Comic");
        assert_eq!(full.info.page_count, 6);
        assert!(full.is_comic, "expected comic classification");
        assert!(full.cover_jpeg.is_some(), "expected page-0 cover JPEG");

        // Lazy open + single reusable PdfWorkerSession
        let doc = PdfComicDocument::open_lazy(&path).unwrap();
        assert_eq!(doc.page_count(), 6);
        let mut session = doc.new_worker_session().unwrap();

        // Page 0: untouched RawJpeg passthrough!
        match doc.extract_page_output(0, 1200, &mut session).unwrap() {
            PdfPageOutput::RawJpeg(bytes) => assert_eq!(bytes, jpg_p0),
            PdfPageOutput::Rgb(_) => panic!("expected RawJpeg passthrough on page 0"),
        }

        // Prewarm remaining pages before extracting
        doc.prewarm_all_pages();

        // Page 1: rotated DCTDecode returns Rgb directly with swapped 750x500 dims
        match doc.extract_page_output(1, 1200, &mut session).unwrap() {
            PdfPageOutput::Rgb(rgb) => assert_eq!((rgb.width(), rgb.height()), (750, 500)),
            PdfPageOutput::RawJpeg(_) => panic!("expected Rgb for rotated page 1"),
        }

        // Page 2: FlateDecode DeviceRGB returns exact Rgb directly
        match doc.extract_page_output(2, 1200, &mut session).unwrap() {
            PdfPageOutput::Rgb(rgb) => {
                assert_eq!((rgb.width(), rgb.height()), (400, 600));
                assert_eq!(rgb.get_pixel(10, 10).0, [30, 90, 225]);
            }
            PdfPageOutput::RawJpeg(_) => panic!("expected Rgb for FlateDecode page 2"),
        }

        // Page 3: Indexed CMYK palette returns exact yellow [255, 255, 0]
        match doc.extract_page_output(3, 1200, &mut session).unwrap() {
            PdfPageOutput::Rgb(rgb) => {
                assert_eq!((rgb.width(), rgb.height()), (400, 600));
                assert_eq!(rgb.get_pixel(10, 10).0, [255, 255, 0]);
            }
            PdfPageOutput::RawJpeg(_) => panic!("expected Rgb for Indexed page 3"),
        }

        // Pages 4 & 5: Tier 2 hayro reusing the SAME session.render_cache
        for p in [4usize, 5usize] {
            match doc.extract_page_output(p, 900, &mut session).unwrap() {
                PdfPageOutput::Rgb(rgb) => {
                    assert!(
                        rgb.width() >= 500 && rgb.height() >= 800,
                        "page {p} dims {}x{}",
                        rgb.width(),
                        rgb.height()
                    );
                }
                PdfPageOutput::RawJpeg(_) => panic!("expected Rgb from hayro on page {p}"),
            }
        }

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parallel_prewarm_sixteen_page_pdf15_xref_stream_comic() {
        let (dir, path) = temp_pdf_path("prewarm16", "manga_vol01_xref15.pdf");

        let total_pages = 16u32;
        let mut embedded: Vec<(u32, String)> = Vec::new();
        embedded.push((1, "<< /Type /Catalog /Pages 2 0 R >>".into()));
        let kids: String = (0..total_pages)
            .map(|i| format!("{} 0 R", 10 + i))
            .collect::<Vec<_>>()
            .join(" ");
        embedded.push((
            2,
            format!(
                "<< /Type /Pages /Kids [{kids}] /Count {total_pages} /MediaBox [0 0 500 750] >>"
            ),
        ));
        for i in 0..total_pages {
            embedded.push((
                10 + i,
                format!(
                    "<< /Type /Page /Parent 2 0 R /Contents {} 0 R /Resources << /XObject << /Im0 {} 0 R >> >> >>",
                    100 + i,
                    200 + i
                ),
            ));
        }

        let mut hdr = String::new();
        let mut body = Vec::new();
        for (num, txt) in &embedded {
            let rel = body.len();
            hdr.push_str(&format!("{num} {rel} "));
            body.extend_from_slice(txt.as_bytes());
            body.push(b'\n');
        }
        let first = hdr.len();
        let mut objstm_plain = hdr.into_bytes();
        objstm_plain.extend_from_slice(&body);
        let objstm_comp = zlib_compress(&objstm_plain);

        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n");
        let mut offsets: HashMap<u32, u32> = HashMap::new();

        let mut write_obj = |pdf: &mut Vec<u8>, num: u32, payload: &[u8]| {
            offsets.insert(num, pdf.len() as u32);
            pdf.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
            pdf.extend_from_slice(payload);
            pdf.extend_from_slice(b"\nendobj\n");
        };

        write_obj(
            &mut pdf,
            50,
            &make_stream_obj(
                &format!(
                    "/Type /ObjStm /N {} /First {first} /Filter /FlateDecode",
                    embedded.len()
                ),
                &objstm_comp,
            ),
        );

        let cs = zlib_compress(b"q 500 0 0 750 0 0 cm /Im0 Do Q");
        for i in 0..total_pages {
            let jpg = make_solid_jpeg(500, 750, [(40 + i * 12) as u8, 120, 180]);
            write_obj(
                &mut pdf,
                100 + i,
                &make_stream_obj("/Filter /FlateDecode", &cs),
            );
            write_obj(
                &mut pdf,
                200 + i,
                &make_stream_obj(
                    "/Type /XObject /Subtype /Image /Width 500 /Height 750 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                    &jpg,
                ),
            );
        }

        // Spec-compliant PDF 1.5 /Type /XRef stream indexing compressed objects in ObjStm 50
        let xref_obj_num = 300u32;
        let xref_off = pdf.len() as u32;
        let mut xref_raw = Vec::new();
        let push_entry = |buf: &mut Vec<u8>, t: u8, f1: u32, f2: u8| {
            let b = f1.to_be_bytes();
            buf.extend_from_slice(&[t, b[1], b[2], b[3], f2]);
        };
        // /Index [1 2  10 16  50 1  100 16  200 16  300 1]
        push_entry(&mut xref_raw, 2, 50, 0);
        push_entry(&mut xref_raw, 2, 50, 1);
        for i in 0..total_pages {
            push_entry(&mut xref_raw, 2, 50, (2 + i) as u8);
        }
        push_entry(&mut xref_raw, 1, offsets[&50], 0);
        for i in 0..total_pages {
            push_entry(&mut xref_raw, 1, offsets[&(100 + i)], 0);
        }
        for i in 0..total_pages {
            push_entry(&mut xref_raw, 1, offsets[&(200 + i)], 0);
        }
        push_entry(&mut xref_raw, 1, xref_off, 0);
        let xref_comp = zlib_compress(&xref_raw);
        let xref_stream = make_stream_obj(
            "/Type /XRef /Size 301 /W [1 3 1] /Index [1 2 10 16 50 1 100 16 200 16 300 1] /Root 1 0 R /Filter /FlateDecode",
            &xref_comp,
        );
        pdf.extend_from_slice(format!("{xref_obj_num} 0 obj\n").as_bytes());
        pdf.extend_from_slice(&xref_stream);
        pdf.extend_from_slice(format!("\nendobj\nstartxref\n{xref_off}\n%%EOF\n").as_bytes());

        fs::write(&path, &pdf).unwrap();

        let analysis = analyze_pdf_is_comic(&path).unwrap();
        assert!(analysis.is_comic);
        assert_eq!(analysis.page_count, 16);

        let doc = PdfComicDocument::open_lazy(&path).unwrap();
        assert_eq!(doc.page_count(), 16);
        doc.prewarm_all_pages();

        let mut session = doc.new_worker_session().unwrap();
        for p in 0..16 {
            match doc.extract_page_output(p, 2200, &mut session).unwrap() {
                PdfPageOutput::RawJpeg(bytes) => {
                    let img = image::load_from_memory(&bytes).unwrap();
                    assert_eq!((img.width(), img.height()), (500, 750));
                }
                PdfPageOutput::Rgb(_) => panic!("expected RawJpeg on page {p}"),
            }
        }

        let _ = fs::remove_dir_all(dir);
    }
}
