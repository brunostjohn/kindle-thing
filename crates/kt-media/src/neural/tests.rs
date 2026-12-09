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
    let entry = models
        .iter()
        .find(|m| m["filename"].as_str() == Some(MODEL_FILENAME))
        .expect("manifest must contain MODEL_FILENAME");
    assert_eq!(entry["url"].as_str(), Some(MODEL_URL));
    assert_eq!(entry["sha256"].as_str(), Some(MODEL_SHA256));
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

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
#[test]
#[ignore = "live ONNX CoreML/DirectML/CPU benchmark using cached waifu2x_cunet_art_n1_2x.onnx"]
fn bench_onnx_waifu2x_cunet_2x_live() {
    use image::{Luma, Rgb};
    use std::time::Instant;

    let model = PathBuf::from("/tmp/waifu2x_cunet_art_n1_2x.onnx");
    if !model.exists() {
        eprintln!("Skipping live ONNX bench (missing {})", model.display());
        return;
    }
    assert_eq!(verify_file_sha256(&model).unwrap(), MODEL_SHA256);

    let gray = GrayImage::from_fn(800, 1150, |x, y| {
        if x % 120 < 2 || y % 160 < 2 {
            Luma([18])
        } else if (200..500).contains(&x) && (200..600).contains(&y) {
            Luma([if ((x / 2) ^ (y / 2)) & 1 == 0 {
                65
            } else {
                220
            }])
        } else {
            Luma([246])
        }
    });
    let rgb = RgbImage::from_fn(800, 1150, |x, y| {
        if x % 120 < 2 || y % 160 < 2 {
            Rgb([16, 16, 18])
        } else {
            Rgb([
                ((x * 200) / 800 + 30) as u8,
                ((y * 190) / 1150 + 30) as u8,
                180,
            ])
        }
    });

    let env = ort::init().with_name("kindle-thing-bench").build().unwrap();
    let cache_dir = std::env::temp_dir().join(format!("kt-coreml-bench-cache-{TILE_FULL_IN}"));
    let t_init = Instant::now();
    let mut sess = build_session(&env, &model, &cache_dir).unwrap();
    let init_ms = t_init.elapsed().as_secs_f64() * 1000.0;

    let t_warm = Instant::now();
    let out_g0 = run_gray_tiled(&mut sess, gray.as_raw(), 800, 1150).unwrap();
    let warm_ms = t_warm.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(out_g0.dimensions(), (1600, 2300));

    let t_gray = Instant::now();
    let out_g = run_gray_tiled(&mut sess, gray.as_raw(), 800, 1150).unwrap();
    let gray_ms = t_gray.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(out_g.dimensions(), (1600, 2300));

    let t_rgb = Instant::now();
    let out_r = run_rgb_tiled(&mut sess, rgb.as_raw(), 800, 1150).unwrap();
    let rgb_ms = t_rgb.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(out_r.dimensions(), (1600, 2300));

    let seam_diff = out_g.get_pixel(TILE_OUT as u32 - 1, 50)[0]
        .abs_diff(out_g.get_pixel(TILE_OUT as u32, 50)[0]);
    assert!(
        seam_diff <= 2,
        "tile seam artifact detected: diff={seam_diff}"
    );

    eprintln!(
        "\n=== LIVE ONNX WAIFU2X CUNET 2x (800x1150 -> 1600x2300) ===\n\
         session_init={init_ms:.1} ms | warm_page={warm_ms:.1} ms | gray_2x={gray_ms:.1} ms | rgb_2x={rgb_ms:.1} ms | seam_diff={seam_diff}"
    );
}
