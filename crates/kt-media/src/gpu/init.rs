//! GPU adapter selection, parallel WGSL shader compilation, disk pipeline caching,
//! and static lookup table uploads (EOTF + 8192-entry OETF + Radix-4 FFT tables).

use super::{
    GpuCompute, GpuSlotPool, MAX_GPU_SLOTS,
    adapter::{SelectedComputeDevice, select_compute_device},
    cache::{
        load_pipeline_cache_bytes, pipeline_cache_dir, pipeline_cache_filename,
        save_pipeline_cache_bytes, shader_source_digest,
    },
    enhance_shader::ENHANCE_WGSL,
    kaleido_opt_shader::KALEIDO_OPT_WGSL,
    mega_extra::compile_extra_pipelines,
    mega_shader::MEGA_WGSL,
    resize_shader::RESIZE_WGSL,
    shader::{
        GpuRadix4Twiddle, RAINBOW_FFT_WGSL, build_radix4_twiddle_bytes, build_rainbow_mask_bytes,
    },
};
use crate::filters::icc::{linear_to_srgb_lut, srgb_u8_to_linear_lut};

fn bgl_entry(binding: u32, ty: wgpu::BindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty,
        count: None,
    }
}

fn ro_buf(binding: u32) -> wgpu::BindGroupLayoutEntry {
    bgl_entry(
        binding,
        wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
    )
}

fn rw_buf(binding: u32) -> wgpu::BindGroupLayoutEntry {
    bgl_entry(
        binding,
        wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: false },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
    )
}

fn uni_buf(binding: u32) -> wgpu::BindGroupLayoutEntry {
    bgl_entry(
        binding,
        wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
    )
}

fn compile_pipe(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    entry: &str,
    cache: Option<&wgpu::PipelineCache>,
) -> wgpu::ComputePipeline {
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(entry),
        layout: Some(layout),
        module,
        entry_point: Some(entry),
        compilation_options: wgpu::PipelineCompilationOptions::default(),
        cache,
    })
}

