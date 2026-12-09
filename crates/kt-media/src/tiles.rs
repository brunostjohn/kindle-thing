//! HDV tiled page pyramids and comic page thumbnail generators shared between Stage 1
//! (`images`) and Stage 2 (`kt-kfx`).

use crate::{
    fast_jpeg::{
        encode_luma_jpeg_fast, encode_smart_luma_tile_jpeg_strided, encode_smart_rgb_jpeg_strided,
    },
    filters::{resize_gray_slice_fast, resize_rgb_fast},
    images::{
        MediaBlob, MediaSpool, encode_opaque_jpeg_rgb, fit_dimensions, flatten_to_rgb,
        into_flatten_to_rgb,
    },
    panels::PagePanelAnalysis,
};
use image::{GenericImageView as _, RgbImage};
use pic_scale::ResamplingFunction;
use std::sync::Mutex;

pub const THUMB_MAX_W: u32 = 160;
pub const THUMB_MAX_H: u32 = 240;

/// Maximum pixel edge for the mandatory SD fallback JPEG stored on the primary `$164` (`$165`)
/// when an HDV tiled variant (`$635 yj.variants` -> `eN-hd` with 512×512 `$636` tiles) is present.
/// Matches Amazon's `KindleImageProcessor` (`<= 1920px` SD base + `512×512` pad-4 HD variant).
pub const HDV_SD_MAX_EDGE: u32 = 1920;

#[derive(Clone, Debug)]
pub struct HdvTiledPage {
    pub tile_w: u32,
    pub tile_h: u32,
    pub padding: u32,
    pub rows: Vec<Vec<MediaBlob>>,
    /// Mandatory SD fallback JPEG (`<= 1920px`) stored on the primary `$164` (`$165`) while
    /// the full-res tiled grid is emitted as a `$635 yj.variants` (`eN-hd`) `$164` resource.
    pub sd_fallback: (MediaBlob, u32, u32),
}

impl HdvTiledPage {
    pub fn total_bytes(&self) -> u64 {
        self.sd_fallback.0.len()
            + self
                .rows
                .iter()
                .flat_map(|row| row.iter())
                .map(MediaBlob::len)
                .sum::<u64>()
    }
}

/// Optional Stage 1 precomputed Stage 2 assets (thumbnails, Guided View panels, HDV tiles)
/// carried alongside `PreparedPage` so Stage 2 avoids re-decoding pages that Stage 1 already
/// decoded in RAM.
#[derive(Clone, Debug, Default)]
pub struct PrecomputedPageAssets {
    pub thumbnail_jpeg: Option<(MediaBlob, u32, u32)>,
    pub panels: Option<PagePanelAnalysis>,
    pub hdv_tiles: Option<HdvTiledPage>,
}

fn store_tile_rows(
    encoded_rows: Vec<Vec<Vec<u8>>>,
    spool: Option<&Mutex<MediaSpool>>,
) -> Option<Vec<Vec<MediaBlob>>> {
    if let Some(spool_lock) = spool {
        let mut guard = spool_lock.lock().ok()?;
        let mut rows = Vec::with_capacity(encoded_rows.len());
        for encoded_row in encoded_rows {
            let mut row_blobs = Vec::with_capacity(encoded_row.len());
            for tile_bytes in encoded_row {
                row_blobs.push(guard.store(tile_bytes).ok()?);
            }
            rows.push(row_blobs);
        }
        Some(rows)
    } else {
        Some(
            encoded_rows
                .into_iter()
                .map(|row| row.into_iter().map(MediaBlob::Memory).collect())
                .collect(),
        )
    }
}

fn store_blob(bytes: Vec<u8>, spool: Option<&Mutex<MediaSpool>>) -> Option<MediaBlob> {
    if let Some(spool_lock) = spool {
        spool_lock.lock().ok()?.store(bytes).ok()
    } else {
        Some(MediaBlob::Memory(bytes))
    }
}

