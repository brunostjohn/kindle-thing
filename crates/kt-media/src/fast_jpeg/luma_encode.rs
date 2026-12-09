//! Bit-exact grayscale JPEG encoding (fixed-quality, PSNR-guarded, and zero-Huffman adaptive).

use super::{
    huffman::{
        FastBitWriter, HuffTable, default_huff_tables, get_num_bits, write_dht, write_jfif_and_sof,
    },
    idct::zune_idct_1block,
    luma_psnr::{
        LUMA_FAST_SCRATCH, LumaFastScratch, compute_all_luma_fdct, eval_luma_sq_sum_from_fdct,
        max_sq_for_psnr, psnr_from_sq_sum,
    },
    tables::{
        chroma_qtable, luma_qtable, psycho_luma_qtable, quantize_coeff, quantize_zigzag_tracked,
    },
};
use anyhow::{Context, Result};

/// Write a grayscale JPEG from precomputed natural-order FDCT blocks, matching `jpeg-encoder 0.7`
/// bit-for-bit (`ColorType::Luma`, `SamplingFactor::F_1_1`).
#[allow(clippy::too_many_arguments)]
fn write_luma_jpeg_from_fdct(
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
    zz_blocks: &mut Vec<[i16; 64]>,
    last_nz_vec: &mut Vec<u8>,
    width: u16,
    height: u16,
    quality: u8,
    optimize_huffman: bool,
) -> Vec<u8> {
    let qt_luma = luma_qtable(quality);
    let qt_chroma = chroma_qtable(quality);
    let dc_recip = qt_luma.recip[0];
    let dc_corr = qt_luma.corr[0];
    let est = ((usize::from(width) * usize::from(height)) / 5).clamp(4096, 2 * 1024 * 1024);
    let mut out = Vec::with_capacity(est);

    if optimize_huffman {
        zz_blocks.resize(fdct_blocks.len(), [0i16; 64]);
        last_nz_vec.resize(fdct_blocks.len(), 0);
        let mut dc_freq = [0u32; 257];
        dc_freq[256] = 1;
        let mut ac_freq = [0u32; 257];
        ac_freq[256] = 1;
        let mut prev_dc = 0i16;

        for (((fdct_blk, &cv), zz), lnz_slot) in fdct_blocks
            .iter()
            .zip(const_vals.iter())
            .zip(zz_blocks.iter_mut())
            .zip(last_nz_vec.iter_mut())
        {
            if cv >= 0 {
                let dc = quantize_coeff(i32::from(fdct_blk[0]), dc_recip, dc_corr);
                zz[0] = dc;
                *lnz_slot = 0;
                let diff = dc - prev_dc;
                dc_freq[get_num_bits(diff) as usize] += 1;
                prev_dc = dc;
                ac_freq[0] += 1;
                continue;
            }

            let lnz = quantize_zigzag_tracked(fdct_blk, qt_luma, zz);
            *lnz_slot = lnz;

            let dc = zz[0];
            let diff = dc - prev_dc;
            dc_freq[get_num_bits(diff) as usize] += 1;
            prev_dc = dc;

            if lnz == 0 {
                ac_freq[0] += 1;
                continue;
            }
            let mut zero_run = 0u8;
            for &val in &zz[1..=(lnz as usize)] {
                if val == 0 {
                    zero_run += 1;
                } else {
                    while zero_run > 15 {
                        ac_freq[0xF0] += 1;
                        zero_run -= 16;
                    }
                    let sym = (zero_run << 4) | get_num_bits(val);
                    ac_freq[sym as usize] += 1;
                    zero_run = 0;
                }
            }
            if lnz < 63 {
                ac_freq[0] += 1;
            }
        }

        let dc_table = HuffTable::new_optimized(dc_freq);
        let ac_table = HuffTable::new_optimized(ac_freq);

        write_jfif_and_sof(&mut out, width, height, &[(0, 0x11, 0)], qt_luma, qt_chroma);
        write_dht(&mut out, 0x00, &dc_table);
        write_dht(&mut out, 0x10, &ac_table);
        // SOS (1 component, id=0, dc=0, ac=0)
        out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x00, 0x00, 0x00, 0x3F, 0x00]);

        let mut bw = FastBitWriter::new(&mut out);
        let mut prev_dc = 0i16;
        for (zz, &lnz) in zz_blocks.iter().zip(last_nz_vec.iter()) {
            prev_dc = bw.write_block_bounded(zz, lnz, prev_dc, &dc_table, &ac_table);
        }
        bw.finalize();
        out.extend_from_slice(&[0xFF, 0xD9]);
        return out;
    }

    let defs = default_huff_tables();
    write_jfif_and_sof(&mut out, width, height, &[(0, 0x11, 0)], qt_luma, qt_chroma);
    write_dht(&mut out, 0x00, &defs.luma_dc);
    write_dht(&mut out, 0x10, &defs.luma_ac);
    out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x00, 0x00, 0x00, 0x3F, 0x00]);

    let mut bw = FastBitWriter::new(&mut out);
    let mut prev_dc = 0i16;
    let mut zz = [0i16; 64];
    for (fdct_blk, &cv) in fdct_blocks.iter().zip(const_vals.iter()) {
        let lnz = if cv >= 0 {
            zz[0] = quantize_coeff(i32::from(fdct_blk[0]), dc_recip, dc_corr);
            0
        } else {
            quantize_zigzag_tracked(fdct_blk, qt_luma, &mut zz)
        };
        prev_dc = bw.write_block_bounded(&zz, lnz, prev_dc, &defs.luma_dc, &defs.luma_ac);
    }
    bw.finalize();
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

