use anyhow::{Context, Result, bail};
use image::{
    ColorType as ImgColorType, DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbImage,
    imageops::FilterType,
    metadata::Orientation,
};
use jpeg_encoder::{ColorType as JpegColor, Encoder as JpegEncoder, SamplingFactor};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering,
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
const MAX_INFLIGHT_DECODE_BYTES: usize = 512 * 1024 * 1024;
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
        match self {
            Self::Memory(b) => Ok(b.clone()),
            Self::Spool { path, offset, len } => {
                let mut f = File::open(path)
                    .with_context(|| format!("Couldn't read spool file {}", path.display()))?;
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
                format!("Couldn't create temporary media spool {}", self.path.display())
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
}

#[derive(Eq, PartialEq)]
enum NatPart {
    Num(u128),
    Text(String),
}

impl Ord for NatPart {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (NatPart::Num(a), NatPart::Num(b)) => a.cmp(b),
            (NatPart::Num(_), NatPart::Text(_)) => Ordering::Less,
            (NatPart::Text(_), NatPart::Num(_)) => Ordering::Greater,
            (NatPart::Text(a), NatPart::Text(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for NatPart {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn natural_key(text: &str) -> Vec<NatPart> {
    let mut parts = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_ascii_digit() {
            let mut digits = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_ascii_digit() {
                    digits.push(c);
                    chars.next();
                } else {
                    break;
                }
            }
            if let Ok(n) = digits.parse::<u128>() {
                parts.push(NatPart::Num(n));
            } else {
                parts.push(NatPart::Text(digits));
            }
        } else {
            let mut seg = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_ascii_digit() {
                    break;
                }
                seg.push(c);
                chars.next();
            }
            parts.push(NatPart::Text(seg.to_lowercase()));
        }
    }
    parts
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

fn collect_recursive(dir: &Path, root: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let rel = path.strip_prefix(root).unwrap_or(&path);
        if is_hidden_relative(rel) {
            continue;
        }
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
                    out.push(path);
                }
            }
            Err(_) => {
                if has_image_ext(&path) {
                    out.push(path);
                }
            }
            _ => {}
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
    let mut paths = Vec::new();
    collect_recursive(&root, &root, &mut paths)?;
    if paths.is_empty() {
        bail!("This folder has no JPG, PNG, or WebP pages.");
    }
    paths.sort_by(|a, b| {
        let ra = crate::platform::normalize_rel_path(a.strip_prefix(&root).unwrap_or(a));
        let rb = crate::platform::normalize_rel_path(b.strip_prefix(&root).unwrap_or(b));
        natural_key(&ra).cmp(&natural_key(&rb))
    });
    for path in &paths {
        let resolved = path
            .canonicalize()
            .with_context(|| format!("Couldn't read {}", path.display()))?;
        if !resolved.starts_with(&root) {
            bail!("An image links outside the selected folder.");
        }
    }
    Ok(paths)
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

struct DecodeBudget {
    state: Mutex<(usize, usize)>,
    cond: Condvar,
    limit: usize,
}

struct DecodePermit<'a> {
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
    fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new((0, 0)),
            cond: Condvar::new(),
            limit,
        }
    }

    fn acquire(&self, bytes: usize) -> DecodePermit<'_> {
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

