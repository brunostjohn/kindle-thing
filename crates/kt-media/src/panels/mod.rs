mod components;
mod detect;
mod gutters;
mod morph;
mod order;
mod rim;
mod split;
#[cfg(test)]
mod tests;

pub use order::sort_panels_reading_order;

use detect::detect_panels_on_working_luma;
use image::{DynamicImage, GenericImageView as _, imageops::FilterType};
use rim::{estimate_fullres_rim_luma, histogram_percentile};
use std::cell::RefCell;

const MAX_WORKING_DIM: u32 = 640;

#[derive(Default)]
pub(super) struct PanelScratch {
    pub(super) blur_tmp: Vec<u8>,
    pub(super) blurred: Vec<u8>,
    pub(super) grad: Vec<u16>,
    pub(super) fg: Vec<u8>,
    pub(super) morph_tmp: Vec<u8>,
    pub(super) morph_out: Vec<u8>,
    pub(super) morph_prefix: Vec<u32>,
    pub(super) morph_col_sum: Vec<u32>,
    pub(super) exterior: Vec<u8>,
    pub(super) visited: Vec<u8>,
    pub(super) stack: Vec<u32>,
    pub(super) sat_fg: Vec<u32>,
    pub(super) sat_grad: Vec<u32>,
}

thread_local! {
    pub(super) static PANEL_SCRATCH: RefCell<PanelScratch> = RefCell::new(PanelScratch::default());
    static PANEL_LUMA_CONV: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[inline]
fn fit_within_working_dim(w: u32, h: u32, max_dim: u32) -> (u32, u32) {
    if w.max(h) <= max_dim || w == 0 || h == 0 {
        return (w, h);
    }
    let ratio = (max_dim as f64 / w as f64).min(max_dim as f64 / h as f64);
    let nw = ((w as f64 * ratio).round() as u32).max(1);
    let nh = ((h as f64 * ratio).round() as u32).max(1);
    (nw, nh)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl PanelRect {
    pub const fn right(self) -> u32 {
        self.x.saturating_add(self.width)
    }

    pub const fn bottom(self) -> u32 {
        self.y.saturating_add(self.height)
    }

    pub const fn area(self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }

    pub(super) fn intersection_area(self, other: Self) -> u64 {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 <= x0 || y1 <= y0 {
            0
        } else {
            ((x1 - x0) as u64) * ((y1 - y0) as u64)
        }
    }

    pub(super) fn union(self, other: Self) -> Self {
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Self {
            x: x0,
            y: y0,
            width: x1.saturating_sub(x0),
            height: y1.saturating_sub(y0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DetectedPanel {
    pub ordinal: u32,
    pub rect: PanelRect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PagePanelAnalysis {
    pub page_width: u32,
    pub page_height: u32,
    pub panels: Vec<DetectedPanel>,
    pub backdrop_argb: u32,
    pub backdrop_opacity_pct: u8,
}

pub(super) fn sample_backdrop_from_luma(luma: &[u8], gw: usize, gh: usize) -> (u32, u8) {
    if gw == 0 || gh == 0 {
        return (0xFF00_0000, 92);
    }
    let band_x = ((gw as f32) * 0.03).ceil().max(1.0) as usize;
    let band_y = ((gh as f32) * 0.03).ceil().max(1.0) as usize;
    let mut hist = [0u32; 256];
    let mut count = 0u32;
    for y in 0..gh {
        let row = &luma[y * gw..(y + 1) * gw];
        if y < band_y || y >= gh.saturating_sub(band_y) {
            for &v in row {
                hist[v as usize] += 1;
            }
            count += gw as u32;
        } else {
            let left_end = band_x.min(gw);
            for &v in &row[..left_end] {
                hist[v as usize] += 1;
            }
            let right_start = gw.saturating_sub(band_x).max(left_end);
            for &v in &row[right_start..] {
                hist[v as usize] += 1;
            }
            count += (left_end + (gw - right_start)) as u32;
        }
    }
    let median = histogram_percentile(&hist, count, 50);
    if median >= 200 {
        (0xFFFF_FFFF, 92)
    } else if median <= 55 {
        (0xFF00_0000, 92)
    } else {
        (0xFF14_1414, 88)
    }
}

/// Sample the outer 3% perimeter ring of a comic/manga page to choose a matching Guided View
/// backdrop color (white/light gutter -> white mask, black/dark gutter -> black mask).
pub fn sample_backdrop_argb(img: &DynamicImage) -> (u32, u8) {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return (0xFF00_0000, 92);
    }
    if w.max(h) > 256 {
        let small = img.resize(256, 256, FilterType::Nearest).into_luma8();
        sample_backdrop_from_luma(
            small.as_raw(),
            small.width() as usize,
            small.height() as usize,
        )
    } else if let Some(gray) = img.as_luma8() {
        sample_backdrop_from_luma(gray.as_raw(), gray.width() as usize, gray.height() as usize)
    } else {
        let gray = img.to_luma8();
        sample_backdrop_from_luma(gray.as_raw(), gray.width() as usize, gray.height() as usize)
    }
}

/// Detect comic/manga panels from raw encoded image bytes (JPEG/PNG/WebP/GIF).
pub fn detect_panels_from_bytes(bytes: &[u8], rtl: bool) -> Option<PagePanelAnalysis> {
    let img = image::load_from_memory(bytes).ok()?;
    Some(detect_panels_from_image(&img, rtl))
}

/// Detect comic/manga panels directly from a 1-channel 8-bit luma buffer (`width * height`),
/// skipping RGB conversion and downscaling 1-channel U8 directly with `pic-scale` SIMD Bilinear.
pub fn detect_panels_from_luma(
    luma: &[u8],
    width: u32,
    height: u32,
    rtl: bool,
) -> PagePanelAnalysis {
    if width == 0
        || height == 0
        || (width as usize).checked_mul(height as usize) != Some(luma.len())
    {
        return PagePanelAnalysis {
            page_width: width,
            page_height: height,
            panels: Vec::new(),
            backdrop_argb: 0xFF00_0000,
            backdrop_opacity_pct: 92,
        };
    }
    if width < 64 || height < 64 {
        let (backdrop_argb, backdrop_opacity_pct) =
            sample_backdrop_from_luma(luma, width as usize, height as usize);
        return PagePanelAnalysis {
            page_width: width,
            page_height: height,
            panels: Vec::new(),
            backdrop_argb,
            backdrop_opacity_pct,
        };
    }

    let fullres_rim = estimate_fullres_rim_luma(luma, width as usize, height as usize);
    if width.max(height) > MAX_WORKING_DIM {
        let (tw, th) = fit_within_working_dim(width, height, MAX_WORKING_DIM);
        let small = crate::filters::resize_gray_slice_fast(
            luma,
            width,
            height,
            tw,
            th,
            pic_scale::ResamplingFunction::Bilinear,
        );
        detect_panels_on_working_luma(small.as_raw(), tw, th, width, height, rtl, fullres_rim)
    } else {
        detect_panels_on_working_luma(luma, width, height, width, height, rtl, fullres_rim)
    }
}

/// Detect panels directly from an `RgbImage` without allocating a fresh full-resolution luma
/// buffer (reuses thread-local scratch + SIMD `rgb_to_luma_simd`).
pub fn detect_panels_from_rgb(rgb: &image::RgbImage, rtl: bool) -> PagePanelAnalysis {
    let (page_w, page_h) = rgb.dimensions();
    if page_w < 64 || page_h < 64 {
        let dyn_w = DynamicImage::ImageRgb8(rgb.clone());
        let (backdrop_argb, backdrop_opacity_pct) = sample_backdrop_argb(&dyn_w);
        return PagePanelAnalysis {
            page_width: page_w,
            page_height: page_h,
            panels: Vec::new(),
            backdrop_argb,
            backdrop_opacity_pct,
        };
    }
    PANEL_LUMA_CONV.with(|cell| {
        let mut luma = cell.borrow_mut();
        let n = (page_w as usize).saturating_mul(page_h as usize);
        luma.resize(n, 0);
        crate::simd::rgb_to_luma_simd(rgb.as_raw(), &mut luma[..n]);
        detect_panels_from_luma(&luma[..n], page_w, page_h, rtl)
    })
}

/// Pure-Rust hybrid panel detector combining Kindle Create's classical Sobel, morphological close,
/// and connected-components contour pass with recursive XY gutter-projection splitting (for
/// borderless manga and speech-bubble-bridged gutters) and recursive XY-tree LTR/RTL reading-order
/// sorting.
pub fn detect_panels_from_image(img: &DynamicImage, rtl: bool) -> PagePanelAnalysis {
    let (page_w, page_h) = img.dimensions();
    if page_w < 64 || page_h < 64 {
        let (backdrop_argb, backdrop_opacity_pct) = sample_backdrop_argb(img);
        return PagePanelAnalysis {
            page_width: page_w,
            page_height: page_h,
            panels: Vec::new(),
            backdrop_argb,
            backdrop_opacity_pct,
        };
    }

    // Convert to luma FIRST (zero-copy borrow for `ImageLuma8`) and downscale 1-channel U8 via
    // `pic-scale` SIMD Bilinear instead of resizing 3 RGB channels scalarly.
    match img {
        DynamicImage::ImageLuma8(g) => {
            let fullres_rim =
                estimate_fullres_rim_luma(g.as_raw(), page_w as usize, page_h as usize);
            if page_w.max(page_h) > MAX_WORKING_DIM {
                let (tw, th) = fit_within_working_dim(page_w, page_h, MAX_WORKING_DIM);
                let small = crate::filters::resize_gray_fast(
                    g,
                    tw,
                    th,
                    pic_scale::ResamplingFunction::Bilinear,
                );
                detect_panels_on_working_luma(
                    small.as_raw(),
                    tw,
                    th,
                    page_w,
                    page_h,
                    rtl,
                    fullres_rim,
                )
            } else {
                detect_panels_on_working_luma(
                    g.as_raw(),
                    page_w,
                    page_h,
                    page_w,
                    page_h,
                    rtl,
                    fullres_rim,
                )
            }
        }
        DynamicImage::ImageRgb8(rgb) => detect_panels_from_rgb(rgb, rtl),
        DynamicImage::ImageRgba8(rgba) => PANEL_LUMA_CONV.with(|cell| {
            let mut luma = cell.borrow_mut();
            let n = (page_w as usize) * (page_h as usize);
            luma.resize(n, 0);
            for (dst, &[r, g, b, _]) in luma[..n].iter_mut().zip(rgba.as_raw().as_chunks::<4>().0) {
                *dst = ((77u16 * u16::from(r) + 150u16 * u16::from(g) + 29u16 * u16::from(b) + 128)
                    >> 8) as u8;
            }
            detect_panels_from_luma(&luma[..n], page_w, page_h, rtl)
        }),
        _ => {
            let gray = img.to_luma8();
            let fullres_rim =
                estimate_fullres_rim_luma(gray.as_raw(), page_w as usize, page_h as usize);
            if page_w.max(page_h) > MAX_WORKING_DIM {
                let (tw, th) = fit_within_working_dim(page_w, page_h, MAX_WORKING_DIM);
                let small = crate::filters::resize_gray_fast(
                    &gray,
                    tw,
                    th,
                    pic_scale::ResamplingFunction::Bilinear,
                );
                detect_panels_on_working_luma(
                    small.as_raw(),
                    tw,
                    th,
                    page_w,
                    page_h,
                    rtl,
                    fullres_rim,
                )
            } else {
                detect_panels_on_working_luma(
                    gray.as_raw(),
                    page_w,
                    page_h,
                    page_w,
                    page_h,
                    rtl,
                    fullres_rim,
                )
            }
        }
    }
}
