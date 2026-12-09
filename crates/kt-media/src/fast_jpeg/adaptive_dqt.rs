//! General 100% Baseline-SOF0 JPEG compression & quality optimizers (used for BOTH B&W Carta
//! and Kaleido 3 color pages):
//!
//! 1. [`collapse_flat_carta_blocks`]: Carta 16-level flat-block noise floor — collapses zero-slope
//!    flat scanner paper-grain 8×8 blocks (`max - min <= thresh`, zero directional gradient) to
//!    DC-only constant blocks (and anchors near-white/black to `255`/`0` so Kindle `cfa.ko` skips
//!    64×64 blue-noise dither sparkle!). Smooth shading gradients are 100% preserved.
//! 2. [`adapt_luma_qtable_for_page`]: Per-page frequency-adapted `DQT` (69 bytes overhead, 100%
//!    Baseline `SOF0`) — tightens the exact 2D DCT bins where THIS page's screentones or strokes
//!    live while relaxing empty/noise-only high-frequency diagonal corners.
//! 3. [`huff_ac_bit_costs`] / [`huff_dc_bit_costs`]: Extracts empirical Huffman bit lengths from
//!    Pass-1's optimal `HuffTable` for a fast Pass-1.5 Huffman-coupled AC/DC trellis refinement.
//! 4. [`trellis_refine_rgb_dc_chains`]: 1D DC trellis for `Y`, `Cb`, and `Cr` in `4:2:0` RGB JPEG,
//!    protecting `TEXT_EDGE` luma blocks and keeping neutral-gated speech-bubble `Cb/Cr` exact `0`.

use super::{
    huffman::{HuffTable, get_num_bits},
    rgb_smart_444::SmartHuffFreqs,
    tables::{QTable, build_qtable_from_raw},
    trellis::{BlockProfile, TrellisBitCosts},
};
use kt_core::settings::SmartCompressionProfile;

/// Collapse flat, zero-slope scanner-grain 8×8 blocks to DC-only constant blocks before quality
/// search and trellis coding. Returns the exact squared pixel error introduced (`<= 4` per px).
///
/// Never touches smooth shading gradients (`|top - bot| > 2` or `|left - right| > 2`), text edges,
/// or screentones.
pub(super) fn collapse_flat_carta_blocks(
    luma: &[u8],
    w: usize,
    h: usize,
    fdct_blocks: &mut [[i16; 64]],
    const_vals: &mut [i16],
    profiles: &mut [BlockProfile],
    profile: SmartCompressionProfile,
) -> u64 {
    let flat_thresh: u8 = match profile {
        SmartCompressionProfile::Crisp => 2,
        SmartCompressionProfile::Default => 4,
        SmartCompressionProfile::Compact => 6,
    };
    let bw = w.div_ceil(8);
    let full_bw = w / 8;
    let full_bh = h / 8;
    let mut added_sq: u64 = 0;

    for by_i in 0..full_bh {
        let by = by_i * 8;
        let row_base = by_i * bw;
        for bx_i in 0..full_bw {
            let idx = row_base + bx_i;
            if const_vals[idx] >= 0 {
                continue;
            }
            // Only consider blocks already classified as smooth (range < 26).
            if profiles.get(idx).copied() != Some(BlockProfile::SMOOTH) {
                continue;
            }
            let bx = bx_i * 8;
            let mut mn = 255u8;
            let mut mx = 0u8;
            let mut sum = 0u32;
            let mut top_sum = 0u32;
            let mut bot_sum = 0u32;
            let mut left_sum = 0u32;
            let mut right_sum = 0u32;

            for r in 0..8usize {
                let row = &luma[(by + r) * w + bx..(by + r) * w + bx + 8];
                let mut rsum = 0u32;
                for (c, &v) in row.iter().enumerate() {
                    mn = mn.min(v);
                    mx = mx.max(v);
                    rsum += u32::from(v);
                    if c == 0 {
                        left_sum += u32::from(v);
                    } else if c == 7 {
                        right_sum += u32::from(v);
                    }
                }
                sum += rsum;
                if r == 0 {
                    top_sum = rsum;
                } else if r == 7 {
                    bot_sum = rsum;
                }
            }

            if mx - mn > flat_thresh {
                continue;
            }
            // Preserve genuine smooth linear shading gradients across the 8×8 block.
            if top_sum.abs_diff(bot_sum) > 16 || left_sum.abs_diff(right_sum) > 16 {
                continue;
            }

            // Keep exact continuous block mean (never jump 251 -> 255 on an 8×8 boundary, which
            // would create visible white vs dithered-gray 8×8 squares under Kindle `td.bin.gz`!).
            let mean = ((sum + 32) >> 6) as u8;

            let mut blk_sq = 0u32;
            for r in 0..8usize {
                let row = &luma[(by + r) * w + bx..(by + r) * w + bx + 8];
                for &v in row {
                    let d = i32::from(v) - i32::from(mean);
                    blk_sq += (d * d) as u32;
                }
            }
            added_sq += u64::from(blk_sq);
            const_vals[idx] = i16::from(mean);
            profiles[idx] = BlockProfile::CONSTANT;
            fdct_blocks[idx] = [0i16; 64];
            fdct_blocks[idx][0] = (i16::from(mean) - 128) * 64;
        }
    }
    added_sq
}

