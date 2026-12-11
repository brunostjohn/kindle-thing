//! Pre-trained ONNX 2× comic, manga, and illustration super-resolution & JPEG artifact removal
//! powered by `ort` (CoreML 2×GPU + 2×ANE FP16 on macOS arm64, DirectML FP16 on Windows, SIMD CPU
//! FP32 on Linux).
//!
//! Supports three user-selectable modes via `ComicAiModel`:
//! - `Hybrid` *(default)*: MIT `ArtCNN C4F32_DS` (189 KiB, ~138 pages/s on M4 Max) for B&W manga
//!   pages + optimized single-subgraph MIT `Waifu2x CUNet` (4.9 MiB, ~11.9 pages/s) for color
//!   covers and color pages.
//! - `Artcnn`: Fastest AI (~138 pages/s) on both B&W and color pages (AI luma + linear-light
//!   Lanczos3 chroma recombination).
//! - `Waifu2x`: Maximum quality (~11.9 pages/s) using optimized single-subgraph FP16 Waifu2x CUNet
//!   on all B&W and color pages.

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
mod onnx_opt;
mod paths;
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
mod pool;
#[cfg(test)]
mod tests;

pub use paths::{
    ALL_MODEL_SPECS, ARTCNN_MODEL_FILENAME, ARTCNN_MODEL_SHA256, ARTCNN_MODEL_URL, ARTCNN_SPEC,
    MODEL_FILENAME, MODEL_SHA256, MODEL_URL, ModelSpec, WAIFU2X_SPEC, artcnn_model_cache_path,
    ensure_artcnn_model_path, ensure_model_path, ensure_neural_model_path, is_artcnn_model_cached,
    is_model_cached, is_neural_model_cached, model_cache_path, neural_model_cache_path,
};

use image::{GrayImage, RgbImage};
use kt_core::settings::ComicAiModel;

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
use crate::filters::resize_rgb_linear_fast;
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
use anyhow::{Context, Result, bail};
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
use ort::{session::Session, value::TensorRef};
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
use pic_scale::ResamplingFunction;
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
use pool::{NeuralPool, PoolConfig};
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering as AtomicOrdering},
};

/// Waifu2x `UpCUNet` (`scale = 2, offset = 36` output px = `18` input px border per side).
/// `464 + 36 = 500` (divisible by 4 -> `TILE_OUT = 928`) covers a 908×1300 manga page in 6 tiles
/// instead of 12, lifting single-subgraph CoreML FP16 throughput to ~11.9 pages/s (2×GPU + 2×ANE).
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
const CUNET_TILE_IN: usize = 464;
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
const CUNET_PAD_IN: usize = 18;
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
const CUNET_TILE_FULL_IN: usize = CUNET_TILE_IN + 2 * CUNET_PAD_IN; // 500 (divisible by 4!)
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
const CUNET_TILE_OUT: usize = CUNET_TILE_IN * 2; // 928

/// `ArtCNN_C4F32_DS` (1×-space 4×32ch luma doubler + denoise/sharpen).
/// `480 + 32 = 512` input -> `1024` output, cropped by `32` px per side (`960` valid interior)
/// for zero tile-boundary seams at ~138 pages/s on M4 Max.
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
const ARTCNN_TILE_IN: usize = 480;
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
const ARTCNN_PAD_IN: usize = 16;
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
const ARTCNN_TILE_FULL_IN: usize = ARTCNN_TILE_IN + 2 * ARTCNN_PAD_IN; // 512
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
const ARTCNN_TILE_OUT: usize = ARTCNN_TILE_IN * 2; // 960
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
const ARTCNN_OUT_CROP: usize = ARTCNN_PAD_IN * 2; // 32

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
static CUNET_POOL: OnceLock<Option<NeuralPool>> = OnceLock::new();
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
static ARTCNN_POOL: OnceLock<Option<NeuralPool>> = OnceLock::new();

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn cunet_pool() -> Option<&'static NeuralPool> {
    CUNET_POOL
        .get_or_init(|| {
            NeuralPool::init(PoolConfig {
                spec: WAIFU2X_SPEC,
                cache_tag: "cunet",
                static_input_shape: [1, 3, CUNET_TILE_FULL_IN as i64, CUNET_TILE_FULL_IN as i64],
                static_output_shape: [1, 3, CUNET_TILE_OUT as i64, CUNET_TILE_OUT as i64],
            })
        })
        .as_ref()
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn artcnn_pool() -> Option<&'static NeuralPool> {
    ARTCNN_POOL
        .get_or_init(|| {
            let full = ARTCNN_TILE_FULL_IN as i64;
            NeuralPool::init(PoolConfig {
                spec: ARTCNN_SPEC,
                cache_tag: "artcnn",
                static_input_shape: [1, 1, full, full],
                static_output_shape: [1, 1, full * 2, full * 2],
            })
        })
        .as_ref()
}

