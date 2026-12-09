use super::analyze::rgb_to_luma;
use crate::fast_jpeg::{
    encode_adaptive_luma_jpeg_fast, encode_luma_jpeg_fast, encode_luma_jpeg_with_guard_fast,
    encode_rgb_jpeg_fast, encode_smart_luma_jpeg_with_profile, encode_smart_rgb_jpeg_444,
    encode_smart_rgb_jpeg_with_profile,
};
use anyhow::{Context, Result, bail};
use image::RgbImage;
use jpeg_encoder::SamplingFactor;
use kt_core::settings::SmartCompressionProfile;
use std::path::Path;
use zune_jpeg::{
    JpegDecoder,
    zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
};

pub fn encode_opaque_jpeg_rgb(rgb: &RgbImage, quality: u8) -> Result<Vec<u8>> {
    encode_rgb_jpeg(rgb, false, quality)
}

/// Encode an opaque baseline RGB JPEG with full `4:4:4` chroma (`SamplingFactor::F_1_1`),
/// psychovisual DQT, crispness-preserving trellis, and 2-pass optimal Huffman — eliminating
/// chroma bleed on book covers, lockscreen thumbnails, and crisp typography.
pub fn encode_opaque_jpeg_rgb_444(rgb: &RgbImage, quality: u8) -> Result<Vec<u8>> {
    let (w, h) = rgb.dimensions();
    encode_smart_rgb_jpeg_444(rgb.as_raw(), w, h, quality)
}