/// Fast bit-exact grayscale JPEG encoder matching `jpeg-encoder 0.7` (`ColorType::Luma`, `F_1_1`).
pub fn encode_luma_jpeg_fast(
    luma: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    optimize_huffman: bool,
) -> Result<Vec<u8>> {
    let w16 = u16::try_from(width).context("Image width exceeds JPEG maximum (65535)")?;
    let h16 = u16::try_from(height).context("Image height exceeds JPEG maximum (65535)")?;
    let w = width as usize;
    let h = height as usize;
    Ok(LUMA_FAST_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let LumaFastScratch {
            fdct_blocks,
            const_vals,
            zz_blocks,
            last_nz,
        } = &mut *scratch;
        compute_all_luma_fdct(luma, w, h, fdct_blocks, const_vals);
        write_luma_jpeg_from_fdct(
            fdct_blocks,
            const_vals,
            zz_blocks,
            last_nz,
            w16,
            h16,
            quality,
            optimize_huffman,
        )
    }))
}

/// Fast bit-exact single-quality grayscale JPEG encoder with `>= 33.0 dB` PSNR guard (matching
/// `encode_luma_jpeg_with_guard_into` bit-for-bit, with zero throwaway JPEG decodes).
pub fn encode_luma_jpeg_with_guard_fast(
    luma: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    is_constant: bool,
) -> Result<Option<(Vec<u8>, f64)>> {
    let w16 = u16::try_from(width).context("Image width exceeds JPEG maximum (65535)")?;
    let h16 = u16::try_from(height).context("Image height exceeds JPEG maximum (65535)")?;
    let w = width as usize;
    let h = height as usize;
    let optimize = !is_constant;
    let max_sq_33 = max_sq_for_psnr(luma.len(), 33.0);

    Ok(LUMA_FAST_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let LumaFastScratch {
            fdct_blocks,
            const_vals,
            zz_blocks,
            last_nz,
        } = &mut *scratch;
        compute_all_luma_fdct(luma, w, h, fdct_blocks, const_vals);

        let sq =
            eval_luma_sq_sum_from_fdct(luma, w, h, fdct_blocks, const_vals, quality, max_sq_33);
        let psnr = psnr_from_sq_sum(sq, luma.len());
        if psnr >= 33.0 {
            let bytes = write_luma_jpeg_from_fdct(
                fdct_blocks,
                const_vals,
                zz_blocks,
                last_nz,
                w16,
                h16,
                quality,
                optimize,
            );
            return Some((bytes, psnr));
        }
        let sq100 = eval_luma_sq_sum_from_fdct(luma, w, h, fdct_blocks, const_vals, 100, max_sq_33);
        let psnr100 = psnr_from_sq_sum(sq100, luma.len());
        if psnr100 < 33.0 {
            return None;
        }
        let bytes = write_luma_jpeg_from_fdct(
            fdct_blocks,
            const_vals,
            zz_blocks,
            last_nz,
            w16,
            h16,
            100,
            optimize,
        );
        Some((bytes, psnr100))
    }))
}

/// Fast sampled exact-`zune_idct_1block` quality predictor operating directly on already-computed
/// `fdct` blocks (samples up to 384 interior 8×8 blocks in ~0.08 ms).
pub(super) fn estimate_q_from_fdct(
    luma: &[u8],
    w: usize,
    h: usize,
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
) -> u8 {
    estimate_q_core(luma, w, h, fdct_blocks, const_vals, false, 58, 84, 34.5)
}

pub(super) fn estimate_psycho_q_from_fdct(
    luma: &[u8],
    w: usize,
    h: usize,
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
    q_lo: u8,
    target_db: f64,
) -> u8 {
    estimate_q_core(
        luma,
        w,
        h,
        fdct_blocks,
        const_vals,
        true,
        q_lo,
        86,
        target_db,
    )
}

#[allow(clippy::too_many_arguments)]
fn estimate_q_core(
    luma: &[u8],
    w: usize,
    h: usize,
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
    use_psycho: bool,
    q_lo: u8,
    q_hi: u8,
    target_db: f64,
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
    let mut lo = q_lo;
    let mut hi = q_hi;
    let mut est = q_hi;

    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let qt = if use_psycho {
            psycho_luma_qtable(mid)
        } else {
            luma_qtable(mid)
        };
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
        if psnr >= target_db {
            est = mid;
            hi = mid.saturating_sub(1);
        } else {
            lo = mid + 1;
        }
    }
    est
}