#[inline]
fn is_tile_mono_rgb(tile_slice: &[u8], src_stride: usize, cw: usize, ch: usize) -> bool {
    for ry in 0..ch {
        let row = &tile_slice[ry * src_stride..ry * src_stride + cw * 3];
        let start_x = {
            #[cfg(target_arch = "aarch64")]
            unsafe {
                use std::arch::aarch64::*;
                let mut x = 0usize;
                let c4 = vdupq_n_u8(4);
                while x + 16 <= cw {
                    let rgb = vld3q_u8(row.as_ptr().add(x * 3));
                    let hi = vmaxq_u8(vmaxq_u8(rgb.0, rgb.1), rgb.2);
                    let lo = vminq_u8(vminq_u8(rgb.0, rgb.1), rgb.2);
                    if vmaxvq_u8(vcgtq_u8(vsubq_u8(hi, lo), c4)) != 0 {
                        return false;
                    }
                    x += 16;
                }
                x
            }
            #[cfg(not(target_arch = "aarch64"))]
            {
                0usize
            }
        };
        for px in row[start_x * 3..].as_chunks::<3>().0 {
            if px[0].max(px[1]).max(px[2]) - px[0].min(px[1]).min(px[2]) > 4 {
                return false;
            }
        }
    }
    true
}

pub fn generate_hdv_tiles_from_rgb(
    rgb: &RgbImage,
    tile_w: u32,
    tile_h: u32,
    padding: u32,
    spool: Option<&Mutex<MediaSpool>>,
) -> Option<HdvTiledPage> {
    let (img_w, img_h) = rgb.dimensions();
    if img_w == 0 || img_h == 0 || tile_w == 0 || tile_h == 0 {
        return None;
    }
    let ncols = img_w.div_ceil(tile_w);
    let nrows = img_h.div_ceil(tile_h);
    if ncols <= 1 && nrows <= 1 {
        return None;
    }

    let src_raw = rgb.as_raw();
    let src_stride = (img_w as usize) * 3;

    // Zero-copy strided tile encode: reads directly from `rgb` at `(y0 * src_stride + x0 * 3)`
    // with zero tile buffer copies. Monochrome tiles inside a color volume (margins, gutters,
    // B&W panels, credits pages) automatically encode as 1-channel Grayscale Baseline JPEG
    // (~30% smaller and mathematically immune to Kindle `clut2_vivid.bin` chroma amplification!).
    let mut mono_tile_buf: Vec<u8> = Vec::new();
    let mut encode_one_tile = |y: u32, x: u32| -> Option<Vec<u8>> {
        let top_pad = if y == 0 { 0 } else { padding };
        let bottom_pad = (padding as i64).min(img_h as i64 - (tile_h as i64) * (y as i64 + 1));
        let left_pad = if x == 0 { 0 } else { padding };
        let right_pad = (padding as i64).min(img_w as i64 - (tile_w as i64) * (x as i64 + 1));

        // Exact match for Amazon KFX / kfxlib combine_image_tiles formula:
        // expected_w = tile_w + left_pad + right_pad
        // expected_h = tile_h + top_pad + bottom_pad
        let x0 = (x * tile_w).saturating_sub(left_pad);
        let y0 = (y * tile_h).saturating_sub(top_pad);
        let cw = ((tile_w as i64) + (left_pad as i64) + right_pad).max(1) as u32;
        let ch = ((tile_h as i64) + (top_pad as i64) + bottom_pad).max(1) as u32;
        let cw = cw.min(img_w.saturating_sub(x0));
        let ch = ch.min(img_h.saturating_sub(y0));

        let start_off = (y0 as usize) * src_stride + (x0 as usize) * 3;
        let tile_slice = &src_raw[start_off..];
        let cw_us = cw as usize;
        let ch_us = ch as usize;
        if is_tile_mono_rgb(tile_slice, src_stride, cw_us, ch_us) {
            mono_tile_buf.resize(cw_us * ch_us, 0);
            for ry in 0..ch_us {
                let row = &tile_slice[ry * src_stride..ry * src_stride + cw_us * 3];
                let dst_row = &mut mono_tile_buf[ry * cw_us..(ry + 1) * cw_us];
                crate::simd::rgb_to_luma_simd(row, dst_row);
            }
            return encode_smart_luma_tile_jpeg_strided(&mono_tile_buf, cw_us, cw, ch, 88).ok();
        }
        encode_smart_rgb_jpeg_strided(tile_slice, src_stride, cw, ch, 88).ok()
    };

    let (sd_w, sd_h) = fit_dimensions(img_w, img_h, HDV_SD_MAX_EDGE, HDV_SD_MAX_EDGE);
    let sd_bytes = if sd_w == img_w && sd_h == img_h {
        encode_smart_rgb_jpeg_strided(rgb.as_raw(), src_stride, img_w, img_h, 88).ok()?
    } else {
        let sd_rgb = resize_rgb_fast(rgb, sd_w, sd_h, ResamplingFunction::CatmullRom);
        encode_smart_rgb_jpeg_strided(sd_rgb.as_raw(), (sd_w as usize) * 3, sd_w, sd_h, 88).ok()?
    };

    let mut encoded_rows: Vec<Vec<Vec<u8>>> = Vec::with_capacity(nrows as usize);
    for y in 0..nrows {
        let mut row_bytes_vec = Vec::with_capacity(ncols as usize);
        for x in 0..ncols {
            row_bytes_vec.push(encode_one_tile(y, x)?);
        }
        encoded_rows.push(row_bytes_vec);
    }

    let rows = store_tile_rows(encoded_rows, spool)?;
    let sd_blob = store_blob(sd_bytes, spool)?;
    Some(HdvTiledPage {
        tile_w,
        tile_h,
        padding,
        rows,
        sd_fallback: (sd_blob, sd_w, sd_h),
    })
}

