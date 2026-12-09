//! CPU 5-5-5 LUT palette mapper and zero-GPU 12.5% 4-band pre-probe for [`super::color_png`].
//!
//! Aborts dense/textured color pages before acquiring a Metal/Vulkan GPU slot, uploading 8+ MB of
//! RGB pixels, or allocating full-frame index buffers.

use super::png_enc::{pack_4bit_indices, probe_contiguous_bands_l1};
use anyhow::Result;
use std::cell::RefCell;

struct BandMapScratch {
    lut555: Vec<u8>,
    lut_used: Vec<u16>,
    band_idx: Vec<u8>,
}

impl BandMapScratch {
    fn new() -> Self {
        Self {
            lut555: vec![0xFFu8; 32768],
            lut_used: Vec::with_capacity(2048),
            band_idx: Vec::new(),
        }
    }

    fn reset(&mut self) {
        for &cell in &self.lut_used {
            self.lut555[cell as usize] = 0xFF;
        }
        self.lut_used.clear();
    }
}

thread_local! {
    static BAND_MAP_SCRATCH: RefCell<BandMapScratch> = RefCell::new(BandMapScratch::new());
}

#[inline(always)]
fn rgb_y(rgb: [u8; 3]) -> u8 {
    ((77u32 * u32::from(rgb[0]) + 150 * u32::from(rgb[1]) + 29 * u32::from(rgb[2])) >> 8) as u8
}

/// Bit-exact nearest palette entry exploiting `sort_palette_perceptually`'s `(y >> 2)` ordering.
/// By Cauchy-Schwarz, `2*dr^2 + 4*dg^2 + 3*db^2 >= 7 * (|y - pal_y| - 4)^2`, pruning ~95% of
/// entries in O(log P + ~10) instead of scanning all 256 entries!
#[inline(always)]
pub(super) fn nearest_palette_idx_sorted(rgb: [u8; 3], pal: &[[u8; 3]], pal_y: &[u8]) -> u8 {
    let n = pal.len();
    if n <= 16 {
        let (mut best_i, mut best_d) = (0u8, i32::MAX);
        for (i, &c) in pal.iter().enumerate() {
            let (dr, dg, db) = (
                i32::from(rgb[0]) - i32::from(c[0]),
                i32::from(rgb[1]) - i32::from(c[1]),
                i32::from(rgb[2]) - i32::from(c[2]),
            );
            let d = 2 * dr * dr + 4 * dg * dg + 3 * db * db;
            if d < best_d {
                (best_d, best_i) = (d, i as u8);
            }
        }
        return best_i;
    }
    let y = rgb_y(rgb);
    let y_bucket = y >> 2;
    let pivot = pal_y.partition_point(|&py| (py >> 2) < y_bucket).min(n - 1);
    let mut best_i = pivot as u8;
    let c0 = pal[pivot];
    let (dr0, dg0, db0) = (
        i32::from(rgb[0]) - i32::from(c0[0]),
        i32::from(rgb[1]) - i32::from(c0[1]),
        i32::from(rgb[2]) - i32::from(c0[2]),
    );
    let mut best_d = 2 * dr0 * dr0 + 4 * dg0 * dg0 + 3 * db0 * db0;
    if best_d == 0 {
        return best_i;
    }

    let mut lo = pivot;
    while lo > 0 {
        lo -= 1;
        let dy_lo = i32::from(y.abs_diff(pal_y[lo]).saturating_sub(4));
        if 7 * dy_lo * dy_lo >= best_d {
            break;
        }
        let c = pal[lo];
        let (dr, dg, db) = (
            i32::from(rgb[0]) - i32::from(c[0]),
            i32::from(rgb[1]) - i32::from(c[1]),
            i32::from(rgb[2]) - i32::from(c[2]),
        );
        let d = 2 * dr * dr + 4 * dg * dg + 3 * db * db;
        if d < best_d {
            (best_d, best_i) = (d, lo as u8);
            if d == 0 {
                return best_i;
            }
        }
    }
    let mut hi = pivot + 1;
    while hi < n {
        let dy_lo = i32::from(y.abs_diff(pal_y[hi]).saturating_sub(4));
        if 7 * dy_lo * dy_lo >= best_d {
            break;
        }
        let c = pal[hi];
        let (dr, dg, db) = (
            i32::from(rgb[0]) - i32::from(c[0]),
            i32::from(rgb[1]) - i32::from(c[1]),
            i32::from(rgb[2]) - i32::from(c[2]),
        );
        let d = 2 * dr * dr + 4 * dg * dg + 3 * db * db;
        if d < best_d {
            (best_d, best_i) = (d, hi as u8);
            if d == 0 {
                return best_i;
            }
        }
        hi += 1;
    }
    best_i
}

/// Fast CPU exact-occupied-cell 5-5-5 LUT palette mapper + exact RGB squared-error sum.
pub(super) fn map_palette_cpu_lut(
    raw: &[u8],
    palette: &[[u8; 3]],
    occupied_cells: &[u16],
) -> (Vec<u8>, u64) {
    let mut pal_y = [0u8; 256];
    for (slot, &c) in pal_y.iter_mut().zip(palette.iter()) {
        *slot = rgb_y(c);
    }
    let py = &pal_y[..palette.len()];
    let mut lut = [0xFFu8; 32768];
    for &cell in occupied_cells {
        let r = (((cell >> 10) & 31) as u8) * 8 + 4;
        let g = (((cell >> 5) & 31) as u8) * 8 + 4;
        let b = ((cell & 31) as u8) * 8 + 4;
        lut[cell as usize] = nearest_palette_idx_sorted([r, g, b], palette, py);
    }
    let pixels = raw.as_chunks::<3>().0;
    let mut indices = vec![0u8; pixels.len()];
    let mut sq_sum: u64 = 0;
    for (dst, &px) in indices.iter_mut().zip(pixels.iter()) {
        let cell = ((usize::from(px[0] >> 3)) << 10)
            | ((usize::from(px[1] >> 3)) << 5)
            | usize::from(px[2] >> 3);
        let mut idx = lut[cell];
        if idx == 0xFF {
            idx = nearest_palette_idx_sorted(px, palette, py);
            lut[cell] = idx;
        }
        *dst = idx;
        let c = palette[idx as usize];
        let (dr, dg, db) = (
            px[0].abs_diff(c[0]) as u64,
            px[1].abs_diff(c[1]) as u64,
            px[2].abs_diff(c[2]) as u64,
        );
        sq_sum += dr * dr + dg * dg + db * db;
    }
    (indices, sq_sum)
}

