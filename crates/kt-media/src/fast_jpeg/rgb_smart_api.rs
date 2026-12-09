//! Public Smart RGB JPEG entrypoints and scratch/config types for [`super::rgb_smart`].

use super::rgb_smart::encode_smart_rgb_core;
use anyhow::Result;
use jpeg_encoder::SamplingFactor;
use kt_core::settings::SmartCompressionProfile;

pub(super) struct SmartRgbScratch {
    pub(super) y_strip: Vec<u8>,
    pub(super) cb_strip: Vec<u8>,
    pub(super) cr_strip: Vec<u8>,
    pub(super) zz_blocks: Vec<[i16; 64]>,
    pub(super) nz_masks: Vec<u64>,
    pub(super) dc_raw: Vec<i16>,
    pub(super) dc_skip: Vec<bool>,
}

impl SmartRgbScratch {
    pub(super) const fn new() -> Self {
        Self {
            y_strip: Vec::new(),
            cb_strip: Vec::new(),
            cr_strip: Vec::new(),
            zz_blocks: Vec::new(),
            nz_masks: Vec::new(),
            dc_raw: Vec::new(),
            dc_skip: Vec::new(),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct SmartRgbCfg {
    pub(super) q_luma: u8,
    pub(super) q_chroma: u8,
    pub(super) sampling: SamplingFactor,
    pub(super) jnd_y: f32,
    pub(super) jnd_c: f32,
    pub(super) kaleido_3: bool,
    pub(super) neutral_thresh: u8,
    pub(super) flat_y_thresh: u8,
    pub(super) track_psnr: bool,
}

impl SmartRgbCfg {
    #[allow(clippy::too_many_arguments)]
    pub(super) const fn new(
        q_luma: u8,
        q_chroma: u8,
        sampling: SamplingFactor,
        jnd_y: f32,
        jnd_c: f32,
        kaleido_3: bool,
        neutral_thresh: u8,
        flat_y_thresh: u8,
        track_psnr: bool,
    ) -> Self {
        Self {
            q_luma,
            q_chroma,
            sampling,
            jnd_y,
            jnd_c,
            kaleido_3,
            neutral_thresh,
            flat_y_thresh,
            track_psnr,
        }
    }
}

/// Smart color interior JPEG encoder with SharpYUV 4:2:0, psychovisual DQT,
/// spatially-adaptive Viterbi DP Trellis, 2-pass optimal Huffman, and Kaleido 3 CFA mode.
pub fn encode_smart_rgb_jpeg_with_guard(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    kaleido_3: bool,
) -> Result<(Vec<u8>, f64)> {
    encode_smart_rgb_jpeg_with_profile(
        rgb,
        width,
        height,
        quality,
        kaleido_3,
        SmartCompressionProfile::Default,
    )
}

/// Profile-aware smart color interior JPEG encoder (`Default` / `Crisp` / `Compact`).
pub fn encode_smart_rgb_jpeg_with_profile(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    kaleido_3: bool,
    profile: SmartCompressionProfile,
) -> Result<(Vec<u8>, f64)> {
    let stride = (width as usize).saturating_mul(3);
    let (q_sub, qc_sub, jy, jc, guard_db, nth, fy) = match profile {
        SmartCompressionProfile::Default => (4u8, 9u8, 18.0f32, 13.5f32, 31.8f64, 1u8, 4u8),
        SmartCompressionProfile::Crisp => (0u8, 5u8, 24.0f32, 18.5f32, 33.5f64, 1u8, 2u8),
        SmartCompressionProfile::Compact => (10u8, 15u8, 13.0f32, 9.5f32, 29.8f64, 2u8, 6u8),
    };
    let q = quality.saturating_sub(q_sub).clamp(68, 92);
    let run = |cfg| encode_smart_rgb_core(rgb, stride, width, height, cfg);
    let f420 = SamplingFactor::F_2_2;
    let f444 = SamplingFactor::F_1_1;
    if kaleido_3 {
        let qc = q.saturating_sub(qc_sub).clamp(46, 86);
        let (bytes, psnr) = run(SmartRgbCfg::new(q, qc, f420, jy, jc, true, nth, fy, true))?;
        if psnr >= guard_db {
            return Ok((bytes, psnr));
        }
        return run(SmartRgbCfg::new(
            q.max(88),
            q.max(84),
            f444,
            32.0,
            26.0,
            true,
            0,
            0,
            true,
        ));
    }
    let (b420, p420) = run(SmartRgbCfg::new(
        q,
        q,
        f420,
        jy + 2.0,
        jc + 3.0,
        false,
        nth.min(2),
        fy.min(2),
        true,
    ))?;
    if p420 >= guard_db {
        return Ok((b420, p420));
    }
    let (b444, p444) = run(SmartRgbCfg::new(
        q.max(88),
        q.max(88),
        f444,
        32.0,
        28.0,
        false,
        0,
        0,
        true,
    ))?;
    if p444 >= (guard_db - 0.5) {
        return Ok((b444, p444));
    }
    run(SmartRgbCfg::new(
        98, 98, f444, 64.0, 64.0, false, 0, 0, true,
    ))
}

/// Crispness-preserving Smart `4:4:4` RGB JPEG encoder for covers & lockscreen thumbnails.
pub fn encode_smart_rgb_jpeg_444(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>> {
    let cfg = SmartRgbCfg::new(
        quality,
        quality,
        SamplingFactor::F_1_1,
        36.0,
        32.0,
        false,
        0,
        0,
        false,
    );
    Ok(encode_smart_rgb_core(rgb, (width as usize).saturating_mul(3), width, height, cfg)?.0)
}

/// Zero-copy strided Smart RGB JPEG encoder for HDV 512×512 tiles & SD fallbacks.
pub fn encode_smart_rgb_jpeg_strided(
    rgb: &[u8],
    row_stride: usize,
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>> {
    let qc = quality.saturating_sub(9).clamp(56, 84);
    let cfg = SmartRgbCfg::new(
        quality,
        qc,
        SamplingFactor::F_2_2,
        20.0,
        14.0,
        true,
        1,
        4,
        false,
    );
    Ok(encode_smart_rgb_core(rgb, row_stride, width, height, cfg)?.0)
}

/// Accumulate exact 2×2 box-averaged 4:2:0 subsampling RGB squared error on one 2-row band.
/// Uses the exact identity `Δc = (c_ij - y_ij) - (c_avg - y_avg)` (8-quad NEON on `aarch64`).
#[inline]
pub(super) fn accum_box_420_subsampling_err_band(
    src0: &[u8],
    src1: &[u8],
    y0: &[u8],
    y1: &[u8],
    pairs: usize,
) -> u64 {
    let mut sq = 0u64;
    let mut p = 0usize;
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let two = vdupq_n_s16(2);
        let mut acc = vdupq_n_u32(0);
        let mut blk = 0usize;
        while p + 8 <= pairs {
            let x0 = p * 2;
            let o0 = x0 * 3;
            let rgb0 = vld3q_u8(src0.as_ptr().add(o0));
            let rgb1 = vld3q_u8(src1.as_ptr().add(o0));
            let vy0 = vld1q_u8(y0.as_ptr().add(x0));
            let vy1 = vld1q_u8(y1.as_ptr().add(x0));
            let y0e = vuzp1_u8(vget_low_u8(vy0), vget_high_u8(vy0));
            let y0o = vuzp2_u8(vget_low_u8(vy0), vget_high_u8(vy0));
            let y1e = vuzp1_u8(vget_low_u8(vy1), vget_high_u8(vy1));
            let y1o = vuzp2_u8(vget_low_u8(vy1), vget_high_u8(vy1));
            let c0s = [rgb0.0, rgb0.1, rgb0.2];
            let c1s = [rgb1.0, rgb1.1, rgb1.2];
            for ch in 0..3 {
                let c0 = c0s[ch];
                let c1 = c1s[ch];
                let d00 = vreinterpretq_s16_u16(vsubl_u8(
                    vuzp1_u8(vget_low_u8(c0), vget_high_u8(c0)),
                    y0e,
                ));
                let d10 = vreinterpretq_s16_u16(vsubl_u8(
                    vuzp2_u8(vget_low_u8(c0), vget_high_u8(c0)),
                    y0o,
                ));
                let d01 = vreinterpretq_s16_u16(vsubl_u8(
                    vuzp1_u8(vget_low_u8(c1), vget_high_u8(c1)),
                    y1e,
                ));
                let d11 = vreinterpretq_s16_u16(vsubl_u8(
                    vuzp2_u8(vget_low_u8(c1), vget_high_u8(c1)),
                    y1o,
                ));
                let sum = vaddq_s16(vaddq_s16(d00, d10), vaddq_s16(d01, d11));
                let avg = vshrq_n_s16::<2>(vaddq_s16(sum, two));
                for d in [d00, d10, d01, d11] {
                    let e = vreinterpretq_u16_s16(vabsq_s16(vsubq_s16(d, avg)));
                    let lo = vget_low_u16(e);
                    let hi = vget_high_u16(e);
                    acc = vmlal_u16(acc, lo, lo);
                    acc = vmlal_u16(acc, hi, hi);
                }
            }
            p += 8;
            blk += 1;
            if blk == 64 {
                sq += u64::from(vaddvq_u32(acc));
                acc = vdupq_n_u32(0);
                blk = 0;
            }
        }
        sq += u64::from(vaddvq_u32(acc));
    }
    while p < pairs {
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
        p += 1;
    }
    sq
}

/// Fast NEON-accelerated 8×8 chroma neutrality check for a 16×16 MCU (`Cb` + `Cr` strips).
#[inline]
pub(super) fn is_neutral_chroma_mcu(
    cb_strip: &[u8],
    cr_strip: &[u8],
    cx0: usize,
    cw: usize,
    thresh: u8,
) -> bool {
    let lo = 128u8.saturating_sub(thresh);
    let hi = 128u8.saturating_add(thresh);
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let vlo = vdup_n_u8(lo);
        let vhi = vdup_n_u8(hi);
        let mut bad = vdup_n_u8(0);
        let mut cb_sum = 0u32;
        let mut cr_sum = 0u32;
        for r in 0..8usize {
            let off = r * cw + cx0;
            let cb = vld1_u8(cb_strip.as_ptr().add(off));
            let cr = vld1_u8(cr_strip.as_ptr().add(off));
            bad = vorr_u8(
                bad,
                vorr_u8(
                    vorr_u8(vclt_u8(cb, vlo), vcgt_u8(cb, vhi)),
                    vorr_u8(vclt_u8(cr, vlo), vcgt_u8(cr, vhi)),
                ),
            );
            cb_sum += u32::from(vaddlv_u8(cb));
            cr_sum += u32::from(vaddlv_u8(cr));
        }
        if vmaxv_u8(bad) != 0 {
            return false;
        }
        (cb_sum as i32 - 64 * 128).abs() <= 4 && (cr_sum as i32 - 64 * 128).abs() <= 4
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut cb_sum = 0i32;
        let mut cr_sum = 0i32;
        for r in 0..8usize {
            let base = r * cw + cx0;
            let cb_row = &cb_strip[base..base + 8];
            let cr_row = &cr_strip[base..base + 8];
            for i in 0..8 {
                let (b, rr) = (cb_row[i], cr_row[i]);
                if b < lo || b > hi || rr < lo || rr > hi {
                    return false;
                }
                cb_sum += i32::from(b) - 128;
                cr_sum += i32::from(rr) - 128;
            }
        }
        cb_sum.abs() <= 4 && cr_sum.abs() <= 4
    }
}
