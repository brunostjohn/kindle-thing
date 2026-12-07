use crate::settings::{MAX_COMIC_GAMMA_PCT, MIN_COMIC_GAMMA_PCT, SpreadMode};
use image::{GrayImage, Rgb, RgbImage, imageops};
use pic_scale::{
    ImageSize, ImageStore, ImageStoreMut, Resampling, ResamplingFunction, Scaler, ThreadingPolicy,
};
use std::{
    cell::RefCell,
    f32::consts::PI,
    mem::{Discriminant, discriminant},
    sync::{Arc, OnceLock},
};

// ============================================================================
// Cross-Platform `pic-scale` SIMD Resizing (Thread-Local 8-Slot Plan Cache)
// ============================================================================

const RESIZE_CACHE_SLOTS: usize = 8;
type ResizeCacheKey = (u32, u32, u32, u32, Discriminant<ResamplingFunction>);

struct CachedResizePlan<const N: usize> {
    key: ResizeCacheKey,
    plan: Arc<Resampling<u8, N>>,
}

struct ResizePlanCache<const N: usize> {
    slots: [Option<CachedResizePlan<N>>; RESIZE_CACHE_SLOTS],
    scratch: Vec<u8>,
}

impl<const N: usize> ResizePlanCache<N> {
    const fn new() -> Self {
        Self {
            slots: [const { None }; RESIZE_CACHE_SLOTS],
            scratch: Vec::new(),
        }
    }

    fn get_or_build(
        &mut self,
        key: ResizeCacheKey,
        build: impl FnOnce() -> Result<Arc<Resampling<u8, N>>, pic_scale::PicScaleError>,
    ) -> Result<Arc<Resampling<u8, N>>, pic_scale::PicScaleError> {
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
        self.slots[0] = Some(CachedResizePlan {
            key,
            plan: Arc::clone(&plan),
        });
        Ok(plan)
    }
}

/// Fast, cache-friendly row-major 2× downsample for `RgbImage` (`2*dst_w × 2*dst_h -> dst_w × dst_h`)
/// that is **100% bit-for-bit identical** to `image::imageops::resize(src, dst_w, dst_h, FilterType::Triangle)`.
///
/// Replaces `image::imageops::resize`'s 17 MB intermediate `Rgba32FImage` + column-major thrash
/// with a single L1-resident `src_w * 3` `f32` row buffer (~20–50× faster).
pub(crate) fn downsample_2x_triangle_rgb_exact(src: &RgbImage) -> RgbImage {
    let (src_w, src_h) = src.dimensions();
    let dst_w = src_w / 2;
    let dst_h = src_h / 2;
    if dst_w < 2 || dst_h < 2 || dst_w * 2 != src_w || dst_h * 2 != src_h {
        return imageops::resize(
            src,
            dst_w.max(1),
            dst_h.max(1),
            imageops::FilterType::Triangle,
        );
    }

    // Exact normalized weights matching `image 0.25.10` `sample.rs` `triangle_kernel` for ratio=2.0:
    // - k == 0:        [0.75, 0.75, 0.25] / (0.75 + 0.75 + 0.25)
    // - 0 < k < N - 1: [0.25, 0.75, 0.75, 0.25] / 2.0 == [0.125, 0.375, 0.375, 0.125]
    // - k == N - 1:    [0.25, 0.75, 0.75] / (0.25 + 0.75 + 0.75)
    let edge_sum: f32 = 0.75f32 + 0.75f32 + 0.25f32; // 1.75
    let w_e0: f32 = 0.75f32 / edge_sum;
    let w_e1: f32 = 0.75f32 / edge_sum;
    let w_e2: f32 = 0.25f32 / edge_sum;
    let w_end0: f32 = 0.25f32 / edge_sum;
    let w_end1: f32 = 0.75f32 / edge_sum;
    let w_end2: f32 = 0.75f32 / edge_sum;

    let sw = src_w as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let src_stride = sw * 3;
    let dst_stride = dw * 3;
    let raw = src.as_raw();
    let mut out = vec![0u8; dst_stride * dh];
    let mut vrow = vec![0.0f32; src_stride];

    for dy in 0..dh {
        // 1. Vertical pass into single L1-resident `vrow` (matching exact accumulation order)
        if dy == 0 {
            let r0 = &raw[..src_stride];
            let r1 = &raw[src_stride..src_stride * 2];
            let r2 = &raw[src_stride * 2..src_stride * 3];
            for i in 0..src_stride {
                vrow[i] = (r0[i] as f32) * w_e0 + (r1[i] as f32) * w_e1 + (r2[i] as f32) * w_e2;
            }
        } else if dy == dh - 1 {
            let base = (2 * dh - 3) * src_stride;
            let r0 = &raw[base..base + src_stride];
            let r1 = &raw[base + src_stride..base + src_stride * 2];
            let r2 = &raw[base + src_stride * 2..base + src_stride * 3];
            for i in 0..src_stride {
                vrow[i] =
                    (r0[i] as f32) * w_end0 + (r1[i] as f32) * w_end1 + (r2[i] as f32) * w_end2;
            }
        } else {
            let base = (2 * dy - 1) * src_stride;
            let r0 = &raw[base..base + src_stride];
            let r1 = &raw[base + src_stride..base + src_stride * 2];
            let r2 = &raw[base + src_stride * 2..base + src_stride * 3];
            let r3 = &raw[base + src_stride * 3..base + src_stride * 4];
            for i in 0..src_stride {
                vrow[i] = (r0[i] as f32) * 0.125f32
                    + (r1[i] as f32) * 0.375f32
                    + (r2[i] as f32) * 0.375f32
                    + (r3[i] as f32) * 0.125f32;
            }
        }

        // 2. Horizontal pass directly from `vrow` into `out` row `dy`
        let dst_row = &mut out[dy * dst_stride..(dy + 1) * dst_stride];
        // dx = 0
        for c in 0..3 {
            let t = vrow[c] * w_e0 + vrow[3 + c] * w_e1 + vrow[6 + c] * w_e2;
            dst_row[c] = t.clamp(0.0, 255.0).round() as u8;
        }
        // interior 1..dw-1
        for dx in 1..dw - 1 {
            let s = (2 * dx - 1) * 3;
            let d = dx * 3;
            for c in 0..3 {
                let t = vrow[s + c] * 0.125f32
                    + vrow[s + 3 + c] * 0.375f32
                    + vrow[s + 6 + c] * 0.375f32
                    + vrow[s + 9 + c] * 0.125f32;
                dst_row[d + c] = t.clamp(0.0, 255.0).round() as u8;
            }
        }
        // dx = dw - 1
        {
            let s = (2 * dw - 3) * 3;
            let d = (dw - 1) * 3;
            for c in 0..3 {
                let t = vrow[s + c] * w_end0 + vrow[s + 3 + c] * w_end1 + vrow[s + 6 + c] * w_end2;
                dst_row[d + c] = t.clamp(0.0, 255.0).round() as u8;
            }
        }
    }

    RgbImage::from_raw(dst_w, dst_h, out).expect("exact 2x triangle downsample buffer size")
}

thread_local! {
    static RGB_RESIZE_CACHE: RefCell<ResizePlanCache<3>> = const { RefCell::new(ResizePlanCache::new()) };
    static GRAY_RESIZE_CACHE: RefCell<ResizePlanCache<1>> = const { RefCell::new(ResizePlanCache::new()) };
}

fn fallback_image_filter(filter: ResamplingFunction) -> imageops::FilterType {
    match filter {
        ResamplingFunction::Nearest => imageops::FilterType::Nearest,
        ResamplingFunction::Bilinear => imageops::FilterType::Triangle,
        ResamplingFunction::CatmullRom | ResamplingFunction::Bicubic => {
            imageops::FilterType::CatmullRom
        }
        ResamplingFunction::Gaussian => imageops::FilterType::Gaussian,
        _ => imageops::FilterType::Lanczos3,
    }
}

/// Cross-platform SIMD-accelerated RGB resize via `pic-scale`, with a thread-local 2-slot plan
/// cache + reusable scratch buffer so repeated same-size comic pages skip weight recomputation.
/// Falls back gracefully to `image::imageops::resize` on zero dimensions or planner errors.
#[allow(dead_code)]
pub(crate) fn resize_rgb_fast(
    src: &RgbImage,
    dst_w: u32,
    dst_h: u32,
    filter: ResamplingFunction,
) -> RgbImage {
    let (src_w, src_h) = src.dimensions();
    if dst_w == 0 || dst_h == 0 || src_w == 0 || src_h == 0 {
        return imageops::resize(src, dst_w, dst_h, fallback_image_filter(filter));
    }
    if src_w == dst_w && src_h == dst_h {
        return src.clone();
    }

    let Some(dst_len) = (dst_w as usize)
        .checked_mul(dst_h as usize)
        .and_then(|px| px.checked_mul(3))
    else {
        return imageops::resize(src, dst_w, dst_h, fallback_image_filter(filter));
    };

    let key = (src_w, src_h, dst_w, dst_h, discriminant(&filter));
    let res = RGB_RESIZE_CACHE.with(|cache_cell| -> Result<Vec<u8>, pic_scale::PicScaleError> {
        let mut cache = cache_cell.borrow_mut();
        let src_size = ImageSize::new(src_w as usize, src_h as usize);
        let dst_size = ImageSize::new(dst_w as usize, dst_h as usize);
        let plan = cache.get_or_build(key, || {
            Scaler::new(filter)
                .set_threading_policy(ThreadingPolicy::Single)
                .plan_rgb_resampling(src_size, dst_size)
        })?;
        let src_store = ImageStore::<u8, 3>::borrow(src.as_raw(), src_size.width, src_size.height)?;
        let mut dst_buf = vec![0u8; dst_len];
        let mut dst_store =
            ImageStoreMut::<u8, 3>::borrow(&mut dst_buf, dst_size.width, dst_size.height)?;
        let needed = plan.scratch_size();
        if cache.scratch.len() < needed {
            cache.scratch.resize(needed, 0);
        }
        plan.resample_with_scratch(&src_store, &mut dst_store, &mut cache.scratch[..needed])?;
        Ok(dst_buf)
    });

    match res
        .ok()
        .and_then(|buf| RgbImage::from_raw(dst_w, dst_h, buf))
    {
        Some(img) => img,
        None => imageops::resize(src, dst_w, dst_h, fallback_image_filter(filter)),
    }
}

/// Cross-platform SIMD-accelerated 1-channel grayscale resize from a raw luma slice via `pic-scale`,
/// sharing the thread-local 2-slot plan cache + scratch buffer with [`resize_gray_fast`].
pub(crate) fn resize_gray_slice_fast(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    filter: ResamplingFunction,
) -> GrayImage {
    let fallback = || {
        if let Some(img) = GrayImage::from_raw(src_w, src_h, src.to_vec()) {
            imageops::resize(&img, dst_w, dst_h, fallback_image_filter(filter))
        } else {
            GrayImage::new(dst_w, dst_h)
        }
    };

    if dst_w == 0 || dst_h == 0 || src_w == 0 || src_h == 0 {
        return fallback();
    }
    let Some(src_len) = (src_w as usize).checked_mul(src_h as usize) else {
        return fallback();
    };
    if src.len() != src_len {
        return fallback();
    }
    if src_w == dst_w && src_h == dst_h {
        return GrayImage::from_raw(dst_w, dst_h, src.to_vec()).unwrap_or_else(fallback);
    }

    let Some(dst_len) = (dst_w as usize).checked_mul(dst_h as usize) else {
        return fallback();
    };

    let key = (src_w, src_h, dst_w, dst_h, discriminant(&filter));
    let res = GRAY_RESIZE_CACHE.with(|cache_cell| -> Result<Vec<u8>, pic_scale::PicScaleError> {
        let mut cache = cache_cell.borrow_mut();
        let src_size = ImageSize::new(src_w as usize, src_h as usize);
        let dst_size = ImageSize::new(dst_w as usize, dst_h as usize);
        let plan = cache.get_or_build(key, || {
            Scaler::new(filter)
                .set_threading_policy(ThreadingPolicy::Single)
                .plan_planar_resampling(src_size, dst_size)
        })?;
        let src_store = ImageStore::<u8, 1>::borrow(src, src_size.width, src_size.height)?;
        let mut dst_buf = vec![0u8; dst_len];
        let mut dst_store =
            ImageStoreMut::<u8, 1>::borrow(&mut dst_buf, dst_size.width, dst_size.height)?;
        let needed = plan.scratch_size();
        if cache.scratch.len() < needed {
            cache.scratch.resize(needed, 0);
        }
        plan.resample_with_scratch(&src_store, &mut dst_store, &mut cache.scratch[..needed])?;
        Ok(dst_buf)
    });

    match res
        .ok()
        .and_then(|buf| GrayImage::from_raw(dst_w, dst_h, buf))
    {
        Some(img) => img,
        None => fallback(),
    }
}

/// Cross-platform SIMD-accelerated 1-channel grayscale resize via `pic-scale`, with a thread-local
/// 2-slot plan cache + reusable scratch buffer.
pub(crate) fn resize_gray_fast(
    src: &GrayImage,
    dst_w: u32,
    dst_h: u32,
    filter: ResamplingFunction,
) -> GrayImage {
    let (src_w, src_h) = src.dimensions();
    if dst_w == 0 || dst_h == 0 || src_w == 0 || src_h == 0 {
        return imageops::resize(src, dst_w, dst_h, fallback_image_filter(filter));
    }
    if src_w == dst_w && src_h == dst_h {
        return src.clone();
    }
    resize_gray_slice_fast(src.as_raw(), src_w, src_h, dst_w, dst_h, filter)
}

// ============================================================================
// Double-Page Spread Handling (Keep / Split / Rotate)
// ============================================================================

fn split_raw_halves<const CH: usize>(raw: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, Vec<u8>, u32) {
    let mid = w / 2;
    let left_w = mid;
    let right_w = w - mid;
    let left_stride = (left_w as usize) * CH;
    let right_stride = (right_w as usize) * CH;
    let full_stride = (w as usize) * CH;
    let mut left_buf = Vec::with_capacity(left_stride * (h as usize));
    let mut right_buf = Vec::with_capacity(right_stride * (h as usize));
    for row in raw.chunks_exact(full_stride) {
        left_buf.extend_from_slice(&row[..left_stride]);
        right_buf.extend_from_slice(&row[left_stride..]);
    }
    (left_buf, left_w, right_buf, right_w)
}

/// Detect wide landscape spreads (`width / height >= 1.25`) and apply the user's
/// `SpreadMode`. Returns `(output_pages, transformed)`.
pub fn apply_spread_mode(
    rgb: RgbImage,
    mode: SpreadMode,
    direction: &str,
) -> (Vec<RgbImage>, bool) {
    let (w, h) = rgb.dimensions();
    if mode == SpreadMode::Keep || w < 128 || h == 0 || (w as f32) / (h as f32) < 1.25 {
        return (vec![rgb], false);
    }
    match mode {
        SpreadMode::Keep => (vec![rgb], false),
        SpreadMode::Rotate => (vec![imageops::rotate90(&rgb)], true),
        SpreadMode::Split => {
            let (left_buf, left_w, right_buf, right_w) = split_raw_halves::<3>(rgb.as_raw(), w, h);
            let left =
                RgbImage::from_raw(left_w, h, left_buf).expect("valid left split dimensions");
            let right =
                RgbImage::from_raw(right_w, h, right_buf).expect("valid right split dimensions");
            if direction == "rtl" {
                (vec![right, left], true)
            } else {
                (vec![left, right], true)
            }
        }
    }
}

/// 1-channel grayscale variant of [`apply_spread_mode`] for native `GrayImage` pipelines.
#[allow(dead_code)]
pub fn apply_spread_mode_luma(
    gray: GrayImage,
    mode: SpreadMode,
    direction: &str,
) -> (Vec<GrayImage>, bool) {
    let (w, h) = gray.dimensions();
    if mode == SpreadMode::Keep || w < 128 || h == 0 || (w as f32) / (h as f32) < 1.25 {
        return (vec![gray], false);
    }
    match mode {
        SpreadMode::Keep => (vec![gray], false),
        SpreadMode::Rotate => (vec![imageops::rotate90(&gray)], true),
        SpreadMode::Split => {
            let (left_buf, left_w, right_buf, right_w) = split_raw_halves::<1>(gray.as_raw(), w, h);
            let left =
                GrayImage::from_raw(left_w, h, left_buf).expect("valid left split dimensions");
            let right =
                GrayImage::from_raw(right_w, h, right_buf).expect("valid right split dimensions");
            if direction == "rtl" {
                (vec![right, left], true)
            } else {
                (vec![left, right], true)
            }
        }
    }
}

// ============================================================================
// Webtoon / Vertical Strip Slicing
// ============================================================================

fn row_color_spread(rgb: &RgbImage, y: u32) -> u32 {
    let w = rgb.width() as usize;
    let step = (w / 128).max(1);
    let raw = rgb.as_raw();
    let row = &raw[(y as usize) * w * 3..(y as usize + 1) * w * 3];
    let mut min_r = 255u32;
    let mut max_r = 0u32;
    let mut min_g = 255u32;
    let mut max_g = 0u32;
    let mut min_b = 255u32;
    let mut max_b = 0u32;
    let mut x = 0usize;
    while x < w {
        let off = x * 3;
        let r = row[off] as u32;
        let g = row[off + 1] as u32;
        let b = row[off + 2] as u32;
        min_r = min_r.min(r);
        max_r = max_r.max(r);
        min_g = min_g.min(g);
        max_g = max_g.max(g);
        min_b = min_b.min(b);
        max_b = max_b.max(b);
        x += step;
    }
    (max_r - min_r) + (max_g - min_g) + (max_b - min_b)
}

fn row_luma_spread(gray: &GrayImage, y: u32) -> u32 {
    let w = gray.width() as usize;
    let step = (w / 128).max(1);
    let raw = gray.as_raw();
    let row = &raw[(y as usize) * w..(y as usize + 1) * w];
    let mut min_y = 255u32;
    let mut max_y = 0u32;
    let mut x = 0usize;
    while x < w {
        let v = row[x] as u32;
        min_y = min_y.min(v);
        max_y = max_y.max(v);
        x += step;
    }
    // Scale by 3 to match RGB's (max_r - min_r) + (max_g - min_g) + (max_b - min_b) <= 24 threshold.
    (max_y - min_y) * 3
}

