//! Cross-platform `wgpu` + WGSL GPU compute accelerator (Metal on macOS, DX12/Vulkan on Windows,
//! Vulkan on Linux) with automatic, silent CPU fallback when no GPU adapter is available or when
//! all GPU command slots are currently saturated by other worker threads.

use bytemuck::{Pod, Zeroable};
use std::f32::consts::PI;
use std::sync::{Mutex, OnceLock};

const FFT_TILE: usize = 256;
const FFT_HALO: usize = 32;
const FFT_STRIDE: usize = FFT_TILE - 2 * FFT_HALO; // 192
const MAX_BATCH_PAIRS: usize = 64; // 128 real 256x256 tiles per single GPU dispatch (32 MiB)
const TILE_OUT_U32_STRIDE: usize = FFT_STRIDE / 4; // 48 u32s = 192 bytes per tile row
const TILE_OUT_U32S: usize = FFT_STRIDE * TILE_OUT_U32_STRIDE; // 9,216 u32s = 36 KiB per tile
const MAX_GPU_SLOTS: usize = 2;
/// Minimum pixel count before GPU dispatch overhead pays off over SIMD CPU.
const GPU_MIN_PIXELS: usize = 512 * 512;
/// Maximum packed luma page size allowed on GPU (128 MiB = 134M pixels) to prevent VRAM exhaustion.
const MAX_GPU_SRC_BYTES: usize = 128 * 1024 * 1024;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct FftParams {
    width: u32,
    height: u32,
    num_pairs: u32,
    _pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct TilePair {
    xa: u32,
    ya: u32,
    xb: u32, // 0xFFFF_FFFF indicates unpaired (tile B is zero)
    yb: u32,
}

const RAINBOW_FFT_WGSL: &str = r#"
struct Params {
    width: u32,
    height: u32,
    num_pairs: u32,
    _pad: u32,
};

struct TilePair {
    xa: u32,
    ya: u32,
    xb: u32,
    yb: u32,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> tile_pairs: array<TilePair>;
@group(0) @binding(2) var<storage, read> src_packed: array<u32>;
@group(0) @binding(3) var<storage, read> mask_buf: array<f32>;
@group(0) @binding(4) var<storage, read_write> buf_a: array<vec2<f32>>;
@group(0) @binding(5) var<storage, read_write> buf_b: array<vec2<f32>>;
@group(0) @binding(6) var<storage, read_write> out_packed: array<u32>;

var<workgroup> sh: array<vec2<f32>, 256>;

fn mirror_coord(v_in: i32, len_i: i32) -> u32 {
    if (len_i <= 1) {
        return 0u;
    }
    var v: i32 = v_in;
    let last: i32 = len_i - 1;
    for (var iter: u32 = 0u; iter < 8u; iter = iter + 1u) {
        if (v < 0) {
            v = -v;
        } else if (v > last) {
            v = 2 * last - v;
        } else {
            break;
        }
    }
    return u32(clamp(v, 0, last));
}

fn read_luma_u8(x: u32, y: u32) -> f32 {
    let idx: u32 = y * params.width + x;
    let word: u32 = src_packed[idx >> 2u];
    let shift: u32 = (idx & 3u) << 3u;
    return f32((word >> shift) & 0xFFu);
}

fn fft256_in_place(tid: u32, sign: f32) {
    var half: u32 = 1u;
    for (var stage: u32 = 0u; stage < 8u; stage = stage + 1u) {
        let len: u32 = half << 1u;
        let block: u32 = tid / len;
        let offset: u32 = tid - block * len;
        let is_upper: bool = offset < half;
        let k: u32 = select(offset - half, offset, is_upper);
        let base: u32 = block * len;
        let idx_lo: u32 = base + k;
        let idx_hi: u32 = idx_lo + half;

        let u: vec2<f32> = sh[idx_lo];
        let v_raw: vec2<f32> = sh[idx_hi];
        workgroupBarrier();

        let angle: f32 = sign * (6.283185307179586 / f32(len)) * f32(k);
        let w: vec2<f32> = vec2<f32>(cos(angle), sin(angle));
        let v: vec2<f32> = vec2<f32>(
            v_raw.x * w.x - v_raw.y * w.y,
            v_raw.x * w.y + v_raw.y * w.x
        );

        sh[tid] = select(u - v, u + v, is_upper);
        workgroupBarrier();
        half = len;
    }
}

@compute @workgroup_size(256, 1, 1)
fn pass1_row_fft(
    @builtin(workgroup_id) wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let row: u32 = wg.x;
    let pair_idx: u32 = wg.y;
    let tid: u32 = lid.x;
    let src_x: u32 = reverseBits(tid) >> 24u;
    let tp: TilePair = tile_pairs[pair_idx];
    let w_i: i32 = i32(params.width);
    let h_i: i32 = i32(params.height);

    let sya: u32 = mirror_coord(i32(tp.ya) + i32(row) - 32, h_i);
    let sxa: u32 = mirror_coord(i32(tp.xa) + i32(src_x) - 32, w_i);
    let va: f32 = read_luma_u8(sxa, sya);

    var vb: f32 = 0.0;
    if (tp.xb != 0xFFFFFFFFu) {
        let syb: u32 = mirror_coord(i32(tp.yb) + i32(row) - 32, h_i);
        let sxb: u32 = mirror_coord(i32(tp.xb) + i32(src_x) - 32, w_i);
        vb = read_luma_u8(sxb, syb);
    }

    sh[tid] = vec2<f32>(va, vb);
    workgroupBarrier();
    fft256_in_place(tid, -1.0);

    // Write transposed: (pair_idx, col=tid, row=row)
    let tile_base: u32 = pair_idx * 65536u;
    buf_a[tile_base + tid * 256u + row] = sh[tid];
}

@compute @workgroup_size(256, 1, 1)
fn pass2_col_fft_mask_ifft(
    @builtin(workgroup_id) wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let col: u32 = wg.x;
    let pair_idx: u32 = wg.y;
    let tid: u32 = lid.x;
    let rev: u32 = reverseBits(tid) >> 24u;
    let tile_base: u32 = pair_idx * 65536u;

    sh[tid] = buf_a[tile_base + col * 256u + rev];
    workgroupBarrier();
    fft256_in_place(tid, -1.0);

    // Apply pre-scaled (1 / 65536) symmetric diagonal attenuation mask
    let gain: f32 = mask_buf[col * 256u + tid];
    sh[tid] = sh[tid] * gain;
    workgroupBarrier();

    // Bit-reverse inside shared memory before inverse column FFT
    let v_rev: vec2<f32> = sh[rev];
    workgroupBarrier();
    sh[tid] = v_rev;
    workgroupBarrier();

    fft256_in_place(tid, 1.0);

    // Write transposed back: (pair_idx, row=tid, col=col)
    buf_b[tile_base + tid * 256u + col] = sh[tid];
}

@compute @workgroup_size(256, 1, 1)
fn pass3_row_ifft_pack(
    @builtin(workgroup_id) wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let row: u32 = wg.x;
    let pair_idx: u32 = wg.y;
    let tid: u32 = lid.x;
    let rev: u32 = reverseBits(tid) >> 24u;
    let tile_base: u32 = pair_idx * 65536u;

    sh[tid] = buf_b[tile_base + row * 256u + rev];
    workgroupBarrier();
    fft256_in_place(tid, 1.0);

    // Pack valid 192-pixel interior [32..224] for rows [32..224] (48 u32s per row, zero races)
    if (row >= 32u && row < 224u && tid < 48u) {
        let dy: u32 = row - 32u;
        let bx: u32 = 32u + tid * 4u;
        let a0: u32 = u32(clamp(sh[bx].x, 0.0, 255.0) + 0.5);
        let a1: u32 = u32(clamp(sh[bx + 1u].x, 0.0, 255.0) + 0.5);
        let a2: u32 = u32(clamp(sh[bx + 2u].x, 0.0, 255.0) + 0.5);
        let a3: u32 = u32(clamp(sh[bx + 3u].x, 0.0, 255.0) + 0.5);
        let word_a: u32 = a0 | (a1 << 8u) | (a2 << 16u) | (a3 << 24u);
        let out_a_base: u32 = (pair_idx * 2u) * 9216u;
        out_packed[out_a_base + dy * 48u + tid] = word_a;

        let tp: TilePair = tile_pairs[pair_idx];
        if (tp.xb != 0xFFFFFFFFu) {
            let b0: u32 = u32(clamp(sh[bx].y, 0.0, 255.0) + 0.5);
            let b1: u32 = u32(clamp(sh[bx + 1u].y, 0.0, 255.0) + 0.5);
            let b2: u32 = u32(clamp(sh[bx + 2u].y, 0.0, 255.0) + 0.5);
            let b3: u32 = u32(clamp(sh[bx + 3u].y, 0.0, 255.0) + 0.5);
            let word_b: u32 = b0 | (b1 << 8u) | (b2 << 16u) | (b3 << 24u);
            let out_b_base: u32 = (pair_idx * 2u + 1u) * 9216u;
            out_packed[out_b_base + dy * 48u + tid] = word_b;
        }
    }
}
"#;

struct GpuSlot {
    params_buf: wgpu::Buffer,
    pairs_buf: wgpu::Buffer,
    src_buf: wgpu::Buffer,
    src_cap_bytes: usize,
    buf_a: wgpu::Buffer,
    buf_b: wgpu::Buffer,
    out_buf: wgpu::Buffer,
    staging_buf: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    upload_scratch: Vec<u8>,
}

struct GpuCompute {
    device: wgpu::Device,
    queue: wgpu::Queue,
    bgl: wgpu::BindGroupLayout,
    mask_buf: wgpu::Buffer,
    pass1: wgpu::ComputePipeline,
    pass2: wgpu::ComputePipeline,
    pass3: wgpu::ComputePipeline,
    max_src_bytes: usize,
    slots: Vec<Mutex<GpuSlot>>,
}

fn build_rainbow_mask_bytes() -> Vec<f32> {
    let inv_n2 = 1.0f32 / ((FFT_TILE * FFT_TILE) as f32);
    let mut mask = vec![inv_n2; FFT_TILE * FFT_TILE];
    let n = FFT_TILE as f32;
    for ky in 0..FFT_TILE {
        let fy = if ky <= FFT_TILE / 2 {
            ky as f32 / n
        } else {
            (ky as i32 - FFT_TILE as i32) as f32 / n
        };
        for kx in 0..FFT_TILE {
            let fx = if kx <= FFT_TILE / 2 {
                kx as f32 / n
            } else {
                (kx as i32 - FFT_TILE as i32) as f32 / n
            };
            let r = (fx * fx + fy * fy).sqrt();
            if r <= 0.27 {
                continue;
            }
            let deg = fy.atan2(fx).to_degrees().rem_euclid(360.0);
            let rem = (deg - 45.0).rem_euclid(90.0);
            let angle_dist = rem.min(90.0 - rem);
            if angle_dist >= 13.0 {
                continue;
            }
            let rw = if r >= 0.30 {
                1.0
            } else {
                0.5 * (1.0 - (PI * (r - 0.27) / 0.03).cos())
            };
            let aw = if angle_dist <= 10.0 {
                1.0
            } else {
                0.5 * (1.0 + (PI * (angle_dist - 10.0) / 3.0).cos())
            };
            mask[ky * FFT_TILE + kx] = (1.0 - 0.90 * (rw * aw)) * inv_n2;
        }
    }
    mask
}

impl GpuCompute {
    fn get() -> Option<&'static Self> {
        static INSTANCE: OnceLock<Option<GpuCompute>> = OnceLock::new();
        INSTANCE.get_or_init(Self::try_init).as_ref()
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
        if adapter.get_info().device_type == wgpu::DeviceType::Cpu {
            return None;
        }

        let adapter_limits = adapter.limits();
        let min_buf_bytes = (MAX_BATCH_PAIRS * FFT_TILE * FFT_TILE * 8) as u64; // 16 MiB
        if adapter_limits.max_compute_workgroup_size_x < 256
            || adapter_limits.max_compute_invocations_per_workgroup < 256
            || adapter_limits.max_compute_workgroups_per_dimension < 256
            || adapter_limits.max_compute_workgroup_storage_size < 2048
            || adapter_limits.max_storage_buffers_per_shader_stage < 6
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
            required_limits.max_storage_buffers_per_shader_stage.max(6);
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
            required_limits.max_compute_workgroup_storage_size.max(2048);

        let (device, queue) = smol::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("kindle-thing-compute"),
            required_features: wgpu::Features::empty(),
            required_limits,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        }))
        .ok()?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("rainbow-fft-wgsl"),
            source: wgpu::ShaderSource::Wgsl(RAINBOW_FFT_WGSL.into()),
        });

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rainbow-fft-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rainbow-fft-layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });

        let make_pipeline = |entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&pipeline_layout),
                module: &shader,
                entry_point: Some(entry),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            })
        };

        let pass1 = make_pipeline("pass1_row_fft");
        let pass2 = make_pipeline("pass2_col_fft_mask_ifft");
        let pass3 = make_pipeline("pass3_row_ifft_pack");

        let mask = build_rainbow_mask_bytes();
        let mask_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rainbow-mask"),
            size: (mask.len() * std::mem::size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&mask_buf, 0, bytemuck::cast_slice(&mask));

        let mut slots = Vec::with_capacity(MAX_GPU_SLOTS);
        for _ in 0..MAX_GPU_SLOTS {
            slots.push(Mutex::new(Self::create_slot(&device, &bgl, &mask_buf)));
        }

        Some(Self {
            device,
            queue,
            bgl,
            mask_buf,
            pass1,
            pass2,
            pass3,
            max_src_bytes,
            slots,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn create_bind_group(
        device: &wgpu::Device,
        bgl: &wgpu::BindGroupLayout,
        params_buf: &wgpu::Buffer,
        pairs_buf: &wgpu::Buffer,
        src_buf: &wgpu::Buffer,
        mask_buf: &wgpu::Buffer,
        buf_a: &wgpu::Buffer,
        buf_b: &wgpu::Buffer,
        out_buf: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("rainbow-fft-bg"),
            layout: bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: pairs_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: src_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: mask_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: buf_a.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: buf_b.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: out_buf.as_entire_binding(),
                },
            ],
        })
    }

    fn create_slot(
        device: &wgpu::Device,
        bgl: &wgpu::BindGroupLayout,
        mask_buf: &wgpu::Buffer,
    ) -> GpuSlot {
        let params_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fft-params"),
            size: std::mem::size_of::<FftParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let pairs_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fft-pairs"),
            size: (MAX_BATCH_PAIRS * std::mem::size_of::<TilePair>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let initial_src_cap = 8 * 1024 * 1024; // 8 MiB covers up to ~2800x2800 without realloc
        let src_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fft-src"),
            size: initial_src_cap as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let complex_tile_bytes = (MAX_BATCH_PAIRS * FFT_TILE * FFT_TILE * 8) as u64; // 16 MiB
        let buf_a = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fft-buf-a"),
            size: complex_tile_bytes,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let buf_b = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fft-buf-b"),
            size: complex_tile_bytes,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let out_bytes = (MAX_BATCH_PAIRS * 2 * TILE_OUT_U32S * 4) as u64; // 2.25 MiB
        let out_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fft-out"),
            size: out_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let staging_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fft-staging"),
            size: out_bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = Self::create_bind_group(
            device,
            bgl,
            &params_buf,
            &pairs_buf,
            &src_buf,
            mask_buf,
            &buf_a,
            &buf_b,
            &out_buf,
        );
        GpuSlot {
            params_buf,
            pairs_buf,
            src_buf,
            src_cap_bytes: initial_src_cap,
            buf_a,
            buf_b,
            out_buf,
            staging_buf,
            bind_group,
            upload_scratch: Vec::new(),
        }
    }

    fn run_luma_in_slot(
        &self,
        slot: &mut GpuSlot,
        src: &[u8],
        dst: &mut [u8],
        width: usize,
        height: usize,
        active_tiles: &[(usize, usize)],
    ) -> bool {
        let padded_len = (src.len() + 3) & !3;
        if padded_len == 0 || padded_len > self.max_src_bytes {
            return false;
        }
        if padded_len > slot.src_cap_bytes {
            let new_cap = padded_len.next_power_of_two().min(self.max_src_bytes);
            slot.src_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("fft-src"),
                size: new_cap as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            slot.src_cap_bytes = new_cap;
            slot.bind_group = Self::create_bind_group(
                &self.device,
                &self.bgl,
                &slot.params_buf,
                &slot.pairs_buf,
                &slot.src_buf,
                &self.mask_buf,
                &slot.buf_a,
                &slot.buf_b,
                &slot.out_buf,
            );
        }

        if src.len() == padded_len {
            self.queue.write_buffer(&slot.src_buf, 0, src);
        } else {
            slot.upload_scratch.clear();
            slot.upload_scratch.extend_from_slice(src);
            slot.upload_scratch.resize(padded_len, 0);
            self.queue
                .write_buffer(&slot.src_buf, 0, &slot.upload_scratch);
        }

        let mut pair_buf = [TilePair::zeroed(); MAX_BATCH_PAIRS];
        let tile_out_bytes = TILE_OUT_U32S * 4; // 36,864 bytes

        for chunk in active_tiles.chunks(MAX_BATCH_PAIRS * 2) {
            let num_pairs = chunk.len().div_ceil(2);
            for (pi, pair_slice) in chunk.chunks(2).enumerate() {
                let (xa, ya) = pair_slice[0];
                let (xb, yb) = if pair_slice.len() == 2 {
                    (pair_slice[1].0 as u32, pair_slice[1].1 as u32)
                } else {
                    (u32::MAX, 0)
                };
                pair_buf[pi] = TilePair {
                    xa: xa as u32,
                    ya: ya as u32,
                    xb,
                    yb,
                };
            }

            let params = FftParams {
                width: width as u32,
                height: height as u32,
                num_pairs: num_pairs as u32,
                _pad: 0,
            };
            self.queue
                .write_buffer(&slot.params_buf, 0, bytemuck::bytes_of(&params));
            self.queue.write_buffer(
                &slot.pairs_buf,
                0,
                bytemuck::cast_slice(&pair_buf[..num_pairs]),
            );

            let copy_bytes = (chunk.len() * tile_out_bytes) as u64;
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("rainbow-fft-enc"),
                });
            {
                let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("rainbow-fft-pass"),
                    timestamp_writes: None,
                });
                cpass.set_bind_group(0, &slot.bind_group, &[]);
                cpass.set_pipeline(&self.pass1);
                cpass.dispatch_workgroups(FFT_TILE as u32, num_pairs as u32, 1);
                cpass.set_pipeline(&self.pass2);
                cpass.dispatch_workgroups(FFT_TILE as u32, num_pairs as u32, 1);
                cpass.set_pipeline(&self.pass3);
                cpass.dispatch_workgroups(FFT_TILE as u32, num_pairs as u32, 1);
            }
            encoder.copy_buffer_to_buffer(&slot.out_buf, 0, &slot.staging_buf, 0, copy_bytes);
            let submission = self.queue.submit(Some(encoder.finish()));

            let slice = slot.staging_buf.slice(..copy_bytes);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |res| {
                let _ = tx.send(res);
            });
            if self
                .device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(submission),
                    timeout: Some(std::time::Duration::from_secs(30)),
                })
                .is_err()
            {
                slot.staging_buf.unmap();
                return false;
            }
            if !matches!(rx.recv(), Ok(Ok(()))) {
                return false;
            }

            {
                let mapped = slice.get_mapped_range();
                for (ti, &(x0, y0)) in chunk.iter().enumerate() {
                    let bw = (width - x0).min(FFT_STRIDE);
                    let bh = (height - y0).min(FFT_STRIDE);
                    let tile_slice = &mapped[ti * tile_out_bytes..(ti + 1) * tile_out_bytes];
                    for dy in 0..bh {
                        let src_row = &tile_slice[dy * FFT_STRIDE..dy * FFT_STRIDE + bw];
                        let dst_off = (y0 + dy) * width + x0;
                        dst[dst_off..dst_off + bw].copy_from_slice(src_row);
                    }
                }
            }
            slot.staging_buf.unmap();
        }
        true
    }
}

/// Attempt to run the Kaleido 3 / Colorsoft 2D FFT rainbow-eraser filter on the GPU using
/// cross-platform `wgpu` compute shaders.
///
/// Uses non-blocking `try_lock()` across the GPU slot pool so multi-core CPU workers never stall
/// waiting on the GPU; returns `true` if the GPU processed all `active_tiles`, or `false` if the
/// caller should run the SIMD CPU fallback.
pub(crate) fn try_erase_rainbow_luma_gpu(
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
        if let Ok(mut slot) = slot_mutex.try_lock() {
            return gpu.run_luma_in_slot(&mut slot, src, dst, width, height, active_tiles);
        }
    }
    false
}

/// Returns `true` if a hardware `wgpu` compute adapter is available on this machine.
#[cfg(test)]
pub(crate) fn is_gpu_compute_available() -> bool {
    GpuCompute::get().is_some()
}
