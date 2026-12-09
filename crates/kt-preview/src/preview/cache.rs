use super::{
    ComicPreviewRequest,
    source::{
        CachedPreviewSource, decode_image_bytes_to_rgb, decode_pdf_page_to_rgb, file_stamp,
        open_preview_source, read_cbz_entry_from_archive,
    },
};
use anyhow::{Result, bail};
use image::RgbImage;
use kt_core::settings::{
    ColorProfile, ComicPanelMode, ComicSharpen, InkWeight, KindleModel, PreviewSoftProof,
};
use kt_media::{archives::read_cbr_or_cb7_sample_page, panels::PanelRect};
use kt_online::calibre::{is_calibre_book_folder, parse_calibre_book_folder};
use kt_pdf::pdf_comic::PdfComicDocument;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, PoisonError},
};

type PreviewCacheKey = (PathBuf, u64, u128);

struct CachedDecodedPage {
    page_index: usize,
    image: Arc<RgbImage>,
    orig_w: u32,
    orig_h: u32,
    pdf_target_max_edge: u32,
    page_file_stamp: Option<(u64, u128)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct PreviewFilterKey {
    page_index: usize,
    apply_filters: bool,
    compress: bool,
    crop_margins: bool,
    auto_stitch_spreads: bool,
    rtl_for_stitch: bool,
    clean_scans: bool,
    one_bit_bw: bool,
    four_bit_png: bool,
    smart_bw_compression: bool,
    ink_weight: InkWeight,
    color_profile: ColorProfile,
    local_contrast: bool,
    auto_deskew: bool,
    soft_proof: PreviewSoftProof,
    rainbow_eraser: bool,
    auto_contrast: bool,
    comic_sharpen: ComicSharpen,
    comic_gamma_pct: u16,
    kindle_model: KindleModel,
}

impl PreviewFilterKey {
    pub(super) fn from_req(page_index: usize, req: &ComicPreviewRequest) -> Self {
        Self {
            page_index,
            apply_filters: req.apply_filters,
            compress: req.compress,
            crop_margins: req.crop_margins,
            auto_stitch_spreads: req.auto_stitch_spreads,
            rtl_for_stitch: req.auto_stitch_spreads && req.rtl,
            clean_scans: req.clean_scans,
            one_bit_bw: req.one_bit_bw,
            four_bit_png: req.four_bit_png,
            smart_bw_compression: req.smart_bw_compression,
            ink_weight: req.ink_weight,
            color_profile: req.color_profile.resolve(req.kindle_model),
            local_contrast: req.local_contrast,
            auto_deskew: req.auto_deskew,
            soft_proof: req.soft_proof,
            rainbow_eraser: req.rainbow_eraser,
            auto_contrast: req.auto_contrast,
            comic_sharpen: req.comic_sharpen,
            comic_gamma_pct: if req.comic_gamma_pct == 0 {
                100
            } else {
                req.comic_gamma_pct
            },
            kindle_model: req.kindle_model,
        }
    }
}

pub(super) struct CachedFilteredPage {
    pub(super) source_image_ptr: usize,
    pub(super) filter_key: PreviewFilterKey,
    pub(super) orig_w: u32,
    pub(super) orig_h: u32,
    pub(super) stitched_with_page: Option<usize>,
    /// Pre-scaled 720px-max preview RGB canvas (zero re-filter and zero re-resize on overlay toggle).
    pub(super) scaled_canvas: Arc<RgbImage>,
    /// Full-resolution filtered image (kept lazily for Guided View panel detection if panel mode toggles).
    pub(super) filtered_rgb: Arc<RgbImage>,
    /// Cached Guided View panels for `(panel_mode, rtl)`.
    pub(super) cached_panels: Option<(ComicPanelMode, bool, Vec<PanelRect>)>,
}

pub(super) struct FilteredCacheHit {
    pub(super) orig_w: u32,
    pub(super) orig_h: u32,
    pub(super) stitched_with_page: Option<usize>,
    pub(super) scaled_canvas: Arc<RgbImage>,
    pub(super) filtered_rgb: Arc<RgbImage>,
    pub(super) panels_hit: Option<Vec<PanelRect>>,
}

struct PreviewCache {
    key: PreviewCacheKey,
    source: CachedPreviewSource,
    last_page: Option<CachedDecodedPage>,
    last_filtered: Option<CachedFilteredPage>,
}

pub(super) struct LoadedPreviewPage {
    pub(super) image: Arc<RgbImage>,
    pub(super) orig_w: u32,
    pub(super) orig_h: u32,
    pub(super) total_pages: usize,
    pub(super) page_index: usize,
}

static PREVIEW_CACHE: OnceLock<Mutex<Option<PreviewCache>>> = OnceLock::new();

fn preview_cache() -> &'static Mutex<Option<PreviewCache>> {
    PREVIEW_CACHE.get_or_init(|| Mutex::new(None))
}