fn compute_webtoon_cut_ranges(
    w: u32,
    h: u32,
    mut row_spread: impl FnMut(u32) -> u32,
) -> Vec<(u32, u32)> {
    let target_h = ((w as f32) * 1.45).round().clamp(128.0, 60_000.0) as u32;
    let min_h = ((target_h as f32) * 0.55).round().max(64.0) as u32;
    let max_h = ((target_h as f32) * 1.25).round().min(65_000.0) as u32;

    let mut ranges = Vec::new();
    let mut y = 0u32;
    while y < h {
        let remaining = h - y;
        if remaining <= max_h {
            ranges.push((y, remaining));
            break;
        }

        let search_start = y.saturating_add(min_h).min(h - 1);
        let search_end = y.saturating_add(max_h).min(h - 1);
        let ideal = y.saturating_add(target_h).min(search_end);

        // Find contiguous uniform-gutter runs (row_spread <= 24) and also track
        // the lowest-variance fallback row in case a full-bleed scene has no gutter.
        let mut best_gutter: Option<(u32, u32)> = None; // (distance_to_ideal, cut_y)
        let mut best_fallback: (u32, u32, u32) = (u32::MAX, u32::MAX, ideal); // (spread, dist, y)
        let mut run_start: Option<u32> = None;

        let finish_run = |start: u32, end: u32, best: &mut Option<(u32, u32)>| {
            let mid = start + (end - start) / 2;
            let dist = mid.abs_diff(ideal);
            if best.is_none_or(|(best_dist, _)| dist < best_dist) {
                *best = Some((dist, mid));
            }
        };

        for row in search_start..=search_end {
            let spread = row_spread(row);
            let dist = row.abs_diff(ideal);
            if (spread, dist) < (best_fallback.0, best_fallback.1) {
                best_fallback = (spread, dist, row);
            }
            if spread <= 24 {
                if run_start.is_none() {
                    run_start = Some(row);
                }
            } else if let Some(start) = run_start.take() {
                finish_run(start, row - 1, &mut best_gutter);
            }
        }
        if let Some(start) = run_start {
            finish_run(start, search_end, &mut best_gutter);
        }

        let cut_y = best_gutter
            .map(|(_, cut)| cut)
            .unwrap_or(best_fallback.2)
            .max(y + 1);
        ranges.push((y, cut_y - y));
        y = cut_y;
    }
    ranges
}

/// Slice tall vertical webtoon/manhwa strips (`height / width >= 2.0`) at horizontal
/// panel gutter breaks into e-reader-friendly pages (~1 : 1.45 aspect ratio).
pub fn slice_webtoon_strip(rgb: RgbImage) -> (Vec<RgbImage>, bool) {
    let (w, h) = rgb.dimensions();
    if w < 64 || h == 0 || (h as f32) / (w as f32) < 2.0 {
        return (vec![rgb], false);
    }

    let ranges = compute_webtoon_cut_ranges(w, h, |row| row_color_spread(&rgb, row));
    if ranges.len() <= 1 {
        return (vec![rgb], false);
    }

    // Consume `raw` bottom-to-top via `split_off` so peak RAM stays ~1x instead of 2x
    // and each slice is a single contiguous memcpy.
    let row_stride = (w as usize) * 3;
    let mut raw = rgb.into_raw();
    let mut slices = Vec::with_capacity(ranges.len());
    for &(y0, sh) in ranges.iter().rev() {
        let chunk = if y0 == 0 {
            let mut top = std::mem::take(&mut raw);
            top.truncate((sh as usize) * row_stride);
            top.shrink_to_fit();
            top
        } else {
            raw.split_off((y0 as usize) * row_stride)
        };
        slices.push(RgbImage::from_raw(w, sh, chunk).expect("valid webtoon slice dimensions"));
    }
    slices.reverse();

    let sliced = slices.len() > 1;
    (slices, sliced)
}

/// 1-channel grayscale variant of [`slice_webtoon_strip`] for native `GrayImage` pipelines.
#[allow(dead_code)]
pub fn slice_webtoon_strip_luma(gray: GrayImage) -> (Vec<GrayImage>, bool) {
    let (w, h) = gray.dimensions();
    if w < 64 || h == 0 || (h as f32) / (w as f32) < 2.0 {
        return (vec![gray], false);
    }

    let ranges = compute_webtoon_cut_ranges(w, h, |row| row_luma_spread(&gray, row));
    if ranges.len() <= 1 {
        return (vec![gray], false);
    }

    let row_stride = w as usize;
    let mut raw = gray.into_raw();
    let mut slices = Vec::with_capacity(ranges.len());
    for &(y0, sh) in ranges.iter().rev() {
        let chunk = if y0 == 0 {
            let mut top = std::mem::take(&mut raw);
            top.truncate((sh as usize) * row_stride);
            top.shrink_to_fit();
            top
        } else {
            raw.split_off((y0 as usize) * row_stride)
        };
        slices.push(GrayImage::from_raw(w, sh, chunk).expect("valid webtoon slice dimensions"));
    }
    slices.reverse();

    let sliced = slices.len() > 1;
    (slices, sliced)
}

// ============================================================================
// Automatic Outer Margin Cropping
// ============================================================================

#[inline]
fn pixel_luma_chroma(p: Rgb<u8>) -> (u8, u8) {
    let [r, g, b] = p.0;
    let luma = ((77u32 * r as u32 + 150 * g as u32 + 29 * b as u32 + 128) >> 8) as u8;
    let chroma = r.max(g).max(b) - r.min(g).min(b);
    (luma, chroma)
}

/// Compact a cropped rectangle `(x0, y0, nw, nh)` in-place inside `raw` using `copy_within` +
/// `truncate` (zero extra image allocation).
fn crop_raw_in_place<const CH: usize>(
    raw: &mut Vec<u8>,
    w: u32,
    x0: u32,
    y0: u32,
    nw: u32,
    nh: u32,
) {
    let src_stride = (w as usize) * CH;
    let dst_stride = (nw as usize) * CH;
    let x_off = (x0 as usize) * CH;
    let y0_usize = y0 as usize;
    let nh_usize = nh as usize;

    if nw == w {
        let start = y0_usize * src_stride;
        let len = nh_usize * src_stride;
        if start > 0 {
            raw.copy_within(start..start + len, 0);
        }
    } else {
        for dy in 0..nh_usize {
            let src_start = (y0_usize + dy) * src_stride + x_off;
            let dst_start = dy * dst_stride;
            if dst_start != src_start {
                raw.copy_within(src_start..src_start + dst_stride, dst_start);
            }
        }
    }
    raw.truncate(nh_usize * dst_stride);
}

/// Scan left/right margins in cache-friendly 32-column horizontal strips (`[u32; 32]` outlier
/// counts + `u32` active mask) so each row reads 1–2 contiguous cache lines instead of striding
/// across the full image per column.
fn find_horizontal_margins<const CH: usize>(
    raw: &[u8],
    w: u32,
    top: u32,
    bottom: u32,
    max_col_outliers: u32,
    is_margin_px: impl Fn(&[u8]) -> bool,
) -> Option<(u32, u32)> {
    let row_stride = (w as usize) * CH;

    let mut left = 0u32;
    'left_scan: while left < w {
        let strip_w = ((w - left) as usize).min(32);
        let mut outliers = [0u32; 32];
        let mut active_mask: u32 = if strip_w == 32 {
            u32::MAX
        } else {
            (1u32 << strip_w) - 1
        };
        let x_base = (left as usize) * CH;

        for y in top..=bottom {
            let check_w = active_mask.trailing_ones() as usize;
            if check_w == 0 {
                break 'left_scan;
            }
            let row_start = (y as usize) * row_stride + x_base;
            let strip = &raw[row_start..row_start + check_w * CH];
            for (i, px) in strip.as_chunks::<CH>().0.iter().enumerate() {
                if !is_margin_px(px.as_slice()) {
                    outliers[i] += 1;
                    if outliers[i] > max_col_outliers {
                        active_mask &= !(1u32 << i);
                    }
                }
            }
        }

        let margin_cols = active_mask.trailing_ones() as usize;
        left += margin_cols as u32;
        if margin_cols < strip_w {
            break;
        }
    }

    if left >= w {
        return None;
    }

    let mut right = w - 1;
    'right_scan: while right > left {
        let avail = (right - left) as usize;
        let strip_w = avail.min(32);
        let x_start = (right as usize) + 1 - strip_w;
        let mut outliers = [0u32; 32];
        // Bit 0 tracks `right` (`idx = strip_w - 1`), bit k tracks `right - k`.
        let mut active_mask: u32 = if strip_w == 32 {
            u32::MAX
        } else {
            (1u32 << strip_w) - 1
        };

        for y in top..=bottom {
            let check_w = active_mask.trailing_ones() as usize;
            if check_w == 0 {
                break 'right_scan;
            }
            let start_i = strip_w - check_w;
            let row_start = (y as usize) * row_stride + (x_start + start_i) * CH;
            let strip = &raw[row_start..row_start + check_w * CH];
            for (off_i, px) in strip.as_chunks::<CH>().0.iter().enumerate() {
                let idx = start_i + off_i;
                if !is_margin_px(px.as_slice()) {
                    outliers[idx] += 1;
                    if outliers[idx] > max_col_outliers {
                        active_mask &= !(1u32 << (strip_w - 1 - idx));
                    }
                }
            }
        }

        let margin_cols = active_mask.trailing_ones() as usize;
        right -= margin_cols as u32;
        if margin_cols < strip_w {
            break;
        }
    }

    Some((left, right))
}

/// Conservatively trim uniform white or black outer margins while protecting artwork,
/// dust specks, and mostly blank pages. Returns `(image, cropped)`.
pub fn crop_page_margins(rgb: RgbImage) -> (RgbImage, bool) {
    let (w, h) = rgb.dimensions();
    if w < 64 || h < 64 {
        return (rgb, false);
    }

    let corners = [
        pixel_luma_chroma(*rgb.get_pixel(0, 0)),
        pixel_luma_chroma(*rgb.get_pixel(w - 1, 0)),
        pixel_luma_chroma(*rgb.get_pixel(0, h - 1)),
        pixel_luma_chroma(*rgb.get_pixel(w - 1, h - 1)),
    ];
    let light_corners = corners
        .iter()
        .filter(|&&(l, c)| l >= 228 && c <= 24)
        .count();
    let dark_corners = corners.iter().filter(|&&(l, c)| l <= 28 && c <= 24).count();

    let is_light = if light_corners >= 3 {
        true
    } else if dark_corners >= 3 {
        false
    } else {
        return (rgb, false);
    };

    let is_margin_rgb = |r: u8, g: u8, b: u8| -> bool {
        let (l, c) = pixel_luma_chroma(Rgb([r, g, b]));
        if c > 28 {
            return false;
        }
        if is_light { l >= 224 } else { l <= 32 }
    };

    let (x0, y0, nw, nh) = {
        let raw = rgb.as_raw();
        let w_usize = w as usize;
        let row_stride = w_usize * 3;
        let max_row_outliers = (w * 8) / 1000; // <= 0.8% scanner dust tolerance

        let row_is_margin = |y: u32| -> bool {
            let mut outliers = 0u32;
            let row = &raw[(y as usize) * row_stride..(y as usize + 1) * row_stride];
            for px in row.as_chunks::<3>().0 {
                if !is_margin_rgb(px[0], px[1], px[2]) {
                    outliers += 1;
                    if outliers > max_row_outliers {
                        return false;
                    }
                }
            }
            true
        };

        let mut top = 0u32;
        while top < h && row_is_margin(top) {
            top += 1;
        }
        if top >= h {
            return (rgb, false);
        }

        let mut bottom = h - 1;
        while bottom > top && row_is_margin(bottom) {
            bottom -= 1;
        }

        let col_h = bottom - top + 1;
        let max_col_outliers = (col_h * 8) / 1000;
        let Some((left, right)) =
            find_horizontal_margins::<3>(raw, w, top, bottom, max_col_outliers, |px| {
                is_margin_rgb(px[0], px[1], px[2])
            })
        else {
            return (rgb, false);
        };

        // Add 2px breathing pad so panel ink never gets shaved
        let pad = 2u32;
        let x0 = left.saturating_sub(pad);
        let y0 = top.saturating_sub(pad);
        let x1 = (right + pad).min(w - 1);
        let y1 = (bottom + pad).min(h - 1);
        let nw = x1 - x0 + 1;
        let nh = y1 - y0 + 1;

        // Guard: keep at least 40% of page area (protects minimal/blank splash pages)
        // and skip negligible trims (< 2% saved on both axes).
        let orig_area = (w as u64) * (h as u64);
        let new_area = (nw as u64) * (nh as u64);
        if nw < 64
            || nh < 64
            || new_area * 100 < orig_area * 40
            || (nw * 100 > w * 98 && nh * 100 > h * 98)
        {
            return (rgb, false);
        }
        (x0, y0, nw, nh)
    };

    let mut raw = rgb.into_raw();
    crop_raw_in_place::<3>(&mut raw, w, x0, y0, nw, nh);
    (
        RgbImage::from_raw(nw, nh, raw).expect("valid in-place cropped RGB dimensions"),
        true,
    )
}

/// 1-channel grayscale variant of [`crop_page_margins`] for native `GrayImage` pipelines.
#[allow(dead_code)]
pub fn crop_page_margins_luma(gray: GrayImage) -> (GrayImage, bool) {
    let (w, h) = gray.dimensions();
    if w < 64 || h < 64 {
        return (gray, false);
    }

    let corners = [
        gray.get_pixel(0, 0).0[0],
        gray.get_pixel(w - 1, 0).0[0],
        gray.get_pixel(0, h - 1).0[0],
        gray.get_pixel(w - 1, h - 1).0[0],
    ];
    let light_corners = corners.iter().filter(|&&l| l >= 228).count();
    let dark_corners = corners.iter().filter(|&&l| l <= 28).count();

    let is_light = if light_corners >= 3 {
        true
    } else if dark_corners >= 3 {
        false
    } else {
        return (gray, false);
    };

    let is_margin_luma = |v: u8| -> bool { if is_light { v >= 224 } else { v <= 32 } };

    let (x0, y0, nw, nh) = {
        let raw = gray.as_raw();
        let row_stride = w as usize;
        let max_row_outliers = (w * 8) / 1000;

        let row_is_margin = |y: u32| -> bool {
            let mut outliers = 0u32;
            let row = &raw[(y as usize) * row_stride..(y as usize + 1) * row_stride];
            for &v in row {
                if !is_margin_luma(v) {
                    outliers += 1;
                    if outliers > max_row_outliers {
                        return false;
                    }
                }
            }
            true
        };

        let mut top = 0u32;
        while top < h && row_is_margin(top) {
            top += 1;
        }
        if top >= h {
            return (gray, false);
        }

        let mut bottom = h - 1;
        while bottom > top && row_is_margin(bottom) {
            bottom -= 1;
        }

        let col_h = bottom - top + 1;
        let max_col_outliers = (col_h * 8) / 1000;
        let Some((left, right)) =
            find_horizontal_margins::<1>(raw, w, top, bottom, max_col_outliers, |px| {
                is_margin_luma(px[0])
            })
        else {
            return (gray, false);
        };

        let pad = 2u32;
        let x0 = left.saturating_sub(pad);
        let y0 = top.saturating_sub(pad);
        let x1 = (right + pad).min(w - 1);
        let y1 = (bottom + pad).min(h - 1);
        let nw = x1 - x0 + 1;
        let nh = y1 - y0 + 1;

        let orig_area = (w as u64) * (h as u64);
        let new_area = (nw as u64) * (nh as u64);
        if nw < 64
            || nh < 64
            || new_area * 100 < orig_area * 40
            || (nw * 100 > w * 98 && nh * 100 > h * 98)
        {
            return (gray, false);
        }
        (x0, y0, nw, nh)
    };

    let mut raw = gray.into_raw();
    crop_raw_in_place::<1>(&mut raw, w, x0, y0, nw, nh);
    (
        GrayImage::from_raw(nw, nh, raw).expect("valid in-place cropped Gray dimensions"),
        true,
    )
}

// ============================================================================
// Kaleido 3 / Colorsoft "Rainbow Eraser" (GPU wgpu + SoA Radix-4 SIMD CPU FFT)
// ============================================================================

const FFT_TILE: usize = 256;
const FFT_HALO: usize = 32;
const FFT_STRIDE: usize = FFT_TILE - 2 * FFT_HALO; // 192px valid interior per tile

/// Base-4 digit-reversal lookup table for 256 = 4^4 (self-inverse involution).
fn digit_reverse_base4_table() -> &'static [u8; FFT_TILE] {
    static TABLE: OnceLock<[u8; FFT_TILE]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u8; FFT_TILE];
        for (i, slot) in t.iter_mut().enumerate() {
            let d0 = i & 3;
            let d1 = (i >> 2) & 3;
            let d2 = (i >> 4) & 3;
            let d3 = (i >> 6) & 3;
            *slot = ((d0 << 6) | (d1 << 4) | (d2 << 2) | d3) as u8;
        }
        t
    })
}

/// Precomputed smooth diagonal frequency attenuation mask matching KCC's Kaleido 3
/// rainbow-artifact suppressor: attenuates high-frequency components (`r >= 0.30`
/// cycles/pixel) near the 45° / 135° / 225° / 315° color-filter-array diagonals by 90%,
/// while keeping horizontal/vertical lines, text, and low frequencies untouched.
///
/// Pre-scaled by `1 / (FFT_TILE * FFT_TILE)` so the inverse 2D FFT needs zero post-scaling passes.
fn rainbow_mask_scaled() -> &'static [f32; FFT_TILE * FFT_TILE] {
    static MASK: OnceLock<Box<[f32; FFT_TILE * FFT_TILE]>> = OnceLock::new();
    MASK.get_or_init(|| {
        let inv_n2 = 1.0f32 / ((FFT_TILE * FFT_TILE) as f32);
        let mut mask = vec![inv_n2; FFT_TILE * FFT_TILE].into_boxed_slice();
        let n = FFT_TILE as f32;
        for ky in 0..FFT_TILE {
            let fy = if ky <= FFT_TILE / 2 {
                ky as f32 / n
            } else {
                (ky as i32 - FFT_TILE as i32) as f32 / n
            };
            for kx in 0..FFT_TILE {
                let fx = if kx <= FFT_TILE / 2 {
                    kx as f32 / n
                } else {
                    (kx as i32 - FFT_TILE as i32) as f32 / n
                };
                let r = (fx * fx + fy * fy).sqrt();
                if r <= 0.27 {
                    continue;
                }
                let deg = fy.atan2(fx).to_degrees().rem_euclid(360.0);
                let rem = (deg - 45.0).rem_euclid(90.0);
                let angle_dist = rem.min(90.0 - rem);
                if angle_dist >= 13.0 {
                    continue;
                }

                let rw = if r >= 0.30 {
                    1.0
                } else {
                    0.5 * (1.0 - (PI * (r - 0.27) / 0.03).cos())
                };
                let aw = if angle_dist <= 10.0 {
                    1.0
                } else {
                    0.5 * (1.0 + (PI * (angle_dist - 10.0) / 3.0).cos())
                };
                mask[ky * FFT_TILE + kx] = (1.0 - 0.90 * (rw * aw)) * inv_n2;
            }
        }
        mask.try_into().unwrap()
    })
}

#[derive(Clone, Copy, Default)]
struct Radix4Twiddle {
    w1_re: f32,
    w1_im: f32,
    w2_re: f32,
    w2_im: f32,
    w3_re: f32,
    w3_im: f32,
}

