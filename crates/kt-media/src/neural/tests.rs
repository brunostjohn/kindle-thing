use super::*;
use std::path::{Path, PathBuf};

#[test]
fn mirror_coord_reflects_cleanly_at_both_bounds() {
    assert_eq!(mirror_coord(-1, 10), 1);
    assert_eq!(mirror_coord(-18, 256), 18);
    assert_eq!(mirror_coord(0, 10), 0);
    assert_eq!(mirror_coord(9, 10), 9);
    assert_eq!(mirror_coord(10, 10), 8);
    assert_eq!(mirror_coord(0, 1), 0);
}

#[test]
fn bundled_manifest_stays_in_sync_with_neural_constants() {
    let manifest_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/models/manifest.json");
    let raw =
        std::fs::read_to_string(&manifest_path).expect("assets/models/manifest.json must exist");
    let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let models = parsed["models"].as_array().expect("models array");
    for spec in ALL_MODEL_SPECS {
        let entry = models
            .iter()
            .find(|m| m["filename"].as_str() == Some(spec.filename))
            .unwrap_or_else(|| panic!("manifest must contain {}", spec.filename));
        assert_eq!(entry["id"].as_str(), Some(spec.id));
        assert_eq!(entry["url"].as_str(), Some(spec.url));
        assert_eq!(entry["sha256"].as_str(), Some(spec.sha256));
    }
}

#[test]
fn bundled_model_candidates_cover_macos_windows_and_linux_appimage() {
    let mac = paths::bundled_model_candidates(
        Path::new("/Applications/Kindle Thing.app/Contents/MacOS/kindle-thing"),
        None,
        MODEL_FILENAME,
    );
    assert!(mac.contains(&PathBuf::from(format!(
        "/Applications/Kindle Thing.app/Contents/Resources/models/{MODEL_FILENAME}"
    ))));

    let win = paths::bundled_model_candidates(
        Path::new("/Users/Alice/AppData/Local/Programs/Kindle Thing/kindle-thing.exe"),
        None,
        MODEL_FILENAME,
    );
    assert!(win.contains(&PathBuf::from(format!(
        "/Users/Alice/AppData/Local/Programs/Kindle Thing/models/{MODEL_FILENAME}"
    ))));

    let linux = paths::bundled_model_candidates(
        Path::new("/tmp/.mount_KindleAb12/usr/bin/kindle-thing"),
        Some(Path::new("/tmp/.mount_KindleAb12")),
        MODEL_FILENAME,
    );
    assert_eq!(
        linux.first(),
        Some(&PathBuf::from(format!(
            "/tmp/.mount_KindleAb12/usr/share/kindle-thing/models/{MODEL_FILENAME}"
        )))
    );

    // Inherited APPDIR from another AppImage must not hijack model resolution.
    let foreign = paths::bundled_model_candidates(
        Path::new("/usr/bin/kindle-thing"),
        Some(Path::new("/tmp/.mount_OtherApp99")),
        MODEL_FILENAME,
    );
    assert!(
        !foreign
            .iter()
            .any(|p| p.starts_with("/tmp/.mount_OtherApp99"))
    );
    assert!(foreign.contains(&PathBuf::from(format!(
        "/usr/share/kindle-thing/models/{MODEL_FILENAME}"
    ))));
}

