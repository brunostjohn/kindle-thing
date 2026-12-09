use super::*;

#[test]
fn simd_kernels_are_bit_exact_with_scalar_reference() {
    let w = 137usize;
    let rgb: Vec<u8> = (0..w * 3).map(|i| ((i * 73 + 19) % 256) as u8).collect();
    let mut l_simd = vec![0u8; w];
    let mut l_ref = vec![0u8; w];
    rgb_to_luma_simd(&rgb, &mut l_simd);
    scalar::rgb_to_luma_scalar(&rgb, &mut l_ref);
    assert_eq!(l_simd, l_ref, "rgb_to_luma mismatch");

    let mut y_simd = vec![0u8; w];
    let mut y_ref = vec![0u8; w];
    rgb_to_y_row_simd(&rgb, &mut y_simd);
    scalar::rgb_to_y_row_scalar(&rgb, &mut y_ref);
    assert_eq!(y_simd, y_ref, "rgb_to_y mismatch");

    let (mut y4_s, mut cb4_s, mut cr4_s) = (vec![0u8; w], vec![0u8; w], vec![0u8; w]);
    let (mut y4_r, mut cb4_r, mut cr4_r) = (vec![0u8; w], vec![0u8; w], vec![0u8; w]);
    rgb_to_ycbcr_444_simd(&rgb, &mut y4_s, &mut cb4_s, &mut cr4_s);
    scalar::rgb_to_ycbcr_444_scalar(&rgb, &mut y4_r, &mut cb4_r, &mut cr4_r);
    assert_eq!((y4_s, cb4_s, cr4_s), (y4_r, cb4_r, cr4_r), "444 mismatch");

    let pairs = w / 2;
    let (mut y2_s, mut cb2_s, mut cr2_s) =
        (vec![0u8; pairs * 2], vec![0u8; pairs], vec![0u8; pairs]);
    let (mut y2_r, mut cb2_r, mut cr2_r) =
        (vec![0u8; pairs * 2], vec![0u8; pairs], vec![0u8; pairs]);
    rgb_to_ycbcr_420_even_simd(&rgb, &mut y2_s, &mut cb2_s, &mut cr2_s);
    scalar::rgb_to_ycbcr_420_even_scalar(&rgb, &mut y2_r, &mut cb2_r, &mut cr2_r);
    assert_eq!((y2_s, cb2_s, cr2_s), (y2_r, cb2_r, cr2_r), "420 mismatch");

    assert_eq!(is_bw_pass1_simd(&rgb), scalar::is_bw_pass1_scalar(&rgb));

    let row: Vec<u8> = (0..w).map(|i| ((i * 53 + 7) % 256) as u8).collect();
    let up: Vec<u8> = (0..w).map(|i| ((i * 29 + 13) % 256) as u8).collect();
    let dn: Vec<u8> = (0..w).map(|i| ((i * 97 + 3) % 256) as u8).collect();
    let up4: Vec<u8> = (0..w).map(|i| ((i * 17 + 41) % 256) as u8).collect();
    let dn4: Vec<u8> = (0..w).map(|i| ((i * 31 + 11) % 256) as u8).collect();
    let bn: [u8; 32] = std::array::from_fn(|i| ((i * 19 + 5) % 256) as u8);
    let mut q_s = vec![0u8; w.div_ceil(2)];
    let mut q_r = vec![0u8; w.div_ceil(2)];
    quantize_4bit_row_simd(&row, &up, &dn, &up4, &dn4, &bn, &mut q_s);
    scalar::quantize_4bit_row_scalar(&row, &up, &dn, &up4, &dn4, &bn, &mut q_r);
    assert_eq!(q_s, q_r, "4-bit quantize mismatch");

    let mut q2_s = vec![0u8; w.div_ceil(4)];
    let mut q2_r = vec![0u8; w.div_ceil(4)];
    quantize_2bit_row_simd(&row, &mut q2_s);
    scalar::quantize_2bit_row_scalar(&row, &mut q2_r);
    assert_eq!(q2_s, q2_r, "2-bit quantize mismatch");

    let (mut sub_s, mut up_s) = (vec![0u8; w], vec![0u8; w]);
    let (mut sub_r, mut up_r) = (vec![0u8; w], vec![0u8; w]);
    assert_eq!(
        png_filter_row_simd(&row, &up, &mut sub_s, &mut up_s),
        scalar::png_filter_row_scalar(&row, &up, &mut sub_r, &mut up_r)
    );
    assert_eq!((sub_s, up_s), (sub_r, up_r));

    let (mut paeth_s, mut paeth_r) = (vec![0u8; w], vec![0u8; w]);
    assert_eq!(
        png_filter_paeth_row_simd(&row, &up, &mut paeth_s),
        scalar::png_filter_paeth_row_scalar(&row, &up, &mut paeth_r),
        "Paeth SAD mismatch"
    );
    assert_eq!(paeth_s, paeth_r, "Paeth output mismatch");

    let mut dm_s = vec![0u8; w];
    let mut dm_r = vec![0u8; w];
    dark_mask_row_simd(&row, &mut dm_s);
    scalar::dark_mask_row_scalar(&row, &mut dm_r);
    assert_eq!(dm_s, dm_r, "dark_mask mismatch");

    assert_eq!(
        mse_sq_sum_u8_simd(&row, &up),
        scalar::mse_sq_sum_u8_scalar(&row, &up)
    );

    let crc_s = crc32_ieee_fast(b"IDAT", &rgb);
    let c_r = scalar::crc32_update_slice8(0xFFFF_FFFF, b"IDAT");
    assert_eq!(crc_s, !scalar::crc32_update_slice8(c_r, &rgb));

    // Verify Wave D manga/crop NEON kernels match scalar exactly
    let mut pooled_s = vec![0u8; w.div_ceil(2)];
    pool_max_2x2_row_simd(&row, &up, &mut pooled_s);
    for (hx, &got) in pooled_s.iter().enumerate() {
        let x0 = hx * 2;
        let x1 = (x0 + 1).min(w - 1);
        let exp = row[x0].max(row[x1]).max(up[x0]).max(up[x1]);
        assert_eq!(got, exp, "pool_max_2x2 mismatch at {hx}");
    }

    let (bw_s, bg_s) = bleed_prescan_simd(&row);
    let bw_r = row.iter().filter(|&&v| v >= 248).count();
    let bg_r = row.iter().filter(|&&v| (205..=244).contains(&v)).count();
    assert_eq!((bw_s, bg_s), (bw_r, bg_r));

    let (sb_w, sb_d) = speech_bubble_prescan_simd(&row);
    let sb_wr = row.iter().filter(|&&v| v >= 246).count();
    let sb_dr = row.iter().any(|&v| v <= 95);
    assert_eq!((sb_w, sb_d), (sb_wr, sb_dr));

    let light_rgb: Vec<u8> = (0..w * 3).map(|_| 245u8).collect();
    assert!(row_is_margin_rgb_simd(&light_rgb, true, 0));
    assert!(!row_is_margin_rgb_simd(&rgb, true, 1));
    let light_gray = vec![245u8; w];
    assert!(row_is_margin_luma_simd(&light_gray, true, 0));
    assert!(!row_is_margin_luma_simd(&row, true, 1));

    // Verify next-gen compression SIMD kernels match scalar bit-for-bit
    let (mut avg_s, mut avg_r) = (vec![0u8; w], vec![0u8; w]);
    assert_eq!(
        png_filter_avg_row_simd(&row, &up, &mut avg_s),
        compress::png_filter_avg_row_scalar(&row, &up, &mut avg_r),
        "PNG Average SAD mismatch"
    );
    assert_eq!(avg_s, avg_r, "PNG Average output mismatch");

    let thresh = [28u8, 145, 220];
    let (mut t2_s, mut t2_r) = (vec![0u8; w.div_ceil(4)], vec![0u8; w.div_ceil(4)]);
    quantize_2bit_thresh_row_simd(&row, thresh, &mut t2_s);
    compress::quantize_2bit_thresh_row_scalar(&row, thresh, &mut t2_r);
    assert_eq!(t2_s, t2_r, "custom 2-bit threshold quantize mismatch");

    let rgb1: Vec<u8> = (0..w * 3).map(|i| ((i * 41 + 93) % 256) as u8).collect();
    let (mut y0_s, mut y1_s, mut cbb_s, mut crb_s) = (
        vec![0u8; pairs * 2],
        vec![0u8; pairs * 2],
        vec![0u8; pairs],
        vec![0u8; pairs],
    );
    let (mut y0_r, mut y1_r, mut cbb_r, mut crb_r) = (
        vec![0u8; pairs * 2],
        vec![0u8; pairs * 2],
        vec![0u8; pairs],
        vec![0u8; pairs],
    );
    rgb_to_ycbcr_420_box_simd(&rgb, &rgb1, &mut y0_s, &mut y1_s, &mut cbb_s, &mut crb_s);
    compress::rgb_to_ycbcr_420_box_scalar(
        &rgb, &rgb1, &mut y0_r, &mut y1_r, &mut cbb_r, &mut crb_r,
    );
    assert_eq!(
        (y0_s, y1_s, cbb_s, crb_s),
        (y0_r, y1_r, cbb_r, crb_r),
        "2x2 box 4:2:0 RGB->YCbCr mismatch"
    );

    let img_luma: Vec<u8> = (0usize..64 * 48)
        .map(|i| ((i.wrapping_mul(37) ^ (i >> 3)) & 0xFF) as u8)
        .collect();
    for by in (0..40).step_by(8) {
        for bx in (0..56).step_by(8) {
            assert_eq!(
                luma_block_activity_8x8_simd(&img_luma, 64, bx, by),
                compress::luma_block_activity_8x8_scalar(&img_luma, 64, bx, by),
                "8x8 block activity mismatch at ({bx},{by})"
            );
        }
    }
}
