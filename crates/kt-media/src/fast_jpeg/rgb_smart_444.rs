//! Shared helpers and `4:4:4` (`F_1_1`) block-pass for [`super::rgb_smart`].

use super::{
    fdct::fdct_4blocks_soa,
    huffman::{FastBitWriter, HuffTable, get_num_bits, write_dht, write_jfif_and_sof},
    rgb_simd::{load_4rows_to_soa, quantize_4blocks_soa},
    tables::{QTable, ZIGZAG, quantize_coeff},
    trellis::{
        BlockProfile, TrellisBitCosts, classify_luma_strip_block, trellis_refine_ac_soa_masked,
    },
};
use crate::simd::rgb_to_ycbcr_444_simd;

#[inline(always)]
pub(super) fn rgb_to_y_px(r: u8, g: u8, b: u8) -> u8 {
    ((19595 * i32::from(r) + 38470 * i32::from(g) + 7471 * i32::from(b) + 0x7FFF) >> 16) as u8
}

#[inline(always)]
pub(super) fn rgb_to_cbcr_px(r: u8, g: u8, b: u8) -> (u8, u8) {
    let r = i32::from(r);
    let g = i32::from(g);
    let b = i32::from(b);
    let cb = (-11059 * r - 21709 * g + 32768 * b + (128 << 16) + 0x7FFF) >> 16;
    let cr = (32768 * r - 27439 * g - 5329 * b + (128 << 16) + 0x7FFF) >> 16;
    (cb as u8, cr as u8)
}

/// Accumulate exact 2×2 box-averaged 4:2:0 subsampling RGB squared error on one 2-row band.
/// Uses the exact identity `Δc = (c_ij - y_ij) - (c_avg - y_avg)`.
#[inline]
pub(super) fn accum_box_420_subsampling_err_band(
    src0: &[u8],
    src1: &[u8],
    y0: &[u8],
    y1: &[u8],
    pairs: usize,
) -> u64 {
    let mut sq = 0u64;
    for p in 0..pairs {
        let x0 = p * 2;
        let o0 = x0 * 3;
        let o1 = o0 + 3;
        let y00 = i32::from(y0[x0]);
        let y10 = i32::from(y0[x0 + 1]);
        let y01 = i32::from(y1[x0]);
        let y11 = i32::from(y1[x0 + 1]);
        for ch in 0..3 {
            let d00 = i32::from(src0[o0 + ch]) - y00;
            let d10 = i32::from(src0[o1 + ch]) - y10;
            let d01 = i32::from(src1[o0 + ch]) - y01;
            let d11 = i32::from(src1[o1 + ch]) - y11;
            let avg = (d00 + d10 + d01 + d11 + 2) >> 2;
            let e0 = d00 - avg;
            let e1 = d10 - avg;
            let e2 = d01 - avg;
            let e3 = d11 - avg;
            sq += (e0 * e0 + e1 * e1 + e2 * e2 + e3 * e3) as u64;
        }
    }
    sq
}

#[inline(always)]
pub(super) fn count_block_huff_masked(
    zz: &[i16; 64],
    nz_mask: u64,
    prev_dc: &mut i16,
    dc_freq: &mut [u32; 257],
    ac_freq: &mut [u32; 257],
) {
    let dc = zz[0];
    let diff = dc - *prev_dc;
    dc_freq[get_num_bits(diff) as usize] += 1;
    *prev_dc = dc;
    let mut mask = nz_mask & !1u64;
    if mask == 0 {
        ac_freq[0] += 1;
        return;
    }
    let mut prev_pos = 0u32;
    while mask != 0 {
        let pos = mask.trailing_zeros();
        let mut zrun = (pos - prev_pos - 1) as u8;
        while zrun > 15 {
            ac_freq[0xF0] += 1;
            zrun -= 16;
        }
        let sym = (zrun << 4) | get_num_bits(zz[pos as usize]);
        ac_freq[sym as usize] += 1;
        prev_pos = pos;
        mask &= mask - 1;
    }
    if prev_pos < 63 {
        ac_freq[0] += 1;
    }
}

/// Exact Parseval `64×` squared error of a quantized zigzag block against a 4-block SoA FDCT lane.
#[inline(always)]
pub(super) fn soa_lane_parseval_sq_64x(
    soa: &[[i32; 4]; 64],
    lane: usize,
    zz: &[i16; 64],
    qt: &QTable,
) -> u64 {
    let mut sq = 0u64;
    for zi in 0..64usize {
        let nat = ZIGZAG[zi] as usize;
        let d = i32::from(qt.raw[nat]) << 3;
        let e = i64::from(soa[nat][lane]) - i64::from(zz[zi]) * i64::from(d);
        sq += (e * e) as u64;
    }
    sq
}

