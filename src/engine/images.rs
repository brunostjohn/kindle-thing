use crate::{
    engine::{
        archives::{CbtArchiveIndex, natural_cmp_path},
        filters::{
            apply_spread_mode, crop_page_margins, erase_rainbow_luma, erase_rainbow_rgb,
            slice_webtoon_strip,
        },
    },
    settings::SpreadMode,
};
use anyhow::{Context, Result, bail};
use image::{
    ColorType as ImgColorType, DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbImage,
    imageops::FilterType, metadata::Orientation,
};
use jpeg_encoder::{ColorType as JpegColor, Encoder as JpegEncoder, SamplingFactor};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{BufWriter, Cursor, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    sync::{
        Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering},
    },
    time::UNIX_EPOCH,
};

const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp"];
pub(crate) const MAX_INFLIGHT_DECODE_BYTES: usize = 512 * 1024 * 1024;
pub const DEFAULT_SPOOL_THRESHOLD: u64 = 64 * 1024 * 1024;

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
            self.file = Some(BufWriter::with_capacity(256 * 1024, f));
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
}

#[derive(Clone, Debug)]
pub struct ImageOptions {
    pub compress: bool,
    pub direction: String,
    pub spread_mode: SpreadMode,
    pub crop_margins: bool,
    pub slice_webtoons: bool,
    pub rainbow_eraser: bool,
}

impl ImageOptions {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn simple(compress: bool) -> Self {
        Self {
            compress,
            direction: "rtl".into(),
            spread_mode: SpreadMode::Keep,
            crop_margins: false,
            slice_webtoons: false,
            rainbow_eraser: false,
        }
    }
}

pub fn is_cbz(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cbz"))
}

pub fn is_comic_source(path: &Path) -> bool {
    path.is_dir() || is_cbz(path) || crate::engine::archives::is_supported_comic_archive(path)
}

fn is_hidden_zip_path(name: &str) -> bool {
    name.split('/')
        .any(|seg| seg.is_empty() || seg == ".." || seg.starts_with('.') || seg == "__MACOSX")
}

