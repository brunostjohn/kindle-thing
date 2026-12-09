//! Cross-platform `wgpu` + WGSL GPU compute accelerator (Metal on macOS, DX12/Vulkan on Windows,
//! Vulkan on Linux) with automatic, silent CPU fallback when no GPU adapter is available or when
//! all GPU command slots are currently saturated by other worker threads.
//!
//! Runs the Kaleido 3 / Colorsoft 2D Radix-4 FFT rainbow eraser (`try_erase_rainbow_luma_gpu`)
//! with 0-LSB IEEE-754 bit-exact agreement with CPU `erase_rainbow_luma_cpu` (using the exact
//! same `f64`-derived twiddle tables and FMA-free complex multiplications).

mod cache;
mod shader;
mod slot;

use cache::{
    load_pipeline_cache_bytes, pipeline_cache_dir, pipeline_cache_filename,
    save_pipeline_cache_bytes, shader_source_digest,
};
use shader::{
    FFT_HALO, FFT_TILE, GpuRadix4Twiddle, MAX_BATCH_PAIRS, RAINBOW_FFT_WGSL,
    build_radix4_twiddle_bytes, build_rainbow_mask_bytes,
};
use slot::GpuSlot;
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, Ordering as AtomicOrdering},
};

const MAX_GPU_SLOTS: usize = 8;
/// Minimum pixel count before GPU dispatch overhead pays off over SIMD CPU for 2D FFT.
const GPU_MIN_PIXELS: usize = 512 * 512;
/// Maximum packed luma page size allowed on GPU (128 MiB = 134M pixels) to prevent VRAM exhaustion.
const MAX_GPU_SRC_BYTES: usize = 128 * 1024 * 1024;

struct GpuCompute {
    device: wgpu::Device,
    queue: wgpu::Queue,
    bgl: wgpu::BindGroupLayout,
    mask_buf: wgpu::Buffer,
    twiddle_buf: wgpu::Buffer,
    pass1: wgpu::ComputePipeline,
    pass2: wgpu::ComputePipeline,
    pass3: wgpu::ComputePipeline,
    max_src_bytes: usize,
    slots: Vec<Mutex<Option<GpuSlot>>>,
}

static GPU_INSTANCE: OnceLock<Option<GpuCompute>> = OnceLock::new();