pub(super) fn lookup_filtered_cache(
    source_image_ptr: usize,
    filter_key: PreviewFilterKey,
    panel_mode: ComicPanelMode,
    rtl: bool,
) -> Option<FilteredCacheHit> {
    let guard = preview_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    guard
        .as_ref()
        .and_then(|c| c.last_filtered.as_ref())
        .filter(|f| f.source_image_ptr == source_image_ptr && f.filter_key == filter_key)
        .map(|f| {
            let panels_hit = f
                .cached_panels
                .as_ref()
                .filter(|(pm, cached_rtl, _)| *pm == panel_mode && *cached_rtl == rtl)
                .map(|(_, _, p)| p.clone());
            FilteredCacheHit {
                orig_w: f.orig_w,
                orig_h: f.orig_h,
                stitched_with_page: f.stitched_with_page,
                scaled_canvas: Arc::clone(&f.scaled_canvas),
                filtered_rgb: Arc::clone(&f.filtered_rgb),
                panels_hit,
            }
        })
}

pub(super) fn update_cached_panels(
    source_image_ptr: usize,
    filter_key: PreviewFilterKey,
    panel_mode: ComicPanelMode,
    rtl: bool,
    panels: Vec<PanelRect>,
) {
    let mut guard = preview_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(f) = guard.as_mut().and_then(|c| c.last_filtered.as_mut())
        && f.source_image_ptr == source_image_ptr
        && f.filter_key == filter_key
    {
        f.cached_panels = Some((panel_mode, rtl, panels));
    }
}

pub(super) fn store_filtered_page(filtered: CachedFilteredPage) {
    let mut guard = preview_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(cache) = guard.as_mut() {
        cache.last_filtered = Some(filtered);
    }
}

enum PageFetchPlan {
    Hit(LoadedPreviewPage),
    FolderFile {
        path: PathBuf,
        total_pages: usize,
        page_index: usize,
        stamp: (u64, u128),
    },
    RawBytes {
        bytes: Vec<u8>,
        total_pages: usize,
        page_index: usize,
    },
    PdfPage {
        doc: Arc<PdfComicDocument>,
        total_pages: usize,
        page_index: usize,
    },
    CbrCb7Entry {
        entry_name: String,
        total_pages: usize,
        page_index: usize,
    },
    Miss,
}

