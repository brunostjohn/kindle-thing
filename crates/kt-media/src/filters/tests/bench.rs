use crate::{
    fast_jpeg::{
        encode_adaptive_luma_jpeg_fast, encode_rgb_jpeg_420_with_psnr_bound, encode_rgb_jpeg_fast,
    },
    filters::{
        RgbEnhanceParams, VintagePaperCast, apply_clarity_luma, apply_eink_ink_curve_luma,
        auto_deskew_gray, auto_deskew_rgb, clean_comic_scan_rgb_extract_luma, crop_page_margins,
        denoise_speech_bubbles_luma, detect_vintage_newsprint_cast, enhance_rgb_cpu,
        enhance_rgb_fast, erase_rainbow_luma, erase_rainbow_rgb, prefilter_screentones_gray,
        prefilter_screentones_rgb, remove_bleed_through_luma, resize_gray_linear_fast,
        resize_rgb_linear_fast, sharpen_rgb, upscale_comic_gray,
    },
    gpu::{try_enhance_rgb_gpu, try_postprocess_rgb_gpu},
    images::{
        ComicPageInputs, DerivedAssetRequest, ImageOptions, MediaSpool, encode_4bit_eink_png,
        has_highlights_for_scan_cleanup, is_bw_page_for_model,
        prepare_comic_with_derived_cancellable,
    },
    panels::detect_panels_from_luma,
    tiles::{generate_hdv_tiles_from_rgb, generate_page_thumbnail_from_rgb},
};
use image::{GrayImage, Luma, Rgb, RgbImage};
use jpeg_encoder::SamplingFactor;
use kt_core::settings::{
    ColorProfile, ComicSharpen, ComicUpscale, InkWeight, KindleModel, PreviewSoftProof,
};
use pic_scale::ResamplingFunction;
use std::{fs::File, io::Write, path::Path, sync::Mutex, time::Instant};
use zune_jpeg::{
    JpegDecoder,
    zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
};

fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn time_ms<T>(f: impl FnOnce() -> T) -> (T, f64) {
    let t = Instant::now();
    (f(), ms_since(t))
}

fn decode_rgb_jpg(bytes: &[u8], w: u32, h: u32) -> RgbImage {
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB);
    let px = JpegDecoder::new_with_options(ZCursor::new(bytes), opts)
        .decode()
        .unwrap();
    RgbImage::from_raw(w, h, px).unwrap()
}

fn write_stored_cbz(path: &Path, names: &[String], page_bytes: &[u8]) {
    let mut zw = zip::ZipWriter::new(File::create(path).unwrap());
    let opts =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for name in names {
        zw.start_file(name, opts).unwrap();
        zw.write_all(page_bytes).unwrap();
    }
    zw.finish().unwrap();
}