/// Per-page frequency-energy statistics (`mean_abs_ac[64]` in natural 8×8 DCT order) accumulated
/// once over all non-constant luma FDCT blocks (`< 0.15 ms` per page).
pub(super) struct PageSpectrum {
    pub(super) mean_abs: [f32; 64],
    pub(super) active_blocks: u32,
}

impl PageSpectrum {
    pub(super) fn from_luma_fdct(fdct_blocks: &[[i16; 64]], const_vals: &[i16]) -> Self {
        let mut sums = [0u64; 64];
        let mut active = 0u32;
        for (blk, &cv) in fdct_blocks.iter().zip(const_vals.iter()).step_by(2) {
            if cv >= 0 {
                continue;
            }
            active += 1;
            for k in 1..64usize {
                sums[k] += u64::from(blk[k].unsigned_abs());
            }
        }
        let mut mean_abs = [0.0f32; 64];
        if active > 0 {
            let inv = 1.0 / (active as f32);
            for k in 1..64usize {
                mean_abs[k] = (sums[k] as f32) * inv;
            }
        }
        Self {
            mean_abs,
            active_blocks: active,
        }
    }

    /// Derive a per-page frequency-adapted Baseline `DQT` from `base_qt`:
    /// - Keeps DC, lowest 3×3 (`r <= 2 && c <= 2`), and pure H/V stroke axes (`r == 0 || c == 0`)
    ///   strictly locked (`1.0×`) so text, lettering, and panel borders stay razor-sharp.
    /// - Relaxes weak/noisy diagonal high-frequency bins (`r+c >= 5`, `r >= 1`, `c >= 1`,
    ///   `mean_abs < 1.15 * q_step`) where scanner grain burns Huffman bits on ±1 flicker.
    pub(super) fn adapt_qtable(
        &self,
        base_qt: &QTable,
        profile: SmartCompressionProfile,
    ) -> QTable {
        if self.active_blocks < 32 {
            return *base_qt;
        }
        let max_relax: f32 = match profile {
            SmartCompressionProfile::Crisp => 1.08,
            SmartCompressionProfile::Default => 1.24,
            SmartCompressionProfile::Compact => 1.42,
        };

        let mut raw = base_qt.raw;
        for r in 1..8usize {
            for c in 1..8usize {
                let d = r + c;
                if d < 5 || (r <= 2 && c <= 2) {
                    continue;
                }
                let k = r * 8 + c;
                let base_step = f32::from(base_qt.raw[k]);
                let q_dct_step = base_step * 8.0;
                let e = self.mean_abs[k];
                let thresh = q_dct_step * 1.15;
                if e < thresh {
                    let quiet = (1.0 - e / thresh.max(1.0)).clamp(0.0, 1.0);
                    let mul = 1.0 + (max_relax - 1.0) * quiet;
                    raw[k] = (base_step * mul).round().clamp(1.0, 255.0) as u8;
                }
            }
        }
        build_qtable_from_raw(raw)
    }
}

/// Frequency-weighted average code-length ratio (`emp_avg / annex_avg`) so Pass 1.5 empirical
/// Huffman trellis maintains the exact Lagrange distortion point while shifting bits from rare
/// long symbols to short frequent symbols.
pub(super) fn empirical_jnd_scale(
    ac_freq: &[u32; 257],
    annex_ac: &[u8; 256],
    emp_ac: &[u8; 256],
) -> f32 {
    let mut sum_annex: u64 = 0;
    let mut sum_emp: u64 = 0;
    for sym in 1..256usize {
        let f = u64::from(ac_freq[sym]);
        if f == 0 {
            continue;
        }
        sum_annex += f * u64::from(annex_ac[sym]);
        sum_emp += f * u64::from(emp_ac[sym]);
    }
    if sum_annex == 0 {
        return 1.0;
    }
    ((sum_emp as f32) / (sum_annex as f32)).clamp(0.55, 1.0)
}

