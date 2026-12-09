//! Next-gen PNG encoder (`color_type=0` Grayscale & `color_type=3` Indexed `PLTE`, bit depths
//! 1 / 2 / 4 / 8) using:
//! - Hardware SIMD 5-filter scanlines (`None`, `Sub`, `Up`, `Average`, `Paeth`)
//! - Fast `libdeflate` L2 strategy racing (`All-None` vs `All-Up` vs hysteresis-aware `Adaptive`)
//! - High-ratio SIMD `libdeflate` L7/L9 final IDAT compression (thread-local reusable compressors)
//! - Hardware ARMv8 `__crc32d` / slice-by-8 IEEE CRC-32.

use anyhow::{Result, bail};
use libdeflater::{CompressionLvl, Compressor};
use std::cell::RefCell;

struct PngScratch {
    comp_fast: Compressor,
    comp_l7: Compressor,
    comp_l9: Compressor,
    buf_none: Vec<u8>,
    buf_up: Vec<u8>,
    buf_adapt: Vec<u8>,
    prev_row: Vec<u8>,
    f_sub: Vec<u8>,
    f_up: Vec<u8>,
    f_avg: Vec<u8>,
    f_paeth: Vec<u8>,
    probe_out: Vec<u8>,
}

impl PngScratch {
    fn new() -> Self {
        Self {
            comp_fast: Compressor::new(CompressionLvl::new(2).expect("valid libdeflate level 2")),
            comp_l7: Compressor::new(CompressionLvl::new(7).expect("valid libdeflate level 7")),
            comp_l9: Compressor::new(CompressionLvl::new(9).expect("valid libdeflate level 9")),
            buf_none: Vec::new(),
            buf_up: Vec::new(),
            buf_adapt: Vec::new(),
            prev_row: Vec::new(),
            f_sub: Vec::new(),
            f_up: Vec::new(),
            f_avg: Vec::new(),
            f_paeth: Vec::new(),
            probe_out: Vec::new(),
        }
    }
}

thread_local! {
    static PNG_SCRATCH: RefCell<PngScratch> = RefCell::new(PngScratch::new());
}

#[inline]
fn write_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let crc = crate::simd::crc32_ieee_fast(chunk_type, data);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn compress_zlib_into(comp: &mut Compressor, input: &[u8], out: &mut Vec<u8>) -> Result<usize> {
    let bound = comp.zlib_compress_bound(input.len());
    out.resize(bound, 0);
    let written = comp
        .zlib_compress(input, out)
        .map_err(|e| anyhow::anyhow!("libdeflate zlib compress failed: {e:?}"))?;
    out.truncate(written);
    Ok(written)
}

