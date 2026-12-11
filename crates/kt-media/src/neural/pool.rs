//! Heterogeneous ONNX Runtime session pool (macOS CoreML `2×GPU + 2×ANE` FP16, Windows DirectML
//! FP16, Linux SIMD CPU FP32) backed by in-memory `onnx_opt` single-subgraph optimization.
//!
//! Cold start on Apple Silicon takes only 35–100 ms because GPU sessions compile first while ANE
//! sessions compile asynchronously on a background thread and join the shared free-list as soon as
//! they are ready (reaching ~11.9 p/s on Waifu2x CUNet and ~138 p/s on ArtCNN C4F32_DS).

#[cfg(target_os = "macos")]
use super::paths::{cache_base_dir, prepare_tagged_cache_dir};
use super::{
    onnx_opt::{OnnxOptOptions, optimize_waifu2x_cunet_onnx},
    paths::{ModelSpec, ensure_model_path, sha256_file},
};
use anyhow::{Context, Result};
use ort::{
    environment::Environment,
    session::{Session, builder::GraphOptimizationLevel},
};
#[cfg(target_os = "macos")]
use std::path::{Path, PathBuf};
use std::{
    fs,
    sync::{Arc, Condvar, Mutex, OnceLock},
};

/// ONNX Runtime allows only a single `Environment` per process; share it across both
/// Waifu2x CUNet and ArtCNN pools so Hybrid mode can run both concurrently.
static SHARED_ORT_ENV: OnceLock<Option<Environment>> = OnceLock::new();

fn shared_ort_env() -> Option<&'static Environment> {
    SHARED_ORT_ENV
        .get_or_init(|| ort::init().with_name("kindle-thing-sr").build().ok())
        .as_ref()
}

#[cfg(target_os = "macos")]
const MAX_GPU_SESSIONS: usize = 2;
#[cfg(target_os = "macos")]
const MAX_ANE_SESSIONS: usize = 2;

#[cfg(not(target_os = "macos"))]
const MAX_FALLBACK_SESSIONS: usize = 2;

pub(super) struct PoolConfig {
    pub spec: ModelSpec,
    pub cache_tag: &'static str,
    pub static_input_shape: [i64; 4],
    pub static_output_shape: [i64; 4],
}

struct PoolInner {
    env: &'static Environment,
    opt_bytes: Vec<u8>,
    #[cfg(target_os = "macos")]
    gpu_cache_dir: PathBuf,
    state: Mutex<PoolState>,
    cv: Condvar,
}

struct PoolState {
    free: Vec<Session>,
    gpu_created: usize,
    in_flight: usize,
}

pub(super) struct NeuralPool {
    inner: Arc<PoolInner>,
}

pub(super) fn ort_err<R>(ctx: &str, e: ort::Error<R>) -> anyhow::Error {
    anyhow::anyhow!("{ctx}: {e}")
}

fn build_session_from_bytes(
    env: &Environment,
    opt_bytes: &[u8],
    #[cfg(target_os = "macos")] units: ort::ep::coreml::ComputeUnits,
    #[cfg(target_os = "macos")] cache_dir: &Path,
) -> Result<Session> {
    let mut builder = Session::builder(env)
        .map_err(|e| ort_err("Failed to create ONNX Runtime session builder", e))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| ort_err("Failed to configure ONNX graph optimization", e))?
        .with_intra_threads(2)
        .map_err(|e| ort_err("Failed to configure ONNX intra-op threads", e))?;

    #[cfg(target_os = "macos")]
    {
        use ort::ep::coreml::{CoreML, ModelFormat, SpecializationStrategy};
        let _ = fs::create_dir_all(cache_dir);
        let ep = CoreML::default()
            .with_model_format(ModelFormat::MLProgram)
            .with_compute_units(units)
            .with_specialization_strategy(SpecializationStrategy::FastPrediction)
            .with_static_input_shapes(true)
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
        let ep = ort::ep::DirectML::default().build().fail_silently();
        builder = builder
            .with_execution_providers([ep])
            .map_err(|e| ort_err("Failed to register DirectML EP", e))?;
    }

    builder
        .commit_from_memory(opt_bytes)
        .map_err(|e| ort_err("Failed to load optimized ONNX super-resolution model", e))
}