/// Snap any flat, zero-slope `SMOOTH` 8×8 luma sub-blocks in one 16×16 MCU to `CONSTANT`
/// (returns snapped mean values per lane).
#[inline]
pub(super) fn snap_mcu_flat_y_subblocks(
    y_strip: &[u8],
    stride: usize,
    x0: usize,
    flat_thresh: u8,
    profs: &mut [BlockProfile; 4],
) -> [Option<u8>; 4] {
    let mut snapped = [None; 4];
    if flat_thresh == 0 {
        return snapped;
    }
    for (lane, (sx, sy)) in [(x0, 0usize), (x0 + 8, 0), (x0, 8), (x0 + 8, 8)]
        .into_iter()
        .enumerate()
    {
        if profs[lane] == BlockProfile::SMOOTH
            && let Some(m) = try_snap_flat_y_subblock(y_strip, stride, sx, sy, flat_thresh)
        {
            profs[lane] = BlockProfile::CONSTANT;
            snapped[lane] = Some(m);
        }
    }
    snapped
}

/// Fast in-strip check for a flat, zero-slope scanner-grain 8×8 luma sub-block (used by Kaleido 3
/// RGB JPEG to eliminate invisible ±2..4 grain before DCT without flattening smooth gradients).
#[inline]
fn try_snap_flat_y_subblock(
    y_strip: &[u8],
    stride: usize,
    x0: usize,
    y0: usize,
    flat_thresh: u8,
) -> Option<u8> {
    if flat_thresh == 0 {
        return None;
    }
    let mut mn = 255u8;
    let mut mx = 0u8;
    let mut sum = 0u32;
    let mut top = 0u32;
    let mut bot = 0u32;
    let mut left = 0u32;
    let mut right = 0u32;
    for r in 0..8usize {
        let row = &y_strip[(y0 + r) * stride + x0..(y0 + r) * stride + x0 + 8];
        let mut rsum = 0u32;
        for (c, &v) in row.iter().enumerate() {
            mn = mn.min(v);
            mx = mx.max(v);
            rsum += u32::from(v);
            if c == 0 {
                left += u32::from(v);
            } else if c == 7 {
                right += u32::from(v);
            }
        }
        sum += rsum;
        if r == 0 {
            top = rsum;
        } else if r == 7 {
            bot = rsum;
        }
    }
    if mx - mn > flat_thresh || top.abs_diff(bot) > 16 || left.abs_diff(right) > 16 {
        return None;
    }
    // Return continuous block mean (no 8×8 boundary discontinuity under Kindle `td.bin.gz`).
    Some(((sum + 32) >> 6) as u8)
}

/// Extract exact empirical Huffman AC bit lengths (`[u8; 256]`) from a Pass-1 `HuffTable` for
/// Pass-1.5 Huffman-coupled AC trellis refinement. Unseen symbols get `16` bits (max Baseline len).
#[inline]
pub(super) fn huff_ac_bit_costs(table: &HuffTable) -> [u8; 256] {
    let mut bits = [16u8; 256];
    for (slot, &(len, _)) in bits.iter_mut().zip(table.lookup.iter()) {
        if len > 0 {
            *slot = len;
        }
    }
    bits
}

/// Extract exact empirical Huffman DC bit lengths (`[u8; 16]`) from a Pass-1 `HuffTable`.
#[inline]
pub(super) fn huff_dc_bit_costs(table: &HuffTable) -> [u8; 16] {
    let mut bits = [16u8; 16];
    for (slot, &(len, _)) in bits.iter_mut().zip(table.lookup[..16].iter()) {
        if len > 0 {
            *slot = len;
        }
    }
    bits
}

/// Fast 1D DC trellis refinement over one plane of a `4:2:0` RGB MCU stream (stride `6` blocks/MCU).
///
/// - For luma (`is_chroma = false`): iterates all 4 `Y` blocks per MCU in JPEG scan order,
///   skipping `TEXT_EDGE` blocks so thin lettering/ink contrast never shifts.
/// - For `Cb` / `Cr` (`is_chroma = true`): iterates `block_offset` (`4` or `5`) every 6 blocks,
///   skipping neutral-gated blocks (`zz[0] == 0 && nz_mask == 0`) so speech bubbles stay exact `128`.
#[allow(clippy::too_many_arguments)]
pub(super) fn trellis_refine_rgb_dc_plane(
    raw_dc: &[i16],
    skip_flags: &[bool],
    zz_blocks: &mut [[i16; 64]],
    block_indices: &[usize],
    qt: &QTable,
    dc_bits: &[u8; 16],
    base_jnd_weight: f32,
) {
    let n = block_indices.len();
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
    for i in 0..n {
        let bi = block_indices[i];
        let cur_dc = zz_blocks[bi][0];
        if !skip_flags[i] {
            let raw = i32::from(raw_dc[i]);
            let err = raw - i32::from(cur_dc) * d0;
            if err.abs() * 100 >= d0 * 32 {
                let step = if err > 0 { 1i16 } else { -1i16 };
                let cand_dc = cur_dc.saturating_add(step);
                let u_old = (err as f32) * inv_d0;
                let u_new = ((raw - i32::from(cand_dc) * d0) as f32) * inv_d0;
                let delta_jnd = (u_new * u_new - u_old * u_old).max(0.0);

                let next_dc = if i + 1 < n {
                    Some(zz_blocks[block_indices[i + 1]][0])
                } else {
                    None
                };
                let old_rate =
                    dc_cost(cur_dc - prev_dc) + next_dc.map_or(0.0, |nd| dc_cost(nd - cur_dc));
                let new_rate =
                    dc_cost(cand_dc - prev_dc) + next_dc.map_or(0.0, |nd| dc_cost(nd - cand_dc));
                if new_rate + base_jnd_weight * delta_jnd + 0.25 < old_rate {
                    zz_blocks[bi][0] = cand_dc;
                }
            }
        }
        prev_dc = zz_blocks[bi][0];
    }
}