#[cfg(any(not(all(target_os = "macos", target_arch = "x86_64")), test))]
#[inline(always)]
fn mirror_coord(v: isize, len: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let last = len as isize - 1;
    let mut x = v;
    for _ in 0..4 {
        if x < 0 {
            x = -x;
        } else if x > last {
            x = 2 * last - x;
        } else {
            break;
        }
    }
    x.clamp(0, last) as usize
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn fill_cunet_rgb_tile(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    tx0: usize,
    ty0: usize,
    dst: &mut [f32],
) {
    const INV255: f32 = 1.0 / 255.0;
    let plane = CUNET_TILE_FULL_IN * CUNET_TILE_FULL_IN;
    let (r_plane, gb) = dst.split_at_mut(plane);
    let (g_plane, b_plane) = gb.split_at_mut(plane);
    let stride = src_w * 3;
    let pad = CUNET_PAD_IN as isize;
    for dy in 0..CUNET_TILE_FULL_IN {
        let sy = mirror_coord(ty0 as isize + dy as isize - pad, src_h);
        let row = &src[sy * stride..(sy + 1) * stride];
        let out_row = dy * CUNET_TILE_FULL_IN;
        for dx in 0..CUNET_TILE_FULL_IN {
            let sx = mirror_coord(tx0 as isize + dx as isize - pad, src_w);
            let o = sx * 3;
            let idx = out_row + dx;
            r_plane[idx] = f32::from(row[o]) * INV255;
            g_plane[idx] = f32::from(row[o + 1]) * INV255;
            b_plane[idx] = f32::from(row[o + 2]) * INV255;
        }
    }
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn fill_cunet_gray_tile(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    tx0: usize,
    ty0: usize,
    dst: &mut [f32],
) {
    const INV255: f32 = 1.0 / 255.0;
    let plane = CUNET_TILE_FULL_IN * CUNET_TILE_FULL_IN;
    let pad = CUNET_PAD_IN as isize;
    for dy in 0..CUNET_TILE_FULL_IN {
        let sy = mirror_coord(ty0 as isize + dy as isize - pad, src_h);
        let row = &src[sy * src_w..(sy + 1) * src_w];
        let out_row = dy * CUNET_TILE_FULL_IN;
        for dx in 0..CUNET_TILE_FULL_IN {
            let sx = mirror_coord(tx0 as isize + dx as isize - pad, src_w);
            let v = f32::from(row[sx]) * INV255;
            let idx = out_row + dx;
            dst[idx] = v;
            dst[plane + idx] = v;
            dst[2 * plane + idx] = v;
        }
    }
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn run_cunet_rgb_tiled(session: &mut Session, src: &[u8], w: usize, h: usize) -> Result<RgbImage> {
    let (out_w, out_h) = (w * 2, h * 2);
    let mut out = vec![0u8; out_w * out_h * 3];
    let mut tile_in = vec![0.0f32; 3 * CUNET_TILE_FULL_IN * CUNET_TILE_FULL_IN];

    for ty0 in (0..h).step_by(CUNET_TILE_IN) {
        let valid_h = ((h - ty0) * 2).min(CUNET_TILE_OUT);
        for tx0 in (0..w).step_by(CUNET_TILE_IN) {
            let valid_w = ((w - tx0) * 2).min(CUNET_TILE_OUT);
            fill_cunet_rgb_tile(src, w, h, tx0, ty0, &mut tile_in);
            let input = TensorRef::from_array_view((
                [1usize, 3, CUNET_TILE_FULL_IN, CUNET_TILE_FULL_IN],
                tile_in.as_slice(),
            ))?;
            let outputs = session.run(ort::inputs![input])?;
            let (shape, data) = outputs[0].try_extract_tensor::<f32>()?;
            if shape.len() != 4 || shape[1] != 3 {
                bail!("Unexpected Waifu2x ONNX output tensor shape: {shape:?}");
            }
            let (oh, ow) = (shape[2] as usize, shape[3] as usize);
            let plane = oh * ow;
            let r_p = &data[..plane];
            let g_p = &data[plane..2 * plane];
            let b_p = &data[2 * plane..3 * plane];
            let oy0 = ty0 * 2;
            let ox0 = tx0 * 2;
            for dy in 0..valid_h.min(oh) {
                let dst_row = &mut out[((oy0 + dy) * out_w + ox0) * 3..];
                let src_off = dy * ow;
                for dx in 0..valid_w.min(ow) {
                    let s = src_off + dx;
                    let o = dx * 3;
                    dst_row[o] = (r_p[s].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    dst_row[o + 1] = (g_p[s].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    dst_row[o + 2] = (b_p[s].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                }
            }
        }
    }
    RgbImage::from_raw(out_w as u32, out_h as u32, out)
        .context("ONNX RGB output buffer size mismatch")
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn run_cunet_gray_tiled(
    session: &mut Session,
    src: &[u8],
    w: usize,
    h: usize,
) -> Result<GrayImage> {
    let (out_w, out_h) = (w * 2, h * 2);
    let mut out = vec![0u8; out_w * out_h];
    let mut tile_in = vec![0.0f32; 3 * CUNET_TILE_FULL_IN * CUNET_TILE_FULL_IN];

    for ty0 in (0..h).step_by(CUNET_TILE_IN) {
        let valid_h = ((h - ty0) * 2).min(CUNET_TILE_OUT);
        for tx0 in (0..w).step_by(CUNET_TILE_IN) {
            let valid_w = ((w - tx0) * 2).min(CUNET_TILE_OUT);
            fill_cunet_gray_tile(src, w, h, tx0, ty0, &mut tile_in);
            let input = TensorRef::from_array_view((
                [1usize, 3, CUNET_TILE_FULL_IN, CUNET_TILE_FULL_IN],
                tile_in.as_slice(),
            ))?;
            let outputs = session.run(ort::inputs![input])?;
            let (shape, data) = outputs[0].try_extract_tensor::<f32>()?;
            if shape.len() != 4 || shape[1] != 3 {
                bail!("Unexpected Waifu2x ONNX output tensor shape: {shape:?}");
            }
            let (oh, ow) = (shape[2] as usize, shape[3] as usize);
            let plane = oh * ow;
            let r_p = &data[..plane];
            let g_p = &data[plane..2 * plane];
            let b_p = &data[2 * plane..3 * plane];
            let oy0 = ty0 * 2;
            let ox0 = tx0 * 2;
            for dy in 0..valid_h.min(oh) {
                let dst_row = &mut out[(oy0 + dy) * out_w + ox0..];
                let src_off = dy * ow;
                for (dx, slot) in dst_row.iter_mut().enumerate().take(valid_w.min(ow)) {
                    let s = src_off + dx;
                    let y = 0.299 * r_p[s] + 0.587 * g_p[s] + 0.114 * b_p[s];
                    *slot = (y.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                }
            }
        }
    }
    GrayImage::from_raw(out_w as u32, out_h as u32, out)
        .context("ONNX gray output buffer size mismatch")
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn run_artcnn_luma_plane(
    session: &mut Session,
    y_src: &[f32],
    w: usize,
    h: usize,
) -> Result<Vec<f32>> {
    let (out_w, out_h) = (w * 2, h * 2);
    let mut y_out = vec![0.0f32; out_w * out_h];
    let mut tile_in = vec![0.0f32; ARTCNN_TILE_FULL_IN * ARTCNN_TILE_FULL_IN];
    let pad = ARTCNN_PAD_IN as isize;

    for ty0 in (0..h).step_by(ARTCNN_TILE_IN) {
        let valid_h = ((h - ty0) * 2).min(ARTCNN_TILE_OUT);
        for tx0 in (0..w).step_by(ARTCNN_TILE_IN) {
            let valid_w = ((w - tx0) * 2).min(ARTCNN_TILE_OUT);
            for dy in 0..ARTCNN_TILE_FULL_IN {
                let sy = mirror_coord(ty0 as isize + dy as isize - pad, h);
                let row = &y_src[sy * w..(sy + 1) * w];
                let out_row = dy * ARTCNN_TILE_FULL_IN;
                for dx in 0..ARTCNN_TILE_FULL_IN {
                    let sx = mirror_coord(tx0 as isize + dx as isize - pad, w);
                    tile_in[out_row + dx] = row[sx];
                }
            }
            let input = TensorRef::from_array_view((
                [1usize, 1, ARTCNN_TILE_FULL_IN, ARTCNN_TILE_FULL_IN],
                tile_in.as_slice(),
            ))?;
            let outputs = session.run(ort::inputs![input])?;
            let (shape, data) = outputs[0].try_extract_tensor::<f32>()?;
            if shape.len() != 4 || shape[1] != 1 {
                bail!("Unexpected ArtCNN ONNX output tensor shape: {shape:?}");
            }
            let (oh, ow) = (shape[2] as usize, shape[3] as usize);
            let oy0 = ty0 * 2;
            let ox0 = tx0 * 2;
            for dy in 0..valid_h.min(oh.saturating_sub(ARTCNN_OUT_CROP)) {
                let dst_row = &mut y_out[(oy0 + dy) * out_w + ox0..];
                let src_off = (dy + ARTCNN_OUT_CROP) * ow + ARTCNN_OUT_CROP;
                for (dx, slot) in dst_row
                    .iter_mut()
                    .enumerate()
                    .take(valid_w.min(ow.saturating_sub(ARTCNN_OUT_CROP)))
                {
                    *slot = data[src_off + dx].clamp(0.0, 1.0);
                }
            }
        }
    }
    Ok(y_out)
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn run_artcnn_gray(session: &mut Session, src: &[u8], w: usize, h: usize) -> Result<GrayImage> {
    const INV255: f32 = 1.0 / 255.0;
    let y_src: Vec<f32> = src.iter().map(|&p| f32::from(p) * INV255).collect();
    let y_out = run_artcnn_luma_plane(session, &y_src, w, h)?;
    let out: Vec<u8> = y_out
        .iter()
        .map(|&v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)
        .collect();
    GrayImage::from_raw((w * 2) as u32, (h * 2) as u32, out)
        .context("ArtCNN gray output buffer size mismatch")
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn run_artcnn_rgb(session: &mut Session, rgb: &RgbImage) -> Result<RgbImage> {
    const INV255: f32 = 1.0 / 255.0;
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    let src = rgb.as_raw();
    let mut y_src = Vec::with_capacity(w * h);
    for px in src.chunks_exact(3) {
        let r = f32::from(px[0]) * INV255;
        let g = f32::from(px[1]) * INV255;
        let b = f32::from(px[2]) * INV255;
        y_src.push((0.2126 * r + 0.7152 * g + 0.0722 * b).clamp(0.0, 1.0));
    }
    let y_out = run_artcnn_luma_plane(session, &y_src, w, h)?;

    let (out_w, out_h) = (w * 2, h * 2);
    let base = resize_rgb_linear_fast(
        rgb,
        out_w as u32,
        out_h as u32,
        ResamplingFunction::Lanczos3,
    );
    let b_raw = base.as_raw();
    let mut out = vec![0u8; out_w * out_h * 3];
    for (i, &y_new) in y_out.iter().enumerate() {
        let o = i * 3;
        let r = f32::from(b_raw[o]) * INV255;
        let g = f32::from(b_raw[o + 1]) * INV255;
        let b = f32::from(b_raw[o + 2]) * INV255;
        let dy = y_new - (0.2126 * r + 0.7152 * g + 0.0722 * b);
        out[o] = ((r + dy).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        out[o + 1] = ((g + dy).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        out[o + 2] = ((b + dy).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    }
    RgbImage::from_raw(out_w as u32, out_h as u32, out)
        .context("ArtCNN RGB output buffer size mismatch")
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn try_cunet_rgb(rgb: &RgbImage) -> Option<RgbImage> {
    let pool = cunet_pool()?;
    let mut session = pool.acquire().ok()?;
    let res = run_cunet_rgb_tiled(
        &mut session,
        rgb.as_raw(),
        rgb.width() as usize,
        rgb.height() as usize,
    );
    pool.release(session);
    res.ok()
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn try_cunet_gray(gray: &GrayImage) -> Option<GrayImage> {
    let pool = cunet_pool()?;
    let mut session = pool.acquire().ok()?;
    let res = run_cunet_gray_tiled(
        &mut session,
        gray.as_raw(),
        gray.width() as usize,
        gray.height() as usize,
    );
    pool.release(session);
    res.ok()
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn try_artcnn_rgb(rgb: &RgbImage) -> Option<RgbImage> {
    let pool = artcnn_pool()?;
    let mut session = pool.acquire().ok()?;
    let res = run_artcnn_rgb(&mut session, rgb);
    pool.release(session);
    res.ok()
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn try_artcnn_gray(gray: &GrayImage) -> Option<GrayImage> {
    let pool = artcnn_pool()?;
    let mut session = pool.acquire().ok()?;
    let res = run_artcnn_gray(
        &mut session,
        gray.as_raw(),
        gray.width() as usize,
        gray.height() as usize,
    );
    pool.release(session);
    res.ok()
}

/// Upscale an RGB comic/illustration page 2× using the selected `ComicAiModel`.
pub fn try_upscale_rgb_2x_onnx_with_model(
    rgb: &RgbImage,
    ai_model: ComicAiModel,
) -> Option<RgbImage> {
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        let _ = (rgb, ai_model);
        None
    }
    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    {
        if rgb.width() < 32 || rgb.height() < 32 {
            return None;
        }
        match ai_model {
            ComicAiModel::Artcnn => try_artcnn_rgb(rgb).or_else(|| try_cunet_rgb(rgb)),
            ComicAiModel::Hybrid | ComicAiModel::Waifu2x => {
                try_cunet_rgb(rgb).or_else(|| try_artcnn_rgb(rgb))
            }
        }
    }
}

/// Upscale a B&W/grayscale manga or comic page 2× using the selected `ComicAiModel`.
pub fn try_upscale_gray_2x_onnx_with_model(
    gray: &GrayImage,
    ai_model: ComicAiModel,
) -> Option<GrayImage> {
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        let _ = (gray, ai_model);
        None
    }
    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    {
        if gray.width() < 32 || gray.height() < 32 {
            return None;
        }
        match ai_model {
            ComicAiModel::Hybrid | ComicAiModel::Artcnn => {
                try_artcnn_gray(gray).or_else(|| try_cunet_gray(gray))
            }
            ComicAiModel::Waifu2x => try_cunet_gray(gray).or_else(|| try_artcnn_gray(gray)),
        }
    }
}

/// Upscale an RGB comic/illustration page 2× using the default `ComicAiModel::Hybrid`.
pub fn try_upscale_rgb_2x_onnx(rgb: &RgbImage) -> Option<RgbImage> {
    try_upscale_rgb_2x_onnx_with_model(rgb, ComicAiModel::default())
}

/// Upscale a B&W/grayscale manga or comic page 2× using the default `ComicAiModel::Hybrid`.
pub fn try_upscale_gray_2x_onnx(gray: &GrayImage) -> Option<GrayImage> {
    try_upscale_gray_2x_onnx_with_model(gray, ComicAiModel::default())
}

/// Optional background pre-warm when the user has AI upscaling enabled and model(s) are cached.
pub fn prewarm_neural_if_cached() {
    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    {
        let have_cunet = is_neural_model_cached();
        let have_artcnn = is_artcnn_model_cached();
        if !have_cunet && !have_artcnn {
            return;
        }
        static STARTED: AtomicBool = AtomicBool::new(false);
        if STARTED.swap(true, AtomicOrdering::AcqRel) {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("kindle-thing-onnx-warm".into())
            .spawn(move || {
                if have_artcnn {
                    let _ = artcnn_pool();
                }
                if have_cunet {
                    let _ = cunet_pool();
                }
            });
    }
}
