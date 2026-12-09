//! Portable bit-exact scalar fallbacks and reference kernels for `crate::simd`.
#![allow(dead_code)]

use std::sync::OnceLock;

#[inline(always)]
pub(super) fn rgb_to_y_px(r: u8, g: u8, b: u8) -> u8 {
    ((19595 * i32::from(r) + 38470 * i32::from(g) + 7471 * i32::from(b) + 0x7FFF) >> 16) as u8
}

#[inline(always)]
pub(super) fn rgb_to_ycbcr_px(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let r = i32::from(r);
    let g = i32::from(g);
    let b = i32::from(b);
    let y = (19595 * r + 38470 * g + 7471 * b + 0x7FFF) >> 16;
    let cb = (-11059 * r - 21709 * g + 32768 * b + (128 << 16) + 0x7FFF) >> 16;
    let cr = (32768 * r - 27439 * g - 5329 * b + (128 << 16) + 0x7FFF) >> 16;
    (y as u8, cb as u8, cr as u8)
}

pub(crate) fn rgb_to_luma_scalar(rgb: &[u8], dst: &mut [u8]) {
    for (out, &[r, g, b]) in dst.iter_mut().zip(rgb.as_chunks::<3>().0.iter()) {
        *out = ((77u16 * u16::from(r) + 150 * u16::from(g) + 29 * u16::from(b) + 128) >> 8) as u8;
    }
}

pub(crate) fn rgb_to_y_row_scalar(rgb: &[u8], y_out: &mut [u8]) {
    for (out, &[r, g, b]) in y_out.iter_mut().zip(rgb.as_chunks::<3>().0.iter()) {
        *out = rgb_to_y_px(r, g, b);
    }
}

pub(crate) fn rgb_to_ycbcr_444_scalar(
    rgb: &[u8],
    y_out: &mut [u8],
    cb_out: &mut [u8],
    cr_out: &mut [u8],
) {
    for (((&[r, g, b], yp), cbp), crp) in rgb
        .as_chunks::<3>()
        .0
        .iter()
        .zip(y_out.iter_mut())
        .zip(cb_out.iter_mut())
        .zip(cr_out.iter_mut())
    {
        let (y, cb, cr) = rgb_to_ycbcr_px(r, g, b);
        *yp = y;
        *cbp = cb;
        *crp = cr;
    }
}

pub(crate) fn rgb_to_ycbcr_420_even_scalar(
    rgb: &[u8],
    y_out: &mut [u8],
    cb_out: &mut [u8],
    cr_out: &mut [u8],
) {
    let pairs = cb_out.len().min(cr_out.len()).min(y_out.len() / 2);
    let (src_pairs, _) = rgb[..pairs * 6].as_chunks::<6>();
    let (y_pairs, _) = y_out[..pairs * 2].as_chunks_mut::<2>();
    for (((px2, yp), cbp), crp) in src_pairs
        .iter()
        .zip(y_pairs.iter_mut())
        .zip(cb_out[..pairs].iter_mut())
        .zip(cr_out[..pairs].iter_mut())
    {
        let (y0, cb0, cr0) = rgb_to_ycbcr_px(px2[0], px2[1], px2[2]);
        yp[0] = y0;
        *cbp = cb0;
        *crp = cr0;
        yp[1] = rgb_to_y_px(px2[3], px2[4], px2[5]);
    }
}

