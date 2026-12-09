//! Luma block loading, whole-image FDCT cache, exact `zune-jpeg` PSNR oracle, and quality estimator.

use super::{
    fdct::{fdct_1block, fdct_4blocks_soa},
    idct::{zune_idct_1block, zune_idct_4blocks_soa},
    tables::{luma_qtable, quantize_coeff},
};
use std::cell::RefCell;

#[inline]
pub(super) fn load_luma_block_interior(
    luma: &[u8],
    stride: usize,
    bx: usize,
    by: usize,
) -> [i16; 64] {
    let mut blk = [0i16; 64];
    for r in 0..8 {
        let row = &luma[(by + r) * stride + bx..(by + r) * stride + bx + 8];
        let o = r * 8;
        for c in 0..8 {
            blk[o + c] = i16::from(row[c]) - 128;
        }
    }
    blk
}

#[inline]
fn load_luma_block_clamped(luma: &[u8], w: usize, h: usize, bx: usize, by: usize) -> [i16; 64] {
    let mut blk = [0i16; 64];
    for r in 0..8 {
        let sy = (by + r).min(h - 1);
        let row = &luma[sy * w..(sy + 1) * w];
        let o = r * 8;
        for c in 0..8 {
            let sx = (bx + c).min(w - 1);
            blk[o + c] = i16::from(row[sx]) - 128;
        }
    }
    blk
}

/// Branchless 8×`u64` SWAR test checking whether all 64 pixels in an interior 8×8 block share
/// the exact same luma byte `v`. Constant blocks have exact `fdct[0] = (v - 128) * 64` and all
/// 63 AC coefficients strictly `0`, letting FDCT, IDCT, PSNR, and Huffman skip 98% of their work.
#[inline(always)]
fn interior_block_const_val(luma: &[u8], stride: usize, bx: usize, by: usize) -> i16 {
    let base = by * stride + bx;
    let first = luma[base];
    let splat = u64::from_ne_bytes([first; 8]);
    let mut diff = 0u64;
    for r in 0..8 {
        let off = base + r * stride;
        let word = u64::from_ne_bytes(luma[off..off + 8].try_into().unwrap());
        diff |= word ^ splat;
    }
    if diff == 0 { i16::from(first) } else { -1 }
}

pub(super) struct LumaFastScratch {
    pub(super) fdct_blocks: Vec<[i16; 64]>,
    pub(super) const_vals: Vec<i16>,
    pub(super) zz_blocks: Vec<[i16; 64]>,
    pub(super) last_nz: Vec<u8>,
}

thread_local! {
    pub(super) static LUMA_FAST_SCRATCH: RefCell<LumaFastScratch> = const {
        RefCell::new(LumaFastScratch {
            fdct_blocks: Vec::new(),
            const_vals: Vec::new(),
            zz_blocks: Vec::new(),
            last_nz: Vec::new(),
        })
    };
}