struct Radix4TwiddleTables {
    fwd_s1: [Radix4Twiddle; 4],
    fwd_s2: [Radix4Twiddle; 16],
    fwd_s3: [Radix4Twiddle; 64],
    inv_s1: [Radix4Twiddle; 4],
    inv_s2: [Radix4Twiddle; 16],
    inv_s3: [Radix4Twiddle; 64],
}

fn fill_radix4_stage_twiddles<const M: usize>(
    fwd: &mut [Radix4Twiddle; M],
    inv: &mut [Radix4Twiddle; M],
) {
    let len = (M * 4) as f64;
    let step = (2.0 * std::f64::consts::PI) / len;
    for j in 0..M {
        let a = step * (j as f64);
        let (s1, c1) = a.sin_cos();
        let (s2, c2) = (2.0 * a).sin_cos();
        let (s3, c3) = (3.0 * a).sin_cos();
        fwd[j] = Radix4Twiddle {
            w1_re: c1 as f32,
            w1_im: (-s1) as f32,
            w2_re: c2 as f32,
            w2_im: (-s2) as f32,
            w3_re: c3 as f32,
            w3_im: (-s3) as f32,
        };
        inv[j] = Radix4Twiddle {
            w1_re: c1 as f32,
            w1_im: s1 as f32,
            w2_re: c2 as f32,
            w2_im: s2 as f32,
            w3_re: c3 as f32,
            w3_im: s3 as f32,
        };
    }
}

fn radix4_twiddle_tables() -> &'static Radix4TwiddleTables {
    static TABLES: OnceLock<Radix4TwiddleTables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut tables = Radix4TwiddleTables {
            fwd_s1: [Radix4Twiddle::default(); 4],
            fwd_s2: [Radix4Twiddle::default(); 16],
            fwd_s3: [Radix4Twiddle::default(); 64],
            inv_s1: [Radix4Twiddle::default(); 4],
            inv_s2: [Radix4Twiddle::default(); 16],
            inv_s3: [Radix4Twiddle::default(); 64],
        };
        fill_radix4_stage_twiddles(&mut tables.fwd_s1, &mut tables.inv_s1);
        fill_radix4_stage_twiddles(&mut tables.fwd_s2, &mut tables.inv_s2);
        fill_radix4_stage_twiddles(&mut tables.fwd_s3, &mut tables.inv_s3);
        tables
    })
}

#[inline]
fn radix4_butterfly_no_twiddle_x8<const INVERSE: bool>(
    re: &mut [[f32; 8]; FFT_TILE],
    im: &mut [[f32; 8]; FFT_TILE],
    i0: usize,
    i1: usize,
    i2: usize,
    i3: usize,
) {
    let a0r = re[i0];
    let a0i = im[i0];
    let a1r = re[i1];
    let a1i = im[i1];
    let a2r = re[i2];
    let a2i = im[i2];
    let a3r = re[i3];
    let a3i = im[i3];

    let mut y0r = [0.0f32; 8];
    let mut y0i = [0.0f32; 8];
    let mut y1r = [0.0f32; 8];
    let mut y1i = [0.0f32; 8];
    let mut y2r = [0.0f32; 8];
    let mut y2i = [0.0f32; 8];
    let mut y3r = [0.0f32; 8];
    let mut y3i = [0.0f32; 8];

    for l in 0..8 {
        let u0r = a0r[l] + a2r[l];
        let u0i = a0i[l] + a2i[l];
        let u1r = a0r[l] - a2r[l];
        let u1i = a0i[l] - a2i[l];
        let v0r = a1r[l] + a3r[l];
        let v0i = a1i[l] + a3i[l];
        let v1r = a1r[l] - a3r[l];
        let v1i = a1i[l] - a3i[l];

        y0r[l] = u0r + v0r;
        y0i[l] = u0i + v0i;
        y2r[l] = u0r - v0r;
        y2i[l] = u0i - v0i;
        if INVERSE {
            y1r[l] = u1r - v1i;
            y1i[l] = u1i + v1r;
            y3r[l] = u1r + v1i;
            y3i[l] = u1i - v1r;
        } else {
            y1r[l] = u1r + v1i;
            y1i[l] = u1i - v1r;
            y3r[l] = u1r - v1i;
            y3i[l] = u1i + v1r;
        }
    }

    re[i0] = y0r;
    im[i0] = y0i;
    re[i1] = y1r;
    im[i1] = y1i;
    re[i2] = y2r;
    im[i2] = y2i;
    re[i3] = y3r;
    im[i3] = y3i;
}

#[inline]
fn radix4_stage_x8<const INVERSE: bool, const M: usize>(
    re: &mut [[f32; 8]; FFT_TILE],
    im: &mut [[f32; 8]; FFT_TILE],
    twiddles: &[Radix4Twiddle],
) {
    let len = M * 4;
    for start in (0..FFT_TILE).step_by(len) {
        // j = 0: all twiddles are 1 + 0i (skip 3 complex multiplies).
        radix4_butterfly_no_twiddle_x8::<INVERSE>(
            re,
            im,
            start,
            start + M,
            start + 2 * M,
            start + 3 * M,
        );

        for (j, tw) in twiddles.iter().enumerate().take(M).skip(1) {
            let i0 = start + j;
            let i1 = i0 + M;
            let i2 = i0 + 2 * M;
            let i3 = i0 + 3 * M;

            let a0r = re[i0];
            let a0i = im[i0];
            let a1r = re[i1];
            let a1i = im[i1];
            let a2r = re[i2];
            let a2i = im[i2];
            let a3r = re[i3];
            let a3i = im[i3];

            let mut y0r = [0.0f32; 8];
            let mut y0i = [0.0f32; 8];
            let mut y1r = [0.0f32; 8];
            let mut y1i = [0.0f32; 8];
            let mut y2r = [0.0f32; 8];
            let mut y2i = [0.0f32; 8];
            let mut y3r = [0.0f32; 8];
            let mut y3i = [0.0f32; 8];

            for l in 0..8 {
                let t1r = a1r[l] * tw.w1_re - a1i[l] * tw.w1_im;
                let t1i = a1r[l] * tw.w1_im + a1i[l] * tw.w1_re;
                let t2r = a2r[l] * tw.w2_re - a2i[l] * tw.w2_im;
                let t2i = a2r[l] * tw.w2_im + a2i[l] * tw.w2_re;
                let t3r = a3r[l] * tw.w3_re - a3i[l] * tw.w3_im;
                let t3i = a3r[l] * tw.w3_im + a3i[l] * tw.w3_re;

                let u0r = a0r[l] + t2r;
                let u0i = a0i[l] + t2i;
                let u1r = a0r[l] - t2r;
                let u1i = a0i[l] - t2i;
                let v0r = t1r + t3r;
                let v0i = t1i + t3i;
                let v1r = t1r - t3r;
                let v1i = t1i - t3i;

                y0r[l] = u0r + v0r;
                y0i[l] = u0i + v0i;
                y2r[l] = u0r - v0r;
                y2i[l] = u0i - v0i;
                if INVERSE {
                    y1r[l] = u1r - v1i;
                    y1i[l] = u1i + v1r;
                    y3r[l] = u1r + v1i;
                    y3i[l] = u1i - v1r;
                } else {
                    y1r[l] = u1r + v1i;
                    y1i[l] = u1i - v1r;
                    y3r[l] = u1r - v1i;
                    y3i[l] = u1i + v1r;
                }
            }

            re[i0] = y0r;
            im[i0] = y0i;
            re[i1] = y1r;
            im[i1] = y1i;
            re[i2] = y2r;
            im[i2] = y2i;
            re[i3] = y3r;
            im[i3] = y3i;
        }
    }
}

/// Batched 8-row SoA 256-point Radix-4 (`4^4`) FFT operating on L1-resident `[f32; 8]` lanes
/// (expecting base-4 digit-reversed inputs).
#[inline]
fn fft256_radix4_x8<const INVERSE: bool>(
    re: &mut [[f32; 8]; FFT_TILE],
    im: &mut [[f32; 8]; FFT_TILE],
    tw: &Radix4TwiddleTables,
) {
    // Stage 0: m = 1, len = 4 (all twiddles are 1 + 0i).
    for start in (0..FFT_TILE).step_by(4) {
        radix4_butterfly_no_twiddle_x8::<INVERSE>(re, im, start, start + 1, start + 2, start + 3);
    }

    // Stages 1..3: m = 4, 16, 64.
    let (s1, s2, s3) = if INVERSE {
        (&tw.inv_s1[..], &tw.inv_s2[..], &tw.inv_s3[..])
    } else {
        (&tw.fwd_s1[..], &tw.fwd_s2[..], &tw.fwd_s3[..])
    };
    radix4_stage_x8::<INVERSE, 4>(re, im, s1);
    radix4_stage_x8::<INVERSE, 16>(re, im, s2);
    radix4_stage_x8::<INVERSE, 64>(re, im, s3);
}

struct RainbowFftScratch {
    // Transposed row-FFT result: layout [kx * 256 + y]
    trans_re: Box<[f32; FFT_TILE * FFT_TILE]>,
    trans_im: Box<[f32; FFT_TILE * FFT_TILE]>,
    // Column-IFFT result for the 192 valid interior rows: layout [dy * 256 + kx]
    mid_re: Box<[f32; FFT_STRIDE * FFT_TILE]>,
    mid_im: Box<[f32; FFT_STRIDE * FFT_TILE]>,
    // L1-resident 8-row SIMD panel (16 KiB total)
    panel_re: [[f32; 8]; FFT_TILE],
    panel_im: [[f32; 8]; FFT_TILE],
}

impl RainbowFftScratch {
    fn new_boxed() -> Box<Self> {
        let trans_re: Box<[f32; FFT_TILE * FFT_TILE]> = vec![0.0f32; FFT_TILE * FFT_TILE]
            .into_boxed_slice()
            .try_into()
            .unwrap();
        let trans_im: Box<[f32; FFT_TILE * FFT_TILE]> = vec![0.0f32; FFT_TILE * FFT_TILE]
            .into_boxed_slice()
            .try_into()
            .unwrap();
        let mid_re: Box<[f32; FFT_STRIDE * FFT_TILE]> = vec![0.0f32; FFT_STRIDE * FFT_TILE]
            .into_boxed_slice()
            .try_into()
            .unwrap();
        let mid_im: Box<[f32; FFT_STRIDE * FFT_TILE]> = vec![0.0f32; FFT_STRIDE * FFT_TILE]
            .into_boxed_slice()
            .try_into()
            .unwrap();
        Box::new(Self {
            trans_re,
            trans_im,
            mid_re,
            mid_im,
            panel_re: [[0.0; 8]; FFT_TILE],
            panel_im: [[0.0; 8]; FFT_TILE],
        })
    }
}

thread_local! {
    static RAINBOW_FFT_SCRATCH: RefCell<Option<Box<RainbowFftScratch>>> = const { RefCell::new(None) };
    static RAINBOW_LUMA_BUFS: RefCell<(Vec<u8>, Vec<u8>)> = const { RefCell::new((Vec::new(), Vec::new())) };
}

#[inline]
fn mirror_coord(mut v: isize, len: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let last = (len - 1) as isize;
    while v < 0 || v > last {
        if v < 0 {
            v = -v;
        }
        if v > last {
            v = 2 * last - v;
        }
    }
    v as usize
}

/// Exact inclusive `[lo, hi]` source coordinate span touched by a haloed 256px tile at `origin`.
#[inline]
fn mirrored_tile_span(origin: usize, len: usize) -> (usize, usize) {
    if origin >= FFT_HALO && origin - FFT_HALO + FFT_TILE <= len {
        return (origin - FFT_HALO, origin - FFT_HALO + FFT_TILE - 1);
    }
    if len <= 1 {
        return (0, 0);
    }
    let lo = origin as isize - FFT_HALO as isize;
    let hi = lo + (FFT_TILE as isize) - 1;
    if lo < 0 && hi >= 0 && (-lo) < len as isize && hi < len as isize {
        return (0, hi.max(-lo) as usize);
    }
    let mut min_c = len - 1;
    let mut max_c = 0usize;
    for t in 0..FFT_TILE {
        let c = mirror_coord(lo + t as isize, len);
        min_c = min_c.min(c);
        max_c = max_c.max(c);
    }
    (min_c, max_c)
}

/// Collect all `(x0, y0)` tiles whose 256×256 haloed region is NOT completely constant.
/// Constant tiles are an exact mathematical no-op because `mask[0] == 1.0 / N^2` (DC gain = 1).
fn collect_active_rainbow_tiles(src: &[u8], w: usize, h: usize) -> Vec<(usize, usize)> {
    let cols = w.div_ceil(FFT_STRIDE);
    let rows = h.div_ceil(FFT_STRIDE);
    let mut active = Vec::with_capacity(cols * rows);
    let mut y0 = 0usize;
    while y0 < h {
        let (y_lo, y_hi) = mirrored_tile_span(y0, h);
        let y_mid = (y_lo + y_hi) >> 1;
        let mut x0 = 0usize;
        while x0 < w {
            let (x_lo, x_hi) = mirrored_tile_span(x0, w);
            let first = src[y_lo * w + x_lo];
            let x_mid = (x_lo + x_hi) >> 1;
            // Fast 5-point probe catches >95% of active tiles in ~2ns before scanning rows.
            if src[y_mid * w + x_mid] != first
                || src[y_lo * w + x_hi] != first
                || src[y_hi * w + x_lo] != first
                || src[y_hi * w + x_hi] != first
            {
                active.push((x0, y0));
                x0 += FFT_STRIDE;
                continue;
            }
            let splat = u64::from_ne_bytes([first; 8]);
            let mut constant = true;
            'rows: for sy in y_lo..=y_hi {
                let row = &src[sy * w + x_lo..=sy * w + x_hi];
                let (chunks, rem) = row.as_chunks::<8>();
                for c in chunks {
                    if u64::from_ne_bytes(*c) != splat {
                        constant = false;
                        break 'rows;
                    }
                }
                if rem.iter().any(|&b| b != first) {
                    constant = false;
                    break 'rows;
                }
            }
            if !constant {
                active.push((x0, y0));
            }
            x0 += FFT_STRIDE;
        }
        y0 += FFT_STRIDE;
    }
    active
}

/// SIMD-friendly CPU fallback: dual-tile complex packing (`Z = A + iB`) + Split SoA +
/// batched 8-row Radix-4 (`256 = 4^4`) FFT with fused panel transposes and thread-local scratch.
fn erase_rainbow_luma_cpu(
    src: &[u8],
    dst: &mut [u8],
    w: usize,
    h: usize,
    active_tiles: &[(usize, usize)],
) {
    if active_tiles.is_empty() {
        return;
    }
    let mask = rainbow_mask_scaled();
    let tw = radix4_twiddle_tables();
    let rev4 = digit_reverse_base4_table();

    RAINBOW_FFT_SCRATCH.with(|cell| {
        let mut guard = cell.borrow_mut();
        let scratch = guard.get_or_insert_with(RainbowFftScratch::new_boxed);
        let RainbowFftScratch {
            trans_re,
            trans_im,
            mid_re,
            mid_im,
            panel_re,
            panel_im,
        } = &mut **scratch;

        let mut sx_a = [0usize; FFT_TILE];
        let mut sx_b = [0usize; FFT_TILE];

        for pair in active_tiles.chunks(2) {
            let (xa, ya) = pair[0];
            let bw_a = (w - xa).min(FFT_STRIDE);
            let bh_a = (h - ya).min(FFT_STRIDE);
            let x_int_a = xa >= FFT_HALO && xa - FFT_HALO + FFT_TILE <= w;
            if !x_int_a {
                for (tx, slot) in sx_a.iter_mut().enumerate() {
                    *slot = mirror_coord(xa as isize + tx as isize - FFT_HALO as isize, w);
                }
            }

            let tile_b = pair.get(1).map(|&(xb, yb)| {
                let bw_b = (w - xb).min(FFT_STRIDE);
                let bh_b = (h - yb).min(FFT_STRIDE);
                let x_int_b = xb >= FFT_HALO && xb - FFT_HALO + FFT_TILE <= w;
                if !x_int_b {
                    for (tx, slot) in sx_b.iter_mut().enumerate() {
                        *slot = mirror_coord(xb as isize + tx as isize - FFT_HALO as isize, w);
                    }
                }
                (xb, yb, bw_b, bh_b, x_int_b)
            });

            let bh_max = tile_b.map_or(bh_a, |(_, _, _, bh_b, _)| bh_a.max(bh_b));

            // Pass 1: Load 8 rows of (tile_a, tile_b) in base-4 digit-reversed order ->
            // forward row FFT -> fused contiguous transpose into `trans_re` / `trans_im`.
            #[allow(clippy::needless_range_loop)]
            for y_blk in (0..FFT_TILE).step_by(8) {
                for r in 0..8 {
                    let sy_a =
                        mirror_coord(ya as isize + (y_blk + r) as isize - FFT_HALO as isize, h);
                    let row_a = &src[sy_a * w..(sy_a + 1) * w];
                    if x_int_a {
                        let start = xa - FFT_HALO;
                        let slice_a = &row_a[start..start + FFT_TILE];
                        for (x, &dk) in rev4.iter().enumerate() {
                            panel_re[dk as usize][r] = slice_a[x] as f32;
                        }
                    } else {
                        for (x, &dk) in rev4.iter().enumerate() {
                            panel_re[dk as usize][r] = row_a[sx_a[x]] as f32;
                        }
                    }
                }

                if let Some((xb, yb, _, _, x_int_b)) = tile_b {
                    for r in 0..8 {
                        let sy_b =
                            mirror_coord(yb as isize + (y_blk + r) as isize - FFT_HALO as isize, h);
                        let row_b = &src[sy_b * w..(sy_b + 1) * w];
                        if x_int_b {
                            let start = xb - FFT_HALO;
                            let slice_b = &row_b[start..start + FFT_TILE];
                            for (x, &dk) in rev4.iter().enumerate() {
                                panel_im[dk as usize][r] = slice_b[x] as f32;
                            }
                        } else {
                            for (x, &dk) in rev4.iter().enumerate() {
                                panel_im[dk as usize][r] = row_b[sx_b[x]] as f32;
                            }
                        }
                    }
                } else {
                    panel_im.fill([0.0; 8]);
                }

                fft256_radix4_x8::<false>(panel_re, panel_im, tw);

                for kx in 0..FFT_TILE {
                    let dst_off = kx * FFT_TILE + y_blk;
                    trans_re[dst_off..dst_off + 8].copy_from_slice(&panel_re[kx]);
                    trans_im[dst_off..dst_off + 8].copy_from_slice(&panel_im[kx]);
                }
            }

            // Pass 2: Forward column FFT -> symmetric diagonal mask (pre-scaled by 1/N^2) ->
            // inverse column FFT -> fused contiguous transpose of only the `bh_max` valid rows
            // into `mid_re` / `mid_im`.
            for kx_blk in (0..FFT_TILE).step_by(8) {
                for r in 0..8 {
                    let row_off = (kx_blk + r) * FFT_TILE;
                    let src_re = &trans_re[row_off..row_off + FFT_TILE];
                    let src_im = &trans_im[row_off..row_off + FFT_TILE];
                    for (y, &dk) in rev4.iter().enumerate() {
                        let dku = dk as usize;
                        panel_re[dku][r] = src_re[y];
                        panel_im[dku][r] = src_im[y];
                    }
                }

                fft256_radix4_x8::<false>(panel_re, panel_im, tw);

                for ky in 0..FFT_TILE {
                    let m = &mask[ky * FFT_TILE + kx_blk..ky * FFT_TILE + kx_blk + 8];
                    for r in 0..8 {
                        panel_re[ky][r] *= m[r];
                        panel_im[ky][r] *= m[r];
                    }
                }

                for (i, &j_u8) in rev4.iter().enumerate() {
                    let j = j_u8 as usize;
                    if i < j {
                        panel_re.swap(i, j);
                        panel_im.swap(i, j);
                    }
                }

                fft256_radix4_x8::<true>(panel_re, panel_im, tw);

                for dy in 0..bh_max {
                    let y = FFT_HALO + dy;
                    let dst_off = dy * FFT_TILE + kx_blk;
                    mid_re[dst_off..dst_off + 8].copy_from_slice(&panel_re[y]);
                    mid_im[dst_off..dst_off + 8].copy_from_slice(&panel_im[y]);
                }
            }

            // Pass 3: Inverse row FFT on the `bh_max` valid interior rows only + write directly to `dst`.
            for dy_blk in (0..bh_max).step_by(8) {
                let rows = (bh_max - dy_blk).min(8);
                for r in 0..rows {
                    let row_off = (dy_blk + r) * FFT_TILE;
                    let src_re = &mid_re[row_off..row_off + FFT_TILE];
                    let src_im = &mid_im[row_off..row_off + FFT_TILE];
                    for (kx, &dk) in rev4.iter().enumerate() {
                        let dku = dk as usize;
                        panel_re[dku][r] = src_re[kx];
                        panel_im[dku][r] = src_im[kx];
                    }
                }

                fft256_radix4_x8::<true>(panel_re, panel_im, tw);

                for r in 0..rows {
                    let dy = dy_blk + r;
                    if dy < bh_a {
                        let dst_row = &mut dst[(ya + dy) * w + xa..(ya + dy) * w + xa + bw_a];
                        for (dx, out) in dst_row.iter_mut().enumerate() {
                            *out = (panel_re[FFT_HALO + dx][r].clamp(0.0, 255.0) + 0.5) as u8;
                        }
                    }
                    if let Some((xb, yb, bw_b, bh_b, _)) = tile_b
                        && dy < bh_b
                    {
                        let dst_row = &mut dst[(yb + dy) * w + xb..(yb + dy) * w + xb + bw_b];
                        for (dx, out) in dst_row.iter_mut().enumerate() {
                            *out = (panel_im[FFT_HALO + dx][r].clamp(0.0, 255.0) + 0.5) as u8;
                        }
                    }
                }
            }
        }
    });
}

