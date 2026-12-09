//! Crispness-preserving Smart Grayscale JPEG encoder (`encode_smart_luma_jpeg_fast`) and
//! smart grayscale HDV tile encoder (`encode_smart_luma_tile_jpeg`).
//!
//! Combines:
//! 1. Custom Psychovisual Comic/E-Ink `DQT` (`psycho_luma_qtable`)
//! 2. SIMD 8×8 Spatial Activity & Text-Edge Masking (3× tighter on lettering/speech bubbles,
//!    2.1× freer on busy screentones/crosshatching)
//! 3. Text/Edge-Weighted exact `zune-jpeg` IDCT quality search
//! 4. Full Spatially-Adaptive Viterbi/DP Rate-Distortion AC Trellis + DC Trellis
//! 5. Exact 2-pass optimal Huffman tables (100% standard Baseline SOF0 JPEG).

use super::{
    adaptive_dqt::{
        PageSpectrum, collapse_flat_carta_blocks, empirical_jnd_scale, huff_ac_bit_costs,
        huff_dc_bit_costs,
    },
    huffman::{FastBitWriter, HuffTable, get_num_bits, write_dht, write_jfif_and_sof},
    luma_psnr::{
        LUMA_FAST_SCRATCH, LumaFastScratch, compute_all_luma_fdct, max_sq_for_psnr,
        psnr_from_sq_sum,
    },
    luma_quality::{find_smart_psycho_luma_quality, luma_profile_params},
    rgb_smart_444::{count_block_ac_huff_masked, count_block_huff_masked},
    tables::{QTable, psycho_chroma_qtable, psycho_luma_qtable, quantize_coeff},
    trellis::{
        AcBitCosts, BlockProfile, compute_luma_block_profiles, default_trellis_bit_costs,
        trellis_refine_ac_i16_masked, trellis_refine_dc_chain,
    },
};
use anyhow::{Context, Result};
use kt_core::settings::SmartCompressionProfile;
use std::cell::RefCell;

struct SmartLumaAuxScratch {
    profiles: Vec<BlockProfile>,
    dc_raw: Vec<i16>,
    nz_masks: Vec<u64>,
}

thread_local! {
    static SMART_LUMA_AUX: RefCell<SmartLumaAuxScratch> = const {
        RefCell::new(SmartLumaAuxScratch {
            profiles: Vec::new(),
            dc_raw: Vec::new(),
            nz_masks: Vec::new(),
        })
    };
}

/// Quantize a single 8×8 natural-order `[i16; 64]` FDCT block into zigzag order using 4-wide NEON
/// with 8-lane all-zero vector skipping (writes `out_zz[0]` + non-zero AC lanes only; readers use
/// `nz_mask`, eliminating 128-byte block memsets across ~30,000 blocks/page).
#[inline(always)]
fn quantize_1block_i16_masked_fast(
    fdct_nat: &[i16; 64],
    qt: &QTable,
    out_zz: &mut [i16; 64],
) -> u64 {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use super::tables::NAT_TO_ZIGZAG;
        use std::arch::aarch64::*;
        out_zz[0] = 0;
        let mut nz_mask = 0u64;
        for nat in (0..64usize).step_by(8) {
            let v16 = vld1q_s16(fdct_nat.as_ptr().add(nat));
            let (c_lo, c_hi) = (vmovl_s16(vget_low_s16(v16)), vmovl_s16(vget_high_s16(v16)));
            let p_lo = vshrq_n_s32::<15>(vmulq_s32(
                vaddq_s32(vabsq_s32(c_lo), vld1q_s32(qt.corr.as_ptr().add(nat))),
                vld1q_s32(qt.recip.as_ptr().add(nat)),
            ));
            let s_lo = vshrq_n_s32::<31>(c_lo);
            let q_lo = vsubq_s32(veorq_s32(p_lo, s_lo), s_lo);
            let p_hi = vshrq_n_s32::<15>(vmulq_s32(
                vaddq_s32(vabsq_s32(c_hi), vld1q_s32(qt.corr.as_ptr().add(nat + 4))),
                vld1q_s32(qt.recip.as_ptr().add(nat + 4)),
            ));
            let s_hi = vshrq_n_s32::<31>(c_hi);
            let q_hi = vsubq_s32(veorq_s32(p_hi, s_hi), s_hi);
            let q8 = vcombine_s16(vmovn_s32(q_lo), vmovn_s32(q_hi));
            if vmaxvq_u16(vreinterpretq_u16_s16(vabsq_s16(q8))) != 0 {
                let mut tmp = [0i16; 8];
                vst1q_s16(tmp.as_mut_ptr(), q8);
                for (lane, &qv) in tmp.iter().enumerate() {
                    if qv != 0 {
                        let zi = *NAT_TO_ZIGZAG.get_unchecked(nat + lane) as usize;
                        *out_zz.get_unchecked_mut(zi) = qv;
                        nz_mask |= 1u64 << zi;
                    }
                }
            }
        }
        nz_mask
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        super::rgb_simd::quantize_1block_masked::<false>(fdct_nat, qt, out_zz).0
    }
}