pub(crate) fn is_bw_pass1_scalar(rgb: &[u8]) -> (u64, u64, u64, u8) {
    let pixels = rgb.as_chunks::<3>().0;
    let mut sum_r: u64 = 0;
    let mut sum_g: u64 = 0;
    let mut sum_b: u64 = 0;
    let mut max_raw_chroma: u8 = 0;
    for chunk in pixels.chunks(16_384) {
        let mut cr: u32 = 0;
        let mut cg: u32 = 0;
        let mut cb: u32 = 0;
        let mut cmax: u8 = 0;
        for &[r, g, b] in chunk {
            cr += u32::from(r);
            cg += u32::from(g);
            cb += u32::from(b);
            let hi = r.max(g).max(b);
            let lo = r.min(g).min(b);
            cmax = cmax.max(hi - lo);
        }
        sum_r += u64::from(cr);
        sum_g += u64::from(cg);
        sum_b += u64::from(cb);
        max_raw_chroma = max_raw_chroma.max(cmax);
    }
    (sum_r, sum_g, sum_b, max_raw_chroma)
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn quantize_4bit_px_scalar(
    v: u8,
    left: u8,
    right: u8,
    up: u8,
    dn: u8,
    left4: u8,
    right4: u8,
    up4: u8,
    dn4: u8,
    bn: u8,
) -> u8 {
    if v <= 10 {
        return 0;
    }
    if v >= 245 {
        return 15;
    }
    let grad1 = v
        .abs_diff(left)
        .max(v.abs_diff(right))
        .max(v.abs_diff(up))
        .max(v.abs_diff(dn));
    let wide_grad = left4.abs_diff(right4).max(up4.abs_diff(dn4));
    // Crisp edges (`grad1 > 24`) AND flat uniform gray fills (`wide_grad < 3`) quantize cleanly
    // without blue noise — preserving razor-sharp lettering while keeping flat tones 50:1 LZ77-friendly.
    if grad1 > 24 || wide_grad < 3 {
        return ((u16::from(v) * 15 + 127) / 255) as u8;
    }
    let n = i16::from(bn) - 128;
    let dither = (n * 17) >> 8;
    let adj = (i16::from(v) + dither).clamp(0, 255) as u16;
    ((adj * 15 + 127) / 255) as u8
}

pub(crate) fn quantize_4bit_row_scalar(
    row: &[u8],
    row_up: &[u8],
    row_dn: &[u8],
    row_up4: &[u8],
    row_dn4: &[u8],
    bn_row: &[u8; 32],
    dst_packed: &mut [u8],
) {
    let w = row.len();
    for x in 0..w {
        let v = row[x];
        let left = row[x.saturating_sub(1)];
        let right = row[(x + 1).min(w - 1)];
        let left4 = row[x.saturating_sub(4)];
        let right4 = row[(x + 4).min(w - 1)];
        let q = quantize_4bit_px_scalar(
            v,
            left,
            right,
            row_up[x],
            row_dn[x],
            left4,
            right4,
            row_up4[x],
            row_dn4[x],
            bn_row[x & 31],
        );
        if (x & 1) == 0 {
            dst_packed[x >> 1] = q << 4;
        } else {
            dst_packed[x >> 1] |= q;
        }
    }
}

/// Exact 2-bit anti-aliased Grayscale PNG packer (`0, 85, 170, 255`, 4 pixels/byte MSB-first).
pub(crate) fn quantize_2bit_row_scalar(row: &[u8], dst_packed: &mut [u8]) {
    let w = row.len();
    let row_bytes = w.div_ceil(4);
    dst_packed[..row_bytes].fill(0);
    for (x, &v) in row.iter().enumerate() {
        let q = ((u16::from(v) * 3 + 127) / 255) as u8;
        dst_packed[x >> 2] |= q << (6 - ((x & 3) * 2));
    }
}

#[inline(always)]
pub(crate) fn paeth_predictor_scalar(a: u8, b: u8, c: u8) -> u8 {
    let ai = i32::from(a);
    let bi = i32::from(b);
    let ci = i32::from(c);
    let pa = (bi - ci).abs();
    let pb = (ai - ci).abs();
    let pc = ((ai - ci) + (bi - ci)).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

pub(crate) fn png_filter_paeth_row_scalar(cur: &[u8], prev: &[u8], out_paeth: &mut [u8]) -> u64 {
    let mut score = 0u64;
    let mut a = 0u8;
    let mut c = 0u8;
    for x in 0..cur.len() {
        let b = prev[x];
        let p = paeth_predictor_scalar(a, b, c);
        let d = cur[x].wrapping_sub(p);
        out_paeth[x] = d;
        score += u64::from((d as i8).unsigned_abs());
        a = cur[x];
        c = b;
    }
    score
}

pub(crate) fn png_filter_row_scalar(
    cur: &[u8],
    prev: &[u8],
    out_sub: &mut [u8],
    out_up: &mut [u8],
) -> (u64, u64, u64) {
    let mut score_none = 0u64;
    let mut score_sub = 0u64;
    let mut score_up = 0u64;
    let mut left = 0u8;
    for x in 0..cur.len() {
        let b = cur[x];
        let s = b.wrapping_sub(left);
        let u = b.wrapping_sub(prev[x]);
        out_sub[x] = s;
        out_up[x] = u;
        left = b;
        score_none += u64::from((b as i8).unsigned_abs());
        score_sub += u64::from((s as i8).unsigned_abs());
        score_up += u64::from((u as i8).unsigned_abs());
    }
    (score_none, score_sub, score_up)
}

pub(crate) fn dark_mask_row_scalar(row: &[u8], dst: &mut [u8]) {
    let w = row.len();
    dst.fill(0);
    for (x, &px) in row.iter().enumerate() {
        if px <= 95 {
            let lo = x.saturating_sub(2);
            let hi = (x + 2).min(w - 1);
            dst[lo..=hi].fill(1);
        }
    }
}

pub(crate) fn mse_sq_sum_u8_scalar(a: &[u8], b: &[u8]) -> u64 {
    let mut sq_sum: u64 = 0;
    for (ca, cb) in a.chunks(32_768).zip(b.chunks(32_768)) {
        let mut chunk_sum: u32 = 0;
        for (&x, &y) in ca.iter().zip(cb.iter()) {
            let d = x.abs_diff(y) as u32;
            chunk_sum += d * d;
        }
        sq_sum += u64::from(chunk_sum);
    }
    sq_sum
}

/// Slice-by-8 IEEE CRC-32 lookup tables (8 KiB L1-resident, ~6–8× faster than 1-byte table).
fn crc32_tables_8() -> &'static [[u32; 256]; 8] {
    static TABLES: OnceLock<[[u32; 256]; 8]> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut t = [[0u32; 256]; 8];
        for (n, slot) in t[0].iter_mut().enumerate() {
            let mut c = n as u32;
            for _ in 0..8 {
                c = if (c & 1) != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *slot = c;
        }
        for k in 1..8 {
            for n in 0..256 {
                let prev = t[k - 1][n];
                t[k][n] = t[0][(prev & 0xFF) as usize] ^ (prev >> 8);
            }
        }
        t
    })
}

pub(crate) fn crc32_update_slice8(mut crc: u32, data: &[u8]) -> u32 {
    let t = crc32_tables_8();
    let (chunks, rem) = data.as_chunks::<8>();
    for c in chunks {
        let lo = u32::from_le_bytes([c[0], c[1], c[2], c[3]]) ^ crc;
        let hi = u32::from_le_bytes([c[4], c[5], c[6], c[7]]);
        crc = t[7][(lo & 0xFF) as usize]
            ^ t[6][((lo >> 8) & 0xFF) as usize]
            ^ t[5][((lo >> 16) & 0xFF) as usize]
            ^ t[4][(lo >> 24) as usize]
            ^ t[3][(hi & 0xFF) as usize]
            ^ t[2][((hi >> 8) & 0xFF) as usize]
            ^ t[1][((hi >> 16) & 0xFF) as usize]
            ^ t[0][(hi >> 24) as usize];
    }
    for &b in rem {
        crc = t[0][((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}