#[test]
fn compiled_cache_dir_prunes_stale_model_digests() {
    let base = std::env::temp_dir().join(format!("kt-coreml-cache-prune-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let old = base.join("coreml_cache_420_old000000000");
    let legacy = base.join("coreml_cache_420");
    let keep_other = base.join("unrelated_dir");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::create_dir_all(&keep_other).unwrap();

    let active = paths::prepare_compiled_cache_dir(&base, 420, MODEL_SHA256);
    assert_eq!(
        active.file_name().and_then(|s| s.to_str()),
        Some("coreml_cache_420_8676098939ed")
    );
    assert!(!old.exists(), "stale digest cache must be pruned");
    assert!(!legacy.exists(), "legacy unhashed cache must be pruned");
    assert!(keep_other.exists(), "unrelated dirs must be untouched");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn tagged_cache_dir_isolates_gpu_and_ane_and_prunes_legacy_v1() {
    let base = std::env::temp_dir().join(format!("kt-coreml-tagged-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let legacy = base.join("coreml_cache_420_8676098939ed");
    let old_gpu = base.join("coreml_v2_cunet_gpu_500_old000000000");
    let keep_ane = base.join("coreml_v2_cunet_ane_500_8676098939ed");
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::create_dir_all(&old_gpu).unwrap();
    std::fs::create_dir_all(&keep_ane).unwrap();

    let active = paths::prepare_tagged_cache_dir(&base, "cunet_gpu", 500, MODEL_SHA256);
    assert_eq!(
        active.file_name().and_then(|s| s.to_str()),
        Some("coreml_v2_cunet_gpu_500_8676098939ed")
    );
    assert!(!legacy.exists(), "legacy v1 cache must be pruned");
    assert!(!old_gpu.exists(), "stale gpu cache must be pruned");
    assert!(keep_ane.exists(), "sibling ANE cache must stay intact");
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
#[test]
fn onnx_opt_f32_to_f16_edge_cases_match_ieee754() {
    assert_eq!(onnx_opt::f32_to_f16_bits(0.0), 0x0000);
    assert_eq!(onnx_opt::f32_to_f16_bits(-0.0), 0x8000);
    assert_eq!(onnx_opt::f32_to_f16_bits(1.0), 0x3C00);
    assert_eq!(onnx_opt::f32_to_f16_bits(-2.0), 0xC000);
    assert_eq!(onnx_opt::f32_to_f16_bits(0.5), 0x3800);
    assert_eq!(onnx_opt::f32_to_f16_bits(100_000.0), 0x7BFF); // Clamped to max finite f16
    assert_eq!(onnx_opt::f32_to_f16_bits(f32::INFINITY), 0x7C00);
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
#[test]
#[ignore = "live ONNX CoreML/DirectML/CPU benchmark comparing Hybrid, ArtCNN, and Waifu2x"]
fn bench_onnx_neural_models_live() {
    use image::{Luma, Rgb};
    use std::time::Instant;

    let gray = GrayImage::from_fn(908, 1300, |x, y| {
        if x % 110 < 2 || y % 150 < 2 {
            Luma([18])
        } else if (180..540).contains(&x) && (220..760).contains(&y) {
            Luma([if ((x / 2) ^ (y / 2)) & 1 == 0 {
                65
            } else {
                220
            }])
        } else {
            Luma([246])
        }
    });
    let rgb = RgbImage::from_fn(908, 1300, |x, y| {
        if x % 110 < 2 || y % 150 < 2 {
            Rgb([16, 16, 18])
        } else {
            Rgb([
                ((x * 200) / 908 + 30) as u8,
                ((y * 190) / 1300 + 30) as u8,
                180,
            ])
        }
    });

    // Verify optimizer stats on cached Waifu2x CUNet when present.
    if let Ok(path) = ensure_neural_model_path() {
        let raw = std::fs::read(&path).unwrap();
        let (_, stats) = onnx_opt::optimize_waifu2x_cunet_onnx(
            &raw,
            onnx_opt::OnnxOptOptions {
                to_fp16: true,
                fp16_io: false,
                static_input_shape: Some([
                    1,
                    3,
                    CUNET_TILE_FULL_IN as i64,
                    CUNET_TILE_FULL_IN as i64,
                ]),
                static_output_shape: Some([1, 3, CUNET_TILE_OUT as i64, CUNET_TILE_OUT as i64]),
            },
        )
        .unwrap();
        assert_eq!(stats.seblocks_collapsed, 4);
        assert_eq!(stats.neg_pads_replaced, 4);
        assert!(stats.fp16_converted);
        assert!(stats.opt_nodes < stats.orig_nodes / 2);
    }

    // Both pools must initialize simultaneously inside the same process (shared ORT Environment).
    assert!(artcnn_pool().is_some(), "ArtCNN pool must initialize");
    assert!(
        cunet_pool().is_some(),
        "Waifu2x CUNet pool must initialize alongside ArtCNN"
    );

    let mut outputs_by_model = Vec::new();
    for model in ComicAiModel::all() {
        let g0 = try_upscale_gray_2x_onnx_with_model(&gray, *model).unwrap();
        assert_eq!(g0.dimensions(), (1816, 2600));
        let r0 = try_upscale_rgb_2x_onnx_with_model(&rgb, *model).unwrap();
        assert_eq!(r0.dimensions(), (1816, 2600));

        let tg = Instant::now();
        let out_g = try_upscale_gray_2x_onnx_with_model(&gray, *model).unwrap();
        let g_ms = tg.elapsed().as_secs_f64() * 1000.0;
        let tr = Instant::now();
        let out_r = try_upscale_rgb_2x_onnx_with_model(&rgb, *model).unwrap();
        let r_ms = tr.elapsed().as_secs_f64() * 1000.0;

        let seam = out_g.get_pixel(ARTCNN_TILE_OUT as u32 - 1, 50)[0]
            .abs_diff(out_g.get_pixel(ARTCNN_TILE_OUT as u32, 50)[0]);
        assert!(seam <= 3, "{model:?} tile seam diff={seam}");
        eprintln!(
            "[LIVE {:8}] gray_2x={g_ms:5.1}ms ({:5.1} p/s) | rgb_2x={r_ms:5.1}ms ({:5.1} p/s) | seam={seam}",
            model.as_str(),
            1000.0 / g_ms,
            1000.0 / r_ms
        );
        outputs_by_model.push((*model, out_g, out_r));
    }
    // Verify Hybrid uses ArtCNN for gray and Waifu2x for RGB (no silent fallback!).
    assert_eq!(
        outputs_by_model[0].1.as_raw(),
        outputs_by_model[1].1.as_raw(),
        "Hybrid gray must match ArtCNN"
    );
    assert_eq!(
        outputs_by_model[0].2.as_raw(),
        outputs_by_model[2].2.as_raw(),
        "Hybrid rgb must match Waifu2x"
    );
    assert_ne!(
        outputs_by_model[1].1.as_raw(),
        outputs_by_model[2].1.as_raw(),
        "ArtCNN and Waifu2x gray must be distinct models"
    );
}