#[test]
#[ignore = "manual release performance benchmark"]
fn bench_image_pipeline_6mp_gpu_vs_cpu() {
    let (w, h) = (1980u32, 2640u32);
    let color_page = RgbImage::from_fn(w, h, |x, y| {
        Rgb([
            ((x * 220) / w + 18) as u8,
            ((y * 220) / h + 18) as u8,
            ((((x ^ y) & 255) * 200) / 255 + 24) as u8,
        ])
    });
    let manga_page = GrayImage::from_fn(2400, 3200, |x, y| {
        if x % 320 < 4 || y % 400 < 4 {
            Luma([12])
        } else if (400..1200).contains(&x) && (400..1600).contains(&y) {
            Luma([if (x % 2 == 0) ^ (y % 2 == 0) { 40 } else { 225 }])
        } else {
            Luma([250])
        }
    });

    let params = RgbEnhanceParams {
        color_profile: ColorProfile::Vivid,
        clarity_strength: 0.34,
        gamma_pct: 100,
        paper_cast: VintagePaperCast::default(),
        soft_proof: PreviewSoftProof::Off,
        ..RgbEnhanceParams::default()
    };
    let params_no_cl = RgbEnhanceParams {
        clarity_strength: 0.0,
        ..params
    };

    let gpu_ok = try_enhance_rgb_gpu(&mut color_page.clone(), params);
    let _ = try_enhance_rgb_gpu(&mut color_page.clone(), params_no_cl);
    let _ = try_postprocess_rgb_gpu(&mut RgbImage::new(1264, 1680), true, params, 0.35);

    let iters = 5usize;
    let mut cpu_samples: Vec<RgbImage> = (0..iters).map(|_| color_page.clone()).collect();
    let (_, cpu_tot) = time_ms(|| {
        for img in &mut cpu_samples {
            enhance_rgb_cpu(img, params);
        }
    });
    let cpu_ms = cpu_tot / iters as f64;

    let (gpu_ms, gpu_nocl_ms, gpu_fused_1264_ms) = if gpu_ok {
        let mut s1: Vec<_> = (0..iters).map(|_| color_page.clone()).collect();
        let (_, g1) = time_ms(|| {
            for img in &mut s1 {
                assert!(try_enhance_rgb_gpu(img, params));
            }
        });
        let mut s2: Vec<_> = (0..iters).map(|_| color_page.clone()).collect();
        let (_, g2) = time_ms(|| {
            for img in &mut s2 {
                assert!(try_enhance_rgb_gpu(img, params_no_cl));
            }
        });
        let mut s3: Vec<_> = (0..iters)
            .map(|_| {
                resize_rgb_linear_fast(&color_page, 1264, 1680, ResamplingFunction::CatmullRom)
            })
            .collect();
        let (_, g3) = time_ms(|| {
            for img in &mut s3 {
                assert!(try_postprocess_rgb_gpu(img, true, params, 0.35));
            }
        });
        (g1 / iters as f64, g2 / iters as f64, g3 / iters as f64)
    } else {
        (-1.0, -1.0, -1.0)
    };

    let par_gpu_ms = if gpu_ok {
        let pages: Vec<RgbImage> = (0..16).map(|_| color_page.clone()).collect();
        let (_, par_tot) = time_ms(|| {
            std::thread::scope(|s| {
                for chunk in pages.chunks(2) {
                    let mut local = chunk.to_vec();
                    s.spawn(move || {
                        for img in &mut local {
                            enhance_rgb_fast(img, params);
                        }
                    });
                }
            });
        });
        par_tot / 16.0
    } else {
        -1.0
    };

    let (_, lin_rgb_ms) =
        time_ms(|| resize_rgb_linear_fast(&color_page, 1264, 1680, ResamplingFunction::Lanczos3));
    let ((mut m_work, _), deskew_ms) = time_ms(|| auto_deskew_gray(manga_page.clone()));
    let (_, tone_ms) = time_ms(|| prefilter_screentones_gray(&mut m_work, 1264.0 / 2400.0));
    let (resized_m, lin_gray_ms) =
        time_ms(|| resize_gray_linear_fast(&m_work, 1264, 1680, ResamplingFunction::CatmullRom));
    let mut luma = resized_m.into_raw();
    let (_, bleed_ms) = time_ms(|| remove_bleed_through_luma(&mut luma, 1264, 1680));
    let (_, mosq_ms) = time_ms(|| denoise_speech_bubbles_luma(&mut luma, 1264, 1680));
    let (png4, png4_ms) = time_ms(|| encode_4bit_eink_png(&luma, 1264, 1680).unwrap());

    eprintln!(
        "\n=== 5.2MP–7.7MP RELEASE BENCHMARK (OPTIMIZED) ===\n\
         Fused Clarity+Oklab Vivid (1980x2640, 1 thread): CPU={cpu_ms:.2} ms | GPU={gpu_ms:.2} ms (no_clarity={gpu_nocl_ms:.2} ms) ({:.1}x speedup)\n\
         Fused MEGA 1264x1680 (Rainbow+Clarity+Vivid+Sharpen, 1 submit): {gpu_fused_1264_ms:.2} ms\n\
         Fused Clarity+Oklab Vivid (16 pages, 8 workers): {par_gpu_ms:.2} ms/page ({:.0} pages/sec)\n\
         Linear-light 14-bit Lanczos3 RGB (1980x2640->1264x1680): {lin_rgb_ms:.2} ms\n\
         Manga 7.7MP (2400x3200 -> 1264x1680): deskew={deskew_ms:.2}ms | screentone={tone_ms:.2}ms | linear_resize={lin_gray_ms:.2}ms | bleed={bleed_ms:.2}ms | mosquito={mosq_ms:.2}ms | 4bit_png={png4_ms:.2}ms ({} KB)",
        cpu_ms / gpu_ms.max(0.01),
        1000.0 / par_gpu_ms.max(0.01),
        png4.len() / 1024
    );
}

