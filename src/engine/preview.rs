use crate::{
    engine::{
        archives::{
            CbtArchiveIndex, ComicArchiveKind, detect_comic_archive_kind, inspect_cbr_or_cb7,
            natural_cmp_path, read_cbr_or_cb7_sample_page, safe_relative_archive_path,
        },
        filters::{
            apply_gamma_rgb, clean_comic_scan_rgb, crop_page_margins, erase_rainbow_rgb,
            resize_rgb_fast, sharpen_rgb,
        },
        images::{
            dither_1bit_atkinson_rgb_in_place, encode_opaque_jpeg_rgb,
            has_highlights_for_scan_cleanup, image_paths, into_flatten_to_rgb,
            is_bw_page_for_model, is_pdf_path, is_suitable_for_1bit_bw_rgb,
            target_dimensions_for_model,
        },
        panels::{PanelRect, detect_panels_from_image},
        pdf_comic::{PdfComicDocument, PdfPageOutput},
        spread_stitch::{analyze_spread_seam_rgb, stitch_spread_halves_rgb},
    },
    settings::{ComicPanelMode, ComicSharpen, KindleModel},
};
use anyhow::{Context, Result, bail};
use image::{DynamicImage, ImageDecoder as _, ImageReader, Rgb, RgbImage, metadata::Orientation};
use pic_scale::ResamplingFunction;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{Cursor, Read as _},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, PoisonError},
    time::UNIX_EPOCH,
};

const PDF_PREVIEW_TARGET_MAX_EDGE: u32 = 1400;

type PreviewCacheKey = (PathBuf, u64, u128);

enum CachedPreviewSource {
    Folder(Vec<PathBuf>),
    Cbz {
        entries: Vec<String>,
        archive: Box<zip::ZipArchive<File>>,
    },
    Cbt {
        entries: Vec<String>,
        index: CbtArchiveIndex,
        file: File,
    },
    Pdf {
        doc: Arc<PdfComicDocument>,
        page_count: usize,
    },
    CbrCb7 {
        entries: Vec<String>,
    },
}

impl CachedPreviewSource {
    fn len(&self) -> usize {
        match self {
            Self::Folder(paths) => paths.len(),
            Self::Cbz { entries, .. } | Self::Cbt { entries, .. } | Self::CbrCb7 { entries } => {
                entries.len()
            }
            Self::Pdf { page_count, .. } => *page_count,
        }
    }
}

