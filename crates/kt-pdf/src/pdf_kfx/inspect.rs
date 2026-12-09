use crate::{
    pdf_comic::{
        PdfPageOutput, analyze_pdf_is_comic_indexed, extract_pdf_cover_jpeg_if_raster_indexed,
        extract_pdf_cover_jpeg_if_raster_indexed_with_hayro,
        extract_pdf_cover_output_if_raster_indexed_with_hayro,
    },
    pdf_lowlevel::{
        PdfDictIter, PdfFileIndex, PdfObjectSource, PdfOutlineItem, PdfPageBox, PdfPageNodeInfo,
        PdfSliceIndex, collect_first_page_node_from_source, collect_pages_and_nodes_from_source,
        extract_pdf_outlines_from_source, extract_pdf_string_from_raw, find_subslice,
        rfind_subslice, xref_io::RandomAccessBytes,
    },
};
use anyhow::{Result, bail};
use std::{
    fs::File,
    io::{Cursor, Read as _, Seek as _, SeekFrom},
    path::Path,
    sync::Arc,
};

#[derive(Clone, Debug)]
pub struct PdfMetadata {
    pub title: String,
    pub author: String,
    pub subject: String,
    pub page_count: usize,
    pub pages: Vec<PdfPageBox>,
    pub outlines: Vec<PdfOutlineItem>,
}

/// Alias for [`PdfMetadata`] used by single-pass [`PdfFullInspection`].
pub type PdfInfo = PdfMetadata;

/// Single-pass PDF inspection result combining structural metadata, comic/manga classification,
/// and optional cover JPEG without reading or parsing the PDF multiple times.
#[derive(Clone, Debug)]
pub struct PdfFullInspection {
    pub info: PdfInfo,
    pub is_comic: bool,
    pub cover_jpeg: Option<Vec<u8>>,
}

/// Single-pass PDF inspection optimized for desktop UI queueing (`books::inspect_source`):
/// returns the raw page-0 [`PdfPageOutput`] rendered at `400 px` max edge (for `280×400` UI
/// thumbnails, avoiding throwaway 960 px rasterization & JPEG encode->decode roundtrips) alongside
/// the reusable [`PdfFileIndex`], `page_nodes`, and lazy `hayro::Pdf`.
pub struct PdfUiInspection {
    pub info: PdfMetadata,
    pub is_comic: bool,
    pub cover: Option<PdfPageOutput>,
    pub index: PdfFileIndex,
    pub page_nodes: Vec<PdfPageNodeInfo>,
    pub parsed_hayro: Option<Arc<hayro::hayro_syntax::Pdf>>,
}

pub type IndexedPdfInspection = (
    PdfFullInspection,
    PdfFileIndex,
    Vec<PdfPageNodeInfo>,
    Option<Arc<hayro::hayro_syntax::Pdf>>,
);

pub fn inspect_pdf(path: &Path, fallback_title: &str) -> Result<PdfMetadata> {
    let index = PdfFileIndex::open(path)?;
    if index.is_encrypted() {
        bail!("Encrypted or DRM-protected PDFs are not supported.");
    }
    let mut file_opt = index.open_file_if_seeking()?;
    let mut reader = index.reader(file_opt.as_mut());
    inspect_pdf_from_source(&mut reader, fallback_title)
}

/// Single-pass PDF inspection returning both structural metadata and the optional embedded cover JPEG,
/// backed by the seeking random-access [`PdfFileIndex`].
pub fn inspect_pdf_with_cover(
    path: &Path,
    fallback_title: &str,
) -> Result<(PdfMetadata, Option<Vec<u8>>)> {
    let index = PdfFileIndex::open(path)?;
    if index.is_encrypted() {
        bail!("Encrypted or DRM-protected PDFs are not supported.");
    }
    let mut file_opt = index.open_file_if_seeking()?;
    let (meta, page_nodes) = {
        let mut reader = index.reader(file_opt.as_mut());
        inspect_pdf_and_nodes_from_source(&mut reader, fallback_title)?
    };
    let cover =
        extract_pdf_cover_jpeg_if_raster_indexed(path, &index, &page_nodes, file_opt.as_mut())
            .or_else(|| extract_first_embedded_jpeg_from_index(path, &index, 32 * 1024 * 1024));
    Ok((meta, cover))
}

