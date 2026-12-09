//! Fast GPU/SIMD Indexed Color Palette PNG (`color_type=3`, 4-bit / 8-bit `PLTE`) encoder for
//! cel-shaded Western comics, webtoons, manhwa, and graphic color pages.

use super::{
    color_png_map::{map_palette_cpu_lut, probe_color_palette_bands_cpu},
    png_enc::{encode_packed_png_bounded, pack_4bit_indices, sort_palette_perceptually},
};
use anyhow::Result;
use image::RgbImage;
use kt_core::settings::SmartCompressionProfile;
use std::cell::RefCell;

struct ColorPngScratch {
    hist_cnt: Vec<u32>,
    hist_r: Vec<u64>,
    hist_g: Vec<u64>,
    hist_b: Vec<u64>,
    occupied_cells: Vec<u16>,
    bins: Vec<ColorBin>,
    exact_keys: [u32; 512],
    exact_used: Vec<u16>,
    counts: Vec<u32>,
}

impl ColorPngScratch {
    fn new() -> Self {
        Self {
            hist_cnt: vec![0u32; 32768],
            hist_r: vec![0u64; 32768],
            hist_g: vec![0u64; 32768],
            hist_b: vec![0u64; 32768],
            occupied_cells: Vec::with_capacity(2048),
            bins: Vec::with_capacity(2048),
            exact_keys: [u32::MAX; 512],
            exact_used: Vec::with_capacity(260),
            counts: Vec::with_capacity(2048),
        }
    }

    fn reset(&mut self) {
        for &c in &self.occupied_cells {
            let i = c as usize;
            (
                self.hist_cnt[i],
                self.hist_r[i],
                self.hist_g[i],
                self.hist_b[i],
            ) = (0, 0, 0, 0);
        }
        self.occupied_cells.clear();
        self.bins.clear();
        for &slot in &self.exact_used {
            self.exact_keys[slot as usize] = u32::MAX;
        }
        self.exact_used.clear();
        self.counts.clear();
    }
}

thread_local! {
    static COLOR_PNG_SCRATCH: RefCell<ColorPngScratch> = RefCell::new(ColorPngScratch::new());
}

#[derive(Clone, Copy)]
struct ColorBin {
    r_sum: u64,
    g_sum: u64,
    b_sum: u64,
    count: u32,
    r: u8,
    g: u8,
    b: u8,
}

#[derive(Clone, Copy)]
struct CutBox {
    start: usize,
    end: usize,
    /// Perceptual variance-weighted split priority (higher splits first).
    priority: u64,
    split_axis: u8,
}

impl CutBox {
    fn from_slice(bins: &[ColorBin], start: usize, end: usize) -> Self {
        if end <= start + 1 {
            return Self {
                start,
                end,
                priority: 0,
                split_axis: 0,
            };
        }
        let (mut r_min, mut r_max) = (255u8, 0u8);
        let (mut g_min, mut g_max) = (255u8, 0u8);
        let (mut b_min, mut b_max) = (255u8, 0u8);
        let mut total_w = 0u64;
        for b in &bins[start..end] {
            (r_min, r_max) = (r_min.min(b.r), r_max.max(b.r));
            (g_min, g_max) = (g_min.min(b.g), g_max.max(b.g));
            (b_min, b_max) = (b_min.min(b.b), b_max.max(b.b));
            total_w += u64::from(b.count);
        }
        let (dr, dg, db) = (
            u64::from(r_max - r_min) * 2,
            u64::from(g_max - g_min) * 4,
            u64::from(b_max - b_min) * 3,
        );
        let (split_axis, max_span) = if dg >= dr && dg >= db {
            (1u8, dg)
        } else if db >= dr {
            (2u8, db)
        } else {
            (0u8, dr)
        };
        let priority = if max_span == 0 {
            0
        } else {
            max_span * max_span * (total_w.isqrt().max(1))
        };
        Self {
            start,
            end,
            priority,
            split_axis,
        }
    }
}