fn prepare_single_page(
    index: usize,
    path: &Path,
    compress: bool,
    budget: &DecodeBudget,
    spool: Option<&Mutex<MediaSpool>>,
) -> Result<PreparedPage> {
    // Peek dimensions from the header (~1 KB) so we can enforce JPEG dimension bounds
    // and bound concurrent in-flight pixel memory before allocating full buffers.
    let (peek_w, peek_h) = ImageReader::open(path)
        .with_context(|| format!("Couldn't open {}", path.display()))?
        .with_guessed_format()
        .with_context(|| format!("Couldn't identify image format for {}", path.display()))?
        .into_dimensions()
        .with_context(|| format!("Couldn't read image dimensions for {}", path.display()))?;
    if peek_w == 0 || peek_h == 0 {
        bail!("Image has zero dimensions: {}", path.display());
    }
    if peek_w > u16::MAX as u32 || peek_h > u16::MAX as u32 {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        bail!(
            "Page dimensions ({peek_w}×{peek_h}) exceed JPEG's 65,535 px limit: {name}"
        );
    }
    let estimated_bytes = (peek_w as usize)
        .saturating_mul(peek_h as usize)
        .saturating_mul(8);
    let _permit = budget.acquire(estimated_bytes);

    let original = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    let source_bytes = original.len() as u64;

    let reader = ImageReader::new(Cursor::new(&original))
        .with_guessed_format()
        .with_context(|| format!("Couldn't identify image format for {}", path.display()))?;
    let src_format = reader.format();
    let mut decoder = reader
        .into_decoder()
        .with_context(|| format!("Couldn't decode {}", path.display()))?;
    let orig_color = decoder.color_type();
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut decoded = DynamicImage::from_decoder(decoder)
        .with_context(|| format!("Couldn't load image pixels for {}", path.display()))?;
    if orientation != Orientation::NoTransforms {
        decoded.apply_orientation(orientation);
    }

    let rgb = flatten_to_rgb(&decoded);
    drop(decoded); // Free decoded DynamicImage immediately before encoding/PSNR
    let (width, height) = rgb.dimensions();
    let bw = is_bw_page(&rgb);
    let passthrough = src_format == Some(ImageFormat::Jpeg)
        && matches!(orig_color, ImgColorType::Rgb8 | ImgColorType::L8)
        && orientation == Orientation::NoTransforms
        && is_baseline_jpeg(&original);
    let original_opt = if passthrough { Some(original) } else { None };

    let (final_bytes, psnr, is_color) = if !compress {
        // Keep original JPEGs byte-exact; normalize PNG/WebP/rotated images at high quality JPEG
        if let Some(orig) = original_opt {
            (orig, 99.0, !bw)
        } else {
            let gray_out = bw && index > 0;
            let (bytes, score) = encode_jpeg_with_guard(&rgb, gray_out, 95, path)?;
            (bytes, score, !bw)
        }
    } else if bw && index > 0 {
        // Smart B&W comic pipeline (100% Amazon-official opaque baseline grayscale JPEG):
        // 1. Convert to 1-channel luminance (eliminating RGB tint/chroma overhead)
        // 2. Gentle true-black (#000000) / pure-white (#FFFFFF) auto-leveling
        // 3. Adaptive quality binary search (58..=84) targeting PSNR >= 34.5 dB + optimized Huffman
        let mut luma = rgb_to_luma(&rgb);
        let leveled = auto_level_bw(&mut luma);
        let (mut candidate, mut score) = encode_adaptive_luma_jpeg(&luma, width, height, path)?;

        if !leveled
            && orig_color == ImgColorType::L8
            && let Some(orig) = original_opt
            && orig.len() <= candidate.len()
        {
            candidate = orig;
            score = 99.0;
        }
        (candidate, score, false)
    } else {
        // Color page (or cover page): preserve full RGB color with high quality
        let (mut candidate, mut score) = encode_jpeg_with_guard(&rgb, false, 90, path)?;
        if let Some(orig) = original_opt
            && (candidate.len() >= orig.len() || score < 33.0)
        {
            candidate = orig;
            score = 99.0;
        }
        (candidate, score, !bw)
    };
    drop(rgb);

    let out_len = final_bytes.len() as u64;
    let blob = if let Some(spool_lock) = spool {
        spool_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Media spool lock poisoned."))?
            .store(final_bytes)?
    } else {
        MediaBlob::Memory(final_bytes)
    };

    Ok(PreparedPage {
        blob,
        width,
        height,
        source_bytes,
        bytes: out_len,
        color: is_color,
        format: "jpg".into(),
        psnr,
    })
}