pub fn inspect_pdf_for_ui(path: &Path) -> Result<PdfUiInspection> {
    let fallback_title = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .trim_end_matches(".fb2")
        .to_owned();
    let index = PdfFileIndex::open(path)?;
    if index.is_encrypted() {
        bail!("Encrypted or DRM-protected PDFs are not supported.");
    }
    let mut file_opt = index.open_file_if_seeking()?;
    let (info, page_nodes) = {
        let mut reader = index.reader(file_opt.as_mut());
        inspect_pdf_and_nodes_from_source(&mut reader, &fallback_title)?
    };
    let is_comic =
        analyze_pdf_is_comic_indexed(&index, &page_nodes, Some(path), file_opt.as_mut()).is_comic;
    let (mut cover, parsed_hayro) = extract_pdf_cover_output_if_raster_indexed_with_hayro(
        path,
        &index,
        &page_nodes,
        file_opt.as_mut(),
        400,
    );
    if cover.is_none()
        && index.file_len() <= 32 * 1024 * 1024
        && let Some(raw_jpg) =
            extract_first_embedded_jpeg_from_index(path, &index, 32 * 1024 * 1024)
    {
        cover = Some(PdfPageOutput::RawJpeg(raw_jpg));
    }
    Ok(PdfUiInspection {
        info,
        is_comic,
        cover,
        index,
        page_nodes,
        parsed_hayro,
    })
}

/// Single-pass full PDF inspection returning [`IndexedPdfInspection`].
pub fn inspect_pdf_full_with_index(path: &Path) -> Result<IndexedPdfInspection> {
    let fallback_title = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .trim_end_matches(".fb2")
        .to_owned();
    let index = PdfFileIndex::open(path)?;
    if index.is_encrypted() {
        bail!("Encrypted or DRM-protected PDFs are not supported.");
    }
    let mut file_opt = index.open_file_if_seeking()?;
    let (info, page_nodes) = {
        let mut reader = index.reader(file_opt.as_mut());
        inspect_pdf_and_nodes_from_source(&mut reader, &fallback_title)?
    };
    let is_comic =
        analyze_pdf_is_comic_indexed(&index, &page_nodes, Some(path), file_opt.as_mut()).is_comic;
    let (mut cover_jpeg, parsed_hayro) = extract_pdf_cover_jpeg_if_raster_indexed_with_hayro(
        path,
        &index,
        &page_nodes,
        file_opt.as_mut(),
    );
    if cover_jpeg.is_none() && index.file_len() <= 32 * 1024 * 1024 {
        cover_jpeg = extract_first_embedded_jpeg_from_index(path, &index, 32 * 1024 * 1024);
    }
    Ok((
        PdfFullInspection {
            info,
            is_comic,
            cover_jpeg,
        },
        index,
        page_nodes,
        parsed_hayro,
    ))
}

/// Single-pass full PDF inspection (metadata + comic classification + cover JPEG) backed by
/// the seeking [`PdfFileIndex`] so large 500 MB–2 GB PDFs are never read into RAM.
pub fn inspect_pdf_full(path: &Path) -> Result<PdfFullInspection> {
    Ok(inspect_pdf_full_with_index(path)?.0)
}

/// Pure-Rust PDF structural parser extracting `/Info` metadata, exact page tree `/MediaBox` +
/// `/CropBox` + `/Rotate` boxes, and `/Outlines` bookmarks while rejecting encrypted PDFs.
/// Uses random-access `startxref`/`xref`/XRef-stream parsing directly on `data` with automatic
/// fallback to linear scanning when `xref` is missing or corrupt.
pub fn parse_pdf_bytes(data: &[u8], fallback_title: &str) -> Result<PdfMetadata> {
    let mut index = PdfSliceIndex::from_bytes(data)?;
    if index.is_encrypted() {
        bail!("Encrypted or DRM-protected PDFs are not supported.");
    }
    inspect_pdf_from_source(&mut index, fallback_title)
}

fn inspect_pdf_from_source(
    src: &mut impl PdfObjectSource,
    fallback_title: &str,
) -> Result<PdfMetadata> {
    let (meta, _nodes) = inspect_pdf_and_nodes_from_source(src, fallback_title)?;
    Ok(meta)
}

