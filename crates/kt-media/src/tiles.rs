//! HDV tiled page pyramids and comic page thumbnail generators shared between Stage 1
//! (`images`) and Stage 2 (`kt-kfx`).

use crate::{
    filters::{resize_gray_slice_fast, resize_rgb_fast},
    images::{
        MediaBlob, MediaSpool, encode_opaque_jpeg_luma, encode_opaque_jpeg_rgb, fit_dimensions,
        flatten_to_rgb, into_flatten_to_rgb,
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
    let total_tiles = (nrows as usize).saturating_mul(ncols as usize);
    let max_tile_bytes = ((tile_w + 2 * padding) as usize)
        .saturating_mul((tile_h + 2 * padding) as usize)
        .saturating_mul(3);

    let encode_one_tile = |y: u32, x: u32, tile_scratch: &mut Vec<u8>| -> Option<Vec<u8>> {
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

        let row_bytes = (cw as usize) * 3;
        tile_scratch.clear();
        tile_scratch.reserve(row_bytes * (ch as usize));
        let x0_bytes = (x0 as usize) * 3;
        for dy in 0..(ch as usize) {
            let src_off = ((y0 as usize) + dy) * src_stride + x0_bytes;
            tile_scratch.extend_from_slice(&src_raw[src_off..src_off + row_bytes]);
        }
        let sub = RgbImage::from_raw(cw, ch, std::mem::take(tile_scratch))?;
        let encoded = encode_opaque_jpeg_rgb(&sub, 88).ok()?;
        *tile_scratch = sub.into_raw();
        Some(encoded)
    };

    let (sd_w, sd_h) = fit_dimensions(img_w, img_h, HDV_SD_MAX_EDGE, HDV_SD_MAX_EDGE);
    let encode_sd_fallback = || -> Option<Vec<u8>> {
        if sd_w == img_w && sd_h == img_h {
            encode_opaque_jpeg_rgb(rgb, 88).ok()
        } else {
            let sd_rgb = resize_rgb_fast(rgb, sd_w, sd_h, ResamplingFunction::CatmullRom);
            encode_opaque_jpeg_rgb(&sd_rgb, 88).ok()
        }
    };

    let (encoded_rows, sd_bytes) = if total_tiles >= 8 {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, 4)
            .min(total_tiles / 2)
            .max(2);
        let next_idx = std::sync::atomic::AtomicUsize::new(0);
        let tile_slots: Vec<Mutex<Option<Vec<u8>>>> =
            (0..total_tiles).map(|_| Mutex::new(None)).collect();
        let mut sd_result: Option<Vec<u8>> = None;

        std::thread::scope(|s| {
            let next_ref = &next_idx;
            let slots_ref = &tile_slots;
            let enc_tile_ref = &encode_one_tile;
            for _ in 0..workers {
                s.spawn(move || {
                    let mut scratch = Vec::with_capacity(max_tile_bytes);
                    loop {
                        let flat = next_ref.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if flat >= total_tiles {
                            break;
                        }
                        let y = (flat / (ncols as usize)) as u32;
                        let x = (flat % (ncols as usize)) as u32;
                        let res = enc_tile_ref(y, x, &mut scratch);
                        *slots_ref[flat].lock().unwrap() = res;
                    }
                });
            }
            sd_result = encode_sd_fallback();
        });

        let mut rows_out: Vec<Vec<Vec<u8>>> = Vec::with_capacity(nrows as usize);
        let mut slot_iter = tile_slots.into_iter();
        for _ in 0..nrows {
            let mut row_vec = Vec::with_capacity(ncols as usize);
            for _ in 0..ncols {
                let bytes = slot_iter.next()?.into_inner().ok()??;
                row_vec.push(bytes);
            }
            rows_out.push(row_vec);
        }
        (rows_out, sd_result?)
    } else {
        let mut tile_scratch: Vec<u8> = Vec::with_capacity(max_tile_bytes);
        let mut encoded_rows: Vec<Vec<Vec<u8>>> = Vec::with_capacity(nrows as usize);
        for y in 0..nrows {
            let mut row_bytes_vec = Vec::with_capacity(ncols as usize);
            for x in 0..ncols {
                row_bytes_vec.push(encode_one_tile(y, x, &mut tile_scratch)?);
            }
            encoded_rows.push(row_bytes_vec);
        }
        (encoded_rows, encode_sd_fallback()?)
    };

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
    let max_tile_bytes =
        ((tile_w + 2 * padding) as usize).saturating_mul((tile_h + 2 * padding) as usize);
    let mut tile_scratch: Vec<u8> = Vec::with_capacity(max_tile_bytes);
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

            let row_bytes = cw as usize;
            tile_scratch.clear();
            tile_scratch.reserve(row_bytes * (ch as usize));
            let x0_bytes = x0 as usize;
            for dy in 0..(ch as usize) {
                let src_off = ((y0 as usize) + dy) * src_stride + x0_bytes;
                tile_scratch.extend_from_slice(&luma[src_off..src_off + row_bytes]);
            }
            let encoded = encode_opaque_jpeg_luma(&tile_scratch, cw, ch, 88).ok()?;
            row_bytes_vec.push(encoded);
        }
        encoded_rows.push(row_bytes_vec);
    }

    let rows = store_tile_rows(encoded_rows, spool)?;
    // Mandatory SD fallback (`<= 1920px`) for primary `$164` (`$165`) while full-res tiles live on `$635` variant
    let (sd_w, sd_h) = fit_dimensions(img_w, img_h, HDV_SD_MAX_EDGE, HDV_SD_MAX_EDGE);
    let sd_bytes = if sd_w == img_w && sd_h == img_h {
        encode_opaque_jpeg_luma(luma, img_w, img_h, 88).ok()?
    } else {
        let sd_gray = resize_gray_slice_fast(
            luma,
            img_w,
            img_h,
            sd_w,
            sd_h,
            ResamplingFunction::CatmullRom,
        );
        encode_opaque_jpeg_luma(sd_gray.as_raw(), sd_w, sd_h, 88).ok()?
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
            encode_opaque_jpeg_luma(resized.as_raw(), tw, th, 75).ok()?,
            tw,
            th,
        )
    } else {
        (encode_opaque_jpeg_luma(luma, w, h, 75).ok()?, w, h)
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
