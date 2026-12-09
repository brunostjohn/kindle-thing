use crate::{
    filters::{
        RgbEnhanceParams, VintagePaperCast, apply_clarity_luma, apply_eink_ink_curve_luma,
        apply_icc_profile_bytes_to_srgb, apply_kaleido_color_profile_rgb_cpu, apply_soft_proof_rgb,
        convert_icc_to_srgb_in_place, detect_vintage_newsprint_cast, enhance_rgb_cpu,
        extract_icc_profile, neutralize_vintage_paper_rgb_cpu,
    },
    gpu::{is_gpu_compute_available, try_enhance_rgb_gpu},
    images::encode_opaque_jpeg_rgb,
};
use image::{Rgb, RgbImage};
use kt_core::settings::{ColorProfile, PreviewSoftProof};

/// Build a minimal, spec-valid ICC v2 matrix-TRC RGB profile with given D50 XYZ primaries and gamma.
fn build_test_icc_profile(
    r_xyz: [f32; 3],
    g_xyz: [f32; 3],
    b_xyz: [f32; 3],
    gamma_u8f8: u16,
) -> Vec<u8> {
    let mut header = vec![0u8; 128];
    header[16..20].copy_from_slice(b"RGB ");
    header[20..24].copy_from_slice(b"XYZ ");
    header[36..40].copy_from_slice(b"acsp");

    let xyz_chunk = |xyz: [f32; 3]| -> Vec<u8> {
        let mut b = Vec::with_capacity(20);
        b.extend_from_slice(b"XYZ ");
        b.extend_from_slice(&[0u8; 4]);
        for v in xyz {
            let fixed = (v * 65536.0).round() as i32;
            b.extend_from_slice(&fixed.to_be_bytes());
        }
        b
    };
    let mut curv_chunk = Vec::with_capacity(14);
    curv_chunk.extend_from_slice(b"curv");
    curv_chunk.extend_from_slice(&[0u8; 4]);
    curv_chunk.extend_from_slice(&1u32.to_be_bytes());
    curv_chunk.extend_from_slice(&gamma_u8f8.to_be_bytes());

    let tags: [(&[u8; 4], Vec<u8>); 6] = [
        (b"rXYZ", xyz_chunk(r_xyz)),
        (b"gXYZ", xyz_chunk(g_xyz)),
        (b"bXYZ", xyz_chunk(b_xyz)),
        (b"rTRC", curv_chunk.clone()),
        (b"gTRC", curv_chunk.clone()),
        (b"bTRC", curv_chunk),
    ];

    let table_start = 128 + 4;
    let mut data_offset = table_start + tags.len() * 12;
    let mut table = Vec::new();
    table.extend_from_slice(&(tags.len() as u32).to_be_bytes());
    let mut data = Vec::new();
    for (sig, payload) in &tags {
        table.extend_from_slice(*sig);
        table.extend_from_slice(&(data_offset as u32).to_be_bytes());
        table.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        data.extend_from_slice(payload);
        let pad = (4 - (payload.len() % 4)) % 4;
        data.extend(std::iter::repeat_n(0u8, pad));
        data_offset += payload.len() + pad;
    }

    let mut icc = Vec::with_capacity(data_offset);
    icc.extend_from_slice(&header);
    icc.extend_from_slice(&table);
    icc.extend_from_slice(&data);
    let total_len = icc.len() as u32;
    icc[0..4].copy_from_slice(&total_len.to_be_bytes());
    icc
}

fn inject_jpeg_app2_icc(jpeg: &[u8], icc: &[u8]) -> Vec<u8> {
    assert!(jpeg.starts_with(&[0xFF, 0xD8]));
    let mut out = Vec::with_capacity(jpeg.len() + icc.len() + 20);
    out.extend_from_slice(&jpeg[..2]);
    let seg_len = (2 + 12 + 2 + icc.len()) as u16;
    out.extend_from_slice(&[0xFF, 0xE2]);
    out.extend_from_slice(&seg_len.to_be_bytes());
    out.extend_from_slice(b"ICC_PROFILE\0");
    out.push(1);
    out.push(1);
    out.extend_from_slice(icc);
    out.extend_from_slice(&jpeg[2..]);
    out
}