pub(super) fn inspect_pdf_and_nodes_from_source(
    src: &mut impl PdfObjectSource,
    fallback_title: &str,
) -> Result<(PdfMetadata, Vec<PdfPageNodeInfo>)> {
    if src.is_encrypted() {
        bail!("Encrypted or DRM-protected PDFs are not supported.");
    }

    // Extract /Info metadata in a single dictionary pass.
    let mut title = String::new();
    let mut author = String::new();
    let mut subject = String::new();
    if let Some(info_num) = src.info_obj()
        && let Some(info_obj) = src.get_object(info_num)
    {
        let mut title_raw: Option<&str> = None;
        let mut author_raw: Option<&str> = None;
        let mut subject_raw: Option<&str> = None;
        for (k, v) in PdfDictIter::new(&info_obj.dict) {
            match k {
                "/Title" => title_raw = Some(v),
                "/Author" => author_raw = Some(v),
                "/Subject" => subject_raw = Some(v),
                _ => {}
            }
        }
        if let Some(raw) = title_raw
            && let Some(t) = extract_pdf_string_from_raw(raw, src)
        {
            title = t;
        }
        if let Some(raw) = author_raw
            && let Some(a) = extract_pdf_string_from_raw(raw, src)
        {
            author = a;
        }
        if let Some(raw) = subject_raw
            && let Some(s) = extract_pdf_string_from_raw(raw, src)
        {
            subject = s;
        }
    }
    if title.is_empty() {
        title = fallback_title.to_owned();
    }

    let (pages, page_nodes, page_obj_to_idx, catalog_num) =
        collect_pages_and_nodes_from_source(src);
    if pages.is_empty() {
        bail!("This PDF contains no readable pages.");
    }

    let outlines = extract_pdf_outlines_from_source(src, catalog_num, &page_obj_to_idx);
    let page_count = pages.len();
    Ok((
        PdfMetadata {
            title,
            author,
            subject,
            page_count,
            pages,
            outlines,
        },
        page_nodes,
    ))
}

/// Extract the cover image from a PDF (preferring page-0 raster cover extraction, with fallback
/// to the first full-size embedded JPEG stream) for library thumbnails and Kindle cover sidecars.
pub fn extract_pdf_cover_jpeg(pdf_path: &Path) -> Option<Vec<u8>> {
    let index = PdfFileIndex::open(pdf_path).ok()?;
    if index.is_encrypted() {
        return None;
    }
    let mut file_opt = index.open_file_if_seeking().ok()?;
    let first_node = {
        let mut reader = index.reader(file_opt.as_mut());
        collect_first_page_node_from_source(&mut reader)
    };
    let page_nodes: Vec<PdfPageNodeInfo> = match first_node {
        Some(n) => vec![n],
        None => {
            let mut reader = index.reader(file_opt.as_mut());
            let (_meta, nodes) = inspect_pdf_and_nodes_from_source(&mut reader, "").ok()?;
            nodes
        }
    };
    extract_pdf_cover_jpeg_if_raster_indexed(pdf_path, &index, &page_nodes, file_opt.as_mut())
        .or_else(|| extract_first_embedded_jpeg_from_index(pdf_path, &index, 32 * 1024 * 1024))
}

