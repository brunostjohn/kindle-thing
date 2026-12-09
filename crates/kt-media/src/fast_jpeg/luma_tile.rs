//! Zero-copy strided 4-wide NEON/SIMD Smart Grayscale JPEG encoder for HDV 512×512 tiles & SD
//! fallbacks: psychovisual `DQT` + SIMD block profiles + CTZ-masked Viterbi DP AC Trellis +
//! 2-pass optimal Huffman tables.

use super::{
    fdct::fdct_4blocks_soa,
    huffman::{FastBitWriter, HuffTable, write_dht, write_jfif_and_sof},
    rgb_simd::{load_4rows_to_soa, quantize_4blocks_soa},
    rgb_smart_444::count_block_huff_masked,
    tables::{psycho_chroma_qtable, psycho_luma_qtable, quantize_coeff},
    trellis::{
        BlockProfile, classify_luma_strip_block, default_trellis_bit_costs,
        trellis_refine_ac_soa_masked,
    },
};
use anyhow::{Context, Result};
use std::cell::RefCell;

struct SmartLumaTileScratch {
    strip: Vec<u8>,
    zz_blocks: Vec<[i16; 64]>,
    nz_masks: Vec<u64>,
}

thread_local! {
    static SMART_LUMA_TILE_SCRATCH: RefCell<SmartLumaTileScratch> = const {
        RefCell::new(SmartLumaTileScratch {
            strip: Vec::new(),
            zz_blocks: Vec::new(),
            nz_masks: Vec::new(),
        })
    };
}