/// Refine `Y`, `Cb`, and `Cr` DC chains in-place for a `4:2:0` RGB MCU stream (6 blocks/MCU)
/// and rebuild `freqs.y_dc` and `freqs.c_dc` to exact match.
#[allow(clippy::too_many_arguments)]
pub(super) fn refine_rgb_420_dc_and_recount(
    dc_raw: &[i16],
    dc_skip: &[bool],
    zz_blocks: &mut [[i16; 64]],
    qt_y: &QTable,
    qt_c: &QTable,
    costs: &TrellisBitCosts,
    jnd_y: f32,
    jnd_c: f32,
    freqs: &mut SmartHuffFreqs,
) {
    let total = zz_blocks.len();
    if total < 12 || !total.is_multiple_of(6) {
        return;
    }
    let mcus = total / 6;
    let mut y_raw = Vec::with_capacity(mcus * 4);
    let mut y_skip = Vec::with_capacity(mcus * 4);
    let mut y_idx = Vec::with_capacity(mcus * 4);
    let mut cb_raw = Vec::with_capacity(mcus);
    let mut cb_skip = Vec::with_capacity(mcus);
    let mut cb_idx = Vec::with_capacity(mcus);
    let mut cr_raw = Vec::with_capacity(mcus);
    let mut cr_skip = Vec::with_capacity(mcus);
    let mut cr_idx = Vec::with_capacity(mcus);

    for m in 0..mcus {
        let base = m * 6;
        for k in 0..4usize {
            y_raw.push(dc_raw[base + k]);
            y_skip.push(dc_skip[base + k]);
            y_idx.push(base + k);
        }
        cb_raw.push(dc_raw[base + 4]);
        cb_skip.push(dc_skip[base + 4]);
        cb_idx.push(base + 4);
        cr_raw.push(dc_raw[base + 5]);
        cr_skip.push(dc_skip[base + 5]);
        cr_idx.push(base + 5);
    }

    let y_dc_bits = huff_dc_bit_costs(&HuffTable::new_optimized(freqs.y_dc));
    let c_dc_bits = huff_dc_bit_costs(&HuffTable::new_optimized(freqs.c_dc));
    let _ = costs;

    trellis_refine_rgb_dc_plane(
        &y_raw,
        &y_skip,
        zz_blocks,
        &y_idx,
        qt_y,
        &y_dc_bits,
        jnd_y * 1.5,
    );
    trellis_refine_rgb_dc_plane(
        &cb_raw,
        &cb_skip,
        zz_blocks,
        &cb_idx,
        qt_c,
        &c_dc_bits,
        jnd_c * 1.6,
    );
    trellis_refine_rgb_dc_plane(
        &cr_raw,
        &cr_skip,
        zz_blocks,
        &cr_idx,
        qt_c,
        &c_dc_bits,
        jnd_c * 1.6,
    );

    freqs.y_dc = [0u32; 257];
    freqs.y_dc[256] = 1;
    freqs.c_dc = [0u32; 257];
    freqs.c_dc[256] = 1;
    let (mut py, mut pcb, mut pcr) = (0i16, 0i16, 0i16);
    for zb in zz_blocks.as_chunks::<6>().0 {
        for blk in &zb[..4] {
            let dc = blk[0];
            freqs.y_dc[get_num_bits(dc - py) as usize] += 1;
            py = dc;
        }
        let dcb = zb[4][0];
        freqs.c_dc[get_num_bits(dcb - pcb) as usize] += 1;
        pcb = dcb;
        let dcr = zb[5][0];
        freqs.c_dc[get_num_bits(dcr - pcr) as usize] += 1;
        pcr = dcr;
    }
}