impl GpuCompute {
    fn get() -> Option<&'static Self> {
        GPU_INSTANCE.get_or_init(Self::try_init).as_ref()
    }

    fn try_init() -> Option<Self> {
        if std::env::var_os("KINDLE_THING_DISABLE_GPU").is_some() {
            return None;
        }
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = smol::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))
        .ok()?;

        // Skip slow CPU software rasterizers — our SIMD CPU path is much faster than SwiftShader/WARP.
        let adapter_info = adapter.get_info();
        if adapter_info.device_type == wgpu::DeviceType::Cpu {
            return None;
        }

        let adapter_limits = adapter.limits();
        let min_buf_bytes = (MAX_BATCH_PAIRS * FFT_TILE * FFT_TILE * 8) as u64; // 16 MiB
        if adapter_limits.max_compute_workgroup_size_x < 256
            || adapter_limits.max_compute_invocations_per_workgroup < 256
            || adapter_limits.max_compute_workgroups_per_dimension < 256
            || adapter_limits.max_compute_workgroup_storage_size < 8192
            || adapter_limits.max_storage_buffers_per_shader_stage < 7
            || adapter_limits.max_storage_buffer_binding_size < min_buf_bytes
            || adapter_limits.max_buffer_size < min_buf_bytes
        {
            return None;
        }

        let max_src_bytes = (MAX_GPU_SRC_BYTES as u64)
            .min(adapter_limits.max_storage_buffer_binding_size)
            .min(adapter_limits.max_buffer_size) as usize;
        let mut required_limits =
            wgpu::Limits::downlevel_defaults().using_resolution(adapter_limits);
        required_limits.max_storage_buffers_per_shader_stage =
            required_limits.max_storage_buffers_per_shader_stage.max(7);
        required_limits.max_storage_buffer_binding_size = max_src_bytes as u64;
        required_limits.max_buffer_size = max_src_bytes as u64;
        required_limits.max_compute_workgroup_size_x =
            required_limits.max_compute_workgroup_size_x.max(256);
        required_limits.max_compute_invocations_per_workgroup = required_limits
            .max_compute_invocations_per_workgroup
            .max(256);
        required_limits.max_compute_workgroups_per_dimension = required_limits
            .max_compute_workgroups_per_dimension
            .max(256);
        required_limits.max_compute_workgroup_storage_size =
            required_limits.max_compute_workgroup_storage_size.max(8192);

        let supports_pipeline_cache = adapter.features().contains(wgpu::Features::PIPELINE_CACHE);
        let required_features = if supports_pipeline_cache {
            wgpu::Features::PIPELINE_CACHE
        } else {
            wgpu::Features::empty()
        };

        let (device, queue) = smol::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("kindle-thing-compute"),
            required_features,
            required_limits,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            trace: wgpu::Trace::Off,
        }))
        .ok()?;

        // Persistent on-disk compiled pipeline cache (active on Vulkan; Metal/DX12 also persist
        // compiled shaders natively via OS driver caches, and will light up automatically here
        // once wgpu enables `Features::PIPELINE_CACHE` on those backends).
        let shader_digest = shader_source_digest();
        let disk_cache_target = supports_pipeline_cache
            .then(|| {
                let key = wgpu::util::pipeline_cache_key(&adapter_info)?;
                let dir = pipeline_cache_dir()?;
                let path = dir.join(pipeline_cache_filename(&key, &shader_digest));
                Some((dir, key, path))
            })
            .flatten();
        let loaded_cache_bytes = disk_cache_target
            .as_ref()
            .and_then(|(_, _, path)| load_pipeline_cache_bytes(path, &shader_digest));
        let pipeline_cache = supports_pipeline_cache.then(|| {
            // SAFETY: `loaded_cache_bytes`, when `Some`, was produced by a prior call to
            // `PipelineCache::get_data` for this exact `(adapter_key, shader_digest)` and passed
            // our magic header + SHA-256 integrity verification (`decode_pipeline_cache_envelope`).
            // `fallback: true` guarantees graceful rebuild if the GPU driver version changed.
            unsafe {
                device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
                    label: Some("kindle-thing-pipeline-cache"),
                    data: loaded_cache_bytes.as_deref(),
                    fallback: true,
                })
            }
        });

        // --- Pipeline 1: Rainbow 2D Radix-4 FFT ---
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("rainbow-fft-wgsl"),
            source: wgpu::ShaderSource::Wgsl(RAINBOW_FFT_WGSL.into()),
        });

        let ro_storage = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let rw_storage = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: false },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let uniform = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rainbow-fft-bgl"),
            entries: &[
                uniform(0),
                ro_storage(1),
                ro_storage(2),
                ro_storage(3),
                rw_storage(4),
                rw_storage(5),
                rw_storage(6),
                ro_storage(7),
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rainbow-fft-layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });

        let cache_ref = pipeline_cache.as_ref();
        let make_pipeline = |entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&pipeline_layout),
                module: &shader,
                entry_point: Some(entry),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: cache_ref,
            })
        };

        // Compile all 3 FFT compute pipelines concurrently across CPU cores so cold init is fast.
        let (pass1, pass2, pass3) = std::thread::scope(|s| {
            let h1 = s.spawn(|| make_pipeline("pass1_row_fft"));
            let h2 = s.spawn(|| make_pipeline("pass2_col_fft_mask_ifft"));
            let p3 = make_pipeline("pass3_row_ifft_pack");
            (h1.join().ok(), h2.join().ok(), p3)
        });
        let (pass1, pass2) = (pass1?, pass2?);

        if let (Some(cache), Some((cache_dir, cache_key, cache_path))) =
            (pipeline_cache.as_ref(), disk_cache_target.as_ref())
            && let Some(new_data) = cache.get_data()
            && loaded_cache_bytes.as_deref() != Some(new_data.as_slice())
        {
            save_pipeline_cache_bytes(cache_dir, cache_key, cache_path, &shader_digest, &new_data);
        }

        let mask = build_rainbow_mask_bytes();
        let mask_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rainbow-mask"),
            size: (mask.len() * std::mem::size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&mask_buf, 0, bytemuck::cast_slice(&mask));

        let twiddles = build_radix4_twiddle_bytes();
        let twiddle_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rainbow-twiddles"),
            size: (twiddles.len() * std::mem::size_of::<GpuRadix4Twiddle>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&twiddle_buf, 0, bytemuck::cast_slice(&twiddles));

        let mut slots = Vec::with_capacity(MAX_GPU_SLOTS);
        for _ in 0..MAX_GPU_SLOTS {
            slots.push(Mutex::new(None));
        }

        Some(Self {
            device,
            queue,
            bgl,
            mask_buf,
            twiddle_buf,
            pass1,
            pass2,
            pass3,
            max_src_bytes,
            slots,
        })
    }
}

