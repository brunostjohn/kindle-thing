//! Explicit `x86_64` SSE2 hardware SIMD kernels (bit-exact with `scalar.rs` / `compress.rs`).

#![cfg(target_arch = "x86_64")]

use std::arch::x86_64::*;

#[target_feature(enable = "sse2")]
unsafe fn sad_signed_abs_sse2(v: __m128i, zero: __m128i) -> u64 {
    let neg = _mm_sub_epi8(zero, v);
    let abs_d = _mm_min_epu8(v, neg);
    let sad = _mm_sad_epu8(abs_d, zero);
    let mut lanes = [0u64; 2];
    unsafe { _mm_storeu_si128(lanes.as_mut_ptr() as *mut __m128i, sad) };
    lanes[0] + lanes[1]
}

/// 16-byte-per-iteration SSE2 squared-error accumulator (`_mm_madd_epi16`).
#[target_feature(enable = "sse2")]
unsafe fn mse_sq_sum_u8_sse2(a: &[u8], b: &[u8]) -> u64 {
    let n = a.len().min(b.len());
    let mut total = 0u64;
    let mut i = 0usize;
    let zero = _mm_setzero_si128();
    while i + 16 <= n {
        let end = (i + 32_768).min(n & !15);
        let mut acc = _mm_setzero_si128();
        while i + 16 <= end {
            let (va, vb) = unsafe {
                (
                    _mm_loadu_si128(a.as_ptr().add(i) as *const __m128i),
                    _mm_loadu_si128(b.as_ptr().add(i) as *const __m128i),
                )
            };
            let d = _mm_or_si128(_mm_subs_epu8(va, vb), _mm_subs_epu8(vb, va));
            let d_lo = _mm_unpacklo_epi8(d, zero);
            let d_hi = _mm_unpackhi_epi8(d, zero);
            acc = _mm_add_epi32(acc, _mm_madd_epi16(d_lo, d_lo));
            acc = _mm_add_epi32(acc, _mm_madd_epi16(d_hi, d_hi));
            i += 16;
        }
        let mut lanes = [0u32; 4];
        unsafe { _mm_storeu_si128(lanes.as_mut_ptr() as *mut __m128i, acc) };
        total +=
            u64::from(lanes[0]) + u64::from(lanes[1]) + u64::from(lanes[2]) + u64::from(lanes[3]);
    }
    while i < n {
        let d = a[i].abs_diff(b[i]) as u64;
        total += d * d;
        i += 1;
    }
    total
}

#[target_feature(enable = "sse2")]
unsafe fn dark_mask_row_sse2(row: &[u8], dst: &mut [u8]) {
    let w = row.len().min(dst.len());
    if w < 24 {
        super::scalar::dark_mask_row_scalar(&row[..w], &mut dst[..w]);
        return;
    }
    let bias = _mm_set1_epi8(-128i8);
    let lim = _mm_set1_epi8((96u8 ^ 0x80) as i8);
    let one = _mm_set1_epi8(1);
    let mut x = 2usize;
    while x + 16 <= w - 2 {
        let (v0, v1, v2, v3, v4) = unsafe {
            (
                _mm_loadu_si128(row.as_ptr().add(x - 2) as *const __m128i),
                _mm_loadu_si128(row.as_ptr().add(x - 1) as *const __m128i),
                _mm_loadu_si128(row.as_ptr().add(x) as *const __m128i),
                _mm_loadu_si128(row.as_ptr().add(x + 1) as *const __m128i),
                _mm_loadu_si128(row.as_ptr().add(x + 2) as *const __m128i),
            )
        };
        let m0 = _mm_cmplt_epi8(_mm_xor_si128(v0, bias), lim);
        let m1 = _mm_cmplt_epi8(_mm_xor_si128(v1, bias), lim);
        let m2 = _mm_cmplt_epi8(_mm_xor_si128(v2, bias), lim);
        let m3 = _mm_cmplt_epi8(_mm_xor_si128(v3, bias), lim);
        let m4 = _mm_cmplt_epi8(_mm_xor_si128(v4, bias), lim);
        let any = _mm_or_si128(_mm_or_si128(_mm_or_si128(m0, m1), _mm_or_si128(m2, m3)), m4);
        unsafe {
            _mm_storeu_si128(
                dst.as_mut_ptr().add(x) as *mut __m128i,
                _mm_and_si128(any, one),
            );
        }
        x += 16;
    }
    for &idx in &[0usize, 1] {
        dst[idx] = u8::from(
            row[idx.saturating_sub(2)..=(idx + 2).min(w - 1)]
                .iter()
                .any(|&v| v <= 95),
        );
    }
    for (idx, slot) in dst.iter_mut().enumerate().take(w).skip(x) {
        *slot = u8::from(
            row[idx.saturating_sub(2)..=(idx + 2).min(w - 1)]
                .iter()
                .any(|&v| v <= 95),
        );
    }
}

