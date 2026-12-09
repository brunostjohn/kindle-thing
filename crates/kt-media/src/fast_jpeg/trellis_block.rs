//! Spatial 8×8 block activity/text-edge classification and 1D DC trellis chain refinement.

use super::{huffman::get_num_bits, tables::QTable};
use crate::simd::luma_block_activity_8x8_simd;

/// Per-8×8-block spatial masking & perceptual quality weight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BlockProfile {
    /// Trellis rate-distortion aggressiveness in Q8 (`256 = 1.0×`, `64 = 0.25×` ultra-crisp text,
    /// `540 = 2.1×` busy texture). Higher = more aggressive compression.
    pub(super) lambda_q8: u16,
    /// Perceptual quality weight in Q4 (`16 = 1.0×`, `48 = 3.0×` text/ink, `8 = 0.5×` busy texture).
    pub(super) weight_q4: u8,
    /// True on high-contrast clean-background text/ink strokes (blocks DC nudges).
    pub(super) is_text_edge: bool,
}

impl BlockProfile {
    pub(super) const CONSTANT: Self = Self {
        lambda_q8: 128,
        weight_q4: 16,
        is_text_edge: false,
    };
    pub(super) const SMOOTH: Self = Self {
        lambda_q8: 144,
        weight_q4: 24,
        is_text_edge: false,
    };
    pub(super) const TEXT_EDGE: Self = Self {
        lambda_q8: 64,
        weight_q4: 48,
        is_text_edge: true,
    };
    pub(super) const NORMAL: Self = Self {
        lambda_q8: 256,
        weight_q4: 16,
        is_text_edge: false,
    };
    pub(super) const BUSY_TEXTURE: Self = Self {
        lambda_q8: 540,
        weight_q4: 8,
        is_text_edge: false,
    };
}

/// Classify one 8×8 block from `(min, max, hv_grad_sum, bimodal_extreme_count)`.
#[inline(always)]
pub(super) fn classify_block_stats(
    mn: u8,
    mx: u8,
    grad_sum: u32,
    extreme_count: u8,
) -> BlockProfile {
    let range = mx - mn;
    if range == 0 {
        return BlockProfile::CONSTANT;
    }
    if range < 26 {
        return BlockProfile::SMOOTH;
    }
    if range >= 75 && (mx >= 200 || mn <= 50) && extreme_count >= 42 && grad_sum <= 3800 {
        return BlockProfile::TEXT_EDGE;
    }
    if grad_sum >= 2400 && (extreme_count < 42 || grad_sum >= 4200) {
        return BlockProfile::BUSY_TEXTURE;
    }
    BlockProfile::NORMAL
}

/// Compute per-8×8-block spatial activity profiles across an entire luma plane using SIMD.
pub(super) fn compute_luma_block_profiles(
    luma: &[u8],
    w: usize,
    h: usize,
    const_vals: &[i16],
    out_profiles: &mut Vec<BlockProfile>,
) {
    let bw = w.div_ceil(8);
    let bh = h.div_ceil(8);
    out_profiles.resize(bw * bh, BlockProfile::NORMAL);

    let full_bw = w / 8;
    let full_bh = h / 8;
    for by_i in 0..bh {
        let by = by_i * 8;
        let row_base = by_i * bw;
        let y_full = by_i < full_bh;
        for bx_i in 0..bw {
            let idx = row_base + bx_i;
            if const_vals.get(idx).copied().unwrap_or(-1) >= 0 {
                out_profiles[idx] = BlockProfile::CONSTANT;
                continue;
            }
            if y_full && bx_i < full_bw {
                let (mn, mx, grad, ext) = luma_block_activity_8x8_simd(luma, w, bx_i * 8, by);
                out_profiles[idx] = classify_block_stats(mn, mx, grad, ext);
            } else {
                out_profiles[idx] = BlockProfile::NORMAL;
            }
        }
    }
}

/// Classify an 8×8 luma strip block using NEON/SIMD without allocating a full-image Y buffer.
#[inline(always)]
pub(super) fn classify_luma_strip_block(
    y_strip: &[u8],
    stride: usize,
    bx: usize,
    by: usize,
) -> BlockProfile {
    let (mn, mx, grad, ext) = luma_block_activity_8x8_simd(y_strip, stride, bx, by);
    classify_block_stats(mn, mx, grad, ext)
}

/// Fast 1D DC trellis refinement across blocks in scan order (skips text-edge blocks).
pub(super) fn trellis_refine_dc_chain(
    fdct_dc: &[i16],
    profiles: &[BlockProfile],
    zz_blocks: &mut [[i16; 64]],
    qt: &QTable,
    dc_bits: &[u8; 16],
    base_jnd_weight: f32,
) {
    let n = zz_blocks.len();
    if n < 2 {
        return;
    }
    let d0 = i32::from(qt.raw[0]) << 3;
    let inv_d0 = qt.inv_step8[0];
    let dc_cost = |diff: i16| -> f32 {
        let cat = get_num_bits(diff).min(15);
        f32::from(dc_bits[cat as usize]) + f32::from(cat)
    };

    let mut prev_dc = 0i16;
    for b in 0..n {
        let cur_dc = zz_blocks[b][0];
        let prof = profiles.get(b).copied().unwrap_or(BlockProfile::NORMAL);
        if !prof.is_text_edge && prof.lambda_q8 >= 192 {
            let raw = i32::from(fdct_dc[b]);
            let err = raw - i32::from(cur_dc) * d0;
            if err.abs() * 100 >= d0 * 32 {
                let cand_dc = cur_dc.saturating_add(if err > 0 { 1 } else { -1 });
                let u_old = (err as f32) * inv_d0;
                let u_new = ((raw - i32::from(cand_dc) * d0) as f32) * inv_d0;
                let delta_jnd = (u_new * u_new - u_old * u_old).max(0.0);
                let jw = base_jnd_weight * (256.0 / f32::from(prof.lambda_q8.max(32)));
                let next_dc = (b + 1 < n).then(|| zz_blocks[b + 1][0]);
                let old_rate =
                    dc_cost(cur_dc - prev_dc) + next_dc.map_or(0.0, |nd| dc_cost(nd - cur_dc));
                let new_rate =
                    dc_cost(cand_dc - prev_dc) + next_dc.map_or(0.0, |nd| dc_cost(nd - cand_dc));
                if new_rate + jw * delta_jnd + 0.25 < old_rate {
                    zz_blocks[b][0] = cand_dc;
                }
            }
        }
        prev_dc = zz_blocks[b][0];
    }
}
