//! Bundled ONNX model discovery, SHA-256 verification, and compiled-cache invalidation.
//!
//! Priority order for resolving a model file:
//! 1. `KINDLE_THING_ONNX_MODEL_PATH` environment override (for testing/dev).
//! 2. Model bundled directly inside the installed app package (`.app/Contents/Resources/models`,
//!    `<WindowsInstallDir>/models`, `$APPDIR/usr/share/kindle-thing/models`, or FHS `../share`).
//!    Bundled models ALWAYS take precedence over stale user-cache copies so app updates
//!    immediately pick up updated models.
//! 3. Per-user cache directory fallback (`ProjectDirs::cache_dir()/onnx_models`) for unbundled
//!    `cargo run` development builds, verified against `MODEL_SHA256` and auto-refreshed if stale.

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read as _,
    path::{Path, PathBuf},
    sync::Mutex,
};

pub const MODEL_FILENAME: &str = "waifu2x_cunet_art_n1_2x.onnx";
pub const MODEL_URL: &str = "https://huggingface.co/deepghs/waifu2x_onnx/resolve/main/20250502/onnx_models/cunet/art/noise1_scale2x.onnx";
pub const MODEL_SHA256: &str = "8676098939edfb0fc7d7a40839ec650ba9412229f703a9eb04d8ed521938f824";

const MIN_MODEL_BYTES: u64 = 100_000;
static DOWNLOAD_LOCK: Mutex<()> = Mutex::new(());

pub fn cache_base_dir() -> PathBuf {
    if let Some(proj) = directories::ProjectDirs::from("com", "kindlething", "KindleThing") {
        proj.cache_dir().join("onnx_models")
    } else {
        std::env::temp_dir().join("kindle-thing-onnx-models")
    }
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65_536];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Candidate paths inside an installed application bundle where `filename` may be shipped.
pub fn bundled_model_candidates(
    exe_path: &Path,
    appdir: Option<&Path>,
    filename: &str,
) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(4);
    if let Some(dir) = appdir
        && dir.is_absolute()
        && exe_path.starts_with(dir)
    {
        out.push(dir.join("usr/share/kindle-thing/models").join(filename));
    }
    if let Some(exe_dir) = exe_path.parent() {
        // macOS app bundle: Kindle Thing.app/Contents/MacOS/kindle-thing -> ../Resources/models
        if let Some(contents_dir) = exe_dir.parent() {
            out.push(contents_dir.join("Resources/models").join(filename));
            // Linux FHS / AppImage relative: .../usr/bin/kindle-thing -> ../share/kindle-thing/models
            out.push(
                contents_dir
                    .join("share/kindle-thing/models")
                    .join(filename),
            );
        }
        // Windows installed folder (and portable dir): <install_dir>/models/<filename>
        out.push(exe_dir.join("models").join(filename));
    }
    out
}

pub fn find_bundled_model_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let appdir = std::env::var_os("APPDIR").map(PathBuf::from);
    bundled_model_candidates(&exe, appdir.as_deref(), MODEL_FILENAME)
        .into_iter()
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() > MIN_MODEL_BYTES))
}

fn sha256_sidecar(model_path: &Path) -> PathBuf {
    model_path.with_extension("onnx.sha256")
}

fn cached_model_matches_expected(path: &Path) -> bool {
    if !fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > MIN_MODEL_BYTES) {
        return false;
    }
    let sidecar = sha256_sidecar(path);
    if let Ok(recorded) = fs::read_to_string(&sidecar)
        && recorded.trim().eq_ignore_ascii_case(MODEL_SHA256)
    {
        return true;
    }
    if sha256_file(path).is_ok_and(|digest| digest.eq_ignore_ascii_case(MODEL_SHA256)) {
        let _ = fs::write(&sidecar, MODEL_SHA256);
        return true;
    }
    false
}

