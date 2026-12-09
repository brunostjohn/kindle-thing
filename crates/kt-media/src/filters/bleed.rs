//! White-paper scan artifact cleanup using L1-resident 5-row ring buffers + hardware SIMD:
//! - [`remove_bleed_through_luma`]: van Herk / Gil-Werman O(1)-per-pixel max dilation + NEON
//!   16-bit candidate masks & 5×5 dark-ink guard for physical scan bleed-through removal.
//! - [`denoise_speech_bubbles_luma`]: NEON 16-bit candidate mask + branchless 5×5 window for
//!   JPEG 8×8 DCT mosquito ringing removal inside white speech bubbles & gutters.

use crate::simd::dark_mask_row_simd;

#[inline(always)]
fn vmax_slices_u8(a: &[u8], b: &[u8], dst: &mut [u8]) {
    let n = dst.len();
    let mut i = 0usize;
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        while i + 16 <= n {
            let va = vld1q_u8(a.as_ptr().add(i));
            let vb = vld1q_u8(b.as_ptr().add(i));
            vst1q_u8(dst.as_mut_ptr().add(i), vmaxq_u8(va, vb));
            i += 16;
        }
    }
    while i < n {
        dst[i] = a[i].max(b[i]);
        i += 1;
    }
}

/// Bit-exact 19-tap (`radius = 9`) horizontal max dilation via 5-step SIMD logarithmic shift-max
/// (`1 + 2 + 4 + 8 + overlap(3) = 19` taps) in L1-resident padded row buffers (~15× faster than
/// scalar van Herk, zero sequential dependency chain).
fn dilate_1d_rows_r9_simd(
    src: &[u8],
    dst: &mut [u8],
    buf_a: &mut Vec<u8>,
    buf_b: &mut Vec<u8>,
    w: usize,
    h: usize,
) {
    const R: usize = 9;
    buf_a.resize(w + 2 * R, 0);
    buf_b.resize(w + 2 * R, 0);
    for y in 0..h {
        let srow = &src[y * w..(y + 1) * w];
        let drow = &mut dst[y * w..(y + 1) * w];
        let (chunks, rem) = srow.as_chunks::<8>();
        if chunks.iter().all(|c| u64::from_ne_bytes(*c) == u64::MAX)
            && rem.iter().all(|&v| v == 255)
        {
            drow.fill(255);
            continue;
        }
        buf_a[..R].fill(srow[0]);
        buf_a[R..R + w].copy_from_slice(srow);
        buf_a[R + w..2 * R + w].fill(srow[w - 1]);
        // 5 logarithmic shift-max passes: widths 2 -> 4 -> 8 -> 16 -> 19 (exact [-9..=+9]).
        vmax_slices_u8(&buf_a[..w + 17], &buf_a[1..w + 18], &mut buf_b[..w + 17]);
        vmax_slices_u8(&buf_b[..w + 15], &buf_b[2..w + 17], &mut buf_a[..w + 15]);
        vmax_slices_u8(&buf_a[..w + 11], &buf_a[4..w + 15], &mut buf_b[..w + 11]);
        vmax_slices_u8(&buf_b[..w + 3], &buf_b[8..w + 11], &mut buf_a[..w + 3]);
        vmax_slices_u8(&buf_a[..w], &buf_a[3..w + 3], drow);
    }
}

/// Row-major van Herk vertical max dilation with SIMD `vmax_slices_u8` inner loops.
fn dilate_1d_cols_vh(
    src: &[u8],
    dst: &mut [u8],
    fwd: &mut Vec<u8>,
    bwd: &mut Vec<u8>,
    w: usize,
    h: usize,
    radius: usize,
) {
    let k = 2 * radius + 1;
    let n = w * h;
    fwd.resize(n, 0);
    bwd.resize(n, 0);
    let mut by = 0usize;
    while by < h {
        let end = (by + k).min(h);
        fwd[by * w..(by + 1) * w].copy_from_slice(&src[by * w..(by + 1) * w]);
        for y in (by + 1)..end {
            let (prev_all, cur_all) = fwd.split_at_mut(y * w);
            vmax_slices_u8(
                &prev_all[(y - 1) * w..],
                &src[y * w..(y + 1) * w],
                &mut cur_all[..w],
            );
        }
        bwd[(end - 1) * w..end * w].copy_from_slice(&src[(end - 1) * w..end * w]);
        for y in (by..end - 1).rev() {
            let (cur_all, next_all) = bwd.split_at_mut((y + 1) * w);
            vmax_slices_u8(
                &next_all[..w],
                &src[y * w..(y + 1) * w],
                &mut cur_all[y * w..(y + 1) * w],
            );
        }
        by = end;
    }
    for y in 0..h {
        let t = y.saturating_sub(radius);
        let b = (y + radius).min(h - 1);
        vmax_slices_u8(
            &bwd[t * w..(t + 1) * w],
            &fwd[b * w..(b + 1) * w],
            &mut dst[y * w..(y + 1) * w],
        );
    }
}

