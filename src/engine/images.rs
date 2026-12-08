use crate::{
    engine::{
        archives::{CbtArchiveIndex, PreparedArchiveStream, natural_cmp_path},
        filters::{
            apply_gamma_luma, apply_gamma_rgb, apply_spread_mode, apply_spread_mode_luma,
            clean_comic_scan_luma, clean_comic_scan_rgb_extract_luma, crop_page_margins,
            crop_page_margins_luma, erase_rainbow_luma, erase_rainbow_rgb, resize_gray_fast,
            resize_rgb_fast, sharpen_luma, sharpen_rgb, slice_webtoon_strip,
            slice_webtoon_strip_luma,
        },
        kfx_comic::{
            PrecomputedPageAssets, generate_hdv_tiles_from_luma, generate_hdv_tiles_from_rgb,
            generate_page_thumbnail_from_luma, generate_page_thumbnail_from_rgb,
        },
        panels::detect_panels_from_luma,
        pdf_comic::{PdfPageOutput, PdfWorkerSession},
        spread_stitch::{
            analyze_spread_seam_luma, analyze_spread_seam_rgb, stitch_spread_halves_luma,
            stitch_spread_halves_rgb,
        },
    },
    settings::{ComicSharpen, KindleModel, SpreadMode},
};
use anyhow::{Context, Result, bail};
use image::{
    ColorType as ImgColorType, DynamicImage, GrayImage, ImageDecoder, ImageFormat, ImageReader,
    RgbImage, metadata::Orientation,
};
use jpeg_encoder::SamplingFactor;
use pic_scale::ResamplingFunction;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    fs::{self, File},
    io::{BufWriter, Cursor, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    sync::{
        Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering},
        mpsc,
    },
    time::UNIX_EPOCH,
};
use zune_jpeg::{
    JpegDecoder,
    zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
};

const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif"];
pub(crate) const MAX_INFLIGHT_DECODE_BYTES: usize = 512 * 1024 * 1024;
pub const DEFAULT_SPOOL_THRESHOLD: u64 = 64 * 1024 * 1024;
pub const CANCELLED_ERROR_MARKER: &str = "Conversion cancelled.";

#[inline]
pub fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(AtomicOrdering::Relaxed))
}