struct CachedDecodedPage {
    page_index: usize,
    image: Arc<RgbImage>,
    orig_w: u32,
    orig_h: u32,
    pdf_target_max_edge: u32,
    page_file_stamp: Option<(u64, u128)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PreviewFilterKey {
    page_index: usize,
    apply_filters: bool,
    compress: bool,
    crop_margins: bool,
    auto_stitch_spreads: bool,
    rtl_for_stitch: bool,
    clean_scans: bool,
    one_bit_bw: bool,
    rainbow_eraser: bool,
    auto_contrast: bool,
    comic_sharpen: ComicSharpen,
    comic_gamma_pct: u16,
    kindle_model: KindleModel,
}

impl PreviewFilterKey {
    fn from_req(page_index: usize, req: &ComicPreviewRequest) -> Self {
        Self {
            page_index,
            apply_filters: req.apply_filters,
            compress: req.compress,
            crop_margins: req.crop_margins,
            auto_stitch_spreads: req.auto_stitch_spreads,
            rtl_for_stitch: req.auto_stitch_spreads && req.rtl,
            clean_scans: req.clean_scans,
            one_bit_bw: req.one_bit_bw,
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

struct CachedFilteredPage {
    source_image_ptr: usize,
    filter_key: PreviewFilterKey,
    orig_w: u32,
    orig_h: u32,
    stitched_with_page: Option<usize>,
    /// Pre-scaled 720px-max preview RGB canvas (zero re-filter and zero re-resize on overlay toggle).
    scaled_canvas: Arc<RgbImage>,
    /// Full-resolution filtered image (kept lazily for Guided View panel detection if panel mode toggles).
    filtered_rgb: Arc<RgbImage>,
    /// Cached Guided View panels for `(panel_mode, rtl)`.
    cached_panels: Option<(ComicPanelMode, bool, Vec<PanelRect>)>,
}

struct PreviewCache {
    key: PreviewCacheKey,
    source: CachedPreviewSource,
    last_page: Option<CachedDecodedPage>,
    last_filtered: Option<CachedFilteredPage>,
}

struct LoadedPreviewPage {
    image: Arc<RgbImage>,
    orig_w: u32,
    orig_h: u32,
    total_pages: usize,
    page_index: usize,
}

static PREVIEW_CACHE: OnceLock<Mutex<Option<PreviewCache>>> = OnceLock::new();

fn preview_cache() -> &'static Mutex<Option<PreviewCache>> {
    PREVIEW_CACHE.get_or_init(|| Mutex::new(None))
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ComicPreviewRequest {
    pub page_index: usize,
    pub rtl: bool,
    pub panel_mode: ComicPanelMode,
    pub crop_margins: bool,
    #[serde(default)]
    pub auto_stitch_spreads: bool,
    pub rainbow_eraser: bool,
    #[serde(default = "default_true")]
    pub clean_scans: bool,
    #[serde(default)]
    pub one_bit_bw: bool,
    pub auto_contrast: bool,
    pub comic_sharpen: ComicSharpen,
    pub comic_gamma_pct: u16,
    pub kindle_model: KindleModel,
    pub compress: bool,
    pub apply_filters: bool,
    pub show_panel_boxes: bool,
}

impl Default for ComicPreviewRequest {
    fn default() -> Self {
        Self {
            page_index: 0,
            rtl: false,
            panel_mode: ComicPanelMode::default(),
            crop_margins: false,
            auto_stitch_spreads: false,
            rainbow_eraser: false,
            clean_scans: true,
            one_bit_bw: false,
            auto_contrast: false,
            comic_sharpen: ComicSharpen::Off,
            comic_gamma_pct: 100,
            kindle_model: KindleModel::Auto,
            compress: true,
            apply_filters: true,
            show_panel_boxes: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ComicPreviewOutput {
    pub page_index: usize,
    pub total_pages: usize,
    /// When `auto_stitch_spreads` detected a split spread involving `page_index`, carries the
    /// 0-based index of the paired neighbor page so the UI can display `"Stitched with p. N"`.
    pub stitched_with_page: Option<usize>,
    #[cfg(test)]
    pub panel_count: usize,
    pub preview_jpeg: Vec<u8>,
}

/// Render an in-app live preview of a single comic page with optional margin crop,
/// rainbow eraser, auto-contrast stretch, and numbered Guided View / Virtual Panel overlay boxes!
pub fn render_comic_page_preview(
    source: &Path,
    req: &ComicPreviewRequest,
) -> Result<ComicPreviewOutput> {
    let loaded = load_comic_page_rgb(source, req.page_index, PDF_PREVIEW_TARGET_MAX_EDGE)?;
    if loaded.orig_w == 0 || loaded.orig_h == 0 {
        bail!("Comic page has zero dimensions.");
    }
    let total_pages = loaded.total_pages;
    let clamped_idx = loaded.page_index;
    let source_image_ptr = Arc::as_ptr(&loaded.image) as usize;
    let filter_key = PreviewFilterKey::from_req(clamped_idx, req);
    let need_panels = (req.show_panel_boxes || cfg!(test)) && req.panel_mode != ComicPanelMode::Off;

    // Fast path: reuse cached filtered canvas & panel boxes when toggling `show_panel_boxes`
    // or switching `panel_mode` / `rtl` on the same decoded page + filter parameters.
    let cached_hit = {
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
                    .filter(|(pm, rtl, _)| *pm == req.panel_mode && *rtl == req.rtl)
                    .map(|(_, _, p)| p.clone());
                (
                    f.orig_w,
                    f.orig_h,
                    f.stitched_with_page,
                    Arc::clone(&f.scaled_canvas),
                    Arc::clone(&f.filtered_rgb),
                    panels_hit,
                )
            })
    };

    let (orig_w, orig_h, stitched_with_page, mut canvas, panels) = if let Some((
        orig_w,
        orig_h,
        stitched_with_page,
        scaled_canvas,
        filtered_rgb,
        panels_hit,
    )) = cached_hit
    {
        let panels = if !need_panels {
            Vec::new()
        } else if let Some(p) = panels_hit {
            p
        } else {
            let computed = match req.panel_mode {
                ComicPanelMode::GuidedView => {
                    let dyn_img = DynamicImage::ImageRgb8((*filtered_rgb).clone());
                    let analysis = detect_panels_from_image(&dyn_img, req.rtl);
                    if analysis.panels.is_empty() {
                        virtual_quadrants(orig_w, orig_h, req.rtl)
                    } else {
                        analysis.panels.into_iter().map(|p| p.rect).collect()
                    }
                }
                ComicPanelMode::VirtualPanels => virtual_quadrants(orig_w, orig_h, req.rtl),
                ComicPanelMode::Off => Vec::new(),
            };
            let mut guard = preview_cache()
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(f) = guard.as_mut().and_then(|c| c.last_filtered.as_mut())
                && f.source_image_ptr == source_image_ptr
                && f.filter_key == filter_key
            {
                f.cached_panels = Some((req.panel_mode, req.rtl, computed.clone()));
            }
            computed
        };
        (
            orig_w,
            orig_h,
            stitched_with_page,
            (*scaled_canvas).clone(),
            panels,
        )
    } else {
        let mut rgb = (*loaded.image).clone();
        let mut stitched_with_page: Option<usize> = None;

        if req.apply_filters && req.auto_stitch_spreads && clamped_idx > 0 {
            // Check next page first (`(cur, cur+1)`), then previous page (`(cur-1, cur)`)
            // so previewing either half of a split double-page spread shows the stitched spread.
            if clamped_idx + 1 < total_pages
                && let Ok(next_loaded) =
                    load_comic_page_rgb(source, clamped_idx + 1, PDF_PREVIEW_TARGET_MAX_EDGE)
                && analyze_spread_seam_rgb(&rgb, &next_loaded.image, req.rtl).should_stitch
            {
                rgb = stitch_spread_halves_rgb(&rgb, &next_loaded.image, req.rtl);
                stitched_with_page = Some(clamped_idx + 1);
            } else if clamped_idx >= 2
                && let Ok(prev_loaded) =
                    load_comic_page_rgb(source, clamped_idx - 1, PDF_PREVIEW_TARGET_MAX_EDGE)
                && analyze_spread_seam_rgb(&prev_loaded.image, &rgb, req.rtl).should_stitch
            {
                rgb = stitch_spread_halves_rgb(&prev_loaded.image, &rgb, req.rtl);
                stitched_with_page = Some(clamped_idx - 1);
            }
        }

        let mut page_is_bw = false;
        if req.apply_filters {
            let is_cover = clamped_idx == 0;
            let effective_gamma = if req.comic_gamma_pct == 0 {
                100
            } else {
                req.comic_gamma_pct
            };
            if req.compress && req.crop_margins && !is_cover {
                let (out, _) = crop_page_margins(rgb);
                rgb = out;
            }
            if req.compress
                && let Some((nw, nh)) =
                    target_dimensions_for_model(rgb.width(), rgb.height(), req.kindle_model)
            {
                rgb = resize_rgb_fast(&rgb, nw, nh, ResamplingFunction::CatmullRom);
            }
            if req.compress && req.clean_scans && has_highlights_for_scan_cleanup(&rgb) {
                clean_comic_scan_rgb(&mut rgb, is_cover);
            }
            let bw = req.compress
                && !is_cover
                && is_bw_page_for_model(&rgb, req.kindle_model.is_color());
            page_is_bw = bw;
            if bw {
                let raw: &mut [u8] = rgb.as_mut();
                for px in raw.as_chunks_mut::<3>().0 {
                    let [r, g, b] = *px;
                    let y = if r == g && g == b {
                        r
                    } else {
                        ((77u16 * u16::from(r)
                            + 150u16 * u16::from(g)
                            + 29u16 * u16::from(b)
                            + 128)
                            >> 8) as u8
                    };
                    px[0] = y;
                    px[1] = y;
                    px[2] = y;
                }
            }
            if req.compress && req.rainbow_eraser && !is_cover {
                erase_rainbow_rgb(&mut rgb);
            }
            if req.auto_contrast && !req.clean_scans {
                apply_preview_auto_contrast(&mut rgb);
            }
            if effective_gamma != 100 {
                apply_gamma_rgb(&mut rgb, effective_gamma);
            }
            if req.comic_sharpen != ComicSharpen::Off {
                sharpen_rgb(&mut rgb, req.comic_sharpen.amount());
            }
        }

        let orig_w = rgb.width().max(1);
        let orig_h = rgb.height().max(1);

        // Detect panels using the exact same production algorithm as KFX output without cloning `rgb`.
        // Skip hidden panel detection in production when panel boxes are not being drawn.
        let panels: Vec<PanelRect> = if need_panels {
            match req.panel_mode {
                ComicPanelMode::GuidedView => {
                    let dyn_img = DynamicImage::ImageRgb8(rgb);
                    let analysis = detect_panels_from_image(&dyn_img, req.rtl);
                    let DynamicImage::ImageRgb8(back) = dyn_img else {
                        unreachable!()
                    };
                    rgb = back;
                    if analysis.panels.is_empty() {
                        virtual_quadrants(orig_w, orig_h, req.rtl)
                    } else {
                        analysis.panels.into_iter().map(|p| p.rect).collect()
                    }
                }
                ComicPanelMode::VirtualPanels => virtual_quadrants(orig_w, orig_h, req.rtl),
                ComicPanelMode::Off => Vec::new(),
            }
        } else {
            Vec::new()
        };

        if req.apply_filters
            && req.compress
            && req.one_bit_bw
            && page_is_bw
            && is_suitable_for_1bit_bw_rgb(&rgb)
        {
            dither_1bit_atkinson_rgb_in_place(&mut rgb);
        }

        // Scale down to a snappy UI preview size (max 720px on longest edge) before drawing crisp boxes
        let max_edge = 720u32;
        let (pw, ph) = if orig_w.max(orig_h) > max_edge {
            let scale = max_edge as f64 / orig_w.max(orig_h) as f64;
            (
                ((orig_w as f64 * scale).round() as u32).max(1),
                ((orig_h as f64 * scale).round() as u32).max(1),
            )
        } else {
            (orig_w, orig_h)
        };
        let scaled = if (pw, ph) != (orig_w, orig_h) {
            resize_rgb_fast(&rgb, pw, ph, ResamplingFunction::Bilinear)
        } else {
            rgb.clone()
        };
        let scaled_arc = Arc::new(scaled);
        let filtered_arc = Arc::new(rgb);
        {
            let mut guard = preview_cache()
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(cache) = guard.as_mut() {
                cache.last_filtered = Some(CachedFilteredPage {
                    source_image_ptr,
                    filter_key,
                    orig_w,
                    orig_h,
                    stitched_with_page,
                    scaled_canvas: Arc::clone(&scaled_arc),
                    filtered_rgb: filtered_arc,
                    cached_panels: need_panels.then(|| (req.panel_mode, req.rtl, panels.clone())),
                });
            }
        }
        (
            orig_w,
            orig_h,
            stitched_with_page,
            (*scaled_arc).clone(),
            panels,
        )
    };
    let (pw, ph) = canvas.dimensions();

    if req.show_panel_boxes && !panels.is_empty() {
        let sx = pw as f64 / orig_w as f64;
        let sy = ph as f64 / orig_h as f64;
        const PALETTE: [Rgb<u8>; 6] = [
            Rgb([37, 99, 235]),  // royal blue
            Rgb([16, 185, 129]), // emerald
            Rgb([245, 158, 11]), // amber
            Rgb([236, 72, 153]), // pink
            Rgb([139, 92, 246]), // violet
            Rgb([14, 165, 233]), // sky
        ];
        for (idx, rect) in panels.iter().enumerate() {
            let x0 = ((rect.x as f64 * sx).round() as u32).min(pw.saturating_sub(1));
            let y0 = ((rect.y as f64 * sy).round() as u32).min(ph.saturating_sub(1));
            let rw = ((rect.width as f64 * sx).round() as u32).max(2);
            let rh = ((rect.height as f64 * sy).round() as u32).max(2);
            let x1 = (x0 + rw).min(pw).saturating_sub(1);
            let y1 = (y0 + rh).min(ph).saturating_sub(1);
            let color = PALETTE[idx % PALETTE.len()];
            draw_box_outline(&mut canvas, x0, y0, x1, y1, 3, color);
            draw_number_badge(&mut canvas, x0 + 5, y0 + 5, idx + 1, color);
        }
    }

    let preview_jpeg = encode_opaque_jpeg_rgb(&canvas, 86)?;
    Ok(ComicPreviewOutput {
        page_index: clamped_idx,
        total_pages,
        stitched_with_page,
        #[cfg(test)]
        panel_count: panels.len(),
        preview_jpeg,
    })
}

/// Extract a single comic page (from a folder, CBZ, CBT, CBR, or CB7) as a quality-90
/// opaque RGB cover JPEG, downscaled proportionally to at most `1200×1800` if larger.
pub fn extract_comic_page_as_cover_jpeg(source: &Path, page_index: usize) -> Result<Vec<u8>> {
    const MAX_COVER_W: u32 = 1200;
    const MAX_COVER_H: u32 = 1800;

    let loaded = load_comic_page_rgb(source, page_index, PDF_PREVIEW_TARGET_MAX_EDGE)?;
    let (w, h) = (loaded.orig_w, loaded.orig_h);
    if w == 0 || h == 0 {
        bail!("Comic page has zero dimensions.");
    }
    if w > MAX_COVER_W || h > MAX_COVER_H {
        let sx = MAX_COVER_W as f64 / w as f64;
        let sy = MAX_COVER_H as f64 / h as f64;
        let scale = sx.min(sy);
        let nw = ((w as f64 * scale).round() as u32).clamp(1, MAX_COVER_W);
        let nh = ((h as f64 * scale).round() as u32).clamp(1, MAX_COVER_H);
        let resized = resize_rgb_fast(&loaded.image, nw, nh, ResamplingFunction::Lanczos3);
        encode_opaque_jpeg_rgb(&resized, 90)
    } else {
        encode_opaque_jpeg_rgb(&loaded.image, 90)
    }
}

fn has_supported_image_ext(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        ext.eq_ignore_ascii_case("jpg")
            || ext.eq_ignore_ascii_case("jpeg")
            || ext.eq_ignore_ascii_case("png")
            || ext.eq_ignore_ascii_case("webp")
            || ext.eq_ignore_ascii_case("gif")
    })
}

fn file_stamp(path: &Path) -> Result<(u64, u128)> {
    let meta = fs::metadata(path)
        .with_context(|| format!("Couldn't inspect comic source {}", path.display()))?;
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Ok((meta.len(), mtime_nanos))
}

fn decode_image_bytes_to_rgb(raw_bytes: &[u8]) -> Result<RgbImage> {
    if let Some(rgb) = crate::engine::images::try_decode_simple_jpeg_rgb(raw_bytes)
        && rgb.width() > 0
        && rgb.height() > 0
    {
        return Ok(rgb);
    }
    let reader = ImageReader::new(Cursor::new(raw_bytes))
        .with_guessed_format()
        .context("Couldn't detect comic page image format.")?;
    let mut decoder = reader
        .into_decoder()
        .context("Couldn't decode comic page.")?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut decoded = DynamicImage::from_decoder(decoder).context("Couldn't decode comic page.")?;
    if orientation != Orientation::NoTransforms {
        decoded.apply_orientation(orientation);
    }
    let rgb = into_flatten_to_rgb(decoded);
    if rgb.width() == 0 || rgb.height() == 0 {
        bail!("Comic page has zero dimensions.");
    }
    Ok(rgb)
}

fn decode_pdf_page_to_rgb(
    doc: &PdfComicDocument,
    page_index: usize,
    target_max_edge: u32,
) -> Result<RgbImage> {
    let mut session = doc.new_worker_session()?;
    let rgb = match doc.extract_page_output(page_index, target_max_edge, &mut session)? {
        PdfPageOutput::RawJpeg(bytes) => decode_image_bytes_to_rgb(&bytes)?,
        PdfPageOutput::Rgb(rgb) => rgb,
    };
    if rgb.width() == 0 || rgb.height() == 0 {
        bail!("Comic page has zero dimensions.");
    }
    Ok(rgb)
}

fn read_cbz_entry_from_archive(
    archive: &mut zip::ZipArchive<File>,
    entry_name: &str,
) -> Result<Vec<u8>> {
    let mut entry = archive
        .by_name(entry_name)
        .with_context(|| format!("Couldn't read {entry_name} from comic archive."))?;
    let mut buf = Vec::with_capacity(entry.size().min(64 * 1024 * 1024) as usize);
    entry.read_to_end(&mut buf)?;
    Ok(buf)
}

fn open_preview_source(source: &Path) -> Result<(CachedPreviewSource, Option<Vec<u8>>)> {
    if is_pdf_path(source) {
        let doc = Arc::new(PdfComicDocument::open_lazy(source)?);
        let page_count = doc.page_count();
        if page_count == 0 {
            bail!("No comic pages found in that PDF.");
        }
        return Ok((CachedPreviewSource::Pdf { doc, page_count }, None));
    }

    match detect_comic_archive_kind(source) {
        Some(ComicArchiveKind::Cbz) => {
            let file = File::open(source)
                .with_context(|| format!("Couldn't open CBZ archive {}", source.display()))?;
            let archive = zip::ZipArchive::new(file)
                .with_context(|| format!("Couldn't read CBZ archive {}", source.display()))?;
            let mut entries = Vec::new();
            for i in 0..archive.len() {
                let Some(Ok(raw_name)) = archive.name_for_index(i) else {
                    continue;
                };
                if raw_name.ends_with('/') || raw_name.ends_with('\\') {
                    continue;
                }
                if safe_relative_archive_path(&raw_name).is_none() {
                    continue;
                }
                if !has_supported_image_ext(&raw_name) {
                    continue;
                }
                entries.push(raw_name.into_owned());
            }
            if entries.is_empty() {
                bail!("No comic images found in that archive.");
            }
            entries.sort_by(|a, b| natural_cmp_path(a, b));
            Ok((
                CachedPreviewSource::Cbz {
                    entries,
                    archive: Box::new(archive),
                },
                None,
            ))
        }
        Some(ComicArchiveKind::Cbt) => {
            let index = CbtArchiveIndex::open(source)?;
            let entries = index.image_entries()?;
            if entries.is_empty() {
                bail!("No comic images found in that archive.");
            }
            let file = File::open(source)
                .with_context(|| format!("Couldn't open CBT archive {}", source.display()))?;
            Ok((
                CachedPreviewSource::Cbt {
                    entries,
                    index,
                    file,
                },
                None,
            ))
        }
        Some(ComicArchiveKind::Cbr | ComicArchiveKind::Cb7) => {
            let inspected = inspect_cbr_or_cb7(source)?;
            if inspected.entries.is_empty() {
                bail!("No comic images found in that archive.");
            }
            Ok((
                CachedPreviewSource::CbrCb7 {
                    entries: inspected.entries,
                },
                inspected.first_image_bytes,
            ))
        }
        None => {
            let paths = image_paths(source)?;
            if paths.is_empty() {
                bail!("No comic images found in that folder.");
            }
            Ok((CachedPreviewSource::Folder(paths), None))
        }
    }
}

fn load_comic_page_rgb(
    source: &Path,
    page_index: usize,
    pdf_target_max_edge: u32,
) -> Result<LoadedPreviewPage> {
    let effective_source: PathBuf =
        if source.is_dir() && crate::engine::calibre::is_calibre_book_folder(source) {
            if let Ok(cal) = crate::engine::calibre::parse_calibre_book_folder(source) {
                cal.primary_file
            } else {
                source.to_path_buf()
            }
        } else {
            source.to_path_buf()
        };

    let (file_len, mtime_nanos) = file_stamp(&effective_source)?;
    let key: PreviewCacheKey = (effective_source.clone(), file_len, mtime_nanos);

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

    let plan = {
        let mut guard = preview_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(cache) = guard.as_mut()
            && cache.key == key
        {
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
                PageFetchPlan::Hit(LoadedPreviewPage {
                    image: Arc::clone(&last.image),
                    orig_w: last.orig_w,
                    orig_h: last.orig_h,
                    total_pages,
                    page_index: idx,
                })
            } else {
                match &mut cache.source {
                    CachedPreviewSource::Folder(paths) => PageFetchPlan::FolderFile {
                        path: paths[idx].clone(),
                        total_pages,
                        page_index: idx,
                        stamp: folder_stamp.unwrap_or((0, 0)),
                    },
                    CachedPreviewSource::Cbz { entries, archive } => {
                        let bytes = read_cbz_entry_from_archive(archive, &entries[idx])?;
                        PageFetchPlan::RawBytes {
                            bytes,
                            total_pages,
                            page_index: idx,
                        }
                    }
                    CachedPreviewSource::Cbt {
                        entries,
                        index,
                        file,
                    } => {
                        let bytes = index.read_entry_with_file(file, &entries[idx])?;
                        PageFetchPlan::RawBytes {
                            bytes,
                            total_pages,
                            page_index: idx,
                        }
                    }
                    CachedPreviewSource::Pdf { doc, page_count } => PageFetchPlan::PdfPage {
                        doc: Arc::clone(doc),
                        total_pages: *page_count,
                        page_index: idx,
                    },
                    CachedPreviewSource::CbrCb7 { entries } => PageFetchPlan::CbrCb7Entry {
                        entry_name: entries[idx].clone(),
                        total_pages,
                        page_index: idx,
                    },
                }
            }
        } else {
            PageFetchPlan::Miss
        }
    };

    match plan {
        PageFetchPlan::Hit(loaded) => Ok(loaded),
        PageFetchPlan::Miss => {
            let (mut new_source, first_image_bytes) = open_preview_source(&effective_source)?;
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
                    let bytes = fs::read(&paths[idx])?;
                    decode_image_bytes_to_rgb(&bytes)?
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
                        read_cbr_or_cb7_sample_page(&effective_source, &entries[idx]).ok_or_else(
                            || anyhow::anyhow!("Couldn't read preview page from archive."),
                        )?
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
        PageFetchPlan::FolderFile {
            path,
            total_pages,
            page_index: idx,
            stamp,
        } => {
            let bytes = fs::read(&path)?;
            let rgb = decode_image_bytes_to_rgb(&bytes)?;
            let (orig_w, orig_h) = rgb.dimensions();
            let image = Arc::new(rgb);
            update_cached_page(
                &key,
                CachedDecodedPage {
                    page_index: idx,
                    image: Arc::clone(&image),
                    orig_w,
                    orig_h,
                    pdf_target_max_edge: 0,
                    page_file_stamp: Some(stamp),
                },
            );
            Ok(LoadedPreviewPage {
                image,
                orig_w,
                orig_h,
                total_pages,
                page_index: idx,
            })
        }
        PageFetchPlan::RawBytes {
            bytes,
            total_pages,
            page_index: idx,
        } => {
            let rgb = decode_image_bytes_to_rgb(&bytes)?;
            let (orig_w, orig_h) = rgb.dimensions();
            let image = Arc::new(rgb);
            update_cached_page(
                &key,
                CachedDecodedPage {
                    page_index: idx,
                    image: Arc::clone(&image),
                    orig_w,
                    orig_h,
                    pdf_target_max_edge: 0,
                    page_file_stamp: None,
                },
            );
            Ok(LoadedPreviewPage {
                image,
                orig_w,
                orig_h,
                total_pages,
                page_index: idx,
            })
        }
        PageFetchPlan::PdfPage {
            doc,
            total_pages,
            page_index: idx,
        } => {
            let rgb = decode_pdf_page_to_rgb(&doc, idx, pdf_target_max_edge)?;
            let (orig_w, orig_h) = rgb.dimensions();
            let image = Arc::new(rgb);
            update_cached_page(
                &key,
                CachedDecodedPage {
                    page_index: idx,
                    image: Arc::clone(&image),
                    orig_w,
                    orig_h,
                    pdf_target_max_edge,
                    page_file_stamp: None,
                },
            );
            Ok(LoadedPreviewPage {
                image,
                orig_w,
                orig_h,
                total_pages,
                page_index: idx,
            })
        }
        PageFetchPlan::CbrCb7Entry {
            entry_name,
            total_pages,
            page_index: idx,
        } => {
            let bytes = read_cbr_or_cb7_sample_page(&effective_source, &entry_name)
                .ok_or_else(|| anyhow::anyhow!("Couldn't read preview page from archive."))?;
            let rgb = decode_image_bytes_to_rgb(&bytes)?;
            let (orig_w, orig_h) = rgb.dimensions();
            let image = Arc::new(rgb);
            update_cached_page(
                &key,
                CachedDecodedPage {
                    page_index: idx,
                    image: Arc::clone(&image),
                    orig_w,
                    orig_h,
                    pdf_target_max_edge: 0,
                    page_file_stamp: None,
                },
            );
            Ok(LoadedPreviewPage {
                image,
                orig_w,
                orig_h,
                total_pages,
                page_index: idx,
            })
        }
    }
}

fn update_cached_page(key: &PreviewCacheKey, page: CachedDecodedPage) {
    let mut guard = preview_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(cache) = guard.as_mut()
        && &cache.key == key
    {
        cache.last_page = Some(page);
        cache.last_filtered = None;
    }
}

fn virtual_quadrants(w: u32, h: u32, rtl: bool) -> Vec<PanelRect> {
    let hw = (w / 2).max(1);
    let hh = (h / 2).max(1);
    let rw = w.saturating_sub(hw).max(1);
    let bh = h.saturating_sub(hh).max(1);
    if rtl {
        vec![
            PanelRect {
                x: hw,
                y: 0,
                width: rw,
                height: hh,
            },
            PanelRect {
                x: 0,
                y: 0,
                width: hw,
                height: hh,
            },
            PanelRect {
                x: hw,
                y: hh,
                width: rw,
                height: bh,
            },
            PanelRect {
                x: 0,
                y: hh,
                width: hw,
                height: bh,
            },
        ]
    } else {
        vec![
            PanelRect {
                x: 0,
                y: 0,
                width: hw,
                height: hh,
            },
            PanelRect {
                x: hw,
                y: 0,
                width: rw,
                height: hh,
            },
            PanelRect {
                x: 0,
                y: hh,
                width: hw,
                height: bh,
            },
            PanelRect {
                x: hw,
                y: hh,
                width: rw,
                height: bh,
            },
        ]
    }
}

fn apply_preview_auto_contrast(rgb: &mut RgbImage) {
    let mut hist = [0u64; 256];
    let raw: &mut [u8] = rgb.as_mut();
    for &[r, g, b] in raw.as_chunks::<3>().0 {
        let luma = ((r as u32 * 77 + g as u32 * 150 + b as u32 * 29) >> 8) as usize;
        hist[luma] += 1;
    }
    let total = (rgb.width() as u64) * (rgb.height() as u64);
    if total == 0 {
        return;
    }
    let lo_target = total / 50; // 2%
    let hi_target = total - total / 50; // 98%
    let mut acc = 0u64;
    let mut lo = 0u8;
    let mut hi = 255u8;
    for (v, &c) in hist.iter().enumerate() {
        acc += c;
        if acc >= lo_target {
            lo = v as u8;
            break;
        }
    }
    acc = 0;
    for (v, &c) in hist.iter().enumerate() {
        acc += c;
        if acc >= hi_target {
            hi = v as u8;
            break;
        }
    }
    if hi <= lo.saturating_add(16) {
        return;
    }
    let span = (hi - lo) as f32;
    let mut lut = [0u8; 256];
    for (v, slot) in lut.iter_mut().enumerate() {
        let scaled = ((v as f32 - lo as f32) / span * 255.0).clamp(0.0, 255.0);
        *slot = scaled.round() as u8;
    }
    let raw: &mut [u8] = rgb.as_mut();
    for ch in raw {
        *ch = lut[*ch as usize];
    }
}

fn draw_box_outline(
    img: &mut RgbImage,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    thick: u32,
    color: Rgb<u8>,
) {
    let (w, h) = img.dimensions();
    let blend = |img: &mut RgbImage, x: u32, y: u32, c: Rgb<u8>| {
        if x < w && y < h {
            let dst = img.get_pixel_mut(x, y);
            dst.0[0] = ((dst.0[0] as u16 + c.0[0] as u16 * 3) / 4) as u8;
            dst.0[1] = ((dst.0[1] as u16 + c.0[1] as u16 * 3) / 4) as u8;
            dst.0[2] = ((dst.0[2] as u16 + c.0[2] as u16 * 3) / 4) as u8;
        }
    };
    for t in 0..thick {
        for x in x0..=x1 {
            blend(img, x, y0.saturating_add(t), color);
            blend(img, x, y1.saturating_sub(t), color);
        }
        for y in y0..=y1 {
            blend(img, x0.saturating_add(t), y, color);
            blend(img, x1.saturating_sub(t), y, color);
        }
    }
}

fn draw_number_badge(img: &mut RgbImage, bx: u32, by: u32, num: usize, bg: Rgb<u8>) {
    const DIGITS: [[u8; 5]; 10] = [
        [0b111, 0b101, 0b101, 0b101, 0b111], // 0
        [0b010, 0b110, 0b010, 0b010, 0b111], // 1
        [0b111, 0b001, 0b111, 0b100, 0b111], // 2
        [0b111, 0b001, 0b111, 0b001, 0b111], // 3
        [0b101, 0b101, 0b111, 0b001, 0b001], // 4
        [0b111, 0b100, 0b111, 0b001, 0b111], // 5
        [0b111, 0b100, 0b111, 0b101, 0b111], // 6
        [0b111, 0b001, 0b010, 0b010, 0b010], // 7
        [0b111, 0b101, 0b111, 0b101, 0b111], // 8
        [0b111, 0b101, 0b111, 0b001, 0b111], // 9
    ];
    let text = num.to_string();
    let scale = 2u32;
    let char_w = 4 * scale;
    let pad = 4u32;
    let bw = text.len() as u32 * char_w + pad * 2;
    let bh = 5 * scale + pad * 2;
    let (w, h) = img.dimensions();
    for dy in 0..bh {
        for dx in 0..bw {
            if bx + dx < w && by + dy < h {
                img.put_pixel(bx + dx, by + dy, bg);
            }
        }
    }
    for (ci, ch) in text.chars().enumerate() {
        let Some(d) = ch.to_digit(10) else {
            continue;
        };
        let glyph = DIGITS[d as usize];
        let gx = bx + pad + ci as u32 * char_w;
        let gy = by + pad;
        for (row_idx, &bits) in glyph.iter().enumerate() {
            for col in 0..3u32 {
                if (bits >> (2 - col)) & 1 != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = gx + col * scale + sx;
                            let py = gy + row_idx as u32 * scale + sy;
                            if px < w && py < h {
                                img.put_pixel(px, py, Rgb([255, 255, 255]));
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn renders_guided_view_panel_overlay_preview_jpeg() {
        let dir = std::env::temp_dir().join(format!("kt-preview-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        // Draw a crisp 4-panel comic page on white canvas
        let mut page = RgbImage::from_pixel(800, 1200, Rgb([255, 255, 255]));
        for (px, py, pw, ph, col) in [
            (40u32, 40u32, 340u32, 540u32, Rgb([120, 120, 120])),
            (420, 40, 340, 540, Rgb([90, 90, 90])),
            (40, 620, 340, 540, Rgb([100, 100, 100])),
            (420, 620, 340, 540, Rgb([80, 80, 80])),
        ] {
            for y in py..py + ph {
                for x in px..px + pw {
                    let border = x < px + 5 || x >= px + pw - 5 || y < py + 5 || y >= py + ph - 5;
                    page.put_pixel(x, y, if border { Rgb([10, 10, 10]) } else { col });
                }
            }
        }
        let jpg = encode_opaque_jpeg_rgb(&page, 90).unwrap();
        fs::write(dir.join("001.jpg"), &jpg).unwrap();

        let out = render_comic_page_preview(
            &dir,
            &ComicPreviewRequest {
                page_index: 0,
                rtl: true,
                panel_mode: ComicPanelMode::GuidedView,
                crop_margins: false,
                rainbow_eraser: false,
                auto_contrast: true,
                apply_filters: true,
                show_panel_boxes: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(out.total_pages, 1);
        assert_eq!(out.panel_count, 4);
        assert!(out.preview_jpeg.starts_with(&[0xFF, 0xD8, 0xFF]));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn preview_applies_gamma_and_sharpen_only_when_filters_enabled() {
        let dir = std::env::temp_dir().join(format!("kt-preview-filt-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let page = RgbImage::from_fn(200, 200, |x, _| {
            if x < 100 {
                Rgb([90, 90, 90])
            } else {
                Rgb([190, 190, 190])
            }
        });
        fs::write(
            dir.join("001.jpg"),
            encode_opaque_jpeg_rgb(&page, 92).unwrap(),
        )
        .unwrap();

        let base = render_comic_page_preview(
            &dir,
            &ComicPreviewRequest {
                panel_mode: ComicPanelMode::Off,
                apply_filters: true,
                ..Default::default()
            },
        )
        .unwrap();
        let darkened = render_comic_page_preview(
            &dir,
            &ComicPreviewRequest {
                panel_mode: ComicPanelMode::Off,
                comic_gamma_pct: 70,
                apply_filters: true,
                ..Default::default()
            },
        )
        .unwrap();
        let unfiltered = render_comic_page_preview(
            &dir,
            &ComicPreviewRequest {
                panel_mode: ComicPanelMode::Off,
                comic_gamma_pct: 70,
                comic_sharpen: ComicSharpen::Crisp,
                apply_filters: false,
                ..Default::default()
            },
        )
        .unwrap();
        let sharpened = render_comic_page_preview(
            &dir,
            &ComicPreviewRequest {
                panel_mode: ComicPanelMode::Off,
                comic_sharpen: ComicSharpen::Crisp,
                apply_filters: true,
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(base.preview_jpeg, unfiltered.preview_jpeg);
        assert_ne!(base.preview_jpeg, darkened.preview_jpeg);
        assert_ne!(base.preview_jpeg, sharpened.preview_jpeg);

        let base_img = image::load_from_memory(&base.preview_jpeg)
            .unwrap()
            .into_rgb8();
        let dark_img = image::load_from_memory(&darkened.preview_jpeg)
            .unwrap()
            .into_rgb8();
        assert!(dark_img.get_pixel(20, 100).0[0] < base_img.get_pixel(20, 100).0[0]);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn extracts_comic_page_as_cover_jpeg_from_folder_and_cbz() {
        use image::{ImageFormat, Rgba, RgbaImage};
        use std::io::Write as _;

        let dir = std::env::temp_dir().join(format!("kt-cover-pick-{}", Uuid::new_v4()));
        let folder = dir.join("comic-folder");
        fs::create_dir_all(&folder).unwrap();

        // Page 0: oversized 1600×2400 JPEG -> must downscale to 1200×1800
        let big = RgbImage::from_pixel(1600, 2400, Rgb([210, 60, 40]));
        let big_jpg = encode_opaque_jpeg_rgb(&big, 85).unwrap();
        fs::write(folder.join("001.jpg"), &big_jpg).unwrap();

        // Page 1: transparent 400×600 PNG -> must flatten to opaque RGB JPEG at 400×600
        let small_png = RgbaImage::from_pixel(400, 600, Rgba([40, 160, 220, 128]));
        small_png
            .save_with_format(folder.join("002.png"), ImageFormat::Png)
            .unwrap();

        let cover0 = extract_comic_page_as_cover_jpeg(&folder, 0).unwrap();
        assert!(cover0.starts_with(&[0xFF, 0xD8, 0xFF]));
        let img0 = image::load_from_memory(&cover0).unwrap();
        assert_eq!((img0.width(), img0.height()), (1200, 1800));

        let cover1 = extract_comic_page_as_cover_jpeg(&folder, 1).unwrap();
        assert!(cover1.starts_with(&[0xFF, 0xD8, 0xFF]));
        let img1 = image::load_from_memory(&cover1).unwrap().into_rgb8();
        assert_eq!((img1.width(), img1.height()), (400, 600));
        // Semi-transparent blue blended over white background
        assert!(img1.get_pixel(200, 300).0[0] > 100);

        // Also verify picking page 1 from a CBZ archive
        let cbz = dir.join("sample.cbz");
        {
            let f = fs::File::create(&cbz).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            z.start_file("001.jpg", opts).unwrap();
            z.write_all(&big_jpg).unwrap();
            z.start_file("002.jpg", opts).unwrap();
            let p2 =
                encode_opaque_jpeg_rgb(&RgbImage::from_pixel(500, 750, Rgb([30, 190, 80])), 90)
                    .unwrap();
            z.write_all(&p2).unwrap();
            z.finish().unwrap();
        }
        let cbz_cov = extract_comic_page_as_cover_jpeg(&cbz, 1).unwrap();
        let cbz_img = image::load_from_memory(&cbz_cov).unwrap().into_rgb8();
        assert_eq!((cbz_img.width(), cbz_img.height()), (500, 750));
        assert!(cbz_img.get_pixel(250, 375).0[1] > 150);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn preview_cache_handles_slider_tweaks_page_flips_and_lut_auto_contrast() {
        use std::io::Write as _;

        // Verify 256-byte LUT auto-contrast matches exact percentile stretch
        let mut contrast_img = RgbImage::from_fn(100, 100, |x, _| {
            if x < 50 {
                Rgb([60, 60, 60])
            } else {
                Rgb([180, 180, 180])
            }
        });
        apply_preview_auto_contrast(&mut contrast_img);
        assert_eq!(contrast_img.get_pixel(10, 10).0, [0, 0, 0]);
        assert_eq!(contrast_img.get_pixel(90, 10).0, [255, 255, 255]);

        let dir = std::env::temp_dir().join(format!("kt-preview-cache-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let cbz = dir.join("cached.cbz");
        let p0 = encode_opaque_jpeg_rgb(&RgbImage::from_pixel(300, 400, Rgb([200, 60, 60])), 90)
            .unwrap();
        let p1 = encode_opaque_jpeg_rgb(&RgbImage::from_pixel(300, 400, Rgb([60, 180, 90])), 90)
            .unwrap();
        {
            let mut z = zip::ZipWriter::new(File::create(&cbz).unwrap());
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            z.start_file("001.jpg", opts).unwrap();
            z.write_all(&p0).unwrap();
            z.start_file("002.jpg", opts).unwrap();
            z.write_all(&p1).unwrap();
            z.finish().unwrap();
        }

        let r0_a = render_comic_page_preview(
            &cbz,
            &ComicPreviewRequest {
                page_index: 0,
                panel_mode: ComicPanelMode::Off,
                comic_gamma_pct: 100,
                ..Default::default()
            },
        )
        .unwrap();
        let r0_b = render_comic_page_preview(
            &cbz,
            &ComicPreviewRequest {
                page_index: 0,
                panel_mode: ComicPanelMode::Off,
                comic_gamma_pct: 75,
                ..Default::default()
            },
        )
        .unwrap();
        let r1 = render_comic_page_preview(
            &cbz,
            &ComicPreviewRequest {
                page_index: 1,
                panel_mode: ComicPanelMode::Off,
                comic_gamma_pct: 100,
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(r0_a.total_pages, 2);
        assert_eq!(r0_a.page_index, 0);
        assert_eq!(r1.page_index, 1);
        assert_ne!(r0_a.preview_jpeg, r0_b.preview_jpeg);
        assert_ne!(r0_a.preview_jpeg, r1.preview_jpeg);

        let _ = fs::remove_dir_all(dir);
    }
}