/// Compute exact `jpeg-encoder` FDCT for every 8×8 block of a grayscale image into `out_fdct`,
/// skipping FDCT completely on constant 8×8 interior blocks (`out_const[b] >= 0`).
pub(super) fn compute_all_luma_fdct(
    luma: &[u8],
    w: usize,
    h: usize,
    out_fdct: &mut Vec<[i16; 64]>,
    out_const: &mut Vec<i16>,
) {
    let bw = w.div_ceil(8);
    let bh = h.div_ceil(8);
    let total = bw * bh;
    out_fdct.resize(total, [0i16; 64]);
    out_const.resize(total, -1);

    let full_bw = w / 8;
    let full_bh = h / 8;

    for by_i in 0..bh {
        let by = by_i * 8;
        let row_base = by_i * bw;
        let y_full = by_i < full_bh;

        let mut bx_i = 0usize;
        if y_full {
            while bx_i + 4 <= full_bw {
                let base_x = bx_i * 8;
                let c0 = interior_block_const_val(luma, w, base_x, by);
                let c1 = interior_block_const_val(luma, w, base_x + 8, by);
                let c2 = interior_block_const_val(luma, w, base_x + 16, by);
                let c3 = interior_block_const_val(luma, w, base_x + 24, by);
                out_const[row_base + bx_i] = c0;
                out_const[row_base + bx_i + 1] = c1;
                out_const[row_base + bx_i + 2] = c2;
                out_const[row_base + bx_i + 3] = c3;

                if (c0 | c1 | c2 | c3) >= 0 {
                    // All 4 blocks are constant: exact FDCT DC = (v - 128) * 64, all AC = 0!
                    let vals = [c0, c1, c2, c3];
                    for (l, &v) in vals.iter().enumerate() {
                        let dst = &mut out_fdct[row_base + bx_i + l];
                        dst.fill(0);
                        dst[0] = (v - 128) * 64;
                    }
                    bx_i += 4;
                    continue;
                }

                let mut soa = [[0i32; 4]; 64];
                for r in 0..8 {
                    let row = &luma[(by + r) * w..];
                    let o = r * 8;
                    for c in 0..8 {
                        soa[o + c] = [
                            i32::from(row[base_x + c]) - 128,
                            i32::from(row[base_x + 8 + c]) - 128,
                            i32::from(row[base_x + 16 + c]) - 128,
                            i32::from(row[base_x + 24 + c]) - 128,
                        ];
                    }
                }
                fdct_4blocks_soa(&mut soa);
                for l in 0..4 {
                    let dst = &mut out_fdct[row_base + bx_i + l];
                    for k in 0..64 {
                        dst[k] = soa[k][l] as i16;
                    }
                }
                bx_i += 4;
            }
        }

        while bx_i < bw {
            if y_full && bx_i < full_bw {
                let cv = interior_block_const_val(luma, w, bx_i * 8, by);
                out_const[row_base + bx_i] = cv;
                if cv >= 0 {
                    let dst = &mut out_fdct[row_base + bx_i];
                    dst.fill(0);
                    dst[0] = (cv - 128) * 64;
                    bx_i += 1;
                    continue;
                }
                let mut blk = load_luma_block_interior(luma, w, bx_i * 8, by);
                fdct_1block(&mut blk);
                out_fdct[row_base + bx_i] = blk;
            } else {
                out_const[row_base + bx_i] = -1;
                let mut blk = load_luma_block_clamped(luma, w, h, bx_i * 8, by);
                fdct_1block(&mut blk);
                out_fdct[row_base + bx_i] = blk;
            }
            bx_i += 1;
        }
    }
}

/// Conservative upper bound on `sq_sum` above which `psnr_from_sq_sum(sq, count) < target_db`
/// is mathematically guaranteed. Passing this as `max_sq` lets failing quality probes exit early
/// while returning the 100% exact `sq_sum` for every quality that meets or exceeds `target_db`.
#[inline]
pub(super) fn max_sq_for_psnr(count: usize, target_db: f64) -> u64 {
    if count == 0 {
        return 0;
    }
    let max_mse = (255.0 * 255.0) / 10.0f64.powf(target_db / 10.0);
    ((count as f64) * max_mse).ceil() as u64 + 1
}

