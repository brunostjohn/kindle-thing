//! Gamma-correct linear-light SIMD image resizing (`u8 -> 14-bit linear u16 -> pic-scale SIMD
//! -> sRGB u8`) with L1-resident LUTs and thread-local reusable plan + scratch caches.
//!
//! Downscaling in physical linear light preserves thin black ink strokes, hatching, furigana,
//! and anti-aliased edges without washing them out into muddy gray.

use super::resize::{resize_gray_slice_fast, resize_rgb_fast};
use image::{GrayImage, RgbImage};
use pic_scale::{
    ImageSize, ImageStore, ImageStoreMut, Resampling, ResamplingFunction, Scaler, ThreadingPolicy,
};
use std::{
    cell::RefCell,
    mem::{Discriminant, discriminant},
    sync::{Arc, OnceLock},
};

const LINEAR_BIT_DEPTH: usize = 14;
const LINEAR_MAX: usize = (1 << LINEAR_BIT_DEPTH) - 1; // 16383
const LINEAR_LUT_LEN: usize = LINEAR_MAX + 1; // 16 KiB -> fits in CPU L1d cache
const RESIZE_CACHE_SLOTS: usize = 8;

type ResizeCacheKey = (u32, u32, u32, u32, Discriminant<ResamplingFunction>);

fn srgb_u8_to_lin14_lut() -> &'static [u16; 256] {
    static LUT: OnceLock<[u16; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = [0u16; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let s = i as f64 / 255.0;
            let lin = if s <= 0.040_45 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            };
            *slot = (lin * LINEAR_MAX as f64)
                .round()
                .clamp(0.0, LINEAR_MAX as f64) as u16;
        }
        t[0] = 0;
        t[255] = LINEAR_MAX as u16;
        t
    })
}

fn lin14_to_srgb_u8_lut() -> &'static [u8; LINEAR_LUT_LEN] {
    static LUT: OnceLock<[u8; LINEAR_LUT_LEN]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = [0u8; LINEAR_LUT_LEN];
        for (i, slot) in t.iter_mut().enumerate() {
            let lin = i as f64 / LINEAR_MAX as f64;
            let srgb = if lin <= 0.003_130_8 {
                lin * 12.92
            } else {
                1.055 * lin.powf(1.0 / 2.4) - 0.055
            };
            *slot = (srgb * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        t[0] = 0;
        t[LINEAR_MAX] = 255;
        t
    })
}

struct CachedLinearPlan<const N: usize> {
    key: ResizeCacheKey,
    plan: Arc<Resampling<u16, N>>,
}

struct LinearPlanCache<const N: usize> {
    slots: [Option<CachedLinearPlan<N>>; RESIZE_CACHE_SLOTS],
    src_lin: Vec<u16>,
    dst_lin: Vec<u16>,
    scratch: Vec<u16>,
}

impl<const N: usize> LinearPlanCache<N> {
    const fn new() -> Self {
        Self {
            slots: [const { None }; RESIZE_CACHE_SLOTS],
            src_lin: Vec::new(),
            dst_lin: Vec::new(),
            scratch: Vec::new(),
        }
    }

    fn get_or_build(
        &mut self,
        key: ResizeCacheKey,
        build: impl FnOnce() -> Result<Arc<Resampling<u16, N>>, pic_scale::PicScaleError>,
    ) -> Result<Arc<Resampling<u16, N>>, pic_scale::PicScaleError> {
        for i in 0..RESIZE_CACHE_SLOTS {
            if let Some(slot) = &self.slots[i]
                && slot.key == key
            {
                let plan = Arc::clone(&slot.plan);
                if i > 0 {
                    let hit = self.slots[i].take();
                    self.slots[..=i].rotate_right(1);
                    self.slots[0] = hit;
                }
                return Ok(plan);
            }
        }
        let plan = build()?;
        self.slots.rotate_right(1);
        self.slots[0] = Some(CachedLinearPlan {
            key,
            plan: Arc::clone(&plan),
        });
        Ok(plan)
    }
}

thread_local! {
    static RGB_LINEAR_CACHE: RefCell<LinearPlanCache<3>> = const { RefCell::new(LinearPlanCache::new()) };
    static GRAY_LINEAR_CACHE: RefCell<LinearPlanCache<1>> = const { RefCell::new(LinearPlanCache::new()) };
}

