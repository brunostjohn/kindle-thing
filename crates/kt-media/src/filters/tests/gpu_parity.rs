use crate::{
    filters::{
        LumaPolishParams, RgbEnhanceParams, VintagePaperCast,
        clarity::apply_clarity_luma_cpu,
        enhance_rgb_cpu, erase_rainbow_luma, erase_rainbow_rgb,
        linear_resize::{resize_gray_slice_linear_cpu, resize_rgb_linear_cpu},
        polish_luma_cpu, sharpen_rgb,
    },
    gpu::{
        try_deblock_8x8_gray_gpu, try_deblock_8x8_rgb_gpu, try_edi_tighten_gray_gpu,
        try_edi_tighten_rgb_gpu, try_enhance_rgb_gpu, try_postprocess_luma_full_gpu,
        try_postprocess_luma_gpu, try_postprocess_rgb_gpu, try_resize_gray_linear_gpu,
        try_resize_rgb_linear_gpu,
    },
};
use image::{Rgb, RgbImage};
use kt_core::settings::{ColorProfile, InkWeight, PreviewSoftProof};
use pic_scale::ResamplingFunction;

fn synthetic_rgb(w: u32, h: u32) -> RgbImage {
    RgbImage::from_fn(w, h, |x, y| {
        if x % 64 < 3 || y % 64 < 3 {
            Rgb([14, 16, 18])
        } else if (48..140).contains(&x) && (48..140).contains(&y) {
            Rgb([244, 236, 206])
        } else {
            let r = ((x * 231 + y * 13) % 256) as u8;
            let g = ((y * 217 + x * 29) % 256) as u8;
            let b = (((x ^ y) * 19 + 47) % 256) as u8;
            Rgb([r, g, b])
        }
    })
}

fn realistic_comic_rgb(w: u32, h: u32) -> RgbImage {
    RgbImage::from_fn(w, h, |x, y| {
        let r = ((x * 200) / w.max(1) + 28) as u8;
        let g = ((y * 190) / h.max(1) + 32) as u8;
        let b = ((((x + y) * 160) / (w + h).max(1)) + 40) as u8;
        Rgb([r, g, b])
    })
}

fn synthetic_luma(w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![0u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let v = if x % 50 < 2 || y % 50 < 2 {
                12
            } else if (40..150).contains(&x) && (40..150).contains(&y) {
                if ((x / 2) ^ (y / 2)) & 1 == 0 {
                    52
                } else {
                    216
                }
            } else {
                ((x * 3 + y * 5 + 37) % 220 + 20) as u8
            };
            out[(y * w + x) as usize] = v;
        }
    }
    out
}

