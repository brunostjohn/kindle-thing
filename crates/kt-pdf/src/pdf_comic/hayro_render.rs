use super::{DEFAULT_TARGET_MAX_DIM, MAX_CANVAS_DIM, types::PdfPageOutput};
use anyhow::{Context, Result, bail};
use hayro::{
    PixmapSettings, RenderCache, RenderSettings,
    hayro_interpret::InterpreterSettings,
    hayro_syntax::{LoadPdfError, Pdf},
    vello_cpu::color::palette::css::WHITE,
};
use image::{ImageFormat, ImageReader, RgbImage};
use kt_media::{filters::resize_rgb_fast, images::encode_opaque_jpeg_rgb};
use pic_scale::ResamplingFunction;
use std::{
    fs::{self, File},
    io::Cursor,
    path::Path,
    sync::Arc,
};

const PDF_MMAP_THRESHOLD_BYTES: u64 = 8 * 1024 * 1024;

/// Backing byte storage for Tier-2 `hayro` PDF rasterization: keeps small PDFs in RAM
/// (`Owned`) and memory-maps large PDFs (`>= 8 MiB`) so multi-GB files don't OOM when a page
/// falls back to Tier-2 rendering.
pub(super) enum PdfBackingBytes {
    Owned(Arc<Vec<u8>>),
    Mmap(memmap2::Mmap),
}

impl AsRef<[u8]> for PdfBackingBytes {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Owned(bytes) => bytes.as_slice(),
            Self::Mmap(mmap) => mmap.as_ref(),
        }
    }
}

pub(super) fn load_pdf_backing_bytes(
    path: &Path,
) -> std::result::Result<Arc<PdfBackingBytes>, String> {
    if let Ok(meta) = fs::metadata(path)
        && meta.len() >= PDF_MMAP_THRESHOLD_BYTES
        && let Ok(file) = File::open(path)
    {
        // SAFETY: The source PDF file is opened read-only for conversion/preview; if mmap fails
        // on a virtual/network filesystem we fall back to `fs::read`.
        if let Ok(mmap) = unsafe { memmap2::MmapOptions::new().map(&file) } {
            return Ok(Arc::new(PdfBackingBytes::Mmap(mmap)));
        }
    }
    fs::read(path)
        .map(|bytes| Arc::new(PdfBackingBytes::Owned(Arc::new(bytes))))
        .map_err(|e| format!("Couldn't read PDF {}: {e}", path.display()))
}

pub(super) fn parse_hayro_pdf(
    bytes: Arc<PdfBackingBytes>,
) -> std::result::Result<Arc<Pdf>, String> {
    Pdf::new(bytes).map(Arc::new).map_err(|err| match err {
        LoadPdfError::Decryption(_) => {
            "Encrypted or DRM-protected PDFs are not supported.".to_owned()
        }
        LoadPdfError::Invalid => "Could not parse PDF for rasterization.".to_owned(),
    })
}