fn has_image_ext_str(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| IMAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

pub fn cbz_image_entries(path: &Path) -> Result<Vec<String>> {
    let file = File::open(path)
        .with_context(|| format!("Couldn't open CBZ archive {}", path.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .with_context(|| format!("Couldn't read CBZ archive {}", path.display()))?;
    let mut entries = Vec::new();
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let Ok(raw_name) = entry.name() else {
            continue;
        };
        let name = raw_name.replace('\\', "/");
        if is_hidden_zip_path(&name) || !has_image_ext_str(&name) {
            continue;
        }
        entries.push(raw_name.into_owned());
    }
    if entries.is_empty() {
        bail!("This CBZ archive has no JPG, PNG, or WebP pages.");
    }
    entries.sort_by(|a, b| natural_cmp_path(a, b));
    Ok(entries)
}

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
        let encoded = serde_json::to_string(&record)?;
        hasher.update(encoded.as_bytes());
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

fn prepare_single_page_bytes(
    index: usize,
    label: &Path,
    original: Vec<u8>,
    chapter: Option<String>,
    options: &ImageOptions,
    budget: &DecodeBudget,
    spool: Option<&Mutex<MediaSpool>>,
) -> Result<Vec<PreparedPage>> {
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

    let can_slice_height =
        options.slice_webtoons && peek_w >= 64 && (peek_h as f32) / (peek_w as f32) >= 2.0;
    if peek_w > u16::MAX as u32 || (!can_slice_height && peek_h > u16::MAX as u32) {
        let name = label.file_name().unwrap_or_default().to_string_lossy();
        bail!("Page dimensions ({peek_w}×{peek_h}) exceed JPEG's 65,535 px limit: {name}");
    }

    // Zero-decode fast path: when compression is off and the source is already a baseline
    // RGB/grayscale JPEG with no orientation, spread, or webtoon transforms needed, spool it
    // directly without decoding a single pixel.
    let needs_spread = index > 0
        && options.spread_mode != SpreadMode::Keep
        && peek_w >= 128
        && (peek_w as f32) / (peek_h as f32) >= 1.25;
    let needs_slice = options.slice_webtoons
        && peek_w >= 64
        && (peek_h as f32) / (peek_w as f32) >= if index > 0 { 2.0 } else { 3.0 };
    if !options.compress
        && orientation == Orientation::NoTransforms
        && !needs_spread
        && !needs_slice
        && src_format == Some(ImageFormat::Jpeg)
        && matches!(orig_color, ImgColorType::Rgb8 | ImgColorType::L8)
        && is_baseline_jpeg(&original)
    {
        drop(decoder);
        let out_len = original.len() as u64;
        let blob = if let Some(spool_lock) = spool {
            spool_lock
                .lock()
                .map_err(|_| anyhow::anyhow!("Media spool lock poisoned."))?
                .store(original)?
        } else {
            MediaBlob::Memory(original)
        };
        return Ok(vec![PreparedPage {
            blob,
            width: peek_w,
            height: peek_h,
            source_bytes,
            bytes: out_len,
            color: orig_color != ImgColorType::L8,
            format: "jpg".into(),
            psnr: 99.0,
            chapter,
        }]);
    }

    let estimated_bytes = (peek_w as usize)
        .saturating_mul(peek_h as usize)
        .saturating_mul(8);
    let _permit = budget.acquire(estimated_bytes);

    let mut decoded = DynamicImage::from_decoder(decoder)
        .with_context(|| format!("Couldn't load image pixels for {}", label.display()))?;
    if orientation != Orientation::NoTransforms {
        decoded.apply_orientation(orientation);
    }

    let rgb = into_flatten_to_rgb(decoded);

    let mut transformed = orientation != Orientation::NoTransforms;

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
    for page_img in spread_pages {
        let allow_slice = options.slice_webtoons
            && (index > 0
                || (page_img.width() > 0
                    && (page_img.height() as f32) / (page_img.width() as f32) >= 3.0));
        if allow_slice {
            let (slices, sliced) = slice_webtoon_strip(page_img);
            transformed |= sliced;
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

    let passthrough_base = !transformed
        && sub_pages.len() == 1
        && src_format == Some(ImageFormat::Jpeg)
        && matches!(orig_color, ImgColorType::Rgb8 | ImgColorType::L8)
        && is_baseline_jpeg(&original);
    let mut original_opt = if passthrough_base {
        Some(original)
    } else {
        None
    };

    let mut chapter_slot = chapter;
    let mut out_pages = Vec::with_capacity(sub_pages.len());

    for (sub_idx, mut sub_rgb) in sub_pages.into_iter().enumerate() {
        let (width, height) = sub_rgb.dimensions();
        if width > u16::MAX as u32 || height > u16::MAX as u32 {
            let name = label.file_name().unwrap_or_default().to_string_lossy();
            bail!("Page dimensions ({width}×{height}) exceed JPEG's 65,535 px limit: {name}");
        }
        let is_cover = index == 0 && sub_idx == 0;
        let bw = is_bw_page(&sub_rgb);
        let apply_rainbow = options.compress && options.rainbow_eraser && !is_cover;

        let (final_bytes, psnr, is_color) = if !options.compress {
            // Keep original JPEGs byte-exact when untouched; otherwise encode high quality JPEG
            if let Some(orig) = original_opt.take() {
                (orig, 99.0, !bw)
            } else {
                let gray_out = bw && !is_cover;
                let (bytes, score) = encode_jpeg_with_guard(&sub_rgb, gray_out, 95, label)?;
                (bytes, score, !bw)
            }
        } else if bw && !is_cover {
            // Smart B&W comic pipeline (opaque baseline grayscale JPEG):
            // 1. Convert to 1-channel luminance
            // 2. Gentle true-black / pure-white auto-leveling
            // 3. Optional Kaleido 3 / Colorsoft diagonal-frequency rainbow eraser
            // 4. Adaptive quality binary search (58..=84) targeting PSNR >= 34.5 dB
            let mut luma = rgb_to_luma(&sub_rgb);
            let leveled = auto_level_bw(&mut luma);
            if apply_rainbow {
                erase_rainbow_luma(&mut luma, width, height);
            }
            let (mut candidate, mut score) =
                encode_adaptive_luma_jpeg(&luma, width, height, label)?;

            if !leveled
                && !apply_rainbow
                && orig_color == ImgColorType::L8
                && let Some(orig) = original_opt.take()
                && orig.len() <= candidate.len()
            {
                candidate = orig;
                score = 99.0;
            }
            (candidate, score, false)
        } else {
            // Color page (or cover page): preserve full RGB color with high quality
            if apply_rainbow {
                erase_rainbow_rgb(&mut sub_rgb);
            }
            let (mut candidate, mut score) = encode_jpeg_with_guard(&sub_rgb, false, 90, label)?;
            if !apply_rainbow
                && let Some(orig) = original_opt.take()
                && (candidate.len() >= orig.len() || score < 33.0)
            {
                candidate = orig;
                score = 99.0;
            }
            (candidate, score, !bw)
        };
        drop(sub_rgb);

        let out_len = final_bytes.len() as u64;
        let blob = if let Some(spool_lock) = spool {
            spool_lock
                .lock()
                .map_err(|_| anyhow::anyhow!("Media spool lock poisoned."))?
                .store(final_bytes)?
        } else {
            MediaBlob::Memory(final_bytes)
        };

        out_pages.push(PreparedPage {
            blob,
            width,
            height,
            source_bytes: if sub_idx == 0 { source_bytes } else { 0 },
            bytes: out_len,
            color: is_color,
            format: "jpg".into(),
            psnr,
            chapter: chapter_slot.take(),
        });
    }

    Ok(out_pages)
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
    Cbt {
        archive_path: &'a Path,
        entries: &'a [String],
    },
}

pub fn prepare_comic_into_spool<F>(
    inputs: ComicPageInputs<'_>,
    options: &ImageOptions,
    spool: Option<&Mutex<MediaSpool>>,
    progress: F,
) -> Result<Vec<PreparedPage>>
where
    F: FnMut(PrepareStats) + Send,
{
    let (total, rel_paths): (usize, Vec<String>) = match inputs {
        ComicPageInputs::Folder { root, paths } => (
            paths.len(),
            paths
                .iter()
                .map(|p| crate::platform::normalize_rel_path(p.strip_prefix(root).unwrap_or(p)))
                .collect(),
        ),
        ComicPageInputs::Cbz { entries, .. } | ComicPageInputs::Cbt { entries, .. } => (
            entries.len(),
            entries.iter().map(|e| e.replace('\\', "/")).collect(),
        ),
    };
    if total == 0 {
        return Ok(Vec::new());
    }
    let chapters = extract_chapter_markers(&rel_paths);
    // Pre-index CBT TAR offsets once (O(N)) so every worker seeks in O(1) instead of O(N^2).
    let cbt_index = match inputs {
        ComicPageInputs::Cbt { archive_path, .. } => Some(CbtArchiveIndex::open(archive_path)?),
        ComicPageInputs::Folder { .. } | ComicPageInputs::Cbz { .. } => None,
    };

    enum WorkerReader {
        Folder,
        Cbz(zip::ZipArchive<File>),
        Cbt(File),
    }

    let open_worker_reader = || -> Result<WorkerReader> {
        match inputs {
            ComicPageInputs::Folder { .. } => Ok(WorkerReader::Folder),
            ComicPageInputs::Cbz { archive_path, .. } => {
                let file = File::open(archive_path).with_context(|| {
                    format!("Couldn't open CBZ archive {}", archive_path.display())
                })?;
                let archive = zip::ZipArchive::new(file).with_context(|| {
                    format!("Couldn't read CBZ archive {}", archive_path.display())
                })?;
                Ok(WorkerReader::Cbz(archive))
            }
            ComicPageInputs::Cbt { archive_path, .. } => {
                let file = File::open(archive_path).with_context(|| {
                    format!("Couldn't open CBT archive {}", archive_path.display())
                })?;
                Ok(WorkerReader::Cbt(file))
            }
        }
    };

    let read_entry = |reader: &mut WorkerReader, idx: usize| -> Result<(PathBuf, Vec<u8>)> {
        match (&inputs, reader) {
            (ComicPageInputs::Folder { paths, .. }, WorkerReader::Folder) => {
                let p = &paths[idx];
                let bytes =
                    fs::read(p).with_context(|| format!("Couldn't read {}", p.display()))?;
                Ok((p.clone(), bytes))
            }
            (ComicPageInputs::Cbz { entries, .. }, WorkerReader::Cbz(archive)) => {
                let name = &entries[idx];
                let mut entry = archive
                    .by_name(name)
                    .with_context(|| format!("Couldn't read {name} from CBZ archive"))?;
                let mut buf = Vec::with_capacity(entry.size().min(64 * 1024 * 1024) as usize);
                entry.read_to_end(&mut buf)?;
                Ok((PathBuf::from(name), buf))
            }
            (ComicPageInputs::Cbt { entries, .. }, WorkerReader::Cbt(file)) => {
                let name = &entries[idx];
                let buf = cbt_index
                    .as_ref()
                    .unwrap()
                    .read_entry_with_file(file, name)?;
                Ok((PathBuf::from(name), buf))
            }
            _ => unreachable!(),
        }
    };

    let budget = DecodeBudget::new(MAX_INFLIGHT_DECODE_BYTES);
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 8)
        .min(total);

    if workers <= 1 {
        let mut progress = progress;
        let mut worker_reader = open_worker_reader()?;
        let mut pages = Vec::with_capacity(total);
        let mut src_acc = 0u64;
        let mut out_acc = 0u64;
        for (idx, chapter) in chapters.iter().enumerate().take(total) {
            let (label, raw) = read_entry(&mut worker_reader, idx)?;
            let batch = prepare_single_page_bytes(
                idx,
                &label,
                raw,
                chapter.clone(),
                options,
                &budget,
                spool,
            )?;
            for p in &batch {
                src_acc += p.source_bytes;
                out_acc += p.bytes;
            }
            pages.extend(batch);
            progress(PrepareStats {
                done: idx + 1,
                total,
                source_bytes: src_acc,
                output_bytes: out_acc,
            });
        }
        if let Some(spool_lock) = spool {
            spool_lock
                .lock()
                .map_err(|_| anyhow::anyhow!("Media spool lock poisoned."))?
                .flush()?;
        }
        return Ok(pages);
    }

    // Validate the archive opens cleanly before spawning worker threads.
    let first_reader = open_worker_reader()?;
    let mut worker_readers: Vec<Option<WorkerReader>> = Vec::with_capacity(workers);
    worker_readers.push(Some(first_reader));
    for _ in 1..workers {
        worker_readers.push(Some(open_worker_reader()?));
    }

    let next_index = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let results: Mutex<Vec<Option<Vec<PreparedPage>>>> = Mutex::new(vec![None; total]);
    let first_error: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let tracker = Mutex::new((0usize, 0u64, 0u64, progress));

    std::thread::scope(|scope| {
        let next_index_ref = &next_index;
        let failed_ref = &failed;
        let results_ref = &results;
        let first_error_ref = &first_error;
        let tracker_ref = &tracker;
        let read_entry_ref = &read_entry;
        let chapters_ref = chapters.as_slice();
        let budget_ref = &budget;
        for slot_reader in worker_readers {
            let mut worker_reader = slot_reader.unwrap();
            scope.spawn(move || {
                loop {
                    if failed_ref.load(AtomicOrdering::Relaxed) {
                        break;
                    }
                    let idx = next_index_ref.fetch_add(1, AtomicOrdering::Relaxed);
                    if idx >= total {
                        break;
                    }
                    let step = read_entry_ref(&mut worker_reader, idx).and_then(|(label, raw)| {
                        prepare_single_page_bytes(
                            idx,
                            &label,
                            raw,
                            chapters_ref[idx].clone(),
                            options,
                            budget_ref,
                            spool,
                        )
                    });
                    match step {
                        Ok(batch) => {
                            let src_b: u64 = batch.iter().map(|p| p.source_bytes).sum();
                            let out_b: u64 = batch.iter().map(|p| p.bytes).sum();
                            if let Ok(mut slots) = results_ref.lock() {
                                slots[idx] = Some(batch);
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
    for slot in slots {
        let batch = slot.ok_or_else(|| anyhow::anyhow!("A page failed to prepare."))?;
        pages.extend(batch);
    }
    Ok(pages)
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

/// Write a lightweight RGB JPEG thumbnail (max 280×400 px) for the desktop UI so queueing
/// dozens of comics/books with multi-megapixel covers never bloats GPU texture memory.
pub fn save_cover_thumbnail_from_bytes(raw: &[u8], dest: &Path) -> Result<()> {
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
    let thumb = if decoded.width() > 280 || decoded.height() > 400 {
        decoded.resize(280, 400, FilterType::Triangle)
    } else {
        decoded
    };
    let rgb = into_flatten_to_rgb(thumb);
    let jpeg = encode_rgb_jpeg(&rgb, false, 82)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = dest.with_extension("thumb.tmp");
    fs::write(&tmp, &jpeg)?;
    crate::platform::replace_file(&tmp, dest)?;
    Ok(())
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
            let a16 = a as u16;
            let inv = 255 - a16;
            dst[0] = ((r as u16 * a16 + 255 * inv + 127) / 255) as u8;
            dst[1] = ((g as u16 * a16 + 255 * inv + 127) / 255) as u8;
            dst[2] = ((b as u16 * a16 + 255 * inv + 127) / 255) as u8;
        }
    }
    out
}

/// Consume a `DynamicImage` into an opaque `RgbImage` without cloning when it is already `Rgb8`.
pub(crate) fn into_flatten_to_rgb(img: DynamicImage) -> RgbImage {
    match img {
        DynamicImage::ImageRgb8(rgb) => rgb,
        DynamicImage::ImageRgba8(rgba) => {
            let (w, h) = rgba.dimensions();
            blend_rgba8_to_rgb(rgba.as_raw(), w, h)
        }
        other if other.color().has_alpha() => {
            let rgba = other.into_rgba8();
            let (w, h) = rgba.dimensions();
            blend_rgba8_to_rgb(rgba.as_raw(), w, h)
        }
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

/// Returns `true` only if `data` is a standard SOF0 baseline DCT JPEG (not progressive/lossless).
pub(crate) fn is_baseline_jpeg(data: &[u8]) -> bool {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return false;
    }
    let mut i = 2usize;
    while i + 3 < data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        while i < data.len() && data[i] == 0xFF {
            i += 1;
        }
        if i >= data.len() {
            break;
        }
        let marker = data[i];
        i += 1;
        if marker == 0xC0 {
            return true; // SOF0 Baseline DCT
        }
        if matches!(marker, 0xC1..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            return false; // Progressive / arithmetic / lossless
        }
        if marker == 0xDA || marker == 0xD9 {
            break; // Start of scan / EOI
        }
        if matches!(marker, 0xD0..=0xD8 | 0x01) {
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
    }
    false
}

/// Paper-tint-aware B&W detector:
/// - Forgives uniform subtle paper warmth/coolness (up to ±18 channel offset) and JPEG chroma noise
/// - Preserves any page with real color artwork, colored panels, or even small (~0.03%) colored SFX accents.
pub fn is_bw_page(rgb: &RgbImage) -> bool {
    let total = (rgb.width() as u64) * (rgb.height() as u64);
    if total == 0 {
        return true;
    }

    let pixels = rgb.as_raw().as_chunks::<3>().0;

    // Pass 1: estimate global average paper tint (R-G and B-G)
    let mut sum_rg: i64 = 0;
    let mut sum_bg: i64 = 0;
    for &[r, g, b] in pixels {
        sum_rg += r as i64 - g as i64;
        sum_bg += b as i64 - g as i64;
    }
    let avg_rg = (sum_rg / total as i64) as i32;
    let avg_bg = (sum_bg / total as i64) as i32;

    // If the whole page has a strong color cast (e.g., heavily tinted color scene), keep it color!
    if avg_rg.abs() > 18 || avg_bg.abs() > 18 || (avg_rg - avg_bg).abs() > 24 {
        return false;
    }

    // Pass 2: check per-pixel residual chroma relative to the subtle paper tint AND raw strong chroma,
    // early-exiting immediately once either budget is exceeded (makes color pages orders of magnitude faster).
    let max_mild = (total * 20) / 10_000;
    let max_accent = (total * 3) / 10_000;
    let avg_rb = avg_rg - avg_bg;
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
        if res_chroma > 16 {
            residual_mild += 1;
            if residual_mild > max_mild {
                return false;
            }
            if res_chroma > 22 {
                let raw_chroma = (r.max(g).max(b) - r.min(g).min(b)) as i32;
                if raw_chroma > 34 {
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
    let mut luma = Vec::with_capacity(pixels.len());
    for &[r, g, b] in pixels {
        let y = if r == g && g == b {
            r
        } else {
            ((77u32 * r as u32 + 150u32 * g as u32 + 29u32 * b as u32 + 128) >> 8) as u8
        };
        luma.push(y);
    }
    luma
}

/// Gentle true-black / pure-white auto-leveling for B&W comic pages.
///
/// Snaps washed-out dark-gray ink (up to level 36) to true `#000000` and dingy
/// off-white paper (down to level 230) to pure `#FFFFFF` while smoothly rescaling
/// midtones/screentones. Skips low-contrast or dark-mood scenes so art isn't distorted.
/// Returns `true` if pixel values were adjusted.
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
) -> Result<(Vec<u8>, f64)> {
    // Huffman table optimization is lossless entropy coding and has zero effect on decoded
    // pixels or PSNR. Probe in fast 1-pass mode during binary search, then run 2-pass
    // optimized Huffman encoding ONCE on the winning quality for identical PSNR & smallest size.
    let mut lo: u8 = 58;
    let mut hi: u8 = 84;
    let mut best_q: Option<(u8, f64)> = None;

    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let probe = encode_luma_jpeg_with_opt(luma, width, height, mid, false)?;
        let score = compute_luma_psnr(luma, &probe)?;
        if score >= 34.5 {
            best_q = Some((mid, score));
            if mid == 0 {
                break;
            }
            hi = mid - 1;
        } else {
            lo = mid + 1;
        }
    }
    if let Some((q, score)) = best_q {
        let optimized = encode_luma_jpeg_with_opt(luma, width, height, q, true)?;
        return Ok((optimized, score));
    }
    for q in [86u8, 90, 95, 100] {
        let probe = encode_luma_jpeg_with_opt(luma, width, height, q, false)?;
        let score = compute_luma_psnr(luma, &probe)?;
        if score >= 33.0 {
            let optimized = encode_luma_jpeg_with_opt(luma, width, height, q, true)?;
            return Ok((optimized, score));
        }
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    bail!("This image could not be encoded without excessive quality loss: {name}");
}

fn encode_jpeg_with_guard(
    rgb: &RgbImage,
    gray: bool,
    quality: u8,
    path: &Path,
) -> Result<(Vec<u8>, f64)> {
    let candidate = encode_rgb_jpeg(rgb, gray, quality)?;
    let psnr = compute_rgb_psnr(rgb, &candidate)?;
    if psnr >= 33.0 {
        return Ok((candidate, psnr));
    }
    let fallback = encode_rgb_jpeg(rgb, false, 100)?;
    let fallback_psnr = compute_rgb_psnr(rgb, &fallback)?;
    if fallback_psnr < 33.0 {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        bail!("This image could not be encoded without excessive quality loss: {name}");
    }
    Ok((fallback, fallback_psnr))
}

fn encode_rgb_jpeg(rgb: &RgbImage, gray: bool, quality: u8) -> Result<Vec<u8>> {
    let (w, h) = rgb.dimensions();
    let w16 = u16::try_from(w).context("Image width exceeds JPEG maximum (65535)")?;
    let h16 = u16::try_from(h).context("Image height exceeds JPEG maximum (65535)")?;
    let est = ((w as usize).saturating_mul(h as usize) / if gray { 6 } else { 4 })
        .clamp(4096, 4 * 1024 * 1024);
    let mut buf = Vec::with_capacity(est);
    let mut encoder = JpegEncoder::new(&mut buf, quality);
    encoder.set_sampling_factor(SamplingFactor::F_1_1);
    encoder.set_optimized_huffman_tables(true);
    if gray {
        let luma = rgb_to_luma(rgb);
        encoder.encode(&luma, w16, h16, JpegColor::Luma)?;
    } else {
        encoder.encode(rgb.as_raw(), w16, h16, JpegColor::Rgb)?;
    }
    Ok(buf)
}

fn encode_luma_jpeg_with_opt(
    luma: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    optimize_huffman: bool,
) -> Result<Vec<u8>> {
    let w16 = u16::try_from(width).context("Image width exceeds JPEG maximum (65535)")?;
    let h16 = u16::try_from(height).context("Image height exceeds JPEG maximum (65535)")?;
    let est = (luma.len() / 6).clamp(4096, 2 * 1024 * 1024);
    let mut buf = Vec::with_capacity(est);
    let mut encoder = JpegEncoder::new(&mut buf, quality);
    encoder.set_sampling_factor(SamplingFactor::F_1_1);
    encoder.set_optimized_huffman_tables(optimize_huffman);
    encoder.encode(luma, w16, h16, JpegColor::Luma)?;
    Ok(buf)
}

fn psnr_from_sq_sum(sq_sum: u64, count: usize) -> f64 {
    if count == 0 || sq_sum == 0 {
        return 99.0;
    }
    let mse = sq_sum as f64 / count as f64;
    10.0 * (255.0 * 255.0 / mse).log10()
}

fn compute_rgb_psnr(reference: &RgbImage, jpeg_bytes: &[u8]) -> Result<f64> {
    let decoded = image::load_from_memory_with_format(jpeg_bytes, ImageFormat::Jpeg)
        .context("Failed to re-decode encoded JPEG for quality check")?
        .into_rgb8();
    let ref_raw = reference.as_raw();
    let dec_raw = decoded.as_raw();
    if ref_raw.len() != dec_raw.len() || ref_raw.is_empty() {
        bail!("Decoded image dimensions did not match reference");
    }
    let mut sq_sum: u64 = 0;
    for (&a, &b) in ref_raw.iter().zip(dec_raw.iter()) {
        let d = a as i32 - b as i32;
        sq_sum += (d * d) as u64;
    }
    Ok(psnr_from_sq_sum(sq_sum, ref_raw.len()))
}

fn compute_luma_psnr(reference: &[u8], jpeg_bytes: &[u8]) -> Result<f64> {
    let decoded = image::load_from_memory_with_format(jpeg_bytes, ImageFormat::Jpeg)
        .context("Failed to re-decode encoded grayscale JPEG for quality check")?
        .into_luma8();
    let dec_raw = decoded.as_raw();
    if reference.len() != dec_raw.len() || reference.is_empty() {
        bail!("Decoded grayscale dimensions did not match reference");
    }
    let mut sq_sum: u64 = 0;
    for (&a, &b) in reference.iter().zip(dec_raw.iter()) {
        let d = a as i32 - b as i32;
        sq_sum += (d * d) as u64;
    }
    Ok(psnr_from_sq_sum(sq_sum, reference.len()))
}