pub fn encode_opaque_jpeg_luma(
    luma: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>> {
    encode_luma_jpeg_inner(luma, width, height, quality, false)
}

pub(super) fn encode_adaptive_luma_jpeg(
    luma: &[u8],
    width: u32,
    height: u32,
    path: &Path,
    _decode_buf: &mut Vec<u8>,
) -> Result<(Vec<u8>, f64)> {
    // Hoist constant-page check once before any FDCT or quality search: a uniform page encodes
    // losslessly at Q=58 in a single pass with zero re-decodes.
    if is_constant_luma(luma) {
        let bytes = encode_luma_jpeg_inner(luma, width, height, 58, false)?;
        return Ok((bytes, 99.0));
    }

    if let Some((bytes, score)) = encode_adaptive_luma_jpeg_fast(luma, width, height)? {
        return Ok((bytes, score));
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    bail!("This image could not be encoded without excessive quality loss: {name}");
}

pub(super) fn encode_smart_luma_jpeg(
    luma: &[u8],
    width: u32,
    height: u32,
    profile: SmartCompressionProfile,
    path: &Path,
) -> Result<(Vec<u8>, f64)> {
    if is_constant_luma(luma) {
        let bytes = encode_luma_jpeg_inner(luma, width, height, 58, false)?;
        return Ok((bytes, 99.0));
    }
    if let Some((bytes, score)) = encode_smart_luma_jpeg_with_profile(luma, width, height, profile)?
    {
        return Ok((bytes, score));
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    bail!("This image could not be encoded without excessive quality loss: {name}");
}

fn is_constant_luma(luma: &[u8]) -> bool {
    let Some(&first) = luma.first() else {
        return true;
    };
    luma.iter().all(|&b| b == first)
}

pub(super) fn encode_luma_jpeg_with_guard_into(
    luma: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    path: &Path,
    _decode_buf: &mut Vec<u8>,
) -> Result<(Vec<u8>, f64)> {
    let is_const = is_constant_luma(luma);
    if let Some((bytes, score)) =
        encode_luma_jpeg_with_guard_fast(luma, width, height, quality, is_const)?
    {
        return Ok((bytes, score));
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    bail!("This image could not be encoded without excessive quality loss: {name}");
}

#[cfg(test)]
pub(super) fn encode_jpeg_with_guard(
    rgb: &RgbImage,
    gray: bool,
    quality: u8,
    path: &Path,
) -> Result<(Vec<u8>, f64)> {
    let mut decode_buf = Vec::new();
    encode_jpeg_with_guard_into(rgb, gray, quality, path, &mut decode_buf)
}

pub(super) fn encode_color_page_jpeg_into(
    rgb: &RgbImage,
    quality: u8,
    kaleido_3: bool,
    profile: SmartCompressionProfile,
    path: &Path,
    decode_buf: &mut Vec<u8>,
) -> Result<(Vec<u8>, f64)> {
    let min_psnr = match profile {
        SmartCompressionProfile::Default => 31.5,
        SmartCompressionProfile::Crisp => 33.0,
        SmartCompressionProfile::Compact => 29.5,
    };
    let (w, h) = rgb.dimensions();
    let (candidate, bound_psnr) =
        encode_smart_rgb_jpeg_with_profile(rgb.as_raw(), w, h, quality, kaleido_3, profile)?;
    if bound_psnr >= min_psnr {
        return Ok((candidate, bound_psnr));
    }
    let psnr = compute_rgb_psnr_into(rgb, &candidate, decode_buf)?;
    if psnr >= min_psnr {
        return Ok((candidate, psnr));
    }
    let fallback = encode_rgb_jpeg_with_sampling(rgb, false, 100, SamplingFactor::F_1_1)?;
    let fallback_psnr = compute_rgb_psnr_into(rgb, &fallback, decode_buf)?;
    if fallback_psnr < min_psnr {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        bail!("This image could not be encoded without excessive quality loss: {name}");
    }
    Ok((fallback, fallback_psnr))
}

pub(super) fn encode_jpeg_with_guard_into(
    rgb: &RgbImage,
    gray: bool,
    quality: u8,
    path: &Path,
    decode_buf: &mut Vec<u8>,
) -> Result<(Vec<u8>, f64)> {
    if gray {
        let (w, h) = rgb.dimensions();
        let luma = rgb_to_luma(rgb);
        return encode_luma_jpeg_with_guard_into(&luma, w, h, quality, path, decode_buf);
    }
    encode_color_page_jpeg_into(
        rgb,
        quality,
        false,
        SmartCompressionProfile::Crisp,
        path,
        decode_buf,
    )
}

pub(super) fn encode_rgb_jpeg(rgb: &RgbImage, gray: bool, quality: u8) -> Result<Vec<u8>> {
    encode_rgb_jpeg_with_sampling(
        rgb,
        gray,
        quality,
        if gray {
            SamplingFactor::F_1_1
        } else {
            SamplingFactor::F_2_2
        },
    )
}

fn encode_rgb_jpeg_with_sampling(
    rgb: &RgbImage,
    gray: bool,
    quality: u8,
    sampling: SamplingFactor,
) -> Result<Vec<u8>> {
    let (w, h) = rgb.dimensions();
    if gray {
        let luma = rgb_to_luma(rgb);
        // Guard against degenerate single-symbol optimized Huffman tables on blank grayscale pages.
        let opt = !is_constant_luma(&luma);
        encode_luma_jpeg_fast(&luma, w, h, quality, opt)
    } else {
        encode_rgb_jpeg_fast(rgb.as_raw(), w, h, quality, sampling)
    }
}

pub(super) fn encode_luma_jpeg_inner(
    luma: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    optimize_huffman: bool,
) -> Result<Vec<u8>> {
    encode_luma_jpeg_fast(luma, width, height, quality, optimize_huffman)
}

fn psnr_from_sq_sum(sq_sum: u64, count: usize) -> f64 {
    if count == 0 || sq_sum == 0 {
        return 99.0;
    }
    let mse = sq_sum as f64 / count as f64;
    10.0 * (255.0 * 255.0 / mse).log10()
}

/// Hardware SIMD squared-error accumulation (`aarch64` NEON / `x86_64` SSE2 / scalar).
#[inline]
fn mse_sq_sum_u8(reference: &[u8], decoded: &[u8]) -> u64 {
    crate::simd::mse_sq_sum_u8_simd(reference, decoded)
}

fn decode_jpeg_into_buf(
    jpeg_bytes: &[u8],
    colorspace: ColorSpace,
    expected_len: usize,
    decode_buf: &mut Vec<u8>,
) -> Result<()> {
    let opts = DecoderOptions::default()
        .jpeg_set_out_colorspace(colorspace)
        .set_max_width(u16::MAX as usize)
        .set_max_height(u16::MAX as usize);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(jpeg_bytes), opts);
    decoder.decode_headers().map_err(|e| {
        anyhow::anyhow!("Failed to parse encoded JPEG headers for quality check: {e}")
    })?;
    let out_size = decoder
        .output_buffer_size()
        .context("Encoded JPEG had unknown output dimensions")?;
    if out_size != expected_len || expected_len == 0 {
        bail!("Decoded image dimensions did not match reference");
    }
    if decode_buf.len() < out_size {
        decode_buf.resize(out_size, 0);
    }
    decoder
        .decode_into(&mut decode_buf[..out_size])
        .map_err(|e| anyhow::anyhow!("Failed to re-decode encoded JPEG for quality check: {e}"))?;
    Ok(())
}

fn compute_rgb_psnr_into(
    reference: &RgbImage,
    jpeg_bytes: &[u8],
    decode_buf: &mut Vec<u8>,
) -> Result<f64> {
    let ref_raw = reference.as_raw();
    decode_jpeg_into_buf(jpeg_bytes, ColorSpace::RGB, ref_raw.len(), decode_buf)?;
    let sq_sum = mse_sq_sum_u8(ref_raw, &decode_buf[..ref_raw.len()]);
    Ok(psnr_from_sq_sum(sq_sum, ref_raw.len()))
}

#[cfg(test)]
pub(super) fn compute_luma_psnr_into(
    reference: &[u8],
    jpeg_bytes: &[u8],
    decode_buf: &mut Vec<u8>,
) -> Result<f64> {
    decode_jpeg_into_buf(jpeg_bytes, ColorSpace::Luma, reference.len(), decode_buf)?;
    let sq_sum = mse_sq_sum_u8(reference, &decode_buf[..reference.len()]);
    Ok(psnr_from_sq_sum(sq_sum, reference.len()))
}
