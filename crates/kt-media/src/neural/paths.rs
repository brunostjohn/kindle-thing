//! Bundled ONNX model discovery, SHA-256 verification, and compiled-cache invalidation.
//!
//! Ships two complementary MIT-licensed 2× comic/manga super-resolution models:
//! - **Waifu2x CUNet** (`waifu2x_cunet_art_n1_2x.onnx`, 4.9 MiB) — highest quality for color
//!   covers/pages and maximum-quality manga upscaling.
//! - **ArtCNN C4F32_DS** (`artcnn_c4f32_ds_2x.onnx`, 189 KiB) — ultra-fast 1×-space luma
//!   denoise+sharpen model (~138 pages/s on Apple Silicon) for B&W manga and fast AI mode.
//!
//! Priority order for resolving a model file:
//! 1. Environment override (`KINDLE_THING_ONNX_MODEL_PATH` / `KINDLE_THING_ARTCNN_MODEL_PATH`).
//! 2. Model bundled directly inside the installed app package (`.app/Contents/Resources/models`,
//!    `<WindowsInstallDir>/models`, `$APPDIR/usr/share/kindle-thing/models`, or FHS `../share`).
//! 3. Per-user cache directory fallback (`ProjectDirs::cache_dir()/onnx_models`) for unbundled
//!    `cargo run` development builds, verified against its pinned SHA-256 and auto-refreshed.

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

pub const ARTCNN_MODEL_FILENAME: &str = "artcnn_c4f32_ds_2x.onnx";
pub const ARTCNN_MODEL_URL: &str =
    "https://github.com/Artoriuz/ArtCNN/releases/download/v1.6.2/ArtCNN_C4F32_DS.onnx";
pub const ARTCNN_MODEL_SHA256: &str =
    "44b9e9bb2e5c3846f52cf354792a20b736554c39837561741fc17aec01046d85";

#[derive(Clone, Copy, Debug)]
pub struct ModelSpec {
    pub id: &'static str,
    pub filename: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub env_override: &'static str,
    pub display_name: &'static str,
}

pub const WAIFU2X_SPEC: ModelSpec = ModelSpec {
    id: "waifu2x_cunet_art_n1_2x",
    filename: MODEL_FILENAME,
    url: MODEL_URL,
    sha256: MODEL_SHA256,
    env_override: "KINDLE_THING_ONNX_MODEL_PATH",
    display_name: "Waifu2x CUNet 2×",
};

pub const ARTCNN_SPEC: ModelSpec = ModelSpec {
    id: "artcnn_c4f32_ds_2x",
    filename: ARTCNN_MODEL_FILENAME,
    url: ARTCNN_MODEL_URL,
    sha256: ARTCNN_MODEL_SHA256,
    env_override: "KINDLE_THING_ARTCNN_MODEL_PATH",
    display_name: "ArtCNN C4F32_DS 2×",
};

pub const ALL_MODEL_SPECS: [ModelSpec; 2] = [WAIFU2X_SPEC, ARTCNN_SPEC];

const MIN_MODEL_BYTES: u64 = 50_000;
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

pub fn find_bundled_model_path_for(filename: &str) -> Option<PathBuf> {
    let raw_exe = std::env::current_exe().ok()?;
    let exe = fs::canonicalize(&raw_exe).unwrap_or(raw_exe);
    let appdir = std::env::var_os("APPDIR").map(PathBuf::from);
    bundled_model_candidates(&exe, appdir.as_deref(), filename)
        .into_iter()
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() > MIN_MODEL_BYTES))
}

fn sha256_sidecar(model_path: &Path) -> PathBuf {
    model_path.with_extension("onnx.sha256")
}

fn cached_model_matches(path: &Path, expected_sha256: &str) -> bool {
    if !fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > MIN_MODEL_BYTES) {
        return false;
    }
    let sidecar = sha256_sidecar(path);
    if let Ok(recorded) = fs::read_to_string(&sidecar)
        && recorded.trim().eq_ignore_ascii_case(expected_sha256)
    {
        return true;
    }
    if sha256_file(path).is_ok_and(|digest| digest.eq_ignore_ascii_case(expected_sha256)) {
        let _ = fs::write(&sidecar, expected_sha256);
        return true;
    }
    false
}