/// Build the packed 9 KiB GPU sRGB lookup buffer:
/// - `words[0..256]`: exact IEEE-754 `f32` EOTF bits (`sRGB u8 -> linear f32`)
/// - `words[256..2304]`: exact 8192-entry `u8` OETF table (`linear f32 -> sRGB u8`), zero `pow()`!
fn build_combined_srgb_lut_words() -> Vec<u32> {
    let eotf = srgb_u8_to_linear_lut();
    let oetf = linear_to_srgb_lut();
    let mut words = Vec::with_capacity(256 + 2048);
    for &v in eotf {
        words.push(v.to_bits());
    }
    for chunk in oetf.chunks_exact(4) {
        words.push(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    words
}

impl GpuCompute {
    pub(super) fn try_init() -> Option<Self> {
        if std::env::var_os("KINDLE_THING_DISABLE_GPU").is_some() {
            return None;
        }
        let SelectedComputeDevice {
            adapter_info,
            device,
            queue,
            max_src_bytes,
            supports_cache,
            unified_memory,
        } = select_compute_device()?;

        let digest = shader_source_digest();
        let disk_target = supports_cache
            .then(|| {
                let key = wgpu::util::pipeline_cache_key(&adapter_info)?;
                let dir = pipeline_cache_dir()?;
                let path = dir.join(pipeline_cache_filename(&key, &digest));
                Some((dir, key, path))
            })
            .flatten();
        let loaded_cache = disk_target
            .as_ref()
            .and_then(|(_, _, p)| load_pipeline_cache_bytes(p, &digest));
        let pipeline_cache = supports_cache.then(|| unsafe {
            device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
                label: Some("kindle-thing-pipeline-cache"),
                data: loaded_cache.as_deref(),
                fallback: true,
            })
        });
        let cache_ref = pipeline_cache.as_ref();

        let mk_mod = |label, src: &'static str| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(src.into()),
            })
        };
        let fft_mod = mk_mod("rainbow-fft-wgsl", RAINBOW_FFT_WGSL);
        let enh_mod = mk_mod("enhance-wgsl", ENHANCE_WGSL);
        let res_mod = mk_mod("resize-wgsl", RESIZE_WGSL);
        let mega_mod = mk_mod("mega-wgsl", MEGA_WGSL);
        let kopt_mod = mk_mod("kaleido-opt-wgsl", KALEIDO_OPT_WGSL);

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rainbow-fft-bgl"),
            entries: &[
                uni_buf(0),
                ro_buf(1),
                ro_buf(2),
                ro_buf(3),
                rw_buf(4),
                rw_buf(5),
                rw_buf(6),
                ro_buf(7),
            ],
        });
        let enhance_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("enhance-bgl"),
            entries: &[
                uni_buf(0),
                ro_buf(1),
                rw_buf(2),
                rw_buf(3),
                rw_buf(4),
                ro_buf(5),
            ],
        });
        let resize_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("resize-bgl"),
            entries: &[uni_buf(0), ro_buf(1), rw_buf(2), rw_buf(3), ro_buf(4)],
        });
        let mega_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mega-bgl"),
            entries: &[
                uni_buf(0),
                ro_buf(1),
                rw_buf(2),
                rw_buf(3),
                rw_buf(4),
                ro_buf(5),
                ro_buf(6),
            ],
        });

        let mk_layout = |label, layout: &wgpu::BindGroupLayout| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(layout)],
                immediate_size: 0,
            })
        };
        let fft_pl = mk_layout("rainbow-fft-pl", &bgl);
        let enh_pl = mk_layout("enhance-pl", &enhance_bgl);
        let res_pl = mk_layout("resize-pl", &resize_bgl);
        let mega_pl = mk_layout("mega-pl", &mega_bgl);

        let (fft_pipes, enh_pipes, res_pipes, mega_pipes, extra_pipes) = std::thread::scope(|s| {
            let f1 =
                s.spawn(|| compile_pipe(&device, &fft_pl, &fft_mod, "pass1_row_fft", cache_ref));
            let f2 = s.spawn(|| {
                compile_pipe(
                    &device,
                    &fft_pl,
                    &fft_mod,
                    "pass2_col_fft_mask_ifft",
                    cache_ref,
                )
            });
            let f3 = s.spawn(|| {
                compile_pipe(&device, &fft_pl, &fft_mod, "pass3_row_ifft_pack", cache_ref)
            });
            let e1 =
                s.spawn(|| compile_pipe(&device, &enh_pl, &enh_mod, "pass1_rgb_hblur", cache_ref));
            let e2 =
                s.spawn(|| compile_pipe(&device, &enh_pl, &enh_mod, "pass1_luma_hblur", cache_ref));
            let e3 = s
                .spawn(|| compile_pipe(&device, &enh_pl, &enh_mod, "pass_vblur_a_to_b", cache_ref));
            let e4 = s
                .spawn(|| compile_pipe(&device, &enh_pl, &enh_mod, "pass_hblur_b_to_a", cache_ref));
            let e5 = s.spawn(|| {
                compile_pipe(&device, &enh_pl, &enh_mod, "pass_fused_enhance", cache_ref)
            });
            let e6 = s
                .spawn(|| compile_pipe(&device, &enh_pl, &enh_mod, "pass_luma_clarity", cache_ref));
            let r1 =
                s.spawn(|| compile_pipe(&device, &res_pl, &res_mod, "resize_h_rgb", cache_ref));
            let r2 = s
                .spawn(|| compile_pipe(&device, &res_pl, &res_mod, "resize_v_rgb_pack", cache_ref));
            let r2d =
                s.spawn(|| compile_pipe(&device, &res_pl, &res_mod, "resize_v_rgb_2d", cache_ref));
            let r3 =
                s.spawn(|| compile_pipe(&device, &res_pl, &res_mod, "resize_h_gray", cache_ref));
            let r4 = s.spawn(|| {
                compile_pipe(&device, &res_pl, &res_mod, "resize_v_gray_pack", cache_ref)
            });
            let r4d =
                s.spawn(|| compile_pipe(&device, &res_pl, &res_mod, "resize_v_gray_2d", cache_ref));
            let m1 = s.spawn(|| {
                compile_pipe(
                    &device,
                    &mega_pl,
                    &mega_mod,
                    "pass_rgb_to_luma_init",
                    cache_ref,
                )
            });
            let m2 = s.spawn(|| {
                compile_pipe(
                    &device,
                    &mega_pl,
                    &mega_mod,
                    "pass_luma_init_filt",
                    cache_ref,
                )
            });
            let m3 = s.spawn(|| {
                compile_pipe(
                    &device,
                    &mega_pl,
                    &mega_mod,
                    "pass_scatter_fft_tiles",
                    cache_ref,
                )
            });
            let m4 = s.spawn(|| {
                compile_pipe(
                    &device,
                    &mega_pl,
                    &mega_mod,
                    "pass_apply_rainbow_rgb",
                    cache_ref,
                )
            });
            let m5 = s.spawn(|| {
                compile_pipe(
                    &device,
                    &mega_pl,
                    &mega_mod,
                    "pass_pack_luma_filt",
                    cache_ref,
                )
            });
            let m6 = s.spawn(|| {
                compile_pipe(&device, &mega_pl, &mega_mod, "pass_unsharp_rgb", cache_ref)
            });
            let m7 = s.spawn(|| {
                compile_pipe(
                    &device,
                    &mega_pl,
                    &kopt_mod,
                    "pass_chroma_denoise_rgb",
                    cache_ref,
                )
            });
            let m8 = s.spawn(|| {
                compile_pipe(
                    &device,
                    &mega_pl,
                    &kopt_mod,
                    "pass_equiluminant_pop_rgb",
                    cache_ref,
                )
            });
            let extra = compile_extra_pipelines(&device, &fft_pl, &mega_pl, cache_ref);
            (
                (f1.join().ok(), f2.join().ok(), f3.join().ok()),
                (
                    e1.join().ok(),
                    e2.join().ok(),
                    e3.join().ok(),
                    e4.join().ok(),
                    e5.join().ok(),
                    e6.join().ok(),
                ),
                (
                    r1.join().ok(),
                    r2.join().ok(),
                    r2d.join().ok(),
                    r3.join().ok(),
                    r4.join().ok(),
                    r4d.join().ok(),
                ),
                (
                    m1.join().ok(),
                    m2.join().ok(),
                    m3.join().ok(),
                    m4.join().ok(),
                    m5.join().ok(),
                    m6.join().ok(),
                    m7.join().ok(),
                    m8.join().ok(),
                ),
                extra,
            )
        });
        let (pass1, pass2, pass3) = (fft_pipes.0?, fft_pipes.1?, fft_pipes.2?);
        let (
            enhance_p1_hblur,
            enhance_p1_luma_hblur,
            enhance_p2_vblur,
            enhance_p3_hblur,
            enhance_final,
            enhance_luma_final,
        ) = (
            enh_pipes.0?,
            enh_pipes.1?,
            enh_pipes.2?,
            enh_pipes.3?,
            enh_pipes.4?,
            enh_pipes.5?,
        );
        let (
            resize_h_rgb,
            resize_v_rgb,
            resize_v_rgb_2d,
            resize_h_gray,
            resize_v_gray,
            resize_v_gray_2d,
        ) = (
            res_pipes.0?,
            res_pipes.1?,
            res_pipes.2?,
            res_pipes.3?,
            res_pipes.4?,
            res_pipes.5?,
        );
        let (
            mega_rgb_to_luma,
            mega_luma_init,
            mega_scatter_tiles,
            mega_apply_rainbow_rgb,
            mega_pack_luma_filt,
            mega_unsharp_rgb,
            mega_chroma_denoise,
            mega_equiluminant_pop,
        ) = (
            mega_pipes.0?,
            mega_pipes.1?,
            mega_pipes.2?,
            mega_pipes.3?,
            mega_pipes.4?,
            mega_pipes.5?,
            mega_pipes.6?,
            mega_pipes.7?,
        );
        let extra = extra_pipes?;

        if let (Some(cache), Some((dir, key, path))) =
            (pipeline_cache.as_ref(), disk_target.as_ref())
            && let Some(new_data) = cache.get_data()
            && loaded_cache.as_deref() != Some(new_data.as_slice())
        {
            save_pipeline_cache_bytes(dir, key, path, &digest, &new_data);
        }

        let mk_static = |label, bytes: &[u8]| {
            let buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: bytes.len() as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&buf, 0, bytes);
            buf
        };
        let mask = build_rainbow_mask_bytes();
        let mask_buf = mk_static("rainbow-mask", bytemuck::cast_slice(&mask));
        let twiddles: Vec<GpuRadix4Twiddle> = build_radix4_twiddle_bytes();
        let twiddle_buf = mk_static("rainbow-twiddles", bytemuck::cast_slice(&twiddles));
        let srgb_words = build_combined_srgb_lut_words();
        let srgb_lut_buf = mk_static("srgb-eotf-oetf-lut", bytemuck::cast_slice(&srgb_words));

        let slots = GpuSlotPool::new(MAX_GPU_SLOTS);
        let resize_slots = GpuSlotPool::new(MAX_GPU_SLOTS);
        let mega_slots = GpuSlotPool::new(MAX_GPU_SLOTS);

        Some(Self {
            device,
            queue,
            bgl,
            mask_buf,
            twiddle_buf,
            srgb_lut_buf,
            pass1,
            pass2,
            pass3,
            enhance_bgl,
            enhance_p1_hblur,
            enhance_p1_luma_hblur,
            enhance_p2_vblur,
            enhance_p3_hblur,
            enhance_final,
            enhance_luma_final,
            resize_bgl,
            resize_h_rgb,
            resize_v_rgb,
            resize_v_rgb_2d,
            resize_h_gray,
            resize_v_gray,
            resize_v_gray_2d,
            mega_bgl,
            mega_rgb_to_luma,
            mega_luma_init,
            mega_scatter_tiles,
            mega_apply_rainbow_rgb,
            mega_pack_luma_filt,
            mega_unsharp_rgb,
            mega_chroma_denoise,
            mega_equiluminant_pop,
            extra,
            max_src_bytes,
            unified_memory,
            slots,
            resize_slots,
            mega_slots,
        })
    }
}