pub fn generate_hdv_tiles_from_luma(
    luma: &[u8],
    img_w: u32,
    img_h: u32,
    tile_w: u32,
    tile_h: u32,
    padding: u32,
    spool: Option<&Mutex<MediaSpool>>,
) -> Option<HdvTiledPage> {
    if img_w == 0
        || img_h == 0
        || tile_w == 0
        || tile_h == 0
        || (img_w as usize).checked_mul(img_h as usize) != Some(luma.len())
    {
        return None;
    }
    let ncols = img_w.div_ceil(tile_w);
    let nrows = img_h.div_ceil(tile_h);
    if ncols <= 1 && nrows <= 1 {
        return None;
    }

    let src_stride = img_w as usize;
    let mut encoded_rows: Vec<Vec<Vec<u8>>> = Vec::with_capacity(nrows as usize);

    for y in 0..nrows {
        let top_pad = if y == 0 { 0 } else { padding };
        let bottom_pad = (padding as i64).min(img_h as i64 - (tile_h as i64) * (y as i64 + 1));
        let mut row_bytes_vec = Vec::with_capacity(ncols as usize);
        for x in 0..ncols {
            let left_pad = if x == 0 { 0 } else { padding };
            let right_pad = (padding as i64).min(img_w as i64 - (tile_w as i64) * (x as i64 + 1));

            let x0 = (x * tile_w).saturating_sub(left_pad);
            let y0 = (y * tile_h).saturating_sub(top_pad);
            let cw = ((tile_w as i64) + (left_pad as i64) + right_pad).max(1) as u32;
            let ch = ((tile_h as i64) + (top_pad as i64) + bottom_pad).max(1) as u32;
            let cw = cw.min(img_w.saturating_sub(x0));
            let ch = ch.min(img_h.saturating_sub(y0));

            let start_off = (y0 as usize) * src_stride + (x0 as usize);
            let encoded =
                encode_smart_luma_tile_jpeg_strided(&luma[start_off..], src_stride, cw, ch, 88)
                    .ok()?;
            row_bytes_vec.push(encoded);
        }
        encoded_rows.push(row_bytes_vec);
    }

    let rows = store_tile_rows(encoded_rows, spool)?;
    // Mandatory SD fallback (`<= 1920px`) for primary `$164` (`$165`) while full-res tiles live on `$635` variant
    let (sd_w, sd_h) = fit_dimensions(img_w, img_h, HDV_SD_MAX_EDGE, HDV_SD_MAX_EDGE);
    let sd_bytes = if sd_w == img_w && sd_h == img_h {
        encode_smart_luma_tile_jpeg_strided(luma, src_stride, img_w, img_h, 88).ok()?
    } else {
        let sd_gray = resize_gray_slice_fast(
            luma,
            img_w,
            img_h,
            sd_w,
            sd_h,
            ResamplingFunction::CatmullRom,
        );
        encode_smart_luma_tile_jpeg_strided(sd_gray.as_raw(), sd_w as usize, sd_w, sd_h, 88).ok()?
    };
    let sd_blob = store_blob(sd_bytes, spool)?;
    Some(HdvTiledPage {
        tile_w,
        tile_h,
        padding,
        rows,
        sd_fallback: (sd_blob, sd_w, sd_h),
    })
}

