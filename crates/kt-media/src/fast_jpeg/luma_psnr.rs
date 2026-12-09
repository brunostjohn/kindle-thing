//! Luma block loading, whole-image FDCT cache, exact `zune-jpeg` PSNR oracle, and quality estimator.

use super::{
    fdct::{fdct_1block, fdct_4blocks_soa},
    idct::{dequant_4blocks_soa_fast, zune_idct_1block, zune_idct_4blocks_soa},
    rgb_simd::load_4rows_to_soa,
    tables::{QTable, luma_qtable, quantize_coeff},
    trellis::BlockProfile,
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
    let (bw, bh, full_bw, full_bh) = (w.div_ceil(8), h.div_ceil(8), w / 8, h / 8);
    out_fdct.resize(bw * bh, [0i16; 64]);
    out_const.resize(bw * bh, -1);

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
                    load_4rows_to_soa(
                        &row[base_x..base_x + 8],
                        &row[base_x + 8..base_x + 16],
                        &row[base_x + 16..base_x + 24],
                        &row[base_x + 24..base_x + 32],
                        &mut soa[r * 8..(r + 1) * 8],
                    );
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

pub(super) fn eval_luma_sq_sum_from_fdct(
    luma: &[u8],
    w: usize,
    h: usize,
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
    q: u8,
    max_sq: u64,
) -> u64 {
    eval_luma_sq_core(
        luma,
        w,
        h,
        fdct_blocks,
        const_vals,
        None,
        luma_qtable(q),
        max_sq,
        u64::MAX,
        0,
        1,
    )
    .0
}

#[allow(clippy::too_many_arguments)]
pub(super) fn eval_luma_weighted_sq_from_fdct(
    luma: &[u8],
    w: usize,
    h: usize,
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
    profiles: &[BlockProfile],
    qt: &QTable,
    max_unweighted_sq: u64,
    max_weighted_sq_q4: u64,
    row_start: usize,
    row_step: usize,
) -> (u64, u64) {
    eval_luma_sq_core(
        luma,
        w,
        h,
        fdct_blocks,
        const_vals,
        Some(profiles),
        qt,
        max_unweighted_sq,
        max_weighted_sq_q4,
        row_start,
        row_step,
    )
}

/// Bit-exact 4-block NEON `vld4_u8` squared-error diff between `luma[by..by+8, base_x..base_x+32]`
/// and interleaved `rec_px: &[[u8; 4]; 64]` (hardware 4-way deinterleave + `vmull_u8`!).
#[inline(always)]
fn diff_sq_4blocks_soa_fast(
    luma: &[u8],
    w: usize,
    by: usize,
    base_x: usize,
    rec_px: &[[u8; 4]; 64],
) -> (u32, u32, u32, u32) {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let mut a0 = vdupq_n_u32(0);
        let mut a1 = vdupq_n_u32(0);
        let mut a2 = vdupq_n_u32(0);
        let mut a3 = vdupq_n_u32(0);
        for r in 0..8usize {
            let sp = luma.as_ptr().add((by + r) * w + base_x);
            let rp = rec_px.as_ptr().add(r * 8) as *const u8;
            let rec = vld4_u8(rp);
            let d0 = vabd_u8(vld1_u8(sp), rec.0);
            let d1 = vabd_u8(vld1_u8(sp.add(8)), rec.1);
            let d2 = vabd_u8(vld1_u8(sp.add(16)), rec.2);
            let d3 = vabd_u8(vld1_u8(sp.add(24)), rec.3);
            a0 = vpadalq_u16(a0, vmull_u8(d0, d0));
            a1 = vpadalq_u16(a1, vmull_u8(d1, d1));
            a2 = vpadalq_u16(a2, vmull_u8(d2, d2));
            a3 = vpadalq_u16(a3, vmull_u8(d3, d3));
        }
        (
            vaddvq_u32(a0),
            vaddvq_u32(a1),
            vaddvq_u32(a2),
            vaddvq_u32(a3),
        )
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let (mut a0, mut a1, mut a2, mut a3) = (0u32, 0u32, 0u32, 0u32);
        for r in 0..8 {
            let src_row = &luma[(by + r) * w + base_x..];
            let o = r * 8;
            for c in 0..8 {
                let d0 = src_row[c].abs_diff(rec_px[o + c][0]) as u32;
                let d1 = src_row[8 + c].abs_diff(rec_px[o + c][1]) as u32;
                let d2 = src_row[16 + c].abs_diff(rec_px[o + c][2]) as u32;
                let d3 = src_row[24 + c].abs_diff(rec_px[o + c][3]) as u32;
                a0 += d0 * d0;
                a1 += d1 * d1;
                a2 += d2 * d2;
                a3 += d3 * d3;
            }
        }
        (a0, a1, a2, a3)
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_luma_sq_core(
    luma: &[u8],
    w: usize,
    h: usize,
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
    profiles: Option<&[BlockProfile]>,
    qt: &QTable,
    max_sq: u64,
    max_wsq_q4: u64,
    row_start: usize,
    row_step: usize,
) -> (u64, u64) {
    let (dc_recip, dc_corr, dc_step) = (qt.recip[0], qt.corr[0], i32::from(qt.raw[0]));
    let (bw, bh, full_bw, full_bh) = (w.div_ceil(8), h.div_ceil(8), w / 8, h / 8);
    let step = row_step.max(1);
    let (mut total_sq, mut total_wsq_q4) = (0u64, 0u64);

    for by_i in (row_start..bh).step_by(step) {
        let by = by_i * 8;
        let row_base = by_i * bw;
        let y_full = by_i < full_bh;
        let mut row_sq: u32 = 0;
        let mut row_wsq: u64 = 0;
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

                let (s0, s1, s2, s3) = if (c0 | c1 | c2 | c3) >= 0 {
                    let const_sq = |b: &[i16; 64], c: i16| -> u32 {
                        let dc = ((i32::from(quantize_coeff(i32::from(b[0]), dc_recip, dc_corr))
                            * dc_step
                            + 1028)
                            >> 3)
                            .clamp(0, 255) as u8;
                        let d = (c as u8).abs_diff(dc) as u32;
                        64 * d * d
                    };
                    (
                        const_sq(b0, c0),
                        const_sq(b1, c1),
                        const_sq(b2, c2),
                        const_sq(b3, c3),
                    )
                } else {
                    let mut deq = [[0i32; 4]; 64];
                    let ac_or = dequant_4blocks_soa_fast(b0, b1, b2, b3, qt, &mut deq);
                    let base_x = bx_i * 8;
                    if (ac_or[0] | ac_or[1] | ac_or[2] | ac_or[3]) == 0 {
                        let dc = [0, 1, 2, 3]
                            .map(|l| ((deq[0][l].wrapping_add(1028)) >> 3).clamp(0, 255) as u8);
                        diff_sq_4blocks_soa_fast(luma, w, by, base_x, &[dc; 64])
                    } else {
                        let mut rec_px = [[0u8; 4]; 64];
                        zune_idct_4blocks_soa(
                            &mut deq,
                            [ac_or[0] == 0, ac_or[1] == 0, ac_or[2] == 0, ac_or[3] == 0],
                            &mut rec_px,
                        );
                        diff_sq_4blocks_soa_fast(luma, w, by, base_x, &rec_px)
                    }
                };
                row_sq += s0 + s1 + s2 + s3;
                if let Some(profs) = profiles {
                    row_wsq += u64::from(s0) * u64::from(profs[row_base + bx_i].weight_q4)
                        + u64::from(s1) * u64::from(profs[row_base + bx_i + 1].weight_q4)
                        + u64::from(s2) * u64::from(profs[row_base + bx_i + 2].weight_q4)
                        + u64::from(s3) * u64::from(profs[row_base + bx_i + 3].weight_q4);
                }
                bx_i += 4;
            }
        }

        while bx_i < bw {
            let cv = const_vals[row_base + bx_i];
            let blk = &fdct_blocks[row_base + bx_i];
            let b_sq = if cv >= 0 {
                let dc = ((i32::from(quantize_coeff(i32::from(blk[0]), dc_recip, dc_corr))
                    * dc_step
                    + 1028)
                    >> 3)
                    .clamp(0, 255) as u8;
                let d = (cv as u8).abs_diff(dc) as u32;
                64 * d * d
            } else {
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
                let mut acc = 0u32;
                for r in 0..valid_h {
                    let src_row = &luma[(by + r) * w + bx..(by + r) * w + bx + valid_w];
                    let rec_row = &rec_px[r * 8..r * 8 + valid_w];
                    for (&a, &b) in src_row.iter().zip(rec_row.iter()) {
                        let d = a.abs_diff(b) as u32;
                        acc += d * d;
                    }
                }
                acc
            };
            row_sq += b_sq;
            if let Some(profs) = profiles {
                row_wsq += u64::from(b_sq) * u64::from(profs[row_base + bx_i].weight_q4);
            }
            bx_i += 1;
        }
        total_sq += u64::from(row_sq);
        total_wsq_q4 += row_wsq;
        if total_sq > max_sq || total_wsq_q4 > max_wsq_q4 {
            return (total_sq, total_wsq_q4);
        }
    }

    (total_sq, total_wsq_q4)
}

#[inline]
pub(super) fn psnr_from_sq_sum(sq_sum: u64, count: usize) -> f64 {
    if count == 0 || sq_sum == 0 {
        return 99.0;
    }
    10.0 * (255.0 * 255.0 / (sq_sum as f64 / count as f64)).log10()
}