fn build_synthetic_pages() -> (RgbImage, Vec<u8>, RgbImage, Vec<u8>) {
    let (cw, ch) = (1980u32, 2640u32);
    let color_src = RgbImage::from_fn(cw, ch, |x, y| {
        if x < 60 || x >= cw - 60 || y < 80 || y >= ch - 80 {
            Rgb([248, 246, 240])
        } else if x > 200 && x < 700 && y > 200 && y < 480 {
            if (x % 24 < 4) && (y % 32 < 18) {
                Rgb([18, 18, 20])
            } else {
                Rgb([252, 252, 250])
            }
        } else if (x % 600 < 10) || (y % 800 < 10) {
            Rgb([14, 14, 16])
        } else {
            Rgb([
                ((x * 210) / cw + 30) as u8,
                ((y * 190) / ch + 25) as u8,
                ((((x * 3 + y * 5) & 255) * 180) / 255 + 40) as u8,
            ])
        }
    });
    let color_jpg =
        encode_rgb_jpeg_fast(color_src.as_raw(), cw, ch, 90, SamplingFactor::F_2_2).unwrap();

    let (mw, mh) = (2400u32, 3200u32);
    let manga_src = RgbImage::from_fn(mw, mh, |x, y| {
        let v = if x < 80 || x >= mw - 80 || y < 100 || y >= mh - 100 {
            248u8
        } else if x > 240 && x < 900 && y > 260 && y < 640 {
            if (x % 28 < 4) && (y % 36 < 20) {
                12
            } else if (x % 28 == 5) && (y % 36 < 20) {
                232
            } else {
                253
            }
        } else if (x % 720 < 12) || (y % 960 < 12) {
            10
        } else if (400..1500).contains(&x) && (800..2200).contains(&y) {
            if ((x / 2) ^ (y / 2)) & 1 == 0 {
                45
            } else {
                222
            }
        } else if (1600..2100).contains(&x) && (1200..2000).contains(&y) {
            228
        } else {
            251
        };
        Rgb([v, v, v])
    });
    let manga_jpg =
        encode_rgb_jpeg_fast(manga_src.as_raw(), mw, mh, 88, SamplingFactor::F_2_2).unwrap();
    (color_src, color_jpg, manga_src, manga_jpg)
}