#[target_feature(enable = "sse2")]
unsafe fn png_filter_row_sse2(
    cur: &[u8],
    prev: &[u8],
    out_sub: &mut [u8],
    out_up: &mut [u8],
) -> (u64, u64, u64) {
    let n = cur.len();
    if n < 32 {
        return super::scalar::png_filter_row_scalar(cur, prev, out_sub, out_up);
    }
    out_sub[0] = cur[0];
    out_up[0] = cur[0].wrapping_sub(prev[0]);
    let mut s_none = u64::from((cur[0] as i8).unsigned_abs());
    let mut s_sub = s_none;
    let mut s_up = u64::from((out_up[0] as i8).unsigned_abs());
    let zero = _mm_setzero_si128();
    let mut x = 1usize;
    while x + 16 <= n {
        let (vc, va, vb) = unsafe {
            (
                _mm_loadu_si128(cur.as_ptr().add(x) as *const __m128i),
                _mm_loadu_si128(cur.as_ptr().add(x - 1) as *const __m128i),
                _mm_loadu_si128(prev.as_ptr().add(x) as *const __m128i),
            )
        };
        let vsub = _mm_sub_epi8(vc, va);
        let vup = _mm_sub_epi8(vc, vb);
        unsafe {
            _mm_storeu_si128(out_sub.as_mut_ptr().add(x) as *mut __m128i, vsub);
            _mm_storeu_si128(out_up.as_mut_ptr().add(x) as *mut __m128i, vup);
            s_none += sad_signed_abs_sse2(vc, zero);
            s_sub += sad_signed_abs_sse2(vsub, zero);
            s_up += sad_signed_abs_sse2(vup, zero);
        }
        x += 16;
    }
    while x < n {
        let c = cur[x];
        let ds = c.wrapping_sub(cur[x - 1]);
        let du = c.wrapping_sub(prev[x]);
        out_sub[x] = ds;
        out_up[x] = du;
        s_none += u64::from((c as i8).unsigned_abs());
        s_sub += u64::from((ds as i8).unsigned_abs());
        s_up += u64::from((du as i8).unsigned_abs());
        x += 1;
    }
    (s_none, s_sub, s_up)
}

#[target_feature(enable = "sse2")]
unsafe fn png_filter_avg_row_sse2(cur: &[u8], prev: &[u8], out_avg: &mut [u8]) -> u64 {
    let n = cur.len();
    if n < 32 {
        return super::compress::png_filter_avg_row_scalar(cur, prev, out_avg);
    }
    let d0 = cur[0].wrapping_sub(prev[0] >> 1);
    out_avg[0] = d0;
    let mut score = u64::from((d0 as i8).unsigned_abs());
    let zero = _mm_setzero_si128();
    let mask7f = _mm_set1_epi8(0x7F);
    let mut x = 1usize;
    while x + 16 <= n {
        let (vc, va, vb) = unsafe {
            (
                _mm_loadu_si128(cur.as_ptr().add(x) as *const __m128i),
                _mm_loadu_si128(cur.as_ptr().add(x - 1) as *const __m128i),
                _mm_loadu_si128(prev.as_ptr().add(x) as *const __m128i),
            )
        };
        let avg = _mm_add_epi8(
            _mm_and_si128(va, vb),
            _mm_and_si128(_mm_srli_epi16(_mm_xor_si128(va, vb), 1), mask7f),
        );
        let vd = _mm_sub_epi8(vc, avg);
        unsafe {
            _mm_storeu_si128(out_avg.as_mut_ptr().add(x) as *mut __m128i, vd);
            score += sad_signed_abs_sse2(vd, zero);
        }
        x += 16;
    }
    let mut left = cur[x - 1];
    while x < n {
        let pred = ((u16::from(left) + u16::from(prev[x])) >> 1) as u8;
        let d = cur[x].wrapping_sub(pred);
        out_avg[x] = d;
        score += u64::from((d as i8).unsigned_abs());
        left = cur[x];
        x += 1;
    }
    score
}