/// Gamma-correct linear-light SIMD RGB resize via 14-bit `pic-scale` `u16` resampling.
/// Reuses thread-local plan & linear staging buffers across pages to avoid heap churn.
pub fn resize_rgb_linear_fast(
    src: &RgbImage,
    dst_w: u32,
    dst_h: u32,
    filter: ResamplingFunction,
) -> RgbImage {
    let (src_w, src_h) = src.dimensions();
    if dst_w == 0 || dst_h == 0 || src_w == 0 || src_h == 0 {
        return resize_rgb_fast(src, dst_w, dst_h, filter);
    }
    if src_w == dst_w && src_h == dst_h {
        return src.clone();
    }
    if let Some(gpu_img) = crate::gpu::try_resize_rgb_linear_gpu(src, dst_w, dst_h, filter) {
        return gpu_img;
    }
    resize_rgb_linear_cpu(src, dst_w, dst_h, filter)
}

pub(crate) fn resize_rgb_linear_cpu(
    src: &RgbImage,
    dst_w: u32,
    dst_h: u32,
    filter: ResamplingFunction,
) -> RgbImage {
    let (src_w, src_h) = src.dimensions();

    let Some(src_len) = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|px| px.checked_mul(3))
    else {
        return resize_rgb_fast(src, dst_w, dst_h, filter);
    };
    let Some(dst_len) = (dst_w as usize)
        .checked_mul(dst_h as usize)
        .and_then(|px| px.checked_mul(3))
    else {
        return resize_rgb_fast(src, dst_w, dst_h, filter);
    };

    let to_lin = srgb_u8_to_lin14_lut();
    let to_srgb = lin14_to_srgb_u8_lut();
    let key = (src_w, src_h, dst_w, dst_h, discriminant(&filter));

    let res = RGB_LINEAR_CACHE.with(|cell| -> Result<Vec<u8>, pic_scale::PicScaleError> {
        let mut cache = cell.borrow_mut();
        let src_size = ImageSize::new(src_w as usize, src_h as usize);
        let dst_size = ImageSize::new(dst_w as usize, dst_h as usize);
        let plan = cache.get_or_build(key, || {
            Scaler::new(filter)
                .set_threading_policy(ThreadingPolicy::Single)
                .plan_rgb_resampling16(src_size, dst_size, LINEAR_BIT_DEPTH)
        })?;

        if cache.src_lin.len() < src_len {
            cache.src_lin.resize(src_len, 0);
        }
        if cache.dst_lin.len() < dst_len {
            cache.dst_lin.resize(dst_len, 0);
        }
        let needed = plan.scratch_size();
        if cache.scratch.len() < needed {
            cache.scratch.resize(needed, 0);
        }

        for (d, &s) in cache.src_lin[..src_len].iter_mut().zip(src.as_raw().iter()) {
            *d = to_lin[s as usize];
        }

        let cache_ref = &mut *cache;
        let mut src_store = ImageStore::<u16, 3>::borrow(
            &cache_ref.src_lin[..src_len],
            src_size.width,
            src_size.height,
        )?;
        src_store.bit_depth = LINEAR_BIT_DEPTH;
        let mut dst_store = ImageStoreMut::<u16, 3>::borrow(
            &mut cache_ref.dst_lin[..dst_len],
            dst_size.width,
            dst_size.height,
        )?;
        dst_store.bit_depth = LINEAR_BIT_DEPTH;
        plan.resample_with_scratch(&src_store, &mut dst_store, &mut cache_ref.scratch[..needed])?;

        let mut out = vec![0u8; dst_len];
        for (d, &v) in out.iter_mut().zip(cache_ref.dst_lin[..dst_len].iter()) {
            *d = to_srgb[(v as usize).min(LINEAR_MAX)];
        }
        Ok(out)
    });

    match res
        .ok()
        .and_then(|buf| RgbImage::from_raw(dst_w, dst_h, buf))
    {
        Some(img) => img,
        None => resize_rgb_fast(src, dst_w, dst_h, filter),
    }
}

