//! Comic/manga PDF classification, lazy page indexing, Tier-1 lossless JPEG/raster
//! extraction, Tier-2 `hayro` full-fidelity rendering, and `kt_media::images::CustomPageSource`.

mod analyze;
mod content;
mod content_util;
mod cover;
mod document;
mod hayro_render;
mod image_meta;
mod tier1;
mod tier1_decode;
mod types;

#[cfg(test)]
mod tests;

pub use analyze::{analyze_pdf_bytes_is_comic, analyze_pdf_is_comic, analyze_pdf_is_comic_indexed};
pub use cover::{
    extract_pdf_cover_jpeg_if_raster, extract_pdf_cover_jpeg_if_raster_indexed,
    extract_pdf_cover_jpeg_if_raster_indexed_with_hayro,
    extract_pdf_cover_output_if_raster_indexed_with_hayro,
};
pub use document::{PdfComicDocument, PdfWorkerSession, extract_pdf_page_image_bytes};
pub use types::{PdfComicAnalysis, PdfPageOutput};

use types::PdfRect;

const MAX_CONTENT_STREAM_BYTES: usize = 16 * 1024 * 1024;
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
