use anyhow::{Context, Result, bail};
use image::{
    ColorType as ImgColorType, DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbImage,
    metadata::Orientation,
};
use jpeg_encoder::{ColorType as JpegColor, Encoder as JpegEncoder, SamplingFactor};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering,
    fs,
    io::Cursor,
    path::{Component, Path, PathBuf},
};

const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp"];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OriginalRecord {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreparedPage {
    pub path: PathBuf,
    pub source: PathBuf,
    pub source_sha256: String,
    pub sha256: String,
    pub width: u32,
    pub height: u32,
    pub source_bytes: u64,
    pub bytes: u64,
    pub color: bool,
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
                // Prevent escaping root via directory symlinks as well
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
                // Broken symlink with image extension: resolve fails cleanly below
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
        let ra = a.strip_prefix(&root).unwrap_or(a).to_string_lossy();
        let rb = b.strip_prefix(&root).unwrap_or(b).to_string_lossy();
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

pub fn source_digest(
    paths: &[PathBuf],
    root: &Path,
    settings_json: &str,
) -> Result<(String, Vec<OriginalRecord>)> {
    let mut hasher = Sha256::new();
    hasher.update(settings_json.as_bytes());
    let mut entries = Vec::with_capacity(paths.len());
    for path in paths {
        let data = fs::read(path)
            .with_context(|| format!("Couldn't read source file {}", path.display()))?;
        let rel = path
            .strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned();
        let record = OriginalRecord {
            path: rel,
            sha256: sha256_hex(&data),
            bytes: data.len() as u64,
        };
        let encoded = serde_json::to_string(&record)?;
        hasher.update(encoded.as_bytes());
        entries.push(record);
    }
    Ok((hex::encode(hasher.finalize()), entries))
}

pub fn prepare_pages<F>(
    paths: &[PathBuf],
    folder: &Path,
    compress: bool,
    mut progress: F,
) -> Result<Vec<PreparedPage>>
where
    F: FnMut(usize, usize),
{
    fs::create_dir_all(folder)?;
    let mut pages = Vec::with_capacity(paths.len());
    let total = paths.len();
    for (index, path) in paths.iter().enumerate() {
        let original =
            fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
        let source_sha256 = sha256_hex(&original);

        let reader = ImageReader::new(Cursor::new(&original))
            .with_guessed_format()
            .with_context(|| format!("Couldn't identify image format for {}", path.display()))?;
        let format = reader.format();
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
        let (width, height) = rgb.dimensions();
        let grayscale = is_grayscale(&rgb);
        let gray_output = grayscale && index > 0;
        let quality = if compress {
            if gray_output { 85 } else { 90 }
        } else {
            95
        };

        let mut candidate = encode_jpeg(&rgb, gray_output, quality)?;
        let mut psnr = compute_psnr(&rgb, &candidate)?;

        let passthrough = format == Some(ImageFormat::Jpeg)
            && matches!(orig_color, ImgColorType::Rgb8 | ImgColorType::L8)
            && orientation == Orientation::NoTransforms;

        if passthrough && (!compress || candidate.len() >= original.len() || psnr < 33.0) {
            candidate = original.clone();
            psnr = 99.0;
        } else if psnr < 33.0 {
            candidate = encode_jpeg(&rgb, false, 100)?;
            psnr = compute_psnr(&rgb, &candidate)?;
            if psnr < 33.0 {
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy();
                bail!("This image could not be encoded without excessive quality loss: {name}");
            }
        }

        let output = folder.join(format!("{:05}.jpg", index + 1));
        fs::write(&output, &candidate)?;
        let sha256 = sha256_hex(&candidate);
        pages.push(PreparedPage {
            path: output,
            source: path.clone(),
            source_sha256,
            sha256,
            width,
            height,
            source_bytes: original.len() as u64,
            bytes: candidate.len() as u64,
            color: !grayscale,
            psnr,
        });
        progress(index + 1, total);
    }
    Ok(pages)
}

fn flatten_to_rgb(img: &DynamicImage) -> RgbImage {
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

fn is_grayscale(rgb: &RgbImage) -> bool {
    rgb.pixels().all(|p| p.0[0] == p.0[1] && p.0[1] == p.0[2])
}

fn encode_jpeg(rgb: &RgbImage, gray: bool, quality: u8) -> Result<Vec<u8>> {
    let (w, h) = rgb.dimensions();
    let w16 = u16::try_from(w).context("Image width exceeds JPEG maximum (65535)")?;
    let h16 = u16::try_from(h).context("Image height exceeds JPEG maximum (65535)")?;
    let mut buf = Vec::new();
    let mut encoder = JpegEncoder::new(&mut buf, quality);
    encoder.set_sampling_factor(SamplingFactor::F_1_1);
    encoder.set_optimized_huffman_tables(true);
    if gray {
        let luma: Vec<u8> = rgb.pixels().map(|p| p.0[0]).collect();
        encoder.encode(&luma, w16, h16, JpegColor::Luma)?;
    } else {
        encoder.encode(rgb.as_raw(), w16, h16, JpegColor::Rgb)?;
    }
    Ok(buf)
}

fn compute_psnr(reference: &RgbImage, jpeg_bytes: &[u8]) -> Result<f64> {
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
    let mse = sq_sum as f64 / ref_raw.len() as f64;
    if mse == 0.0 {
        Ok(99.0)
    } else {
        Ok(10.0 * (255.0 * 255.0 / mse).log10())
    }
}