#[test]
#[ignore = "manual release end-to-end comic pipeline profiler"]
fn bench_full_pipeline_stage_breakdown() {
    let (color_src, color_jpg, _, manga_jpg) = build_synthetic_pages();
    let (cw, ch, mw, mh, tw, th) = (1980u32, 2640u32, 2400u32, 3200u32, 1264u32, 1680u32);
    let enhance_params = RgbEnhanceParams {
        color_profile: ColorProfile::Vivid,
        clarity_strength: 0.30,
        gamma_pct: 100,
        paper_cast: VintagePaperCast::default(),
        soft_proof: PreviewSoftProof::Off,
        ..RgbEnhanceParams::default()
    };
    let gpu_avail = try_enhance_rgb_gpu(&mut color_src.clone(), enhance_params);
    eprintln!("\n=== HARDWARE GPU AVAILABLE: {gpu_avail} ===");

    // Single-page Colorsoft breakdown
    let (rgb, t_decode) = time_ms(|| decode_rgb_jpg(&color_jpg, cw, ch));
    let ((rgb2, _), t_deskew) = time_ms(|| auto_deskew_rgb(rgb));
    let ((mut rgb, _), t_crop) = time_ms(|| crop_page_margins(rgb2));
    let (_, t_screen) = time_ms(|| {
        let sc = tw as f32 / rgb.width() as f32;
        prefilter_screentones_rgb(&mut rgb, sc)
    });
    let (mut rgb, t_resize) =
        time_ms(|| resize_rgb_linear_fast(&rgb, tw, th, ResamplingFunction::CatmullRom));
    let (_, t_scan) = time_ms(|| {
        let _ = has_highlights_for_scan_cleanup(&rgb);
        clean_comic_scan_rgb_extract_luma(&mut rgb, false)
    });
    let (_, t_isbw) = time_ms(|| is_bw_page_for_model(&rgb, true));
    let (_, t_rainbow) = time_ms(|| erase_rainbow_rgb(&mut rgb));
    let (_, t_enhance) = time_ms(|| {
        let _ = detect_vintage_newsprint_cast(&rgb, false);
        enhance_rgb_fast(&mut rgb, enhance_params);
    });
    let (_, t_sharpen) = time_ms(|| sharpen_rgb(&mut rgb, ComicSharpen::Crisp.amount()));
    let (_, t_thumb) = time_ms(|| generate_page_thumbnail_from_rgb(&rgb, None));
    let (_, t_panels) = time_ms(|| {
        let mut luma_p = vec![0u8; (tw * th) as usize];
        crate::simd::rgb_to_luma_simd(rgb.as_raw(), &mut luma_p);
        detect_panels_from_luma(&luma_p, tw, th, false)
    });
    let ((enc_jpg, bound_psnr), t_enc) =
        time_ms(|| encode_rgb_jpeg_420_with_psnr_bound(rgb.as_raw(), tw, th, 90).unwrap());
    let (true_psnr, t_redec) = time_ms(|| {
        let redec = decode_rgb_jpg(&enc_jpg, tw, th);
        let sq = crate::simd::mse_sq_sum_u8_simd(rgb.as_raw(), redec.as_raw());
        10.0 * (255.0 * 255.0 / (sq as f64 / rgb.as_raw().len() as f64)).log10()
    });
    let (_, t_hdv) = time_ms(|| generate_hdv_tiles_from_rgb(&rgb, 512, 512, 4, None));
    let sum_color = t_decode
        + t_deskew
        + t_crop
        + t_screen
        + t_resize
        + t_scan
        + t_isbw
        + t_rainbow
        + t_enhance
        + t_sharpen
        + t_thumb
        + t_panels
        + t_enc
        + t_redec;
    eprintln!(
        "\n--- SINGLE COLORSOFT PAGE (1980x2640 -> 1264x1680) ---\n\
         decode={t_decode:.2}ms | deskew={t_deskew:.2}ms | crop={t_crop:.2}ms | screentone={t_screen:.2}ms | linear_resize={t_resize:.2}ms\n\
         scan_clean={t_scan:.2}ms | is_bw={t_isbw:.2}ms | rainbow={t_rainbow:.2}ms | enhance={t_enhance:.2}ms | sharpen={t_sharpen:.2}ms\n\
         thumb={t_thumb:.2}ms | panels={t_panels:.2}ms | jpeg_enc={t_enc:.2}ms (bound_psnr={bound_psnr:?}, true_psnr={true_psnr:.2}) | psnr_redec={t_redec:.2}ms | hdv_tiles={t_hdv:.2}ms\n\
         TOTAL (no HDV) = {sum_color:.2} ms | TOTAL (with HDV) = {:.2} ms",
        sum_color - t_enc - t_redec + t_hdv
    );

    // Single-page Manga breakdown
    let (mrgb, mt_decode) = time_ms(|| decode_rgb_jpg(&manga_jpg, mw, mh));
    let ((mrgb2, _), mt_deskew) = time_ms(|| auto_deskew_rgb(mrgb));
    let ((mut mrgb, _), mt_crop) = time_ms(|| crop_page_margins(mrgb2));
    let (_, mt_screen) = time_ms(|| {
        let msc = tw as f32 / mrgb.width() as f32;
        prefilter_screentones_rgb(&mut mrgb, msc)
    });
    let (mut mrgb, mt_resize) =
        time_ms(|| resize_rgb_linear_fast(&mrgb, tw, th, ResamplingFunction::CatmullRom));
    let (mut mluma, mt_scan) = time_ms(|| {
        let (_, luma_opt) = clean_comic_scan_rgb_extract_luma(&mut mrgb, false);
        luma_opt.unwrap_or_else(|| {
            let mut out = vec![0u8; (tw * th) as usize];
            crate::simd::rgb_to_luma_simd(mrgb.as_raw(), &mut out);
            out
        })
    });
    let (_, mt_bleed) = time_ms(|| remove_bleed_through_luma(&mut mluma, tw, th));
    let (_, mt_mosq) = time_ms(|| denoise_speech_bubbles_luma(&mut mluma, tw, th));
    let (_, mt_ink) = time_ms(|| apply_eink_ink_curve_luma(&mut mluma));
    let (_, mt_rainbow) = time_ms(|| erase_rainbow_luma(&mut mluma, tw, th));
    let (_, mt_clarity) = time_ms(|| apply_clarity_luma(&mut mluma, tw, th, 0.24));
    let (_, mt_png4) = time_ms(|| encode_4bit_eink_png(&mluma, tw, th).unwrap());
    let (_, mt_ljpg) = time_ms(|| encode_adaptive_luma_jpeg_fast(&mluma, tw, th).unwrap());
    let sum_manga = mt_decode
        + mt_deskew
        + mt_crop
        + mt_screen
        + mt_resize
        + mt_scan
        + mt_bleed
        + mt_mosq
        + mt_ink
        + mt_rainbow
        + mt_clarity
        + mt_png4;
    eprintln!(
        "\n--- SINGLE MANGA PAGE (2400x3200 RGB -> 1264x1680) ---\n\
         decode={mt_decode:.2}ms | deskew={mt_deskew:.2}ms | crop={mt_crop:.2}ms | screentone={mt_screen:.2}ms | linear_resize={mt_resize:.2}ms\n\
         scan_clean={mt_scan:.2}ms | bleed={mt_bleed:.2}ms | mosq={mt_mosq:.2}ms | ink={mt_ink:.2}ms | rainbow={mt_rainbow:.2}ms | clarity={mt_clarity:.2}ms\n\
         4bit_png={mt_png4:.2}ms | adaptive_luma_jpg={mt_ljpg:.2}ms | TOTAL(4bit)={sum_manga:.2}ms"
    );

    // End-to-end 48-page CBZ throughput across all workers
    let tmp = std::env::temp_dir().join(format!("kt-bench-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let n_pages = 48usize;
    let names: Vec<String> = (0..n_pages).map(|i| format!("page_{i:04}.jpg")).collect();
    let (cbz_color, cbz_manga) = (tmp.join("color_48.cbz"), tmp.join("manga_48.cbz"));
    write_stored_cbz(&cbz_color, &names, &color_jpg);
    write_stored_cbz(&cbz_manga, &names, &manga_jpg);

    let run_cbz = |cbz: &Path, spool_name: &str, opts: &ImageOptions| -> (usize, u64, f64) {
        let spool = Mutex::new(MediaSpool::new(tmp.join(spool_name)));
        let ((pages, _), ms) = time_ms(|| {
            prepare_comic_with_derived_cancellable(
                ComicPageInputs::Cbz {
                    archive_path: cbz,
                    entries: &names,
                },
                opts,
                Some(&spool),
                None,
                |_| {},
            )
            .unwrap()
        });
        let total_bytes: u64 = pages.iter().map(|p| p.bytes).sum();
        (pages.len(), total_bytes, ms)
    };

    let color_opts = ImageOptions {
        compress: true,
        direction: "ltr".into(),
        crop_margins: true,
        rainbow_eraser: true,
        clean_scans: true,
        color_profile: ColorProfile::Vivid,
        local_contrast: true,
        auto_deskew: true,
        kindle_model: KindleModel::Colorsoft,
        derived: DerivedAssetRequest {
            thumbnails: true,
            guided_view: true,
            rtl: false,
            hdv_tiles: false,
            hdv_threshold: 1920,
            hdv_tile_size: 512,
            hdv_tile_padding: 4,
        },
        ..Default::default()
    };
    let (p1, b_color, e2e_color_ms) = run_cbz(&cbz_color, "s1.spool", &color_opts);
    let (_, _, e2e_color_warm_ms) = run_cbz(&cbz_color, "s1w.spool", &color_opts);

    let mut scribe_opts = color_opts.clone();
    scribe_opts.kindle_model = KindleModel::ScribeColorsoft;
    scribe_opts.derived.hdv_tiles = true;
    let (p2, b_scribe, e2e_scribe_ms) = run_cbz(&cbz_color, "s2.spool", &scribe_opts);

    let mut manga_opts = color_opts;
    manga_opts.direction = "rtl".into();
    manga_opts.color_profile = ColorProfile::Standard;
    manga_opts.four_bit_png = true;
    manga_opts.derived.rtl = true;
    let (p3, b_png4, e2e_manga_ms) = run_cbz(&cbz_manga, "s3.spool", &manga_opts);

    let mut manga_jpg_opts = manga_opts.clone();
    manga_jpg_opts.four_bit_png = false;
    let (p4, b_jpg, e2e_manga_jpg_ms) = run_cbz(&cbz_manga, "s4.spool", &manga_jpg_opts);

    let mut manga_smart_opts = manga_jpg_opts;
    manga_smart_opts.smart_bw_compression = true;
    manga_smart_opts.ink_weight = InkWeight::Subtle;
    let (p5, b_smart, e2e_smart_ms) = run_cbz(&cbz_manga, "s5.spool", &manga_smart_opts);

    let lowres_gray = GrayImage::from_fn(800, 1120, |x, y| {
        Luma([if x % 80 < 3 || y % 100 < 3 { 18 } else { 246 }])
    });
    let (_, up_fast_ms) =
        time_ms(|| upscale_comic_gray(&lowres_gray, 1600, 2240, ComicUpscale::Fast));

    eprintln!(
        "\n=== END-TO-END 48-PAGE CBZ PIPELINE (M4 MAX ALL WORKERS) ===\n\
         Colorsoft 48p (cold slots):            {e2e_color_ms:7.1} ms  ({:5.2} ms/p, {:5.1} p/s) [{p1} pages, {:.1} KB/p]\n\
         Colorsoft 48p (warm steady-state):     {e2e_color_warm_ms:7.1} ms  ({:5.2} ms/p, {:5.1} p/s)\n\
         Scribe CS 48p (1980x2640 + HDV tiles): {e2e_scribe_ms:7.1} ms  ({:5.2} ms/p, {:5.1} p/s) [{p2} pages, {:.1} KB/p]\n\
         Manga 48p 4-bit PNG (2400x3200->1264): {e2e_manga_ms:7.1} ms  ({:5.2} ms/p, {:5.1} p/s) [{p3} pages, {:.1} KB/p]\n\
         Manga 48p Adapt JPEG (2400x3200->1264):{e2e_manga_jpg_ms:7.1} ms  ({:5.2} ms/p, {:5.1} p/s) [{p4} pages, {:.1} KB/p]\n\
         Manga 48p SMART B&W + InkWeight:       {e2e_smart_ms:7.1} ms  ({:5.2} ms/p, {:5.1} p/s) [{p5} pages, {:.1} KB/p]\n\
         GPU Fast Upscale (800x1120->1600x2240): {up_fast_ms:.2} ms/page",
        e2e_color_ms / n_pages as f64,
        1000.0 * n_pages as f64 / e2e_color_ms,
        b_color as f64 / (n_pages as f64 * 1024.0),
        e2e_color_warm_ms / n_pages as f64,
        1000.0 * n_pages as f64 / e2e_color_warm_ms,
        e2e_scribe_ms / n_pages as f64,
        1000.0 * n_pages as f64 / e2e_scribe_ms,
        b_scribe as f64 / (n_pages as f64 * 1024.0),
        e2e_manga_ms / n_pages as f64,
        1000.0 * n_pages as f64 / e2e_manga_ms,
        b_png4 as f64 / (n_pages as f64 * 1024.0),
        e2e_manga_jpg_ms / n_pages as f64,
        1000.0 * n_pages as f64 / e2e_manga_jpg_ms,
        b_jpg as f64 / (n_pages as f64 * 1024.0),
        e2e_smart_ms / n_pages as f64,
        1000.0 * n_pages as f64 / e2e_smart_ms,
        b_smart as f64 / (n_pages as f64 * 1024.0),
    );
    let _ = std::fs::remove_dir_all(&tmp);
}