fn erase_rainbow_luma_active(
    src: &[u8],
    dst: &mut [u8],
    w: usize,
    h: usize,
    active_tiles: &[(usize, usize)],
) {
    if active_tiles.is_empty() {
        return;
    }
    if crate::engine::gpu::try_erase_rainbow_luma_gpu(src, dst, w, h, active_tiles) {
        return;
    }
    erase_rainbow_luma_cpu(src, dst, w, h, active_tiles);
}

/// Suppress Kaleido 3 / Colorsoft rainbow moiré artifacts on an 8-bit grayscale page.
pub fn erase_rainbow_luma(luma: &mut [u8], width: u32, height: u32) {
    let (w, h) = (width as usize, height as usize);
    if w < 8 || h < 8 || luma.len() != w * h {
        return;
    }
    let active_tiles = collect_active_rainbow_tiles(luma, w, h);
    if active_tiles.is_empty() {
        return;
    }
    RAINBOW_LUMA_BUFS.with(|cell| {
        let mut bufs = cell.borrow_mut();
        let src = &mut bufs.0;
        src.clear();
        src.extend_from_slice(luma);
        erase_rainbow_luma_active(src, luma, w, h, &active_tiles);
    });
}

/// Suppress Kaleido 3 / Colorsoft rainbow moiré artifacts on a color RGB page by
/// filtering only the BT.601 luminance channel (leaving chroma U/V untouched).
pub fn erase_rainbow_rgb(rgb: &mut RgbImage) {
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    if w < 8 || h < 8 {
        return;
    }
    let raw: &mut [u8] = rgb.as_mut();
    RAINBOW_LUMA_BUFS.with(|cell| {
        let mut bufs = cell.borrow_mut();
        let (orig_y, filtered_y) = &mut *bufs;
        let len = w * h;
        orig_y.resize(len, 0);
        for (dst, px) in orig_y.iter_mut().zip(raw.as_chunks::<3>().0.iter()) {
            *dst =
                ((77u16 * px[0] as u16 + 150 * px[1] as u16 + 29 * px[2] as u16 + 128) >> 8) as u8;
        }
        let active_tiles = collect_active_rainbow_tiles(orig_y, w, h);
        if active_tiles.is_empty() {
            return;
        }
        // `erase_rainbow_luma_active` writes every pixel inside `active_tiles` without reading
        // `filtered_y`, and the tile interiors are pairwise disjoint — skip cloning `orig_y` and
        // update only active tiles with branchless `i16` SIMD arithmetic.
        filtered_y.resize(len, 0);
        erase_rainbow_luma_active(orig_y, filtered_y, w, h, &active_tiles);

        for &(x0, y0) in &active_tiles {
            let bw = (w - x0).min(FFT_STRIDE);
            let bh = (h - y0).min(FFT_STRIDE);
            for dy in 0..bh {
                let row_off = (y0 + dy) * w + x0;
                let oy_row = &orig_y[row_off..row_off + bw];
                let fy_row = &filtered_y[row_off..row_off + bw];
                let rgb_row = &mut raw[row_off * 3..(row_off + bw) * 3];
                for ((px, &oy), &fy) in rgb_row
                    .as_chunks_mut::<3>()
                    .0
                    .iter_mut()
                    .zip(oy_row.iter())
                    .zip(fy_row.iter())
                {
                    let delta = i16::from(fy) - i16::from(oy);
                    px[0] = (i16::from(px[0]) + delta).clamp(0, 255) as u8;
                    px[1] = (i16::from(px[1]) + delta).clamp(0, 255) as u8;
                    px[2] = (i16::from(px[2]) + delta).clamp(0, 255) as u8;
                }
            }
        }
    });
}

// ============================================================================
// Unsharp-Mask Sharpening & Gamma / Black-Level Control
// ============================================================================

fn build_gamma_lut(gamma_pct: u16) -> [u8; 256] {
    let clamped = gamma_pct.clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT);
    let exp = 100.0f32 / (clamped as f32);
    let mut lut = [0u8; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        let norm = (i as f32) / 255.0;
        *slot = (norm.powf(exp) * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    lut[0] = 0;
    lut[255] = 255;
    lut
}

/// Apply gamma / black-level adjustment to an RGB comic page via a 256-entry LUT.
/// Values below `100` deepen blacks and midtones (`pow(100 / gamma_pct)`); values above `100`
/// brighten midtones. `100` is an exact no-op.
pub fn apply_gamma_rgb(rgb: &mut RgbImage, gamma_pct: u16) {
    if gamma_pct == 100 {
        return;
    }
    let lut = build_gamma_lut(gamma_pct);
    for byte in rgb.as_flat_samples_mut().samples {
        *byte = lut[*byte as usize];
    }
}

/// Apply gamma / black-level adjustment to an 8-bit grayscale comic page via a 256-entry LUT.
/// `100` is an exact no-op.
pub fn apply_gamma_luma(luma: &mut GrayImage, gamma_pct: u16) {
    if gamma_pct == 100 {
        return;
    }
    let lut = build_gamma_lut(gamma_pct);
    for byte in luma.as_flat_samples_mut().samples {
        *byte = lut[*byte as usize];
    }
}

/// Horizontal 3-tap `[1, 2, 1]` sum across `CH` interleaved channels (stored unscaled in `u16`
/// so the subsequent vertical pass performs a single `/ 16` rounding with zero double-quantization).
#[inline]
fn blur_horiz_row<const CH: usize>(src: &[u8], dst: &mut [u16]) {
    let len = src.len();
    debug_assert_eq!(len, dst.len());
    debug_assert!(len >= CH * 3);

    for ((d, &s0), &s1) in dst[..CH].iter_mut().zip(&src[..CH]).zip(&src[CH..2 * CH]) {
        *d = (s0 as u16) * 3 + s1 as u16;
    }

    let left = &src[..len - 2 * CH];
    let mid = &src[CH..len - CH];
    let right = &src[2 * CH..len];
    let out = &mut dst[CH..len - CH];
    for (((d, &l), &m), &r) in out
        .iter_mut()
        .zip(left.iter())
        .zip(mid.iter())
        .zip(right.iter())
    {
        *d = l as u16 + (m as u16) * 2 + r as u16;
    }

    let base = len - CH;
    for ((d, &s0), &s1) in dst[base..]
        .iter_mut()
        .zip(&src[base - CH..base])
        .zip(&src[base..])
    {
        *d = s0 as u16 + (s1 as u16) * 3;
    }
}

fn sharpen_raw<const CH: usize>(raw: &mut [u8], w: usize, h: usize, amount: f32) {
    if !amount.is_finite() || amount <= 0.001 || w < 3 || h < 3 {
        return;
    }
    let Some(stride) = w.checked_mul(CH) else {
        return;
    };
    if stride.checked_mul(h) != Some(raw.len()) {
        return;
    }

    let amount_q12 = (amount.clamp(0.0, 64.0) * 4096.0).round() as i32;

    let mut r_prev = vec![0u16; stride];
    let mut r_curr = vec![0u16; stride];
    let mut r_next = vec![0u16; stride];

    blur_horiz_row::<CH>(&raw[..stride], &mut r_curr);
    r_prev.copy_from_slice(&r_curr);
    blur_horiz_row::<CH>(&raw[stride..stride * 2], &mut r_next);

    for y in 0..h {
        let row = &mut raw[y * stride..(y + 1) * stride];
        for (((dst, &up), &mid), &dn) in row
            .iter_mut()
            .zip(r_prev.iter())
            .zip(r_curr.iter())
            .zip(r_next.iter())
        {
            let blur = ((up as u32 + (mid as u32) * 2 + dn as u32 + 8) >> 4) as i32;
            let orig = *dst as i32;
            let diff = orig - blur;
            let mask = -i32::from(diff.abs() >= 2);
            let adj = ((diff * amount_q12 + 2048) >> 12) & mask;
            *dst = (orig + adj).clamp(0, 255) as u8;
        }
        if y + 1 < h {
            std::mem::swap(&mut r_prev, &mut r_curr);
            std::mem::swap(&mut r_curr, &mut r_next);
            if y + 2 < h {
                let next_src = &raw[(y + 2) * stride..(y + 3) * stride];
                blur_horiz_row::<CH>(next_src, &mut r_next);
            } else {
                r_next.copy_from_slice(&r_curr);
            }
        }
    }
}

/// Fast separable 3-tap Gaussian unsharp-mask sharpening for RGB comic pages.
/// Uses a `|orig - blur| >= 2` edge threshold so flat screentones do not accumulate noise.
pub fn sharpen_rgb(rgb: &mut RgbImage, amount: f32) {
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    sharpen_raw::<3>(rgb.as_mut(), w, h, amount);
}

/// Fast separable 3-tap Gaussian unsharp-mask sharpening for 8-bit grayscale comic pages.
/// Uses a `|orig - blur| >= 2` edge threshold so flat screentones do not accumulate noise.
pub fn sharpen_luma(luma: &mut GrayImage, amount: f32) {
    let (w, h) = (luma.width() as usize, luma.height() as usize);
    sharpen_raw::<1>(luma.as_mut(), w, h, amount);
}

// ============================================================================
// Comic & Manga Scan Cleanup (CMYK Black Lift, Paper Whitening & Flattening)
// ============================================================================

/// Result summary returned by [`clean_comic_scan_rgb`] / [`clean_comic_scan_luma`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanCleanReport {
    /// True if any pixel was modified.
    pub modified: bool,
    /// True if a monochrome or uniformly tinted (e.g. yellowed/sepia paper) B&W scan was detected
    /// and neutralized to pure grayscale RGB (`R == G == B`).
    pub neutralized_monochrome: bool,
    /// Detected black anchor mapped to `0` (0 means no black lift was needed).
    pub black_point: u8,
    /// Detected white anchor mapped to `255` (255 means no white lift was needed).
    pub white_point: u8,
    /// True if uneven scanner/gutter paper illumination was flattened.
    pub flattened_background: bool,
}

impl Default for ScanCleanReport {
    fn default() -> Self {
        Self {
            modified: false,
            neutralized_monochrome: false,
            black_point: 0,
            white_point: 255,
            flattened_background: false,
        }
    }
}

#[inline]
fn rgb_luma(r: u8, g: u8, b: u8) -> u8 {
    ((77u32 * r as u32 + 150 * g as u32 + 29 * b as u32 + 128) >> 8) as u8
}

/// Blended tone driver for color pixels: BT.601 luma for neutral pixels (`chroma <= 20`),
/// smoothly transitioning to HSV Value `max(r, g, b)` for saturated pixels (`chroma >= 45`).
#[inline]
fn color_tone_value(luma: u8, max_c: u8, chroma: u8) -> u8 {
    if chroma <= 20 {
        luma
    } else if chroma >= 45 {
        max_c
    } else {
        let w = (chroma - 20) as u32;
        let l = luma as u32;
        let m = max_c as u32;
        let num = l * (25 - w) + m * w + 12;
        // Exact integer division by 25 for all `num` in 0..=6400 (exact up to 1,092,266).
        ((num * 5243) >> 17) as u8
    }
}

fn histogram_percentile(hist: &[u64; 256], total: u64, num: u64, den: u64) -> u8 {
    if total == 0 {
        return 0;
    }
    let target = total.saturating_mul(num).div_ceil(den).max(1);
    let mut acc = 0u64;
    for (val, &count) in hist.iter().enumerate() {
        acc += count;
        if acc >= target {
            return val as u8;
        }
    }
    255
}

fn smooth_histogram(hist: &[u64; 256]) -> [u64; 256] {
    let mut smooth = [0u64; 256];
    smooth[0] = (3 * hist[0] + hist[1]) / 4;
    for (slot, w) in smooth[1..255].iter_mut().zip(hist.windows(3)) {
        *slot = (w[0] + 2 * w[1] + w[2]) / 4;
    }
    smooth[255] = (hist[254] + 3 * hist[255]) / 4;
    smooth
}

fn find_peak(
    hist: &[u64; 256],
    smooth: &[u64; 256],
    lo: usize,
    hi: usize,
    prefer_high: bool,
) -> usize {
    let mut best = lo;
    let mut best_val = smooth[lo];
    for (i, &val) in smooth.iter().enumerate().take(hi + 1).skip(lo + 1) {
        let better = if prefer_high {
            val >= best_val
        } else {
            val > best_val
        };
        if better {
            best = i;
            best_val = val;
        }
    }
    // Refine within ±1 to the raw-histogram mode so comb histograms never land on an empty bin.
    let r_lo = best.saturating_sub(1).max(lo);
    let r_hi = (best + 1).min(hi);
    let mut mode = r_lo;
    let mut mode_val = hist[r_lo];
    for (i, &val) in hist.iter().enumerate().take(r_hi + 1).skip(r_lo + 1) {
        let better = if prefer_high {
            val >= mode_val
        } else {
            val > mode_val
        };
        if better {
            mode = i;
            mode_val = val;
        }
    }
    mode
}

fn find_ink_floor_peak(
    hist: &[u64; 256],
    smooth: &[u64; 256],
    total: u64,
    bounds: (usize, usize),
    min_mass_permille: u64,
    max_below_permille: u64,
) -> Option<u8> {
    let (lo, hi) = bounds;
    let below_limit = total.saturating_mul(max_below_permille);
    let mut prefix: u64 = hist[..lo.saturating_sub(8)].iter().sum();
    let mut floor_hi: Option<usize> = None;
    for i in lo..=hi {
        if prefix.saturating_mul(1000) < below_limit {
            floor_hi = Some(i);
        } else {
            break;
        }
        prefix += hist[i.saturating_sub(8)];
    }
    let search_hi = floor_hi?;
    let mut dk_peak = find_peak(hist, smooth, lo, search_hi, false);
    let mut dk_lo = dk_peak.saturating_sub(4);
    let mut dk_hi = (dk_peak + 4).min(255);
    let mut dk_mass: u64 = hist[dk_lo..=dk_hi].iter().sum();

    // Also detect massive washed-out solid black backdrops (e.g. title pages where 15–40% of the
    // page sits at CMYK-lifted luma 32, even if dark textured borders contribute ~4–8% darker
    // pixels below the peak while true black 0..=6 remains scarce).
    let true_black: u64 = hist[0..=6].iter().sum();
    if search_hi < hi && true_black.saturating_mul(1000) < total.saturating_mul(35) {
        let full_peak = find_peak(hist, smooth, lo, hi, false);
        let full_lo = full_peak.saturating_sub(4);
        let full_hi = (full_peak + 4).min(255);
        let full_mass: u64 = hist[full_lo..=full_hi].iter().sum();
        let full_below: u64 = hist[..full_peak.saturating_sub(8)].iter().sum();
        if full_mass.saturating_mul(100) >= total.saturating_mul(10)
            && full_below.saturating_mul(4) < full_mass
            && full_mass > dk_mass.saturating_mul(2)
        {
            dk_peak = full_peak;
            dk_lo = full_lo;
            dk_hi = full_hi;
            dk_mass = full_mass;
        }
    }
    let _ = (dk_lo, dk_hi);
    if dk_mass.saturating_mul(1000) < total.saturating_mul(min_mass_permille) {
        return None;
    }
    let max_k = (dk_peak + 6).min(hi);
    let thresh = (hist[dk_peak] / 6).max(1);
    let mut bp = dk_peak;
    for (k, &count) in hist.iter().enumerate().take(max_k + 1).skip(dk_peak + 1) {
        if count >= thresh {
            bp = k;
        } else {
            break;
        }
    }
    Some(bp.min(hi) as u8)
}

fn enforce_level_span(black_point: u8, white_point: u8) -> (u8, u8) {
    if white_point >= black_point.saturating_add(115) {
        (black_point, white_point)
    } else if black_point > 0 && 255u8.saturating_sub(black_point) >= 120 {
        (black_point, 255)
    } else {
        (0, 255)
    }
}