/// Zero-copy strided Smart Grayscale JPEG encoder for HDV 512×512 tiles & SD fallbacks.
/// Reads rows directly from `luma` at `y * row_stride` with zero tile-buffer copies, using
/// 4-wide SIMD `fdct_4blocks_soa` + `quantize_4blocks_soa` + CTZ-masked trellis & Huffman.
pub fn encode_smart_luma_tile_jpeg_strided(
    luma: &[u8],
    row_stride: usize,
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>> {
    let w16 = u16::try_from(width).context("Image width exceeds JPEG maximum (65535)")?;
    let h16 = u16::try_from(height).context("Image height exceeds JPEG maximum (65535)")?;
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 {
        anyhow::bail!("Cannot encode empty grayscale tile");
    }

    let qt_y = psycho_luma_qtable(quality);
    let qt_c = psycho_chroma_qtable(quality);
    let costs = default_trellis_bit_costs();
    let bw = w.div_ceil(8);
    let bh = h.div_ceil(8);
    let mcu_w = bw * 8;
    let total_blocks = bw * bh;

    Ok(SMART_LUMA_TILE_SCRATCH.with(|cell| {
        let mut s = cell.borrow_mut();
        let SmartLumaTileScratch {
            strip,
            zz_blocks,
            nz_masks,
        } = &mut *s;

        strip.resize(8 * mcu_w, 0);
        zz_blocks.resize(total_blocks, [0i16; 64]);
        nz_masks.resize(total_blocks, 0);

        let mut dc_freq = [0u32; 257];
        dc_freq[256] = 1;
        let mut ac_freq = [0u32; 257];
        ac_freq[256] = 1;
        let mut prev_dc = 0i16;
        let mut blk_idx = 0usize;

        for by_i in 0..bh {
            let y_base = by_i * 8;
            for r in 0..8 {
                let sy = (y_base + r).min(h - 1);
                let src_row = &luma[sy * row_stride..sy * row_stride + w];
                let dst_row = &mut strip[r * mcu_w..(r + 1) * mcu_w];
                dst_row[..w].copy_from_slice(src_row);
                if w < mcu_w {
                    dst_row[w..].fill(src_row[w - 1]);
                }
            }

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
                    profs[lane] = classify_luma_strip_block(strip, mcu_w, xs[lane], 0);
                }

                if profs[..batch_len]
                    .iter()
                    .all(|p| *p == BlockProfile::CONSTANT)
                {
                    for lane in 0..batch_len {
                        let dc_raw = (i32::from(strip[xs[lane]]) - 128) * 64;
                        let dc = quantize_coeff(dc_raw, qt_y.recip[0], qt_y.corr[0]);
                        zz_blocks[blk_idx][0] = dc;
                        let m = u64::from(dc != 0);
                        nz_masks[blk_idx] = m;
                        count_block_huff_masked(
                            &zz_blocks[blk_idx],
                            m,
                            &mut prev_dc,
                            &mut dc_freq,
                            &mut ac_freq,
                        );
                        blk_idx += 1;
                    }
                } else {
                    let mut y_soa = [[0i32; 4]; 64];
                    for r in 0..8 {
                        let ro = r * mcu_w;
                        load_4rows_to_soa(
                            &strip[ro + xs[0]..ro + xs[0] + 8],
                            &strip[ro + xs[1]..ro + xs[1] + 8],
                            &strip[ro + xs[2]..ro + xs[2] + 8],
                            &strip[ro + xs[3]..ro + xs[3] + 8],
                            &mut y_soa[r * 8..(r + 1) * 8],
                        );
                    }
                    fdct_4blocks_soa(&mut y_soa);
                    let mut y_zz = [[0i16; 64]; 4];
                    let (y_masks, _) = quantize_4blocks_soa::<false>(&y_soa, qt_y, &mut y_zz);

                    for lane in 0..batch_len {
                        let prof = profs[lane];
                        let mut m = y_masks[lane];
                        if prof != BlockProfile::CONSTANT && (m & !1u64) != 0 {
                            let jw = 26.0 * (256.0 / f32::from(prof.lambda_q8.max(32)));
                            m = trellis_refine_ac_soa_masked(
                                &y_soa,
                                lane,
                                qt_y,
                                &costs.luma_ac_fast,
                                jw,
                                &mut y_zz[lane],
                                m,
                            );
                        }
                        zz_blocks[blk_idx] = y_zz[lane];
                        nz_masks[blk_idx] = m;
                        count_block_huff_masked(
                            &zz_blocks[blk_idx],
                            m,
                            &mut prev_dc,
                            &mut dc_freq,
                            &mut ac_freq,
                        );
                        blk_idx += 1;
                    }
                }
                bx_i += batch_len;
            }
        }

        let dc_table = HuffTable::new_optimized(dc_freq);
        let ac_table = HuffTable::new_optimized(ac_freq);

        let est = ((w * h) / 6).clamp(4096, 2 * 1024 * 1024);
        let mut out = Vec::with_capacity(est);
        write_jfif_and_sof(&mut out, w16, h16, &[(0, 0x11, 0)], qt_y, qt_c);
        write_dht(&mut out, 0x00, &dc_table);
        write_dht(&mut out, 0x10, &ac_table);
        out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x00, 0x00, 0x00, 0x3F, 0x00]);

        let mut bw_out = FastBitWriter::new(&mut out);
        let mut prev_dc = 0i16;
        for (zz, &mask) in zz_blocks.iter().zip(nz_masks.iter()) {
            prev_dc = bw_out.write_block_masked(zz, mask, prev_dc, &dc_table, &ac_table);
        }
        bw_out.finalize();
        out.extend_from_slice(&[0xFF, 0xD9]);

        if zz_blocks.capacity() > 65_536 {
            zz_blocks.clear();
            zz_blocks.shrink_to(16_384);
            nz_masks.clear();
            nz_masks.shrink_to(16_384);
        }
        out
    }))
}

/// Contiguous-slice wrapper over [`encode_smart_luma_tile_jpeg_strided`].
pub fn encode_smart_luma_tile_jpeg(
    luma: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>> {
    encode_smart_luma_tile_jpeg_strided(luma, width as usize, width, height, quality)
}
