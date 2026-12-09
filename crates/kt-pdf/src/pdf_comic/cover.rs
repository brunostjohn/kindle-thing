use super::{
    COVER_TARGET_MAX_DIM,
    content::analyze_page_node,
    hayro_render::{
        PdfBackingBytes, load_pdf_backing_bytes, normalize_cover_output, normalize_cover_rgb,
        parse_hayro_pdf, render_page_hayro_rgb,
    },
    tier1::{try_extract_largest_image_best_effort_output, try_extract_page_tier1_output},
    types::{ComicIndexSource, PageNodeEntry, PdfPageOutput},
};
use crate::pdf_lowlevel::{
    PdfFileIndex, PdfObjectSource, PdfPageNodeInfo, PdfSliceIndex, StreamSource,
    collect_page_nodes_from_source,
};
use hayro::{RenderCache, hayro_syntax::Pdf};
use std::{fs::File, path::Path, sync::Arc};

/// Raw cover output helper reusing an already-open [`PdfFileIndex`] and `page_nodes` with a
/// caller-specified `target_max_dim` for Tier-2 `hayro` rendering. Returns the raw [`PdfPageOutput`]
/// directly without re-encoding to an intermediate JPEG, plus any lazily parsed `hayro::Pdf`.
pub fn extract_pdf_cover_output_if_raster_indexed_with_hayro(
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

    // Tier 2 (`hayro`): share in-memory bytes or mmap large PDFs zero-copy with `parse_hayro_pdf`.
    let mut parsed_hayro: Option<Arc<Pdf>> = None;
    let arc_bytes = index
        .raw_bytes_arc()
        .map(|v| Arc::new(PdfBackingBytes::Owned(v)))
        .or_else(|| load_pdf_backing_bytes(path).ok());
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
pub fn extract_pdf_cover_jpeg_if_raster_indexed_with_hayro(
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
pub fn extract_pdf_cover_jpeg_if_raster_indexed(
    path: &Path,
    index: &PdfFileIndex,
    page_nodes: &[PdfPageNodeInfo],
    file: Option<&mut File>,
) -> Option<Vec<u8>> {
    extract_pdf_cover_jpeg_if_raster_indexed_with_hayro(path, index, page_nodes, file).0
}

/// Cover helper for `pdf_kfx::inspect_pdf_with_cover`: extracts page 0 as JPEG only
/// when page 0 actually contains raster image content (never rasterizes plain text-only PDFs).
pub fn extract_pdf_cover_jpeg_if_raster(_path: &Path, data: &[u8]) -> Option<Vec<u8>> {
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
        let first_info = page_nodes.first()?;
        let first_node = PageNodeEntry::from(first_info);
        analyze_page_node(&first_node, &mut src)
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
    let hayro_bytes = Arc::new(PdfBackingBytes::Owned(
        shared_arc.unwrap_or_else(|| Arc::new(data.to_vec())),
    ));
    if let Ok(pdf) = parse_hayro_pdf(hayro_bytes) {
        let cache = RenderCache::new();
        if let Ok(rgb) = render_page_hayro_rgb(&pdf, 0, COVER_TARGET_MAX_DIM, &cache) {
            return normalize_cover_rgb(rgb, COVER_TARGET_MAX_DIM);
        }
    }
    try_extract_largest_image_best_effort_output(&page0, &mut stream_src)
        .and_then(|out| normalize_cover_output(out, COVER_TARGET_MAX_DIM))
}