fn build_levels_lut(black_point: u8, white_point: u8) -> [u8; 256] {
    let mut lut = [0u8; 256];
    if black_point >= white_point {
        for (i, slot) in lut.iter_mut().enumerate() {
            *slot = i as u8;
        }
        return lut;
    }
    let bp = black_point as u32;
    let wp = white_point as u32;
    let span = wp - bp;
    for (v, slot) in lut.iter_mut().enumerate() {
        let vu = v as u32;
        *slot = if vu <= bp {
            0
        } else if vu >= wp {
            255
        } else {
            (((vu - bp) * 255 + span / 2) / span) as u8
        };
    }
    lut
}

fn compute_luma_hists(luma: &[u8], w: usize, h: usize) -> ([u64; 256], [u64; 256], u64) {
    let bx = (w / 25).max(1);
    let by = (h / 25).max(1);
    let left_end = bx.min(w);
    let right_start = w.saturating_sub(bx).max(left_end);
    let mut hist0 = [0u32; 256];
    let mut hist1 = [0u32; 256];
    let mut hist2 = [0u32; 256];
    let mut hist3 = [0u32; 256];
    let mut border_hist32 = [0u32; 256];
    let mut border_total = 0u64;

    for y in 0..h {
        let row_is_border = y < by || y >= h.saturating_sub(by);
        let row = &luma[y * w..(y + 1) * w];
        if row_is_border {
            for &v in row {
                hist0[v as usize] += 1;
                border_hist32[v as usize] += 1;
            }
            border_total += w as u64;
        } else {
            let left = &row[..left_end];
            let center = &row[left_end..right_start];
            let right = &row[right_start..];
            for &v in left {
                hist0[v as usize] += 1;
                border_hist32[v as usize] += 1;
            }
            let (quads, tail) = center.as_chunks::<4>();
            for &[v0, v1, v2, v3] in quads {
                hist0[v0 as usize] += 1;
                hist1[v1 as usize] += 1;
                hist2[v2 as usize] += 1;
                hist3[v3 as usize] += 1;
            }
            for &v in tail {
                hist0[v as usize] += 1;
            }
            for &v in right {
                hist0[v as usize] += 1;
                border_hist32[v as usize] += 1;
            }
            border_total += (left.len() + right.len()) as u64;
        }
    }

    let mut hist = [0u64; 256];
    let mut border_hist = [0u64; 256];
    for i in 0..256 {
        hist[i] =
            u64::from(hist0[i]) + u64::from(hist1[i]) + u64::from(hist2[i]) + u64::from(hist3[i]);
        border_hist[i] = u64::from(border_hist32[i]);
    }
    (hist, border_hist, border_total)
}

struct ScanColorStats {
    hist: [u64; 256],
    tone_hist: [u64; 256],
    border_hist: [u64; 256],
    total: u64,
    border_total: u64,
    border_neutral_count: u64,
    border_neutral_chroma: f32,
    dark_chroma: f32,
    paper_chroma: f32,
    is_monochrome_scan: bool,
}

fn classify_scan_color(rgb: &RgbImage) -> ScanColorStats {
    let w = rgb.width() as usize;
    let h = rgb.height() as usize;
    let total = (w as u64) * (h as u64);
    let bx = (w / 25).max(1);
    let by = (h / 25).max(1);
    let left_end = bx.min(w);
    let right_start = w.saturating_sub(bx).max(left_end);
    let y_interior_end = h.saturating_sub(by);

    let mut hist0 = [0u64; 256];
    let mut hist1 = [0u64; 256];
    let mut hist2 = [0u64; 256];
    let mut hist3 = [0u64; 256];
    // Delta from `hist` -> `tone_hist` only for saturated pixels (`chroma > 20`), halving L1
    // histogram traffic on neutral/pastel pixels where `color_tone_value == luma`.
    let mut tone_delta = [0i64; 256];
    let mut border_hist = [0u64; 256];
    let mut border_total = 0u64;
    let mut border_neutral_count = 0u64;
    let mut border_neutral_sum = [0u64; 3];
    let mut dark_sum = [0u64; 3];
    let mut dark_count = 0u64;
    let mut light_sum = [0u64; 3];
    let mut light_count = 0u64;
    let mut chroma_ge_20 = 0u64;

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn accum_border_slice(
        slice: &[[u8; 3]],
        hist0: &mut [u64; 256],
        tone_delta: &mut [i64; 256],
        border_hist: &mut [u64; 256],
        border_total: &mut u64,
        border_neutral_count: &mut u64,
        border_neutral_sum: &mut [u64; 3],
        dark_sum: &mut [u64; 3],
        dark_count: &mut u64,
        light_sum: &mut [u64; 3],
        light_count: &mut u64,
        chroma_ge_20: &mut u64,
    ) {
        for &[r, g, b] in slice {
            let luma = rgb_luma(r, g, b);
            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            let chroma = max_c - min_c;

            hist0[luma as usize] += 1;
            *chroma_ge_20 += u64::from(chroma >= 20);

            if luma <= 76 {
                // `tone_hist` is only read in `0..=68` (ink floor search `14..=64`), and
                // `color_tone_value >= luma` always, so bright pixels (`luma > 76`) never touch
                // `tone_hist[0..=76]`.
                if chroma > 20 {
                    let tone = color_tone_value(luma, max_c, chroma);
                    tone_delta[tone as usize] += 1;
                    tone_delta[luma as usize] -= 1;
                }
                dark_sum[0] += r as u64;
                dark_sum[1] += g as u64;
                dark_sum[2] += b as u64;
                *dark_count += 1;
            } else if luma >= 180 {
                light_sum[0] += r as u64;
                light_sum[1] += g as u64;
                light_sum[2] += b as u64;
                *light_count += 1;
            }

            border_hist[luma as usize] += 1;
            if chroma <= 24 {
                *border_neutral_count += 1;
                border_neutral_sum[0] += r as u64;
                border_neutral_sum[1] += g as u64;
                border_neutral_sum[2] += b as u64;
            }
        }
        *border_total += slice.len() as u64;
    }

    let raw = rgb.as_raw();
    let row_stride = w * 3;

    for y in 0..h {
        let row = &raw[y * row_stride..(y + 1) * row_stride];
        let row_px = row.as_chunks::<3>().0;
        if y < by || y >= y_interior_end {
            accum_border_slice(
                row_px,
                &mut hist0,
                &mut tone_delta,
                &mut border_hist,
                &mut border_total,
                &mut border_neutral_count,
                &mut border_neutral_sum,
                &mut dark_sum,
                &mut dark_count,
                &mut light_sum,
                &mut light_count,
                &mut chroma_ge_20,
            );
        } else {
            let left = &row_px[..left_end];
            let center = &row_px[left_end..right_start];
            let right = &row_px[right_start..];

            accum_border_slice(
                left,
                &mut hist0,
                &mut tone_delta,
                &mut border_hist,
                &mut border_total,
                &mut border_neutral_count,
                &mut border_neutral_sum,
                &mut dark_sum,
                &mut dark_count,
                &mut light_sum,
                &mut light_count,
                &mut chroma_ge_20,
            );

            let (quads, tail) = center.as_chunks::<4>();
            for &[[r0, g0, b0], [r1, g1, b1], [r2, g2, b2], [r3, g3, b3]] in quads {
                let l0 = rgb_luma(r0, g0, b0);
                let max0 = r0.max(g0).max(b0);
                let c0 = max0 - r0.min(g0).min(b0);
                hist0[l0 as usize] += 1;
                chroma_ge_20 += u64::from(c0 >= 20);
                if l0 <= 76 {
                    if c0 > 20 {
                        let t0 = color_tone_value(l0, max0, c0);
                        tone_delta[t0 as usize] += 1;
                        tone_delta[l0 as usize] -= 1;
                    }
                    dark_sum[0] += r0 as u64;
                    dark_sum[1] += g0 as u64;
                    dark_sum[2] += b0 as u64;
                    dark_count += 1;
                } else if l0 >= 180 {
                    light_sum[0] += r0 as u64;
                    light_sum[1] += g0 as u64;
                    light_sum[2] += b0 as u64;
                    light_count += 1;
                }

                let l1 = rgb_luma(r1, g1, b1);
                let max1 = r1.max(g1).max(b1);
                let c1 = max1 - r1.min(g1).min(b1);
                hist1[l1 as usize] += 1;
                chroma_ge_20 += u64::from(c1 >= 20);
                if l1 <= 76 {
                    if c1 > 20 {
                        let t1 = color_tone_value(l1, max1, c1);
                        tone_delta[t1 as usize] += 1;
                        tone_delta[l1 as usize] -= 1;
                    }
                    dark_sum[0] += r1 as u64;
                    dark_sum[1] += g1 as u64;
                    dark_sum[2] += b1 as u64;
                    dark_count += 1;
                } else if l1 >= 180 {
                    light_sum[0] += r1 as u64;
                    light_sum[1] += g1 as u64;
                    light_sum[2] += b1 as u64;
                    light_count += 1;
                }

                let l2 = rgb_luma(r2, g2, b2);
                let max2 = r2.max(g2).max(b2);
                let c2 = max2 - r2.min(g2).min(b2);
                hist2[l2 as usize] += 1;
                chroma_ge_20 += u64::from(c2 >= 20);
                if l2 <= 76 {
                    if c2 > 20 {
                        let t2 = color_tone_value(l2, max2, c2);
                        tone_delta[t2 as usize] += 1;
                        tone_delta[l2 as usize] -= 1;
                    }
                    dark_sum[0] += r2 as u64;
                    dark_sum[1] += g2 as u64;
                    dark_sum[2] += b2 as u64;
                    dark_count += 1;
                } else if l2 >= 180 {
                    light_sum[0] += r2 as u64;
                    light_sum[1] += g2 as u64;
                    light_sum[2] += b2 as u64;
                    light_count += 1;
                }

                let l3 = rgb_luma(r3, g3, b3);
                let max3 = r3.max(g3).max(b3);
                let c3 = max3 - r3.min(g3).min(b3);
                hist3[l3 as usize] += 1;
                chroma_ge_20 += u64::from(c3 >= 20);
                if l3 <= 76 {
                    if c3 > 20 {
                        let t3 = color_tone_value(l3, max3, c3);
                        tone_delta[t3 as usize] += 1;
                        tone_delta[l3 as usize] -= 1;
                    }
                    dark_sum[0] += r3 as u64;
                    dark_sum[1] += g3 as u64;
                    dark_sum[2] += b3 as u64;
                    dark_count += 1;
                } else if l3 >= 180 {
                    light_sum[0] += r3 as u64;
                    light_sum[1] += g3 as u64;
                    light_sum[2] += b3 as u64;
                    light_count += 1;
                }
            }
            for &[r, g, b] in tail {
                let luma = rgb_luma(r, g, b);
                let max_c = r.max(g).max(b);
                let chroma = max_c - r.min(g).min(b);
                hist0[luma as usize] += 1;
                chroma_ge_20 += u64::from(chroma >= 20);
                if luma <= 76 {
                    if chroma > 20 {
                        let tone = color_tone_value(luma, max_c, chroma);
                        tone_delta[tone as usize] += 1;
                        tone_delta[luma as usize] -= 1;
                    }
                    dark_sum[0] += r as u64;
                    dark_sum[1] += g as u64;
                    dark_sum[2] += b as u64;
                    dark_count += 1;
                } else if luma >= 180 {
                    light_sum[0] += r as u64;
                    light_sum[1] += g as u64;
                    light_sum[2] += b as u64;
                    light_count += 1;
                }
            }

            accum_border_slice(
                right,
                &mut hist0,
                &mut tone_delta,
                &mut border_hist,
                &mut border_total,
                &mut border_neutral_count,
                &mut border_neutral_sum,
                &mut dark_sum,
                &mut dark_count,
                &mut light_sum,
                &mut light_count,
                &mut chroma_ge_20,
            );
        }
    }

    let mut hist = [0u64; 256];
    let mut tone_hist = [0u64; 256];
    for i in 0..256 {
        let h = hist0[i] + hist1[i] + hist2[i] + hist3[i];
        hist[i] = h;
        tone_hist[i] = (h as i64 + tone_delta[i]) as u64;
    }

    let dark_rgb = if dark_count > 0 {
        let inv = 1.0 / (dark_count as f32);
        [
            dark_sum[0] as f32 * inv,
            dark_sum[1] as f32 * inv,
            dark_sum[2] as f32 * inv,
        ]
    } else {
        [0.0, 0.0, 0.0]
    };
    let light_rgb = if light_count > 0 {
        let inv = 1.0 / (light_count as f32);
        [
            light_sum[0] as f32 * inv,
            light_sum[1] as f32 * inv,
            light_sum[2] as f32 * inv,
        ]
    } else {
        [255.0, 255.0, 255.0]
    };
    let border_neutral_chroma = if border_neutral_count > 0 {
        let inv = 1.0 / (border_neutral_count as f32);
        let br = border_neutral_sum[0] as f32 * inv;
        let bg = border_neutral_sum[1] as f32 * inv;
        let bb = border_neutral_sum[2] as f32 * inv;
        br.max(bg).max(bb) - br.min(bg).min(bb)
    } else {
        255.0
    };

    let dark_chroma = dark_rgb[0].max(dark_rgb[1]).max(dark_rgb[2])
        - dark_rgb[0].min(dark_rgb[1]).min(dark_rgb[2]);
    let paper_chroma = light_rgb[0].max(light_rgb[1]).max(light_rgb[2])
        - light_rgb[0].min(light_rgb[1]).min(light_rgb[2]);

    // Pass 2: linear ink-to-paper residual chroma test along dark_rgb -> light_rgb.
    // Uniformly yellowed/sepia B&W scans lie along that line; even tiny color accents deviate.
    // Since `eff_chroma <= raw_chroma`, if `chroma_ge_20 * 10_000 <= strong_limit`, neither
    // `mild_limit` nor `strong_limit` can ever be exceeded and Pass 2 is skipped completely.
    let mild_limit = total.saturating_mul(15); // 0.15% (scaled by 10_000)
    let strong_limit = total.saturating_mul(2); // 0.02% (scaled by 10_000)
    let mut is_monochrome_scan = paper_chroma <= 52.0 && dark_chroma <= 30.0;
    if is_monochrome_scan && chroma_ge_20.saturating_mul(10_000) > strong_limit {
        let [dr, dg, db] = dark_rgb;
        let [lr, lg, lb] = light_rgb;
        let yd = 0.299 * dr + 0.587 * dg + 0.114 * db;
        let yl = 0.299 * lr + 0.587 * lg + 0.114 * lb;
        let span = yl - yd;
        let inv_span = if span >= 16.0 { 1.0 / span } else { 0.0 };
        let vr = lr - dr;
        let vg = lg - dg;
        let vb = lb - db;

        let mut mild_count = 0u64;
        let mut strong_count = 0u64;

        for &[r, g, b] in raw.as_chunks::<3>().0 {
            let raw_chroma = (r.max(g).max(b) - r.min(g).min(b)) as f32;
            if raw_chroma < 20.0 {
                continue;
            }
            let eff_chroma = if inv_span > 0.0 {
                let rf = r as f32;
                let gf = g as f32;
                let bf = b as f32;
                let y = 0.299 * rf + 0.587 * gf + 0.114 * bf;
                let t = ((y - yd) * inv_span).clamp(0.0, 1.0);
                let rr = rf - (dr + t * vr);
                let rg = gf - (dg + t * vg);
                let rb = bf - (db + t * vb);
                let res_chroma = rr.max(rg).max(rb) - rr.min(rg).min(rb);
                raw_chroma.min(res_chroma)
            } else {
                raw_chroma
            };
            if eff_chroma >= 20.0 {
                mild_count += 1;
                if mild_count.saturating_mul(10_000) > mild_limit {
                    is_monochrome_scan = false;
                    break;
                }
                if eff_chroma >= 38.0 {
                    strong_count += 1;
                    if strong_count.saturating_mul(10_000) > strong_limit {
                        is_monochrome_scan = false;
                        break;
                    }
                }
            }
        }
    }

    ScanColorStats {
        hist,
        tone_hist,
        border_hist,
        total,
        border_total,
        border_neutral_count,
        border_neutral_chroma,
        dark_chroma,
        paper_chroma,
        is_monochrome_scan,
    }
}

fn detect_scan_levels(
    hist: &[u64; 256],
    total: u64,
    border_hist: &[u64; 256],
    border_total: u64,
) -> (u8, u8) {
    if total == 0 {
        return (0, 255);
    }

    let p01 = histogram_percentile(hist, total, 1, 100);
    let p99 = histogram_percentile(hist, total, 99, 100);
    if p99.saturating_sub(p01) < 24 {
        return (0, 255);
    }

    let p02 = histogram_percentile(hist, total, 2, 100);
    let p50 = histogram_percentile(hist, total, 50, 100);
    let p95 = histogram_percentile(hist, total, 95, 100);
    let p98 = histogram_percentile(hist, total, 98, 100);

    let smooth = smooth_histogram(hist);

    // --- Black point detection ---
    let already_black: u64 = hist[0..=6].iter().sum();
    let black_dust: u64 = hist[1..=8].iter().sum();

    let black_point: u8 =
        if let Some(bp) = find_ink_floor_peak(hist, &smooth, total, (10, 68), 15, 30) {
            // Rule B1: Washed-out CMYK / scan ink peak (e.g. luma 54 or 32)
            bp
        } else if already_black.saturating_mul(1000) < total.saturating_mul(5)
            && (8..=62).contains(&p01)
            && p02 <= 70
            && p98 >= 190
        {
            // Rule B2: Soft / faded scan without a sharp ink spike
            if p02.saturating_sub(p01) <= 12 {
                p02.min(64)
            } else {
                p01.min(56)
            }
        } else if hist[0].saturating_mul(4) < black_dust && (1..=8).contains(&p01) && p98 >= 200 {
            // Rule B3: Minor black-floor dust (1..=8)
            p01.min(6)
        } else {
            0
        };

    // --- White point detection ---
    let already_white: u64 = hist[250..=255].iter().sum();
    let near_white: u64 = hist[250..254].iter().sum();
    let lt_peak = find_peak(hist, &smooth, 192, 255, true);
    let lt_lo = lt_peak.saturating_sub(5);
    let lt_hi = (lt_peak + 5).min(255);
    let lt_mass: u64 = hist[lt_lo..=lt_hi].iter().sum();
    let border_p50 = if border_total > 0 {
        histogram_percentile(border_hist, border_total, 50, 100)
    } else {
        0
    };

    let white_point: u8 =
        if already_white.saturating_mul(100) >= total.saturating_mul(8) && lt_peak >= 250 {
            // Rule W1: Already pure white paper (exact no-op on pristine pages)
            if black_point == 0 && near_white.saturating_mul(100) < total.saturating_mul(3) {
                255
            } else {
                250
            }
        } else if (192..=249).contains(&lt_peak)
            && already_white.saturating_mul(100) < total.saturating_mul(8)
            && lt_mass.saturating_mul(100) >= total.saturating_mul(5)
        {
            // Rule W2: Off-white / gray / yellowed paper peak
            let min_k = lt_peak.saturating_sub(7).max(188);
            let thresh = (hist[lt_peak] / 6).max(1);
            let mut wp = lt_peak;
            for k in (min_k..lt_peak).rev() {
                if hist[k] >= thresh {
                    wp = k;
                } else {
                    break;
                }
            }
            wp.max(188) as u8
        } else if already_white.saturating_mul(100) < total.saturating_mul(5)
            && border_total > 0
            && (195..=248).contains(&border_p50)
            && (198..=249).contains(&p95)
        {
            // Rule W3: Off-white border / uneven scan
            border_p50.min(p95).clamp(192, 248)
        } else if already_white.saturating_mul(100) < total.saturating_mul(5)
            && p50 >= 100
            && (202..=248).contains(&p95)
            && (208..=249).contains(&p98)
        {
            // Rule W4: General faded high-key scan (protects dark/night scenes)
            p95.clamp(196, 248)
        } else {
            255
        };

    enforce_level_span(black_point, white_point)
}

