//! Pre-trained ONNX 2× comic, manga, and illustration super-resolution & JPEG artifact removal
//! powered by `ort` (CoreML ANE/Metal on macOS arm64, DirectML DX12 on Windows, SIMD CPU on Linux).
//!
//! Uses MIT-licensed `waifu2x` (`nagadomi/nunif` `cunet/art/noise1_scale2x.onnx`, 4.9 MiB),
//! bundled inside release packages (`.app`, `.msi`, `.AppImage`) so it works offline and updates
//! atomically alongside the app, with an automatic SHA-256-verified dev-cache fallback.

mod paths;
#[cfg(test)]
mod tests;

pub use paths::{
    MODEL_FILENAME, MODEL_SHA256, MODEL_URL, ensure_neural_model_path, is_neural_model_cached,
    neural_model_cache_path,
};

use image::{GrayImage, RgbImage};

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
use anyhow::{Context, Result, bail};
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
use ort::{
    environment::Environment,
    session::{Session, builder::GraphOptimizationLevel},
    value::TensorRef,
};
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering as AtomicOrdering},
    },
};

/// `UpCUNet` (`scale = 2, offset = 36` output px = `18` input px border per side).
/// Using `TILE_IN = 384` (`TILE_FULL_IN = 420`, divisible by 4 -> `TILE_OUT = 768`) cuts border
/// padding waste >2x and keeps CoreML MLProgram ANE/Metal saturation high (~200-350 ms/page).
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
const TILE_IN: usize = 384;
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
const TILE_PAD_IN: usize = 18;
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
const TILE_FULL_IN: usize = TILE_IN + 2 * TILE_PAD_IN; // 420 (divisible by 4!)
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
const TILE_OUT: usize = TILE_IN * 2; // 768
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
const MAX_NEURAL_SESSIONS: usize = 4;

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
struct NeuralEngine {
    env: Environment,
    model_path: PathBuf,
    coreml_cache_dir: PathBuf,
    pool_state: Mutex<(Vec<Session>, usize)>,
    pool_cv: Condvar,
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
static NEURAL_ENGINE: OnceLock<Option<NeuralEngine>> = OnceLock::new();

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn ort_err<R>(ctx: &str, e: ort::Error<R>) -> anyhow::Error {
    anyhow::anyhow!("{ctx}: {e}")
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn build_session(env: &Environment, model_path: &Path, cache_dir: &Path) -> Result<Session> {
    let _ = fs::create_dir_all(cache_dir);
    let mut builder = Session::builder(env)
        .map_err(|e| ort_err("Failed to create ONNX Runtime session builder", e))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| ort_err("Failed to configure ONNX graph optimization", e))?
        .with_intra_threads(4)
        .map_err(|e| ort_err("Failed to configure ONNX intra-op threads", e))?
        .with_dimension_override("batch_size", 1)
        .map_err(|e| ort_err("Failed to override batch_size", e))?
        .with_dimension_override("input_height", TILE_FULL_IN as i64)
        .map_err(|e| ort_err("Failed to override input_height", e))?
        .with_dimension_override("input_width", TILE_FULL_IN as i64)
        .map_err(|e| ort_err("Failed to override input_width", e))?;

    #[cfg(target_os = "macos")]
    {
        use ort::ep::coreml::{ComputeUnits, CoreML, ModelFormat, SpecializationStrategy};
        let ep = CoreML::default()
            .with_model_format(ModelFormat::MLProgram)
            .with_compute_units(ComputeUnits::All)
            .with_specialization_strategy(SpecializationStrategy::FastPrediction)
            .with_low_precision_accumulation_on_gpu(true)
            .with_model_cache_dir(cache_dir.to_string_lossy())
            .build()
            .fail_silently();
        builder = builder
            .with_execution_providers([ep])
            .map_err(|e| ort_err("Failed to register CoreML EP", e))?;
    }

    #[cfg(target_os = "windows")]
    {
        let _ = cache_dir;
        let ep = ort::ep::DirectML::default().build().fail_silently();
        builder = builder
            .with_execution_providers([ep])
            .map_err(|e| ort_err("Failed to register DirectML EP", e))?;
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = cache_dir;
    }

    builder
        .commit_from_file(model_path)
        .map_err(|e| ort_err("Failed to load ONNX super-resolution model", e))
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
impl NeuralEngine {
    fn get() -> Option<&'static Self> {
        if std::env::var_os("KINDLE_THING_DISABLE_AI").is_some() {
            return None;
        }
        NEURAL_ENGINE
            .get_or_init(|| {
                let model_path = ensure_neural_model_path().ok()?;
                let model_digest = if std::env::var_os("KINDLE_THING_ONNX_MODEL_PATH").is_some() {
                    paths::sha256_file(&model_path).unwrap_or_else(|_| MODEL_SHA256.to_string())
                } else {
                    MODEL_SHA256.to_string()
                };
                let env = ort::init().with_name("kindle-thing-sr").build().ok()?;
                let coreml_cache_dir = paths::prepare_compiled_cache_dir(
                    &paths::cache_base_dir(),
                    TILE_FULL_IN,
                    &model_digest,
                );
                let first = build_session(&env, &model_path, &coreml_cache_dir).ok()?;
                Some(Self {
                    env,
                    model_path,
                    coreml_cache_dir,
                    pool_state: Mutex::new((vec![first], 0)),
                    pool_cv: Condvar::new(),
                })
            })
            .as_ref()
    }

    fn acquire_session(&self) -> Result<Session> {
        let mut st = self
            .pool_state
            .lock()
            .map_err(|_| anyhow::anyhow!("Neural session pool poisoned"))?;
        loop {
            if let Some(s) = st.0.pop() {
                st.1 += 1;
                return Ok(s);
            }
            if st.1 < MAX_NEURAL_SESSIONS {
                st.1 += 1;
                drop(st);
                match build_session(&self.env, &self.model_path, &self.coreml_cache_dir) {
                    Ok(s) => return Ok(s),
                    Err(e) => {
                        if let Ok(mut st2) = self.pool_state.lock() {
                            st2.1 = st2.1.saturating_sub(1);
                            self.pool_cv.notify_one();
                        }
                        return Err(e);
                    }
                }
            }
            st = self
                .pool_cv
                .wait(st)
                .map_err(|_| anyhow::anyhow!("Neural session pool wait failed"))?;
        }
    }

    fn release_session(&self, session: Session) {
        if let Ok(mut st) = self.pool_state.lock() {
            st.0.push(session);
            st.1 = st.1.saturating_sub(1);
            self.pool_cv.notify_one();
        }
    }
}

#[cfg(any(not(all(target_os = "macos", target_arch = "x86_64")), test))]
#[inline(always)]
fn mirror_coord(v: isize, len: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let last = len as isize - 1;
    let mut x = v;
    for _ in 0..4 {
        if x < 0 {
            x = -x;
        } else if x > last {
            x = 2 * last - x;
        } else {
            break;
        }
    }
    x.clamp(0, last) as usize
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn fill_rgb_tile_nchw(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    tx0: usize,
    ty0: usize,
    dst: &mut [f32],
) {
    const INV255: f32 = 1.0 / 255.0;
    let plane = TILE_FULL_IN * TILE_FULL_IN;
    let (r_plane, gb) = dst.split_at_mut(plane);
    let (g_plane, b_plane) = gb.split_at_mut(plane);
    let stride = src_w * 3;
    let pad = TILE_PAD_IN as isize;
    for dy in 0..TILE_FULL_IN {
        let sy = mirror_coord(ty0 as isize + dy as isize - pad, src_h);
        let row = &src[sy * stride..(sy + 1) * stride];
        let out_row = dy * TILE_FULL_IN;
        for dx in 0..TILE_FULL_IN {
            let sx = mirror_coord(tx0 as isize + dx as isize - pad, src_w);
            let o = sx * 3;
            let idx = out_row + dx;
            r_plane[idx] = f32::from(row[o]) * INV255;
            g_plane[idx] = f32::from(row[o + 1]) * INV255;
            b_plane[idx] = f32::from(row[o + 2]) * INV255;
        }
    }
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn fill_gray_tile_nchw(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    tx0: usize,
    ty0: usize,
    dst: &mut [f32],
) {
    const INV255: f32 = 1.0 / 255.0;
    let plane = TILE_FULL_IN * TILE_FULL_IN;
    let pad = TILE_PAD_IN as isize;
    for dy in 0..TILE_FULL_IN {
        let sy = mirror_coord(ty0 as isize + dy as isize - pad, src_h);
        let row = &src[sy * src_w..(sy + 1) * src_w];
        let out_row = dy * TILE_FULL_IN;
        for dx in 0..TILE_FULL_IN {
            let sx = mirror_coord(tx0 as isize + dx as isize - pad, src_w);
            let v = f32::from(row[sx]) * INV255;
            let idx = out_row + dx;
            dst[idx] = v;
            dst[plane + idx] = v;
            dst[2 * plane + idx] = v;
        }
    }
}

/// Upscale an RGB comic/illustration page 2× using pre-trained ONNX Waifu2x CUNet on
/// CoreML / DirectML / SIMD CPU with zero-seam reflection-padded tiling.
pub fn try_upscale_rgb_2x_onnx(rgb: &RgbImage) -> Option<RgbImage> {
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        let _ = rgb;
        None
    }
    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    {
        let (w, h) = (rgb.width() as usize, rgb.height() as usize);
        if w < 32 || h < 32 {
            return None;
        }
        let engine = NeuralEngine::get()?;
        let mut session = engine.acquire_session().ok()?;
        let res = run_rgb_tiled(&mut session, rgb.as_raw(), w, h);
        engine.release_session(session);
        res.ok()
    }
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn run_rgb_tiled(session: &mut Session, src: &[u8], w: usize, h: usize) -> Result<RgbImage> {
    let (out_w, out_h) = (w * 2, h * 2);
    let mut out = vec![0u8; out_w * out_h * 3];
    let mut tile_in = vec![0.0f32; 3 * TILE_FULL_IN * TILE_FULL_IN];

    for ty0 in (0..h).step_by(TILE_IN) {
        let valid_h = ((h - ty0) * 2).min(TILE_OUT);
        for tx0 in (0..w).step_by(TILE_IN) {
            let valid_w = ((w - tx0) * 2).min(TILE_OUT);
            fill_rgb_tile_nchw(src, w, h, tx0, ty0, &mut tile_in);
            let input = TensorRef::from_array_view((
                [1usize, 3, TILE_FULL_IN, TILE_FULL_IN],
                tile_in.as_slice(),
            ))?;
            let outputs = session.run(ort::inputs![input])?;
            let (shape, data) = outputs[0].try_extract_tensor::<f32>()?;
            if shape.len() != 4 || shape[1] != 3 {
                bail!("Unexpected ONNX output tensor shape: {shape:?}");
            }
            let (oh, ow) = (shape[2] as usize, shape[3] as usize);
            let plane = oh * ow;
            let r_p = &data[..plane];
            let g_p = &data[plane..2 * plane];
            let b_p = &data[2 * plane..3 * plane];
            let oy0 = ty0 * 2;
            let ox0 = tx0 * 2;
            for dy in 0..valid_h.min(oh) {
                let dst_row = &mut out[((oy0 + dy) * out_w + ox0) * 3..];
                let src_off = dy * ow;
                for dx in 0..valid_w.min(ow) {
                    let s = src_off + dx;
                    let o = dx * 3;
                    dst_row[o] = (r_p[s].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    dst_row[o + 1] = (g_p[s].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    dst_row[o + 2] = (b_p[s].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                }
            }
        }
    }
    RgbImage::from_raw(out_w as u32, out_h as u32, out)
        .context("ONNX RGB output buffer size mismatch")
}

/// Upscale a B&W/grayscale manga or comic page 2× using pre-trained ONNX Waifu2x CUNet on
/// CoreML / DirectML / SIMD CPU with zero-seam reflection-padded tiling.
pub fn try_upscale_gray_2x_onnx(gray: &GrayImage) -> Option<GrayImage> {
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        let _ = gray;
        None
    }
    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    {
        let (w, h) = (gray.width() as usize, gray.height() as usize);
        if w < 32 || h < 32 {
            return None;
        }
        let engine = NeuralEngine::get()?;
        let mut session = engine.acquire_session().ok()?;
        let res = run_gray_tiled(&mut session, gray.as_raw(), w, h);
        engine.release_session(session);
        res.ok()
    }
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn run_gray_tiled(session: &mut Session, src: &[u8], w: usize, h: usize) -> Result<GrayImage> {
    let (out_w, out_h) = (w * 2, h * 2);
    let mut out = vec![0u8; out_w * out_h];
    let mut tile_in = vec![0.0f32; 3 * TILE_FULL_IN * TILE_FULL_IN];

    for ty0 in (0..h).step_by(TILE_IN) {
        let valid_h = ((h - ty0) * 2).min(TILE_OUT);
        for tx0 in (0..w).step_by(TILE_IN) {
            let valid_w = ((w - tx0) * 2).min(TILE_OUT);
            fill_gray_tile_nchw(src, w, h, tx0, ty0, &mut tile_in);
            let input = TensorRef::from_array_view((
                [1usize, 3, TILE_FULL_IN, TILE_FULL_IN],
                tile_in.as_slice(),
            ))?;
            let outputs = session.run(ort::inputs![input])?;
            let (shape, data) = outputs[0].try_extract_tensor::<f32>()?;
            if shape.len() != 4 || shape[1] != 3 {
                bail!("Unexpected ONNX output tensor shape: {shape:?}");
            }
            let (oh, ow) = (shape[2] as usize, shape[3] as usize);
            let plane = oh * ow;
            let r_p = &data[..plane];
            let g_p = &data[plane..2 * plane];
            let b_p = &data[2 * plane..3 * plane];
            let oy0 = ty0 * 2;
            let ox0 = tx0 * 2;
            for dy in 0..valid_h.min(oh) {
                let dst_row = &mut out[(oy0 + dy) * out_w + ox0..];
                let src_off = dy * ow;
                for (dx, slot) in dst_row.iter_mut().enumerate().take(valid_w.min(ow)) {
                    let s = src_off + dx;
                    let y = 0.299 * r_p[s] + 0.587 * g_p[s] + 0.114 * b_p[s];
                    *slot = (y.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                }
            }
        }
    }
    GrayImage::from_raw(out_w as u32, out_h as u32, out)
        .context("ONNX gray output buffer size mismatch")
}

/// Optional background pre-warm when the user has `ComicUpscale::Ai` enabled and the model is
/// bundled or cached on disk.
pub fn prewarm_neural_if_cached() {
    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    {
        if !is_neural_model_cached() {
            return;
        }
        static STARTED: AtomicBool = AtomicBool::new(false);
        if STARTED.swap(true, AtomicOrdering::AcqRel) {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("kindle-thing-onnx-warm".into())
            .spawn(|| {
                let _ = NeuralEngine::get();
            });
    }
}

#[cfg(all(test, not(all(target_os = "macos", target_arch = "x86_64"))))]
pub(crate) fn verify_file_sha256(path: &std::path::Path) -> anyhow::Result<String> {
    paths::sha256_file(path)
}