/// Resolve the active path for `spec` (env override -> bundled package model -> user cache fallback).
pub fn model_cache_path(spec: ModelSpec) -> PathBuf {
    if let Ok(override_path) = std::env::var(spec.env_override) {
        let p = PathBuf::from(override_path);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
    if let Some(bundled) = find_bundled_model_path_for(spec.filename) {
        return bundled;
    }
    cache_base_dir().join(spec.filename)
}

pub fn is_model_cached(spec: ModelSpec) -> bool {
    if let Ok(override_path) = std::env::var(spec.env_override) {
        let p = PathBuf::from(override_path);
        if !p.as_os_str().is_empty() {
            return fs::metadata(&p).is_ok_and(|m| m.is_file() && m.len() > MIN_MODEL_BYTES);
        }
    }
    if find_bundled_model_path_for(spec.filename).is_some() {
        return true;
    }
    cached_model_matches(&cache_base_dir().join(spec.filename), spec.sha256)
}

/// Ensure `spec` exists locally: prefers env override, then bundled app model, and finally falls
/// back to a SHA-256-verified on-demand download for unbundled dev builds.
pub fn ensure_model_path(spec: ModelSpec) -> Result<PathBuf> {
    if let Ok(override_path) = std::env::var(spec.env_override) {
        let p = PathBuf::from(override_path);
        if !p.as_os_str().is_empty() {
            if p.is_file() {
                return Ok(p);
            }
            bail!(
                "Configured {} does not exist: {}",
                spec.env_override,
                p.display()
            );
        }
    }
    if let Some(bundled) = find_bundled_model_path_for(spec.filename) {
        return Ok(bundled);
    }

    let path = cache_base_dir().join(spec.filename);
    if cached_model_matches(&path, spec.sha256) {
        return Ok(path);
    }
    if std::env::var_os("KINDLE_THING_DISABLE_AI_DOWNLOAD").is_some() {
        bail!("Neural model download disabled by environment.");
    }

    let _guard = DOWNLOAD_LOCK
        .lock()
        .map_err(|_| anyhow::anyhow!("Neural model download lock poisoned"))?;
    if cached_model_matches(&path, spec.sha256) {
        return Ok(path);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).context("Failed to create ONNX model cache directory")?;
    }

    let tmp_path = path.with_extension("onnx.download");
    let resp = ureq::get(spec.url).call().with_context(|| {
        format!(
            "Failed to download pre-trained {} ONNX model",
            spec.display_name
        )
    })?;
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
    if digest != spec.sha256 {
        let _ = fs::remove_file(&tmp_path);
        bail!(
            "Downloaded {} ONNX model SHA-256 mismatch (got {digest}, expected {})",
            spec.display_name,
            spec.sha256
        );
    }
    fs::rename(&tmp_path, &path).context("Failed to finalize downloaded ONNX model")?;
    let _ = fs::write(sha256_sidecar(&path), spec.sha256);
    Ok(path)
}

/// Resolve the active Waifu2x model path (backwards-compatible helper).
pub fn neural_model_cache_path() -> PathBuf {
    model_cache_path(WAIFU2X_SPEC)
}

/// Whether the Waifu2x CUNet model is available locally.
pub fn is_neural_model_cached() -> bool {
    is_model_cached(WAIFU2X_SPEC)
}

/// Ensure the Waifu2x CUNet model is available locally.
pub fn ensure_neural_model_path() -> Result<PathBuf> {
    ensure_model_path(WAIFU2X_SPEC)
}

/// Resolve the active ArtCNN C4F32_DS model path.
pub fn artcnn_model_cache_path() -> PathBuf {
    model_cache_path(ARTCNN_SPEC)
}

/// Whether the ArtCNN C4F32_DS model is available locally.
pub fn is_artcnn_model_cached() -> bool {
    is_model_cached(ARTCNN_SPEC)
}

/// Ensure the ArtCNN C4F32_DS model is available locally.
pub fn ensure_artcnn_model_path() -> Result<PathBuf> {
    ensure_model_path(ARTCNN_SPEC)
}

/// Build a model-digest-keyed compiled cache directory (e.g. for CoreML MLProgram) and prune any
/// stale sibling `coreml_cache_*` folders left behind after a model update.
#[cfg(test)]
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
    prune_stale_coreml_caches(base_cache, "coreml_cache_", &dir_name);
    base_cache.join(dir_name)
}

/// Build a tagged CoreML compiled cache directory (e.g. `coreml_v2_cunet_gpu_500_<digest12>`) so
/// separate models and compute units (GPU vs ANE) never collide while stale digests get pruned.
#[cfg(any(not(all(target_os = "macos", target_arch = "x86_64")), test))]
pub fn prepare_tagged_cache_dir(
    base_cache: &Path,
    tag: &str,
    tile_full_in: usize,
    model_digest: &str,
) -> PathBuf {
    let prefix_len = 12.min(model_digest.len());
    let group_prefix = format!("coreml_v2_{tag}_");
    let dir_name = format!(
        "{group_prefix}{tile_full_in}_{}",
        &model_digest[..prefix_len]
    );
    prune_stale_coreml_caches(base_cache, &group_prefix, &dir_name);
    // Clean up legacy v1 dynamic CoreML caches (`coreml_cache_*`) that predate the v2 optimizer.
    prune_stale_coreml_caches(base_cache, "coreml_cache_", "");
    base_cache.join(dir_name)
}

#[cfg(any(not(all(target_os = "macos", target_arch = "x86_64")), test))]
pub fn prune_stale_coreml_caches(base_cache: &Path, prefix: &str, keep_dir_name: &str) {
    let Ok(entries) = fs::read_dir(base_cache) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with(prefix) && name_str != keep_dir_name {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}