thread_local! {
    // [pooled, tmp, fwd, bwd, src_ring]
    static BLEED_SCRATCH: std::cell::RefCell<[Vec<u8>; 5]> =
        const { std::cell::RefCell::new([Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()]) };
}

/// Remove faint physical-scan bleed-through (`205..=244`) on white-paper monochrome pages.
/// Reuses thread-local half-res dilation scratch + a flat `5 * w` L1-resident ring buffer.
pub fn remove_bleed_through_luma(luma: &mut [u8], width: u32, height: u32) -> bool {
    let (w, h) = (width as usize, height as usize);
    if w < 64 || h < 64 || luma.len() != w.saturating_mul(h) {
        return false;
    }

    let (white_cnt, ghost_cnt) = crate::simd::bleed_prescan_simd(luma);
    if white_cnt * 5 < luma.len() || ghost_cnt * 100 < luma.len() {
        return false;
    }

    BLEED_SCRATCH.with(|cell| {
        let mut s = cell.borrow_mut();
        let [pooled, tmp, fwd, bwd, src_ring] = &mut *s;

        let hw = w.div_ceil(2);
        let hh = h.div_ceil(2);
        let hn = hw * hh;
        pooled.resize(hn, 0);
        tmp.resize(hn, 0);
        for hy in 0..hh {
            let y0 = hy * 2;
            let y1 = (y0 + 1).min(h - 1);
            let r0 = &luma[y0 * w..(y0 + 1) * w];
            let r1 = &luma[y1 * w..(y1 + 1) * w];
            let dst = &mut pooled[hy * hw..(hy + 1) * hw];
            crate::simd::pool_max_2x2_row_simd(r0, r1, dst);
        }
        dilate_1d_rows_r9_simd(pooled, tmp, fwd, bwd, hw, hh);
        dilate_1d_cols_vh(tmp, pooled, fwd, bwd, hw, hh, 9);

        src_ring.resize(5 * w, 0);
        for r in 0..5.min(h) {
            src_ring[r * w..(r + 1) * w].copy_from_slice(&luma[r * w..(r + 1) * w]);
        }

        let mut modified = false;
        for y in 2..h - 2 {
            if y > 2 {
                let nr = y + 2;
                let slot = (nr % 5) * w;
                src_ring[slot..slot + w].copy_from_slice(&luma[nr * w..(nr + 1) * w]);
            }
            let s_rows = [
                &src_ring[((y - 2) % 5) * w..((y - 2) % 5 + 1) * w],
                &src_ring[((y - 1) % 5) * w..((y - 1) % 5 + 1) * w],
                &src_ring[(y % 5) * w..(y % 5 + 1) * w],
                &src_ring[((y + 1) % 5) * w..((y + 1) % 5 + 1) * w],
                &src_ring[((y + 2) % 5) * w..((y + 2) % 5 + 1) * w],
            ];
            let (r_up, r_mid, r_dn) = (s_rows[1], s_rows[2], s_rows[3]);
            let bg_row = &pooled[(y >> 1) * hw..];
            let dst_row = &mut luma[y * w..(y + 1) * w];

            let mut clean_bleed_px = |cx: usize| {
                let v = r_mid[cx];
                let gx = r_mid[cx + 1].abs_diff(r_mid[cx - 1]);
                let gy = r_dn[cx].abs_diff(r_up[cx]);
                if gx.max(gy) > 22 {
                    return;
                }
                let has_dark = {
                    #[cfg(target_arch = "aarch64")]
                    if cx + 6 <= w {
                        // SAFETY: `cx >= 2` and `cx + 6 <= w` keeps 8-byte loads in-bounds.
                        unsafe {
                            use std::arch::aarch64::*;
                            const PAD: [u8; 8] = [0, 0, 0, 0, 0, 255, 255, 255];
                            let pad = vld1_u8(PAD.as_ptr());
                            let mut mn = vdup_n_u8(255);
                            for r in s_rows {
                                mn = vmin_u8(mn, vorr_u8(vld1_u8(r.as_ptr().add(cx - 2)), pad));
                            }
                            vminv_u8(mn) <= 165
                        }
                    } else {
                        s_rows
                            .iter()
                            .any(|r| r[cx - 2..=cx + 2].iter().any(|&nb| nb <= 165))
                    }
                    #[cfg(not(target_arch = "aarch64"))]
                    {
                        s_rows
                            .iter()
                            .any(|r| r[cx - 2..=cx + 2].iter().any(|&nb| nb <= 165))
                    }
                };
                if has_dark {
                    return;
                }
                let cleaned = if v >= 224 {
                    255
                } else {
                    let t = (u16::from(v - 205) * 255) / 19;
                    (u16::from(v) + ((255 - u16::from(v)) * t) / 255).min(255) as u8
                };
                if cleaned != v {
                    dst_row[cx] = cleaned;
                    modified = true;
                }
            };

            let mut x = 2usize;
            while x + 16 <= w - 2 {
                let mut mask = crate::simd::bleed_cand_mask_16_simd(r_mid, bg_row, x);
                #[cfg(target_arch = "aarch64")]
                if mask != 0 {
                    // Filter out high-gradient edges (`gx.max(gy) > 22`) 16-wide before 5×5 check.
                    // SAFETY: `2 <= x` and `x + 16 <= w - 2` keeps `x-1..x+17` in-bounds.
                    let g_mask = unsafe {
                        use std::arch::aarch64::*;
                        const BITS: [u8; 16] =
                            [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
                        let gx = vabdq_u8(
                            vld1q_u8(r_mid.as_ptr().add(x + 1)),
                            vld1q_u8(r_mid.as_ptr().add(x - 1)),
                        );
                        let gy = vabdq_u8(
                            vld1q_u8(r_dn.as_ptr().add(x)),
                            vld1q_u8(r_up.as_ptr().add(x)),
                        );
                        let ok = vcleq_u8(vmaxq_u8(gx, gy), vdupq_n_u8(22));
                        let bm = vandq_u8(ok, vld1q_u8(BITS.as_ptr()));
                        u16::from(vaddv_u8(vget_low_u8(bm)))
                            | (u16::from(vaddv_u8(vget_high_u8(bm))) << 8)
                    };
                    mask &= g_mask;
                }
                while mask != 0 {
                    let cx = x + mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    clean_bleed_px(cx);
                }
                x += 16;
            }
            for cx in x..w - 2 {
                if (205..=244).contains(&r_mid[cx]) && bg_row[cx >> 1] >= 246 {
                    clean_bleed_px(cx);
                }
            }
        }
        if pooled.capacity() > 4 * 1024 * 1024 {
            for b in [pooled, tmp, fwd, bwd] {
                b.clear();
                b.shrink_to(1024 * 1024);
            }
        }
        modified
    })
}

#[inline(always)]
fn denoise_bubble_px(s_rows: [&[u8]; 5], cx: usize, v: u8, dst: &mut u8) -> bool {
    let ok = {
        #[cfg(target_arch = "aarch64")]
        if cx + 6 <= s_rows[0].len() {
            // SAFETY: `cx >= 2` and `cx + 6 <= r.len()` guarantees 8-byte read `cx-2..cx+6` in-bounds.
            unsafe {
                use std::arch::aarch64::*;
                const ONE5: [u8; 8] = [1, 1, 1, 1, 1, 0, 0, 0];
                let one5 = vld1_u8(ONE5.as_ptr());
                let (v244, v218, v95) = (vdup_n_u8(244), vdup_n_u8(218), vdup_n_u8(95));
                let (mut pw, mut pa, mut mid) = (vdup_n_u8(0), vdup_n_u8(0), vdup_n_u8(0));
                for r in s_rows {
                    let b = vld1_u8(r.as_ptr().add(cx - 2));
                    pw = vadd_u8(pw, vand_u8(vcge_u8(b, v244), one5));
                    pa = vadd_u8(pa, vand_u8(vcge_u8(b, v218), one5));
                    mid = vadd_u8(
                        mid,
                        vand_u8(vand_u8(vcgt_u8(b, v95), vclt_u8(b, v218)), one5),
                    );
                }
                vaddv_u8(pa) >= 11 && vaddv_u8(pw) >= 4 && vaddv_u8(mid) <= 2
            }
        } else {
            denoise_bubble_window_scalar(s_rows, cx)
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            denoise_bubble_window_scalar(s_rows, cx)
        }
    };
    if ok {
        let cleaned = if v >= 235 {
            255
        } else {
            let t = (u16::from(v - 218) * 255) / 17;
            (u16::from(v) + ((255 - u16::from(v)) * t) / 255).min(255) as u8
        };
        if cleaned != v {
            *dst = cleaned;
            return true;
        }
    }
    false
}

#[inline(always)]
fn denoise_bubble_window_scalar(s_rows: [&[u8]; 5], cx: usize) -> bool {
    let (mut paper_cnt, mut pure_white_cnt, mut mid_cnt) = (0u8, 0u8, 0u8);
    for r in s_rows {
        for &nb in &r[cx - 2..=cx + 2] {
            if nb >= 244 {
                pure_white_cnt += 1;
                paper_cnt += 1;
            } else if nb >= 218 {
                paper_cnt += 1;
            } else if nb > 95 {
                mid_cnt += 1;
                if mid_cnt > 2 {
                    return false;
                }
            }
        }
    }
    paper_cnt >= 11 && pure_white_cnt >= 4
}

/// Clean faint JPEG 8×8 DCT mosquito ringing (`luma in 218..=253`) inside white speech bubbles
/// and gutters surrounding crisp dark ink/text, leaving mid-gray screentones & shading untouched.
pub fn denoise_speech_bubbles_luma(luma: &mut [u8], width: u32, height: u32) -> bool {
    let (w, h) = (width as usize, height as usize);
    if w < 16 || h < 16 || luma.len() != w.saturating_mul(h) {
        return false;
    }
    let (bright_white, has_dark) = crate::simd::speech_bubble_prescan_simd(luma);
    if bright_white.saturating_mul(10) < luma.len() || !has_dark {
        return false;
    }

    thread_local! {
        static RING: std::cell::RefCell<[Vec<u8>; 2]> =
            const { std::cell::RefCell::new([Vec::new(), Vec::new()]) };
    }
    RING.with(|cell| {
        let mut rings = cell.borrow_mut();
        let [src_ring, dark_ring] = &mut *rings;
        src_ring.resize(5 * w, 0);
        dark_ring.resize(5 * w, 0);
        for r in 0..5.min(h) {
            let o = r * w;
            src_ring[o..o + w].copy_from_slice(&luma[o..o + w]);
            dark_mask_row_simd(&src_ring[o..o + w], &mut dark_ring[o..o + w]);
        }

        let mut modified = false;
        for y in 2..h - 2 {
            if y > 2 {
                let nr = y + 2;
                let o = (nr % 5) * w;
                src_ring[o..o + w].copy_from_slice(&luma[nr * w..(nr + 1) * w]);
                dark_mask_row_simd(&src_ring[o..o + w], &mut dark_ring[o..o + w]);
            }
            let offs = [
                ((y - 2) % 5) * w,
                ((y - 1) % 5) * w,
                (y % 5) * w,
                ((y + 1) % 5) * w,
                ((y + 2) % 5) * w,
            ];
            let d_rows = offs.map(|o| &dark_ring[o..o + w]);
            let s_rows = offs.map(|o| &src_ring[o..o + w]);
            let (d0, d1, d2, d3, d4) = (d_rows[0], d_rows[1], d_rows[2], d_rows[3], d_rows[4]);
            let s_mid = s_rows[2];
            let row_dst = &mut luma[y * w..(y + 1) * w];

            let mut x = 2usize;
            while x + 16 <= w - 2 {
                let mut mask =
                    crate::simd::speech_bubble_cand_mask_16_simd(s_mid, d0, d1, d2, d3, d4, x);
                while mask != 0 {
                    let cx = x + mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    if denoise_bubble_px(s_rows, cx, s_mid[cx], &mut row_dst[cx]) {
                        modified = true;
                    }
                }
                x += 16;
            }
            for cx in x..w - 2 {
                let v = s_mid[cx];
                if (218..=253).contains(&v)
                    && (d0[cx] | d1[cx] | d2[cx] | d3[cx] | d4[cx]) != 0
                    && denoise_bubble_px(s_rows, cx, v, &mut row_dst[cx])
                {
                    modified = true;
                }
            }
        }
        modified
    })
}