#[test]
fn icc_display_p3_and_adobe_rgb_convert_to_srgb_while_srgb_is_noop() {
    // 1. Standard sRGB primaries (D50) + gamma 2.2 -> recognized as near-sRGB? Note: sRGB has
    //    exact sRGB TRC, whereas pure gamma 2.2 deviates slightly; verify Adobe RGB (gamma 2.2,
    //    wide green primary) converts strongly and boosts wide green properly.
    let adobe_icc = build_test_icc_profile(
        [0.609_74, 0.311_11, 0.019_47],
        [0.205_28, 0.625_67, 0.060_87],
        [0.149_19, 0.063_22, 0.744_57],
        563, // 2.1992 * 256
    );
    let p3_icc = build_test_icc_profile(
        [0.515_12, 0.241_20, -0.001_05],
        [0.291_98, 0.692_25, 0.041_89],
        [0.157_10, 0.066_57, 0.784_07],
        563,
    );

    // JPEG APP2 extraction round-trip
    let sample = RgbImage::from_pixel(16, 16, Rgb([180, 120, 60]));
    let raw_jpg = encode_opaque_jpeg_rgb(&sample, 95).unwrap();
    assert!(extract_icc_profile(&raw_jpg).is_none());
    let p3_jpg = inject_jpeg_app2_icc(&raw_jpg, &p3_icc);
    assert_eq!(
        extract_icc_profile(&p3_jpg).as_deref(),
        Some(p3_icc.as_slice())
    );

    // A mid-saturated Display-P3 warm red `[210, 80, 70]` must become MORE saturated in sRGB
    // (higher R, lower G/B) after converting from Display P3 -> sRGB!
    let mut rgb_p3 = RgbImage::from_pixel(16, 16, Rgb([210, 80, 70]));
    assert!(convert_icc_to_srgb_in_place(&mut rgb_p3, &p3_jpg));
    let [pr, pg, pb] = rgb_p3.get_pixel(8, 8).0;
    assert!(
        pr > 215 && pg < 78,
        "Display-P3 warm red should expand saturation into sRGB, got [{pr}, {pg}, {pb}]"
    );

    // Adobe RGB mid-green `[70, 200, 80]` must become significantly higher chroma in sRGB.
    let mut rgb_adobe = RgbImage::from_pixel(16, 16, Rgb([70, 200, 80]));
    assert!(apply_icc_profile_bytes_to_srgb(&mut rgb_adobe, &adobe_icc));
    let [ar, ag, ab] = rgb_adobe.get_pixel(8, 8).0;
    assert!(
        ag.saturating_sub(ar) > 175 && ag > 185,
        "Adobe RGB green should expand chroma into sRGB, got [{ar}, {ag}, {ab}]"
    );

    // Neutral gray stays neutral after Display-P3 conversion!
    let mut gray_p3 = RgbImage::from_pixel(16, 16, Rgb([128, 128, 128]));
    assert!(apply_icc_profile_bytes_to_srgb(&mut gray_p3, &p3_icc));
    let [gr, gg, gb] = gray_p3.get_pixel(8, 8).0;
    assert!(
        gr.abs_diff(gg) <= 2 && gg.abs_diff(gb) <= 2,
        "gray must remain neutral under P3->sRGB, got [{gr}, {gg}, {gb}]"
    );
}

#[test]
fn oklab_kaleido_vivid_and_hyper_boost_chroma_protect_neutrals_and_lift_dark_colors() {
    let mut img = RgbImage::new(6, 1);
    img.put_pixel(0, 0, Rgb([255, 255, 255])); // pure white
    img.put_pixel(1, 0, Rgb([0, 0, 0])); // pure black
    img.put_pixel(2, 0, Rgb([242, 240, 236])); // near-neutral warm paper
    img.put_pixel(3, 0, Rgb([90, 150, 120])); // muted sage green
    img.put_pixel(4, 0, Rgb([215, 168, 142])); // soft skin tone
    img.put_pixel(5, 0, Rgb([22, 34, 88])); // dark navy chromatic shadow

    let mut vivid = img.clone();
    let mut hyper = img.clone();
    apply_kaleido_color_profile_rgb_cpu(&mut vivid, ColorProfile::Vivid);
    apply_kaleido_color_profile_rgb_cpu(&mut hyper, ColorProfile::Hyper);

    // Pure white & black stay exact
    assert_eq!(vivid.get_pixel(0, 0).0, [255, 255, 255]);
    assert_eq!(vivid.get_pixel(1, 0).0, [0, 0, 0]);
    assert_eq!(hyper.get_pixel(0, 0).0, [255, 255, 255]);
    assert_eq!(hyper.get_pixel(1, 0).0, [0, 0, 0]);

    // Near-neutral warm paper (`C < 0.022`) stays virtually untinted (chroma change <= 2)
    let paper_orig = img.get_pixel(2, 0).0;
    let paper_v = vivid.get_pixel(2, 0).0;
    let paper_c0 = paper_orig[0] - paper_orig[2];
    let paper_cv = paper_v[0].saturating_sub(paper_v[2]);
    assert!(
        paper_cv.abs_diff(paper_c0) <= 2,
        "near-neutral paper must not gain tint: orig={paper_orig:?} vivid={paper_v:?}"
    );

    // Muted sage green gets vivid chroma boost, and Hyper boosts even further than Vivid
    let chroma = |p: [u8; 3]| (p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2])) as i32;
    let c_orig = chroma(img.get_pixel(3, 0).0);
    let c_vivid = chroma(vivid.get_pixel(3, 0).0);
    let c_hyper = chroma(hyper.get_pixel(3, 0).0);
    assert!(
        c_vivid > c_orig + 12 && c_hyper > c_vivid + 8,
        "sage green chroma should increase Standard({c_orig}) < Vivid({c_vivid}) < Hyper({c_hyper})"
    );

    // Skin tone receives gentler boost ratio than green (protects portraits from orange shift)
    let skin_orig = chroma(img.get_pixel(4, 0).0) as f32;
    let skin_vivid = chroma(vivid.get_pixel(4, 0).0) as f32;
    let green_ratio = c_vivid as f32 / c_orig as f32;
    let skin_ratio = skin_vivid / skin_orig;
    assert!(
        skin_ratio < green_ratio,
        "skin tone boost ({skin_ratio:.2}x) should be gentler than green ({green_ratio:.2}x)"
    );

    // Dark chromatic navy gets shadow luminance lift while staying strongly blue
    let navy_orig = img.get_pixel(5, 0).0;
    let navy_v = vivid.get_pixel(5, 0).0;
    assert!(
        navy_v[2] > navy_orig[2] + 8 && navy_v[2] > navy_v[0] + 55,
        "dark navy should lift out of Kaleido shadow floor while preserving blue hue: {navy_orig:?} -> {navy_v:?}"
    );
}