fn count_luma_dc_table(zz_blocks: &[[i16; 64]]) -> HuffTable {
    let mut dc_freq = [0u32; 257];
    dc_freq[256] = 1;
    let mut prev_dc = 0i16;
    for zz in zz_blocks {
        let dc = zz[0];
        dc_freq[get_num_bits(dc - prev_dc) as usize] += 1;
        prev_dc = dc;
    }
    HuffTable::new_optimized(dc_freq)
}

/// Fast 25%-sampled empirical Huffman estimator (NEON pre-quant + count only, ZERO Viterbi DP)
/// so the single Viterbi pass couples directly to THIS page's empirical Huffman lengths & JND scale.
fn estimate_page_empirical_costs(
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
    qt_luma: &QTable,
    annex_ac: &[u8; 256],
) -> (AcBitCosts, [u8; 16], f32) {
    let mut dc_freq = [0u32; 257];
    dc_freq[256] = 1;
    let mut ac_freq = [0u32; 257];
    ac_freq[256] = 1;
    let (dc_recip, dc_corr) = (qt_luma.recip[0], qt_luma.corr[0]);
    let step = if fdct_blocks.len() >= 1024 { 4 } else { 1 };
    let mut prev_dc = 0i16;
    let mut zz = [0i16; 64];
    for i in (0..fdct_blocks.len()).step_by(step) {
        let m = if const_vals[i] >= 0 {
            zz[0] = quantize_coeff(i32::from(fdct_blocks[i][0]), dc_recip, dc_corr);
            u64::from(zz[0] != 0)
        } else {
            quantize_1block_i16_masked_fast(&fdct_blocks[i], qt_luma, &mut zz)
        };
        count_block_huff_masked(&zz, m, &mut prev_dc, &mut dc_freq, &mut ac_freq);
    }
    let dc_t = HuffTable::new_optimized(dc_freq);
    let ac_t = HuffTable::new_optimized(ac_freq);
    let emp_ac_raw = huff_ac_bit_costs(&ac_t);
    let emp_scale = empirical_jnd_scale(&ac_freq, annex_ac, &emp_ac_raw);
    (
        AcBitCosts::from_raw(&emp_ac_raw),
        huff_dc_bit_costs(&dc_t),
        emp_scale,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_luma_trellis_pass(
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
    profiles: &[BlockProfile],
    dc_raw: &mut [i16],
    zz_blocks: &mut [[i16; 64]],
    nz_masks: &mut [u64],
    qt_luma: &QTable,
    ac_costs: &AcBitCosts,
    dc_bits: &[u8; 16],
    base_jnd_weight: f32,
    budget_64x: u64,
    ac_freq: &mut [u32; 257],
) -> u64 {
    let (dc_recip, dc_corr) = (qt_luma.recip[0], qt_luma.corr[0]);
    let mut used_extra_sq: u64 = 0;
    for i in 0..fdct_blocks.len() {
        let fdct_blk = &fdct_blocks[i];
        dc_raw[i] = fdct_blk[0];
        if const_vals[i] >= 0 {
            let dc = quantize_coeff(i32::from(fdct_blk[0]), dc_recip, dc_corr);
            zz_blocks[i][0] = dc;
            nz_masks[i] = u64::from(dc != 0);
            ac_freq[0] += 1;
            continue;
        }
        let m0 = quantize_1block_i16_masked_fast(fdct_blk, qt_luma, &mut zz_blocks[i]);
        let (new_mask, delta_64x) = if (m0 & !1u64) == 0 {
            (m0, 0)
        } else {
            let prof = profiles.get(i).copied().unwrap_or(BlockProfile::NORMAL);
            let jw = if used_extra_sq >= budget_64x {
                base_jnd_weight * 6.0
            } else {
                base_jnd_weight * (256.0 / f32::from(prof.lambda_q8.max(32)))
            };
            trellis_refine_ac_i16_masked(fdct_blk, qt_luma, ac_costs, jw, &mut zz_blocks[i], m0)
        };
        nz_masks[i] = new_mask;
        // Count AC Huffman frequencies inline while `zz_blocks[i]` is L1-hot (DC trellis never
        // touches AC coefficients, eliminating a full 3.2 MB second-pass scan over `zz_blocks`).
        count_block_ac_huff_masked(&zz_blocks[i], new_mask, ac_freq);
        used_extra_sq = used_extra_sq.saturating_add(delta_64x);
    }
    if used_extra_sq < budget_64x {
        trellis_refine_dc_chain(
            dc_raw,
            profiles,
            zz_blocks,
            qt_luma,
            dc_bits,
            base_jnd_weight * 1.4,
        );
    }
    used_extra_sq
}

/// Run empirical-Huffman pre-sampled single-pass Viterbi DP AC/DC Trellis + optimal Huffman emit.
#[allow(clippy::too_many_arguments)]
fn write_trellis_luma_jpeg(
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
    profiles: &[BlockProfile],
    dc_raw: &mut Vec<i16>,
    zz_blocks: &mut Vec<[i16; 64]>,
    nz_masks: &mut Vec<u64>,
    width: u16,
    height: u16,
    qt_luma: &QTable,
    qt_chroma: &QTable,
    base_jnd_weight: f32,
    extra_sq_budget: u64,
) -> (Vec<u8>, u64) {
    let costs = default_trellis_bit_costs();
    let n = fdct_blocks.len();
    zz_blocks.resize(n, [0i16; 64]);
    nz_masks.resize(n, 0);
    dc_raw.resize(n, 0);
    let budget_64x = extra_sq_budget.saturating_mul(64);

    let (emp_ac_fast, emp_dc, emp_scale) =
        estimate_page_empirical_costs(fdct_blocks, const_vals, qt_luma, &costs.luma_ac);
    let mut ac_freq = [0u32; 257];
    ac_freq[256] = 1;
    let used_extra_sq = run_luma_trellis_pass(
        fdct_blocks,
        const_vals,
        profiles,
        dc_raw,
        zz_blocks,
        nz_masks,
        qt_luma,
        &emp_ac_fast,
        &emp_dc,
        base_jnd_weight * emp_scale,
        budget_64x,
        &mut ac_freq,
    );
    let dc_table = count_luma_dc_table(zz_blocks);
    let ac_table = HuffTable::new_optimized(ac_freq);

    // Pass 2: Emit 100% Baseline SOF0 JPEG using CTZ-masked bitstream writer.
    let est = ((usize::from(width) * usize::from(height)) / 6).clamp(4096, 2 * 1024 * 1024);
    let mut out = Vec::with_capacity(est);
    write_jfif_and_sof(&mut out, width, height, &[(0, 0x11, 0)], qt_luma, qt_chroma);
    write_dht(&mut out, 0x00, &dc_table);
    write_dht(&mut out, 0x10, &ac_table);
    out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x00, 0x00, 0x00, 0x3F, 0x00]);

    let mut bw = FastBitWriter::new(&mut out);
    let mut prev_dc = 0i16;
    for (zz, &mask) in zz_blocks.iter().zip(nz_masks.iter()) {
        prev_dc = bw.write_block_masked(zz, mask, prev_dc, &dc_table, &ac_table);
    }
    bw.finalize();
    out.extend_from_slice(&[0xFF, 0xD9]);
    (out, used_extra_sq.div_ceil(64))
}