#[target_feature(enable = "sse2")]
unsafe fn png_filter_paeth_row_sse2(cur: &[u8], prev: &[u8], out_paeth: &mut [u8]) -> u64 {
    let n = cur.len();
    if n < 32 {
        return super::scalar::png_filter_paeth_row_scalar(cur, prev, out_paeth);
    }
    let d0 = cur[0].wrapping_sub(prev[0]);
    out_paeth[0] = d0;
    let mut score = u64::from((d0 as i8).unsigned_abs());
    let zero = _mm_setzero_si128();
    let abs16 = |v: __m128i| -> __m128i {
        let m = _mm_srai_epi16(v, 15);
        _mm_sub_epi16(_mm_xor_si128(v, m), m)
    };
    let mut x = 1usize;
    while x + 8 <= n {
        let (vc8, va8, vb8, vc_tl8) = unsafe {
            (
                _mm_loadl_epi64(cur.as_ptr().add(x) as *const __m128i),
                _mm_loadl_epi64(cur.as_ptr().add(x - 1) as *const __m128i),
                _mm_loadl_epi64(prev.as_ptr().add(x) as *const __m128i),
                _mm_loadl_epi64(prev.as_ptr().add(x - 1) as *const __m128i),
            )
        };
        let a = _mm_unpacklo_epi8(va8, zero);
        let b = _mm_unpacklo_epi8(vb8, zero);
        let c = _mm_unpacklo_epi8(vc_tl8, zero);
        let pa = abs16(_mm_sub_epi16(b, c));
        let pb = abs16(_mm_sub_epi16(a, c));
        let pc = abs16(_mm_sub_epi16(_mm_add_epi16(a, b), _mm_add_epi16(c, c)));
        // `pa <= pb && pa <= pc` -> a; else `pb <= pc` -> b; else c
        let pa_le_pb = _mm_cmpgt_epi16(pa, pb); // inverted: true when pa > pb
        let pa_le_pc = _mm_cmpgt_epi16(pa, pc);
        let pick_a = _mm_andnot_si128(_mm_or_si128(pa_le_pb, pa_le_pc), _mm_set1_epi16(-1));
        let pick_b = _mm_andnot_si128(_mm_cmpgt_epi16(pb, pc), _mm_set1_epi16(-1));
        let bc = _mm_or_si128(_mm_and_si128(pick_b, b), _mm_andnot_si128(pick_b, c));
        let pred16 = _mm_or_si128(_mm_and_si128(pick_a, a), _mm_andnot_si128(pick_a, bc));
        let pred8 = _mm_packus_epi16(pred16, zero);
        let vd8 = _mm_sub_epi8(vc8, pred8);
        let mut tmp = [0u8; 8];
        unsafe { _mm_storel_epi64(tmp.as_mut_ptr() as *mut __m128i, vd8) };
        out_paeth[x..x + 8].copy_from_slice(&tmp);
        for &d in &tmp {
            score += u64::from((d as i8).unsigned_abs());
        }
        x += 8;
    }
    while x < n {
        let a = i16::from(cur[x - 1]);
        let b = i16::from(prev[x]);
        let c = i16::from(prev[x - 1]);
        let p = a + b - c;
        let pa = (p - a).abs();
        let pb = (p - b).abs();
        let pc = (p - c).abs();
        let pred = if pa <= pb && pa <= pc {
            a
        } else if pb <= pc {
            b
        } else {
            c
        } as u8;
        let d = cur[x].wrapping_sub(pred);
        out_paeth[x] = d;
        score += u64::from((d as i8).unsigned_abs());
        x += 1;
    }
    score
}