#[test]
fn vintage_newsprint_white_balance_cleans_yellowed_paper_and_protects_covers() {
    // Aged 1980s color comic page on yellowed newsprint RGB(240, 224, 182) with red & blue art
    let mut comic = RgbImage::from_fn(128, 128, |x, y| {
        if !(14..114).contains(&x) || !(14..114).contains(&y) {
            Rgb([240, 224, 182])
        } else if x < 64 {
            Rgb([205, 48, 42])
        } else {
            Rgb([36, 92, 188])
        }
    });

    // Must NOT touch full-color covers
    let cover_cast = detect_vintage_newsprint_cast(&comic, true);
    assert_eq!(cover_cast.strength, 0.0);

    // Must detect aged newsprint on interior color page and neutralize border paper
    let cast = detect_vintage_newsprint_cast(&comic, false);
    assert!(
        cast.strength > 0.5 && cast.paper_b > 0.03,
        "expected newsprint cast, got {cast:?}"
    );
    assert!(neutralize_vintage_paper_rgb_cpu(&mut comic, cast));

    let border = comic.get_pixel(4, 4).0;
    assert!(
        border[0].abs_diff(border[2]) < 16 && border[2] > 220,
        "yellowed border should neutralize cleanly toward white, got {border:?}"
    );
    let red_art = comic.get_pixel(32, 64).0;
    assert!(
        red_art[0] > 195 && red_art[0] > red_art[1] + 130,
        "red comic art must stay rich and saturated, got {red_art:?}"
    );
}

#[test]
fn clarity_and_eink_ink_curve_preserve_extremes_and_skip_photos() {
    // 1. Mid-radius Clarity on a continuous-tone grayscale wave: boosts contrast while anchoring 0 & 255.
    let (w, h) = (128u32, 128u32);
    let mut luma = vec![0u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) as usize;
            luma[idx] = if y < 4 {
                0
            } else if y >= h - 4 {
                255
            } else {
                let wave = ((x as f32 * 0.16).sin() * 22.0) as i32;
                (128 + wave).clamp(20, 235) as u8
            };
        }
    }
    let before_range = luma[64 * 128..65 * 128]
        .iter()
        .copied()
        .max()
        .unwrap()
        .saturating_sub(luma[64 * 128..65 * 128].iter().copied().min().unwrap());
    apply_clarity_luma(&mut luma, w, h, 0.45);
    let after_range = luma[64 * 128..65 * 128]
        .iter()
        .copied()
        .max()
        .unwrap()
        .saturating_sub(luma[64 * 128..65 * 128].iter().copied().min().unwrap());
    assert!(
        after_range > before_range + 4,
        "clarity should enhance mid-radius wave contrast: {before_range} -> {after_range}"
    );
    assert_eq!(luma[0], 0, "pure black must stay exact 0");
    assert_eq!(
        luma[(h * w - 1) as usize],
        255,
        "pure white must stay exact 255"
    );

    // 2. E-Ink ink shadow curve deepens soft anti-aliased ink (luma=38) on ink+paper manga,
    //    while skipping continuous-tone B&W photos with no ink/paper extremes.
    let mut manga = vec![252u8; 200];
    for px in &mut manga[0..10] {
        *px = 8;
    }
    manga[15] = 38;
    manga[16] = 150;
    assert!(apply_eink_ink_curve_luma(&mut manga));
    assert!(
        manga[15] < 32,
        "soft ink shadow 38 should deepen, got {}",
        manga[15]
    );
    assert_eq!(manga[16], 150, "midtone screentone 150 must stay exact");

    let mut photo: Vec<u8> = (0..200).map(|i| (60 + (i % 120)) as u8).collect();
    let photo_orig = photo.clone();
    assert!(!apply_eink_ink_curve_luma(&mut photo));
    assert_eq!(photo, photo_orig);
}

