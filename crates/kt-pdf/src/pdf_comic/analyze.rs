use super::{
    content::analyze_page_node,
    types::{ComicIndexSource, IndexedComicPage, PageNodeEntry, PdfComicAnalysis},
};
use crate::pdf_lowlevel::{
    PdfFileIndex, PdfObjectSource, PdfPageNodeInfo, PdfSliceIndex, collect_page_nodes_from_source,
    extract_pdf_string_field_from_source,
};
use anyhow::Result;
use std::{fs::File, path::Path};

/// Inspect a PDF file and classify whether it is a comic/manga PDF (e.g., Humble Bundle,
/// Image/Dark Horse/IDW/Kodansha/Viz PDFs) vs a standard text/academic/scanned-text PDF.
/// Uses the seeking random-access [`PdfFileIndex`] so large 500 MB–2 GB PDFs are never loaded into RAM.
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
    let page_nodes: Vec<PageNodeEntry> = collect_page_nodes_from_source(&mut src)
        .iter()
        .map(PageNodeEntry::from)
        .collect();
    Ok(analyze_comic_pages(&page_nodes, &mut src, Some(path)))
}

/// Fast variant operating on already-read PDF bytes + optional file path (for filename hints).
/// Uses seeking XRef parsing directly on `data` with automatic fallback to linear scanning.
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
    let page_nodes: Vec<PageNodeEntry> = collect_page_nodes_from_source(&mut src)
        .iter()
        .map(PageNodeEntry::from)
        .collect();
    Ok(analyze_comic_pages(&page_nodes, &mut src, path_hint))
}

/// Reuse an already-open [`PdfFileIndex`] and pre-walked `page_nodes` for single-pass
/// [`crate::pdf_kfx::inspect_pdf_full`]. Parallelizes per-page content stream analysis
/// across the up-to-10 sampled interior pages when `page_count >= 5`.
pub fn analyze_pdf_is_comic_indexed(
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