#[target_feature(enable = "sse2")]
unsafe fn quantize_2bit_thresh_row_sse2(row: &[u8], thresholds: [u8; 3], dst: &mut [u8]) {
    let w = row.len();
    let row_bytes = w.div_ceil(4);
    if w < 16 {
        super::compress::quantize_2bit_thresh_row_scalar(row, thresholds, dst);
        return;
    }
    let bias = _mm_set1_epi8(-128i8);
    let t0 = _mm_set1_epi8((thresholds[0] ^ 0x80) as i8);
    let t1 = _mm_set1_epi8((thresholds[1] ^ 0x80) as i8);
    let t2 = _mm_set1_epi8((thresholds[2] ^ 0x80) as i8);
    let one = _mm_set1_epi8(1);
    let mut x = 0usize;
    let mut di = 0usize;
    while x + 16 <= w {
        let v = unsafe { _mm_loadu_si128(row.as_ptr().add(x) as *const __m128i) };
        let vb = _mm_xor_si128(v, bias);
        // `v >= t` <=> `!(vb < tb)`
        let q0 = _mm_andnot_si128(_mm_cmplt_epi8(vb, t0), one);
        let q1 = _mm_andnot_si128(_mm_cmplt_epi8(vb, t1), one);
        let q2 = _mm_andnot_si128(_mm_cmplt_epi8(vb, t2), one);
        let q = _mm_add_epi8(_mm_add_epi8(q0, q1), q2);
        let mut qs = [0u8; 16];
        unsafe { _mm_storeu_si128(qs.as_mut_ptr() as *mut __m128i, q) };
        for g in 0..4 {
            dst[di + g] =
                (qs[g * 4] << 6) | (qs[g * 4 + 1] << 4) | (qs[g * 4 + 2] << 2) | qs[g * 4 + 3];
        }
        x += 16;
        di += 4;
    }
    if x < w {
        dst[di..row_bytes].fill(0);
        for (idx, &v) in row.iter().enumerate().skip(x) {
            let q = u8::from(v >= thresholds[0])
                + u8::from(v >= thresholds[1])
                + u8::from(v >= thresholds[2]);
            dst[idx >> 2] |= q << (6 - ((idx & 3) * 2));
        }
    }
}

#[target_feature(enable = "sse2")]
unsafe fn score_tile_8x8_fast_reject_sse2(luma: &[u8], w: usize, x0: usize, y0: usize) -> bool {
    let zero = _mm_setzero_si128();
    let mut vmin = _mm_set1_epi8(-1);
    let mut vmax = zero;
    let mut vsum = zero;
    for r in (0..8).step_by(2) {
        let r0 = unsafe { _mm_loadl_epi64(luma.as_ptr().add((y0 + r) * w + x0) as *const __m128i) };
        let r1 =
            unsafe { _mm_loadl_epi64(luma.as_ptr().add((y0 + r + 1) * w + x0) as *const __m128i) };
        let pair = _mm_unpacklo_epi64(r0, r1);
        vmin = _mm_min_epu8(vmin, pair);
        vmax = _mm_max_epu8(vmax, pair);
        vsum = _mm_add_epi64(vsum, _mm_sad_epu8(pair, zero));
    }
    vmin = _mm_min_epu8(vmin, _mm_srli_si128(vmin, 8));
    vmin = _mm_min_epu8(vmin, _mm_srli_si128(vmin, 4));
    vmin = _mm_min_epu8(vmin, _mm_srli_si128(vmin, 2));
    vmin = _mm_min_epu8(vmin, _mm_srli_si128(vmin, 1));
    vmax = _mm_max_epu8(vmax, _mm_srli_si128(vmax, 8));
    vmax = _mm_max_epu8(vmax, _mm_srli_si128(vmax, 4));
    vmax = _mm_max_epu8(vmax, _mm_srli_si128(vmax, 2));
    vmax = _mm_max_epu8(vmax, _mm_srli_si128(vmax, 1));
    let mn = (_mm_cvtsi128_si32(vmin) & 0xFF) as u8;
    let mx = (_mm_cvtsi128_si32(vmax) & 0xFF) as u8;
    if mx - mn < 22 {
        return true;
    }
    let mut sums = [0u64; 2];
    unsafe { _mm_storeu_si128(sums.as_mut_ptr() as *mut __m128i, vsum) };
    let mean = ((sums[0] + sums[1]) >> 6) as u32;
    !(36..=234).contains(&mean)
}