impl NeuralPool {
    pub(super) fn init(cfg: PoolConfig) -> Option<Self> {
        if std::env::var_os("KINDLE_THING_DISABLE_AI").is_some() {
            return None;
        }
        let model_path = ensure_model_path(cfg.spec).ok()?;
        let raw_onnx = fs::read(&model_path)
            .with_context(|| format!("Failed to read {}", model_path.display()))
            .ok()?;
        let model_digest = if std::env::var_os(cfg.spec.env_override).is_some() {
            sha256_file(&model_path).unwrap_or_else(|_| cfg.spec.sha256.to_owned())
        } else {
            cfg.spec.sha256.to_owned()
        };

        // FP16 on Apple Silicon CoreML & Windows DirectML (half memory bandwidth, 100% fused);
        // FP32 on Linux/CPU where AVX/NEON runs FP32 natively without FP16 emulation overhead.
        let use_fp16 = cfg!(any(target_os = "macos", target_os = "windows"));
        let (opt_bytes, _stats) = optimize_waifu2x_cunet_onnx(
            &raw_onnx,
            OnnxOptOptions {
                to_fp16: use_fp16,
                fp16_io: false,
                static_input_shape: Some(cfg.static_input_shape),
                static_output_shape: Some(cfg.static_output_shape),
            },
        )
        .ok()?;

        let env = shared_ort_env()?;

        #[cfg(target_os = "macos")]
        {
            use ort::ep::coreml::ComputeUnits;
            let base = cache_base_dir();
            let tile_full = cfg.static_input_shape[2] as usize;
            let gpu_tag = format!("{}_gpu", cfg.cache_tag);
            let ane_tag = format!("{}_ane", cfg.cache_tag);
            let gpu_cache_dir = prepare_tagged_cache_dir(&base, &gpu_tag, tile_full, &model_digest);
            let ane_cache_dir = prepare_tagged_cache_dir(&base, &ane_tag, tile_full, &model_digest);

            // Compile 1st GPU session synchronously (~35-100 ms) so page 1 starts immediately.
            let first =
                build_session_from_bytes(env, &opt_bytes, ComputeUnits::CPUAndGPU, &gpu_cache_dir)
                    .ok()?;

            let inner = Arc::new(PoolInner {
                env,
                opt_bytes,
                gpu_cache_dir,
                state: Mutex::new(PoolState {
                    free: vec![first],
                    gpu_created: 1,
                    in_flight: 0,
                }),
                cv: Condvar::new(),
            });

            // Warm ANE sessions asynchronously on a background thread so cold start never stalls
            // while batch conversions quickly scale up to full 2×GPU + 2×ANE throughput.
            if std::env::var_os("KINDLE_THING_DISABLE_ANE").is_none() {
                let bg = Arc::clone(&inner);
                let _ = std::thread::Builder::new()
                    .name(format!("kt-ane-warm-{}", cfg.cache_tag))
                    .spawn(move || {
                        for _ in 0..MAX_ANE_SESSIONS {
                            if let Ok(ane_sess) = build_session_from_bytes(
                                bg.env,
                                &bg.opt_bytes,
                                ComputeUnits::CPUAndNeuralEngine,
                                &ane_cache_dir,
                            ) && let Ok(mut st) = bg.state.lock()
                            {
                                st.free.push(ane_sess);
                                bg.cv.notify_one();
                            } else {
                                break;
                            }
                        }
                    });
            }

            Some(Self { inner })
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = (model_digest, cfg.cache_tag);
            let first = build_session_from_bytes(env, &opt_bytes).ok()?;
            let inner = Arc::new(PoolInner {
                env,
                opt_bytes,
                state: Mutex::new(PoolState {
                    free: vec![first],
                    gpu_created: 1,
                    in_flight: 0,
                }),
                cv: Condvar::new(),
            });
            Some(Self { inner })
        }
    }

    pub(super) fn acquire(&self) -> Result<Session> {
        let mut st = self
            .inner
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("Neural session pool poisoned"))?;
        loop {
            if let Some(s) = st.free.pop() {
                st.in_flight += 1;
                return Ok(s);
            }
            #[cfg(target_os = "macos")]
            let max_on_demand = MAX_GPU_SESSIONS;
            #[cfg(not(target_os = "macos"))]
            let max_on_demand = MAX_FALLBACK_SESSIONS;

            if st.gpu_created < max_on_demand {
                st.gpu_created += 1;
                st.in_flight += 1;
                drop(st);
                #[cfg(target_os = "macos")]
                let built = build_session_from_bytes(
                    self.inner.env,
                    &self.inner.opt_bytes,
                    ort::ep::coreml::ComputeUnits::CPUAndGPU,
                    &self.inner.gpu_cache_dir,
                );
                #[cfg(not(target_os = "macos"))]
                let built = build_session_from_bytes(self.inner.env, &self.inner.opt_bytes);

                match built {
                    Ok(s) => return Ok(s),
                    Err(e) => {
                        if let Ok(mut st2) = self.inner.state.lock() {
                            st2.gpu_created = st2.gpu_created.saturating_sub(1);
                            st2.in_flight = st2.in_flight.saturating_sub(1);
                            self.inner.cv.notify_one();
                        }
                        return Err(e);
                    }
                }
            }
            st = self
                .inner
                .cv
                .wait(st)
                .map_err(|_| anyhow::anyhow!("Neural session pool wait failed"))?;
        }
    }

    pub(super) fn release(&self, session: Session) {
        if let Ok(mut st) = self.inner.state.lock() {
            st.free.push(session);
            st.in_flight = st.in_flight.saturating_sub(1);
            self.inner.cv.notify_one();
        }
    }
}