/// Resolve the active model path (env override -> bundled package model -> user cache fallback).
pub fn neural_model_cache_path() -> PathBuf {
    if let Ok(override_path) = std::env::var("KINDLE_THING_ONNX_MODEL_PATH") {
        let p = PathBuf::from(override_path);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
    if let Some(bundled) = find_bundled_model_path() {
        return bundled;
    }
    cache_base_dir().join(MODEL_FILENAME)
}

pub fn is_neural_model_cached() -> bool {
    if let Ok(override_path) = std::env::var("KINDLE_THING_ONNX_MODEL_PATH") {
        let p = PathBuf::from(override_path);
        if !p.as_os_str().is_empty() {
            return fs::metadata(&p).is_ok_and(|m| m.is_file() && m.len() > MIN_MODEL_BYTES);
        }
    }
    if find_bundled_model_path().is_some() {
        return true;
    }
    cached_model_matches_expected(&cache_base_dir().join(MODEL_FILENAME))
}

/// Return the local path to the ONNX model: prefers env override, then the model bundled inside
/// the installed app (which auto-updates with the app), and finally falls back to a SHA-256-
/// verified on-demand download for unbundled dev builds.
pub fn ensure_neural_model_path() -> Result<PathBuf> {
    if let Ok(override_path) = std::env::var("KINDLE_THING_ONNX_MODEL_PATH") {
        let p = PathBuf::from(override_path);
        if !p.as_os_str().is_empty() {
            if p.is_file() {
                return Ok(p);
            }
            bail!(
                "Configured KINDLE_THING_ONNX_MODEL_PATH does not exist: {}",
                p.display()
            );
        }
    }
    if let Some(bundled) = find_bundled_model_path() {
        return Ok(bundled);
    }

    let path = cache_base_dir().join(MODEL_FILENAME);
    if cached_model_matches_expected(&path) {
        return Ok(path);
    }
    if std::env::var_os("KINDLE_THING_DISABLE_AI_DOWNLOAD").is_some() {
        bail!("Neural model download disabled by environment.");
    }

    let _guard = DOWNLOAD_LOCK
        .lock()
        .map_err(|_| anyhow::anyhow!("Neural model download lock poisoned"))?;
    if cached_model_matches_expected(&path) {
        return Ok(path);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).context("Failed to create ONNX model cache directory")?;
    }

    let tmp_path = path.with_extension("onnx.download");
    let resp = ureq::get(MODEL_URL)
        .call()
        .context("Failed to download pre-trained Waifu2x 2x ONNX model")?;
    let mut reader = resp.into_body().into_reader();
    let mut out_file = fs::File::create(&tmp_path).context("Failed to create model temp file")?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65_536];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        std::io::Write::write_all(&mut out_file, &buf[..n])?;
    }
    drop(out_file);

    let digest = hex::encode(hasher.finalize());
    if digest != MODEL_SHA256 {
        let _ = fs::remove_file(&tmp_path);
        bail!("Downloaded ONNX model SHA-256 mismatch (got {digest}, expected {MODEL_SHA256})");
    }
    fs::rename(&tmp_path, &path).context("Failed to finalize downloaded ONNX model")?;
    let _ = fs::write(sha256_sidecar(&path), MODEL_SHA256);
    Ok(path)
}

/// Build a model-digest-keyed compiled cache directory (e.g. for CoreML MLProgram) and prune any
/// stale sibling `coreml_cache_*` folders left behind after a model update.
#[cfg(any(not(all(target_os = "macos", target_arch = "x86_64")), test))]
pub fn prepare_compiled_cache_dir(
    base_cache: &Path,
    tile_full_in: usize,
    model_digest: &str,
) -> PathBuf {
    let prefix_len = 12.min(model_digest.len());
    let dir_name = format!(
        "coreml_cache_{tile_full_in}_{}",
        &model_digest[..prefix_len]
    );
    prune_stale_coreml_caches(base_cache, &dir_name);
    base_cache.join(dir_name)
}

#[cfg(any(not(all(target_os = "macos", target_arch = "x86_64")), test))]
pub fn prune_stale_coreml_caches(base_cache: &Path, keep_dir_name: &str) {
    let Ok(entries) = fs::read_dir(base_cache) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with("coreml_cache_") && name_str != keep_dir_name {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}