/// Evaluate the **exact** `zune-jpeg` decoded squared-error sum (`u64`) for a given quality `q`
/// from precomputed `fdct_blocks` (zero Huffman encode, zero Huffman decode, bit-exact `sq_sum`),
/// aborting early if `total_sq` strictly exceeds `max_sq`.
pub(super) fn eval_luma_sq_sum_from_fdct(
    luma: &[u8],
    w: usize,
    h: usize,
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
    q: u8,
    max_sq: u64,
) -> u64 {
    let qt = luma_qtable(q);
    let dc_recip = qt.recip[0];
    let dc_corr = qt.corr[0];
    let dc_step = i32::from(qt.raw[0]);
    let bw = w.div_ceil(8);
    let bh = h.div_ceil(8);
    let full_bw = w / 8;
    let full_bh = h / 8;

    let mut total_sq: u64 = 0;

    for by_i in 0..bh {
        let by = by_i * 8;
        let row_base = by_i * bw;
        let y_full = by_i < full_bh;
        let mut row_sq: u32 = 0;
        let mut bx_i = 0usize;

        if y_full {
            while bx_i + 4 <= full_bw {
                let c0 = const_vals[row_base + bx_i];
                let c1 = const_vals[row_base + bx_i + 1];
                let c2 = const_vals[row_base + bx_i + 2];
                let c3 = const_vals[row_base + bx_i + 3];
                let b0 = &fdct_blocks[row_base + bx_i];
                let b1 = &fdct_blocks[row_base + bx_i + 1];
                let b2 = &fdct_blocks[row_base + bx_i + 2];
                let b3 = &fdct_blocks[row_base + bx_i + 3];

                if (c0 | c1 | c2 | c3) >= 0 {
                    let dc0 = ((i32::from(quantize_coeff(i32::from(b0[0]), dc_recip, dc_corr))
                        * dc_step
                        + 1028)
                        >> 3)
                        .clamp(0, 255) as u8;
                    let dc1 = ((i32::from(quantize_coeff(i32::from(b1[0]), dc_recip, dc_corr))
                        * dc_step
                        + 1028)
                        >> 3)
                        .clamp(0, 255) as u8;
                    let dc2 = ((i32::from(quantize_coeff(i32::from(b2[0]), dc_recip, dc_corr))
                        * dc_step
                        + 1028)
                        >> 3)
                        .clamp(0, 255) as u8;
                    let dc3 = ((i32::from(quantize_coeff(i32::from(b3[0]), dc_recip, dc_corr))
                        * dc_step
                        + 1028)
                        >> 3)
                        .clamp(0, 255) as u8;
                    let d0 = (c0 as u8).abs_diff(dc0) as u32;
                    let d1 = (c1 as u8).abs_diff(dc1) as u32;
                    let d2 = (c2 as u8).abs_diff(dc2) as u32;
                    let d3 = (c3 as u8).abs_diff(dc3) as u32;
                    row_sq += 64 * (d0 * d0 + d1 * d1 + d2 * d2 + d3 * d3);
                    bx_i += 4;
                    continue;
                }

                let mut deq = [[0i32; 4]; 64];
                let mut ac_or = [0i32; 4];
                for k in 0..64 {
                    let rec = qt.recip[k];
                    let cor = qt.corr[k];
                    let step = i32::from(qt.raw[k]);
                    let q0 = i32::from(quantize_coeff(i32::from(b0[k]), rec, cor)) * step;
                    let q1 = i32::from(quantize_coeff(i32::from(b1[k]), rec, cor)) * step;
                    let q2 = i32::from(quantize_coeff(i32::from(b2[k]), rec, cor)) * step;
                    let q3 = i32::from(quantize_coeff(i32::from(b3[k]), rec, cor)) * step;
                    deq[k] = [q0, q1, q2, q3];
                    if k > 0 {
                        ac_or[0] |= q0;
                        ac_or[1] |= q1;
                        ac_or[2] |= q2;
                        ac_or[3] |= q3;
                    }
                }

                let base_x = bx_i * 8;
                if (ac_or[0] | ac_or[1] | ac_or[2] | ac_or[3]) == 0 {
                    let dc0 = ((deq[0][0].wrapping_add(1028)) >> 3).clamp(0, 255) as u8;
                    let dc1 = ((deq[0][1].wrapping_add(1028)) >> 3).clamp(0, 255) as u8;
                    let dc2 = ((deq[0][2].wrapping_add(1028)) >> 3).clamp(0, 255) as u8;
                    let dc3 = ((deq[0][3].wrapping_add(1028)) >> 3).clamp(0, 255) as u8;
                    for r in 0..8 {
                        let src_row = &luma[(by + r) * w + base_x..];
                        for c in 0..8 {
                            let d0 = src_row[c].abs_diff(dc0) as u32;
                            let d1 = src_row[8 + c].abs_diff(dc1) as u32;
                            let d2 = src_row[16 + c].abs_diff(dc2) as u32;
                            let d3 = src_row[24 + c].abs_diff(dc3) as u32;
                            row_sq += d0 * d0 + d1 * d1 + d2 * d2 + d3 * d3;
                        }
                    }
                    bx_i += 4;
                    continue;
                }

                let mut rec_px = [[0u8; 4]; 64];
                zune_idct_4blocks_soa(
                    &mut deq,
                    [ac_or[0] == 0, ac_or[1] == 0, ac_or[2] == 0, ac_or[3] == 0],
                    &mut rec_px,
                );

                for r in 0..8 {
                    let src_row = &luma[(by + r) * w + base_x..];
                    let o = r * 8;
                    for c in 0..8 {
                        let d0 = src_row[c].abs_diff(rec_px[o + c][0]) as u32;
                        let d1 = src_row[8 + c].abs_diff(rec_px[o + c][1]) as u32;
                        let d2 = src_row[16 + c].abs_diff(rec_px[o + c][2]) as u32;
                        let d3 = src_row[24 + c].abs_diff(rec_px[o + c][3]) as u32;
                        row_sq += d0 * d0 + d1 * d1 + d2 * d2 + d3 * d3;
                    }
                }
                bx_i += 4;
            }
        }

        while bx_i < bw {
            let cv = const_vals[row_base + bx_i];
            let blk = &fdct_blocks[row_base + bx_i];
            if cv >= 0 {
                let dc = ((i32::from(quantize_coeff(i32::from(blk[0]), dc_recip, dc_corr))
                    * dc_step
                    + 1028)
                    >> 3)
                    .clamp(0, 255) as u8;
                let d = (cv as u8).abs_diff(dc) as u32;
                row_sq += 64 * d * d;
                bx_i += 1;
                continue;
            }
            let mut deq = [0i32; 64];
            for k in 0..64 {
                let qv = quantize_coeff(i32::from(blk[k]), qt.recip[k], qt.corr[k]);
                deq[k] = i32::from(qv) * i32::from(qt.raw[k]);
            }
            let mut rec_px = [0u8; 64];
            zune_idct_1block(&mut deq, &mut rec_px);

            let bx = bx_i * 8;
            let valid_h = (h - by).min(8);
            let valid_w = (w - bx).min(8);
            for r in 0..valid_h {
                let src_row = &luma[(by + r) * w + bx..(by + r) * w + bx + valid_w];
                let rec_row = &rec_px[r * 8..r * 8 + valid_w];
                for (&a, &b) in src_row.iter().zip(rec_row.iter()) {
                    let d = a.abs_diff(b) as u32;
                    row_sq += d * d;
                }
            }
            bx_i += 1;
        }
        total_sq += u64::from(row_sq);
        if total_sq > max_sq {
            return total_sq;
        }
    }

    total_sq
}