/// Shared exact-IDCT adaptive quality search returning `(q, exact_sq_sum, floor_max_sq)`.
pub(super) fn find_adaptive_luma_quality(
    luma: &[u8],
    w: usize,
    h: usize,
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
) -> Option<(u8, u64, u64)> {
    let count = luma.len();
    let max_sq_345 = max_sq_for_psnr(count, 34.5);
    let max_sq_330 = max_sq_for_psnr(count, 33.0);

    let q_est = estimate_q_from_fdct(luma, w, h, fdct_blocks, const_vals);
    let est_sq = eval_luma_sq_sum_from_fdct(luma, w, h, fdct_blocks, const_vals, q_est, max_sq_345);
    let mut best_q: Option<(u8, u64)> = None;

    if psnr_from_sq_sum(est_sq, count) >= 34.5 {
        best_q = Some((q_est, est_sq));
        let mut lo: u8 = 58;
        let mut hi: u8 = q_est.saturating_sub(1);
        for _ in 0..2 {
            if hi < lo {
                break;
            }
            let sq =
                eval_luma_sq_sum_from_fdct(luma, w, h, fdct_blocks, const_vals, hi, max_sq_345);
            if psnr_from_sq_sum(sq, count) >= 34.5 {
                best_q = Some((hi, sq));
                hi = hi.saturating_sub(1);
            } else {
                lo = hi + 1;
                break;
            }
        }
        while lo <= hi {
            let mid = lo + (hi - lo) / 2;
            let sq =
                eval_luma_sq_sum_from_fdct(luma, w, h, fdct_blocks, const_vals, mid, max_sq_345);
            if psnr_from_sq_sum(sq, count) >= 34.5 {
                best_q = Some((mid, sq));
                hi = mid.saturating_sub(1);
            } else {
                lo = mid + 1;
            }
        }
    } else {
        let mut lo: u8 = q_est.saturating_add(1);
        let mut hi: u8 = 84;
        for _ in 0..2 {
            if lo > hi {
                break;
            }
            let sq =
                eval_luma_sq_sum_from_fdct(luma, w, h, fdct_blocks, const_vals, lo, max_sq_345);
            if psnr_from_sq_sum(sq, count) >= 34.5 {
                best_q = Some((lo, sq));
                hi = lo.saturating_sub(1);
                break;
            }
            lo = lo.saturating_add(1);
        }
        while lo <= hi {
            let mid = lo + (hi - lo) / 2;
            let sq =
                eval_luma_sq_sum_from_fdct(luma, w, h, fdct_blocks, const_vals, mid, max_sq_345);
            if psnr_from_sq_sum(sq, count) >= 34.5 {
                best_q = Some((mid, sq));
                hi = mid.saturating_sub(1);
            } else {
                lo = mid + 1;
            }
        }
    }

    if let Some((q, sq)) = best_q {
        return Some((q, sq, max_sq_345));
    }

    for q in [86u8, 90, 95, 100] {
        let sq = eval_luma_sq_sum_from_fdct(luma, w, h, fdct_blocks, const_vals, q, max_sq_330);
        if psnr_from_sq_sum(sq, count) >= 33.0 {
            return Some((q, sq, max_sq_330));
        }
    }
    None
}

/// Zero-Huffman adaptive grayscale JPEG encoder:
/// Computes exact integer FDCT ONCE (with O(1) constant-block skipping), binary-searches the exact
/// minimum quality `q` using 4-block SoA exact `zune-jpeg` integer IDCT + early-exit squared-error
/// pruning, then encodes the winning `q` directly from the cached FDCT blocks with `last_nz`
/// bounded Huffman passes (zero second FDCT, zero throwaway encodes, zero throwaway decodes!).
///
/// Output JPEG bytes and PSNR score are **100% bit-for-bit identical** to the legacy probe loop.
pub fn encode_adaptive_luma_jpeg_fast(
    luma: &[u8],
    width: u32,
    height: u32,
) -> Result<Option<(Vec<u8>, f64)>> {
    let w16 = u16::try_from(width).context("Image width exceeds JPEG maximum (65535)")?;
    let h16 = u16::try_from(height).context("Image height exceeds JPEG maximum (65535)")?;
    let w = width as usize;
    let h = height as usize;
    let count = luma.len();

    Ok(LUMA_FAST_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let LumaFastScratch {
            fdct_blocks,
            const_vals,
            zz_blocks,
            last_nz,
        } = &mut *scratch;
        compute_all_luma_fdct(luma, w, h, fdct_blocks, const_vals);
        let (q, sq, _) = find_adaptive_luma_quality(luma, w, h, fdct_blocks, const_vals)?;
        let bytes = write_luma_jpeg_from_fdct(
            fdct_blocks,
            const_vals,
            zz_blocks,
            last_nz,
            w16,
            h16,
            q,
            true,
        );
        Some((bytes, psnr_from_sq_sum(sq, count)))
    }))
}