/// Attempt to run the Kaleido 3 / Colorsoft 2D FFT rainbow-eraser filter on the GPU using
/// cross-platform `wgpu` compute shaders (exact 4-stage Radix-4 matching CPU `erase_rainbow_luma_cpu`).
///
/// Uses non-blocking `try_lock()` across the GPU slot pool so multi-core CPU workers never stall
/// waiting on the GPU; returns `true` if the GPU processed all `active_tiles`, or `false` if the
/// caller should run the SIMD CPU fallback.
pub fn try_erase_rainbow_luma_gpu(
    src: &[u8],
    dst: &mut [u8],
    width: usize,
    height: usize,
    active_tiles: &[(usize, usize)],
) -> bool {
    if active_tiles.is_empty()
        || width < FFT_HALO
        || height < FFT_HALO
        || width.saturating_mul(height) < GPU_MIN_PIXELS
        || src.len() != width.saturating_mul(height)
        || dst.len() != src.len()
        || src.len() + 3 > MAX_GPU_SRC_BYTES
    {
        return false;
    }
    let Some(gpu) = GpuCompute::get() else {
        return false;
    };
    for slot_mutex in &gpu.slots {
        if let Ok(mut guard) = slot_mutex.try_lock() {
            let slot = guard.get_or_insert_with(|| {
                GpuCompute::create_slot(&gpu.device, &gpu.bgl, &gpu.mask_buf, &gpu.twiddle_buf)
            });
            return gpu.run_luma_in_slot(slot, src, dst, width, height, active_tiles);
        }
    }
    false
}

/// Release all idle per-slot GPU compute buffers (up to ~36 MiB per slot) once conversions
/// finish so unified memory / VRAM is returned to the OS while the app is idle.
pub fn release_idle_buffers() {
    let Some(Some(gpu)) = GPU_INSTANCE.get() else {
        return;
    };
    let mut freed = false;
    for slot_mutex in &gpu.slots {
        if let Ok(mut guard) = slot_mutex.try_lock()
            && guard.take().is_some()
        {
            freed = true;
        }
    }
    if freed {
        let _ = gpu.device.poll(wgpu::PollType::Poll);
    }
}

/// Warm up the GPU device and compiled shader pipelines asynchronously. Left opt-in (called
/// lazily on first rainbow-erased conversion) so startup idle RSS stays low.
pub fn prewarm_async() {
    if std::env::var_os("KINDLE_THING_DISABLE_GPU").is_some() {
        return;
    }
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, AtomicOrdering::AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("kindle-thing-gpu-warm".into())
        .spawn(|| {
            let _ = GpuCompute::get();
        });
}

/// Returns `true` if a hardware `wgpu` compute adapter is available on this machine.
pub fn is_gpu_compute_available() -> bool {
    GpuCompute::get().is_some()
}