#[target_feature(enable = "sse2")]
unsafe fn pool_max_2x2_row_sse2(r0: &[u8], r1: &[u8], dst: &mut [u8]) {
    let w = r0.len();
    let mask_lo = _mm_set1_epi16(0x00FF);
    let mut x = 0usize;
    let mut di = 0usize;
    while x + 32 <= w {
        let (a0, b0, a1, b1) = unsafe {
            (
                _mm_loadu_si128(r0.as_ptr().add(x) as *const __m128i),
                _mm_loadu_si128(r1.as_ptr().add(x) as *const __m128i),
                _mm_loadu_si128(r0.as_ptr().add(x + 16) as *const __m128i),
                _mm_loadu_si128(r1.as_ptr().add(x + 16) as *const __m128i),
            )
        };
        let m0 = _mm_max_epu8(a0, b0);
        let m1 = _mm_max_epu8(a1, b1);
        let p0 = _mm_max_epu8(_mm_and_si128(m0, mask_lo), _mm_srli_epi16(m0, 8));
        let p1 = _mm_max_epu8(_mm_and_si128(m1, mask_lo), _mm_srli_epi16(m1, 8));
        let out = _mm_packus_epi16(p0, p1);
        unsafe { _mm_storeu_si128(dst.as_mut_ptr().add(di) as *mut __m128i, out) };
        x += 32;
        di += 16;
    }
    while di < dst.len() {
        let x0 = di * 2;
        let x1 = (x0 + 1).min(w - 1);
        dst[di] = r0[x0].max(r0[x1]).max(r1[x0]).max(r1[x1]);
        di += 1;
    }
}

#[target_feature(enable = "sse2")]
unsafe fn box_blur_v_step_sse2(
    acc: &mut [f32],
    add_row: &[f32],
    sub_row: &[f32],
    dst_row: &mut [f32],
    inv_win: f32,
) {
    let n = acc.len();
    let vinv = _mm_set1_ps(inv_win);
    let mut x = 0usize;
    while x + 4 <= n {
        let va = unsafe { _mm_loadu_ps(acc.as_ptr().add(x)) };
        let vadd = unsafe { _mm_loadu_ps(add_row.as_ptr().add(x)) };
        let vsub = unsafe { _mm_loadu_ps(sub_row.as_ptr().add(x)) };
        let next = _mm_add_ps(va, _mm_sub_ps(vadd, vsub));
        let out = _mm_mul_ps(next, vinv);
        unsafe {
            _mm_storeu_ps(acc.as_mut_ptr().add(x), next);
            _mm_storeu_ps(dst_row.as_mut_ptr().add(x), out);
        }
        x += 4;
    }
    while x < n {
        acc[x] += add_row[x] - sub_row[x];
        dst_row[x] = acc[x] * inv_win;
        x += 1;
    }
}

#[target_feature(enable = "sse2")]
unsafe fn bleed_has_candidate_16_sse2(chunk: &[u8; 16]) -> bool {
    let v = unsafe { _mm_loadu_si128(chunk.as_ptr() as *const __m128i) };
    // `205 <= v <= 244` <=> `(v - 205) <= 39` unsigned <=> `((v - 205) ^ 0x80) < (40 ^ 0x80)`
    let shifted = _mm_sub_epi8(v, _mm_set1_epi8(205u8 as i8));
    let bias = _mm_set1_epi8(-128i8);
    let m = _mm_cmplt_epi8(
        _mm_xor_si128(shifted, bias),
        _mm_set1_epi8((40u8 ^ 0x80) as i8),
    );
    _mm_movemask_epi8(m) != 0
}