fn detect_color_interior_levels(stats: &ScanColorStats) -> (u8, u8) {
    let total = stats.total;
    if total == 0 {
        return (0, 255);
    }

    // Conservative black point: ONLY Rule B1 with stricter thresholds and neutral dark ink.
    let black_point = if stats.dark_chroma <= 22.0 {
        let smooth_tone = smooth_histogram(&stats.tone_hist);
        find_ink_floor_peak(&stats.tone_hist, &smooth_tone, total, (14, 64), 20, 8).unwrap_or(0)
    } else {
        0
    };

    // Conservative white point: ONLY when outer border is clearly neutral off-white paper.
    let already_white: u64 = stats.hist[250..=255].iter().sum();
    let border_already_white: u64 = stats.border_hist[250..=255].iter().sum();
    let border_p10 = if stats.border_total > 0 {
        histogram_percentile(&stats.border_hist, stats.border_total, 10, 100)
    } else {
        0
    };
    let border_p50 = if stats.border_total > 0 {
        histogram_percentile(&stats.border_hist, stats.border_total, 50, 100) as usize
    } else {
        0
    };
    let border_p90 = if stats.border_total > 0 {
        histogram_percentile(&stats.border_hist, stats.border_total, 90, 100)
    } else {
        0
    };
    let uniform_off_white_border = stats.border_total > 0
        && border_already_white.saturating_mul(100) < stats.border_total.saturating_mul(5)
        && stats.border_neutral_count.saturating_mul(100) >= stats.border_total.saturating_mul(80)
        && stats.border_neutral_chroma <= 18.0
        && border_p10 >= 220
        && (225..=248).contains(&border_p50)
        && border_p90 <= 249
        && border_p90.saturating_sub(border_p10) <= 10;
    let white_point = if (already_white.saturating_mul(100) < total.saturating_mul(5)
        && stats.border_total > 0
        && stats.border_neutral_count.saturating_mul(100) >= stats.border_total.saturating_mul(65)
        && stats.border_neutral_chroma <= 24.0)
        || uniform_off_white_border
    {
        if (205..=248).contains(&border_p50) {
            let min_k = border_p50.saturating_sub(4).max(205);
            let thresh = (stats.border_hist[border_p50] / 6).max(1);
            let mut wp = border_p50;
            for k in (min_k..border_p50).rev() {
                if stats.border_hist[k] >= thresh {
                    wp = k;
                } else {
                    break;
                }
            }
            wp as u8
        } else {
            255
        }
    } else {
        255
    };

    enforce_level_span(black_point, white_point)
}