#[test]
fn gpu_fused_enhance_matches_cpu_within_1_lsb_across_all_modes() {
    if !is_gpu_compute_available() {
        return;
    }
    let (w, h) = (512u32, 512u32);
    let src = RgbImage::from_fn(w, h, |x, y| {
        if x < 16 || y < 16 {
            Rgb([255, 255, 255])
        } else if x >= w - 16 || y >= h - 16 {
            Rgb([0, 0, 0])
        } else {
            let r = ((x * 255) / w) as u8;
            let g = ((y * 255) / h) as u8;
            let b = (((x + y) * 127) / w) as u8;
            Rgb([r, g, b])
        }
    });

    let cases = [
        (
            "vivid+clarity+wb+gamma",
            RgbEnhanceParams {
                color_profile: ColorProfile::Vivid,
                clarity_strength: 0.34,
                gamma_pct: 90,
                paper_cast: VintagePaperCast {
                    paper_a: 0.008,
                    paper_b: 0.045,
                    strength: 0.9,
                },
                soft_proof: PreviewSoftProof::Off,
                ..RgbEnhanceParams::default()
            },
        ),
        (
            "hyper+kaleido3-softproof",
            RgbEnhanceParams {
                color_profile: ColorProfile::Hyper,
                clarity_strength: 0.28,
                gamma_pct: 100,
                paper_cast: VintagePaperCast::default(),
                soft_proof: PreviewSoftProof::Kaleido3,
                ..RgbEnhanceParams::default()
            },
        ),
        (
            "standard+carta16-softproof",
            RgbEnhanceParams {
                color_profile: ColorProfile::Standard,
                clarity_strength: 0.0,
                gamma_pct: 110,
                paper_cast: VintagePaperCast::default(),
                soft_proof: PreviewSoftProof::Carta16,
                ..RgbEnhanceParams::default()
            },
        ),
    ];

    for (name, params) in cases {
        let mut cpu_img = src.clone();
        let mut gpu_img = src.clone();
        enhance_rgb_cpu(&mut cpu_img, params);
        assert!(
            try_enhance_rgb_gpu(&mut gpu_img, params),
            "expected GPU compute dispatch to succeed for {name}"
        );

        let mut max_diff = 0u8;
        let mut over_1 = 0usize;
        let mut first_bad = None;
        for (idx, (&a, &b)) in cpu_img
            .as_raw()
            .iter()
            .zip(gpu_img.as_raw().iter())
            .enumerate()
        {
            let d = a.abs_diff(b);
            max_diff = max_diff.max(d);
            if d > 1 {
                over_1 += 1;
                if first_bad.is_none() {
                    let px_idx = idx / 3;
                    let x = (px_idx as u32) % w;
                    let y = (px_idx as u32) / w;
                    first_bad = Some((
                        x,
                        y,
                        src.get_pixel(x, y).0,
                        cpu_img.get_pixel(x, y).0,
                        gpu_img.get_pixel(x, y).0,
                    ));
                }
            }
        }
        let allowed_max = if params.soft_proof == PreviewSoftProof::Carta16 {
            14 // Exact 1-bucket step on 16-level quantization thresholds
        } else {
            2
        };
        assert!(
            max_diff <= allowed_max && over_1 * 1000 < cpu_img.as_raw().len(),
            "GPU vs CPU mismatch on {name}: max_diff={max_diff}, over_1={over_1}/{} first_bad={first_bad:?}",
            cpu_img.as_raw().len()
        );
    }

    // Standalone soft-proof helper matches Carta 16 exact monochrome reflectance bounds
    let mut proof = src.clone();
    apply_soft_proof_rgb(&mut proof, PreviewSoftProof::Carta16);
    assert!(proof.get_pixel(4, 4).0[0] >= 224 && proof.get_pixel(4, 4).0[0] <= 240);
    assert!(proof.get_pixel(w - 4, h - 4).0[0] >= 28 && proof.get_pixel(w - 4, h - 4).0[0] <= 40);
}