#[inline]
pub(super) fn psnr_from_sq_sum(sq_sum: u64, count: usize) -> f64 {
    if count == 0 || sq_sum == 0 {
        return 99.0;
    }
    let mse = sq_sum as f64 / count as f64;
    10.0 * (255.0 * 255.0 / mse).log10()
}

/// Fast sampled exact-`zune_idct_1block` quality predictor operating directly on already-computed
/// `fdct` blocks (O(1) on constant blocks; exact integer IDCT + `[0, 255]` clamping on active
/// blocks). Samples up to 384 evenly spaced interior 8×8 blocks (~0.08 ms), typically hitting
/// the exact full-page `q*` or `q* ± 1` so full-page verification needs only ~2 probes.
pub(super) fn estimate_q_from_fdct(
    luma: &[u8],
    w: usize,
    h: usize,
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
) -> u8 {
    let bw = w.div_ceil(8);
    let full_bw = w / 8;
    let full_bh = h / 8;
    let n_full = full_bw * full_bh;
    if n_full == 0 {
        return 71;
    }
    const TARGET_SAMPLES: usize = 384;
    let step = (n_full / TARGET_SAMPLES).max(1);
    let mut lo: u8 = 58;
    let mut hi: u8 = 84;
    let mut est: u8 = 84;

    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let qt = luma_qtable(mid);
        let dc_recip = qt.recip[0];
        let dc_corr = qt.corr[0];
        let dc_step = i32::from(qt.raw[0]);

        let mut sq_err = 0u64;
        let mut sampled = 0usize;
        let mut idx = 0usize;
        while idx < n_full && sampled < TARGET_SAMPLES {
            let by_i = idx / full_bw;
            let bx_i = idx % full_bw;
            let b_idx = by_i * bw + bx_i;
            let cv = const_vals[b_idx];
            let blk = &fdct_blocks[b_idx];
            if cv >= 0 {
                let dc = ((i32::from(quantize_coeff(i32::from(blk[0]), dc_recip, dc_corr))
                    * dc_step
                    + 1028)
                    >> 3)
                    .clamp(0, 255) as u8;
                let d = (cv as u8).abs_diff(dc) as u64;
                sq_err += 64 * d * d;
            } else {
                let mut deq = [0i32; 64];
                for k in 0..64 {
                    deq[k] = i32::from(quantize_coeff(i32::from(blk[k]), qt.recip[k], qt.corr[k]))
                        * i32::from(qt.raw[k]);
                }
                let mut rec_px = [0u8; 64];
                zune_idct_1block(&mut deq, &mut rec_px);
                let bx = bx_i * 8;
                let by = by_i * 8;
                let mut b_sq = 0u32;
                for r in 0..8 {
                    let src_row = &luma[(by + r) * w + bx..(by + r) * w + bx + 8];
                    let rec_row = &rec_px[r * 8..r * 8 + 8];
                    for c in 0..8 {
                        let d = src_row[c].abs_diff(rec_row[c]) as u32;
                        b_sq += d * d;
                    }
                }
                sq_err += u64::from(b_sq);
            }
            sampled += 1;
            idx += step;
        }
        let psnr = psnr_from_sq_sum(sq_err, sampled * 64);
        if psnr >= 34.5 {
            est = mid;
            hi = mid - 1;
        } else {
            lo = mid + 1;
        }
    }
    est
}