fn flatten_uneven_paper_luma(
    luma: &mut [u8],
    w: usize,
    h: usize,
    hist: &[u64; 256],
    total: u64,
) -> bool {
    const GRID_X: usize = 12;
    const GRID_Y: usize = 16;
    const GRID_N: usize = GRID_X * GRID_Y;

    if w < 128 || h < 128 || total == 0 || w.checked_mul(h) != Some(luma.len()) {
        return false;
    }

    // Digital white pages (>= 25% pure white) do not have scanner spine shadow; skipping
    // protects intentional gray art panels from being lifted.
    let already_white: u64 = hist[250..=255].iter().sum();
    if already_white.saturating_mul(4) >= total {
        return false;
    }

    let mut grid = [0.0f32; GRID_N];
    let mut is_paper = [false; GRID_N];
    let mut paper_vals = Vec::with_capacity(GRID_N);

    let mut x_bounds = [(0usize, 0usize); GRID_X];
    for (tx, slot) in x_bounds.iter_mut().enumerate() {
        *slot = ((tx * w) / GRID_X, ((tx + 1) * w) / GRID_X);
    }
    let mut band_hists = [[0u32; 256]; GRID_X];

    for ty in 0..GRID_Y {
        let y0 = (ty * h) / GRID_Y;
        let y1 = ((ty + 1) * h) / GRID_Y;
        let band_rows = y1 - y0;
        for th in &mut band_hists {
            th.fill(0);
        }
        // Single sequential sweep over this row-band populates all `GRID_X = 12` tile histograms.
        for y in y0..y1 {
            let row = &luma[y * w..(y + 1) * w];
            for (tx, &(x0, x1)) in x_bounds.iter().enumerate() {
                let th = &mut band_hists[tx];
                for &v in &row[x0..x1] {
                    th[v as usize] += 1;
                }
            }
        }
        for (tx, &(x0, x1)) in x_bounds.iter().enumerate() {
            let tile_count = (band_rows * (x1 - x0)) as u64;
            if tile_count == 0 {
                continue;
            }
            let p90_target = tile_count.saturating_mul(90).div_ceil(100).max(1);
            let mut acc = 0u64;
            let mut p90 = 255u8;
            for (val, &c) in band_hists[tx].iter().enumerate() {
                acc += c as u64;
                if acc >= p90_target {
                    p90 = val as u8;
                    break;
                }
            }
            if p90 >= 180 {
                let idx = ty * GRID_X + tx;
                is_paper[idx] = true;
                grid[idx] = p90 as f32;
                paper_vals.push(p90);
            }
        }
    }

    if paper_vals.len() * 2 < GRID_N {
        return false;
    }
    paper_vals.sort_unstable();
    let min_paper = paper_vals[0];
    let max_paper = paper_vals[paper_vals.len() - 1];
    if max_paper.saturating_sub(min_paper) < 18 {
        return false;
    }
    let target = paper_vals[((paper_vals.len() - 1) * 3) / 4] as f32;

    // Diffuse paper illumination from paper tiles into art tiles via 8-connected harmonic fill.
    let mut known = is_paper;
    for _ in 0..(GRID_X + GRID_Y) {
        let mut any_unknown = false;
        let mut next_grid = grid;
        let mut next_known = known;
        for ty in 0..GRID_Y {
            for tx in 0..GRID_X {
                let idx = ty * GRID_X + tx;
                if known[idx] {
                    continue;
                }
                let mut sum = 0.0f32;
                let mut wsum = 0.0f32;
                for dy in -1isize..=1 {
                    let ny = ty as isize + dy;
                    if !(0..GRID_Y as isize).contains(&ny) {
                        continue;
                    }
                    for dx in -1isize..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nx = tx as isize + dx;
                        if !(0..GRID_X as isize).contains(&nx) {
                            continue;
                        }
                        let nidx = (ny as usize) * GRID_X + (nx as usize);
                        if known[nidx] {
                            let wt = if dx == 0 || dy == 0 { 2.0 } else { 1.0 };
                            sum += grid[nidx] * wt;
                            wsum += wt;
                        }
                    }
                }
                if wsum > 0.0 {
                    next_grid[idx] = sum / wsum;
                    next_known[idx] = true;
                } else {
                    any_unknown = true;
                }
            }
        }
        grid = next_grid;
        known = next_known;
        if !any_unknown {
            break;
        }
    }
    for (g, &k) in grid.iter_mut().zip(known.iter()) {
        if !k {
            *g = target;
        }
    }

    // Harmonic relaxation inside non-paper (art) tiles while keeping paper tiles pinned.
    for _ in 0..4 {
        let mut next = grid;
        for ty in 0..GRID_Y {
            for tx in 0..GRID_X {
                let idx = ty * GRID_X + tx;
                if is_paper[idx] {
                    continue;
                }
                let mut sum = 0.0f32;
                let mut wsum = 0.0f32;
                for dy in -1isize..=1 {
                    let ny = (ty as isize + dy).clamp(0, (GRID_Y - 1) as isize) as usize;
                    for dx in -1isize..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nx = (tx as isize + dx).clamp(0, (GRID_X - 1) as isize) as usize;
                        let wt = if dx == 0 || dy == 0 { 2.0 } else { 1.0 };
                        sum += grid[ny * GRID_X + nx] * wt;
                        wsum += wt;
                    }
                }
                next[idx] = sum / wsum;
            }
        }
        grid = next;
    }

    // 3x3 Gaussian smooth across the illumination field to avoid tile boundaries.
    let mut smoothed = [0.0f32; GRID_N];
    for ty in 0..GRID_Y {
        let ym = ty.saturating_sub(1);
        let yp = (ty + 1).min(GRID_Y - 1);
        for tx in 0..GRID_X {
            let xm = tx.saturating_sub(1);
            let xp = (tx + 1).min(GRID_X - 1);
            let s = grid[ym * GRID_X + xm]
                + 2.0 * grid[ym * GRID_X + tx]
                + grid[ym * GRID_X + xp]
                + 2.0 * grid[ty * GRID_X + xm]
                + 4.0 * grid[ty * GRID_X + tx]
                + 2.0 * grid[ty * GRID_X + xp]
                + grid[yp * GRID_X + xm]
                + 2.0 * grid[yp * GRID_X + tx]
                + grid[yp * GRID_X + xp];
            smoothed[ty * GRID_X + tx] = s * (1.0 / 16.0);
        }
    }

    let min_bg = smoothed.iter().copied().fold(255.0f32, f32::min);
    if target - min_bg < 4.0 {
        return false;
    }

    // Smooth bright-pixel lift weight LUT: 0 at <= 110, smoothstep ramp to 1 at >= 175.
    let mut weight_lut = [0.0f32; 256];
    for (v, slot) in weight_lut.iter_mut().enumerate() {
        let t = ((v as f32 - 110.0) / 65.0).clamp(0.0, 1.0);
        *slot = t * t * (3.0 - 2.0 * t);
    }

    let x_interp: Vec<(usize, usize, f32)> = (0..w)
        .map(|x| {
            let fx = ((x as f32 + 0.5) * (GRID_X as f32) / (w as f32) - 0.5)
                .clamp(0.0, (GRID_X - 1) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(GRID_X - 1);
            (x0, x1, fx - x0 as f32)
        })
        .collect();

    let mut changed = false;
    let mut row_bg = [0.0f32; GRID_X];
    let mut row_bg_diff = [0.0f32; GRID_X];
    for y in 0..h {
        let fy =
            ((y as f32 + 0.5) * (GRID_Y as f32) / (h as f32) - 0.5).clamp(0.0, (GRID_Y - 1) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(GRID_Y - 1);
        let ty = fy - y0 as f32;
        for (col, slot) in row_bg.iter_mut().enumerate() {
            let g0 = smoothed[y0 * GRID_X + col];
            let g1 = smoothed[y1 * GRID_X + col];
            *slot = g0 + (g1 - g0) * ty;
        }
        for col in 0..GRID_X - 1 {
            row_bg_diff[col] = row_bg[col + 1] - row_bg[col];
        }
        row_bg_diff[GRID_X - 1] = 0.0;
        let row = &mut luma[y * w..(y + 1) * w];
        for (px, &(x0, _x1, tx)) in row.iter_mut().zip(x_interp.iter()) {
            let v = *px;
            if v <= 110 {
                continue;
            }
            let local_bg = row_bg[x0] + row_bg_diff[x0] * tx;
            if local_bg >= target {
                continue;
            }
            let scale = (target / local_bg.max(120.0)).min(1.40);
            let eff_scale = 1.0 + weight_lut[v as usize] * (scale - 1.0);
            let out = (((v as f32) * eff_scale).clamp(0.0, 255.0) + 0.5) as u8;
            if out != v {
                *px = out;
                changed = true;
            }
        }
    }

    changed
}

fn apply_levels_color_rgb(rgb: &mut RgbImage, black_point: u8, white_point: u8) -> bool {
    const INV_25: f32 = 1.0 / 25.0;
    const INV_6: f32 = 1.0 / 6.0;
    const INV_35: f32 = 1.0 / 35.0;

    if black_point >= white_point || (black_point == 0 && white_point == 255) {
        return false;
    }
    let bp = black_point as f32;
    let wp = white_point as f32;
    let inv_span = 255.0 / (wp - bp);
    let lifting_white = white_point < 255;

    // Precompute exact 256-entry neutral LUT for gray/paper/ink pixels (`r == g == b`)
    // reproducing the exact float math below bit-for-bit.
    let mut neutral_lut = [0u8; 256];
    for (v, slot) in neutral_lut.iter_mut().enumerate() {
        let vf = v as f32;
        let mapped = if vf <= bp {
            0.0
        } else if vf >= wp {
            255.0
        } else {
            (vf - bp) * inv_span
        };
        let mut nr = if vf <= 0.5 || mapped <= 0.0 {
            0.0
        } else {
            (vf * (mapped / vf)).clamp(0.0, 255.0)
        };
        if lifting_white && mapped > 220.0 {
            let hi_w = ((mapped - 220.0) * INV_35).clamp(0.0, 1.0);
            nr += (mapped - nr) * hi_w;
        }
        *slot = (nr.clamp(0.0, 255.0) + 0.5) as u8;
    }

    let mut changed = false;
    let raw: &mut [u8] = rgb.as_mut();
    for px in raw.as_chunks_mut::<3>().0 {
        let [r0, g0, b0] = *px;
        if r0 == g0 && g0 == b0 {
            let v1 = neutral_lut[r0 as usize];
            if v1 != r0 {
                px[0] = v1;
                px[1] = v1;
                px[2] = v1;
                changed = true;
            }
            continue;
        }
        let rf = r0 as f32;
        let gf = g0 as f32;
        let bf = b0 as f32;

        // Use the exact same BT.601 luma quantization as the histograms so neutral anchors
        // map cleanly to 0 / 255, while saturated pixels smoothly transition to HSV Value
        // max(r, g, b) so vivid red/blue accents are never crushed to black.
        let luma = rgb_luma(r0, g0, b0) as f32;
        let v_max = rf.max(gf).max(bf);
        let v_min = rf.min(gf).min(bf);
        let chroma = v_max - v_min;

        let sat_w = ((chroma - 20.0) * INV_25).clamp(0.0, 1.0);
        let driver = luma + sat_w * (v_max - luma);

        let mapped = if driver <= bp {
            0.0
        } else if driver >= wp {
            255.0
        } else {
            (driver - bp) * inv_span
        };

        let (mut nr, mut ng, mut nb) = if driver <= 0.5 || mapped <= 0.0 {
            (0.0, 0.0, 0.0)
        } else {
            let scale = mapped / driver;
            (
                (rf * scale).clamp(0.0, 255.0),
                (gf * scale).clamp(0.0, 255.0),
                (bf * scale).clamp(0.0, 255.0),
            )
        };

        // Smoothly pull neutral off-white paper highlights to pure white without desaturating
        // colored highlights.
        if lifting_white && chroma < 26.0 && mapped > 220.0 {
            let neutral_w = ((26.0 - chroma) * INV_6).clamp(0.0, 1.0);
            let hi_w = ((mapped - 220.0) * INV_35).clamp(0.0, 1.0);
            let wb = neutral_w * hi_w;
            nr += (mapped - nr) * wb;
            ng += (mapped - ng) * wb;
            nb += (mapped - nb) * wb;
        }

        let r1 = (nr.clamp(0.0, 255.0) + 0.5) as u8;
        let g1 = (ng.clamp(0.0, 255.0) + 0.5) as u8;
        let b1 = (nb.clamp(0.0, 255.0) + 0.5) as u8;
        if r1 != r0 || g1 != g0 || b1 != b0 {
            px[0] = r1;
            px[1] = g1;
            px[2] = b1;
            changed = true;
        }
    }
    changed
}

fn clean_comic_scan_rgb_core(
    rgb: &mut RgbImage,
    is_cover: bool,
    extract_luma: bool,
) -> (ScanCleanReport, Option<Vec<u8>>) {
    let (w, h) = rgb.dimensions();
    if w < 16 || h < 16 {
        return (ScanCleanReport::default(), None);
    }
    let Some(pixel_count) = (w as usize).checked_mul(h as usize) else {
        return (ScanCleanReport::default(), None);
    };
    if pixel_count.checked_mul(3) != Some(rgb.as_raw().len()) {
        return (ScanCleanReport::default(), None);
    }

    let stats = classify_scan_color(rgb);
    if is_cover && !stats.is_monochrome_scan {
        return (ScanCleanReport::default(), None);
    }

    // Guard solid / uniform pages before any flattening, leveling, or tint neutralization.
    let p01 = histogram_percentile(&stats.hist, stats.total, 1, 100);
    let p99 = histogram_percentile(&stats.hist, stats.total, 99, 100);
    if p99.saturating_sub(p01) < 24 {
        return (ScanCleanReport::default(), None);
    }

    if stats.is_monochrome_scan {
        let w_usize = w as usize;
        let h_usize = h as usize;

        // Check `already_white`, `detect_scan_levels`, and `needs_neutralize` BEFORE allocating
        // `luma` so pristine digital B&W pages do zero allocations and zero extra pixel passes.
        let already_white: u64 = stats.hist[250..=255].iter().sum();
        let can_flatten =
            w_usize >= 128 && h_usize >= 128 && already_white.saturating_mul(4) < stats.total;
        let needs_neutralize = stats.paper_chroma >= 6.0 || stats.dark_chroma >= 5.0;

        let precomputed_levels = if !can_flatten {
            let levels = detect_scan_levels(
                &stats.hist,
                stats.total,
                &stats.border_hist,
                stats.border_total,
            );
            let needs_levels = levels.0 > 0 || levels.1 < 255;
            if !needs_levels && !needs_neutralize {
                return (ScanCleanReport::default(), None);
            }
            Some(levels)
        } else {
            None
        };

        let mut luma: Vec<u8> = rgb
            .as_raw()
            .as_chunks::<3>()
            .0
            .iter()
            .map(|&[r, g, b]| rgb_luma(r, g, b))
            .collect();

        let (flattened, black_point, white_point) = if let Some((bp, wp)) = precomputed_levels {
            (false, bp, wp)
        } else {
            let flattened =
                flatten_uneven_paper_luma(&mut luma, w_usize, h_usize, &stats.hist, stats.total);
            let (bp, wp) = if flattened {
                let (new_hist, new_border_hist, new_border_total) =
                    compute_luma_hists(&luma, w_usize, h_usize);
                detect_scan_levels(&new_hist, stats.total, &new_border_hist, new_border_total)
            } else {
                detect_scan_levels(
                    &stats.hist,
                    stats.total,
                    &stats.border_hist,
                    stats.border_total,
                )
            };
            (flattened, bp, wp)
        };

        let needs_levels = black_point > 0 || white_point < 255;
        if !flattened && !needs_levels && !needs_neutralize {
            return (ScanCleanReport::default(), None);
        }

        let lut = if needs_levels {
            Some(build_levels_lut(black_point, white_point))
        } else {
            None
        };

        if extract_luma && !is_cover {
            let mut leveled = false;
            if let Some(table) = lut.as_ref() {
                for px in &mut luma {
                    let v = table[*px as usize];
                    if v != *px {
                        *px = v;
                        leveled = true;
                    }
                }
            }
            let changed = flattened || leveled || needs_neutralize;
            if !changed {
                return (ScanCleanReport::default(), None);
            }
            return (
                ScanCleanReport {
                    modified: true,
                    neutralized_monochrome: true,
                    black_point,
                    white_point,
                    flattened_background: flattened,
                },
                Some(luma),
            );
        }

        let mut changed = false;
        let raw: &mut [u8] = rgb.as_mut();
        for (px, &y) in raw.as_chunks_mut::<3>().0.iter_mut().zip(luma.iter()) {
            let v = lut.as_ref().map_or(y, |table| table[y as usize]);
            if px[0] != v || px[1] != v || px[2] != v {
                px[0] = v;
                px[1] = v;
                px[2] = v;
                changed = true;
            }
        }

        return (
            ScanCleanReport {
                modified: changed,
                neutralized_monochrome: changed,
                black_point,
                white_point,
                flattened_background: flattened,
            },
            None,
        );
    }

    // True-color interior path (`!is_monochrome_scan && !is_cover`).
    let (black_point, white_point) = detect_color_interior_levels(&stats);
    if black_point == 0 && white_point == 255 {
        return (ScanCleanReport::default(), None);
    }

    let modified = apply_levels_color_rgb(rgb, black_point, white_point);
    (
        ScanCleanReport {
            modified,
            neutralized_monochrome: false,
            black_point,
            white_point,
            flattened_background: false,
        },
        None,
    )
}

/// Clean an RGB comic or manga page by restoring washed-out CMYK/scan blacks, whitening
/// muddy/off-white/yellowed paper, and flattening uneven gutter illumination while strictly
/// preserving full-color covers, painted artwork, vivid color accents, screentones, and night scenes.
pub fn clean_comic_scan_rgb(rgb: &mut RgbImage, is_cover: bool) -> ScanCleanReport {
    clean_comic_scan_rgb_core(rgb, is_cover, false).0
}

/// Same scan cleanup as [`clean_comic_scan_rgb`], except when `!is_cover` and the page is
/// classified monochrome/neutralized, returns `Some(luma)` directly without writing `[v, v, v]`
/// back into `rgb` so downstream grayscale pipelines avoid a redundant RGB writeback + re-conversion.
#[allow(dead_code)]
pub fn clean_comic_scan_rgb_extract_luma(
    rgb: &mut RgbImage,
    is_cover: bool,
) -> (ScanCleanReport, Option<Vec<u8>>) {
    clean_comic_scan_rgb_core(rgb, is_cover, true)
}

/// Clean an 8-bit grayscale comic or manga page by flattening uneven scanner/gutter paper
/// illumination and restoring washed-out blacks or off-white paper while preserving screentones,
/// pristine pages, solid pages, and dark/night scenes.
#[cfg_attr(not(test), allow(dead_code))]
pub fn clean_comic_scan_luma(luma: &mut [u8], width: u32, height: u32) -> ScanCleanReport {
    if width < 16 || height < 16 {
        return ScanCleanReport::default();
    }
    let (w, h) = (width as usize, height as usize);
    let Some(pixel_count) = w.checked_mul(h) else {
        return ScanCleanReport::default();
    };
    if luma.len() != pixel_count {
        return ScanCleanReport::default();
    }

    let total = pixel_count as u64;
    let (hist, border_hist, border_total) = compute_luma_hists(luma, w, h);

    let p01 = histogram_percentile(&hist, total, 1, 100);
    let p99 = histogram_percentile(&hist, total, 99, 100);
    if p99.saturating_sub(p01) < 24 {
        return ScanCleanReport::default();
    }

    let flattened = flatten_uneven_paper_luma(luma, w, h, &hist, total);

    let (black_point, white_point, active_hist) = if flattened {
        let (new_hist, new_border_hist, new_border_total) = compute_luma_hists(luma, w, h);
        let (bp, wp) = detect_scan_levels(&new_hist, total, &new_border_hist, new_border_total);
        (bp, wp, new_hist)
    } else {
        let (bp, wp) = detect_scan_levels(&hist, total, &border_hist, border_total);
        (bp, wp, hist)
    };

    let mut leveled = false;
    if black_point > 0 || white_point < 255 {
        let lut = build_levels_lut(black_point, white_point);
        leveled = active_hist
            .iter()
            .enumerate()
            .any(|(v, &c)| c > 0 && lut[v] != v as u8);
        if leveled {
            for px in luma.iter_mut() {
                *px = lut[*px as usize];
            }
        }
    }

    ScanCleanReport {
        modified: flattened || leveled,
        neutralized_monochrome: false,
        black_point,
        white_point,
        flattened_background: flattened,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Luma;

    #[test]
    fn gamma_100_is_noop_and_curve_darkens_below_brightens_above() {
        let mut rgb = RgbImage::from_fn(4, 4, |x, y| {
            let v = match (x + y) % 3 {
                0 => 0,
                1 => 128,
                _ => 255,
            };
            Rgb([v, v, v])
        });
        let orig_rgb = rgb.clone();
        apply_gamma_rgb(&mut rgb, 100);
        assert_eq!(rgb, orig_rgb);

        let mut dark_rgb = orig_rgb.clone();
        apply_gamma_rgb(&mut dark_rgb, 80);
        assert_eq!(dark_rgb.get_pixel(0, 0).0, [0, 0, 0]);
        assert_eq!(dark_rgb.get_pixel(2, 0).0, [255, 255, 255]);
        assert!(dark_rgb.get_pixel(1, 0).0[0] < 128);

        let mut bright_rgb = orig_rgb;
        apply_gamma_rgb(&mut bright_rgb, 120);
        assert_eq!(bright_rgb.get_pixel(0, 0).0, [0, 0, 0]);
        assert_eq!(bright_rgb.get_pixel(2, 0).0, [255, 255, 255]);
        assert!(bright_rgb.get_pixel(1, 0).0[0] > 128);

        let mut gray = GrayImage::from_fn(3, 1, |x, _| {
            Luma([match x {
                0 => 0,
                1 => 128,
                _ => 255,
            }])
        });
        let orig_gray = gray.clone();
        apply_gamma_luma(&mut gray, 100);
        assert_eq!(gray, orig_gray);

        apply_gamma_luma(&mut gray, 75);
        assert_eq!(gray.get_pixel(0, 0).0[0], 0);
        assert!(gray.get_pixel(1, 0).0[0] < 128);
        assert_eq!(gray.get_pixel(2, 0).0[0], 255);

        // Extreme inputs clamp cleanly without NaN or division by zero
        let mut extreme = orig_gray;
        apply_gamma_luma(&mut extreme, 0);
        assert!(extreme.get_pixel(1, 0).0[0] < 128);
        apply_gamma_luma(&mut extreme, 999);
        assert!(extreme.get_pixel(1, 0).0[0] > 0);
    }

    #[test]
    fn sharpen_is_noop_for_disabled_tiny_and_flat_images() {
        let mut tiny = GrayImage::from_pixel(2, 2, Luma([100]));
        tiny.put_pixel(0, 0, Luma([20]));
        let tiny_orig = tiny.clone();
        sharpen_luma(&mut tiny, 1.0);
        assert_eq!(tiny, tiny_orig);

        let mut flat = RgbImage::from_pixel(16, 16, Rgb([140, 140, 140]));
        let flat_orig = flat.clone();
        sharpen_rgb(&mut flat, 1.0);
        assert_eq!(flat, flat_orig);

        // Subtle ±1 checkerboard screentone stays untouched thanks to edge threshold |diff| >= 2
        let mut tone = GrayImage::from_fn(12, 12, |x, y| {
            Luma([if (x + y).is_multiple_of(2) { 120 } else { 121 }])
        });
        let tone_orig = tone.clone();
        sharpen_luma(&mut tone, 1.0);
        assert_eq!(tone, tone_orig);

        // Disabled / tiny / NaN amount must be exact no-op
        let mut edge = GrayImage::from_fn(8, 8, |x, _| Luma([if x < 4 { 40 } else { 200 }]));
        let edge_orig = edge.clone();
        sharpen_luma(&mut edge, 0.0);
        sharpen_luma(&mut edge, 0.0005);
        sharpen_luma(&mut edge, f32::NAN);
        assert_eq!(edge, edge_orig);
    }

    #[test]
    fn sharpen_enhances_edge_contrast_for_rgb_and_luma() {
        // Vertical step edge: left half dark gray (60), right half light gray (180)
        let mut luma = GrayImage::from_fn(12, 12, |x, _| Luma([if x < 6 { 60 } else { 180 }]));
        sharpen_luma(&mut luma, 0.65);
        // Dark side of the edge (x=5) gets darker; light side (x=6) gets brighter
        assert!(luma.get_pixel(5, 6).0[0] < 60);
        assert!(luma.get_pixel(6, 6).0[0] > 180);
        // Interior away from the edge remains unchanged
        assert_eq!(luma.get_pixel(1, 6).0[0], 60);
        assert_eq!(luma.get_pixel(10, 6).0[0], 180);

        let mut rgb = RgbImage::from_fn(12, 12, |x, _| {
            if x < 6 {
                Rgb([50, 70, 90])
            } else {
                Rgb([190, 170, 150])
            }
        });
        sharpen_rgb(&mut rgb, 1.0);
        assert!(rgb.get_pixel(5, 6).0[0] < 50);
        assert!(rgb.get_pixel(6, 6).0[0] > 190);
        assert_eq!(rgb.get_pixel(1, 6).0, [50, 70, 90]);
        assert_eq!(rgb.get_pixel(10, 6).0, [190, 170, 150]);
    }

    #[test]
    fn scan_clean_cmyk_lifted_54_blacks_and_preserves_screentones() {
        let deltas: [i16; 7] = [0, 0, 0, -1, 1, -2, 2];
        let mut rgb = RgbImage::from_fn(128, 128, |x, y| {
            if y < 20 {
                let d = deltas[((x + y) as usize) % deltas.len()];
                Rgb([(50 + d) as u8, (55 + d) as u8, (55 + d) as u8])
            } else if y < 40 {
                Rgb([150, 150, 150])
            } else {
                Rgb([255, 255, 255])
            }
        });
        let mut luma: Vec<u8> = rgb
            .as_raw()
            .as_chunks::<3>()
            .0
            .iter()
            .map(|&[r, g, b]| rgb_luma(r, g, b))
            .collect();

        let report = clean_comic_scan_rgb(&mut rgb, false);
        assert!(report.modified);
        assert!(report.neutralized_monochrome);
        assert!(!report.flattened_background);
        assert!((52..=58).contains(&report.black_point));
        assert_eq!(report.white_point, 250);

        for x in 0..128 {
            assert_eq!(rgb.get_pixel(x, 10).0, [0, 0, 0]);
        }
        let tone = rgb.get_pixel(64, 30).0;
        assert_eq!(tone[0], tone[1]);
        assert_eq!(tone[1], tone[2]);
        assert!((110..=145).contains(&tone[0]));
        assert_eq!(rgb.get_pixel(64, 80).0, [255, 255, 255]);

        let luma_report = clean_comic_scan_luma(&mut luma, 128, 128);
        assert!(luma_report.modified);
        assert!(!luma_report.neutralized_monochrome);
        assert!(!luma_report.flattened_background);
        assert_eq!(luma_report.black_point, report.black_point);
        assert_eq!(luma_report.white_point, report.white_point);
        assert_eq!(luma[10 * 128 + 10], 0);
        assert!((110..=145).contains(&luma[30 * 128 + 64]));
        assert_eq!(luma[80 * 128 + 64], 255);
    }

    #[test]
    fn scan_clean_cmyk_lifted_32_charcoal_title_page_with_ringing() {
        // Mirrors Death-Note-01 p003: dominant charcoal backdrop at RGB(35, 30, 32) (luma = 32),
        // ~1.5% JPEG edge ringing down at 8 (pulling p01 well below 32), mid-gray art, and
        // small white title lettering.
        let deltas: [i16; 7] = [0, 0, 0, -1, 1, -2, 2];
        let mut rgb = RgbImage::from_fn(128, 128, |x, y| {
            if y < 102 {
                let d = deltas[((x + y) as usize) % deltas.len()];
                Rgb([(35 + d) as u8, (30 + d) as u8, (32 + d) as u8])
            } else if y < 104 {
                Rgb([8, 8, 8])
            } else if y < 120 {
                Rgb([140, 140, 140])
            } else {
                Rgb([252, 252, 252])
            }
        });

        let report = clean_comic_scan_rgb(&mut rgb, false);
        assert!(report.modified);
        assert!(report.neutralized_monochrome);
        assert!((32..=36).contains(&report.black_point));
        assert_eq!(report.white_point, 255);

        assert_eq!(rgb.get_pixel(64, 50).0, [0, 0, 0]);
        let mid = rgb.get_pixel(64, 112).0;
        assert_eq!(mid[0], mid[1]);
        assert_eq!(mid[1], mid[2]);
        assert!((110..=135).contains(&mid[0]));
        assert!(rgb.get_pixel(64, 124).0[0] >= 248);
    }

    #[test]
    fn scan_clean_off_white_gray_and_yellowed_paper() {
        // Muddy off-white gray paper at 228 (Death-Note-01 p087/p088 style).
        let mut gray_paper = RgbImage::from_fn(128, 128, |_, y| {
            if y < 20 {
                Rgb([0, 0, 0])
            } else if y < 32 {
                Rgb([128, 128, 128])
            } else {
                Rgb([228, 228, 228])
            }
        });
        let gray_report = clean_comic_scan_rgb(&mut gray_paper, false);
        assert!(gray_report.modified);
        assert_eq!(gray_report.black_point, 0);
        assert!((220..=228).contains(&gray_report.white_point));
        assert_eq!(gray_paper.get_pixel(64, 10).0, [0, 0, 0]);
        assert_eq!(gray_paper.get_pixel(64, 80).0, [255, 255, 255]);
        assert!((135..=152).contains(&gray_paper.get_pixel(64, 26).0[0]));

        // Aged / yellowed physical manga scan: RGB(238, 226, 200) paper + faded sepia-gray ink.
        let mut yellowed = RgbImage::from_fn(128, 128, |_, y| {
            if y < 20 {
                Rgb([42, 39, 34])
            } else if y < 32 {
                Rgb([140, 132, 117])
            } else {
                Rgb([238, 226, 200])
            }
        });
        let yellow_report = clean_comic_scan_rgb(&mut yellowed, false);
        assert!(yellow_report.modified);
        assert!(yellow_report.neutralized_monochrome);
        assert!((37..=42).contains(&yellow_report.black_point));
        assert!((220..=230).contains(&yellow_report.white_point));
        assert_eq!(yellowed.get_pixel(64, 10).0, [0, 0, 0]);
        assert_eq!(yellowed.get_pixel(64, 80).0, [255, 255, 255]);
        assert!(
            yellowed
                .as_raw()
                .as_chunks::<3>()
                .0
                .iter()
                .all(|&[r, g, b]| r == g && g == b)
        );
    }

    #[test]
    fn scan_clean_flattens_uneven_spine_shadow() {
        let (w, h) = (240u32, 256u32);
        let mut rgb = RgbImage::from_fn(w, h, |x, y| {
            let v = if y % 16 < 2 || x % 32 < 2 {
                30u8
            } else {
                (200 + (42 * x) / (w - 1)) as u8
            };
            Rgb([v, v, v])
        });
        let mut luma: Vec<u8> = rgb
            .as_raw()
            .as_chunks::<3>()
            .0
            .iter()
            .map(|&[r, _, _]| r)
            .collect();

        let report = clean_comic_scan_rgb(&mut rgb, false);
        assert!(report.modified);
        assert!(report.flattened_background);
        assert!((28..=34).contains(&report.black_point));
        assert!(report.white_point < 245);
        assert_eq!(rgb.get_pixel(0, 0).0, [0, 0, 0]);
        assert!(rgb.get_pixel(12, 8).0[0] >= 248);
        assert_eq!(rgb.get_pixel(120, 8).0, [255, 255, 255]);
        assert_eq!(rgb.get_pixel(228, 8).0, [255, 255, 255]);

        let luma_report = clean_comic_scan_luma(&mut luma, w, h);
        assert!(luma_report.modified);
        assert!(luma_report.flattened_background);
        assert!(!luma_report.neutralized_monochrome);
        assert_eq!(luma[0], 0);
        assert!(luma[8 * (w as usize) + 12] >= 248);
        assert_eq!(luma[8 * (w as usize) + 228], 255);
    }

    #[test]
    fn scan_clean_preserves_color_covers_and_full_bleed_color_interiors() {
        // Full-color cover with intentional beige parchment border RGB(201, 194, 183)
        // (Death-Note-07 p114 style) must be an exact bit-for-bit no-op.
        let mut cover = RgbImage::from_fn(128, 128, |x, y| {
            if !(12..116).contains(&x) || !(12..116).contains(&y) {
                Rgb([201, 194, 183])
            } else if x < 64 && y < 64 {
                Rgb([205, 50, 45])
            } else if x >= 64 && y < 64 {
                Rgb([40, 95, 190])
            } else if x < 64 {
                Rgb([220, 175, 55])
            } else {
                Rgb([35, 95, 55])
            }
        });
        let cover_orig = cover.clone();
        let cover_report = clean_comic_scan_rgb(&mut cover, true);
        assert_eq!(cover_report, ScanCleanReport::default());
        assert_eq!(cover, cover_orig);

        // Full-bleed color interior page with true black outlines and dark colored shadows.
        let mut interior = RgbImage::from_fn(128, 128, |x, y| {
            if x.is_multiple_of(32) || y.is_multiple_of(32) {
                Rgb([4, 4, 4])
            } else if y < 48 {
                Rgb([95, 165, 235])
            } else if y < 96 {
                Rgb([65, 145, 70])
            } else if x < 64 {
                Rgb([235, 190, 160])
            } else {
                Rgb([18, 28, 62])
            }
        });
        let interior_orig = interior.clone();
        let interior_report = clean_comic_scan_rgb(&mut interior, false);
        assert_eq!(interior_report, ScanCleanReport::default());
        assert_eq!(interior, interior_orig);
    }

    #[test]
    fn scan_clean_preserves_vivid_color_accents_on_bw_page() {
        // Off-white paper + CMYK-lifted washed-out blacks + vivid red SFX + small vivid blue accent.
        let mut page = RgbImage::from_fn(128, 128, |x, y| {
            if (20..46).contains(&y) && (12..116).contains(&x) {
                Rgb([52, 54, 54])
            } else if (54..66).contains(&y) && (28..96).contains(&x) {
                Rgb([220, 30, 30])
            } else if (72..82).contains(&y) && (52..68).contains(&x) {
                Rgb([20, 40, 220])
            } else {
                Rgb([234, 232, 226])
            }
        });

        let report = clean_comic_scan_rgb(&mut page, false);
        assert!(report.modified);
        assert!(!report.neutralized_monochrome);
        assert!(!report.flattened_background);
        assert!((50..=56).contains(&report.black_point));
        assert!((228..=234).contains(&report.white_point));

        // Paper cleans to pure white and washed-out ink snaps to pure black.
        assert_eq!(page.get_pixel(2, 2).0, [255, 255, 255]);
        assert_eq!(page.get_pixel(40, 30).0, [0, 0, 0]);

        // Vivid red SFX and vivid blue accent remain bright and richly saturated (never crushed).
        let [rr, rg, rb] = page.get_pixel(60, 60).0;
        assert!(rr >= 220 && rg <= 40 && rb <= 40 && rr.saturating_sub(rg) >= 180);
        let [br, bg, bb] = page.get_pixel(60, 76).0;
        assert!(bb >= 220 && br <= 35 && bg <= 55 && bb.saturating_sub(br) >= 180);
    }

    #[test]
    fn scan_clean_whitens_uniform_off_white_border_even_with_white_speech_bubbles() {
        // Color interior page with `#F6F7F1` off-white paper margin (Fixture 34b style)
        // plus a >10% pure-white speech bubble and vivid color artwork panels.
        let mut page = RgbImage::from_fn(128, 128, |x, y| {
            if !(14..114).contains(&x) || !(14..114).contains(&y) {
                Rgb([246, 247, 241])
            } else if (20..56).contains(&y) && (20..108).contains(&x) {
                Rgb([255, 255, 255]) // >15% pure white speech bubble
            } else if (62..106).contains(&y) && (20..62).contains(&x) {
                Rgb([60, 120, 185])
            } else if (62..106).contains(&y) && (66..108).contains(&x) {
                Rgb([190, 95, 85])
            } else {
                Rgb([246, 247, 241])
            }
        });

        let report = clean_comic_scan_rgb(&mut page, false);
        assert!(report.modified);
        assert!(!report.neutralized_monochrome);
        assert!((240..=248).contains(&report.white_point));
        assert_eq!(page.get_pixel(2, 2).0, [255, 255, 255]);
        assert_eq!(page.get_pixel(40, 35).0, [255, 255, 255]);
        let [br, _, bb] = page.get_pixel(40, 80).0;
        assert!(bb > br + 90);
    }

    #[test]
    fn scan_clean_protects_night_scenes_pristine_pages_and_edge_cases() {
        // Genuine dark/night scene (Death-Note-07 p140 style: 89% true black 0..=6, 11% moonlight).
        let mut night = RgbImage::from_fn(128, 128, |x, y| {
            let v = if y < 114 {
                ((x + y) % 7) as u8
            } else {
                (105 + ((x * 50) / 127)) as u8
            };
            Rgb([v, v, v])
        });
        let night_orig = night.clone();
        let night_report = clean_comic_scan_rgb(&mut night, false);
        assert_eq!(night_report, ScanCleanReport::default());
        assert_eq!(night, night_orig);

        // Already-clean B&W manga page (paper 254..=255, crisp black 0..=2, screentone 128).
        let mut pristine = RgbImage::from_fn(128, 128, |x, y| {
            let v = if y < 13 {
                0
            } else if y < 26 {
                1 + (x % 2) as u8
            } else if y < 45 {
                128
            } else {
                254 + (x % 2) as u8
            };
            Rgb([v, v, v])
        });
        let pristine_orig = pristine.clone();
        let pristine_report = clean_comic_scan_rgb(&mut pristine, false);
        assert_eq!(pristine_report, ScanCleanReport::default());
        assert_eq!(pristine, pristine_orig);

        // Solid / uniform pages and tiny / invalid inputs must safely no-op without panicking.
        for solid_rgb in [[0, 0, 0], [54, 54, 54], [238, 226, 200], [255, 255, 255]] {
            let mut solid = RgbImage::from_pixel(64, 64, Rgb(solid_rgb));
            let orig = solid.clone();
            assert_eq!(
                clean_comic_scan_rgb(&mut solid, false),
                ScanCleanReport::default()
            );
            assert_eq!(solid, orig);
        }

        let mut empty = RgbImage::new(0, 0);
        assert_eq!(
            clean_comic_scan_rgb(&mut empty, false),
            ScanCleanReport::default()
        );

        let mut tiny = RgbImage::from_pixel(15, 64, Rgb([50, 55, 55]));
        let tiny_orig = tiny.clone();
        assert_eq!(
            clean_comic_scan_rgb(&mut tiny, false),
            ScanCleanReport::default()
        );
        assert_eq!(tiny, tiny_orig);

        let mut bad_luma = vec![54u8; 10];
        assert_eq!(
            clean_comic_scan_luma(&mut bad_luma, 32, 32),
            ScanCleanReport::default()
        );
        assert_eq!(
            clean_comic_scan_luma(&mut bad_luma, u32::MAX, u32::MAX),
            ScanCleanReport::default()
        );
    }

    #[test]
    fn color_tone_value_fast_div25_is_exact_for_all_valid_numerators() {
        for num in 0u32..=6400 {
            assert_eq!(
                (num * 5243) >> 17,
                num / 25,
                "fast div25 mismatch at num={num}"
            );
        }
        // Exhaustively verify `color_tone_value` against exact `/ 25` for representative triples.
        for chroma in 21u8..45 {
            for luma in (0u8..=255).step_by(17) {
                for max_c in (luma..=255).step_by(19) {
                    let w = (chroma - 20) as u32;
                    let expected = ((luma as u32 * (25 - w) + max_c as u32 * w + 12) / 25) as u8;
                    assert_eq!(color_tone_value(luma, max_c, chroma), expected);
                }
            }
        }
    }

    #[test]
    fn pic_scale_resize_helpers_preserve_content_and_handle_edge_cases() {
        // Gradient + sharp block RGB & Gray resize, hitting 2-slot plan cache on repeated calls.
        let src_rgb = RgbImage::from_fn(240, 320, |x, y| {
            let r = ((x * 255) / 239) as u8;
            let g = ((y * 255) / 319) as u8;
            let b = if x >= 120 { 200 } else { 40 };
            Rgb([r, g, b])
        });
        let dst1 = resize_rgb_fast(&src_rgb, 120, 160, ResamplingFunction::CatmullRom);
        let dst2 = resize_rgb_fast(&src_rgb, 120, 160, ResamplingFunction::CatmullRom);
        assert_eq!(dst1.dimensions(), (120, 160));
        assert_eq!(dst1, dst2);
        // Switch filter & size (exercises 2-slot eviction + MRU swap)
        let dst3 = resize_rgb_fast(&src_rgb, 80, 100, ResamplingFunction::Lanczos3);
        assert_eq!(dst3.dimensions(), (80, 100));
        let dst4 = resize_rgb_fast(&src_rgb, 120, 160, ResamplingFunction::CatmullRom);
        assert_eq!(dst4, dst1);
        // Same-size noop & zero-dim graceful fallback
        assert_eq!(
            resize_rgb_fast(&src_rgb, 240, 320, ResamplingFunction::Bilinear),
            src_rgb
        );
        assert_eq!(
            resize_rgb_fast(&src_rgb, 0, 100, ResamplingFunction::Bilinear).dimensions(),
            (0, 100)
        );

        let src_gray = GrayImage::from_fn(240, 320, |x, y| Luma([(((x + y) * 255) / 558) as u8]));
        let g1 = resize_gray_fast(&src_gray, 120, 160, ResamplingFunction::Bilinear);
        let g2 = resize_gray_fast(&src_gray, 120, 160, ResamplingFunction::Bilinear);
        assert_eq!(g1.dimensions(), (120, 160));
        assert_eq!(g1, g2);
        assert!(g1.get_pixel(0, 0).0[0] < 10);
        assert!(g1.get_pixel(119, 159).0[0] > 245);
        assert_eq!(
            resize_gray_fast(&src_gray, 240, 320, ResamplingFunction::Bilinear),
            src_gray
        );
        assert_eq!(
            resize_gray_fast(&src_gray, 100, 0, ResamplingFunction::Bilinear).dimensions(),
            (100, 0)
        );
    }

    #[test]
    fn rainbow_eraser_gpu_matches_cpu_soa_radix4_on_1024x1024() {
        let (w, h) = (1024usize, 1024usize);
        let mut src = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                // Combine 45° diagonal screentone + vertical + horizontal bars + solid white margins
                let val = if x < 256 && y < 256 {
                    // Constant tile (0, 0) exercises exact constant-tile skip
                    250u8
                } else {
                    let diag = 55.0 * (((x + y) as f32) * std::f32::consts::FRAC_PI_2).sin();
                    let anti = 35.0 * (((x as isize - y as isize) as f32) * 1.35).cos();
                    let horiz = if (y / 32).is_multiple_of(2) {
                        25.0
                    } else {
                        -25.0
                    };
                    let vert = if (x / 48).is_multiple_of(2) {
                        20.0
                    } else {
                        -20.0
                    };
                    (128.0 + diag + anti + horiz + vert).clamp(0.0, 255.0) as u8
                };
                src[y * w + x] = val;
            }
        }

        let active_tiles = collect_active_rainbow_tiles(&src, w, h);
        // 6x6 = 36 total tiles; tile (0, 0) is strictly constant (250) and skipped.
        assert_eq!(active_tiles.len(), 35);
        assert!(!active_tiles.contains(&(0, 0)));

        let mut cpu_out = src.clone();
        erase_rainbow_luma_cpu(&src, &mut cpu_out, w, h, &active_tiles);

        // Verify paired CPU output matches unpaired (single-tile) CPU output to <= 1 luma level.
        let mut single_out = src.clone();
        for &tile in &active_tiles {
            erase_rainbow_luma_cpu(&src, &mut single_out, w, h, &[tile]);
        }
        for i in 0..src.len() {
            assert!(
                cpu_out[i].abs_diff(single_out[i]) <= 1,
                "dual-tile vs single-tile mismatch at pixel {i}: dual={} single={}",
                cpu_out[i],
                single_out[i]
            );
        }

        // Verify constant image is an exact zero-work no-op.
        let mut blank = vec![240u8; 512 * 512];
        assert!(collect_active_rainbow_tiles(&blank, 512, 512).is_empty());
        erase_rainbow_luma(&mut blank, 512, 512);
        assert!(blank.iter().all(|&v| v == 240));

        // When hardware GPU compute is available, verify GPU matches CPU within <= 1 luma level on EVERY pixel!
        if crate::engine::gpu::is_gpu_compute_available() {
            let mut gpu_out = src.clone();
            let ran_gpu = crate::engine::gpu::try_erase_rainbow_luma_gpu(
                &src,
                &mut gpu_out,
                w,
                h,
                &active_tiles,
            );
            assert!(
                ran_gpu,
                "expected GPU compute dispatch to succeed on 1024x1024"
            );
            let mut max_diff = 0u8;
            let mut diff_count = 0usize;
            for (i, (&g, &c)) in gpu_out.iter().zip(cpu_out.iter()).enumerate() {
                let d = g.abs_diff(c);
                if d > 0 {
                    diff_count += 1;
                    if diff_count <= 5 {
                        eprintln!(
                            "GPU vs CPU diff #{diff_count} at pixel {i} ({}, {}): gpu={g} cpu={c}",
                            i % w,
                            i / w
                        );
                    }
                }
                max_diff = max_diff.max(d);
            }
            assert_eq!(
                max_diff, 0,
                "GPU vs CPU had {diff_count} differing pixels (max_diff={max_diff})"
            );
        }
    }

    #[test]
    fn downsample_2x_triangle_rgb_exact_matches_imageops_bit_for_bit() {
        for &(dw, dh) in &[(16u32, 16u32), (37, 29), (120, 180)] {
            let src = RgbImage::from_fn(dw * 2, dh * 2, |x, y| {
                Rgb([
                    ((x * 13 + y * 7) % 256) as u8,
                    (((x * 5) ^ (y * 19)) & 0xFF) as u8,
                    ((x * 29 + y * 3) % 256) as u8,
                ])
            });
            let expected = imageops::resize(&src, dw, dh, imageops::FilterType::Triangle);
            let actual = downsample_2x_triangle_rgb_exact(&src);
            assert_eq!(actual.dimensions(), expected.dimensions());
            assert_eq!(
                actual.as_raw(),
                expected.as_raw(),
                "2x Triangle downsample mismatch on {}x{}",
                dw * 2,
                dh * 2
            );
        }
    }

    #[test]
    fn clean_comic_scan_rgb_extract_luma_avoids_rgb_writeback_on_neutralized_interiors() {
        // Washed-out yellowed B&W interior -> returns Some(luma) matching clean_comic_scan_rgb,
        // without mutating `rgb`.
        let orig = RgbImage::from_fn(128, 128, |_, y| {
            if y < 20 {
                Rgb([42, 39, 34])
            } else if y < 32 {
                Rgb([140, 132, 117])
            } else {
                Rgb([238, 226, 200])
            }
        });
        let mut ref_rgb = orig.clone();
        let ref_report = clean_comic_scan_rgb(&mut ref_rgb, false);

        let mut untouched_rgb = orig.clone();
        let (ext_report, ext_luma) = clean_comic_scan_rgb_extract_luma(&mut untouched_rgb, false);
        assert_eq!(ext_report, ref_report);
        assert_eq!(
            untouched_rgb, orig,
            "rgb must not be overwritten when extracting luma"
        );
        let luma = ext_luma.expect("expected extracted luma for neutralized monochrome interior");
        assert_eq!(luma.len(), 128 * 128);
        for (px, &y) in ref_rgb.as_raw().as_chunks::<3>().0.iter().zip(luma.iter()) {
            assert_eq!(px[0], y);
            assert_eq!(px[1], y);
            assert_eq!(px[2], y);
        }

        // Cover mode keeps RGB writeback and returns None.
        let mut cover_rgb = orig;
        let (cov_report, cov_luma) = clean_comic_scan_rgb_extract_luma(&mut cover_rgb, true);
        assert_eq!(cov_report, ref_report);
        assert!(cov_luma.is_none());
        assert_eq!(cover_rgb, ref_rgb);

        // Pristine B&W page returns default report and None without allocation.
        let mut pristine = RgbImage::from_fn(128, 128, |_, y| {
            if y < 20 {
                Rgb([0, 0, 0])
            } else {
                Rgb([255, 255, 255])
            }
        });
        let pristine_orig = pristine.clone();
        let (pr_report, pr_luma) = clean_comic_scan_rgb_extract_luma(&mut pristine, false);
        assert_eq!(pr_report, ScanCleanReport::default());
        assert!(pr_luma.is_none());
        assert_eq!(pristine, pristine_orig);
    }

    #[test]
    fn luma_variants_match_rgb_for_spread_webtoon_and_margin_crop() {
        // 1. Spread split & rotate
        let spread_rgb = RgbImage::from_fn(400, 200, |x, y| {
            let v = if x < 200 {
                (30 + (y % 50)) as u8
            } else {
                (180 + (y % 50)) as u8
            };
            Rgb([v, v, v])
        });
        let spread_gray =
            GrayImage::from_fn(400, 200, |x, y| Luma([spread_rgb.get_pixel(x, y).0[0]]));

        let (rgb_rtl, rgb_did) = apply_spread_mode(spread_rgb.clone(), SpreadMode::Split, "rtl");
        let (gray_rtl, gray_did) =
            apply_spread_mode_luma(spread_gray.clone(), SpreadMode::Split, "rtl");
        assert_eq!(rgb_did, gray_did);
        assert_eq!(rgb_rtl.len(), gray_rtl.len());
        for (r, g) in rgb_rtl.iter().zip(gray_rtl.iter()) {
            assert_eq!(r.dimensions(), g.dimensions());
            for (px, &yv) in r.as_raw().as_chunks::<3>().0.iter().zip(g.as_raw().iter()) {
                assert_eq!(px[0], yv);
            }
        }

        let (rgb_rot, _) = apply_spread_mode(spread_rgb, SpreadMode::Rotate, "ltr");
        let (gray_rot, _) = apply_spread_mode_luma(spread_gray, SpreadMode::Rotate, "ltr");
        assert_eq!(rgb_rot[0].dimensions(), gray_rot[0].dimensions());

        // 2. Webtoon vertical strip slicing
        let mut strip_rgb = RgbImage::from_pixel(200, 900, Rgb([255, 255, 255]));
        for (y0, y1, v) in [(10u32, 280u32, 60u8), (310, 590, 120), (620, 880, 180)] {
            for y in y0..y1 {
                for x in 10..190 {
                    strip_rgb.put_pixel(x, y, Rgb([v, v, v]));
                }
            }
        }
        let strip_gray =
            GrayImage::from_fn(200, 900, |x, y| Luma([strip_rgb.get_pixel(x, y).0[0]]));
        let (rgb_slices, rgb_sliced) = slice_webtoon_strip(strip_rgb);
        let (gray_slices, gray_sliced) = slice_webtoon_strip_luma(strip_gray);
        assert!(rgb_sliced && gray_sliced);
        assert_eq!(rgb_slices.len(), gray_slices.len());
        for (r, g) in rgb_slices.iter().zip(gray_slices.iter()) {
            assert_eq!(r.dimensions(), g.dimensions());
            for (px, &yv) in r.as_raw().as_chunks::<3>().0.iter().zip(g.as_raw().iter()) {
                assert_eq!(px[0], yv);
            }
        }

        // 3. In-place margin crop (light margins + dark margins)
        for (bg, fg) in [(252u8, 30u8), (8u8, 220u8)] {
            let mut page_rgb = RgbImage::from_pixel(400, 500, Rgb([bg, bg, bg]));
            for y in 65..435 {
                for x in 53..347 {
                    let v = fg.wrapping_add(((x + y) % 17) as u8);
                    page_rgb.put_pixel(x, y, Rgb([v, v, v]));
                }
            }
            let page_gray =
                GrayImage::from_fn(400, 500, |x, y| Luma([page_rgb.get_pixel(x, y).0[0]]));
            let (cr_rgb, did_rgb) = crop_page_margins(page_rgb);
            let (cr_gray, did_gray) = crop_page_margins_luma(page_gray);
            assert!(did_rgb && did_gray);
            assert_eq!(cr_rgb.dimensions(), cr_gray.dimensions());
            for (px, &yv) in cr_rgb
                .as_raw()
                .as_chunks::<3>()
                .0
                .iter()
                .zip(cr_gray.as_raw().iter())
            {
                assert_eq!(px[0], yv);
            }
        }
    }
}
