//! Shared low-level PDF lexing, dictionary parsing, XRef/ObjStm indexing, stream/filter
//! decoding, predictor reversal, page-tree traversal, and outline extraction.

pub(crate) mod dict;
pub(crate) mod filters;
pub(crate) mod index;
pub(crate) mod index_cache;
pub(crate) mod lex;
pub(crate) mod objstm;
pub(crate) mod pages;
pub(crate) mod predictor;
pub(crate) mod stream;
pub(crate) mod strings;
pub(crate) mod xref;
pub(crate) mod xref_io;

use std::sync::Arc;

pub(crate) const DEFAULT_PAGE_W_PT: f64 = 612.0; // US Letter width in pt
pub(crate) const DEFAULT_PAGE_H_PT: f64 = 792.0; // US Letter height in pt

pub(crate) const MAX_OBJSTM_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MAX_OBJSTM_ENTRIES: usize = 500_000;
pub(crate) const MAX_PDF_PAGES: usize = 20_000;
pub(crate) const MAX_PDF_OUTLINES: usize = 5_000;
pub(crate) const MAX_XREF_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_XREF_ENTRIES: usize = 4_000_000;
pub(crate) const MAX_XREF_HOPS: usize = 64;
pub(crate) const MAX_SINGLE_OBJ_DICT_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_STREAM_SCAN_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_IMAGE_STREAM_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct PdfPageBox {
    pub width_pt: f64,
    pub height_pt: f64,
    pub rotation: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdfOutlineItem {
    pub title: String,
    pub page_index: usize,
}

/// Lightweight page node metadata shared between `pdf_kfx` and `pdf_comic` so single-pass
/// inspection only walks the PDF `/Pages` tree once.
#[derive(Clone, Debug)]
pub struct PdfPageNodeInfo {
    pub obj_num: u32,
    pub page_box: [f64; 4],
    pub rotation: i32,
    pub resources_raw: Option<Arc<str>>,
}

/// Parsed PDF indirect object dictionary/value paired with its optional raw stream byte range
/// `(offset, len)` inside the source PDF file.
#[derive(Clone, Debug)]
pub(crate) struct PdfParsedObject {
    pub dict: String,
    pub stream_range: Option<(u64, u64)>,
}

pub(crate) use dict::{
    PdfDictIter, apply_rotation_dims, extract_pdf_int, has_pdf_name_value,
    parse_exact_indirect_ref, parse_first_indirect_ref, pdf_dict_get,
};
pub(crate) use filters::{
    ImagePredictorHint, PdfFilterKind, PdfFilterSpec, apply_filters_to_buffer,
    decode_stream_with_filters, parse_filters_for_dict, parse_filters_from_parts,
};
pub use index::PdfFileIndex;
pub(crate) use index::{PdfFileIndexReader, PdfObjectSource, PdfSliceIndex};
pub(crate) use lex::{
    find_subslice, is_pdf_whitespace, is_pdf_ws_or_delim, rfind_subslice, scan_pdf_dict_end,
};
pub(crate) use pages::{
    collect_first_page_node_from_source, collect_page_nodes_from_source,
    collect_pages_and_nodes_from_source, extract_pdf_outlines_from_source,
};
pub(crate) use predictor::apply_pdf_predictor_in_place;
pub(crate) use stream::{
    StreamSource, decode_flate_bytes, decode_pdf_stream, jpeg_sof_components, read_stream_bytes,
    read_stream_range_into, skip_pdf_inline_image,
};
pub(crate) use strings::{
    decode_hex_nibbles_into, extract_pdf_string_field_from_source, extract_pdf_string_from_raw,
    find_catalog_obj_num_from_source, hex_nibble, parse_contents_refs_from_source,
    parse_pdf_raw_string_bytes, resolve_pdf_int_from_raw, resolve_pdf_value_cow,
    split_pdf_array_elements, unescape_pdf_name,
};