fn plan_page_fetch(
    key: &PreviewCacheKey,
    page_index: usize,
    pdf_target_max_edge: u32,
) -> Result<PageFetchPlan> {
    let mut guard = preview_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let Some(cache) = guard.as_mut() else {
        return Ok(PageFetchPlan::Miss);
    };
    if &cache.key != key {
        return Ok(PageFetchPlan::Miss);
    }
    let total_pages = cache.source.len();
    if total_pages == 0 {
        bail!("No comic pages found in that source.");
    }
    let idx = page_index.min(total_pages - 1);
    let folder_stamp = match &cache.source {
        CachedPreviewSource::Folder(paths) => Some(file_stamp(&paths[idx])?),
        _ => None,
    };
    let is_pdf = matches!(cache.source, CachedPreviewSource::Pdf { .. });
    let expected_pdf_edge = if is_pdf { pdf_target_max_edge } else { 0 };

    if let Some(last) = cache.last_page.as_ref()
        && last.page_index == idx
        && last.pdf_target_max_edge == expected_pdf_edge
        && last.page_file_stamp == folder_stamp
    {
        return Ok(PageFetchPlan::Hit(LoadedPreviewPage {
            image: Arc::clone(&last.image),
            orig_w: last.orig_w,
            orig_h: last.orig_h,
            total_pages,
            page_index: idx,
        }));
    }

    match &mut cache.source {
        CachedPreviewSource::Folder(paths) => Ok(PageFetchPlan::FolderFile {
            path: paths[idx].clone(),
            total_pages,
            page_index: idx,
            stamp: folder_stamp.unwrap_or((0, 0)),
        }),
        CachedPreviewSource::Cbz { entries, archive } => {
            let bytes = read_cbz_entry_from_archive(archive, &entries[idx])?;
            Ok(PageFetchPlan::RawBytes {
                bytes,
                total_pages,
                page_index: idx,
            })
        }
        CachedPreviewSource::Cbt {
            entries,
            index,
            file,
        } => {
            let bytes = index.read_entry_with_file(file, &entries[idx])?;
            Ok(PageFetchPlan::RawBytes {
                bytes,
                total_pages,
                page_index: idx,
            })
        }
        CachedPreviewSource::Pdf { doc, page_count } => Ok(PageFetchPlan::PdfPage {
            doc: Arc::clone(doc),
            total_pages: *page_count,
            page_index: idx,
        }),
        CachedPreviewSource::CbrCb7 { entries } => Ok(PageFetchPlan::CbrCb7Entry {
            entry_name: entries[idx].clone(),
            total_pages,
            page_index: idx,
        }),
    }
}

pub(super) fn load_comic_page_rgb(
    source: &Path,
    page_index: usize,
    pdf_target_max_edge: u32,
) -> Result<LoadedPreviewPage> {
    let effective_source: PathBuf = if source.is_dir() && is_calibre_book_folder(source) {
        parse_calibre_book_folder(source)
            .map(|cal| cal.primary_file)
            .unwrap_or_else(|_| source.to_path_buf())
    } else {
        source.to_path_buf()
    };

    let (file_len, mtime_nanos) = file_stamp(&effective_source)?;
    let key: PreviewCacheKey = (effective_source.clone(), file_len, mtime_nanos);

    match plan_page_fetch(&key, page_index, pdf_target_max_edge)? {
        PageFetchPlan::Hit(loaded) => Ok(loaded),
        PageFetchPlan::Miss => {
            load_after_cache_miss(&effective_source, key, page_index, pdf_target_max_edge)
        }
        PageFetchPlan::FolderFile {
            path,
            total_pages,
            page_index: idx,
            stamp,
        } => {
            let rgb = decode_image_bytes_to_rgb(&fs::read(&path)?)?;
            Ok(finish_cached_page(
                &key,
                rgb,
                idx,
                total_pages,
                0,
                Some(stamp),
            ))
        }
        PageFetchPlan::RawBytes {
            bytes,
            total_pages,
            page_index: idx,
        } => {
            let rgb = decode_image_bytes_to_rgb(&bytes)?;
            Ok(finish_cached_page(&key, rgb, idx, total_pages, 0, None))
        }
        PageFetchPlan::PdfPage {
            doc,
            total_pages,
            page_index: idx,
        } => {
            let rgb = decode_pdf_page_to_rgb(&doc, idx, pdf_target_max_edge)?;
            Ok(finish_cached_page(
                &key,
                rgb,
                idx,
                total_pages,
                pdf_target_max_edge,
                None,
            ))
        }
        PageFetchPlan::CbrCb7Entry {
            entry_name,
            total_pages,
            page_index: idx,
        } => {
            let bytes = read_cbr_or_cb7_sample_page(&effective_source, &entry_name)
                .ok_or_else(|| anyhow::anyhow!("Couldn't read preview page from archive."))?;
            let rgb = decode_image_bytes_to_rgb(&bytes)?;
            Ok(finish_cached_page(&key, rgb, idx, total_pages, 0, None))
        }
    }
}