/// Encode a cel-shaded / flat-colored RGB page as a crisp 4-bit or 8-bit Indexed `PLTE` PNG.
pub fn try_encode_color_palette_png(rgb: &RgbImage) -> Result<Option<Vec<u8>>> {
    try_encode_color_palette_png_for_profile(rgb, false, SmartCompressionProfile::Crisp)
}

/// Kaleido-3–calibrated Indexed `PLTE` PNG encoder reserving occupied 16-level neutral Carta grays.
pub fn try_encode_color_palette_png_for_profile(
    rgb: &RgbImage,
    kaleido_3: bool,
    profile: SmartCompressionProfile,
) -> Result<Option<Vec<u8>>> {
    try_encode_color_palette_png_bounded(rgb, kaleido_3, profile, None)
}

/// Budget-bounded Indexed `PLTE` PNG encoder with 2D color-transition & L1 deflate early abort.
pub(super) fn try_encode_color_palette_png_bounded(
    rgb: &RgbImage,
    kaleido_3: bool,
    profile: SmartCompressionProfile,
    max_target_bytes: Option<usize>,
) -> Result<Option<Vec<u8>>> {
    let (max_cells_98, min_psnr_db) = if kaleido_3 {
        match profile {
            SmartCompressionProfile::Crisp => (2200usize, 36.0f64),
            SmartCompressionProfile::Default => (2800usize, 33.8f64),
            SmartCompressionProfile::Compact => (3200usize, 32.0f64),
        }
    } else {
        (2200usize, 36.0f64)
    };
    let (width, height) = rgb.dimensions();
    let (w, h) = (width as usize, height as usize);
    let px_count = w.saturating_mul(h);
    if px_count == 0 {
        return Ok(None);
    }
    let pixels = rgb.as_raw().as_chunks::<3>().0;
    let raw = rgb.as_raw();

    let (palette, occupied_copy): (Vec<[u8; 3]>, Vec<u16>) = COLOR_PNG_SCRATCH.with(|cell| {
        let mut s = cell.borrow_mut();
        let ColorPngScratch {
            hist_cnt,
            hist_r,
            hist_g,
            hist_b,
            occupied_cells,
            bins,
            exact_keys,
            exact_used,
            counts,
        } = &mut *s;

        let (row_step, col_step) = if px_count > 900_000 {
            (4usize, 2usize)
        } else if px_count > 400_000 {
            (2usize, 1usize)
        } else {
            (1usize, 1usize)
        };
        let sample_stride_area = (row_step * col_step) as u64;
        let mut exact_overflow = row_step > 1;
        let mut sampled_total: u64 = 0;
        let mut both_changed: u64 = 0;
        let (mut has_pure_black, mut has_pure_white) = (false, false);
        let mut neutral_carta_mask: u16 = 0;

        #[inline(always)]
        fn cell555(px: [u8; 3]) -> usize {
            ((usize::from(px[0] >> 3)) << 10)
                | ((usize::from(px[1] >> 3)) << 5)
                | usize::from(px[2] >> 3)
        }

        for y in (0..h).step_by(row_step) {
            let row = &pixels[y * w..(y + 1) * w];
            let up_row = if y > 0 {
                Some(&pixels[(y - 1) * w..y * w])
            } else {
                None
            };
            let mut prev_c = usize::MAX;
            let mut x = 0usize;
            while x < w {
                let px = row[x];
                sampled_total += 1;
                if px[0] <= 8 && px[1] <= 8 && px[2] <= 8 {
                    has_pure_black = true;
                } else if px[0] >= 247 && px[1] >= 247 && px[2] >= 247 {
                    has_pure_white = true;
                } else if kaleido_3 && px[0].abs_diff(px[1]) <= 3 && px[1].abs_diff(px[2]) <= 3 {
                    let lv = ((u16::from(px[1]) * 15 + 127) / 255).min(15);
                    neutral_carta_mask |= 1u16 << lv;
                }
                let c_idx = cell555(px);
                if c_idx != prev_c {
                    if let Some(ur) = up_row
                        && cell555(ur[x]) != c_idx
                    {
                        both_changed += 1;
                    }
                    prev_c = c_idx;
                }
                if hist_cnt[c_idx] == 0 {
                    occupied_cells.push(c_idx as u16);
                }
                hist_cnt[c_idx] += 1;
                hist_r[c_idx] += u64::from(px[0]);
                hist_g[c_idx] += u64::from(px[1]);
                hist_b[c_idx] += u64::from(px[2]);
                if !exact_overflow {
                    let rgb24 =
                        (u32::from(px[0]) << 16) | (u32::from(px[1]) << 8) | u32::from(px[2]);
                    let mut slot = ((rgb24.wrapping_mul(0x9E37_79B1)) >> 23) as usize & 511;
                    loop {
                        let k = exact_keys[slot];
                        if k == rgb24 {
                            break;
                        }
                        if k == u32::MAX {
                            exact_keys[slot] = rgb24;
                            exact_used.push(slot as u16);
                            if exact_used.len() > 256 {
                                exact_overflow = true;
                            }
                            break;
                        }
                        slot = (slot + 1) & 511;
                    }
                }
                x += col_step;
            }
        }

        if exact_overflow {
            // Fast 2D texture entropy rejection BEFORE Median-Cut & GPU palette mapping:
            // on 8-bit PLTE PNGs (>128 cells), pixels differing from BOTH left and above 5-5-5
            // cells cost empirically >= 0.55 bytes/px even with Paeth/Adaptive + L6 deflate.
            if let Some(budget) = max_target_bytes
                && occupied_cells.len() > 128
                && (both_changed.saturating_mul(sample_stride_area) * 52) / 100 > budget as u64
            {
                s.reset();
                return (Vec::new(), Vec::new());
            }
            counts.extend(occupied_cells.iter().map(|&c| hist_cnt[c as usize]));
            counts.sort_unstable_by(|a, b| b.cmp(a));
            let target_98 = (sampled_total * 98) / 100;
            let (mut acc, mut cells_for_98) = (0u64, 0usize);
            for &c in counts.iter() {
                acc += u64::from(c);
                cells_for_98 += 1;
                if acc >= target_98 {
                    break;
                }
            }
            if cells_for_98 > max_cells_98
                || max_target_bytes.is_some_and(|budget| {
                    occupied_cells.len() > 128
                        && cells_for_98 > 400
                        && (both_changed.saturating_mul(sample_stride_area) * 68) / 100
                            > budget as u64
                })
            {
                s.reset();
                return (Vec::new(), Vec::new());
            }
        }

        let pal: Vec<[u8; 3]> = if !exact_overflow && row_step == 1 && !exact_used.is_empty() {
            exact_used
                .iter()
                .map(|&slot| {
                    let k = exact_keys[slot as usize];
                    [
                        ((k >> 16) & 0xFF) as u8,
                        ((k >> 8) & 0xFF) as u8,
                        (k & 0xFF) as u8,
                    ]
                })
                .collect()
        } else {
            bins.extend(occupied_cells.iter().map(|&c| {
                let (ci, cnt) = (c as usize, hist_cnt[c as usize]);
                let c64 = u64::from(cnt);
                ColorBin {
                    r_sum: hist_r[ci],
                    g_sum: hist_g[ci],
                    b_sum: hist_b[ci],
                    count: cnt,
                    r: (hist_r[ci] / c64) as u8,
                    g: (hist_g[ci] / c64) as u8,
                    b: (hist_b[ci] / c64) as u8,
                }
            }));
            let reserved = if kaleido_3 {
                (neutral_carta_mask & 0x7FFE).count_ones() as usize
            } else {
                0
            };
            let target_colors = if bins.len() <= 16 {
                16
            } else {
                254usize.saturating_sub(reserved).max(192)
            };
            let mut boxes = vec![CutBox::from_slice(bins, 0, bins.len())];
            while boxes.len() < target_colors {
                let Some((best_idx, best_box)) = boxes
                    .iter()
                    .enumerate()
                    .max_by_key(|(_, b)| b.priority)
                    .map(|(i, &b)| (i, b))
                else {
                    break;
                };
                if best_box.priority == 0 || best_box.end <= best_box.start + 1 {
                    break;
                }
                let slice = &mut bins[best_box.start..best_box.end];
                match best_box.split_axis {
                    0 => slice.sort_unstable_by_key(|b| b.r),
                    1 => slice.sort_unstable_by_key(|b| b.g),
                    _ => slice.sort_unstable_by_key(|b| b.b),
                }
                let half_w: u64 = slice.iter().map(|b| u64::from(b.count)).sum::<u64>() / 2;
                let (mut acc_w, mut split_rel) = (0u64, 1usize);
                for (i, b) in slice.iter().enumerate() {
                    acc_w += u64::from(b.count);
                    if acc_w >= half_w {
                        split_rel = (i + 1).clamp(1, slice.len() - 1);
                        break;
                    }
                }
                let mid = best_box.start + split_rel;
                boxes[best_idx] = CutBox::from_slice(bins, best_box.start, mid);
                boxes.push(CutBox::from_slice(bins, mid, best_box.end));
            }

            let mut pal = Vec::with_capacity(boxes.len() + 16);
            for bx in boxes {
                let (mut rs, mut gs, mut bs, mut wsum) = (0u64, 0u64, 0u64, 0u64);
                for b in &bins[bx.start..bx.end] {
                    (rs, gs, bs, wsum) = (
                        rs + b.r_sum,
                        gs + b.g_sum,
                        bs + b.b_sum,
                        wsum + u64::from(b.count),
                    );
                }
                if let Some(r_avg) = (rs + wsum / 2).checked_div(wsum) {
                    pal.push([
                        r_avg.min(255) as u8,
                        ((gs + wsum / 2) / wsum).min(255) as u8,
                        ((bs + wsum / 2) / wsum).min(255) as u8,
                    ]);
                }
            }
            if has_pure_black && pal.len() < 256 {
                pal.push([0, 0, 0]);
            }
            if has_pure_white && pal.len() < 256 {
                pal.push([255, 255, 255]);
            }
            if kaleido_3 {
                for lv in 1..15u8 {
                    if (neutral_carta_mask & (1u16 << lv)) != 0 && pal.len() < 256 {
                        pal.push([lv * 17; 3]);
                    }
                }
            }
            pal
        };

        let occ = occupied_cells.clone();
        s.reset();
        (pal, occ)
    });
    let mut palette = palette;
    if palette.is_empty() {
        return Ok(None);
    }
    sort_palette_perceptually(&mut palette);
    palette.truncate(256);

    // Zero-GPU 12.5% 4-band pre-probe: rejects dense textured pages (low PSNR or L1 > budget)
    // BEFORE acquiring a GPU slot, uploading 8+ MB of RGB, or mapping the remaining 87.5% of rows!
    let mut already_band_probed = false;
    if let Some(budget) = max_target_bytes
        && h >= 256
        && px_count >= 256 * 1024
    {
        if !probe_color_palette_bands_cpu(pixels, w, h, &palette, min_psnr_db, budget)? {
            return Ok(None);
        }
        already_band_probed = true;
    }

    let (indices, sq_sum) = crate::gpu::try_palette_map_rgb_gpu(raw, width, height, &palette)
        .unwrap_or_else(|| map_palette_cpu_lut(raw, &palette, &occupied_copy));
    let psnr = if sq_sum == 0 {
        99.0
    } else {
        10.0 * (255.0 * 255.0 / (sq_sum as f64 / (px_count as f64 * 3.0))).log10()
    };
    if psnr < min_psnr_db {
        return Ok(None);
    }

    let (bd, packed_ref, rb): (u8, Vec<u8>, usize) = if palette.len() <= 16 {
        let (p4, r) = pack_4bit_indices(&indices, w, h);
        (4, p4, r)
    } else {
        (8, indices, w)
    };
    encode_packed_png_bounded(
        width,
        height,
        bd,
        Some(&palette),
        &packed_ref,
        rb,
        max_target_bytes,
        already_band_probed,
    )
}