pub(super) struct SmartHuffFreqs {
    pub(super) y_dc: [u32; 257],
    pub(super) y_ac: [u32; 257],
    pub(super) c_dc: [u32; 257],
    pub(super) c_ac: [u32; 257],
}

impl SmartHuffFreqs {
    pub(super) fn new() -> Self {
        let mut s = Self {
            y_dc: [0u32; 257],
            y_ac: [0u32; 257],
            c_dc: [0u32; 257],
            c_ac: [0u32; 257],
        };
        s.y_dc[256] = 1;
        s.y_ac[256] = 1;
        s.c_dc[256] = 1;
        s.c_ac[256] = 1;
        s
    }
}

/// Process all `4:4:4` (`F_1_1`) 8×8 MCUs (`Y, Cb, Cr`) with spatially-adaptive Viterbi DP Trellis.
/// Returns `(y_quant_err_64x, c_quant_err_64x)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn encode_smart_rgb_444_blocks(
    rgb: &[u8],
    row_stride: usize,
    w: usize,
    h: usize,
    qt_y: &QTable,
    qt_c: &QTable,
    costs: &TrellisBitCosts,
    base_jnd_y: f32,
    base_jnd_c: f32,
    track_psnr: bool,
    y_strip: &mut Vec<u8>,
    cb_strip: &mut Vec<u8>,
    cr_strip: &mut Vec<u8>,
    zz_blocks: &mut Vec<[i16; 64]>,
    nz_masks: &mut Vec<u64>,
    freqs: &mut SmartHuffFreqs,
) -> (u64, u64) {
    let bw = w.div_ceil(8);
    let bh = h.div_ceil(8);
    let mcu_w = bw * 8;
    let total_blocks = bw * bh * 3;
    y_strip.resize(8 * mcu_w, 0);
    cb_strip.resize(8 * mcu_w, 0);
    cr_strip.resize(8 * mcu_w, 0);
    zz_blocks.resize(total_blocks, [0i16; 64]);
    nz_masks.resize(total_blocks, 0);

    let mut prev_y_dc = 0i16;
    let mut prev_cb_dc = 0i16;
    let mut prev_cr_dc = 0i16;
    let mut y_quant_err_64x: u64 = 0;
    let mut c_quant_err_64x: u64 = 0;
    let mut blk_idx = 0usize;

    for by_i in 0..bh {
        let y_base = by_i * 8;
        for r in 0..8 {
            let sy = (y_base + r).min(h - 1);
            let src = &rgb[sy * row_stride..sy * row_stride + w * 3];
            let off = r * mcu_w;
            rgb_to_ycbcr_444_simd(
                src,
                &mut y_strip[off..off + w],
                &mut cb_strip[off..off + w],
                &mut cr_strip[off..off + w],
            );
            if w < mcu_w {
                let ly = y_strip[off + w - 1];
                let lcb = cb_strip[off + w - 1];
                let lcr = cr_strip[off + w - 1];
                y_strip[off + w..off + mcu_w].fill(ly);
                cb_strip[off + w..off + mcu_w].fill(lcb);
                cr_strip[off + w..off + mcu_w].fill(lcr);
            }
        }

        // Process 4 horizontal 8×8 blocks per batch on 4-wide NEON SoA FDCT + quantize + CTZ trellis!
        let mut bx_i = 0usize;
        while bx_i < bw {
            let batch_len = (bw - bx_i).min(4);
            let xs = [
                bx_i * 8,
                (bx_i + 1).min(bw - 1) * 8,
                (bx_i + 2).min(bw - 1) * 8,
                (bx_i + 3).min(bw - 1) * 8,
            ];
            let mut profs = [BlockProfile::CONSTANT; 4];
            for lane in 0..batch_len {
                profs[lane] = classify_luma_strip_block(y_strip, mcu_w, xs[lane], 0);
            }
            let all_y_const = profs[..batch_len]
                .iter()
                .all(|p| *p == BlockProfile::CONSTANT);

            let mut y_soa = [[0i32; 4]; 64];
            let mut y_zz = [[0i16; 64]; 4];
            let mut y_masks = [0u64; 4];
            if !all_y_const {
                for r in 0..8 {
                    let ro = r * mcu_w;
                    load_4rows_to_soa(
                        &y_strip[ro + xs[0]..ro + xs[0] + 8],
                        &y_strip[ro + xs[1]..ro + xs[1] + 8],
                        &y_strip[ro + xs[2]..ro + xs[2] + 8],
                        &y_strip[ro + xs[3]..ro + xs[3] + 8],
                        &mut y_soa[r * 8..(r + 1) * 8],
                    );
                }
                fdct_4blocks_soa(&mut y_soa);
                (y_masks, _) = quantize_4blocks_soa::<false>(&y_soa, qt_y, &mut y_zz);
            }

            let mut cb_soa = [[0i32; 4]; 64];
            let mut cr_soa = [[0i32; 4]; 64];
            for r in 0..8 {
                let ro = r * mcu_w;
                load_4rows_to_soa(
                    &cb_strip[ro + xs[0]..ro + xs[0] + 8],
                    &cb_strip[ro + xs[1]..ro + xs[1] + 8],
                    &cb_strip[ro + xs[2]..ro + xs[2] + 8],
                    &cb_strip[ro + xs[3]..ro + xs[3] + 8],
                    &mut cb_soa[r * 8..(r + 1) * 8],
                );
                load_4rows_to_soa(
                    &cr_strip[ro + xs[0]..ro + xs[0] + 8],
                    &cr_strip[ro + xs[1]..ro + xs[1] + 8],
                    &cr_strip[ro + xs[2]..ro + xs[2] + 8],
                    &cr_strip[ro + xs[3]..ro + xs[3] + 8],
                    &mut cr_soa[r * 8..(r + 1) * 8],
                );
            }
            fdct_4blocks_soa(&mut cb_soa);
            fdct_4blocks_soa(&mut cr_soa);
            let mut cb_zz = [[0i16; 64]; 4];
            let mut cr_zz = [[0i16; 64]; 4];
            let (cb_masks, _) = quantize_4blocks_soa::<false>(&cb_soa, qt_c, &mut cb_zz);
            let (cr_masks, _) = quantize_4blocks_soa::<false>(&cr_soa, qt_c, &mut cr_zz);

            for lane in 0..batch_len {
                let prof = profs[lane];
                let jw_y = base_jnd_y * (256.0 / f32::from(prof.lambda_q8.max(32)));
                let jw_c = base_jnd_c * (256.0 / f32::from(prof.lambda_q8.clamp(96, 540)));

                if all_y_const {
                    let dc_raw = (i32::from(y_strip[xs[lane]]) - 128) * 64;
                    let dc = quantize_coeff(dc_raw, qt_y.recip[0], qt_y.corr[0]);
                    zz_blocks[blk_idx][0] = dc;
                    let my = u64::from(dc != 0);
                    nz_masks[blk_idx] = my;
                    if track_psnr {
                        let e = i64::from(dc_raw)
                            - i64::from(dc) * i64::from(i32::from(qt_y.raw[0]) << 3);
                        y_quant_err_64x += (e * e) as u64;
                    }
                    count_block_huff_masked(
                        &zz_blocks[blk_idx],
                        my,
                        &mut prev_y_dc,
                        &mut freqs.y_dc,
                        &mut freqs.y_ac,
                    );
                } else {
                    let mut my = y_masks[lane];
                    if prof != BlockProfile::CONSTANT && (my & !1u64) != 0 {
                        my = trellis_refine_ac_soa_masked(
                            &y_soa,
                            lane,
                            qt_y,
                            &costs.luma_ac,
                            jw_y,
                            &mut y_zz[lane],
                            my,
                        );
                    }
                    zz_blocks[blk_idx] = y_zz[lane];
                    nz_masks[blk_idx] = my;
                    if track_psnr {
                        y_quant_err_64x +=
                            soa_lane_parseval_sq_64x(&y_soa, lane, &y_zz[lane], qt_y);
                    }
                    count_block_huff_masked(
                        &zz_blocks[blk_idx],
                        my,
                        &mut prev_y_dc,
                        &mut freqs.y_dc,
                        &mut freqs.y_ac,
                    );
                }
                blk_idx += 1;

                let mcb = trellis_refine_ac_soa_masked(
                    &cb_soa,
                    lane,
                    qt_c,
                    &costs.chroma_ac,
                    jw_c,
                    &mut cb_zz[lane],
                    cb_masks[lane],
                );
                zz_blocks[blk_idx] = cb_zz[lane];
                nz_masks[blk_idx] = mcb;
                if track_psnr {
                    c_quant_err_64x += soa_lane_parseval_sq_64x(&cb_soa, lane, &cb_zz[lane], qt_c);
                }
                count_block_huff_masked(
                    &zz_blocks[blk_idx],
                    mcb,
                    &mut prev_cb_dc,
                    &mut freqs.c_dc,
                    &mut freqs.c_ac,
                );
                blk_idx += 1;

                let mcr = trellis_refine_ac_soa_masked(
                    &cr_soa,
                    lane,
                    qt_c,
                    &costs.chroma_ac,
                    jw_c,
                    &mut cr_zz[lane],
                    cr_masks[lane],
                );
                zz_blocks[blk_idx] = cr_zz[lane];
                nz_masks[blk_idx] = mcr;
                if track_psnr {
                    c_quant_err_64x += soa_lane_parseval_sq_64x(&cr_soa, lane, &cr_zz[lane], qt_c);
                }
                count_block_huff_masked(
                    &zz_blocks[blk_idx],
                    mcr,
                    &mut prev_cr_dc,
                    &mut freqs.c_dc,
                    &mut freqs.c_ac,
                );
                blk_idx += 1;
            }
            bx_i += batch_len;
        }
    }

    (y_quant_err_64x, c_quant_err_64x)
}