pub(super) fn render_page_hayro_rgb<'a>(
    pdf: &'a Pdf,
    page_index: usize,
    target_max_dim: u32,
    cache: &RenderCache<'a>,
) -> Result<RgbImage> {
    let pages = pdf.pages();
    let Some(page) = pages.get(page_index) else {
        bail!(
            "PDF page index {} out of range ({} pages).",
            page_index,
            pages.len()
        );
    };

    let (raw_w, raw_h) = page.render_dimensions();
    if !raw_w.is_finite() || !raw_h.is_finite() || raw_w <= 0.5 || raw_h <= 0.5 {
        bail!("PDF page {} has invalid dimensions.", page_index + 1);
    }

    let w = f64::from(raw_w);
    let h = f64::from(raw_h);
    let base_max = if target_max_dim == 0 {
        DEFAULT_TARGET_MAX_DIM
    } else {
        target_max_dim.clamp(64, MAX_CANVAS_DIM)
    } as f64;
    let is_spread = (w / h) >= 1.25;
    let mut scale = if is_spread {
        let max_w = (base_max * 2.0).min(MAX_CANVAS_DIM as f64);
        let max_h = base_max.min(MAX_CANVAS_DIM as f64);
        (max_w / w).min(max_h / h)
    } else {
        base_max / w.max(h)
    };
    scale = scale
        .min(MAX_CANVAS_DIM as f64 / w)
        .min(MAX_CANVAS_DIM as f64 / h);

    let scale_f32 = scale as f32;
    let est_w = (raw_w * scale_f32) as u16;
    let est_h = (raw_h * scale_f32) as u16;
    let (x_scale, y_scale) = if est_w >= 32
        && est_h >= 32
        && est_w <= MAX_CANVAS_DIM as u16
        && est_h <= MAX_CANVAS_DIM as u16
    {
        (scale_f32, scale_f32)
    } else {
        let tw = (w * scale).round().clamp(32.0, MAX_CANVAS_DIM as f64);
        let th = (h * scale).round().clamp(32.0, MAX_CANVAS_DIM as f64);
        let xs = ((tw + 0.001) / w).min(MAX_CANVAS_DIM as f64 / w) as f32;
        let ys = ((th + 0.001) / h).min(MAX_CANVAS_DIM as f64 / h) as f32;
        (xs, ys)
    };

    let pixmap = hayro::render(
        page,
        cache,
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &PixmapSettings {
            x_scale,
            y_scale,
            bg_color: WHITE,
        },
    );

    let px_w = u32::from(pixmap.width());
    let px_h = u32::from(pixmap.height());
    if px_w == 0 || px_h == 0 {
        bail!("Rasterized PDF page {} is empty.", page_index + 1);
    }

    let rgba = pixmap.data_as_u8_slice();
    let rgb_len = (px_w as usize)
        .checked_mul(px_h as usize)
        .and_then(|p| p.checked_mul(3))
        .context("RGB render buffer overflow")?;
    let mut rgb = vec![0u8; rgb_len];
    for (dst, src) in rgb
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .zip(rgba.as_chunks::<4>().0.iter())
    {
        // Composite premultiplied RGBA8 onto opaque white (exact identity when alpha == 255).
        let inv_a = 255u8.saturating_sub(src[3]);
        dst[0] = src[0].saturating_add(inv_a);
        dst[1] = src[1].saturating_add(inv_a);
        dst[2] = src[2].saturating_add(inv_a);
    }

    RgbImage::from_raw(px_w, px_h, rgb).context("Failed to assemble rendered RGB image")
}

pub(super) fn normalize_cover_output(output: PdfPageOutput, max_dim: u32) -> Option<Vec<u8>> {
    match output {
        PdfPageOutput::RawJpeg(bytes) => normalize_cover_jpeg(bytes, max_dim),
        PdfPageOutput::Rgb(rgb) => normalize_cover_rgb(rgb, max_dim),
    }
}

pub(super) fn normalize_cover_rgb(img: RgbImage, max_dim: u32) -> Option<Vec<u8>> {
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return None;
    }
    let resized = if w.max(h) > max_dim {
        let scale = max_dim as f64 / w.max(h) as f64;
        let nw = ((w as f64 * scale).round() as u32).clamp(1, max_dim);
        let nh = ((h as f64 * scale).round() as u32).clamp(1, max_dim);
        resize_rgb_fast(&img, nw, nh, ResamplingFunction::CatmullRom)
    } else {
        img
    };
    encode_opaque_jpeg_rgb(&resized, 90).ok()
}

fn normalize_cover_jpeg(bytes: Vec<u8>, max_dim: u32) -> Option<Vec<u8>> {
    let reader = ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .ok()?;
    let fmt = reader.format();
    let (w, h) = reader.into_dimensions().ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    if fmt == Some(ImageFormat::Jpeg) && w.max(h) <= max_dim.saturating_add(240) {
        return Some(bytes);
    }
    let img = image::load_from_memory(&bytes).ok()?.into_rgb8();
    normalize_cover_rgb(img, max_dim)
}
