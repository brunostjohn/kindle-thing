use super::{
    fdct::fdct_1block,
    luma_encode::encode_luma_jpeg_fast,
    luma_psnr::{compute_all_luma_fdct, eval_luma_sq_sum_from_fdct},
    rgb::encode_rgb_jpeg_fast,
};
use jpeg_encoder::SamplingFactor;
use zune_jpeg::{
    JpegDecoder,
    zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
};

fn make_pattern_luma(w: usize, h: usize) -> Vec<u8> {
    let mut out = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            let v = if (x / 17 + y / 23) % 5 == 0 {
                255
            } else if (x ^ y) & 1 == 0 {
                ((x * 13 + y * 7) % 256) as u8
            } else {
                ((x.wrapping_mul(31) ^ y.wrapping_mul(17)) & 0xFF) as u8
            };
            out[y * w + x] = v;
        }
    }
    out
}

fn ref_encode_luma(luma: &[u8], w: u16, h: u16, q: u8, opt: bool) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut enc = jpeg_encoder::Encoder::new(&mut buf, q);
    enc.set_sampling_factor(SamplingFactor::F_1_1);
    enc.set_optimized_huffman_tables(opt);
    enc.encode(luma, w, h, jpeg_encoder::ColorType::Luma)
        .unwrap();
    buf
}

fn ref_encode_rgb(rgb: &[u8], w: u16, h: u16, q: u8, samp: SamplingFactor) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut enc = jpeg_encoder::Encoder::new(&mut buf, q);
    enc.set_sampling_factor(samp);
    enc.set_optimized_huffman_tables(false);
    enc.encode(rgb, w, h, jpeg_encoder::ColorType::Rgb).unwrap();
    buf
}

fn ref_zune_sq_sum(luma: &[u8], jpeg: &[u8]) -> u64 {
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::Luma);
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(jpeg), opts);
    let decoded = dec.decode().unwrap();
    assert_eq!(decoded.len(), luma.len());
    luma.iter()
        .zip(decoded.iter())
        .map(|(&a, &b)| {
            let d = a.abs_diff(b) as u64;
            d * d
        })
        .sum()
}

#[test]
fn luma_encoder_and_psnr_oracle_are_bit_identical_to_reference() {
    // Verify constant-block shortcut matches exact integer FDCT for all 256 byte values.
    for v in 0..=255u8 {
        let mut blk = [i16::from(v) - 128; 64];
        fdct_1block(&mut blk);
        assert_eq!(blk[0], (i16::from(v) - 128) * 64);
        assert!(blk[1..].iter().all(|&c| c == 0));
    }

    for &(w, h) in &[
        (1usize, 1usize),
        (7, 9),
        (16, 16),
        (33, 29),
        (106, 83),
        (128, 96),
    ] {
        let mut luma = make_pattern_luma(w, h);
        // Also inject constant 8x8 white & dark blocks to exercise the constant-block fast path
        if w >= 64 && h >= 64 {
            for y in 8..40 {
                for x in 8..40 {
                    luma[y * w + x] = 255;
                }
            }
        }
        let mut fdct = Vec::new();
        let mut const_vals = Vec::new();
        compute_all_luma_fdct(&luma, w, h, &mut fdct, &mut const_vals);

        for &q in &[58u8, 65, 72, 84, 90, 100] {
            for &opt in &[false, true] {
                let ref_jpg = ref_encode_luma(&luma, w as u16, h as u16, q, opt);
                let fast_jpg = encode_luma_jpeg_fast(&luma, w as u32, h as u32, q, opt).unwrap();
                assert_eq!(
                    fast_jpg, ref_jpg,
                    "Luma JPEG mismatch for {w}x{h} q={q} opt={opt}"
                );
            }
            let ref_jpg = ref_encode_luma(&luma, w as u16, h as u16, q, false);
            let ref_sq = ref_zune_sq_sum(&luma, &ref_jpg);
            let fast_sq = eval_luma_sq_sum_from_fdct(&luma, w, h, &fdct, &const_vals, q, u64::MAX);
            assert_eq!(fast_sq, ref_sq, "PSNR sq_sum mismatch for {w}x{h} q={q}");
        }
    }
}

#[test]
fn rgb_encoder_is_bit_identical_to_reference() {
    for &(w, h) in &[
        (1usize, 1usize),
        (7, 9),
        (15, 17),
        (16, 16),
        (33, 29),
        (64, 48),
    ] {
        let mut rgb = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 3;
                rgb[i] = ((x * 7 + y * 3) % 256) as u8;
                rgb[i + 1] = (((x * 11) ^ (y * 5)) & 0xFF) as u8;
                rgb[i + 2] = ((x + y * 13) % 256) as u8;
            }
        }
        for &samp in &[SamplingFactor::F_2_2, SamplingFactor::F_1_1] {
            for &q in &[75u8, 88, 90, 95, 100] {
                let ref_jpg = ref_encode_rgb(&rgb, w as u16, h as u16, q, samp);
                let fast_jpg = encode_rgb_jpeg_fast(&rgb, w as u32, h as u32, q, samp).unwrap();
                assert_eq!(
                    fast_jpg, ref_jpg,
                    "RGB JPEG mismatch for {w}x{h} q={q} samp={samp:?}"
                );
            }
        }
    }
}