/// Pass 2: Build 4 exact optimal Huffman tables and write a Baseline SOF0 RGB JPEG via CTZ masks.
#[allow(clippy::too_many_arguments)]
pub(super) fn write_smart_rgb_huff_jpeg(
    w16: u16,
    h16: u16,
    is_420: bool,
    qt_y: &QTable,
    qt_c: &QTable,
    freqs: SmartHuffFreqs,
    zz_blocks: &[[i16; 64]],
    nz_masks: &[u64],
) -> Vec<u8> {
    let y_dc_tbl = HuffTable::new_optimized(freqs.y_dc);
    let y_ac_tbl = HuffTable::new_optimized(freqs.y_ac);
    let c_dc_tbl = HuffTable::new_optimized(freqs.c_dc);
    let c_ac_tbl = HuffTable::new_optimized(freqs.c_ac);

    let est = ((usize::from(w16) * usize::from(h16)) / 4).clamp(4096, 4 * 1024 * 1024);
    let mut out = Vec::with_capacity(est);
    let y_hv = if is_420 { 0x22 } else { 0x11 };
    write_jfif_and_sof(
        &mut out,
        w16,
        h16,
        &[(1, y_hv, 0), (2, 0x11, 1), (3, 0x11, 1)],
        qt_y,
        qt_c,
    );
    write_dht(&mut out, 0x00, &y_dc_tbl);
    write_dht(&mut out, 0x10, &y_ac_tbl);
    write_dht(&mut out, 0x01, &c_dc_tbl);
    write_dht(&mut out, 0x11, &c_ac_tbl);
    out.extend_from_slice(&[
        0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01, 0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3F, 0x00,
    ]);

    let mut writer = FastBitWriter::new(&mut out);
    let mut p_y = 0i16;
    let mut p_cb = 0i16;
    let mut p_cr = 0i16;
    if is_420 {
        for (zb, mb) in zz_blocks.chunks_exact(6).zip(nz_masks.chunks_exact(6)) {
            for i in 0..4 {
                p_y = writer.write_block_masked(&zb[i], mb[i], p_y, &y_dc_tbl, &y_ac_tbl);
            }
            p_cb = writer.write_block_masked(&zb[4], mb[4], p_cb, &c_dc_tbl, &c_ac_tbl);
            p_cr = writer.write_block_masked(&zb[5], mb[5], p_cr, &c_dc_tbl, &c_ac_tbl);
        }
    } else {
        for (zb, mb) in zz_blocks.chunks_exact(3).zip(nz_masks.chunks_exact(3)) {
            p_y = writer.write_block_masked(&zb[0], mb[0], p_y, &y_dc_tbl, &y_ac_tbl);
            p_cb = writer.write_block_masked(&zb[1], mb[1], p_cb, &c_dc_tbl, &c_ac_tbl);
            p_cr = writer.write_block_masked(&zb[2], mb[2], p_cr, &c_dc_tbl, &c_ac_tbl);
        }
    }
    writer.finalize();
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

/// Compute conservative PSNR estimate from tracked box-4:2:0 subsampling & Parseval errors.
#[inline]
pub(super) fn compute_smart_rgb_psnr(
    w: usize,
    h: usize,
    is_420: bool,
    kaleido_3: bool,
    sub_err_rgb: u64,
    y_quant_err_64x: u64,
    c_quant_err_64x: u64,
) -> f64 {
    let y_sq = y_quant_err_64x as f64 / 64.0;
    let c_sq = c_quant_err_64x as f64 / 64.0;
    let px = (w * h).max(1) as f64;
    let mse = if kaleido_3 {
        (0.78 * y_sq + 0.22 * (c_sq * 4.0)) / px
    } else {
        let quant_rgb_sq = if is_420 {
            3.0 * y_sq + 4.0 * 1.45 * c_sq
        } else {
            3.0 * y_sq + 1.45 * c_sq
        };
        (sub_err_rgb as f64 + quant_rgb_sq) / (px * 3.0)
    };
    if mse <= 1e-6 {
        99.0
    } else {
        10.0 * (255.0 * 255.0 / mse).log10()
    }
}