/// Crispness-preserving Smart Grayscale JPEG encoder using the default balanced profile.
pub fn encode_smart_luma_jpeg_fast(
    luma: &[u8],
    width: u32,
    height: u32,
) -> Result<Option<(Vec<u8>, f64)>> {
    encode_smart_luma_jpeg_with_profile(luma, width, height, SmartCompressionProfile::Default)
}

/// Smart Grayscale JPEG encoder tuned per `SmartCompressionProfile` (`Default`/`Crisp`/`Compact`):
/// Psychovisual `DQT` + SIMD 8×8 spatial text/edge masking + edge-weighted exact IDCT quality
/// search + full spatially-adaptive Viterbi DP AC/DC Trellis + 2-pass optimal Huffman tables.
pub fn encode_smart_luma_jpeg_with_profile(
    luma: &[u8],
    width: u32,
    height: u32,
    profile: SmartCompressionProfile,
) -> Result<Option<(Vec<u8>, f64)>> {
    let p = luma_profile_params(profile);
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
            ..
        } = &mut *scratch;
        compute_all_luma_fdct(luma, w, h, fdct_blocks, const_vals);

        SMART_LUMA_AUX.with(|aux_cell| {
            let mut aux = aux_cell.borrow_mut();
            let SmartLumaAuxScratch {
                profiles,
                dc_raw,
                nz_masks,
            } = &mut *aux;
            compute_luma_block_profiles(luma, w, h, const_vals, profiles);
            let _flat_sq =
                collapse_flat_carta_blocks(luma, w, h, fdct_blocks, const_vals, profiles, profile);
            let spectrum = PageSpectrum::from_luma_fdct(fdct_blocks, const_vals);

            let (q, exact_sq, _) =
                find_smart_psycho_luma_quality(luma, w, h, fdct_blocks, const_vals, profiles, p)?;
            let qt_luma = spectrum.adapt_qtable(psycho_luma_qtable(q), profile);

            let floor_db = if psnr_from_sq_sum(exact_sq, count) >= p.post_floor_db {
                p.post_floor_db
            } else {
                p.hard_floor_db
            };
            let max_sq_after = max_sq_for_psnr(count, floor_db);
            let extra_budget = max_sq_after.saturating_sub(exact_sq);

            let qt_chroma = psycho_chroma_qtable(q);
            let (bytes, extra_sq) = write_trellis_luma_jpeg(
                fdct_blocks,
                const_vals,
                profiles,
                dc_raw,
                zz_blocks,
                nz_masks,
                w16,
                h16,
                &qt_luma,
                qt_chroma,
                p.base_jnd,
                extra_budget,
            );
            let final_psnr = psnr_from_sq_sum(exact_sq.saturating_add(extra_sq), count);
            Some((bytes, final_psnr))
        })
    }))
}