pub fn prepare_pages_into_spool<F>(
    paths: &[PathBuf],
    compress: bool,
    spool: Option<&Mutex<MediaSpool>>,
    progress: F,
) -> Result<Vec<PreparedPage>>
where
    F: FnMut(PrepareStats) + Send,
{
    let total = paths.len();
    if total == 0 {
        return Ok(Vec::new());
    }

    let budget = DecodeBudget::new(MAX_INFLIGHT_DECODE_BYTES);
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 8)
        .min(total);

    if workers <= 1 {
        let mut progress = progress;
        let mut pages = Vec::with_capacity(total);
        let mut src_acc = 0u64;
        let mut out_acc = 0u64;
        for (index, path) in paths.iter().enumerate() {
            let page = prepare_single_page(index, path, compress, &budget, spool)?;
            src_acc += page.source_bytes;
            out_acc += page.bytes;
            pages.push(page);
            progress(PrepareStats {
                done: index + 1,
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

    let next_index = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let results: Mutex<Vec<Option<PreparedPage>>> = Mutex::new(vec![None; total]);
    let first_error: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let tracker = Mutex::new((0usize, 0u64, 0u64, progress));

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                if failed.load(AtomicOrdering::Relaxed) {
                    break;
                }
                let idx = next_index.fetch_add(1, AtomicOrdering::Relaxed);
                if idx >= total {
                    break;
                }
                match prepare_single_page(idx, &paths[idx], compress, &budget, spool) {
                    Ok(page) => {
                        let src_b = page.source_bytes;
                        let out_b = page.bytes;
                        if let Ok(mut slots) = results.lock() {
                            slots[idx] = Some(page);
                        }
                        if let Ok(mut guard) = tracker.lock() {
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
                        failed.store(true, AtomicOrdering::Relaxed);
                        if let Ok(mut slot) = first_error.lock() {
                            if slot.is_none() {
                                *slot = Some(err);
                            }
                        }
                        break;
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
        pages.push(slot.ok_or_else(|| anyhow::anyhow!("A page failed to prepare."))?);
    }
    Ok(pages)
}

/// Write a lightweight RGB JPEG thumbnail (max 280×400 px) for the desktop UI so queueing
/// dozens of comics/books with multi-megapixel covers never bloats GPU texture memory.
pub fn save_cover_thumbnail_from_bytes(raw: &[u8], dest: &Path) -> Result<()> {
    let reader = ImageReader::new(Cursor::new(raw))
        .with_guessed_format()
        .context("Couldn't identify cover image format")?;
    let mut decoder = reader.into_decoder().context("Couldn't decode cover image")?;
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
    let rgb = flatten_to_rgb(&thumb);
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

pub(crate) fn flatten_to_rgb(img: &DynamicImage) -> RgbImage {
    if img.color().has_alpha() {
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        let mut out = RgbImage::new(w, h);
        for (dst, src) in out.pixels_mut().zip(rgba.pixels()) {
            let [r, g, b, a] = src.0;
            let a16 = a as u16;
            let inv = 255 - a16;
            dst.0 = [
                ((r as u16 * a16 + 255 * inv + 127) / 255) as u8,
                ((g as u16 * a16 + 255 * inv + 127) / 255) as u8,
                ((b as u16 * a16 + 255 * inv + 127) / 255) as u8,
            ];
        }
        out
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

    // Pass 1: estimate global average paper tint (R-G and B-G)
    let mut sum_rg: i64 = 0;
    let mut sum_bg: i64 = 0;
    for p in rgb.pixels() {
        let [r, g, b] = p.0;
        sum_rg += r as i64 - g as i64;
        sum_bg += b as i64 - g as i64;
    }
    let avg_rg = (sum_rg / total as i64) as i32;
    let avg_bg = (sum_bg / total as i64) as i32;

    // If the whole page has a strong color cast (e.g., heavily tinted color scene), keep it color!
    if avg_rg.abs() > 18 || avg_bg.abs() > 18 || (avg_rg - avg_bg).abs() > 24 {
        return false;
    }

    // Pass 2: check per-pixel residual chroma relative to the subtle paper tint AND raw strong chroma
    let mut residual_mild: u64 = 0;
    let mut strong_accent: u64 = 0;
    for p in rgb.pixels() {
        let [r, g, b] = p.0;
        let drg = (r as i32 - g as i32 - avg_rg).abs();
        let dbg = (b as i32 - g as i32 - avg_bg).abs();
        let drb = ((r as i32 - b as i32) - (avg_rg - avg_bg)).abs();
        let res_chroma = drg.max(dbg).max(drb);
        if res_chroma > 16 {
            residual_mild += 1;
        }
        let raw_chroma = (r.max(g).max(b) - r.min(g).min(b)) as i32;
        if raw_chroma > 34 && res_chroma > 22 {
            strong_accent += 1;
        }
    }

    // <= 0.20% residual mild chroma AND <= 0.03% strong color accents => B&W page
    residual_mild * 10_000 <= total * 20 && strong_accent * 10_000 <= total * 3
}

fn rgb_to_luma(rgb: &RgbImage) -> Vec<u8> {
    rgb.pixels()
        .map(|p| {
            let [r, g, b] = p.0;
            if r == g && g == b {
                r
            } else {
                ((77u32 * r as u32 + 150u32 * g as u32 + 29u32 * b as u32 + 128) >> 8) as u8
            }
        })
        .collect()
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
    let mut lo: u8 = 58;
    let mut hi: u8 = 84;
    let mut best: Option<(Vec<u8>, f64)> = None;

    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let candidate = encode_luma_jpeg(luma, width, height, mid)?;
        let score = compute_luma_psnr(luma, &candidate)?;
        if score >= 34.5 {
            best = Some((candidate, score));
            if mid == 0 {
                break;
            }
            hi = mid - 1;
        } else {
            lo = mid + 1;
        }
    }
    if let Some(winner) = best {
        return Ok(winner);
    }
    for q in [86u8, 90, 95, 100] {
        let candidate = encode_luma_jpeg(luma, width, height, q)?;
        let score = compute_luma_psnr(luma, &candidate)?;
        if score >= 33.0 {
            return Ok((candidate, score));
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
    let mut buf = Vec::new();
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

fn encode_luma_jpeg(luma: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>> {
    let w16 = u16::try_from(width).context("Image width exceeds JPEG maximum (65535)")?;
    let h16 = u16::try_from(height).context("Image height exceeds JPEG maximum (65535)")?;
    let mut buf = Vec::new();
    let mut encoder = JpegEncoder::new(&mut buf, quality);
    encoder.set_sampling_factor(SamplingFactor::F_1_1);
    encoder.set_optimized_huffman_tables(true);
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
        .to_rgb8();
    let ref_raw = reference.as_raw();
    let dec_raw = decoded.as_raw();
    if ref_raw.len() != dec_raw.len() || ref_raw.is_empty() {
        bail!("Decoded image dimensions did not match reference");
    }
    let mut sq_sum: u64 = 0;
    for (&a, &b) in ref_raw.iter().zip(dec_raw.iter()) {
        let d = a as i64 - b as i64;
        sq_sum += (d * d) as u64;
    }
    Ok(psnr_from_sq_sum(sq_sum, ref_raw.len()))
}

fn compute_luma_psnr(reference: &[u8], jpeg_bytes: &[u8]) -> Result<f64> {
    let decoded = image::load_from_memory_with_format(jpeg_bytes, ImageFormat::Jpeg)
        .context("Failed to re-decode encoded grayscale JPEG for quality check")?
        .to_luma8();
    let dec_raw = decoded.as_raw();
    if reference.len() != dec_raw.len() || reference.is_empty() {
        bail!("Decoded grayscale dimensions did not match reference");
    }
    let mut sq_sum: u64 = 0;
    for (&a, &b) in reference.iter().zip(dec_raw.iter()) {
        let d = a as i64 - b as i64;
        sq_sum += (d * d) as u64;
    }
    Ok(psnr_from_sq_sum(sq_sum, reference.len()))
}