pub fn generate_hdv_tiles(
    img: image::DynamicImage,
    tile_w: u32,
    tile_h: u32,
    padding: u32,
    spool: Option<&Mutex<MediaSpool>>,
) -> Option<HdvTiledPage> {
    match img {
        image::DynamicImage::ImageLuma8(gray) => {
            let (w, h) = gray.dimensions();
            generate_hdv_tiles_from_luma(gray.as_raw(), w, h, tile_w, tile_h, padding, spool)
        }
        other => {
            let rgb = into_flatten_to_rgb(other);
            generate_hdv_tiles_from_rgb(&rgb, tile_w, tile_h, padding, spool)
        }
    }
}

pub fn generate_page_thumbnail_from_rgb(
    rgb: &RgbImage,
    spool: Option<&Mutex<MediaSpool>>,
) -> Option<(MediaBlob, u32, u32)> {
    let (w, h) = rgb.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let (bytes, tw, th) = if w > THUMB_MAX_W || h > THUMB_MAX_H {
        let (tw, th) = fit_dimensions(w, h, THUMB_MAX_W, THUMB_MAX_H);
        let resized = resize_rgb_fast(rgb, tw, th, ResamplingFunction::Bilinear);
        (encode_opaque_jpeg_rgb(&resized, 75).ok()?, tw, th)
    } else {
        (encode_opaque_jpeg_rgb(rgb, 75).ok()?, w, h)
    };
    let blob = store_blob(bytes, spool)?;
    Some((blob, tw, th))
}

pub fn generate_page_thumbnail_from_luma(
    luma: &[u8],
    w: u32,
    h: u32,
    spool: Option<&Mutex<MediaSpool>>,
) -> Option<(MediaBlob, u32, u32)> {
    if w == 0 || h == 0 || (w as usize).checked_mul(h as usize) != Some(luma.len()) {
        return None;
    }
    let (bytes, tw, th) = if w > THUMB_MAX_W || h > THUMB_MAX_H {
        let (tw, th) = fit_dimensions(w, h, THUMB_MAX_W, THUMB_MAX_H);
        let resized = resize_gray_slice_fast(luma, w, h, tw, th, ResamplingFunction::Bilinear);
        (
            encode_luma_jpeg_fast(resized.as_raw(), tw, th, 62, true).ok()?,
            tw,
            th,
        )
    } else {
        (encode_luma_jpeg_fast(luma, w, h, 62, true).ok()?, w, h)
    };
    let blob = store_blob(bytes, spool)?;
    Some((blob, tw, th))
}

pub fn generate_page_thumbnail(
    img: &image::DynamicImage,
    spool: Option<&Mutex<MediaSpool>>,
) -> Option<(MediaBlob, u32, u32)> {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    match img {
        image::DynamicImage::ImageLuma8(gray) => {
            generate_page_thumbnail_from_luma(gray.as_raw(), w, h, spool)
        }
        image::DynamicImage::ImageRgb8(rgb) => generate_page_thumbnail_from_rgb(rgb, spool),
        other => {
            let rgb = flatten_to_rgb(other);
            generate_page_thumbnail_from_rgb(&rgb, spool)
        }
    }
}