fn srgb_u8_to_lin_f64(u: u8) -> f64 {
    let s = f64::from(u) / 255.0;
    if s <= 0.040_45 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

fn lin_f64_to_srgb_u8(lin: f64) -> u8 {
    let l = lin.clamp(0.0, 1.0);
    let s = if l <= 0.003_130_8 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

fn ref_kernel(x_in: f64, filter: ResamplingFunction) -> f64 {
    let x = x_in.abs();
    match filter {
        ResamplingFunction::CatmullRom => {
            if x < 1.0 {
                (1.5 * x - 2.5) * x * x + 1.0
            } else if x < 2.0 {
                ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0
            } else {
                0.0
            }
        }
        ResamplingFunction::Lanczos3 => {
            if x < 1e-6 {
                1.0
            } else if x >= 3.0 {
                0.0
            } else {
                let px = std::f64::consts::PI * x;
                let px3 = px / 3.0;
                (px.sin() * px3.sin()) / (px * px3)
            }
        }
        _ => unreachable!(),
    }
}

fn ref_linear_resize_f64(
    src: &[u8],
    sw: usize,
    sh: usize,
    dw: usize,
    dh: usize,
    ch: usize,
    filter: ResamplingFunction,
) -> Vec<u8> {
    let krad = if filter == ResamplingFunction::CatmullRom {
        2.0
    } else {
        3.0
    };
    let scale_x = sw as f64 / dw as f64;
    let sup_x = scale_x.max(1.0);
    let rad_x = krad * sup_x;
    let mut mid = vec![0.0f64; dw * sh * ch];
    for sy in 0..sh {
        for dx in 0..dw {
            let center = (dx as f64 + 0.5) * scale_x - 0.5;
            let left = (center - rad_x).ceil().max(0.0) as usize;
            let right = ((center + rad_x).floor() as isize)
                .min(sw as isize - 1)
                .max(0) as usize;
            let mut acc = [0.0f64; 3];
            let mut wsum = 0.0;
            for sx in left..=right {
                let w = ref_kernel((sx as f64 - center) / sup_x, filter);
                let so = (sy * sw + sx) * ch;
                for c in 0..ch {
                    acc[c] += srgb_u8_to_lin_f64(src[so + c]) * w;
                }
                wsum += w;
            }
            let mo = (sy * dw + dx) * ch;
            for c in 0..ch {
                mid[mo + c] = acc[c] / wsum;
            }
        }
    }
    let scale_y = sh as f64 / dh as f64;
    let sup_y = scale_y.max(1.0);
    let rad_y = krad * sup_y;
    let mut out = vec![0u8; dw * dh * ch];
    for dy in 0..dh {
        let center = (dy as f64 + 0.5) * scale_y - 0.5;
        let top = (center - rad_y).ceil().max(0.0) as usize;
        let bot = ((center + rad_y).floor() as isize)
            .min(sh as isize - 1)
            .max(0) as usize;
        for dx in 0..dw {
            let mut acc = [0.0f64; 3];
            let mut wsum = 0.0;
            for sy in top..=bot {
                let w = ref_kernel((sy as f64 - center) / sup_y, filter);
                let mo = (sy * dw + dx) * ch;
                for c in 0..ch {
                    acc[c] += mid[mo + c] * w;
                }
                wsum += w;
            }
            let oo = (dy * dw + dx) * ch;
            for c in 0..ch {
                out[oo + c] = lin_f64_to_srgb_u8(acc[c] / wsum);
            }
        }
    }
    out
}

fn assert_slice_parity(label: &str, gpu: &[u8], cpu: &[u8], max_tol: u8, max_outliers_frac: f64) {
    assert_eq!(gpu.len(), cpu.len(), "{label}: length mismatch");
    let mut max_diff = 0u8;
    let mut over_2 = 0usize;
    let mut sum_diff = 0u64;
    for (&g, &c) in gpu.iter().zip(cpu.iter()) {
        let d = g.abs_diff(c);
        max_diff = max_diff.max(d);
        sum_diff += u64::from(d);
        if d > 2 {
            over_2 += 1;
        }
    }
    let mean_diff = sum_diff as f64 / gpu.len().max(1) as f64;
    let outlier_frac = over_2 as f64 / gpu.len().max(1) as f64;
    assert!(
        max_diff <= max_tol && outlier_frac <= max_outliers_frac && mean_diff < 0.6,
        "{label}: parity exceeded (max_diff={max_diff}, tol={max_tol}, over_2={over_2} ({:.4}%), mean_diff={mean_diff:.4})",
        outlier_frac * 100.0
    );
}

#[test]
fn gpu_linear_resize_rgb_matches_exact_f64_and_cpu() {
    let hostile = synthetic_rgb(640, 820);
    let smooth = realistic_comic_rgb(640, 820);
    for filter in [ResamplingFunction::CatmullRom, ResamplingFunction::Lanczos3] {
        let Some(gpu_hostile) = try_resize_rgb_linear_gpu(&hostile, 421, 539, filter) else {
            return;
        };
        let exact = ref_linear_resize_f64(hostile.as_raw(), 640, 820, 421, 539, 3, filter);
        assert_slice_parity(
            &format!("gpu_linear_resize_rgb_exact({filter:?})"),
            gpu_hostile.as_raw(),
            &exact,
            1,
            0.0,
        );

        let gpu_smooth = try_resize_rgb_linear_gpu(&smooth, 420, 540, filter).unwrap();
        let cpu_smooth = resize_rgb_linear_cpu(&smooth, 420, 540, filter);
        assert_slice_parity(
            &format!("gpu_linear_resize_rgb_cpu({filter:?})"),
            gpu_smooth.as_raw(),
            cpu_smooth.as_raw(),
            2,
            0.0,
        );
    }
}

#[test]
fn gpu_linear_resize_gray_matches_exact_f64_and_cpu() {
    let hostile = synthetic_luma(640, 820);
    let smooth: Vec<u8> = (0..(640 * 820))
        .map(|i| ((i % 640) * 180 / 640 + (i / 640) * 60 / 820 + 15) as u8)
        .collect();
    for filter in [ResamplingFunction::CatmullRom, ResamplingFunction::Lanczos3] {
        let Some(gpu_hostile) = try_resize_gray_linear_gpu(&hostile, 640, 820, 421, 539, filter)
        else {
            return;
        };
        let exact = ref_linear_resize_f64(&hostile, 640, 820, 421, 539, 1, filter);
        assert_slice_parity(
            &format!("gpu_linear_resize_gray_exact({filter:?})"),
            gpu_hostile.as_raw(),
            &exact,
            1,
            0.0,
        );

        let gpu_smooth = try_resize_gray_linear_gpu(&smooth, 640, 820, 420, 540, filter).unwrap();
        let cpu_smooth = resize_gray_slice_linear_cpu(&smooth, 640, 820, 420, 540, filter);
        assert_slice_parity(
            &format!("gpu_linear_resize_gray_cpu({filter:?})"),
            gpu_smooth.as_raw(),
            cpu_smooth.as_raw(),
            2,
            0.0,
        );
    }
}

#[test]
fn gpu_enhance_rgb_with_paper_cast_and_gamma_matches_cpu() {
    let src = synthetic_rgb(317, 253);
    let params = RgbEnhanceParams {
        color_profile: ColorProfile::Vivid,
        clarity_strength: 0.34,
        gamma_pct: 90,
        paper_cast: VintagePaperCast {
            paper_a: 0.012,
            paper_b: 0.036,
            strength: 0.72,
        },
        soft_proof: PreviewSoftProof::Off,
        ..RgbEnhanceParams::default()
    };
    let mut gpu = src.clone();
    if !try_enhance_rgb_gpu(&mut gpu, params) {
        return;
    }
    let mut cpu = src;
    enhance_rgb_cpu(&mut cpu, params);
    assert_slice_parity(
        "gpu_enhance_rgb(paper+clarity+vivid+gamma)",
        gpu.as_raw(),
        cpu.as_raw(),
        2,
        0.0,
    );
}

#[test]
fn gpu_mega_postprocess_rgb_matches_cpu_sequence() {
    let src = synthetic_rgb(317, 269);
    let params = RgbEnhanceParams {
        color_profile: ColorProfile::Vivid,
        clarity_strength: 0.32,
        gamma_pct: 95,
        paper_cast: VintagePaperCast {
            paper_a: 0.008,
            paper_b: 0.028,
            strength: 0.65,
        },
        soft_proof: PreviewSoftProof::Off,
        adaptive_vibrance: 1.08,
        chroma_denoise: true,
        equiluminant_pop: true,
    };
    let sharpen = 0.35;
    let mut gpu = src.clone();
    if !try_postprocess_rgb_gpu(&mut gpu, true, params, sharpen) {
        return;
    }
    let mut cpu = src;
    erase_rainbow_rgb(&mut cpu);
    enhance_rgb_cpu(&mut cpu, params);
    sharpen_rgb(&mut cpu, sharpen);
    assert_slice_parity(
        "gpu_mega_postprocess_rgb",
        gpu.as_raw(),
        cpu.as_raw(),
        4,
        0.002,
    );
}

#[test]
fn gpu_mega_postprocess_luma_matches_cpu_sequence() {
    let (w, h) = (317u32, 269u32);
    let src = synthetic_luma(w, h);
    let mut gpu = src.clone();
    if !try_postprocess_luma_gpu(&mut gpu, w, h, true, 0.24) {
        return;
    }
    let mut cpu = src;
    erase_rainbow_luma(&mut cpu, w, h);
    apply_clarity_luma_cpu(&mut cpu, w, h, 0.24);
    assert_slice_parity("gpu_mega_postprocess_luma", &gpu, &cpu, 3, 0.002);
}

#[test]
fn gpu_luma_polish_and_adaptive_screentone_fft_parity() {
    let (w, h) = (317u32, 269u32);
    let mut src = synthetic_luma(w, h);
    src[(30 * w + 30) as usize] = 254;
    src[(30 * w + 31) as usize] = 10; // isolated dust next to white
    let polish = LumaPolishParams {
        despeckle: true,
        carta_curve: true,
        ink_weight: InkWeight::Bold,
        sharpen_amount: 0.30,
        deadzone_snap: true,
    };
    let mut gpu = src.clone();
    if !try_postprocess_luma_full_gpu(&mut gpu, w, h, false, false, 0.24, polish) {
        return;
    }
    let mut cpu = src.clone();
    apply_clarity_luma_cpu(&mut cpu, w, h, 0.24);
    polish_luma_cpu(&mut cpu, w, h, polish);
    assert_slice_parity("gpu_luma_full_clarity_plus_polish", &gpu, &cpu, 2, 0.005);

    // Adaptive 2D-FFT Periodic Screentone Notcher: calms periodic halftone while keeping ink crisp
    let mut tone_page = vec![252u8; (256 * 256) as usize];
    for y in 0..256u32 {
        for x in 0..256u32 {
            let idx = (y * 256 + x) as usize;
            if (16..240).contains(&x) && (16..240).contains(&y) {
                let s = ((x as f32 * 0.25 * std::f32::consts::TAU).cos()
                    * (y as f32 * 0.25 * std::f32::consts::TAU).cos()
                    * 70.0
                    + 150.0) as u8;
                tone_page[idx] = s;
            }
            if (x == 128 || x == 129) && (32..224).contains(&y) {
                tone_page[idx] = 8; // crisp vertical ink stroke right through the screentone
            }
        }
    }
    let region_var = |buf: &[u8]| -> f64 {
        (40..100)
            .flat_map(|y| (40..100).map(move |x| f64::from(buf[y * 256 + x]) - 150.0))
            .map(|d| d * d)
            .sum()
    };
    let before_var = region_var(&tone_page);
    assert!(try_postprocess_luma_full_gpu(
        &mut tone_page,
        256,
        256,
        false,
        true,
        0.0,
        LumaPolishParams::default(),
    ));
    let after_var = region_var(&tone_page);
    assert!(
        after_var < before_var * 0.45,
        "adaptive 2D-FFT notcher must significantly reduce periodic screentone variance: before={before_var:.0} after={after_var:.0}"
    );
    assert!(
        tone_page[120 * 256 + 128] < 45,
        "crisp vertical ink stroke overlapping halftone must remain dark: got {}",
        tone_page[120 * 256 + 128]
    );
}

#[test]
fn gpu_upscale_deblock_and_edi_tighten_work_cleanly() {
    let (w, h) = (160u32, 160u32);
    // Artificial 8x8 JPEG block step of +16 at x=64, plus sharp ink edge of -180 at x=104
    let mut gray = vec![120u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            gray[(y * w + x) as usize] = if x >= 104 {
                12
            } else if x >= 64 {
                136
            } else {
                120
            };
        }
    }
    if !try_deblock_8x8_gray_gpu(&mut gray, w, h) {
        return;
    }
    assert!(
        gray[(80 * w + 64) as usize] < 136 && gray[(80 * w + 63) as usize] > 120,
        "modest 8x8 JPEG block step must soften smoothly across x=63|64"
    );
    assert_eq!(
        gray[(80 * w + 104) as usize],
        12,
        "sharp dark ink edge must remain untouched by 8x8 deblocker"
    );

    // RGB deblock + EDI tighten sanity (zero overshoot!)
    let mut rgb = RgbImage::from_fn(w, h, |x, y| {
        let d = (x as i32 - y as i32).clamp(-2, 2);
        let v = (128 + d * 45).clamp(20, 235) as u8;
        Rgb([v, v, v])
    });
    assert!(try_deblock_8x8_rgb_gpu(&mut rgb));
    let before_mid = rgb.get_pixel(81, 80).0[0];
    assert!(try_edi_tighten_rgb_gpu(&mut rgb, 0.35));
    assert!(
        rgb.get_pixel(81, 80).0[0] >= before_mid,
        "EDI stroke tightening should steepen the bright side of a blurred diagonal edge"
    );
    assert!(
        rgb.as_raw().iter().all(|&v| (20..=235).contains(&v)),
        "EDI tightening must never overshoot [lo, hi]"
    );
    assert!(try_edi_tighten_gray_gpu(&mut gray, w, h, 0.40));
}