fn load_after_cache_miss(
    effective_source: &Path,
    key: PreviewCacheKey,
    page_index: usize,
    pdf_target_max_edge: u32,
) -> Result<LoadedPreviewPage> {
    let (mut new_source, first_image_bytes) = open_preview_source(effective_source)?;
    let total_pages = new_source.len();
    if total_pages == 0 {
        bail!("No comic pages found in that source.");
    }
    let idx = page_index.min(total_pages - 1);
    let mut page_file_stamp = None;
    let mut cached_pdf_edge = 0u32;

    let rgb = match &mut new_source {
        CachedPreviewSource::Folder(paths) => {
            page_file_stamp = Some(file_stamp(&paths[idx])?);
            decode_image_bytes_to_rgb(&fs::read(&paths[idx])?)?
        }
        CachedPreviewSource::Cbz { entries, archive } => {
            let bytes = read_cbz_entry_from_archive(archive, &entries[idx])?;
            decode_image_bytes_to_rgb(&bytes)?
        }
        CachedPreviewSource::Cbt {
            entries,
            index,
            file,
        } => {
            let bytes = index.read_entry_with_file(file, &entries[idx])?;
            decode_image_bytes_to_rgb(&bytes)?
        }
        CachedPreviewSource::Pdf { doc, .. } => {
            cached_pdf_edge = pdf_target_max_edge;
            decode_pdf_page_to_rgb(doc, idx, pdf_target_max_edge)?
        }
        CachedPreviewSource::CbrCb7 { entries } => {
            let bytes = if idx == 0
                && let Some(first) = first_image_bytes
            {
                first
            } else {
                read_cbr_or_cb7_sample_page(effective_source, &entries[idx])
                    .ok_or_else(|| anyhow::anyhow!("Couldn't read preview page from archive."))?
            };
            decode_image_bytes_to_rgb(&bytes)?
        }
    };

    let (orig_w, orig_h) = rgb.dimensions();
    let image = Arc::new(rgb);
    {
        let mut guard = preview_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = Some(PreviewCache {
            key,
            source: new_source,
            last_page: Some(CachedDecodedPage {
                page_index: idx,
                image: Arc::clone(&image),
                orig_w,
                orig_h,
                pdf_target_max_edge: cached_pdf_edge,
                page_file_stamp,
            }),
            last_filtered: None,
        });
    }
    Ok(LoadedPreviewPage {
        image,
        orig_w,
        orig_h,
        total_pages,
        page_index: idx,
    })
}

fn finish_cached_page(
    key: &PreviewCacheKey,
    rgb: RgbImage,
    page_index: usize,
    total_pages: usize,
    pdf_target_max_edge: u32,
    page_file_stamp: Option<(u64, u128)>,
) -> LoadedPreviewPage {
    let (orig_w, orig_h) = rgb.dimensions();
    let image = Arc::new(rgb);
    let mut guard = preview_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(cache) = guard.as_mut()
        && &cache.key == key
    {
        cache.last_page = Some(CachedDecodedPage {
            page_index,
            image: Arc::clone(&image),
            orig_w,
            orig_h,
            pdf_target_max_edge,
            page_file_stamp,
        });
        cache.last_filtered = None;
    }
    LoadedPreviewPage {
        image,
        orig_w,
        orig_h,
        total_pages,
        page_index,
    }
}