#[target_feature(enable = "sse2")]
unsafe fn speech_bubble_cand_mask_16_sse2(
    s_mid: &[u8],
    d0: &[u8],
    d1: &[u8],
    d2: &[u8],
    d3: &[u8],
    d4: &[u8],
    x: usize,
) -> u16 {
    let v0 = unsafe { _mm_loadu_si128(d0.as_ptr().add(x) as *const __m128i) };
    let v1 = unsafe { _mm_loadu_si128(d1.as_ptr().add(x) as *const __m128i) };
    let v2 = unsafe { _mm_loadu_si128(d2.as_ptr().add(x) as *const __m128i) };
    let v3 = unsafe { _mm_loadu_si128(d3.as_ptr().add(x) as *const __m128i) };
    let v4 = unsafe { _mm_loadu_si128(d4.as_ptr().add(x) as *const __m128i) };
    let all = _mm_or_si128(_mm_or_si128(_mm_or_si128(v0, v1), _mm_or_si128(v2, v3)), v4);
    let v = unsafe { _mm_loadu_si128(s_mid.as_ptr().add(x) as *const __m128i) };
    // Unsigned `218..=253` == signed `-38..=-3`, i.e. `v > -39 && v < -2`.
    let in_rng = _mm_and_si128(
        _mm_cmpgt_epi8(v, _mm_set1_epi8(-39)),
        _mm_cmplt_epi8(v, _mm_set1_epi8(-2)),
    );
    let cand = _mm_andnot_si128(_mm_cmpeq_epi8(all, _mm_setzero_si128()), in_rng);
    _mm_movemask_epi8(cand) as u16
}

pub(crate) fn mse_sq_sum_u8_x86(a: &[u8], b: &[u8]) -> u64 {
    unsafe { mse_sq_sum_u8_sse2(a, b) }
}
pub(crate) fn dark_mask_row_x86(row: &[u8], dst: &mut [u8]) {
    unsafe { dark_mask_row_sse2(row, dst) }
}
pub(crate) fn png_filter_row_x86(
    cur: &[u8],
    prev: &[u8],
    out_sub: &mut [u8],
    out_up: &mut [u8],
) -> (u64, u64, u64) {
    unsafe { png_filter_row_sse2(cur, prev, out_sub, out_up) }
}
pub(crate) fn png_filter_avg_row_x86(cur: &[u8], prev: &[u8], out_avg: &mut [u8]) -> u64 {
    unsafe { png_filter_avg_row_sse2(cur, prev, out_avg) }
}
pub(crate) fn png_filter_paeth_row_x86(cur: &[u8], prev: &[u8], out_paeth: &mut [u8]) -> u64 {
    unsafe { png_filter_paeth_row_sse2(cur, prev, out_paeth) }
}
pub(crate) fn quantize_2bit_thresh_row_x86(row: &[u8], thresholds: [u8; 3], dst: &mut [u8]) {
    unsafe { quantize_2bit_thresh_row_sse2(row, thresholds, dst) }
}
pub(crate) fn score_tile_8x8_fast_reject_x86(luma: &[u8], w: usize, x0: usize, y0: usize) -> bool {
    unsafe { score_tile_8x8_fast_reject_sse2(luma, w, x0, y0) }
}
pub(crate) fn pool_max_2x2_row_x86(r0: &[u8], r1: &[u8], dst: &mut [u8]) {
    unsafe { pool_max_2x2_row_sse2(r0, r1, dst) }
}
pub(crate) fn box_blur_v_step_x86(
    acc: &mut [f32],
    add_row: &[f32],
    sub_row: &[f32],
    dst_row: &mut [f32],
    inv_win: f32,
) {
    unsafe { box_blur_v_step_sse2(acc, add_row, sub_row, dst_row, inv_win) }
}
pub(crate) fn bleed_has_candidate_16_x86(chunk: &[u8; 16]) -> bool {
    unsafe { bleed_has_candidate_16_sse2(chunk) }
}
pub(crate) fn speech_bubble_cand_mask_16_x86(
    s_mid: &[u8],
    d0: &[u8],
    d1: &[u8],
    d2: &[u8],
    d3: &[u8],
    d4: &[u8],
    x: usize,
) -> u16 {
    unsafe { speech_bubble_cand_mask_16_sse2(s_mid, d0, d1, d2, d3, d4, x) }
}