/// Encode pre-packed scanlines into a minimal optimal-deflate Grayscale (`color_type=0`) or
/// Indexed Palette (`color_type=3`) PNG.
///
/// - `bit_depth`: `1`, `2`, `4`, or `8`
/// - `palette`: `None` -> Grayscale (`color_type=0`); `Some(&[[r,g,b]])` -> Indexed (`color_type=3`)
pub(super) fn encode_packed_png(
    width: u32,
    height: u32,
    bit_depth: u8,
    palette: Option<&[[u8; 3]]>,
    packed_rows: &[u8],
    row_bytes: usize,
) -> Result<Vec<u8>> {
    let h = height as usize;
    if width == 0 || h == 0 || row_bytes == 0 || packed_rows.len() < row_bytes * h {
        bail!("Invalid packed PNG dimensions or buffer size");
    }
    let color_type: u8 = if palette.is_some() { 3 } else { 0 };
    let filt_len = (row_bytes + 1) * h;

    PNG_SCRATCH.with(|cell| -> Result<Vec<u8>> {
        let mut s = cell.borrow_mut();
        let PngScratch {
            comp_fast,
            comp_l7,
            comp_l9,
            buf_none,
            buf_up,
            buf_adapt,
            prev_row,
            f_sub,
            f_up,
            f_avg,
            f_paeth,
            probe_out,
        } = &mut *s;

        buf_none.clear();
        buf_none.reserve(filt_len);
        buf_up.clear();
        buf_up.reserve(filt_len);
        buf_adapt.clear();
        buf_adapt.reserve(filt_len);
        prev_row.resize(row_bytes, 0);
        prev_row.fill(0);
        f_sub.resize(row_bytes, 0);
        f_up.resize(row_bytes, 0);
        f_avg.resize(row_bytes, 0);
        f_paeth.resize(row_bytes, 0);

        let full_five = bit_depth >= 4;
        let mut last_filter = 0u8;

        for y in 0..h {
            let cur = &packed_rows[y * row_bytes..(y + 1) * row_bytes];
            let (s_none, s_sub, s_up) =
                crate::simd::png_filter_row_simd(cur, prev_row, f_sub, f_up);

            // Candidate 0: All-None (often king for packed 1-bit/2-bit & flat frequency-indexed art)
            buf_none.push(0);
            buf_none.extend_from_slice(cur);

            // Candidate 1: All-Up (vertical XOR/delta — unbroken LZ77 streaks on manga borders/tones)
            buf_up.push(2);
            buf_up.extend_from_slice(f_up);

            // Candidate 2: Hysteresis-aware Adaptive (None/Up for <=2-bit; all 5 filters for >=4-bit)
            let (s_avg, s_paeth) = if full_five {
                (
                    crate::simd::png_filter_avg_row_simd(cur, prev_row, f_avg),
                    crate::simd::png_filter_paeth_row_simd(cur, prev_row, f_paeth),
                )
            } else {
                (u64::MAX, u64::MAX)
            };

            // Give a small 10% hysteresis bonus to the previous row's filter so adaptive filtering
            // doesn't thrash filter bytes and fracture LZ77 matches across consecutive rows.
            let adj = |score: u64, f: u8| -> u64 {
                if score == u64::MAX {
                    u64::MAX
                } else if f == last_filter {
                    score.saturating_mul(90) / 100
                } else {
                    score
                }
            };

            let cands = if full_five {
                [
                    (0u8, adj(s_none, 0)),
                    (1u8, adj(s_sub, 1)),
                    (2u8, adj(s_up, 2)),
                    (3u8, adj(s_avg, 3)),
                    (4u8, adj(s_paeth, 4)),
                ]
            } else {
                [
                    (0u8, adj(s_none, 0)),
                    (1u8, u64::MAX),
                    (2u8, adj(s_up, 2)),
                    (3u8, u64::MAX),
                    (4u8, u64::MAX),
                ]
            };

            let mut best_f = 0u8;
            let mut best_sc = u64::MAX;
            for (f, sc) in cands {
                if sc < best_sc {
                    best_sc = sc;
                    best_f = f;
                }
            }
            last_filter = best_f;
            buf_adapt.push(best_f);
            match best_f {
                0 => buf_adapt.extend_from_slice(cur),
                1 => buf_adapt.extend_from_slice(f_sub),
                2 => buf_adapt.extend_from_slice(f_up),
                3 => buf_adapt.extend_from_slice(f_avg),
                _ => buf_adapt.extend_from_slice(f_paeth),
            }
            prev_row.copy_from_slice(cur);
        }

        // Ultra-fast L2 race (~0.2 ms) to pick the winning filter strategy, then compress ONLY
        // the winner at high-ratio L9 (compact/1-2 bit) or L7 (larger 4/8-bit)!
        let len_none = compress_zlib_into(comp_fast, buf_none, probe_out)?;
        let len_up = compress_zlib_into(comp_fast, buf_up, probe_out)?;
        let len_adapt = compress_zlib_into(comp_fast, buf_adapt, probe_out)?;

        let winner: &[u8] = if len_none <= len_up && len_none <= len_adapt {
            buf_none.as_slice()
        } else if len_up <= len_adapt {
            buf_up.as_slice()
        } else {
            buf_adapt.as_slice()
        };

        // Level 9 (`libdeflate` highest greedy/lazy-extended, stronger & faster than zlib L9) on
        // compact streams (<= 450 KB, e.g. 1-bit / 2-bit / small 4-bit); Level 7 on larger 4/8-bit
        // pages (~98% of L10 compression at ~8–10× the throughput!).
        let comp_final = if bit_depth <= 2 || winner.len() <= 450 * 1024 {
            comp_l9
        } else {
            comp_l7
        };
        // Compress directly into reused TLS `probe_out` and assemble the final PNG right here —
        // zero multi-MB `final_idat` allocation and zero temporary `PLTE` `Vec`!
        let idat_len = compress_zlib_into(comp_final, winner, probe_out)?;
        let plte_len = palette.map_or(0, |p| p.len() * 3 + 12);
        let mut out = Vec::with_capacity(8 + 25 + plte_len + idat_len + 24);
        out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&width.to_be_bytes());
        ihdr[4..8].copy_from_slice(&height.to_be_bytes());
        ihdr[8] = bit_depth;
        ihdr[9] = color_type;
        ihdr[10] = 0; // Deflate
        ihdr[11] = 0; // Adaptive filter
        ihdr[12] = 0; // Non-interlaced
        write_png_chunk(&mut out, b"IHDR", &ihdr);
        if let Some(pal) = palette {
            let mut plte = [0u8; 768];
            let n = pal.len().min(256);
            for (i, &[r, g, b]) in pal[..n].iter().enumerate() {
                plte[i * 3] = r;
                plte[i * 3 + 1] = g;
                plte[i * 3 + 2] = b;
            }
            write_png_chunk(&mut out, b"PLTE", &plte[..n * 3]);
        }
        write_png_chunk(&mut out, b"IDAT", &probe_out[..idat_len]);
        write_png_chunk(&mut out, b"IEND", &[]);

        // Cap thread-local scratch buffers after very large pages.
        if buf_none.capacity() > 6 * 1024 * 1024 {
            buf_none.clear();
            buf_none.shrink_to(1024 * 1024);
            buf_up.clear();
            buf_up.shrink_to(1024 * 1024);
            buf_adapt.clear();
            buf_adapt.shrink_to(1024 * 1024);
            probe_out.clear();
            probe_out.shrink_to(1024 * 1024);
        }
        Ok(out)
    })
}
