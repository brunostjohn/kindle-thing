use super::{
    MAX_IMAGE_DIM, MAX_PALETTE_BYTES,
    types::{AxisOrientation, BaseColorSpace, IndexedPaletteSource, PdfColorSpace},
};
use crate::pdf_lowlevel::{StreamSource, decode_stream_with_filters};
use image::{RgbImage, imageops};
use std::borrow::Cow;

pub(super) fn unpack_raw_samples_to_rgb(
    mut pixels: Vec<u8>,
    width: u32,
    height: u32,
    bpc: u8,
    cs: &PdfColorSpace,
    source: &mut StreamSource<'_>,
) -> Option<RgbImage> {
    if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        return None;
    }
    let w = width as usize;
    let h = height as usize;
    let comps = cs.components();
    if comps == 0 {
        return None;
    }
    let row_bits = w.checked_mul(comps)?.checked_mul(usize::from(bpc))?;
    let row_bytes = row_bits.div_ceil(8);
    let expected = row_bytes.checked_mul(h)?;
    if pixels.len() < expected {
        return None;
    }

    let out_len = w.checked_mul(h)?.checked_mul(3)?;

    // Zero-copy fast path for tight-stride 8-bpc DeviceRgb (saves 27 MB copy per 4K page).
    if matches!(cs, PdfColorSpace::DeviceRgb) && bpc == 8 && row_bytes == w * 3 {
        pixels.truncate(out_len);
        return RgbImage::from_raw(width, height, pixels);
    }

    let mut out = vec![0u8; out_len];

    match cs {
        PdfColorSpace::DeviceRgb if bpc == 8 => {
            for y in 0..h {
                let s_off = y * row_bytes;
                let d_off = y * w * 3;
                out[d_off..d_off + w * 3].copy_from_slice(&pixels[s_off..s_off + w * 3]);
            }
        }
        PdfColorSpace::DeviceGray if bpc == 8 => {
            for y in 0..h {
                let row = &pixels[y * row_bytes..y * row_bytes + w];
                let d_row = &mut out[y * w * 3..(y + 1) * w * 3];
                for (dst, &g) in d_row.as_chunks_mut::<3>().0.iter_mut().zip(row.iter()) {
                    *dst = [g, g, g];
                }
            }
        }
        PdfColorSpace::DeviceCmyk if bpc == 8 => {
            for y in 0..h {
                let row = &pixels[y * row_bytes..y * row_bytes + w * 4];
                let d_row = &mut out[y * w * 3..(y + 1) * w * 3];
                for (dst, src) in d_row
                    .as_chunks_mut::<3>()
                    .0
                    .iter_mut()
                    .zip(row.as_chunks::<4>().0.iter())
                {
                    *dst = cmyk_to_rgb(src[0], src[1], src[2], src[3]);
                }
            }
        }
        PdfColorSpace::Indexed {
            base,
            hival,
            lookup,
        } => {
            let palette = resolve_indexed_palette(lookup, source)?;
            let stride = match base {
                BaseColorSpace::Gray => 1usize,
                BaseColorSpace::Rgb => 3usize,
                BaseColorSpace::Cmyk => 4usize,
            };
            let max_idx = usize::from(*hival);
            let available = (palette.len() / stride).min(max_idx + 1);
            if available == 0 {
                return None;
            }
            // Pre-expand palette once into a 256-entry RGB lookup table before the pixel loop.
            let mut lut = [[0u8; 3]; 256];
            for (i, slot) in lut.iter_mut().enumerate().take(available) {
                let p_off = i * stride;
                *slot = match base {
                    BaseColorSpace::Gray => {
                        let g = palette[p_off];
                        [g, g, g]
                    }
                    BaseColorSpace::Rgb => [palette[p_off], palette[p_off + 1], palette[p_off + 2]],
                    BaseColorSpace::Cmyk => cmyk_to_rgb(
                        palette[p_off],
                        palette[p_off + 1],
                        palette[p_off + 2],
                        palette[p_off + 3],
                    ),
                };
            }
            let full_palette = available > max_idx;
            if bpc == 8 && full_palette {
                for y in 0..h {
                    let row = &pixels[y * row_bytes..y * row_bytes + w];
                    let d_row = &mut out[y * w * 3..(y + 1) * w * 3];
                    for (dst, &raw_idx) in d_row.as_chunks_mut::<3>().0.iter_mut().zip(row.iter()) {
                        *dst = lut[usize::from(raw_idx).min(max_idx)];
                    }
                }
            } else {
                let bpc_usize = usize::from(bpc);
                for y in 0..h {
                    let row = &pixels[y * row_bytes..(y + 1) * row_bytes];
                    let d_row = &mut out[y * w * 3..(y + 1) * w * 3];
                    for (x, dst) in d_row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                        let idx = (read_sample_bits(row, x, bpc_usize) as usize).min(max_idx);
                        if idx >= available {
                            return None;
                        }
                        *dst = lut[idx];
                    }
                }
            }
        }
        PdfColorSpace::DeviceGray | PdfColorSpace::DeviceRgb | PdfColorSpace::DeviceCmyk => {
            let bpc_usize = usize::from(bpc);
            for y in 0..h {
                let row = &pixels[y * row_bytes..(y + 1) * row_bytes];
                let d_row = &mut out[y * w * 3..(y + 1) * w * 3];
                for (x, dst) in d_row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    *dst = match cs {
                        PdfColorSpace::DeviceGray => {
                            let g = scale_sample_to_u8(read_sample_bits(row, x, bpc_usize), bpc);
                            [g, g, g]
                        }
                        PdfColorSpace::DeviceRgb => {
                            let r =
                                scale_sample_to_u8(read_sample_bits(row, x * 3, bpc_usize), bpc);
                            let g = scale_sample_to_u8(
                                read_sample_bits(row, x * 3 + 1, bpc_usize),
                                bpc,
                            );
                            let b = scale_sample_to_u8(
                                read_sample_bits(row, x * 3 + 2, bpc_usize),
                                bpc,
                            );
                            [r, g, b]
                        }
                        PdfColorSpace::DeviceCmyk => {
                            let c =
                                scale_sample_to_u8(read_sample_bits(row, x * 4, bpc_usize), bpc);
                            let m = scale_sample_to_u8(
                                read_sample_bits(row, x * 4 + 1, bpc_usize),
                                bpc,
                            );
                            let yv = scale_sample_to_u8(
                                read_sample_bits(row, x * 4 + 2, bpc_usize),
                                bpc,
                            );
                            let k = scale_sample_to_u8(
                                read_sample_bits(row, x * 4 + 3, bpc_usize),
                                bpc,
                            );
                            cmyk_to_rgb(c, m, yv, k)
                        }
                        _ => return None,
                    };
                }
            }
        }
        PdfColorSpace::Other { .. } => return None,
    }

    RgbImage::from_raw(width, height, out)
}