#[inline]
pub fn check_cancelled(cancel: Option<&AtomicBool>) -> Result<()> {
    if is_cancelled(cancel) {
        bail!("{CANCELLED_ERROR_MARKER}");
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OriginalRecord {
    pub path: String,
    pub bytes: u64,
    #[serde(default)]
    pub mtime_nanos: u128,
}

/// Holds encoded image bytes either in RAM (under the spool threshold) or as a slice in a
/// temporary spool file so gigabyte-scale comics and EPUBs stay well within bounded RAM.
#[derive(Clone, Debug)]
pub enum MediaBlob {
    Memory(Vec<u8>),
    Spool {
        path: PathBuf,
        offset: u64,
        len: u64,
    },
}

impl Default for MediaBlob {
    fn default() -> Self {
        Self::Memory(Vec::new())
    }
}

impl MediaBlob {
    pub fn len(&self) -> u64 {
        match self {
            Self::Memory(b) => b.len() as u64,
            Self::Spool { len, .. } => *len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn read_bytes(&self) -> Result<Vec<u8>> {
        let mut cached = None;
        self.read_bytes_with_cache(&mut cached)
    }

    /// Read blob bytes while reusing an already-open spool `File` handle across calls,
    /// avoiding repeated `open()` syscalls when iterating hundreds of spooled pages.
    pub(crate) fn read_bytes_with_cache(
        &self,
        cached_file: &mut Option<(PathBuf, File)>,
    ) -> Result<Vec<u8>> {
        match self {
            Self::Memory(b) => Ok(b.clone()),
            Self::Spool { path, offset, len } => {
                let need_open = cached_file
                    .as_ref()
                    .is_none_or(|(p, _)| p.as_path() != path.as_path());
                if need_open {
                    let f = File::open(path)
                        .with_context(|| format!("Couldn't read spool file {}", path.display()))?;
                    *cached_file = Some((path.clone(), f));
                }
                let (_, f) = cached_file.as_mut().unwrap();
                f.seek(SeekFrom::Start(*offset))?;
                let size =
                    usize::try_from(*len).context("Media blob exceeds addressable memory")?;
                let mut buf = vec![0u8; size];
                f.read_exact(&mut buf)?;
                Ok(buf)
            }
        }
    }

    /// Borrow in-memory blob bytes without cloning, or read a spooled slice using a cached handle.
    pub(crate) fn read_cow_with_cache<'a>(
        &'a self,
        cached_file: &mut Option<(PathBuf, File)>,
    ) -> Result<Cow<'a, [u8]>> {
        match self {
            Self::Memory(b) => Ok(Cow::Borrowed(b.as_slice())),
            Self::Spool { .. } => Ok(Cow::Owned(self.read_bytes_with_cache(cached_file)?)),
        }
    }
}

/// Automatically spills encoded media blobs to a temporary file once buffered RAM exceeds
/// `threshold`, and removes the spool file on drop.
pub struct MediaSpool {
    path: PathBuf,
    threshold: u64,
    in_memory_bytes: u64,
    file: Option<BufWriter<File>>,
    written_offset: u64,
}

impl MediaSpool {
    pub fn new(path: PathBuf) -> Self {
        Self::with_threshold(path, DEFAULT_SPOOL_THRESHOLD)
    }

    pub fn with_threshold(path: PathBuf, threshold: u64) -> Self {
        Self {
            path,
            threshold,
            in_memory_bytes: 0,
            file: None,
            written_offset: 0,
        }
    }

    pub fn store(&mut self, data: Vec<u8>) -> Result<MediaBlob> {
        let len = data.len() as u64;
        if self.file.is_none() && self.in_memory_bytes.saturating_add(len) <= self.threshold {
            self.in_memory_bytes += len;
            return Ok(MediaBlob::Memory(data));
        }
        if self.file.is_none() {
            if let Some(parent) = self.path.parent() {
                fs::create_dir_all(parent)?;
            }
            let f = File::create(&self.path).with_context(|| {
                format!(
                    "Couldn't create temporary media spool {}",
                    self.path.display()
                )
            })?;
            self.file = Some(BufWriter::with_capacity(1024 * 1024, f));
        }
        let writer = self.file.as_mut().unwrap();
        let offset = self.written_offset;
        writer.write_all(&data)?;
        self.written_offset += len;
        Ok(MediaBlob::Spool {
            path: self.path.clone(),
            offset,
            len,
        })
    }

    pub fn flush(&mut self) -> Result<()> {
        if let Some(writer) = self.file.as_mut() {
            writer.flush()?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn spooled_bytes(&self) -> u64 {
        self.written_offset
    }
}

impl Drop for MediaSpool {
    fn drop(&mut self) {
        self.file = None;
        if self.path.exists() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[derive(Clone, Debug)]
pub struct PreparedPage {
    pub blob: MediaBlob,
    pub width: u32,
    pub height: u32,
    pub source_bytes: u64,
    pub bytes: u64,
    #[cfg_attr(not(test), allow(dead_code))]
    pub color: bool,
    pub format: String,
    #[cfg_attr(not(test), allow(dead_code))]
    pub psnr: f64,
    pub chapter: Option<String>,
    /// Original 0-based page index in the untrimmed comic source (for `ComicInfo.xml` mapping).
    pub source_page_index: usize,
    /// `true` when this page was produced by splitting a spread or slicing a webtoon strip.
    pub was_split: bool,
    /// `true` when this page was produced by slicing a tall vertical webtoon strip (`h/w >= 2.0`).
    pub was_webtoon_sliced: bool,
    /// `true` when the encoded/passthrough JPEG scan contains restart markers (`DRI`/`RST0..7`).
    pub has_rst_marker: bool,
}

/// Stage 2 derived assets to precompute directly inside Stage 1 while each page is already
/// decoded in memory (eliminating a full re-read + re-decode pass across the comic).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DerivedAssetRequest {
    pub thumbnails: bool,
    pub guided_view: bool,
    pub rtl: bool,
    pub hdv_tiles: bool,
    pub hdv_threshold: u32,
    pub hdv_tile_size: u32,
    pub hdv_tile_padding: u32,
}

impl DerivedAssetRequest {
    #[inline]
    pub(crate) fn effective_tile_size(self) -> u32 {
        if self.hdv_tile_size == 0 {
            512
        } else {
            self.hdv_tile_size.max(256)
        }
    }

    #[inline]
    pub(crate) fn needs_hdv_for(self, _index: usize, _sub_idx: usize, w: u32, h: u32) -> bool {
        let tile_edge = self.effective_tile_size();
        self.hdv_tiles
            && w.max(h) > self.hdv_threshold
            && (w.div_ceil(tile_edge) > 1 || h.div_ceil(tile_edge) > 1)
    }
}

#[derive(Clone, Debug)]
pub struct ImageOptions {
    pub compress: bool,
    pub direction: String,
    pub spread_mode: SpreadMode,
    pub auto_stitch_spreads: bool,
    pub chapter_starts: Vec<usize>,
    pub crop_margins: bool,
    pub slice_webtoons: bool,
    pub rainbow_eraser: bool,
    pub clean_scans: bool,
    pub one_bit_bw: bool,
    pub comic_sharpen: ComicSharpen,
    pub comic_gamma_pct: u16,
    pub kindle_model: KindleModel,
    pub trim_leading_pages: usize,
    pub trim_trailing_pages: usize,
    pub(crate) derived: DerivedAssetRequest,
}

impl Default for ImageOptions {
    fn default() -> Self {
        Self {
            compress: false,
            direction: "rtl".into(),
            spread_mode: SpreadMode::Keep,
            auto_stitch_spreads: false,
            chapter_starts: Vec::new(),
            crop_margins: false,
            slice_webtoons: false,
            rainbow_eraser: false,
            clean_scans: true,
            one_bit_bw: false,
            comic_sharpen: ComicSharpen::Off,
            comic_gamma_pct: 100,
            kindle_model: KindleModel::Auto,
            trim_leading_pages: 0,
            trim_trailing_pages: 0,
            derived: DerivedAssetRequest::default(),
        }
    }
}

/// Build a mapping from untrimmed 0-based source page index (`0..source_page_count`) to the
/// corresponding output page index in `pages` (accounting for trimmed, split, or stitched pages).
#[allow(dead_code)]
pub fn build_source_to_output_page_map(
    pages: &[PreparedPage],
    source_page_count: usize,
) -> Vec<usize> {
    if pages.is_empty() || source_page_count == 0 {
        return Vec::new();
    }
    let mut map = vec![0usize; source_page_count];
    let mut last_out = 0usize;
    let mut page_cursor = 0usize;
    for (src_idx, slot) in map.iter_mut().enumerate() {
        while page_cursor < pages.len() && pages[page_cursor].source_page_index <= src_idx {
            last_out = page_cursor;
            if pages[page_cursor].source_page_index == src_idx {
                break;
            }
            page_cursor += 1;
        }
        *slot = last_out;
    }
    map
}

/// Remap a single untrimmed 0-based `source_page_index` into its corresponding output page index
/// in `pages` (if a page was stitched into its predecessor, maps cleanly to that stitched spread).
#[allow(dead_code)]
pub fn remap_source_page_index(pages: &[PreparedPage], source_page_index: usize) -> Option<usize> {
    if pages.is_empty() {
        return None;
    }
    if let Some(exact) = pages
        .iter()
        .position(|p| p.source_page_index == source_page_index)
    {
        return Some(exact);
    }
    pages
        .iter()
        .rposition(|p| p.source_page_index < source_page_index)
}

/// Compute aspect-preserving target dimensions fitting `(w, h)` inside `(max_w, max_h)`.
pub(crate) fn fit_dimensions(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if w == 0 || h == 0 || max_w == 0 || max_h == 0 {
        return (w.min(max_w), h.min(max_h));
    }
    let sx = f64::from(max_w) / f64::from(w);
    let sy = f64::from(max_h) / f64::from(h);
    let scale = sx.min(sy);
    let tw = ((f64::from(w) * scale).round() as u32).clamp(1, max_w);
    let th = ((f64::from(h) * scale).round() as u32).clamp(1, max_h);
    (tw, th)
}

impl ImageOptions {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn simple(compress: bool) -> Self {
        Self {
            compress,
            ..Self::default()
        }
    }
}

/// Compute target downscale dimensions for `model` while preserving double-page landscape spreads
/// at 2× screen width and tall unsliced webtoon strips at screen width.
pub(crate) fn target_dimensions_for_model(
    w: u32,
    h: u32,
    model: KindleModel,
) -> Option<(u32, u32)> {
    if w == 0 || h == 0 {
        return None;
    }
    let (max_w, max_h) = model.dimensions();
    let is_spread = (w as f32) / (h as f32) >= 1.25;
    let is_tall_strip = (h as f32) / (w as f32) >= 2.5;
    let (box_w, box_h) = if is_spread {
        (max_w.saturating_mul(2), max_h)
    } else if is_tall_strip {
        (max_w, u32::from(u16::MAX))
    } else {
        (max_w, max_h)
    };
    if w <= box_w && h <= box_h {
        return None;
    }
    let sx = box_w as f64 / w as f64;
    let sy = box_h as f64 / h as f64;
    let scale = sx.min(sy);
    let nw = ((w as f64 * scale).round() as u32).clamp(1, box_w);
    let nh = ((h as f64 * scale).round() as u32).clamp(1, box_h);
    if (nw, nh) == (w, h) {
        None
    } else {
        Some((nw, nh))
    }
}

pub fn is_cbz(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cbz"))
}

pub fn is_pdf_path(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

pub fn is_comic_source(path: &Path) -> bool {
    path.is_dir() || is_cbz(path) || crate::engine::archives::is_supported_comic_archive(path)
}

fn has_image_ext_str(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| IMAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Zero-seek in-memory central directory scan returning `(sorted_image_entries, comic_info_entry)`.
pub(crate) fn cbz_scan_central_dir(
    archive: &zip::ZipArchive<File>,
) -> Result<(Vec<String>, Option<String>)> {
    let mut entries = Vec::new();
    let mut comic_info_name: Option<String> = None;
    for i in 0..archive.len() {
        let Some(Ok(raw_name)) = archive.name_for_index(i) else {
            continue;
        };
        if crate::engine::archives::safe_relative_archive_path(&raw_name).is_none() {
            continue;
        }
        let name = raw_name.replace('\\', "/");
        if comic_info_name.is_none()
            && name
                .rsplit('/')
                .next()
                .is_some_and(|f| f.eq_ignore_ascii_case("ComicInfo.xml"))
        {
            comic_info_name = Some(raw_name.into_owned());
            continue;
        }
        if has_image_ext_str(&name) {
            entries.push(raw_name.into_owned());
        }
    }
    if entries.is_empty() {
        bail!("This CBZ archive has no JPG, PNG, or WebP pages.");
    }
    entries.sort_by(|a, b| natural_cmp_path(a, b));
    Ok((entries, comic_info_name))
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn cbz_image_entries(path: &Path) -> Result<Vec<String>> {
    let file = File::open(path)
        .with_context(|| format!("Couldn't open CBZ archive {}", path.display()))?;
    let archive = zip::ZipArchive::new(file)
        .with_context(|| format!("Couldn't read CBZ archive {}", path.display()))?;
    Ok(cbz_scan_central_dir(&archive)?.0)
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn read_cbz_entry(path: &Path, entry_name: &str) -> Result<Vec<u8>> {
    let file = File::open(path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    let mut entry = archive.by_name(entry_name)?;
    let mut buf = Vec::with_capacity(entry.size().min(64 * 1024 * 1024) as usize);
    entry.read_to_end(&mut buf)?;
    Ok(buf)
}

/// Extract automatic chapter TOC markers from nested subfolder paths (e.g. `Chapter 01/001.jpg`,
/// `Chapter 02/001.jpg`). Strips a single common wrapper directory if present and emits a chapter
/// label on the first page of each chapter folder when at least 2 chapters (or 1 named chapter
/// following a root-level cover) exist.
pub fn extract_chapter_markers(rel_paths: &[String]) -> Vec<Option<String>> {
    let n = rel_paths.len();
    if n == 0 {
        return Vec::new();
    }
    let mut parts: Vec<Vec<&str>> = rel_paths
        .iter()
        .map(|p| p.split('/').filter(|s| !s.is_empty()).collect())
        .collect();

    // Strip a single shared top-level wrapper folder (common in downloaded CBZs)
    while parts.iter().all(|segs| segs.len() >= 2) {
        let first = parts[0][0];
        if parts.iter().all(|segs| segs[0] == first) {
            for segs in &mut parts {
                segs.remove(0);
            }
        } else {
            break;
        }
    }

    let folder_of: Vec<Option<String>> = parts
        .iter()
        .map(|segs| {
            if segs.len() >= 2 {
                Some(segs[..segs.len() - 1].join(" / "))
            } else {
                None
            }
        })
        .collect();

    let mut distinct_folders = Vec::new();
    for f in folder_of.iter().flatten() {
        if distinct_folders.last() != Some(f) {
            distinct_folders.push(f.clone());
        }
    }
    let has_root_cover = folder_of.first().is_some_and(Option::is_none);
    let meaningful =
        distinct_folders.len() >= 2 || (has_root_cover && !distinct_folders.is_empty());
    if !meaningful {
        return vec![None; n];
    }

    let mut markers = vec![None; n];
    let mut prev: Option<&str> = None;
    for (i, folder) in folder_of.iter().enumerate() {
        if let Some(name) = folder.as_deref()
            && prev != Some(name)
        {
            markers[i] = Some(name.to_owned());
            prev = Some(name);
        }
    }
    markers
}

fn is_hidden_relative(rel: &Path) -> bool {
    rel.components().any(|comp| match comp {
        Component::Normal(name) => name.to_string_lossy().starts_with('.'),
        _ => false,
    })
}

fn has_image_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| IMAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

fn collect_recursive(dir: &Path, root: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let rel = path.strip_prefix(root).unwrap_or(&path);
        if is_hidden_relative(rel) {
            continue;
        }
        let ftype = entry.file_type()?;
        if ftype.is_symlink() {
            let meta = fs::metadata(&path);
            match meta {
                Ok(m) if m.is_dir() => {
                    let canon = path.canonicalize()?;
                    if !canon.starts_with(root) {
                        bail!("An image links outside the selected folder.");
                    }
                    collect_recursive(&path, root, out)?;
                }
                Ok(m) if m.is_file() => {
                    if has_image_ext(&path) {
                        let resolved = path
                            .canonicalize()
                            .with_context(|| format!("Couldn't read {}", path.display()))?;
                        if !resolved.starts_with(root) {
                            bail!("An image links outside the selected folder.");
                        }
                        let norm = crate::platform::normalize_rel_path(rel);
                        out.push((norm, path));
                    }
                }
                Err(_) if has_image_ext(&path) => {
                    // Broken symlink: trigger the exact same canonicalize error as before.
                    let resolved = path
                        .canonicalize()
                        .with_context(|| format!("Couldn't read {}", path.display()))?;
                    if !resolved.starts_with(root) {
                        bail!("An image links outside the selected folder.");
                    }
                }
                _ => {}
            }
        } else if ftype.is_dir() {
            collect_recursive(&path, root, out)?;
        } else if ftype.is_file() && has_image_ext(&path) {
            let norm = crate::platform::normalize_rel_path(rel);
            out.push((norm, path));
        }
    }
    Ok(())
}

pub fn image_paths(folder: &Path) -> Result<Vec<PathBuf>> {
    let root = folder
        .canonicalize()
        .with_context(|| format!("Couldn't open folder {}", folder.display()))?;
    if !root.is_dir() {
        bail!("Selected source is not a folder.");
    }
    let mut keyed = Vec::new();
    collect_recursive(&root, &root, &mut keyed)?;
    if keyed.is_empty() {
        bail!("This folder has no JPG, PNG, or WebP pages.");
    }
    keyed.sort_by(|(ra, _), (rb, _)| natural_cmp_path(ra, rb));
    Ok(keyed.into_iter().map(|(_, p)| p).collect())
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

#[derive(Clone, Copy, Debug)]
pub struct PrepareStats {
    pub done: usize,
    pub total: usize,
    pub source_bytes: u64,
    pub output_bytes: u64,
}

/// Fast metadata-only source fingerprint using `(relative_path, size, mtime)`.
/// Avoids reading entire comic folders off disk just to check cache validity.
pub fn source_fingerprint(
    paths: &[PathBuf],
    root: &Path,
    settings_json: &str,
) -> Result<(String, Vec<OriginalRecord>)> {
    let mut hasher = Sha256::new();
    hasher.update(settings_json.as_bytes());
    let mut entries = Vec::with_capacity(paths.len());
    let mut scratch = Vec::with_capacity(128);

    for path in paths {
        let meta = fs::metadata(path)
            .with_context(|| format!("Couldn't stat source file {}", path.display()))?;
        let rel = crate::platform::normalize_rel_path(path.strip_prefix(root).unwrap_or(path));
        let mtime_nanos = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let record = OriginalRecord {
            path: rel,
            bytes: meta.len(),
            mtime_nanos,
        };
        scratch.clear();
        serde_json::to_writer(&mut scratch, &record)?;
        hasher.update(&scratch);
        entries.push(record);
    }
    Ok((hex::encode(hasher.finalize()), entries))
}

pub(crate) struct DecodeBudget {
    state: Mutex<(usize, usize)>,
    cond: Condvar,
    limit: usize,
}

pub(crate) struct DecodePermit<'a> {
    budget: &'a DecodeBudget,
    bytes: usize,
}

impl Drop for DecodePermit<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.budget.state.lock() {
            guard.0 = guard.0.saturating_sub(self.bytes);
            guard.1 = guard.1.saturating_sub(1);
            self.budget.cond.notify_all();
        }
    }
}

impl DecodeBudget {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new((0, 0)),
            cond: Condvar::new(),
            limit,
        }
    }

    pub(crate) fn acquire(&self, bytes: usize) -> DecodePermit<'_> {
        let mut guard = self.state.lock().unwrap();
        // Always allow at least 1 active decode so a single huge image never deadlocks.
        while guard.1 > 0 && guard.0.saturating_add(bytes) > self.limit {
            guard = self.cond.wait(guard).unwrap();
        }
        guard.0 = guard.0.saturating_add(bytes);
        guard.1 += 1;
        DecodePermit {
            budget: self,
            bytes,
        }
    }
}

#[derive(Clone, Debug)]
struct PassthroughSourceRef {
    path: PathBuf,
    offset: u64,
    len: u64,
}

fn store_or_passthrough_blob(
    bytes: Vec<u8>,
    passthrough_ref: Option<&PassthroughSourceRef>,
    spool: Option<&Mutex<MediaSpool>>,
    allow_zero_copy: bool,
) -> Result<MediaBlob> {
    if allow_zero_copy
        && spool.is_some()
        && let Some(src_ref) = passthrough_ref
    {
        drop(bytes);
        return Ok(MediaBlob::Spool {
            path: src_ref.path.clone(),
            offset: src_ref.offset,
            len: src_ref.len,
        });
    }
    if let Some(spool_lock) = spool {
        spool_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Media spool lock poisoned."))?
            .store(bytes)
    } else {
        Ok(MediaBlob::Memory(bytes))
    }
}

fn compute_derived_from_luma(
    luma: &[u8],
    width: u32,
    height: u32,
    index: usize,
    sub_idx: usize,
    derived: DerivedAssetRequest,
    spool: Option<&Mutex<MediaSpool>>,
) -> PrecomputedPageAssets {
    let thumbnail_jpeg = if derived.thumbnails {
        generate_page_thumbnail_from_luma(luma, width, height, spool)
    } else {
        None
    };
    let panels = if derived.guided_view {
        Some(detect_panels_from_luma(luma, width, height, derived.rtl))
    } else {
        None
    };
    let hdv_tiles = if derived.needs_hdv_for(index, sub_idx, width, height) {
        let tile_edge = derived.effective_tile_size();
        generate_hdv_tiles_from_luma(
            luma,
            width,
            height,
            tile_edge,
            tile_edge,
            derived.hdv_tile_padding,
            spool,
        )
    } else {
        None
    };
    PrecomputedPageAssets {
        thumbnail_jpeg,
        panels,
        hdv_tiles,
    }
}

fn compute_derived_from_rgb(
    rgb: &RgbImage,
    index: usize,
    sub_idx: usize,
    derived: DerivedAssetRequest,
    spool: Option<&Mutex<MediaSpool>>,
) -> PrecomputedPageAssets {
    let (width, height) = rgb.dimensions();
    let thumbnail_jpeg = if derived.thumbnails {
        generate_page_thumbnail_from_rgb(rgb, spool)
    } else {
        None
    };
    let panels = if derived.guided_view {
        let luma = rgb_to_luma(rgb);
        Some(detect_panels_from_luma(&luma, width, height, derived.rtl))
    } else {
        None
    };
    let hdv_tiles = if derived.needs_hdv_for(index, sub_idx, width, height) {
        let tile_edge = derived.effective_tile_size();
        generate_hdv_tiles_from_rgb(rgb, tile_edge, tile_edge, derived.hdv_tile_padding, spool)
    } else {
        None
    };
    PrecomputedPageAssets {
        thumbnail_jpeg,
        panels,
        hdv_tiles,
    }
}

struct LumaSubpageCtx<'a> {
    index: usize,
    sub_idx: usize,
    width: u32,
    height: u32,
    source_bytes: Option<u64>,
    chapter: Option<String>,
    source_page_index: usize,
    was_split: bool,
    was_webtoon_sliced: bool,
    options: &'a ImageOptions,
    cleaned_scan: bool,
    resized: bool,
    apply_rainbow: bool,
    needs_gamma: bool,
    needs_sharpen: bool,
    orig_is_l8: bool,
    passthrough_ref: Option<&'a PassthroughSourceRef>,
    label: &'a Path,
    spool: Option<&'a Mutex<MediaSpool>>,
}

fn finish_luma_subpage(
    mut luma: Vec<u8>,
    ctx: LumaSubpageCtx<'_>,
    original_opt: &mut Option<Vec<u8>>,
    decode_buf: &mut Vec<u8>,
) -> Result<(PreparedPage, PrecomputedPageAssets)> {
    let LumaSubpageCtx {
        index,
        sub_idx,
        width,
        height,
        source_bytes,
        chapter,
        source_page_index,
        was_split,
        was_webtoon_sliced,
        options,
        cleaned_scan,
        resized,
        apply_rainbow,
        needs_gamma,
        needs_sharpen,
        orig_is_l8,
        passthrough_ref,
        label,
        spool,
    } = ctx;

    if apply_rainbow {
        erase_rainbow_luma(&mut luma, width, height);
    }
    if needs_gamma || needs_sharpen {
        let mut gray =
            GrayImage::from_raw(width, height, luma).expect("luma buffer matches image dimensions");
        if needs_gamma {
            apply_gamma_luma(&mut gray, options.comic_gamma_pct);
        }
        if needs_sharpen {
            sharpen_luma(&mut gray, options.comic_sharpen.amount());
        }
        luma = gray.into_raw();
    }

    let try_one_bit = options.compress
        && options.one_bit_bw
        && !(index == 0 && sub_idx == 0)
        && is_suitable_for_1bit_bw(&luma);
    let mut pending_one_bit_png: Option<Vec<u8>> = None;

    if try_one_bit {
        let png_bytes = encode_1bit_atkinson_png(&luma, width, height)?;
        let orig_passthrough_len = if !cleaned_scan
            && !apply_rainbow
            && !resized
            && !needs_gamma
            && !needs_sharpen
            && orig_is_l8
            && !options.derived.needs_hdv_for(index, sub_idx, width, height)
        {
            original_opt
                .as_ref()
                .filter(|o| is_baseline_jpeg(o))
                .map(|o| o.len())
        } else {
            None
        };
        let passthrough_beats_png = orig_passthrough_len.is_some_and(|orig_len| {
            png_bytes.len().saturating_mul(100) > orig_len.saturating_mul(90)
        });
        if !passthrough_beats_png {
            let pixel_count = u64::from(width).saturating_mul(u64::from(height));
            if (png_bytes.len() as u64).saturating_mul(12) < pixel_count {
                // Clearly smaller than quality-80+ grayscale JPEG or HDV JPEG tiles — build
                // thumbnails & Guided View panels from the 8-bit luma, skipping HDV tiling.
                let mut derived_no_hdv = options.derived;
                derived_no_hdv.hdv_tiles = false;
                let pre = compute_derived_from_luma(
                    &luma,
                    width,
                    height,
                    index,
                    sub_idx,
                    derived_no_hdv,
                    spool,
                );
                drop(luma);
                let _ = original_opt.take();
                let out_len = png_bytes.len() as u64;
                let blob = store_or_passthrough_blob(png_bytes, None, spool, false)?;
                return Ok((
                    PreparedPage {
                        blob,
                        width,
                        height,
                        source_bytes: source_bytes.unwrap_or(out_len),
                        bytes: out_len,
                        color: false,
                        format: "png".into(),
                        psnr: 99.0,
                        chapter,
                        source_page_index,
                        was_split,
                        was_webtoon_sliced,
                        has_rst_marker: false,
                    },
                    pre,
                ));
            }
            pending_one_bit_png = Some(png_bytes);
        }
    }

    let mut pre =
        compute_derived_from_luma(&luma, width, height, index, sub_idx, options.derived, spool);

    if let Some(ref tiled) = pre.hdv_tiles {
        let out_len = tiled.total_bytes();
        if let Some(png_bytes) = pending_one_bit_png.take()
            && (png_bytes.len() as u64).saturating_mul(100) <= out_len.saturating_mul(90)
        {
            pre.hdv_tiles = None;
            drop(luma);
            let _ = original_opt.take();
            let png_len = png_bytes.len() as u64;
            let blob = store_or_passthrough_blob(png_bytes, None, spool, false)?;
            return Ok((
                PreparedPage {
                    blob,
                    width,
                    height,
                    source_bytes: source_bytes.unwrap_or(png_len),
                    bytes: png_len,
                    color: false,
                    format: "png".into(),
                    psnr: 99.0,
                    chapter,
                    source_page_index,
                    was_split,
                    was_webtoon_sliced,
                    has_rst_marker: false,
                },
                pre,
            ));
        }
        let blob = if index == 0 && sub_idx == 0 {
            tiled.sd_fallback.0.clone()
        } else {
            MediaBlob::Memory(Vec::new())
        };
        drop(luma);
        let _ = original_opt.take();
        return Ok((
            PreparedPage {
                blob,
                width,
                height,
                source_bytes: source_bytes.unwrap_or(out_len),
                bytes: out_len,
                color: false,
                format: "jpg".into(),
                psnr: 99.0,
                chapter,
                source_page_index,
                was_split,
                was_webtoon_sliced,
                has_rst_marker: false,
            },
            pre,
        ));
    }

    let (blob, out_len, psnr, fmt) = if !options.compress {
        if let Some(orig) = original_opt.take().filter(|o| is_baseline_jpeg(o)) {
            drop(luma);
            let out_len = orig.len() as u64;
            let blob = store_or_passthrough_blob(orig, passthrough_ref, spool, true)?;
            (blob, out_len, 99.0, "jpg")
        } else {
            let (bytes, score) =
                encode_luma_jpeg_with_guard_into(&luma, width, height, 95, label, decode_buf)?;
            drop(luma);
            let out_len = bytes.len() as u64;
            let blob = store_or_passthrough_blob(bytes, None, spool, false)?;
            (blob, out_len, score, "jpg")
        }
    } else {
        let (mut candidate, mut score) =
            encode_adaptive_luma_jpeg(&luma, width, height, label, decode_buf)?;
        drop(luma);
        if !cleaned_scan
            && !apply_rainbow
            && !resized
            && !needs_gamma
            && !needs_sharpen
            && orig_is_l8
            && let Some(orig) = original_opt.take()
            && orig.len() <= candidate.len()
            && is_baseline_jpeg(&orig)
        {
            candidate = orig;
            score = 99.0;
        }
        if let Some(png_bytes) = pending_one_bit_png.take()
            && png_bytes.len().saturating_mul(100) <= candidate.len().saturating_mul(90)
        {
            let out_len = png_bytes.len() as u64;
            let blob = store_or_passthrough_blob(png_bytes, None, spool, false)?;
            (blob, out_len, 99.0, "png")
        } else {
            let out_len = candidate.len() as u64;
            let blob = store_or_passthrough_blob(candidate, None, spool, false)?;
            (blob, out_len, score, "jpg")
        }
    };

    Ok((
        PreparedPage {
            blob,
            width,
            height,
            source_bytes: source_bytes.unwrap_or(out_len),
            bytes: out_len,
            color: false,
            format: fmt.into(),
            psnr,
            chapter,
            source_page_index,
            was_split,
            was_webtoon_sliced,
            has_rst_marker: false,
        },
        pre,
    ))
}

#[allow(clippy::too_many_arguments)]
fn prepare_decoded_luma_pages(
    index: usize,
    label: &Path,
    gray: GrayImage,
    mut transformed: bool,
    source_bytes: u64,
    src_format: Option<ImageFormat>,
    original: Option<Vec<u8>>,
    passthrough_ref: Option<&PassthroughSourceRef>,
    chapter: Option<String>,
    options: &ImageOptions,
    spool: Option<&Mutex<MediaSpool>>,
    decode_buf: &mut Vec<u8>,
) -> Result<(Vec<PreparedPage>, Vec<PrecomputedPageAssets>)> {
    let needs_sharpen = options.comic_sharpen != ComicSharpen::Off;
    let needs_gamma = options.comic_gamma_pct != 0 && options.comic_gamma_pct != 100;

    // 1. Double-page spread handling (native 1-channel)
    let (spread_pages, spread_changed) =
        apply_spread_mode_luma(gray, options.spread_mode, &options.direction);
    transformed |= spread_changed;

    // 2. Webtoon / vertical strip slicing (native 1-channel)
    let mut sub_pages: Vec<GrayImage> = Vec::with_capacity(spread_pages.len());
    let mut was_webtoon_sliced = false;
    for page_img in spread_pages {
        if options.slice_webtoons {
            let (slices, sliced) = slice_webtoon_strip_luma(page_img);
            transformed |= sliced;
            was_webtoon_sliced |= sliced;
            sub_pages.extend(slices);
        } else {
            sub_pages.push(page_img);
        }
    }

    // 3. Automatic margin cropping (native 1-channel, only when smart compression is enabled)
    if options.compress && options.crop_margins {
        for page_img in &mut sub_pages {
            let owned = std::mem::take(page_img);
            let (cropped, did_crop) = crop_page_margins_luma(owned);
            transformed |= did_crop;
            *page_img = cropped;
        }
    }

    // Defer `is_baseline_jpeg` until passthrough is actually considered, and drop `original` early
    // whenever transforms or filters already rule out keeping it.
    let rainbow_active = options.compress && options.rainbow_eraser;
    let can_keep_original = !transformed
        && !needs_sharpen
        && !needs_gamma
        && !rainbow_active
        && sub_pages.len() == 1
        && src_format == Some(ImageFormat::Jpeg);
    let mut original_opt = if can_keep_original { original } else { None };

    let mut chapter_slot = chapter;
    let was_split = sub_pages.len() > 1;
    let source_page_index = index.saturating_add(options.trim_leading_pages);
    let mut out_pages = Vec::with_capacity(sub_pages.len());
    let mut out_pre = Vec::with_capacity(sub_pages.len());

    for (sub_idx, mut sub_gray) in sub_pages.into_iter().enumerate() {
        let mut resized = false;
        if options.compress
            && let Some((nw, nh)) = target_dimensions_for_model(
                sub_gray.width(),
                sub_gray.height(),
                options.kindle_model,
            )
        {
            sub_gray = resize_gray_fast(&sub_gray, nw, nh, ResamplingFunction::CatmullRom);
            resized = true;
            original_opt = None;
        }

        let (width, height) = sub_gray.dimensions();
        if width > u16::MAX as u32 || height > u16::MAX as u32 {
            let name = label.file_name().unwrap_or_default().to_string_lossy();
            bail!("Page dimensions ({width}×{height}) exceed JPEG's 65,535 px limit: {name}");
        }

        let cleaned_scan = if options.compress
            && options.clean_scans
            && has_highlights_for_scan_cleanup_luma(sub_gray.as_raw())
        {
            clean_comic_scan_luma(sub_gray.as_mut(), width, height).modified
        } else {
            false
        };
        if cleaned_scan {
            original_opt = None;
        }
        let apply_rainbow = options.compress && options.rainbow_eraser;
        if apply_rainbow {
            original_opt = None;
        }

        let (page, pre) = finish_luma_subpage(
            sub_gray.into_raw(),
            LumaSubpageCtx {
                index,
                sub_idx,
                width,
                height,
                source_bytes: Some(if sub_idx == 0 { source_bytes } else { 0 }),
                chapter: chapter_slot.take(),
                source_page_index,
                was_split,
                was_webtoon_sliced,
                options,
                cleaned_scan,
                resized,
                apply_rainbow,
                needs_gamma,
                needs_sharpen,
                orig_is_l8: true,
                passthrough_ref,
                label,
                spool,
            },
            &mut original_opt,
            decode_buf,
        )?;
        out_pages.push(page);
        out_pre.push(pre);
    }

    Ok((out_pages, out_pre))
}

#[allow(clippy::too_many_arguments)]
fn prepare_decoded_rgb_pages(
    index: usize,
    label: &Path,
    rgb: RgbImage,
    mut transformed: bool,
    source_bytes: Option<u64>,
    src_format: Option<ImageFormat>,
    orig_color: ImgColorType,
    original: Option<Vec<u8>>,
    passthrough_ref: Option<&PassthroughSourceRef>,
    chapter: Option<String>,
    options: &ImageOptions,
    spool: Option<&Mutex<MediaSpool>>,
    decode_buf: &mut Vec<u8>,
) -> Result<(Vec<PreparedPage>, Vec<PrecomputedPageAssets>)> {
    let needs_sharpen = options.comic_sharpen != ComicSharpen::Off;
    let needs_gamma = options.comic_gamma_pct != 0 && options.comic_gamma_pct != 100;

    // 1. Double-page spread handling (skip cover at index 0)
    let spread_pages = if index > 0 {
        let (pages, changed) = apply_spread_mode(rgb, options.spread_mode, &options.direction);
        transformed |= changed;
        pages
    } else {
        vec![rgb]
    };

    // 2. Webtoon / vertical strip slicing (skip normal covers; allow ultra-tall strip even at index 0)
    let mut sub_pages: Vec<RgbImage> = Vec::with_capacity(spread_pages.len());
    let mut was_webtoon_sliced = false;
    for page_img in spread_pages {
        let allow_slice = options.slice_webtoons
            && (index > 0
                || (page_img.width() > 0
                    && (page_img.height() as f32) / (page_img.width() as f32) >= 3.0));
        if allow_slice {
            let (slices, sliced) = slice_webtoon_strip(page_img);
            transformed |= sliced;
            was_webtoon_sliced |= sliced;
            sub_pages.extend(slices);
        } else {
            sub_pages.push(page_img);
        }
    }

    // 3. Automatic margin cropping (only when smart compression is enabled; never crop cover)
    if options.compress && options.crop_margins && index > 0 {
        for page_img in &mut sub_pages {
            let owned = std::mem::take(page_img);
            let (cropped, did_crop) = crop_page_margins(owned);
            transformed |= did_crop;
            *page_img = cropped;
        }
    }

    let can_keep_original = !transformed
        && !needs_sharpen
        && !needs_gamma
        && sub_pages.len() == 1
        && src_format == Some(ImageFormat::Jpeg)
        && matches!(orig_color, ImgColorType::Rgb8 | ImgColorType::L8)
        && !(options.compress && options.rainbow_eraser && index > 0);
    let mut original_opt = if can_keep_original { original } else { None };

    let mut chapter_slot = chapter;
    let was_split = sub_pages.len() > 1;
    let source_page_index = index.saturating_add(options.trim_leading_pages);
    let mut out_pages = Vec::with_capacity(sub_pages.len());
    let mut out_pre = Vec::with_capacity(sub_pages.len());

    for (sub_idx, mut sub_rgb) in sub_pages.into_iter().enumerate() {
        // 4. Target Kindle screen downscaling (when smart compression is enabled) via pic-scale SIMD
        let mut resized = false;
        if options.compress
            && let Some((nw, nh)) =
                target_dimensions_for_model(sub_rgb.width(), sub_rgb.height(), options.kindle_model)
        {
            sub_rgb = resize_rgb_fast(&sub_rgb, nw, nh, ResamplingFunction::CatmullRom);
            resized = true;
            original_opt = None;
        }

        let (width, height) = sub_rgb.dimensions();
        if width > u16::MAX as u32 || height > u16::MAX as u32 {
            let name = label.file_name().unwrap_or_default().to_string_lossy();
            bail!("Page dimensions ({width}×{height}) exceed JPEG's 65,535 px limit: {name}");
        }
        let is_cover = index == 0 && sub_idx == 0;
        let apply_rainbow = options.compress && options.rainbow_eraser && !is_cover;
        if apply_rainbow {
            original_opt = None;
        }

        let (cleaned_scan, extracted_luma) =
            if options.compress && options.clean_scans && has_highlights_for_scan_cleanup(&sub_rgb)
            {
                let (report, luma_opt) = clean_comic_scan_rgb_extract_luma(&mut sub_rgb, is_cover);
                (report.modified, luma_opt)
            } else {
                (false, None)
            };
        if cleaned_scan {
            original_opt = None;
        }

        let sub_source_bytes = source_bytes.map(|b| if sub_idx == 0 { b } else { 0 });

        // Fast monochrome handoff: when scan cleanup already classified & neutralized an interior
        // page to 1-channel luma, drop `sub_rgb` immediately (freeing 6–18 MB per worker) and
        // skip `is_bw_page_for_model` + `rgb_to_luma` completely.
        if let Some(luma) = extracted_luma {
            drop(sub_rgb);
            let (page, pre) = finish_luma_subpage(
                luma,
                LumaSubpageCtx {
                    index,
                    sub_idx,
                    width,
                    height,
                    source_bytes: sub_source_bytes,
                    chapter: chapter_slot.take(),
                    source_page_index,
                    was_split,
                    was_webtoon_sliced,
                    options,
                    cleaned_scan,
                    resized,
                    apply_rainbow,
                    needs_gamma,
                    needs_sharpen,
                    orig_is_l8: orig_color == ImgColorType::L8,
                    passthrough_ref,
                    label,
                    spool,
                },
                &mut original_opt,
                decode_buf,
            )?;
            out_pages.push(page);
            out_pre.push(pre);
            continue;
        }

        let bw = is_bw_page_for_model(&sub_rgb, options.kindle_model.is_color());

        if !options.compress {
            if let Some(orig) = original_opt.take().filter(|o| is_baseline_jpeg(o)) {
                let pre =
                    compute_derived_from_rgb(&sub_rgb, index, sub_idx, options.derived, spool);
                drop(sub_rgb);
                let (blob, out_len) = if let Some(ref tiled) = pre.hdv_tiles {
                    drop(orig);
                    let cover_sd = if index == 0 && sub_idx == 0 {
                        tiled.sd_fallback.0.clone()
                    } else {
                        MediaBlob::Memory(Vec::new())
                    };
                    (cover_sd, tiled.total_bytes())
                } else {
                    let out_len = orig.len() as u64;
                    let blob = store_or_passthrough_blob(orig, passthrough_ref, spool, true)?;
                    (blob, out_len)
                };
                out_pages.push(PreparedPage {
                    blob,
                    width,
                    height,
                    source_bytes: sub_source_bytes.unwrap_or(out_len),
                    bytes: out_len,
                    color: !bw,
                    format: "jpg".into(),
                    psnr: 99.0,
                    chapter: chapter_slot.take(),
                    source_page_index,
                    was_split,
                    was_webtoon_sliced,
                    has_rst_marker: false,
                });
                out_pre.push(pre);
            } else if bw && !is_cover {
                let luma = rgb_to_luma(&sub_rgb);
                drop(sub_rgb);
                let (page, pre) = finish_luma_subpage(
                    luma,
                    LumaSubpageCtx {
                        index,
                        sub_idx,
                        width,
                        height,
                        source_bytes: sub_source_bytes,
                        chapter: chapter_slot.take(),
                        source_page_index,
                        was_split,
                        was_webtoon_sliced,
                        options,
                        cleaned_scan: false,
                        resized: false,
                        apply_rainbow: false,
                        needs_gamma,
                        needs_sharpen,
                        orig_is_l8: orig_color == ImgColorType::L8,
                        passthrough_ref: None,
                        label,
                        spool,
                    },
                    &mut original_opt,
                    decode_buf,
                )?;
                out_pages.push(page);
                out_pre.push(pre);
            } else {
                if needs_gamma {
                    apply_gamma_rgb(&mut sub_rgb, options.comic_gamma_pct);
                }
                if needs_sharpen {
                    sharpen_rgb(&mut sub_rgb, options.comic_sharpen.amount());
                }
                let pre =
                    compute_derived_from_rgb(&sub_rgb, index, sub_idx, options.derived, spool);
                let (blob, out_len, psnr) = if let Some(ref tiled) = pre.hdv_tiles {
                    drop(sub_rgb);
                    let cover_sd = if index == 0 && sub_idx == 0 {
                        tiled.sd_fallback.0.clone()
                    } else {
                        MediaBlob::Memory(Vec::new())
                    };
                    (cover_sd, tiled.total_bytes(), 99.0)
                } else {
                    let (bytes, score) =
                        encode_jpeg_with_guard_into(&sub_rgb, false, 95, label, decode_buf)?;
                    drop(sub_rgb);
                    let out_len = bytes.len() as u64;
                    let blob = store_or_passthrough_blob(bytes, None, spool, false)?;
                    (blob, out_len, score)
                };
                out_pages.push(PreparedPage {
                    blob,
                    width,
                    height,
                    source_bytes: sub_source_bytes.unwrap_or(out_len),
                    bytes: out_len,
                    color: !bw,
                    format: "jpg".into(),
                    psnr,
                    chapter: chapter_slot.take(),
                    source_page_index,
                    was_split,
                    was_webtoon_sliced,
                    has_rst_marker: false,
                });
                out_pre.push(pre);
            }
        } else if bw && !is_cover {
            let luma = rgb_to_luma(&sub_rgb);
            drop(sub_rgb);
            let (page, pre) = finish_luma_subpage(
                luma,
                LumaSubpageCtx {
                    index,
                    sub_idx,
                    width,
                    height,
                    source_bytes: sub_source_bytes,
                    chapter: chapter_slot.take(),
                    source_page_index,
                    was_split,
                    was_webtoon_sliced,
                    options,
                    cleaned_scan,
                    resized,
                    apply_rainbow,
                    needs_gamma,
                    needs_sharpen,
                    orig_is_l8: orig_color == ImgColorType::L8,
                    passthrough_ref,
                    label,
                    spool,
                },
                &mut original_opt,
                decode_buf,
            )?;
            out_pages.push(page);
            out_pre.push(pre);
        } else {
            // Color page (or cover page): preserve full RGB color with high quality
            if apply_rainbow {
                erase_rainbow_rgb(&mut sub_rgb);
            }
            if needs_gamma {
                apply_gamma_rgb(&mut sub_rgb, options.comic_gamma_pct);
            }
            if needs_sharpen {
                sharpen_rgb(&mut sub_rgb, options.comic_sharpen.amount());
            }
            let pre = compute_derived_from_rgb(&sub_rgb, index, sub_idx, options.derived, spool);
            let (blob, out_len, psnr) = if let Some(ref tiled) = pre.hdv_tiles {
                drop(sub_rgb);
                let _ = original_opt.take();
                let cover_sd = if index == 0 && sub_idx == 0 {
                    tiled.sd_fallback.0.clone()
                } else {
                    MediaBlob::Memory(Vec::new())
                };
                (cover_sd, tiled.total_bytes(), 99.0)
            } else {
                let (mut candidate, mut score) =
                    encode_jpeg_with_guard_into(&sub_rgb, false, 90, label, decode_buf)?;
                drop(sub_rgb);
                if !cleaned_scan
                    && !apply_rainbow
                    && !resized
                    && !needs_gamma
                    && !needs_sharpen
                    && let Some(orig) = original_opt.take()
                    && (candidate.len() >= orig.len() || score < 33.0)
                    && is_baseline_jpeg(&orig)
                {
                    candidate = orig;
                    score = 99.0;
                }
                let out_len = candidate.len() as u64;
                let blob = store_or_passthrough_blob(candidate, None, spool, false)?;
                (blob, out_len, score)
            };
            out_pages.push(PreparedPage {
                blob,
                width,
                height,
                source_bytes: sub_source_bytes.unwrap_or(out_len),
                bytes: out_len,
                color: !bw,
                format: "jpg".into(),
                psnr,
                chapter: chapter_slot.take(),
                source_page_index,
                was_split,
                was_webtoon_sliced,
                has_rst_marker: false,
            });
            out_pre.push(pre);
        }
    }

    Ok((out_pages, out_pre))
}

#[allow(clippy::too_many_arguments)]
fn prepare_single_page_rgb(
    index: usize,
    label: &Path,
    rgb: RgbImage,
    chapter: Option<String>,
    options: &ImageOptions,
    budget: &DecodeBudget,
    spool: Option<&Mutex<MediaSpool>>,
    decode_buf: &mut Vec<u8>,
) -> Result<(Vec<PreparedPage>, Vec<PrecomputedPageAssets>)> {
    let (peek_w, peek_h) = rgb.dimensions();
    if peek_w == 0 || peek_h == 0 {
        bail!("Image has zero dimensions: {}", label.display());
    }
    let can_slice_height =
        options.slice_webtoons && peek_w >= 64 && (peek_h as f32) / (peek_w as f32) >= 2.0;
    if peek_w > u16::MAX as u32 || (!can_slice_height && peek_h > u16::MAX as u32) {
        let name = label.file_name().unwrap_or_default().to_string_lossy();
        bail!("Page dimensions ({peek_w}×{peek_h}) exceed JPEG's 65,535 px limit: {name}");
    }
    let estimated_bytes = (peek_w as usize)
        .saturating_mul(peek_h as usize)
        .saturating_mul(6);
    let _permit = budget.acquire(estimated_bytes);
    prepare_decoded_rgb_pages(
        index,
        label,
        rgb,
        false,
        None,
        None,
        ImgColorType::Rgb8,
        None,
        None,
        chapter,
        options,
        spool,
        decode_buf,
    )
}

/// Lightweight O(header) JPEG marker peek returning `(width, height, components)` ONLY for
/// straightforward 8-bit 1-component (L8) or 3-component (RGB8) JPEGs with NO `APP1` (EXIF
/// orientation) and NO `APP14` (Adobe CMYK/YCCK/RGB transform). Any other image returns `None`
/// and uses the full `image::ImageReader` path.
pub(crate) fn peek_simple_jpeg_no_exif(bytes: &[u8]) -> Option<(u32, u32, u8)> {
    if bytes.len() < 16 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    let mut sof_info: Option<(u32, u32, u8)> = None;
    while i + 1 < bytes.len() {
        if bytes[i] != 0xFF {
            return None;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let marker = bytes[i];
        i += 1;
        match marker {
            // Standalone markers with no length payload
            0x01 | 0xD0..=0xD8 => continue,
            0xD9 | 0xDA => return sof_info,
            // APP1 (may carry EXIF orientation) or APP14 (Adobe color transform) -> full decoder
            0xE1 | 0xEE => return None,
            // Baseline (SOF0) or Progressive (SOF2) DCT frame
            0xC0 | 0xC2 => {
                if i + 2 > bytes.len() {
                    return None;
                }
                let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
                if seg_len < 8 || i + seg_len > bytes.len() {
                    return None;
                }
                let precision = bytes[i + 2];
                let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
                let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                let comps = bytes[i + 7];
                if precision != 8 || w == 0 || h == 0 || (comps != 1 && comps != 3) {
                    return None;
                }
                sof_info = Some((w, h, comps));
                i += seg_len;
            }
            // Non-standard SOF markers -> fall back
            0xC1 | 0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return None,
            _ => {
                if i + 2 > bytes.len() {
                    return None;
                }
                let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
                if seg_len < 2 || i + seg_len > bytes.len() {
                    return None;
                }
                i += seg_len;
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn prepare_single_page_bytes(
    index: usize,
    label: &Path,
    original: Vec<u8>,
    passthrough_ref: Option<&PassthroughSourceRef>,
    chapter: Option<String>,
    options: &ImageOptions,
    budget: &DecodeBudget,
    spool: Option<&Mutex<MediaSpool>>,
    decode_buf: &mut Vec<u8>,
) -> Result<(Vec<PreparedPage>, Vec<PrecomputedPageAssets>)> {
    let source_bytes = original.len() as u64;

    // Ultra-fast direct `zune-jpeg` path when compressing standard 1-ch/3-ch JPEGs without EXIF
    // orientation or Adobe color transforms: skips `ImageReader`, EXIF parsing, and `DynamicImage`
    // zero-initialized double-buffer allocation while invoking the exact same `zune-jpeg` decoder.
    if options.compress
        && let Some((peek_w, peek_h, comps)) = peek_simple_jpeg_no_exif(&original)
    {
        let can_slice_height =
            options.slice_webtoons && peek_w >= 64 && (peek_h as f32) / (peek_w as f32) >= 2.0;
        if peek_w > u16::MAX as u32 || (!can_slice_height && peek_h > u16::MAX as u32) {
            let name = label.file_name().unwrap_or_default().to_string_lossy();
            bail!("Page dimensions ({peek_w}×{peek_h}) exceed JPEG's 65,535 px limit: {name}");
        }
        let estimated_bytes = (peek_w as usize)
            .saturating_mul(peek_h as usize)
            .saturating_mul(if comps == 1 && index > 0 { 3 } else { 8 });
        let _permit = budget.acquire(estimated_bytes);

        let want_luma = comps == 1 && index > 0;
        let out_cs = if want_luma {
            ColorSpace::Luma
        } else {
            ColorSpace::RGB
        };
        let opts = DecoderOptions::default()
            .jpeg_set_out_colorspace(out_cs)
            .set_max_width(u16::MAX as usize)
            .set_max_height(u16::MAX as usize);
        let mut zdec = JpegDecoder::new_with_options(ZCursor::new(&original), opts);
        let decoded_res = zdec.decode();
        if let Ok(pixels) = decoded_res {
            let expected = (peek_w as usize)
                .saturating_mul(peek_h as usize)
                .saturating_mul(if want_luma { 1 } else { 3 });
            if pixels.len() == expected {
                if want_luma {
                    if let Some(gray) = GrayImage::from_raw(peek_w, peek_h, pixels) {
                        return prepare_decoded_luma_pages(
                            index,
                            label,
                            gray,
                            false,
                            source_bytes,
                            Some(ImageFormat::Jpeg),
                            Some(original),
                            passthrough_ref,
                            chapter,
                            options,
                            spool,
                            decode_buf,
                        );
                    }
                } else if let Some(rgb) = RgbImage::from_raw(peek_w, peek_h, pixels) {
                    let orig_color = if comps == 1 {
                        ImgColorType::L8
                    } else {
                        ImgColorType::Rgb8
                    };
                    return prepare_decoded_rgb_pages(
                        index,
                        label,
                        rgb,
                        false,
                        Some(source_bytes),
                        Some(ImageFormat::Jpeg),
                        orig_color,
                        Some(original),
                        passthrough_ref,
                        chapter,
                        options,
                        spool,
                        decode_buf,
                    );
                }
            }
        }
    }

    let reader = ImageReader::new(Cursor::new(&original))
        .with_guessed_format()
        .with_context(|| format!("Couldn't identify image format for {}", label.display()))?;
    let src_format = reader.format();
    let mut decoder = reader
        .into_decoder()
        .with_context(|| format!("Couldn't decode {}", label.display()))?;
    let (peek_w, peek_h) = decoder.dimensions();
    if peek_w == 0 || peek_h == 0 {
        bail!("Image has zero dimensions: {}", label.display());
    }
    let orig_color = decoder.color_type();
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);

    let can_slice_height =
        options.slice_webtoons && peek_w >= 64 && (peek_h as f32) / (peek_w as f32) >= 2.0;
    if peek_w > u16::MAX as u32 || (!can_slice_height && peek_h > u16::MAX as u32) {
        let name = label.file_name().unwrap_or_default().to_string_lossy();
        bail!("Page dimensions ({peek_w}×{peek_h}) exceed JPEG's 65,535 px limit: {name}");
    }

    // Zero-decode fast path: when compression, sharpening, and gamma are off and the source is
    // already a baseline RGB/grayscale JPEG with no orientation, spread, or webtoon transforms
    // needed, keep `original` byte-exact (or zero-copy `MediaBlob::Spool` for Folder/CBT).
    // When Stage 2 derived assets are requested, decode `original` ONCE right here in Stage 1
    // while it is already in RAM instead of writing to spool and re-decoding in Stage 2.
    let needs_sharpen = options.comic_sharpen != ComicSharpen::Off;
    let needs_gamma = options.comic_gamma_pct != 0 && options.comic_gamma_pct != 100;
    let needs_spread = index > 0
        && options.spread_mode != SpreadMode::Keep
        && peek_w >= 128
        && (peek_w as f32) / (peek_h as f32) >= 1.25;
    let needs_slice = options.slice_webtoons
        && peek_w >= 64
        && (peek_h as f32) / (peek_w as f32) >= if index > 0 { 2.0 } else { 3.0 };
    if !options.compress
        && !needs_sharpen
        && !needs_gamma
        && orientation == Orientation::NoTransforms
        && !needs_spread
        && !needs_slice
        && src_format == Some(ImageFormat::Jpeg)
        && matches!(orig_color, ImgColorType::Rgb8 | ImgColorType::L8)
        && is_baseline_jpeg(&original)
    {
        let need_thumb = options.derived.thumbnails;
        let need_panels = options.derived.guided_view;
        let need_hdv = options.derived.needs_hdv_for(index, 0, peek_w, peek_h);

        let pre = if need_thumb || need_panels || need_hdv {
            let est = (peek_w as usize)
                .saturating_mul(peek_h as usize)
                .saturating_mul(if orig_color == ImgColorType::L8 { 2 } else { 4 });
            let _permit = budget.acquire(est);
            let decoded = DynamicImage::from_decoder(decoder)
                .with_context(|| format!("Couldn't load image pixels for {}", label.display()))?;
            match decoded {
                DynamicImage::ImageLuma8(gray) => compute_derived_from_luma(
                    gray.as_raw(),
                    peek_w,
                    peek_h,
                    index,
                    0,
                    options.derived,
                    spool,
                ),
                other => {
                    let rgb = into_flatten_to_rgb(other);
                    compute_derived_from_rgb(&rgb, index, 0, options.derived, spool)
                }
            }
        } else {
            drop(decoder);
            PrecomputedPageAssets::default()
        };

        // `is_baseline_jpeg(&original)` already proved there are no DRI/RST markers.
        let (blob, out_len) = if let Some(ref tiled) = pre.hdv_tiles {
            drop(original);
            let cover_sd = if index == 0 {
                tiled.sd_fallback.0.clone()
            } else {
                MediaBlob::Memory(Vec::new())
            };
            (cover_sd, tiled.total_bytes())
        } else {
            let out_len = original.len() as u64;
            let blob = store_or_passthrough_blob(original, passthrough_ref, spool, true)?;
            (blob, out_len)
        };
        return Ok((
            vec![PreparedPage {
                blob,
                width: peek_w,
                height: peek_h,
                source_bytes,
                bytes: out_len,
                color: orig_color != ImgColorType::L8,
                format: "jpg".into(),
                psnr: 99.0,
                chapter,
                source_page_index: index.saturating_add(options.trim_leading_pages),
                was_split: false,
                was_webtoon_sliced: false,
                has_rst_marker: false,
            }],
            vec![pre],
        ));
    }

    let estimated_bytes = (peek_w as usize)
        .saturating_mul(peek_h as usize)
        .saturating_mul(if orig_color == ImgColorType::L8 && index > 0 {
            3
        } else {
            8
        });
    let _permit = budget.acquire(estimated_bytes);

    let mut decoded = DynamicImage::from_decoder(decoder)
        .with_context(|| format!("Couldn't load image pixels for {}", label.display()))?;
    if orientation != Orientation::NoTransforms {
        decoded.apply_orientation(orientation);
    }
    let transformed = orientation != Orientation::NoTransforms;

    // Native 1-channel GrayImage pipeline for L8 interior pages (skips RGB expansion,
    // `is_bw_page_for_model`, and `rgb_to_luma` completely; covers stay on the RGB path).
    if index > 0
        && let DynamicImage::ImageLuma8(gray) = decoded
    {
        return prepare_decoded_luma_pages(
            index,
            label,
            gray,
            transformed,
            source_bytes,
            src_format,
            Some(original),
            passthrough_ref,
            chapter,
            options,
            spool,
            decode_buf,
        );
    }

    let rgb = into_flatten_to_rgb(decoded);
    prepare_decoded_rgb_pages(
        index,
        label,
        rgb,
        transformed,
        Some(source_bytes),
        src_format,
        orig_color,
        Some(original),
        passthrough_ref,
        chapter,
        options,
        spool,
        decode_buf,
    )
}

pub enum ComicPageInputs<'a> {
    Folder {
        root: &'a Path,
        paths: &'a [PathBuf],
    },
    Cbz {
        archive_path: &'a Path,
        entries: &'a [String],
    },
    #[allow(dead_code)]
    Cbt {
        archive_path: &'a Path,
        entries: &'a [String],
    },
    CbtIndexed {
        archive_path: &'a Path,
        index: &'a CbtArchiveIndex,
        entries: &'a [String],
    },
    Pdf {
        doc: &'a crate::engine::pdf_comic::PdfComicDocument,
        target_max_dim: u32,
    },
}

#[cfg(test)]
pub fn prepare_comic_into_spool<F>(
    inputs: ComicPageInputs<'_>,
    options: &ImageOptions,
    spool: Option<&Mutex<MediaSpool>>,
    progress: F,
) -> Result<Vec<PreparedPage>>
where
    F: FnMut(PrepareStats) + Send,
{
    prepare_comic_into_spool_cancellable(inputs, options, spool, None, progress)
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn prepare_comic_into_spool_cancellable<F>(
    inputs: ComicPageInputs<'_>,
    options: &ImageOptions,
    spool: Option<&Mutex<MediaSpool>>,
    cancel: Option<&AtomicBool>,
    progress: F,
) -> Result<Vec<PreparedPage>>
where
    F: FnMut(PrepareStats) + Send,
{
    let (pages, _) =
        prepare_comic_with_derived_cancellable(inputs, options, spool, cancel, progress)?;
    Ok(pages)
}

pub(crate) fn prepare_comic_with_derived_cancellable<'a, F>(
    inputs: ComicPageInputs<'a>,
    options: &ImageOptions,
    spool: Option<&Mutex<MediaSpool>>,
    cancel: Option<&AtomicBool>,
    progress: F,
) -> Result<(Vec<PreparedPage>, Vec<PrecomputedPageAssets>)>
where
    F: FnMut(PrepareStats) + Send,
{
    check_cancelled(cancel)?;
    let raw_total = match inputs {
        ComicPageInputs::Folder { paths, .. } => paths.len(),
        ComicPageInputs::Cbz { entries, .. }
        | ComicPageInputs::Cbt { entries, .. }
        | ComicPageInputs::CbtIndexed { entries, .. } => entries.len(),
        ComicPageInputs::Pdf { doc, .. } => doc.page_count(),
    };
    if raw_total == 0 {
        return Ok((Vec::new(), Vec::new()));
    }
    if options
        .trim_leading_pages
        .saturating_add(options.trim_trailing_pages)
        >= raw_total
    {
        bail!("Trim settings exclude all pages in this comic.");
    }
    let trim_start = options.trim_leading_pages;
    let trim_end = raw_total - options.trim_trailing_pages;
    let inputs = match inputs {
        ComicPageInputs::Folder { root, paths } => ComicPageInputs::Folder {
            root,
            paths: &paths[trim_start..trim_end],
        },
        ComicPageInputs::Cbz {
            archive_path,
            entries,
        } => ComicPageInputs::Cbz {
            archive_path,
            entries: &entries[trim_start..trim_end],
        },
        ComicPageInputs::Cbt {
            archive_path,
            entries,
        } => ComicPageInputs::Cbt {
            archive_path,
            entries: &entries[trim_start..trim_end],
        },
        ComicPageInputs::CbtIndexed {
            archive_path,
            index,
            entries,
        } => ComicPageInputs::CbtIndexed {
            archive_path,
            index,
            entries: &entries[trim_start..trim_end],
        },
        ComicPageInputs::Pdf {
            doc,
            target_max_dim,
        } => {
            doc.prewarm_all_pages();
            ComicPageInputs::Pdf {
                doc,
                target_max_dim,
            }
        }
    };

    let (total, chapters): (usize, Vec<Option<String>>) = match inputs {
        ComicPageInputs::Folder { root, paths } => {
            let rel_paths: Vec<String> = paths
                .iter()
                .map(|p| crate::platform::normalize_rel_path(p.strip_prefix(root).unwrap_or(p)))
                .collect();
            (paths.len(), extract_chapter_markers(&rel_paths))
        }
        ComicPageInputs::Cbz { entries, .. }
        | ComicPageInputs::Cbt { entries, .. }
        | ComicPageInputs::CbtIndexed { entries, .. } => {
            let rel_paths: Vec<String> = entries.iter().map(|e| e.replace('\\', "/")).collect();
            (entries.len(), extract_chapter_markers(&rel_paths))
        }
        ComicPageInputs::Pdf { doc, .. } => {
            let chapter_map = doc.chapter_map();
            let ch: Vec<Option<String>> = (trim_start..trim_end)
                .map(|raw_idx| chapter_map.get(&raw_idx).cloned())
                .collect();
            (trim_end - trim_start, ch)
        }
    };
    if total == 0 {
        return Ok((Vec::new(), Vec::new()));
    }

    // Pre-index CBT TAR offsets once (O(N)) if caller didn't already supply an index.
    let owned_cbt_index = match inputs {
        ComicPageInputs::Cbt { archive_path, .. } => Some(CbtArchiveIndex::open(archive_path)?),
        _ => None,
    };
    let cbt_index_ref: Option<&CbtArchiveIndex> = match inputs {
        ComicPageInputs::CbtIndexed { index, .. } => Some(index),
        ComicPageInputs::Cbt { .. } => owned_cbt_index.as_ref(),
        _ => None,
    };

    enum WorkerReaderSeed {
        Folder,
        Cbz(zip::ZipArchive<File>),
        Cbt(File),
        Pdf,
    }

    enum WorkerReader<'w> {
        Folder,
        Cbz(zip::ZipArchive<File>),
        Cbt(File),
        Pdf(PdfWorkerSession<'w>),
    }

    enum WorkerPageInput {
        RawBytes {
            label: PathBuf,
            bytes: Vec<u8>,
            passthrough_ref: Option<PassthroughSourceRef>,
        },
        DecodedRgb {
            label: PathBuf,
            rgb: RgbImage,
        },
    }

    let open_worker_seed = || -> Result<WorkerReaderSeed> {
        match inputs {
            ComicPageInputs::Folder { .. } => Ok(WorkerReaderSeed::Folder),
            ComicPageInputs::Cbz { archive_path, .. } => {
                let file = File::open(archive_path).with_context(|| {
                    format!("Couldn't open CBZ archive {}", archive_path.display())
                })?;
                let archive = zip::ZipArchive::new(file).with_context(|| {
                    format!("Couldn't read CBZ archive {}", archive_path.display())
                })?;
                Ok(WorkerReaderSeed::Cbz(archive))
            }
            ComicPageInputs::Cbt { archive_path, .. }
            | ComicPageInputs::CbtIndexed { archive_path, .. } => {
                let file = File::open(archive_path).with_context(|| {
                    format!("Couldn't open CBT archive {}", archive_path.display())
                })?;
                Ok(WorkerReaderSeed::Cbt(file))
            }
            ComicPageInputs::Pdf { .. } => Ok(WorkerReaderSeed::Pdf),
        }
    };

    let init_worker_reader = |seed: WorkerReaderSeed| -> Result<WorkerReader<'a>> {
        match (seed, &inputs) {
            (WorkerReaderSeed::Folder, _) => Ok(WorkerReader::Folder),
            (WorkerReaderSeed::Cbz(archive), _) => Ok(WorkerReader::Cbz(archive)),
            (WorkerReaderSeed::Cbt(file), _) => Ok(WorkerReader::Cbt(file)),
            (WorkerReaderSeed::Pdf, ComicPageInputs::Pdf { doc, .. }) => {
                Ok(WorkerReader::Pdf(doc.new_worker_session()?))
            }
            _ => unreachable!(),
        }
    };

    let budget = DecodeBudget::new(MAX_INFLIGHT_DECODE_BYTES);
    let budget_ref = &budget;

    let read_entry = |reader: &mut WorkerReader<'a>, idx: usize| -> Result<WorkerPageInput> {
        match (&inputs, reader) {
            (ComicPageInputs::Folder { paths, .. }, WorkerReader::Folder) => {
                let p = &paths[idx];
                let bytes =
                    fs::read(p).with_context(|| format!("Couldn't read {}", p.display()))?;
                let passthrough_ref = Some(PassthroughSourceRef {
                    path: p.clone(),
                    offset: 0,
                    len: bytes.len() as u64,
                });
                Ok(WorkerPageInput::RawBytes {
                    label: p.clone(),
                    bytes,
                    passthrough_ref,
                })
            }
            (ComicPageInputs::Cbz { entries, .. }, WorkerReader::Cbz(archive)) => {
                let name = &entries[idx];
                let mut entry = archive
                    .by_name(name)
                    .with_context(|| format!("Couldn't read {name} from CBZ archive"))?;
                let mut buf = Vec::with_capacity(entry.size().min(64 * 1024 * 1024) as usize);
                entry.read_to_end(&mut buf)?;
                Ok(WorkerPageInput::RawBytes {
                    label: PathBuf::from(name),
                    bytes: buf,
                    passthrough_ref: None,
                })
            }
            (
                ComicPageInputs::Cbt {
                    archive_path,
                    entries,
                }
                | ComicPageInputs::CbtIndexed {
                    archive_path,
                    entries,
                    ..
                },
                WorkerReader::Cbt(file),
            ) => {
                let name = &entries[idx];
                let idx_ref = cbt_index_ref.unwrap();
                let buf = idx_ref.read_entry_with_file(file, name)?;
                let passthrough_ref =
                    idx_ref
                        .entry_span(name)
                        .map(|(offset, len)| PassthroughSourceRef {
                            path: archive_path.to_path_buf(),
                            offset,
                            len,
                        });
                Ok(WorkerPageInput::RawBytes {
                    label: PathBuf::from(name),
                    bytes: buf,
                    passthrough_ref,
                })
            }
            (
                ComicPageInputs::Pdf {
                    doc,
                    target_max_dim,
                },
                WorkerReader::Pdf(session),
            ) => {
                let raw_idx = trim_start + idx;
                let label = PathBuf::from(format!("page-{:04}.jpg", raw_idx + 1));
                let est = (*target_max_dim as usize)
                    .saturating_mul(*target_max_dim as usize)
                    .saturating_mul(4)
                    .min(32 * 1024 * 1024);
                let _permit = budget_ref.acquire(est);
                match doc.extract_page_output(raw_idx, *target_max_dim, session)? {
                    PdfPageOutput::RawJpeg(bytes) => Ok(WorkerPageInput::RawBytes {
                        label,
                        bytes,
                        passthrough_ref: None,
                    }),
                    PdfPageOutput::Rgb(rgb) => Ok(WorkerPageInput::DecodedRgb { label, rgb }),
                }
            }
            _ => unreachable!(),
        }
    };

    if options.auto_stitch_spreads {
        let mut progress = progress;
        let mut worker_reader = init_worker_reader(open_worker_seed()?)?;
        let mut pipe = AutoStitchPipeline::new(total);
        for (idx, chapter) in chapters.iter().enumerate().take(total) {
            check_cancelled(cancel)?;
            let page_input = read_entry(&mut worker_reader, idx)?;
            check_cancelled(cancel)?;
            let is_chapter_boundary = chapter.is_some()
                || options
                    .chapter_starts
                    .contains(&idx.saturating_add(trim_start));
            match page_input {
                WorkerPageInput::RawBytes {
                    label,
                    bytes,
                    passthrough_ref,
                } => pipe.push_raw(
                    idx,
                    label,
                    bytes,
                    passthrough_ref,
                    chapter.clone(),
                    is_chapter_boundary,
                    options,
                    &budget,
                    spool,
                    &mut progress,
                )?,
                WorkerPageInput::DecodedRgb { label, rgb } => pipe.push_rgb(
                    idx,
                    label,
                    rgb,
                    chapter.clone(),
                    is_chapter_boundary,
                    options,
                    &budget,
                    spool,
                    &mut progress,
                )?,
            }
        }
        check_cancelled(cancel)?;
        pipe.finish(options, spool, &mut progress)?;
        if let Some(spool_lock) = spool {
            spool_lock
                .lock()
                .map_err(|_| anyhow::anyhow!("Media spool lock poisoned."))?
                .flush()?;
        }
        return Ok((pipe.pages, pipe.precomputed));
    }

    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 16)
        .min(total);

    if workers <= 1 {
        let mut progress = progress;
        let mut worker_reader = init_worker_reader(open_worker_seed()?)?;
        let mut decode_buf = Vec::new();
        let mut pages = Vec::with_capacity(total);
        let mut precomputed = Vec::with_capacity(total);
        let mut src_acc = 0u64;
        let mut out_acc = 0u64;
        for (idx, chapter) in chapters.iter().enumerate().take(total) {
            check_cancelled(cancel)?;
            let page_input = read_entry(&mut worker_reader, idx)?;
            check_cancelled(cancel)?;
            let (batch, batch_pre) = match page_input {
                WorkerPageInput::RawBytes {
                    label,
                    bytes,
                    passthrough_ref,
                } => prepare_single_page_bytes(
                    idx,
                    &label,
                    bytes,
                    passthrough_ref.as_ref(),
                    chapter.clone(),
                    options,
                    &budget,
                    spool,
                    &mut decode_buf,
                )?,
                WorkerPageInput::DecodedRgb { label, rgb } => prepare_single_page_rgb(
                    idx,
                    &label,
                    rgb,
                    chapter.clone(),
                    options,
                    &budget,
                    spool,
                    &mut decode_buf,
                )?,
            };
            for p in &batch {
                src_acc += p.source_bytes;
                out_acc += p.bytes;
            }
            pages.extend(batch);
            precomputed.extend(batch_pre);
            progress(PrepareStats {
                done: idx + 1,
                total,
                source_bytes: src_acc,
                output_bytes: out_acc,
            });
        }
        check_cancelled(cancel)?;
        if let Some(spool_lock) = spool {
            spool_lock
                .lock()
                .map_err(|_| anyhow::anyhow!("Media spool lock poisoned."))?
                .flush()?;
        }
        return Ok((pages, precomputed));
    }

    check_cancelled(cancel)?;
    // Validate the archive opens cleanly before spawning worker threads; workers 1..N open in parallel.
    let mut first_seed = Some(open_worker_seed()?);

    let next_index = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    type SlotOutput = (Vec<PreparedPage>, Vec<PrecomputedPageAssets>);
    let results: Mutex<Vec<Option<SlotOutput>>> = Mutex::new(vec![None; total]);
    let first_error: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let tracker = Mutex::new((0usize, 0u64, 0u64, progress));

    std::thread::scope(|scope| {
        let next_index_ref = &next_index;
        let failed_ref = &failed;
        let results_ref = &results;
        let first_error_ref = &first_error;
        let tracker_ref = &tracker;
        let open_seed_ref = &open_worker_seed;
        let init_reader_ref = &init_worker_reader;
        let read_entry_ref = &read_entry;
        let chapters_ref = chapters.as_slice();
        for _ in 0..workers {
            let seed_opt = first_seed.take();
            scope.spawn(move || {
                let seed = match seed_opt {
                    Some(s) => s,
                    None => match open_seed_ref() {
                        Ok(s) => s,
                        Err(err) => {
                            failed_ref.store(true, AtomicOrdering::Relaxed);
                            if let Ok(mut slot) = first_error_ref.lock()
                                && slot.is_none()
                            {
                                *slot = Some(err);
                            }
                            return;
                        }
                    },
                };
                let mut worker_reader = match init_reader_ref(seed) {
                    Ok(r) => r,
                    Err(err) => {
                        failed_ref.store(true, AtomicOrdering::Relaxed);
                        if let Ok(mut slot) = first_error_ref.lock()
                            && slot.is_none()
                        {
                            *slot = Some(err);
                        }
                        return;
                    }
                };
                let mut decode_buf = Vec::new();
                loop {
                    if failed_ref.load(AtomicOrdering::Relaxed) || is_cancelled(cancel) {
                        break;
                    }
                    let idx = next_index_ref.fetch_add(1, AtomicOrdering::Relaxed);
                    if idx >= total {
                        break;
                    }
                    let step = check_cancelled(cancel)
                        .and_then(|()| read_entry_ref(&mut worker_reader, idx))
                        .and_then(|page_input| {
                            check_cancelled(cancel)?;
                            match page_input {
                                WorkerPageInput::RawBytes {
                                    label,
                                    bytes,
                                    passthrough_ref,
                                } => prepare_single_page_bytes(
                                    idx,
                                    &label,
                                    bytes,
                                    passthrough_ref.as_ref(),
                                    chapters_ref[idx].clone(),
                                    options,
                                    budget_ref,
                                    spool,
                                    &mut decode_buf,
                                ),
                                WorkerPageInput::DecodedRgb { label, rgb } => {
                                    prepare_single_page_rgb(
                                        idx,
                                        &label,
                                        rgb,
                                        chapters_ref[idx].clone(),
                                        options,
                                        budget_ref,
                                        spool,
                                        &mut decode_buf,
                                    )
                                }
                            }
                        });
                    match step {
                        Ok((batch, batch_pre)) => {
                            if is_cancelled(cancel) {
                                break;
                            }
                            let src_b: u64 = batch.iter().map(|p| p.source_bytes).sum();
                            let out_b: u64 = batch.iter().map(|p| p.bytes).sum();
                            if let Ok(mut slots) = results_ref.lock() {
                                slots[idx] = Some((batch, batch_pre));
                            }
                            if let Ok(mut guard) = tracker_ref.lock() {
                                guard.0 += 1;
                                guard.1 += src_b;
                                guard.2 += out_b;
                                let stats = PrepareStats {
                                    done: guard.0,
                                    total,
                                    source_bytes: guard.1,
                                    output_bytes: guard.2,
                                };
                                (guard.3)(stats);
                            }
                        }
                        Err(err) => {
                            failed_ref.store(true, AtomicOrdering::Relaxed);
                            if let Ok(mut slot) = first_error_ref.lock()
                                && slot.is_none()
                            {
                                *slot = Some(err);
                            }
                            break;
                        }
                    }
                }
            });
        }
    });

    check_cancelled(cancel)?;
    if let Some(err) = first_error.into_inner().ok().flatten() {
        return Err(err);
    }
    if let Some(spool_lock) = spool {
        spool_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Media spool lock poisoned."))?
            .flush()?;
    }
    let slots = results
        .into_inner()
        .map_err(|_| anyhow::anyhow!("Image preparation worker panicked."))?;
    let mut pages = Vec::with_capacity(total);
    let mut precomputed = Vec::with_capacity(total);
    for slot in slots {
        let (batch, batch_pre) =
            slot.ok_or_else(|| anyhow::anyhow!("A page failed to prepare."))?;
        pages.extend(batch);
        precomputed.extend(batch_pre);
    }
    Ok((pages, precomputed))
}

/// Pipelined streaming `.cbr`/`.cb7` image preparation: decompresses archive members on the
/// calling thread into a bounded `sync_channel` while multi-core workers concurrently decode,
/// filter, compress, and compute Stage 2 derived assets — never writing a temporary unpack tree.
pub(crate) fn prepare_streamed_archive_with_derived_cancellable<F>(
    stream: PreparedArchiveStream,
    options: &ImageOptions,
    spool: Option<&Mutex<MediaSpool>>,
    cancel: Option<&AtomicBool>,
    progress: F,
) -> Result<(
    Vec<PreparedPage>,
    Vec<PrecomputedPageAssets>,
    Option<String>,
)>
where
    F: FnMut(PrepareStats) + Send,
{
    check_cancelled(cancel)?;
    let kept_entries = stream.kept_entries();
    let total = kept_entries.len();
    if total == 0 {
        return Ok((Vec::new(), Vec::new(), None));
    }
    let rel_paths: Vec<String> = kept_entries.iter().map(|e| e.replace('\\', "/")).collect();
    let chapters = extract_chapter_markers(&rel_paths);

    let budget = DecodeBudget::new(MAX_INFLIGHT_DECODE_BYTES);
    if options.auto_stitch_spreads {
        let mut progress = progress;
        let mut pipe = AutoStitchPipeline::new(total);
        let (_, comic_info_xml) =
            stream.stream_pages_cancellable(cancel, None, |page_idx, rel_path, bytes| {
                check_cancelled(cancel)?;
                let chapter = chapters.get(page_idx).cloned().flatten();
                let is_chapter_boundary = chapter.is_some()
                    || options
                        .chapter_starts
                        .contains(&page_idx.saturating_add(options.trim_leading_pages));
                pipe.push_raw(
                    page_idx,
                    PathBuf::from(rel_path),
                    bytes,
                    None,
                    chapter,
                    is_chapter_boundary,
                    options,
                    &budget,
                    spool,
                    &mut progress,
                )
            })?;
        check_cancelled(cancel)?;
        pipe.finish(options, spool, &mut progress)?;
        if let Some(spool_lock) = spool {
            spool_lock
                .lock()
                .map_err(|_| anyhow::anyhow!("Media spool lock poisoned."))?
                .flush()?;
        }
        return Ok((pipe.pages, pipe.precomputed, comic_info_xml));
    }

    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 16)
        .min(total);
    let channel_cap = (workers * 2).clamp(4, 16);

    let (tx, rx) = mpsc::sync_channel::<(usize, PathBuf, Vec<u8>)>(channel_cap);
    let rx_slot = Mutex::new(Some(rx));
    let failed = AtomicBool::new(false);
    type SlotOutput = (Vec<PreparedPage>, Vec<PrecomputedPageAssets>);
    let results: Mutex<Vec<Option<SlotOutput>>> = Mutex::new(vec![None; total]);
    let first_error: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let tracker = Mutex::new((0usize, 0u64, 0u64, progress));

    let producer_res = std::thread::scope(|scope| -> Result<Option<String>> {
        let rx_slot_ref = &rx_slot;
        let failed_ref = &failed;
        let results_ref = &results;
        let first_error_ref = &first_error;
        let tracker_ref = &tracker;
        let chapters_ref = chapters.as_slice();
        let budget_ref = &budget;

        for _ in 0..workers {
            scope.spawn(move || {
                let mut decode_buf = Vec::new();
                loop {
                    if failed_ref.load(AtomicOrdering::Relaxed) || is_cancelled(cancel) {
                        if let Ok(mut g) = rx_slot_ref.lock() {
                            *g = None;
                        }
                        break;
                    }
                    let item = {
                        let Ok(guard) = rx_slot_ref.lock() else {
                            break;
                        };
                        let Some(ref rx_inner) = *guard else {
                            break;
                        };
                        rx_inner.recv().ok()
                    };
                    let Some((idx, label, raw)) = item else {
                        break;
                    };
                    let step = check_cancelled(cancel).and_then(|()| {
                        prepare_single_page_bytes(
                            idx,
                            &label,
                            raw,
                            None,
                            chapters_ref[idx].clone(),
                            options,
                            budget_ref,
                            spool,
                            &mut decode_buf,
                        )
                    });
                    match step {
                        Ok((batch, batch_pre)) => {
                            if is_cancelled(cancel) {
                                if let Ok(mut g) = rx_slot_ref.lock() {
                                    *g = None;
                                }
                                break;
                            }
                            let src_b: u64 = batch.iter().map(|p| p.source_bytes).sum();
                            let out_b: u64 = batch.iter().map(|p| p.bytes).sum();
                            if let Ok(mut slots) = results_ref.lock() {
                                slots[idx] = Some((batch, batch_pre));
                            }
                            if let Ok(mut guard) = tracker_ref.lock() {
                                guard.0 += 1;
                                guard.1 += src_b;
                                guard.2 += out_b;
                                let stats = PrepareStats {
                                    done: guard.0,
                                    total,
                                    source_bytes: guard.1,
                                    output_bytes: guard.2,
                                };
                                (guard.3)(stats);
                            }
                        }
                        Err(err) => {
                            failed_ref.store(true, AtomicOrdering::Relaxed);
                            if let Ok(mut slot) = first_error_ref.lock()
                                && slot.is_none()
                            {
                                *slot = Some(err);
                            }
                            if let Ok(mut g) = rx_slot_ref.lock() {
                                *g = None;
                            }
                            break;
                        }
                    }
                }
            });
        }

        // Run the sequential archive decompressor on the calling thread while workers decode in parallel.
        let mut channel_closed_by_worker = false;
        let stream_res = stream.stream_pages_cancellable(
            cancel,
            Some(failed_ref),
            |page_idx, rel_path, bytes| {
                if failed_ref.load(AtomicOrdering::Relaxed) || is_cancelled(cancel) {
                    channel_closed_by_worker = true;
                    return Ok(());
                }
                if tx.send((page_idx, PathBuf::from(rel_path), bytes)).is_err() {
                    channel_closed_by_worker = true;
                }
                Ok(())
            },
        );
        drop(tx);
        match stream_res {
            Ok((_, comic_info_xml)) => Ok(comic_info_xml),
            Err(err) => {
                if !channel_closed_by_worker && !failed_ref.load(AtomicOrdering::Relaxed) {
                    failed_ref.store(true, AtomicOrdering::Relaxed);
                    if let Ok(mut g) = rx_slot_ref.lock() {
                        *g = None;
                    }
                }
                Err(err)
            }
        }
    });

    check_cancelled(cancel)?;
    if let Some(err) = first_error.into_inner().ok().flatten() {
        return Err(err);
    }
    let comic_info_xml = producer_res?;
    if let Some(spool_lock) = spool {
        spool_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Media spool lock poisoned."))?
            .flush()?;
    }
    let slots = results
        .into_inner()
        .map_err(|_| anyhow::anyhow!("Image preparation worker panicked."))?;
    let mut pages = Vec::with_capacity(total);
    let mut precomputed = Vec::with_capacity(total);
    for slot in slots {
        let (batch, batch_pre) =
            slot.ok_or_else(|| anyhow::anyhow!("A page failed to prepare."))?;
        pages.extend(batch);
        precomputed.extend(batch_pre);
    }
    Ok((pages, precomputed, comic_info_xml))
}

struct PendingStitchPage {
    idx: usize,
    label: PathBuf,
    img: DynamicImage,
    transformed: bool,
    source_bytes: u64,
    src_format: Option<ImageFormat>,
    orig_color: ImgColorType,
    original: Option<Vec<u8>>,
    passthrough_ref: Option<PassthroughSourceRef>,
    chapter: Option<String>,
}

/// Bounded-RAM (`<= 2` decoded pages in memory) sliding-window auto-stitcher used when
/// `ImageOptions::auto_stitch_spreads` is enabled. Never stitches page 0 (cover), never crosses
/// chapter boundaries, respects RTL vs LTR reading order, and bypasses `SpreadMode::Split` on
/// freshly stitched spreads so they remain intact wide double-page spreads in KFX.
struct AutoStitchPipeline {
    total: usize,
    done: usize,
    src_acc: u64,
    out_acc: u64,
    pending: Option<PendingStitchPage>,
    pages: Vec<PreparedPage>,
    precomputed: Vec<PrecomputedPageAssets>,
    decode_buf: Vec<u8>,
}

impl AutoStitchPipeline {
    fn new(total: usize) -> Self {
        Self {
            total,
            done: 0,
            src_acc: 0,
            out_acc: 0,
            pending: None,
            pages: Vec::with_capacity(total),
            precomputed: Vec::with_capacity(total),
            decode_buf: Vec::new(),
        }
    }

    fn emit_batch<F>(
        &mut self,
        batch: Vec<PreparedPage>,
        batch_pre: Vec<PrecomputedPageAssets>,
        source_pages_consumed: usize,
        progress: &mut F,
    ) where
        F: FnMut(PrepareStats),
    {
        for p in &batch {
            self.src_acc += p.source_bytes;
            self.out_acc += p.bytes;
        }
        self.pages.extend(batch);
        self.precomputed.extend(batch_pre);
        self.done = self
            .done
            .saturating_add(source_pages_consumed)
            .min(self.total);
        progress(PrepareStats {
            done: self.done,
            total: self.total,
            source_bytes: self.src_acc,
            output_bytes: self.out_acc,
        });
    }

    fn flush_single<F>(
        &mut self,
        page: PendingStitchPage,
        options: &ImageOptions,
        spool: Option<&Mutex<MediaSpool>>,
        progress: &mut F,
    ) -> Result<()>
    where
        F: FnMut(PrepareStats),
    {
        let (batch, batch_pre) = match page.img {
            DynamicImage::ImageLuma8(gray) if page.idx > 0 => prepare_decoded_luma_pages(
                page.idx,
                &page.label,
                gray,
                page.transformed,
                page.source_bytes,
                page.src_format,
                page.original,
                page.passthrough_ref.as_ref(),
                page.chapter,
                options,
                spool,
                &mut self.decode_buf,
            )?,
            other => {
                let rgb = into_flatten_to_rgb(other);
                prepare_decoded_rgb_pages(
                    page.idx,
                    &page.label,
                    rgb,
                    page.transformed,
                    Some(page.source_bytes),
                    page.src_format,
                    page.orig_color,
                    page.original,
                    page.passthrough_ref.as_ref(),
                    page.chapter,
                    options,
                    spool,
                    &mut self.decode_buf,
                )?
            }
        };
        self.emit_batch(batch, batch_pre, 1, progress);
        Ok(())
    }

    fn try_stitch_or_advance<F>(
        &mut self,
        second: PendingStitchPage,
        is_chapter_boundary: bool,
        options: &ImageOptions,
        spool: Option<&Mutex<MediaSpool>>,
        progress: &mut F,
    ) -> Result<()>
    where
        F: FnMut(PrepareStats),
    {
        let Some(first) = self.pending.take() else {
            self.pending = Some(second);
            return Ok(());
        };

        let rtl = options.direction.eq_ignore_ascii_case("rtl");
        let should_stitch = if is_chapter_boundary {
            false
        } else {
            match (&first.img, &second.img) {
                (DynamicImage::ImageLuma8(g1), DynamicImage::ImageLuma8(g2)) => {
                    analyze_spread_seam_luma(g1, g2, rtl).should_stitch
                }
                _ => {
                    let r1 = first.img.to_rgb8();
                    let r2 = second.img.to_rgb8();
                    analyze_spread_seam_rgb(&r1, &r2, rtl).should_stitch
                }
            }
        };

        if should_stitch {
            let mut stitch_opts = options.clone();
            // Never immediately re-split a freshly auto-stitched double-page spread!
            stitch_opts.spread_mode = SpreadMode::Keep;
            let combined_src_bytes = first.source_bytes.saturating_add(second.source_bytes);
            let combined_chapter = first.chapter.or(second.chapter);
            let (batch, batch_pre) = match (first.img, second.img) {
                (DynamicImage::ImageLuma8(g1), DynamicImage::ImageLuma8(g2)) => {
                    let stitched = stitch_spread_halves_luma(&g1, &g2, rtl);
                    prepare_decoded_luma_pages(
                        first.idx,
                        &first.label,
                        stitched,
                        true,
                        combined_src_bytes,
                        None,
                        None,
                        None,
                        combined_chapter,
                        &stitch_opts,
                        spool,
                        &mut self.decode_buf,
                    )?
                }
                (img1, img2) => {
                    let r1 = into_flatten_to_rgb(img1);
                    let r2 = into_flatten_to_rgb(img2);
                    let stitched = stitch_spread_halves_rgb(&r1, &r2, rtl);
                    prepare_decoded_rgb_pages(
                        first.idx,
                        &first.label,
                        stitched,
                        true,
                        Some(combined_src_bytes),
                        None,
                        ImgColorType::Rgb8,
                        None,
                        None,
                        combined_chapter,
                        &stitch_opts,
                        spool,
                        &mut self.decode_buf,
                    )?
                }
            };
            self.emit_batch(batch, batch_pre, 2, progress);
            Ok(())
        } else {
            self.flush_single(first, options, spool, progress)?;
            self.pending = Some(second);
            Ok(())
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_raw<F>(
        &mut self,
        idx: usize,
        label: PathBuf,
        original: Vec<u8>,
        passthrough_ref: Option<PassthroughSourceRef>,
        chapter: Option<String>,
        is_chapter_boundary: bool,
        options: &ImageOptions,
        budget: &DecodeBudget,
        spool: Option<&Mutex<MediaSpool>>,
        progress: &mut F,
    ) -> Result<()>
    where
        F: FnMut(PrepareStats),
    {
        // Page 0 is always the cover — never stitch it with page 1.
        if idx == 0 {
            let (batch, batch_pre) = prepare_single_page_bytes(
                idx,
                &label,
                original,
                passthrough_ref.as_ref(),
                chapter,
                options,
                budget,
                spool,
                &mut self.decode_buf,
            )?;
            self.emit_batch(batch, batch_pre, 1, progress);
            return Ok(());
        }

        let source_bytes = original.len() as u64;
        let reader = ImageReader::new(Cursor::new(&original))
            .with_guessed_format()
            .with_context(|| format!("Couldn't identify image format for {}", label.display()))?;
        let src_format = reader.format();
        let mut decoder = reader
            .into_decoder()
            .with_context(|| format!("Couldn't decode {}", label.display()))?;
        let (peek_w, peek_h) = decoder.dimensions();
        if peek_w == 0 || peek_h == 0 {
            bail!("Image has zero dimensions: {}", label.display());
        }
        let orig_color = decoder.color_type();
        let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
        let est = (peek_w as usize)
            .saturating_mul(peek_h as usize)
            .saturating_mul(if orig_color == ImgColorType::L8 { 3 } else { 6 });
        let _permit = budget.acquire(est);
        let mut decoded = DynamicImage::from_decoder(decoder)
            .with_context(|| format!("Couldn't load image pixels for {}", label.display()))?;
        if orientation != Orientation::NoTransforms {
            decoded.apply_orientation(orientation);
        }
        let cand = PendingStitchPage {
            idx,
            label,
            img: decoded,
            transformed: orientation != Orientation::NoTransforms,
            source_bytes,
            src_format,
            orig_color,
            original: Some(original),
            passthrough_ref,
            chapter,
        };
        self.try_stitch_or_advance(cand, is_chapter_boundary, options, spool, progress)
    }

    #[allow(clippy::too_many_arguments)]
    fn push_rgb<F>(
        &mut self,
        idx: usize,
        label: PathBuf,
        rgb: RgbImage,
        chapter: Option<String>,
        is_chapter_boundary: bool,
        options: &ImageOptions,
        budget: &DecodeBudget,
        spool: Option<&Mutex<MediaSpool>>,
        progress: &mut F,
    ) -> Result<()>
    where
        F: FnMut(PrepareStats),
    {
        if idx == 0 {
            let (batch, batch_pre) = prepare_single_page_rgb(
                idx,
                &label,
                rgb,
                chapter,
                options,
                budget,
                spool,
                &mut self.decode_buf,
            )?;
            self.emit_batch(batch, batch_pre, 1, progress);
            return Ok(());
        }
        let (w, h) = rgb.dimensions();
        let source_bytes = (w as u64).saturating_mul(h as u64).saturating_mul(3);
        let cand = PendingStitchPage {
            idx,
            label,
            img: DynamicImage::ImageRgb8(rgb),
            transformed: false,
            source_bytes,
            src_format: None,
            orig_color: ImgColorType::Rgb8,
            original: None,
            passthrough_ref: None,
            chapter,
        };
        self.try_stitch_or_advance(cand, is_chapter_boundary, options, spool, progress)
    }

    fn finish<F>(
        &mut self,
        options: &ImageOptions,
        spool: Option<&Mutex<MediaSpool>>,
        progress: &mut F,
    ) -> Result<()>
    where
        F: FnMut(PrepareStats),
    {
        if let Some(last) = self.pending.take() {
            self.flush_single(last, options, spool, progress)?;
        }
        Ok(())
    }
}

#[cfg(test)]
pub fn prepare_pages_into_spool<F>(
    paths: &[PathBuf],
    compress: bool,
    spool: Option<&Mutex<MediaSpool>>,
    progress: F,
) -> Result<Vec<PreparedPage>>
where
    F: FnMut(PrepareStats) + Send,
{
    let root = paths
        .first()
        .and_then(|p| p.parent())
        .unwrap_or_else(|| Path::new(""));
    prepare_comic_into_spool(
        ComicPageInputs::Folder { root, paths },
        &ImageOptions::simple(compress),
        spool,
        progress,
    )
}

/// Fast direct `zune-jpeg` RGB decode for straightforward 1-ch/3-ch JPEGs without EXIF/APP14.
pub(crate) fn try_decode_simple_jpeg_rgb(raw: &[u8]) -> Option<RgbImage> {
    let (w, h, _comps) = peek_simple_jpeg_no_exif(raw)?;
    let opts = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGB)
        .set_max_width(u16::MAX as usize)
        .set_max_height(u16::MAX as usize);
    let mut zdec = JpegDecoder::new_with_options(ZCursor::new(raw), opts);
    let pixels = zdec.decode().ok()?;
    let expected = (w as usize).checked_mul(h as usize)?.checked_mul(3)?;
    if pixels.len() != expected {
        return None;
    }
    RgbImage::from_raw(w, h, pixels)
}

/// Decode cover bytes once into an orientation-corrected opaque `RgbImage`.
pub(crate) fn decode_cover_to_rgb(raw: &[u8]) -> Result<RgbImage> {
    if let Some(rgb) = try_decode_simple_jpeg_rgb(raw) {
        return Ok(rgb);
    }
    let reader = ImageReader::new(Cursor::new(raw))
        .with_guessed_format()
        .context("Couldn't identify cover image format")?;
    let mut decoder = reader
        .into_decoder()
        .context("Couldn't decode cover image")?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut decoded = DynamicImage::from_decoder(decoder).context("Couldn't load cover pixels")?;
    if orientation != Orientation::NoTransforms {
        decoded.apply_orientation(orientation);
    }
    Ok(into_flatten_to_rgb(decoded))
}

/// Resize an already-decoded cover `RgbImage` to fit within `(max_w, max_h)` using SIMD Bilinear
/// and encode as an opaque baseline JPEG at `quality`.
pub(crate) fn encode_cover_thumbnail_from_rgb(
    rgb: &RgbImage,
    max_w: u32,
    max_h: u32,
    quality: u8,
) -> Result<Vec<u8>> {
    let (w, h) = rgb.dimensions();
    if w > max_w || h > max_h {
        let (tw, th) = fit_dimensions(w, h, max_w, max_h);
        let resized = resize_rgb_fast(rgb, tw, th, ResamplingFunction::Bilinear);
        encode_rgb_jpeg(&resized, false, quality)
    } else {
        encode_rgb_jpeg(rgb, false, quality)
    }
}

/// Write a lightweight RGB JPEG thumbnail (max 280×400 px) directly from an already-decoded
/// `RgbImage` (avoiding a throwaway intermediate JPEG encode → decode roundtrip).
pub(crate) fn save_cover_thumbnail_from_rgb(rgb: &RgbImage, dest: &Path) -> Result<()> {
    let jpeg = encode_cover_thumbnail_from_rgb(rgb, 280, 400, 82)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = dest.with_extension("thumb.tmp");
    fs::write(&tmp, &jpeg)?;
    crate::platform::replace_file(&tmp, dest)?;
    Ok(())
}

/// Write a lightweight RGB JPEG thumbnail (max 280×400 px) for the desktop UI so queueing
/// dozens of comics/books with multi-megapixel covers never bloats GPU texture memory.
pub fn save_cover_thumbnail_from_bytes(raw: &[u8], dest: &Path) -> Result<()> {
    let rgb = decode_cover_to_rgb(raw)?;
    save_cover_thumbnail_from_rgb(&rgb, dest)
}

pub fn save_cover_thumbnail_from_file(src: &Path, dest: &Path) -> Result<()> {
    let raw = fs::read(src).with_context(|| format!("Couldn't read cover {}", src.display()))?;
    save_cover_thumbnail_from_bytes(&raw, dest)
}

#[cfg(test)]
pub fn prepare_pages<F>(
    paths: &[PathBuf],
    compress: bool,
    mut progress: F,
) -> Result<Vec<PreparedPage>>
where
    F: FnMut(usize, usize) + Send,
{
    prepare_pages_into_spool(paths, compress, None, move |stats| {
        progress(stats.done, stats.total);
    })
}

fn blend_rgba8_to_rgb(rgba_raw: &[u8], w: u32, h: u32) -> RgbImage {
    let mut out = RgbImage::new(w, h);
    let dst_raw: &mut [u8] = out.as_mut();
    for (dst, src) in dst_raw
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .zip(rgba_raw.as_chunks::<4>().0.iter())
    {
        let [r, g, b, a] = *src;
        if a == 255 {
            dst[0] = r;
            dst[1] = g;
            dst[2] = b;
        } else if a == 0 {
            dst[0] = 255;
            dst[1] = 255;
            dst[2] = 255;
        } else {
            let a32 = a as u32;
            let inv = 255 - a32;
            let tr = r as u32 * a32 + 255 * inv + 128;
            let tg = g as u32 * a32 + 255 * inv + 128;
            let tb = b as u32 * a32 + 255 * inv + 128;
            dst[0] = ((tr + (tr >> 8)) >> 8) as u8;
            dst[1] = ((tg + (tg >> 8)) >> 8) as u8;
            dst[2] = ((tb + (tb >> 8)) >> 8) as u8;
        }
    }
    out
}

/// Compact RGBA8 -> opaque RGB8 over white **in place** inside `rgba`'s existing allocation.
fn blend_rgba8_in_place_to_rgb(rgba: image::RgbaImage) -> RgbImage {
    let (w, h) = rgba.dimensions();
    let mut buf = rgba.into_raw();
    let pixels = (w as usize) * (h as usize);
    let mut dst_i = 0usize;
    let mut src_i = 0usize;
    for _ in 0..pixels {
        let r = buf[src_i];
        let g = buf[src_i + 1];
        let b = buf[src_i + 2];
        let a = buf[src_i + 3];
        if a == 255 {
            buf[dst_i] = r;
            buf[dst_i + 1] = g;
            buf[dst_i + 2] = b;
        } else if a == 0 {
            buf[dst_i] = 255;
            buf[dst_i + 1] = 255;
            buf[dst_i + 2] = 255;
        } else {
            let a32 = a as u32;
            let inv = 255 - a32;
            let tr = r as u32 * a32 + 255 * inv + 128;
            let tg = g as u32 * a32 + 255 * inv + 128;
            let tb = b as u32 * a32 + 255 * inv + 128;
            buf[dst_i] = ((tr + (tr >> 8)) >> 8) as u8;
            buf[dst_i + 1] = ((tg + (tg >> 8)) >> 8) as u8;
            buf[dst_i + 2] = ((tb + (tb >> 8)) >> 8) as u8;
        }
        src_i += 4;
        dst_i += 3;
    }
    buf.truncate(pixels * 3);
    RgbImage::from_raw(w, h, buf).expect("compacted RGBA->RGB buffer size matches dimensions")
}

/// Consume a `DynamicImage` into an opaque `RgbImage` without cloning when it is already `Rgb8`,
/// and compacting `Rgba8` in place with zero extra multi-megabyte allocations.
pub(crate) fn into_flatten_to_rgb(img: DynamicImage) -> RgbImage {
    match img {
        DynamicImage::ImageRgb8(rgb) => rgb,
        DynamicImage::ImageRgba8(rgba) => blend_rgba8_in_place_to_rgb(rgba),
        other if other.color().has_alpha() => blend_rgba8_in_place_to_rgb(other.into_rgba8()),
        other => other.into_rgb8(),
    }
}

pub(crate) fn flatten_to_rgb(img: &DynamicImage) -> RgbImage {
    if let Some(rgba) = img.as_rgba8() {
        let (w, h) = rgba.dimensions();
        blend_rgba8_to_rgb(rgba.as_raw(), w, h)
    } else if img.color().has_alpha() {
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        blend_rgba8_to_rgb(rgba.as_raw(), w, h)
    } else {
        img.to_rgb8()
    }
}

pub(crate) fn encode_opaque_jpeg_rgb(rgb: &RgbImage, quality: u8) -> Result<Vec<u8>> {
    encode_rgb_jpeg(rgb, false, quality)
}

pub(crate) fn encode_opaque_jpeg_luma(
    luma: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>> {
    encode_luma_jpeg_inner(luma, width, height, quality, false)
}

/// 8-byte SWAR search for `0xFF` in a JPEG bitstream (8 bytes per iteration, zero `unsafe`).
#[inline]
fn find_0xff(haystack: &[u8]) -> Option<usize> {
    let (chunks, rem) = haystack.as_chunks::<8>();
    for (ci, chunk) in chunks.iter().enumerate() {
        let word = u64::from_ne_bytes(*chunk);
        let inv = !word;
        // High bit of each byte is set iff that byte in `inv` was `0x00` (i.e. `word` byte == `0xFF`).
        let mask = inv.wrapping_sub(0x0101_0101_0101_0101) & !inv & 0x8080_8080_8080_8080;
        if mask != 0 {
            #[cfg(target_endian = "little")]
            let lane = (mask.trailing_zeros() >> 3) as usize;
            #[cfg(target_endian = "big")]
            let lane = (mask.leading_zeros() >> 3) as usize;
            return Some(ci * 8 + lane);
        }
    }
    let base = chunks.len() * 8;
    rem.iter().position(|&b| b == 0xFF).map(|i| base + i)
}

/// Returns `true` only if `data` is a complete, Kindle-safe 8-bit 1- or 3-component SOF0
/// baseline DCT JPEG with valid `SOS` and `EOI` markers and no restart markers (`DRI`/`RST0..7`),
/// progressive scans, CMYK channels, or 12-bit depth.
pub(crate) fn is_baseline_jpeg(data: &[u8]) -> bool {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return false;
    }
    let mut saw_sof0 = false;
    let mut saw_sos = false;
    let mut saw_eoi = false;
    let mut i = 2usize;
    while i < data.len() {
        if data[i] != 0xFF {
            return false;
        }
        while i < data.len() && data[i] == 0xFF {
            i += 1;
        }
        if i >= data.len() {
            return false;
        }
        let marker = data[i];
        i += 1;
        if marker == 0xD9 {
            saw_eoi = true;
            break;
        }
        if matches!(marker, 0xD0..=0xD7) {
            return false;
        }
        if marker == 0xD8 || marker == 0x01 {
            continue;
        }
        if marker == 0xC0 {
            // SOF0 header: [len_hi, len_lo, precision, height_hi, height_lo, width_hi, width_lo, num_components, ...]
            if i + 8 > data.len() {
                return false;
            }
            let seg_len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
            let precision = data[i + 2];
            let components = data[i + 7];
            if seg_len < 8
                || i + seg_len > data.len()
                || precision != 8
                || !matches!(components, 1 | 3)
            {
                return false;
            }
            saw_sof0 = true;
            i += seg_len;
            continue;
        }
        if matches!(marker, 0xC1..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            return false; // Progressive / arithmetic / lossless
        }
        if marker == 0xDD {
            // Define Restart Interval (DRI) => restart markers present in scan; re-encode cleanly
            return false;
        }
        if i + 2 > data.len() {
            return false;
        }
        let seg_len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > data.len() {
            return false;
        }
        i += seg_len;

        if marker == 0xDA {
            // Start of Scan: skip entropy-coded data using fast `memchr`-vectorized search.
            saw_sos = true;
            let mut found_next_marker = false;
            while i < data.len() {
                let Some(rel) = find_0xff(&data[i..]) else {
                    return false;
                };
                let marker_ff = i + rel;
                i = marker_ff;
                while i < data.len() && data[i] == 0xFF {
                    i += 1;
                }
                if i >= data.len() {
                    return false;
                }
                let b = data[i];
                if b == 0x00 {
                    // Byte-stuffed 0xFF inside entropy stream
                    i += 1;
                    continue;
                }
                if (0xD0..=0xD7).contains(&b) {
                    // Restart marker inside entropy-coded scan
                    return false;
                }
                // Rewind to the marker prefix so the outer loop handles EOI / next marker
                i = marker_ff;
                found_next_marker = true;
                break;
            }
            if !found_next_marker {
                return false;
            }
        }
    }
    saw_sof0 && saw_sos && saw_eoi
}

/// Returns `true` if a JPEG stream contains a `DRI` marker or restart markers (`RST0..7`)
/// inside its entropy-coded scan data (ignoring APP/EXIF/ICC metadata segments).
pub(crate) fn jpeg_scan_has_restart_marker(data: &[u8]) -> bool {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return false;
    }
    let mut i = 2usize;
    while i < data.len() {
        let Some(rel) = data[i..].iter().position(|&b| b == 0xFF) else {
            break;
        };
        i += rel;
        while i < data.len() && data[i] == 0xFF {
            i += 1;
        }
        if i >= data.len() {
            break;
        }
        let marker = data[i];
        i += 1;
        if marker == 0xD9 {
            break;
        }
        if marker == 0xDD || (0xD0..=0xD7).contains(&marker) {
            return true;
        }
        if marker == 0xD8 || marker == 0x01 {
            continue;
        }
        if i + 2 > data.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > data.len() {
            break;
        }
        i += seg_len;
        if marker == 0xDA {
            while i < data.len() {
                let Some(rel) = find_0xff(&data[i..]) else {
                    return false;
                };
                let marker_ff = i + rel;
                i = marker_ff;
                while i < data.len() && data[i] == 0xFF {
                    i += 1;
                }
                if i >= data.len() {
                    return false;
                }
                let b = data[i];
                if b == 0x00 {
                    i += 1;
                    continue;
                }
                if (0xD0..=0xD7).contains(&b) {
                    return true;
                }
                i = marker_ff;
                break;
            }
        }
    }
    false
}

/// Paper-tint-aware B&W detector:
/// - Forgives uniform subtle paper warmth/coolness (up to ±18 channel offset) and JPEG chroma noise
/// - Preserves any page with real color artwork, colored panels, or even small (~0.03%) colored SFX accents.
pub fn is_bw_page(rgb: &RgbImage) -> bool {
    is_bw_page_for_model(rgb, false)
}

/// Model-aware B&W detector. On color Kindle screens (`color_device = true`, e.g. Colorsoft),
/// uses tighter chroma and paper-tint thresholds so subtle sepia/pastel/watercolor pages remain RGB.
pub fn is_bw_page_for_model(rgb: &RgbImage, color_device: bool) -> bool {
    let total = (rgb.width() as u64) * (rgb.height() as u64);
    if total == 0 {
        return true;
    }

    let pixels = rgb.as_raw().as_chunks::<3>().0;

    // Pass 1: chunked `u32` channel sums (SIMD-vectorizable) + global max raw chroma.
    let mut sum_r: u64 = 0;
    let mut sum_g: u64 = 0;
    let mut sum_b: u64 = 0;
    let mut max_raw_chroma: u8 = 0;
    for chunk in pixels.chunks(16_384) {
        let mut cr: u32 = 0;
        let mut cg: u32 = 0;
        let mut cb: u32 = 0;
        let mut cmax: u8 = 0;
        for &[r, g, b] in chunk {
            cr += r as u32;
            cg += g as u32;
            cb += b as u32;
            let hi = r.max(g).max(b);
            let lo = r.min(g).min(b);
            cmax = cmax.max(hi - lo);
        }
        sum_r += cr as u64;
        sum_g += cg as u64;
        sum_b += cb as u64;
        max_raw_chroma = max_raw_chroma.max(cmax);
    }
    let avg_rg = ((sum_r as i64 - sum_g as i64) / total as i64) as i32;
    let avg_bg = ((sum_b as i64 - sum_g as i64) / total as i64) as i32;
    let avg_rb = avg_rg - avg_bg;

    let (tint_limit, tint_rb_limit, mild_chroma, mild_ppm, accent_res, accent_raw, accent_ppm) =
        if color_device {
            (8i32, 12i32, 10i32, 8u64, 14i32, 20i32, 1u64)
        } else {
            (18i32, 24i32, 16i32, 20u64, 22i32, 34i32, 3u64)
        };

    // If the whole page has a strong color cast (e.g., heavily tinted color scene), keep it color!
    if avg_rg.abs() > tint_limit || avg_bg.abs() > tint_limit || avg_rb.abs() > tint_rb_limit {
        return false;
    }

    // By triangle inequality, every pixel's residual chroma is bounded above by
    // `max_raw_chroma + max(|avg_rg|, |avg_bg|, |avg_rb|)`. When that bound is <= `mild_chroma`,
    // Pass 2 can never increment either counter — skip Pass 2 completely!
    let max_avg_tint = avg_rg.abs().max(avg_bg.abs()).max(avg_rb.abs());
    if (max_raw_chroma as i32) + max_avg_tint <= mild_chroma {
        return true;
    }

    // Pass 2: check per-pixel residual chroma relative to the subtle paper tint AND raw strong chroma,
    // early-exiting immediately once either budget is exceeded (makes color pages orders of magnitude faster).
    let max_mild = (total * mild_ppm) / 10_000;
    let max_accent = (total * accent_ppm) / 10_000;
    let mut residual_mild: u64 = 0;
    let mut strong_accent: u64 = 0;
    for &[r, g, b] in pixels {
        let ri = r as i32;
        let gi = g as i32;
        let bi = b as i32;
        let drg = (ri - gi - avg_rg).abs();
        let dbg = (bi - gi - avg_bg).abs();
        let drb = (ri - bi - avg_rb).abs();
        let res_chroma = drg.max(dbg).max(drb);
        if res_chroma > mild_chroma {
            residual_mild += 1;
            if residual_mild > max_mild {
                return false;
            }
            if res_chroma > accent_res {
                let raw_chroma = (r.max(g).max(b) - r.min(g).min(b)) as i32;
                if raw_chroma > accent_raw {
                    strong_accent += 1;
                    if strong_accent > max_accent {
                        return false;
                    }
                }
            }
        }
    }

    true
}

fn rgb_to_luma(rgb: &RgbImage) -> Vec<u8> {
    let pixels = rgb.as_raw().as_chunks::<3>().0;
    let mut luma = vec![0u8; pixels.len()];
    for (dst, &[r, g, b]) in luma.iter_mut().zip(pixels.iter()) {
        // 77 + 150 + 29 == 256 so neutral gray (r == g == b) maps identically without branching.
        *dst = ((77u16 * r as u16 + 150u16 * g as u16 + 29u16 * b as u16 + 128) >> 8) as u8;
    }
    luma
}

/// Guard against lifting low-key dark/moody night scenes that contain no white paper or bright
/// highlights at all (e.g., all pixels below luma 170). Early-exits in microseconds on any
/// standard comic or manga page.
pub(crate) fn has_highlights_for_scan_cleanup(rgb: &RgbImage) -> bool {
    let total = (rgb.width() as u64).saturating_mul(rgb.height() as u64);
    if total == 0 {
        return false;
    }
    let needed = (total / 200).max(1);
    let mut bright = 0u64;
    for &[r, g, b] in rgb.as_raw().as_chunks::<3>().0 {
        let luma = ((77u32 * r as u32 + 150u32 * g as u32 + 29u32 * b as u32 + 128) >> 8) as u8;
        if luma >= 170 {
            bright += 1;
            if bright >= needed {
                return true;
            }
        }
    }
    false
}

fn has_highlights_for_scan_cleanup_luma(luma: &[u8]) -> bool {
    let total = luma.len() as u64;
    if total == 0 {
        return false;
    }
    let needed = (total / 200).max(1);
    let mut bright = 0u64;
    for &y in luma {
        if y >= 170 {
            bright += 1;
            if bright >= needed {
                return true;
            }
        }
    }
    false
}

/// Gentle true-black / pure-white auto-leveling for B&W comic pages.
///
/// Snaps washed-out dark-gray ink (up to level 36) to true `#000000` and dingy
/// off-white paper (down to level 230) to pure `#FFFFFF` while smoothly rescaling
/// midtones/screentones. Skips low-contrast or dark-mood scenes so art isn't distorted.
/// Returns `true` if pixel values were adjusted.
#[cfg_attr(not(test), allow(dead_code))]
pub fn auto_level_bw(luma: &mut [u8]) -> bool {
    if luma.is_empty() {
        return false;
    }
    let mut hist = [0u64; 256];
    for &v in luma.iter() {
        hist[v as usize] += 1;
    }
    let total = luma.len() as u64;
    let percentile = |num: u64, den: u64| -> u8 {
        let target = (total * num) / den;
        let mut acc = 0u64;
        for (val, &count) in hist.iter().enumerate() {
            acc += count;
            if acc >= target {
                return val as u8;
            }
        }
        255
    };

    let p01 = percentile(1, 100);
    let p02 = percentile(2, 100);
    let p98 = percentile(98, 100);

    // Guard: only level pages that clearly have dark ink and light paper
    if p02 > 64 || p98 < 210 {
        return false;
    }

    let black_point: u8 = if p01 > 0 {
        p01.min(36)
    } else {
        let dark_noise: u64 = hist[1..=8].iter().sum();
        if dark_noise > 0 && hist[0] > 0 { 6 } else { 0 }
    };
    let white_point: u8 = p98.max(230);

    if black_point == 0 && white_point == 255 {
        return false;
    }
    if white_point.saturating_sub(black_point) < 160 {
        return false;
    }

    let mut lut = [0u8; 256];
    let span = (white_point - black_point) as u32;
    for v in 0..=255u32 {
        lut[v as usize] = if v <= black_point as u32 {
            0
        } else if v >= white_point as u32 {
            255
        } else {
            (((v - black_point as u32) * 255 + span / 2) / span) as u8
        };
    }

    let mut changed = false;
    for px in luma.iter_mut() {
        let mapped = lut[*px as usize];
        if mapped != *px {
            *px = mapped;
            changed = true;
        }
    }
    changed
}

fn encode_adaptive_luma_jpeg(
    luma: &[u8],
    width: u32,
    height: u32,
    path: &Path,
    _decode_buf: &mut Vec<u8>,
) -> Result<(Vec<u8>, f64)> {
    // Hoist constant-page check once before any FDCT or quality search: a uniform page encodes
    // losslessly at Q=58 in a single pass with zero re-decodes.
    if is_constant_luma(luma) {
        let bytes = encode_luma_jpeg_inner(luma, width, height, 58, false)?;
        return Ok((bytes, 99.0));
    }

    if let Some((bytes, score)) =
        crate::engine::fast_jpeg::encode_adaptive_luma_jpeg_fast(luma, width, height)?
    {
        return Ok((bytes, score));
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    bail!("This image could not be encoded without excessive quality loss: {name}");
}

fn is_constant_luma(luma: &[u8]) -> bool {
    let Some(&first) = luma.first() else {
        return true;
    };
    luma.iter().all(|&b| b == first)
}

fn encode_luma_jpeg_with_guard_into(
    luma: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    path: &Path,
    _decode_buf: &mut Vec<u8>,
) -> Result<(Vec<u8>, f64)> {
    let is_const = is_constant_luma(luma);
    if let Some((bytes, score)) = crate::engine::fast_jpeg::encode_luma_jpeg_with_guard_fast(
        luma, width, height, quality, is_const,
    )? {
        return Ok((bytes, score));
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    bail!("This image could not be encoded without excessive quality loss: {name}");
}

#[cfg(test)]
fn encode_jpeg_with_guard(
    rgb: &RgbImage,
    gray: bool,
    quality: u8,
    path: &Path,
) -> Result<(Vec<u8>, f64)> {
    let mut decode_buf = Vec::new();
    encode_jpeg_with_guard_into(rgb, gray, quality, path, &mut decode_buf)
}

fn encode_jpeg_with_guard_into(
    rgb: &RgbImage,
    gray: bool,
    quality: u8,
    path: &Path,
    decode_buf: &mut Vec<u8>,
) -> Result<(Vec<u8>, f64)> {
    if gray {
        // Hoist `rgb_to_luma` ONCE instead of recomputing per encode + per PSNR probe.
        let (w, h) = rgb.dimensions();
        let luma = rgb_to_luma(rgb);
        return encode_luma_jpeg_with_guard_into(&luma, w, h, quality, path, decode_buf);
    }

    let candidate = encode_rgb_jpeg_with_sampling(rgb, false, quality, SamplingFactor::F_2_2)?;
    let psnr = compute_rgb_psnr_into(rgb, &candidate, decode_buf)?;
    if psnr >= 33.0 {
        return Ok((candidate, psnr));
    }

    // Crisp digital color comics, webtoons, and saturated lettering have sharp chroma edges that
    // lose >10 dB under 4:2:0 subsampling even at Q=100; upgrade to baseline 4:4:4 chroma cleanly.
    let full_chroma =
        encode_rgb_jpeg_with_sampling(rgb, false, quality.max(92), SamplingFactor::F_1_1)?;
    let full_chroma_psnr = compute_rgb_psnr_into(rgb, &full_chroma, decode_buf)?;
    if full_chroma_psnr >= 33.0 {
        return Ok((full_chroma, full_chroma_psnr));
    }

    let fallback = encode_rgb_jpeg_with_sampling(rgb, false, 100, SamplingFactor::F_1_1)?;
    let fallback_psnr = compute_rgb_psnr_into(rgb, &fallback, decode_buf)?;
    if fallback_psnr < 33.0 {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        bail!("This image could not be encoded without excessive quality loss: {name}");
    }
    Ok((fallback, fallback_psnr))
}

fn encode_rgb_jpeg(rgb: &RgbImage, gray: bool, quality: u8) -> Result<Vec<u8>> {
    encode_rgb_jpeg_with_sampling(
        rgb,
        gray,
        quality,
        if gray {
            SamplingFactor::F_1_1
        } else {
            SamplingFactor::F_2_2
        },
    )
}

fn encode_rgb_jpeg_with_sampling(
    rgb: &RgbImage,
    gray: bool,
    quality: u8,
    sampling: SamplingFactor,
) -> Result<Vec<u8>> {
    let (w, h) = rgb.dimensions();
    if gray {
        let luma = rgb_to_luma(rgb);
        // Guard against degenerate single-symbol optimized Huffman tables on blank grayscale pages.
        let opt = !is_constant_luma(&luma);
        crate::engine::fast_jpeg::encode_luma_jpeg_fast(&luma, w, h, quality, opt)
    } else {
        crate::engine::fast_jpeg::encode_rgb_jpeg_fast(rgb.as_raw(), w, h, quality, sampling)
    }
}

fn encode_luma_jpeg_inner(
    luma: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    optimize_huffman: bool,
) -> Result<Vec<u8>> {
    crate::engine::fast_jpeg::encode_luma_jpeg_fast(luma, width, height, quality, optimize_huffman)
}

fn psnr_from_sq_sum(sq_sum: u64, count: usize) -> f64 {
    if count == 0 || sq_sum == 0 {
        return 99.0;
    }
    let mse = sq_sum as f64 / count as f64;
    10.0 * (255.0 * 255.0 / mse).log10()
}

/// SIMD-vectorizable chunked `u32` squared-error accumulation (`32_768 * 255^2 < u32::MAX`).
#[inline]
fn mse_sq_sum_u8(reference: &[u8], decoded: &[u8]) -> u64 {
    let mut sq_sum: u64 = 0;
    for (ca, cb) in reference.chunks(32_768).zip(decoded.chunks(32_768)) {
        let mut chunk_sum: u32 = 0;
        for (&a, &b) in ca.iter().zip(cb.iter()) {
            let d = a.abs_diff(b) as u32;
            chunk_sum += d * d;
        }
        sq_sum += chunk_sum as u64;
    }
    sq_sum
}

fn decode_jpeg_into_buf(
    jpeg_bytes: &[u8],
    colorspace: ColorSpace,
    expected_len: usize,
    decode_buf: &mut Vec<u8>,
) -> Result<()> {
    let opts = DecoderOptions::default()
        .jpeg_set_out_colorspace(colorspace)
        .set_max_width(u16::MAX as usize)
        .set_max_height(u16::MAX as usize);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(jpeg_bytes), opts);
    decoder.decode_headers().map_err(|e| {
        anyhow::anyhow!("Failed to parse encoded JPEG headers for quality check: {e}")
    })?;
    let out_size = decoder
        .output_buffer_size()
        .context("Encoded JPEG had unknown output dimensions")?;
    if out_size != expected_len || expected_len == 0 {
        bail!("Decoded image dimensions did not match reference");
    }
    if decode_buf.len() < out_size {
        decode_buf.resize(out_size, 0);
    }
    decoder
        .decode_into(&mut decode_buf[..out_size])
        .map_err(|e| anyhow::anyhow!("Failed to re-decode encoded JPEG for quality check: {e}"))?;
    Ok(())
}

fn compute_rgb_psnr_into(
    reference: &RgbImage,
    jpeg_bytes: &[u8],
    decode_buf: &mut Vec<u8>,
) -> Result<f64> {
    let ref_raw = reference.as_raw();
    decode_jpeg_into_buf(jpeg_bytes, ColorSpace::RGB, ref_raw.len(), decode_buf)?;
    let sq_sum = mse_sq_sum_u8(ref_raw, &decode_buf[..ref_raw.len()]);
    Ok(psnr_from_sq_sum(sq_sum, ref_raw.len()))
}

#[cfg(test)]
fn compute_luma_psnr_into(
    reference: &[u8],
    jpeg_bytes: &[u8],
    decode_buf: &mut Vec<u8>,
) -> Result<f64> {
    decode_jpeg_into_buf(jpeg_bytes, ColorSpace::Luma, reference.len(), decode_buf)?;
    let sq_sum = mse_sq_sum_u8(reference, &decode_buf[..reference.len()]);
    Ok(psnr_from_sq_sum(sq_sum, reference.len()))
}

// ============================================================================
// Compact 1-Bit B&W / 4-Bit Grayscale PNG Encoders (for Pure B&W Manga Pages)
// ============================================================================

fn png_crc32(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (n, slot) in t.iter_mut().enumerate() {
            let mut c = n as u32;
            for _ in 0..8 {
                c = if (c & 1) != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *slot = c;
        }
        t
    });
    let mut crc = 0xFFFF_FFFFu32;
    for &b in chunk_type.iter().chain(data.iter()) {
        crc = table[((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let crc = png_crc32(chunk_type, data);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn encode_packed_gray_png(
    width: u32,
    height: u32,
    bit_depth: u8,
    packed_rows: &[u8],
    row_bytes: usize,
) -> Result<Vec<u8>> {
    use flate2::{Compression, write::ZlibEncoder};

    let h = height as usize;
    let mut encoder = ZlibEncoder::new(
        Vec::with_capacity(packed_rows.len() / 4),
        Compression::new(6),
    );
    let mut prev_row = vec![0u8; row_bytes];
    let mut filtered_up = vec![0u8; row_bytes];
    let mut filtered_sub = vec![0u8; row_bytes];

    for y in 0..h {
        let cur = &packed_rows[y * row_bytes..(y + 1) * row_bytes];
        // Pick the best PNG filter per scanline among None (0), Sub (1), and Up (2) using
        // minimum signed-byte magnitude heuristic (super fast and huge win on manga borders/bubbles).
        let mut score_none: u64 = 0;
        let mut score_sub: u64 = 0;
        let mut score_up: u64 = 0;
        let mut left = 0u8;
        for x in 0..row_bytes {
            let b = cur[x];
            let s = b.wrapping_sub(left);
            let u = b.wrapping_sub(prev_row[x]);
            filtered_sub[x] = s;
            filtered_up[x] = u;
            left = b;
            score_none += u64::from((b as i8).unsigned_abs());
            score_sub += u64::from((s as i8).unsigned_abs());
            score_up += u64::from((u as i8).unsigned_abs());
        }
        if score_up <= score_none && score_up <= score_sub {
            encoder.write_all(&[2u8])?;
            encoder.write_all(&filtered_up)?;
        } else if score_sub <= score_none {
            encoder.write_all(&[1u8])?;
            encoder.write_all(&filtered_sub)?;
        } else {
            encoder.write_all(&[0u8])?;
            encoder.write_all(cur)?;
        }
        prev_row.copy_from_slice(cur);
    }
    let idat = encoder.finish()?;

    let mut out = Vec::with_capacity(8 + 25 + idat.len() + 24);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = bit_depth;
    ihdr[9] = 0; // Color type 0 = Grayscale
    ihdr[10] = 0; // Deflate
    ihdr[11] = 0; // Adaptive filter
    ihdr[12] = 0; // Non-interlaced
    write_png_chunk(&mut out, b"IHDR", &ihdr);
    write_png_chunk(&mut out, b"IDAT", &idat);
    write_png_chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

/// Encode 8-bit grayscale `luma` into a 1-bit Grayscale PNG (`color_type=0, bit_depth=1`)
/// using Atkinson error diffusion (crisp manga line art & natural screentone shading with
/// solid black/white ink-and-paper snapping; empirically ~60–72% smaller than grayscale JPEG
/// and natively decoded by Kindle `libYJR`/`libpng` even above 1920px).
pub(crate) fn encode_1bit_atkinson_png(luma: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w.div_ceil(8);
    let mut packed = vec![0u8; row_bytes * h];
    let mut err_cur = vec![0i16; w + 4];
    let mut err_next1 = vec![0i16; w + 4];
    let mut err_next2 = vec![0i16; w + 4];

    for y in 0..h {
        let src = &luma[y * w..(y + 1) * w];
        let dst = &mut packed[y * row_bytes..(y + 1) * row_bytes];
        for x in 0..w {
            let orig = i16::from(src[x]);
            let val = (orig + err_cur[x + 1]).clamp(0, 255);
            // Snap pure ink/paper to prevent stray speckle in clean white gutters.
            let is_white = if orig <= 16 {
                false
            } else if orig >= 239 {
                true
            } else {
                val >= 128
            };
            if is_white {
                dst[x >> 3] |= 1u8 << (7 - (x & 7));
            }
            let quant = if is_white { 255i16 } else { 0i16 };
            let err = (val - quant) / 8; // Atkinson diffuses 6/8 of the error (crisp blacks/whites)
            if err != 0 {
                err_cur[x + 2] += err;
                err_cur[x + 3] += err;
                err_next1[x] += err;
                err_next1[x + 1] += err;
                err_next1[x + 2] += err;
                err_next2[x + 1] += err;
            }
        }
        std::mem::swap(&mut err_cur, &mut err_next1);
        std::mem::swap(&mut err_next1, &mut err_next2);
        err_next2.fill(0);
    }
    encode_packed_gray_png(width, height, 1, &packed, row_bytes)
}

/// Apply the exact same 1-bit Atkinson error diffusion in-place onto an already-grayscale
/// `RgbImage` (used by Comic Preview so users see the exact Kindle 1-bit output live).
pub(crate) fn dither_1bit_atkinson_rgb_in_place(rgb: &mut RgbImage) {
    let w = rgb.width() as usize;
    let h = rgb.height() as usize;
    if w == 0 || h == 0 {
        return;
    }
    let raw: &mut [u8] = rgb.as_mut();
    let mut err_cur = vec![0i16; w + 4];
    let mut err_next1 = vec![0i16; w + 4];
    let mut err_next2 = vec![0i16; w + 4];
    for y in 0..h {
        let row = &mut raw[y * w * 3..(y + 1) * w * 3];
        for x in 0..w {
            let orig = i16::from(row[x * 3]);
            let val = (orig + err_cur[x + 1]).clamp(0, 255);
            let is_white = if orig <= 16 {
                false
            } else if orig >= 239 {
                true
            } else {
                val >= 128
            };
            let out = if is_white { 255u8 } else { 0u8 };
            row[x * 3] = out;
            row[x * 3 + 1] = out;
            row[x * 3 + 2] = out;
            let err = (val - i16::from(out)) / 8;
            if err != 0 {
                err_cur[x + 2] += err;
                err_cur[x + 3] += err;
                err_next1[x] += err;
                err_next1[x + 1] += err;
                err_next1[x + 2] += err;
                err_next2[x + 1] += err;
            }
        }
        std::mem::swap(&mut err_cur, &mut err_next1);
        std::mem::swap(&mut err_next1, &mut err_next2);
        err_next2.fill(0);
    }
}

/// Returns `true` when an already-grayscale page has enough crisp ink/paper pixels
/// (`near_bw >= 30%`) to benefit cleanly from 1-bit Atkinson manga compression, while
/// skipping continuous-tone B&W photographs or soft charcoal-wash art.
pub(crate) fn is_suitable_for_1bit_bw(luma: &[u8]) -> bool {
    if luma.is_empty() {
        return false;
    }
    let near_bw = luma.iter().filter(|&&v| v <= 32 || v >= 224).count();
    near_bw.saturating_mul(100) >= luma.len().saturating_mul(30)
}

/// Same suitability guard for an already-neutralized grayscale `RgbImage` (for Comic Preview).
pub(crate) fn is_suitable_for_1bit_bw_rgb(rgb: &RgbImage) -> bool {
    let px = rgb.as_raw().as_chunks::<3>().0;
    if px.is_empty() {
        return false;
    }
    let near_bw = px.iter().filter(|p| p[0] <= 32 || p[0] >= 224).count();
    near_bw.saturating_mul(100) >= px.len().saturating_mul(30)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;
    use uuid::Uuid;

    fn make_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kt-images-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn kindle_model_profile_controls_downscale_box_and_preserves_spreads() {
        let dir = make_temp_dir("models");
        let portrait = RgbImage::from_pixel(2000, 2800, Rgb([210, 210, 210]));
        let spread = RgbImage::from_pixel(2400, 1600, Rgb([210, 210, 210]));
        let p1 = dir.join("001.jpg");
        let p2 = dir.join("002.jpg");
        fs::write(&p1, encode_opaque_jpeg_rgb(&portrait, 85).unwrap()).unwrap();
        fs::write(&p2, encode_opaque_jpeg_rgb(&spread, 85).unwrap()).unwrap();
        let paths = vec![p1, p2];

        let basic_opts = ImageOptions {
            compress: true,
            kindle_model: KindleModel::Basic,
            ..Default::default()
        };
        let basic_pages = prepare_comic_into_spool(
            ComicPageInputs::Folder {
                root: &dir,
                paths: &paths,
            },
            &basic_opts,
            None,
            |_| {},
        )
        .unwrap();
        assert!(basic_pages[0].width <= 1072 && basic_pages[0].height <= 1448);
        assert!(basic_pages[1].width <= 2144 && basic_pages[1].height <= 1448);

        let scribe_opts = ImageOptions {
            compress: true,
            kindle_model: KindleModel::Scribe,
            ..Default::default()
        };
        let scribe_pages = prepare_comic_into_spool(
            ComicPageInputs::Folder {
                root: &dir,
                paths: &paths,
            },
            &scribe_opts,
            None,
            |_| {},
        )
        .unwrap();
        assert!(scribe_pages[0].width <= 1860 && scribe_pages[0].height == 2480);
        assert!(scribe_pages[0].height > basic_pages[0].height);
        assert_eq!(
            (scribe_pages[1].width, scribe_pages[1].height),
            (2400, 1600)
        );

        let pw12_opts = ImageOptions {
            compress: true,
            kindle_model: KindleModel::Paperwhite12,
            ..Default::default()
        };
        let pw12_pages = prepare_comic_into_spool(
            ComicPageInputs::Folder {
                root: &dir,
                paths: &paths,
            },
            &pw12_opts,
            None,
            |_| {},
        )
        .unwrap();
        assert!(pw12_pages[0].width <= 1264 && pw12_pages[0].height == 1680);
        assert_eq!((pw12_pages[1].width, pw12_pages[1].height), (2400, 1600));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn colorsoft_profile_preserves_subtle_color_pages() {
        let sepia = RgbImage::from_pixel(200, 200, Rgb([240, 232, 220]));
        assert!(is_bw_page_for_model(&sepia, false));
        assert!(!is_bw_page_for_model(&sepia, true));

        let pure_gray = RgbImage::from_pixel(200, 200, Rgb([180, 180, 180]));
        assert!(is_bw_page_for_model(&pure_gray, true));

        let dir = make_temp_dir("colorsoft");
        let cover = RgbImage::from_pixel(200, 300, Rgb([50, 100, 200]));
        let p1 = dir.join("001.jpg");
        let p2 = dir.join("002.jpg");
        fs::write(&p1, encode_opaque_jpeg_rgb(&cover, 90).unwrap()).unwrap();
        fs::write(&p2, encode_opaque_jpeg_rgb(&sepia, 90).unwrap()).unwrap();
        let paths = vec![p1, p2];

        let bw_pages = prepare_comic_into_spool(
            ComicPageInputs::Folder {
                root: &dir,
                paths: &paths,
            },
            &ImageOptions {
                compress: true,
                kindle_model: KindleModel::Paperwhite12,
                ..Default::default()
            },
            None,
            |_| {},
        )
        .unwrap();
        assert!(!bw_pages[1].color);

        let colorsoft_pages = prepare_comic_into_spool(
            ComicPageInputs::Folder {
                root: &dir,
                paths: &paths,
            },
            &ImageOptions {
                compress: true,
                kindle_model: KindleModel::Colorsoft,
                ..Default::default()
            },
            None,
            |_| {},
        )
        .unwrap();
        assert!(colorsoft_pages[1].color);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn sharpen_and_gamma_bypass_zero_decode_passthrough() {
        let dir = make_temp_dir("enhance");
        let edge = RgbImage::from_fn(120, 120, |x, _| {
            if x < 60 {
                Rgb([90, 90, 90])
            } else {
                Rgb([190, 190, 190])
            }
        });
        let raw = encode_opaque_jpeg_rgb(&edge, 90).unwrap();
        let p1 = dir.join("001.jpg");
        let p2 = dir.join("002.jpg");
        fs::write(&p1, &raw).unwrap();
        fs::write(&p2, &raw).unwrap();
        let single = vec![p1.clone()];

        // Default (compress=false, sharpen=Off, gamma=100) stays byte-exact
        let exact = prepare_comic_into_spool(
            ComicPageInputs::Folder {
                root: &dir,
                paths: &single,
            },
            &ImageOptions::default(),
            None,
            |_| {},
        )
        .unwrap();
        assert_eq!(exact[0].blob.read_bytes().unwrap(), raw);

        // Gamma != 100 bypasses passthrough and darkens midtones
        let gamma_pages = prepare_comic_into_spool(
            ComicPageInputs::Folder {
                root: &dir,
                paths: &single,
            },
            &ImageOptions {
                comic_gamma_pct: 75,
                ..Default::default()
            },
            None,
            |_| {},
        )
        .unwrap();
        let gamma_bytes = gamma_pages[0].blob.read_bytes().unwrap();
        assert_ne!(gamma_bytes, raw);
        let decoded = image::load_from_memory(&gamma_bytes).unwrap().into_rgb8();
        assert!(decoded.get_pixel(10, 60).0[0] < 80);

        // Sharpen != Off bypasses passthrough
        let sharp_pages = prepare_comic_into_spool(
            ComicPageInputs::Folder {
                root: &dir,
                paths: &single,
            },
            &ImageOptions {
                comic_sharpen: ComicSharpen::Crisp,
                ..Default::default()
            },
            None,
            |_| {},
        )
        .unwrap();
        assert_ne!(sharp_pages[0].blob.read_bytes().unwrap(), raw);

        // Compressed B&W interior page also applies gamma + sharpen cleanly
        let both = vec![p1, p2];
        let bw_enhanced = prepare_comic_into_spool(
            ComicPageInputs::Folder {
                root: &dir,
                paths: &both,
            },
            &ImageOptions {
                compress: true,
                comic_gamma_pct: 80,
                comic_sharpen: ComicSharpen::Medium,
                ..Default::default()
            },
            None,
            |_| {},
        )
        .unwrap();
        assert!(!bw_enhanced[1].color);
        let bw_img = image::load_from_memory(&bw_enhanced[1].blob.read_bytes().unwrap())
            .unwrap()
            .into_luma8();
        assert!(bw_img.get_pixel(10, 60).0[0] < 85);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn trim_leading_and_trailing_pages_and_all_excluded_error() {
        let dir = make_temp_dir("trim");
        let mut paths = Vec::new();
        for (i, w) in [100u32, 120, 140, 160, 180].into_iter().enumerate() {
            let img = RgbImage::from_pixel(w, 200, Rgb([150, 150, 150]));
            let p = dir.join(format!("{:03}.jpg", i + 1));
            fs::write(&p, encode_opaque_jpeg_rgb(&img, 85).unwrap()).unwrap();
            paths.push(p);
        }

        let trimmed = prepare_comic_into_spool(
            ComicPageInputs::Folder {
                root: &dir,
                paths: &paths,
            },
            &ImageOptions {
                trim_leading_pages: 1,
                trim_trailing_pages: 2,
                ..Default::default()
            },
            None,
            |_| {},
        )
        .unwrap();
        let widths: Vec<u32> = trimmed.iter().map(|p| p.width).collect();
        assert_eq!(widths, vec![120, 140]);

        let err = prepare_comic_into_spool(
            ComicPageInputs::Folder {
                root: &dir,
                paths: &paths,
            },
            &ImageOptions {
                trim_leading_pages: 2,
                trim_trailing_pages: 3,
                ..Default::default()
            },
            None,
            |_| {},
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("Trim settings exclude all pages"), "{err}");

        let overflow_err = prepare_comic_into_spool(
            ComicPageInputs::Folder {
                root: &dir,
                paths: &paths,
            },
            &ImageOptions {
                trim_leading_pages: usize::MAX,
                trim_trailing_pages: 1,
                ..Default::default()
            },
            None,
            |_| {},
        )
        .unwrap_err()
        .to_string();
        assert!(
            overflow_err.contains("Trim settings exclude all pages"),
            "{overflow_err}"
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cancellable_prepare_aborts_when_cancelled() {
        let dir = make_temp_dir("cancel");
        let img = RgbImage::from_fn(256, 256, |x, y| {
            let v = ((x ^ y) & 0xFF) as u8;
            Rgb([v, v, v])
        });
        let jpg = encode_opaque_jpeg_rgb(&img, 90).unwrap();
        let mut paths = Vec::new();
        for i in 0..32 {
            let p = dir.join(format!("{:03}.jpg", i + 1));
            fs::write(&p, &jpg).unwrap();
            paths.push(p);
        }

        // Pre-cancelled flag stops before reading any page
        let pre = AtomicBool::new(true);
        let err = prepare_comic_into_spool_cancellable(
            ComicPageInputs::Folder {
                root: &dir,
                paths: &paths,
            },
            &ImageOptions::simple(true),
            None,
            Some(&pre),
            |_| {},
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains(CANCELLED_ERROR_MARKER), "{err}");

        // Mid-flight cancellation inside progress callback aborts cleanly
        let mid = AtomicBool::new(false);
        let mid_ref = &mid;
        let err2 = prepare_comic_into_spool_cancellable(
            ComicPageInputs::Folder {
                root: &dir,
                paths: &paths,
            },
            &ImageOptions {
                compress: true,
                rainbow_eraser: true,
                ..Default::default()
            },
            None,
            Some(mid_ref),
            move |_| {
                mid_ref.store(true, AtomicOrdering::Relaxed);
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err2.contains(CANCELLED_ERROR_MARKER), "{err2}");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn baseline_jpeg_validator_rejects_cmyk_12bit_and_restart_markers() {
        let img = RgbImage::from_pixel(32, 32, Rgb([100, 150, 200]));
        let good = encode_opaque_jpeg_rgb(&img, 85).unwrap();
        assert!(is_baseline_jpeg(&good));

        // Synthetic 4-component CMYK SOF0 JPEG header must be rejected from passthrough
        let cmyk_sof0 = [
            0xFF, 0xD8, // SOI
            0xFF, 0xC0, 0x00, 0x14, // SOF0, len=20
            0x08, // 8-bit precision
            0x00, 0x20, 0x00, 0x20, // 32x32
            0x04, // 4 components (CMYK)
            1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, 4, 0x11, 0, 0xFF, 0xD9,
        ];
        assert!(!is_baseline_jpeg(&cmyk_sof0));

        // Restart marker (RST0) inside scan must be rejected from passthrough
        let mut with_rst = good.clone();
        let pos = with_rst.len() - 2;
        with_rst.splice(pos..pos, [0xFF, 0xD0]);
        assert!(!is_baseline_jpeg(&with_rst));

        // DRI marker (0xFF 0xDD) before SOS must be rejected from passthrough
        let dri = [
            0xFF, 0xD8, 0xFF, 0xDD, 0x00, 0x04, 0x00, 0x08, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00,
            0x20, 0x00, 0x20, 0x03, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, 0xFF, 0xD9,
        ];
        assert!(!is_baseline_jpeg(&dri));

        // Truncated JPEG missing EOI must be rejected
        assert!(!is_baseline_jpeg(&good[..good.len() - 2]));

        // APP1 EXIF segment containing bytes 0xFF 0xD0 must NOT trigger false rejection
        let mut with_exif = Vec::with_capacity(good.len() + 10);
        with_exif.extend_from_slice(&good[..2]); // SOI
        with_exif.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x08, b'E', b'x', 0xFF, 0xD0, 0x00, 0x00]);
        with_exif.extend_from_slice(&good[2..]);
        assert!(is_baseline_jpeg(&with_exif));
        assert!(!jpeg_scan_has_restart_marker(&with_exif));
    }

    #[test]
    fn encode_jpeg_with_guard_upgrades_sharp_saturated_color_to_444() {
        // Alternating 1-pixel pure red & cyan vertical stripes destroy 4:2:0 chroma PSNR (<20 dB
        // even at Q=100), so encode_jpeg_with_guard must automatically upgrade to baseline 4:4:4.
        let mut sharp = RgbImage::new(128, 128);
        for y in 0..128 {
            for x in 0..128 {
                let px = if (x / 2 + y / 2) % 2 == 0 {
                    Rgb([255, 0, 40])
                } else {
                    Rgb([0, 230, 255])
                };
                sharp.put_pixel(x, y, px);
            }
        }
        let (bytes, psnr) =
            encode_jpeg_with_guard(&sharp, false, 90, Path::new("sharp-comic.png")).unwrap();
        assert!(
            psnr >= 33.0,
            "expected 4:4:4 chroma upgrade to clear 33 dB PSNR, got {psnr:.2}"
        );
        assert!(is_baseline_jpeg(&bytes));
    }

    #[test]
    fn parseval_fdct_estimator_matches_exact_minimum_adaptive_luma_quality() {
        // 1. Constant page hits single-pass Q=58 fast exit with PSNR 99.0.
        let flat = vec![240u8; 64 * 64];
        let mut decode_buf = Vec::new();
        let (flat_jpg, flat_psnr) =
            encode_adaptive_luma_jpeg(&flat, 64, 64, Path::new("flat.png"), &mut decode_buf)
                .unwrap();
        assert_eq!(flat_psnr, 99.0);
        assert!(is_baseline_jpeg(&flat_jpg));

        // 2. Textured line-art / halftone manga tile: adaptive encoder finds the exact minimum Q
        //    in 58..=84 achieving >= 34.5 dB, matching brute-force `zune-jpeg` PSNR bit-for-bit.
        let (w, h) = (256u32, 256u32);
        let mut luma = vec![242u8; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) as usize;
                let grad = (((x as f32 * 0.045).sin() + (y as f32 * 0.035).cos()) * 28.0) as i32;
                let mut val = (205 + grad).clamp(60, 248) as u8;
                if (x % 48) < 3 || (y % 48) < 3 {
                    val = 28;
                } else if x > 80 && x < 200 && y > 48 && y < 192 && ((x / 2 + y / 2) % 3 == 0) {
                    val = val.saturating_sub(36);
                }
                luma[idx] = val;
            }
        }
        let mut expected_q = None;
        for q in 58u8..=84 {
            let probe = encode_luma_jpeg_inner(&luma, w, h, q, false).unwrap();
            let s = compute_luma_psnr_into(&luma, &probe, &mut decode_buf).unwrap();
            if s >= 34.5 {
                expected_q = Some((q, s));
                break;
            }
        }
        let (exact_q, exact_psnr) =
            expected_q.expect("textured tile should clear 34.5 dB in 58..=84");
        let (encoded, got_psnr) =
            encode_adaptive_luma_jpeg(&luma, w, h, Path::new("manga.png"), &mut decode_buf)
                .unwrap();
        assert!(got_psnr >= 34.5, "adaptive PSNR {got_psnr:.2} < 34.5");
        assert!(
            (got_psnr - exact_psnr).abs() < 1e-12,
            "adaptive search selected different quality than exact minimum {exact_q}: {got_psnr:.6} vs {exact_psnr:.6}"
        );
        assert!(is_baseline_jpeg(&encoded));
    }

    #[test]
    fn native_l8_pipeline_fused_stage1_derived_and_zero_copy_passthrough() {
        let dir = make_temp_dir("fused-l8");
        let cover_path = dir.join("001.jpg");
        let l8_path = dir.join("002.png");

        // Cover (RGB baseline JPEG)
        let cover = RgbImage::from_pixel(600, 900, Rgb([180, 60, 40]));
        let cover_bytes = encode_opaque_jpeg_rgb(&cover, 85).unwrap();
        fs::write(&cover_path, &cover_bytes).unwrap();

        // High-res L8 grayscale interior page (1800x2200 > 1920 threshold, fits Scribe 1860x2480)
        let mut gray = GrayImage::from_pixel(1800, 2200, image::Luma([245]));
        for y in 100..950 {
            for x in 100..1700 {
                if !(116..934).contains(&y) || !(116..1684).contains(&x) {
                    gray.put_pixel(x, y, image::Luma([20]));
                } else {
                    gray.put_pixel(x, y, image::Luma([180]));
                }
            }
        }
        for y in 1100..2050 {
            for x in 100..1700 {
                if !(1116..2034).contains(&y) || !(116..1684).contains(&x) {
                    gray.put_pixel(x, y, image::Luma([20]));
                } else {
                    gray.put_pixel(x, y, image::Luma([140]));
                }
            }
        }
        gray.save(&l8_path).unwrap();

        let paths = vec![cover_path.clone(), l8_path.clone()];
        let spool = Mutex::new(MediaSpool::with_threshold(dir.join("shared.spool"), 0));
        let opts = ImageOptions {
            compress: true,
            kindle_model: KindleModel::Scribe,
            derived: DerivedAssetRequest {
                thumbnails: true,
                guided_view: true,
                rtl: true,
                hdv_tiles: true,
                hdv_threshold: 1920,
                hdv_tile_size: 1024,
                hdv_tile_padding: 4,
            },
            ..Default::default()
        };
        let (pages, pre) = prepare_comic_with_derived_cancellable(
            ComicPageInputs::Folder {
                root: &dir,
                paths: &paths,
            },
            &opts,
            Some(&spool),
            None,
            |_| {},
        )
        .unwrap();
        assert_eq!(pages.len(), 2);
        assert_eq!(pre.len(), 2);

        // Small cover (600x900 <= 1920 threshold) keeps its monolithic blob + thumbnail + panels without HDV tiles
        assert!(!pages[0].blob.is_empty());
        assert!(pre[0].thumbnail_jpeg.is_some());
        assert!(pre[0].panels.is_some());
        assert!(pre[0].hdv_tiles.is_none());

        // L8 interior page stays monochrome, precomputes thumb + panels + HDV tiles, and skips
        // monolithic JPEG encoding (`blob.is_empty()`).
        assert!(!pages[1].color);
        assert!(pre[1].thumbnail_jpeg.is_some());
        assert!(pre[1].panels.is_some());
        let tiled = pre[1]
            .hdv_tiles
            .as_ref()
            .expect("interior page should be HDV tiled");
        assert!(pages[1].blob.is_empty());
        assert_eq!(pages[1].bytes, tiled.total_bytes());

        // Zero-copy passthrough from Folder with `!compress` and a spool points directly to the
        // source file without duplicating bytes into `pages.spool`.
        let passthrough_spool = Mutex::new(MediaSpool::with_threshold(dir.join("pt.spool"), 0));
        let pt_paths = vec![cover_path.clone()];
        let (pt_pages, _) = prepare_comic_with_derived_cancellable(
            ComicPageInputs::Folder {
                root: &dir,
                paths: &pt_paths,
            },
            &ImageOptions::simple(false),
            Some(&passthrough_spool),
            None,
            |_| {},
        )
        .unwrap();
        assert_eq!(pt_pages.len(), 1);
        assert_eq!(passthrough_spool.lock().unwrap().spooled_bytes(), 0);
        match &pt_pages[0].blob {
            MediaBlob::Spool { path, offset, len } => {
                assert_eq!(path, &cover_path);
                assert_eq!(*offset, 0);
                assert_eq!(*len, cover_bytes.len() as u64);
            }
            MediaBlob::Memory(_) => panic!("expected zero-copy MediaBlob::Spool passthrough"),
        }
        assert_eq!(pt_pages[0].blob.read_bytes().unwrap(), cover_bytes);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cover_exceeding_hdv_threshold_gets_hdv_tiles_and_keeps_decodable_sd_blob() {
        let dir = make_temp_dir("hdv-cover");
        let cover_path = dir.join("001.jpg");

        // High-res cover exceeding 1920px threshold (1800x2200 fits Scribe 1860x2480 without downscaling)
        let cover = RgbImage::from_pixel(1800, 2200, Rgb([195, 70, 50]));
        let cover_bytes = encode_opaque_jpeg_rgb(&cover, 90).unwrap();
        fs::write(&cover_path, &cover_bytes).unwrap();

        let paths = vec![cover_path.clone()];
        let spool = Mutex::new(MediaSpool::with_threshold(dir.join("cover.spool"), 0));
        let opts = ImageOptions {
            compress: true,
            kindle_model: KindleModel::Scribe,
            derived: DerivedAssetRequest {
                thumbnails: true,
                guided_view: false,
                rtl: false,
                hdv_tiles: true,
                hdv_threshold: 1920,
                hdv_tile_size: 512,
                hdv_tile_padding: 4,
            },
            ..Default::default()
        };
        assert!(opts.derived.needs_hdv_for(0, 0, 1800, 2200));

        let (pages, pre) = prepare_comic_with_derived_cancellable(
            ComicPageInputs::Folder {
                root: &dir,
                paths: &paths,
            },
            &opts,
            Some(&spool),
            None,
            |_| {},
        )
        .unwrap();
        assert_eq!(pages.len(), 1);
        assert_eq!(pre.len(), 1);
        let tiled = pre[0]
            .hdv_tiles
            .as_ref()
            .expect("cover > 1920px must receive HDV tiles");
        assert!(tiled.sd_fallback.1 <= 1920 && tiled.sd_fallback.2 <= 1920);
        // Cover still preserves a non-empty, decodable SD JPEG in `pages[0].blob` for cover extraction
        assert!(!pages[0].blob.is_empty());
        let sd_bytes = pages[0].blob.read_bytes().unwrap();
        let sd_img = image::load_from_memory(&sd_bytes).unwrap();
        assert_eq!(sd_img.width(), tiled.sd_fallback.1);
        assert_eq!(sd_img.height(), tiled.sd_fallback.2);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn one_bit_atkinson_png_encodes_valid_1bit_gray_and_respects_guards() {
        let dir = make_temp_dir("one_bit_bw");

        // 1. B&W manga-style page: crisp white paper + black panel borders + shaded mid-gray tone
        let mut manga = RgbImage::from_pixel(600, 900, Rgb([250, 250, 250]));
        for y in 40..860 {
            for x in 40..560 {
                if !(52..548).contains(&x) || !(52..848).contains(&y) {
                    manga.put_pixel(x, y, Rgb([8, 8, 8]));
                } else if (200..420).contains(&x) && (200..420).contains(&y) {
                    let tone = 110u8.wrapping_add(((x + y) & 15) as u8);
                    manga.put_pixel(x, y, Rgb([tone, tone, tone]));
                } else if (x / 12 + y / 12) % 7 == 0 && y > 500 && y < 780 {
                    manga.put_pixel(x, y, Rgb([18, 18, 18]));
                }
            }
        }
        let manga_path = dir.join("02_manga.png");
        manga.save(&manga_path).unwrap();

        // 2. Color artwork page: must NEVER become 1-bit even when `one_bit_bw: true`
        let mut color_page = RgbImage::from_pixel(600, 900, Rgb([245, 245, 245]));
        for y in 120..700 {
            for x in 100..500 {
                color_page.put_pixel(x, y, Rgb([210, 60, 45]));
            }
        }
        let color_path = dir.join("03_color.png");
        color_page.save(&color_path).unwrap();

        // 3. Continuous-tone B&W photo / smooth gray wash (no pure ink/paper margins): must stay JPEG
        let mut photo = GrayImage::new(600, 900);
        for y in 0..900 {
            for x in 0..600 {
                let v = (50 + ((x * 130) / 600) + ((y * 20) / 900)) as u8;
                photo.put_pixel(x, y, image::Luma([v]));
            }
        }
        let photo_path = dir.join("04_photo.png");
        photo.save(&photo_path).unwrap();

        // Cover (index 0) uses the exact same B&W manga page — covers must NEVER be 1-bit'd!
        let cover_path = dir.join("01_cover.png");
        manga.save(&cover_path).unwrap();

        let opts_on = ImageOptions {
            compress: true,
            clean_scans: true,
            one_bit_bw: true,
            kindle_model: KindleModel::Paperwhite12,
            ..Default::default()
        };
        let opts_off = ImageOptions {
            one_bit_bw: false,
            ..opts_on.clone()
        };

        let paths = vec![cover_path, manga_path, color_path, photo_path];

        let (pages_off, _) = prepare_comic_with_derived_cancellable(
            ComicPageInputs::Folder {
                root: &dir,
                paths: &paths,
            },
            &opts_off,
            None,
            None,
            |_| {},
        )
        .unwrap();
        let (pages_on, _) = prepare_comic_with_derived_cancellable(
            ComicPageInputs::Folder {
                root: &dir,
                paths: &paths,
            },
            &opts_on,
            None,
            None,
            |_| {},
        )
        .unwrap();
        assert_eq!(pages_off.len(), 4);
        assert_eq!(pages_on.len(), 4);

        // Cover (page 0): stays JPEG
        assert_eq!(pages_on[0].format, "jpg");

        // Manga B&W interior (page 1): becomes valid 1-bit Grayscale PNG and beats JPEG size!
        assert_eq!(pages_off[1].format, "jpg");
        assert_eq!(pages_on[1].format, "png");
        assert!(
            pages_on[1].bytes < pages_off[1].bytes,
            "1-bit PNG ({}B) should be smaller than JPEG ({}B)",
            pages_on[1].bytes,
            pages_off[1].bytes
        );
        let png_raw = pages_on[1].blob.read_bytes().unwrap();
        assert_eq!(&png_raw[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(png_raw[24], 1, "IHDR bit_depth must be 1");
        assert_eq!(png_raw[25], 0, "IHDR color_type must be 0 (grayscale)");
        let decoded = image::load_from_memory(&png_raw).unwrap();
        assert_eq!(
            (decoded.width(), decoded.height()),
            (pages_on[1].width, pages_on[1].height)
        );

        // Color page (page 2): strictly stays RGB JPEG
        assert_eq!(pages_on[2].format, "jpg");
        assert!(pages_on[2].color);

        // Continuous-tone B&W wash (page 3): strictly stays smooth 8-bit grayscale JPEG
        assert_eq!(pages_on[3].format, "jpg");
        assert!(!pages_on[3].color);

        let _ = fs::remove_dir_all(dir);
    }
}