pub(super) fn extract_first_embedded_jpeg_from_index(
    pdf_path: &Path,
    index: &PdfFileIndex,
    max_scan_bytes: usize,
) -> Option<Vec<u8>> {
    if let Some(slice) = index.raw_bytes_slice() {
        return extract_first_embedded_jpeg(&slice[..slice.len().min(max_scan_bytes)]);
    }
    // Streaming chunked scan so huge multi-GB PDFs are never read into RAM.
    let mut file = File::open(pdf_path).ok()?;
    let file_len = index.file_len().min(max_scan_bytes as u64) as usize;
    if file_len < 512 {
        return None;
    }
    if file_len <= 4 * 1024 * 1024 {
        let mut buf = vec![0u8; file_len];
        file.read_exact(&mut buf).ok()?;
        return extract_first_embedded_jpeg(&buf);
    }
    const CHUNK: usize = 256 * 1024;
    let mut off = 0usize;
    let mut scanned_candidates = 0usize;
    let mut chunk = vec![0u8; CHUNK + 2];
    let mut carry = [0u8; 2];
    let mut carry_len = 0usize;
    while off < file_len && scanned_candidates < 24 {
        let to_read = CHUNK.min(file_len - off);
        chunk[..carry_len].copy_from_slice(&carry[..carry_len]);
        file.seek(SeekFrom::Start(off as u64)).ok()?;
        let n = (&mut file, file_len as u64)
            .read_at(off as u64, &mut chunk[carry_len..carry_len + to_read])
            .ok()?;
        if n == 0 {
            break;
        }
        let valid = &chunk[..carry_len + n];
        let mut search_pos = 0usize;
        while let Some(rel) = find_subslice(&valid[search_pos..], &[0xFF, 0xD8, 0xFF]) {
            let abs_start = (off - carry_len) + search_pos + rel;
            scanned_candidates += 1;
            let cand_max =
                (16 * 1024 * 1024).min(index.file_len().saturating_sub(abs_start as u64) as usize);
            if cand_max >= 512 {
                let hdr_len = cand_max.min(64 * 1024);
                let mut hdr = vec![0u8; hdr_len];
                if let Ok(hdr_n) = (&mut file, index.file_len()).read_at(abs_start as u64, &mut hdr)
                {
                    hdr.truncate(hdr_n);
                    let dim_ok = image::ImageReader::new(Cursor::new(&hdr))
                        .with_guessed_format()
                        .ok()
                        .and_then(|r| r.into_dimensions().ok())
                        .is_some_and(|(w, h)| w >= 120 && h >= 160);
                    if dim_ok {
                        if let Some((found, _)) = check_jpeg_candidate_at_start(&hdr) {
                            return Some(found);
                        }
                        if cand_max > hdr_len {
                            let mut probe = vec![0u8; cand_max];
                            if let Ok(read_n) =
                                (&mut file, index.file_len()).read_at(abs_start as u64, &mut probe)
                            {
                                probe.truncate(read_n);
                                if let Some((found, _)) = check_jpeg_candidate_at_start(&probe) {
                                    return Some(found);
                                }
                            }
                        }
                    }
                }
            }
            search_pos += rel + 3;
            if scanned_candidates >= 24 {
                break;
            }
        }
        carry_len = valid.len().min(2);
        carry[..carry_len].copy_from_slice(&valid[valid.len() - carry_len..]);
        off += n;
    }
    None
}

fn check_jpeg_candidate_at_start(search_slice: &[u8]) -> Option<(Vec<u8>, usize)> {
    let end_rel = find_subslice(search_slice, b"endstream")
        .and_then(|es| rfind_subslice(&search_slice[..es], &[0xFF, 0xD9]).map(|eoi| eoi + 2))
        .or_else(|| find_subslice(search_slice, &[0xFF, 0xD9]).map(|eoi| eoi + 2))?;
    if end_rel < 512 {
        return None;
    }
    let candidate = &search_slice[..end_rel];
    if let Ok(reader) = image::ImageReader::new(Cursor::new(candidate)).with_guessed_format()
        && let Ok((w, h)) = reader.into_dimensions()
        && w >= 120
        && h >= 160
    {
        return Some((candidate.to_vec(), end_rel));
    }
    None
}

fn extract_first_embedded_jpeg(data: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 0usize;
    let mut scanned = 0usize;
    while pos + 3 < data.len() && scanned < 24 {
        let Some(rel) = find_subslice(&data[pos..], &[0xFF, 0xD8, 0xFF]) else {
            break;
        };
        let start = pos + rel;
        scanned += 1;
        let max_end = (start + 16 * 1024 * 1024).min(data.len());
        let search_slice = &data[start..max_end];
        let end_rel = find_subslice(search_slice, b"endstream")
            .and_then(|es| rfind_subslice(&search_slice[..es], &[0xFF, 0xD9]).map(|eoi| eoi + 2))
            .or_else(|| find_subslice(search_slice, &[0xFF, 0xD9]).map(|eoi| eoi + 2));
        if let Some(len) = end_rel
            && len >= 512
        {
            let candidate = &data[start..start + len];
            if let Ok(reader) =
                image::ImageReader::new(Cursor::new(candidate)).with_guessed_format()
                && let Ok((w, h)) = reader.into_dimensions()
                && w >= 120
                && h >= 160
            {
                return Some(candidate.to_vec());
            }
            pos = start + len;
        } else {
            pos = start + 3;
        }
    }
    None
}
