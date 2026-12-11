//! Unified low-resolution comic & manga upscaling orchestrator (`ComicUpscale::Auto` / `Off` / `Fast` / `Ai`):
//! - `Auto`: Uses `Ai` when hardware GPU/ANE neural acceleration is available (Apple Silicon CoreML
//!   or Windows DirectML with a hardware GPU), and `Fast` otherwise.
//! - `Off`: GPU/CPU linear-light Lanczos3/CatmullRom only.
//! - `Fast`: GPU WGSL 8×8 JPEG deblocking -> linear-light Lanczos3 -> GPU gradient-guided
//!   anti-ringing stroke tightening (~2 ms/page on Metal/Vulkan/DX12, works offline).
//! - `Ai`: Pre-trained MIT Waifu2x CUNet 2× ONNX on CoreML / DirectML / SIMD CPU -> linear-light
//!   Lanczos3 fit (silently falls back to `Fast` GPU when offline or model unavailable).

use super::linear_resize::{resize_gray_linear_fast, resize_rgb_linear_fast};
use image::{GrayImage, RgbImage};
use kt_core::settings::{ComicAiModel, ComicUpscale};
use pic_scale::ResamplingFunction;

/// Returns `true` when this machine has hardware GPU/ANE acceleration for ONNX AI 2× upscaling
/// (Apple Silicon CoreML or Windows DirectML with a non-CPU GPU adapter).
#[inline]
pub fn has_gpu_accelerated_ai() -> bool {
    #[cfg(any(
        all(target_os = "macos", target_arch = "aarch64"),
        target_os = "windows"
    ))]
    {
        crate::gpu::is_gpu_compute_available()
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        target_os = "windows"
    )))]
    {
        false
    }
}

#[inline]
fn should_use_ai(mode: ComicUpscale) -> bool {
    match mode {
        ComicUpscale::Ai => true,
        ComicUpscale::Auto => has_gpu_accelerated_ai(),
        ComicUpscale::Off | ComicUpscale::Fast => false,
    }
}

/// Returns `true` when the page is genuinely low-resolution relative to the target Kindle screen
/// (needs >= ~18% upscaling on both axes — avoids running SR on native/oversized scans!).
#[inline]
pub fn needs_comic_upscale(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> bool {
    src_w >= 64
        && src_h >= 64
        && u64::from(src_w) * 100 < u64::from(dst_w) * 85
        && u64::from(src_h) * 100 < u64::from(dst_h) * 85
}

/// Upscale a low-resolution RGB comic/manga page to `(dst_w, dst_h)` using the selected strategy
/// and AI model (`Hybrid`, `Artcnn`, or `Waifu2x`).
pub fn upscale_comic_rgb_with_model(
    src: &RgbImage,
    dst_w: u32,
    dst_h: u32,
    mode: ComicUpscale,
    ai_model: ComicAiModel,
) -> RgbImage {
    let (sw, sh) = src.dimensions();
    if mode == ComicUpscale::Off || !needs_comic_upscale(sw, sh, dst_w, dst_h) {
        return resize_rgb_linear_fast(src, dst_w, dst_h, ResamplingFunction::Lanczos3);
    }

    if should_use_ai(mode)
        && let Some(ai_2x) = crate::neural::try_upscale_rgb_2x_onnx_with_model(src, ai_model)
    {
        if ai_2x.dimensions() == (dst_w, dst_h) {
            return ai_2x;
        }
        return resize_rgb_linear_fast(&ai_2x, dst_w, dst_h, ResamplingFunction::CatmullRom);
    }

    // Fast pure-WGSL GPU pipeline: 8x8 JPEG deblock -> linear-light Lanczos3 -> EDI stroke tighten
    let mut pre = src.clone();
    let _ = crate::gpu::try_deblock_8x8_rgb_gpu(&mut pre);
    let mut up = resize_rgb_linear_fast(&pre, dst_w, dst_h, ResamplingFunction::Lanczos3);
    let scale = (dst_w as f32 / sw.max(1) as f32).clamp(1.0, 2.5);
    let strength = ((scale - 1.0) * 0.28).clamp(0.14, 0.36);
    let _ = crate::gpu::try_edi_tighten_rgb_gpu(&mut up, strength);
    up
}

/// Upscale a low-resolution RGB comic/manga page to `(dst_w, dst_h)` using the default AI model.
pub fn upscale_comic_rgb(src: &RgbImage, dst_w: u32, dst_h: u32, mode: ComicUpscale) -> RgbImage {
    upscale_comic_rgb_with_model(src, dst_w, dst_h, mode, ComicAiModel::default())
}

/// Upscale a low-resolution B&W/grayscale manga or comic page to `(dst_w, dst_h)` using the
/// selected strategy and AI model (`Hybrid`, `Artcnn`, or `Waifu2x`).
pub fn upscale_comic_gray_with_model(
    src: &GrayImage,
    dst_w: u32,
    dst_h: u32,
    mode: ComicUpscale,
    ai_model: ComicAiModel,
) -> GrayImage {
    let (sw, sh) = src.dimensions();
    if mode == ComicUpscale::Off || !needs_comic_upscale(sw, sh, dst_w, dst_h) {
        return resize_gray_linear_fast(src, dst_w, dst_h, ResamplingFunction::Lanczos3);
    }

    if should_use_ai(mode)
        && let Some(ai_2x) = crate::neural::try_upscale_gray_2x_onnx_with_model(src, ai_model)
    {
        if ai_2x.dimensions() == (dst_w, dst_h) {
            return ai_2x;
        }
        return resize_gray_linear_fast(&ai_2x, dst_w, dst_h, ResamplingFunction::CatmullRom);
    }

    let mut pre = src.clone();
    let _ = crate::gpu::try_deblock_8x8_gray_gpu(pre.as_mut(), sw, sh);
    let mut up = resize_gray_linear_fast(&pre, dst_w, dst_h, ResamplingFunction::Lanczos3);
    let scale = (dst_w as f32 / sw.max(1) as f32).clamp(1.0, 2.5);
    let strength = ((scale - 1.0) * 0.34).clamp(0.18, 0.44);
    let _ = crate::gpu::try_edi_tighten_gray_gpu(up.as_mut(), dst_w, dst_h, strength);
    up
}

/// Upscale a low-resolution B&W/grayscale manga or comic page to `(dst_w, dst_h)`.
pub fn upscale_comic_gray(
    src: &GrayImage,
    dst_w: u32,
    dst_h: u32,
    mode: ComicUpscale,
) -> GrayImage {
    upscale_comic_gray_with_model(src, dst_w, dst_h, mode, ComicAiModel::default())
}