/// Gamma-correct linear-light SIMD 1-channel grayscale resize from a raw luma slice.
pub fn resize_gray_slice_linear_fast(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    filter: ResamplingFunction,
) -> GrayImage {
    if dst_w == 0 || dst_h == 0 || src_w == 0 || src_h == 0 {
        return resize_gray_slice_fast(src, src_w, src_h, dst_w, dst_h, filter);
    }
    let Some(src_len) = (src_w as usize).checked_mul(src_h as usize) else {
        return resize_gray_slice_fast(src, src_w, src_h, dst_w, dst_h, filter);
    };
    if src.len() != src_len {
        return resize_gray_slice_fast(src, src_w, src_h, dst_w, dst_h, filter);
    }
    if src_w == dst_w && src_h == dst_h {
        return GrayImage::from_raw(dst_w, dst_h, src.to_vec())
            .unwrap_or_else(|| resize_gray_slice_fast(src, src_w, src_h, dst_w, dst_h, filter));
    }
    if let Some(gpu_img) =
        crate::gpu::try_resize_gray_linear_gpu(src, src_w, src_h, dst_w, dst_h, filter)
    {
        return gpu_img;
    }
    resize_gray_slice_linear_cpu(src, src_w, src_h, dst_w, dst_h, filter)
}

pub(crate) fn resize_gray_slice_linear_cpu(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    filter: ResamplingFunction,
) -> GrayImage {
    let Some(src_len) = (src_w as usize).checked_mul(src_h as usize) else {
        return resize_gray_slice_fast(src, src_w, src_h, dst_w, dst_h, filter);
    };
    let Some(dst_len) = (dst_w as usize).checked_mul(dst_h as usize) else {
        return resize_gray_slice_fast(src, src_w, src_h, dst_w, dst_h, filter);
    };

    let to_lin = srgb_u8_to_lin14_lut();
    let to_srgb = lin14_to_srgb_u8_lut();
    let key = (src_w, src_h, dst_w, dst_h, discriminant(&filter));

    let res = GRAY_LINEAR_CACHE.with(|cell| -> Result<Vec<u8>, pic_scale::PicScaleError> {
        let mut cache = cell.borrow_mut();
        let src_size = ImageSize::new(src_w as usize, src_h as usize);
        let dst_size = ImageSize::new(dst_w as usize, dst_h as usize);
        let plan = cache.get_or_build(key, || {
            Scaler::new(filter)
                .set_threading_policy(ThreadingPolicy::Single)
                .plan_planar_resampling16(src_size, dst_size, LINEAR_BIT_DEPTH)
        })?;

        if cache.src_lin.len() < src_len {
            cache.src_lin.resize(src_len, 0);
        }
        if cache.dst_lin.len() < dst_len {
            cache.dst_lin.resize(dst_len, 0);
        }
        let needed = plan.scratch_size();
        if cache.scratch.len() < needed {
            cache.scratch.resize(needed, 0);
        }

        for (d, &s) in cache.src_lin[..src_len].iter_mut().zip(src.iter()) {
            *d = to_lin[s as usize];
        }

        let cache_ref = &mut *cache;
        let mut src_store = ImageStore::<u16, 1>::borrow(
            &cache_ref.src_lin[..src_len],
            src_size.width,
            src_size.height,
        )?;
        src_store.bit_depth = LINEAR_BIT_DEPTH;
        let mut dst_store = ImageStoreMut::<u16, 1>::borrow(
            &mut cache_ref.dst_lin[..dst_len],
            dst_size.width,
            dst_size.height,
        )?;
        dst_store.bit_depth = LINEAR_BIT_DEPTH;
        plan.resample_with_scratch(&src_store, &mut dst_store, &mut cache_ref.scratch[..needed])?;

        let mut out = vec![0u8; dst_len];
        for (d, &v) in out.iter_mut().zip(cache_ref.dst_lin[..dst_len].iter()) {
            *d = to_srgb[(v as usize).min(LINEAR_MAX)];
        }
        Ok(out)
    });

    match res
        .ok()
        .and_then(|buf| GrayImage::from_raw(dst_w, dst_h, buf))
    {
        Some(img) => img,
        None => resize_gray_slice_fast(src, src_w, src_h, dst_w, dst_h, filter),
    }
}

/// Gamma-correct linear-light SIMD 1-channel grayscale resize.
pub fn resize_gray_linear_fast(
    src: &GrayImage,
    dst_w: u32,
    dst_h: u32,
    filter: ResamplingFunction,
) -> GrayImage {
    let (src_w, src_h) = src.dimensions();
    if src_w == dst_w && src_h == dst_h {
        return src.clone();
    }
    resize_gray_slice_linear_fast(src.as_raw(), src_w, src_h, dst_w, dst_h, filter)
}