/// Zero-GPU 6.25% 4-band pre-probe checking BOTH palette PSNR (`>= min_psnr_db - 1.5`) and
/// extrapolated `None@L1` deflate size against `budget` BEFORE uploading RGB to the GPU.
pub(super) fn probe_color_palette_bands_cpu(
    pixels: &[[u8; 3]],
    w: usize,
    h: usize,
    palette: &[[u8; 3]],
    min_psnr_db: f64,
    budget: usize,
) -> Result<bool> {
    let bh = (h / 64).max(4);
    let bands = [
        (0, bh.min(h)),
        (h / 4, (h / 4 + bh).min(h)),
        (h / 2, (h / 2 + bh).min(h)),
        ((h * 3) / 4, ((h * 3) / 4 + bh).min(h)),
    ];
    let sampled_rows: usize = bands.iter().map(|&(a, b)| b.saturating_sub(a)).sum();
    if sampled_rows == 0 || w == 0 {
        return Ok(true);
    }
    let mut pal_y = [0u8; 256];
    for (slot, &c) in pal_y.iter_mut().zip(palette.iter()) {
        *slot = rgb_y(c);
    }
    let py = &pal_y[..palette.len()];
    let band_px = sampled_rows.saturating_mul(w);
    BAND_MAP_SCRATCH.with(|cell| -> Result<bool> {
        let mut s = cell.borrow_mut();
        s.band_idx.resize(band_px, 0);
        let BandMapScratch {
            lut555,
            lut_used,
            band_idx,
        } = &mut *s;
        let mut sq_sum: u64 = 0;
        let mut out_row = 0usize;
        for &(y0, y1) in &bands {
            for y in y0..y1 {
                let src = &pixels[y * w..(y + 1) * w];
                let dst = &mut band_idx[out_row * w..(out_row + 1) * w];
                for (d, &px) in dst.iter_mut().zip(src.iter()) {
                    let c_idx = ((usize::from(px[0] >> 3)) << 10)
                        | ((usize::from(px[1] >> 3)) << 5)
                        | usize::from(px[2] >> 3);
                    let mut idx = lut555[c_idx];
                    if idx == 0xFF {
                        let cr = (((c_idx >> 10) & 31) as u8) * 8 + 4;
                        let cg = (((c_idx >> 5) & 31) as u8) * 8 + 4;
                        let cb = ((c_idx & 31) as u8) * 8 + 4;
                        idx = nearest_palette_idx_sorted([cr, cg, cb], palette, py);
                        lut555[c_idx] = idx;
                        lut_used.push(c_idx as u16);
                    }
                    *d = idx;
                    let c = palette[idx as usize];
                    let (dr, dg, db) = (
                        px[0].abs_diff(c[0]) as u64,
                        px[1].abs_diff(c[1]) as u64,
                        px[2].abs_diff(c[2]) as u64,
                    );
                    sq_sum += dr * dr + dg * dg + db * db;
                }
                out_row += 1;
            }
        }
        s.reset();

        let band_psnr = if sq_sum == 0 {
            99.0
        } else {
            10.0 * (255.0 * 255.0 / (sq_sum as f64 / (band_px as f64 * 3.0))).log10()
        };
        if band_psnr < min_psnr_db - 1.5 {
            return Ok(false);
        }
        if palette.len() <= 16 {
            let (packed4, rb) = pack_4bit_indices(&s.band_idx[..band_px], w, sampled_rows);
            probe_contiguous_bands_l1(&packed4, rb, sampled_rows, h, budget, 145)
        } else {
            probe_contiguous_bands_l1(&s.band_idx[..band_px], w, sampled_rows, h, budget, 135)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::images::png_enc::sort_palette_perceptually;

    #[test]
    fn nearest_palette_idx_sorted_matches_brute_force() {
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut next_u8 = || -> u8 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 56) as u8
        };
        let mut pal: Vec<[u8; 3]> = (0..256)
            .map(|_| [next_u8(), next_u8(), next_u8()])
            .collect();
        sort_palette_perceptually(&mut pal);
        let pal_y: Vec<u8> = pal.iter().map(|&c| rgb_y(c)).collect();
        let dist = |a: [u8; 3], b: [u8; 3]| -> i32 {
            let (dr, dg, db) = (
                i32::from(a[0]) - i32::from(b[0]),
                i32::from(a[1]) - i32::from(b[1]),
                i32::from(a[2]) - i32::from(b[2]),
            );
            2 * dr * dr + 4 * dg * dg + 3 * db * db
        };
        for _ in 0..2000 {
            let q = [next_u8(), next_u8(), next_u8()];
            let got = nearest_palette_idx_sorted(q, &pal, &pal_y) as usize;
            let best_d = pal.iter().map(|&c| dist(q, c)).min().unwrap();
            assert_eq!(dist(q, pal[got]), best_d, "suboptimal match for {q:?}");
        }
    }
}