fn resolve_indexed_palette<'a>(
    lookup: &'a IndexedPaletteSource,
    source: &mut StreamSource<'_>,
) -> Option<Cow<'a, [u8]>> {
    match lookup {
        IndexedPaletteSource::Inline(bytes) => Some(Cow::Borrowed(bytes.as_slice())),
        IndexedPaletteSource::Stream { range, filters } => {
            decode_stream_with_filters(source, *range, filters, None, MAX_PALETTE_BYTES)
                .ok()
                .map(Cow::Owned)
        }
    }
}

#[inline]
fn read_sample_bits(row: &[u8], sample_idx: usize, bpc: usize) -> u16 {
    match bpc {
        1 => u16::from((row[sample_idx / 8] >> (7 - (sample_idx % 8))) & 1),
        2 => u16::from((row[sample_idx / 4] >> (6 - (sample_idx % 4) * 2)) & 0x03),
        4 => u16::from((row[sample_idx / 2] >> (4 - (sample_idx % 2) * 4)) & 0x0F),
        8 => u16::from(row[sample_idx]),
        16 => u16::from_be_bytes([row[sample_idx * 2], row[sample_idx * 2 + 1]]),
        _ => 0,
    }
}

#[inline]
fn scale_sample_to_u8(val: u16, bpc: u8) -> u8 {
    match bpc {
        1 => {
            if val != 0 {
                255
            } else {
                0
            }
        }
        2 => (val as u8).saturating_mul(85),
        4 => (val as u8).saturating_mul(17),
        8 => val as u8,
        16 => (val >> 8) as u8,
        _ => 0,
    }
}

#[inline(always)]
fn cmyk_to_rgb(c: u8, m: u8, y: u8, k: u8) -> [u8; 3] {
    let k_inv = 255u32 - u32::from(k);
    let pr = (255u32 - u32::from(c)) * k_inv;
    let pg = (255u32 - u32::from(m)) * k_inv;
    let pb = (255u32 - u32::from(y)) * k_inv;
    // Exact `/ 255` for all products in `0..=65025` without hardware division (SIMD-vectorizable).
    [
        ((pr + 1 + (pr >> 8)) >> 8) as u8,
        ((pg + 1 + (pg >> 8)) >> 8) as u8,
        ((pb + 1 + (pb >> 8)) >> 8) as u8,
    ]
}

pub(super) fn apply_axis_orientation(mut img: RgbImage, orient: AxisOrientation) -> RgbImage {
    img = match orient.rot_cw {
        90 => imageops::rotate90(&img),
        180 => imageops::rotate180(&img),
        270 => imageops::rotate270(&img),
        _ => img,
    };
    if orient.flip_h {
        img = imageops::flip_horizontal(&img);
    }
    if orient.flip_v {
        img = imageops::flip_vertical(&img);
    }
    img
}

pub(super) fn apply_page_rotation(img: RgbImage, rotation: i32) -> RgbImage {
    match rotation.rem_euclid(360) {
        90 => imageops::rotate90(&img),
        180 => imageops::rotate180(&img),
        270 => imageops::rotate270(&img),
        _ => img,
    }
}
