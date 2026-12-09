//! Additional WGSL pipelines and single-submission dispatches sharing [`MegaGpuSlot`] with zero
//! extra VRAM allocation:
//! - Adaptive 2D-FFT Periodic Screentone Peak Notching + Half-Res Clarity + Fused Luma Polish
//!   (Despeckle + Semantic Ink/Text Weight + Carta Reflectance Curve + Screentone-Safe Sharpen
//!    + Pre-Compression Dead-Zone Conditioning)
//! - Fast pure-WGSL 8×8 JPEG deblocking & Sobel gradient-guided stroke tightening for upscaling

use super::{
    GPU_ENHANCE_MIN_PIXELS, GpuCompute, MAX_GPU_SRC_BYTES,
    enhance_shader::ENHANCE_WG_SIZE,
    fft_screentone_shader::FFT_SCREENTONE_WGSL,
    kaleido_opt_shader::build_luma_clarity_uniforms,
    luma_polish_shader::{
        LUMA_POLISH_FLAG_CARTA_CURVE, LUMA_POLISH_FLAG_DEADZONE, LUMA_POLISH_FLAG_DESPECKLE,
        LUMA_POLISH_WGSL,
    },
    mega_dispatch::{dispatch_1d_4px, record_half_clarity_blur},
    mega_shader::GpuMegaUniforms,
    mega_slot::MegaGpuSlot,
    palette_shader::PALETTE_MAP_WGSL,
    screentone_shader::SCREENTONE_WGSL,
    shader::{
        FFT_HALO, FFT_STRIDE, FFT_TILE, FftParams, MAX_BATCH_PAIRS, TilePair, fill_tile_pairs,
    },
    upscale_shader::UPSCALE_WGSL,
};
use crate::filters::LumaPolishParams;
use bytemuck::Zeroable as _;

pub(super) struct ExtraPipelines {
    pub(super) fft_pass2a_store: wgpu::ComputePipeline,
    pub(super) fft_pass2b_screentone: wgpu::ComputePipeline,
    pub(super) fft_pass2b_screentone_rainbow: wgpu::ComputePipeline,
    pub(super) luma_polish: wgpu::ComputePipeline,
    pub(super) deblock_8x8_rgb: wgpu::ComputePipeline,
    pub(super) deblock_8x8_gray: wgpu::ComputePipeline,
    pub(super) edi_tighten_rgb: wgpu::ComputePipeline,
    pub(super) edi_tighten_gray: wgpu::ComputePipeline,
    pub(super) palette_map_rgb: wgpu::ComputePipeline,
    pub(super) screentone_detect: wgpu::ComputePipeline,
    pub(super) screentone_smooth: wgpu::ComputePipeline,
    pub(super) screentone_apply_gray: wgpu::ComputePipeline,
    pub(super) screentone_apply_rgb: wgpu::ComputePipeline,
}

fn compile_extra(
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

pub(super) fn compile_extra_pipelines(
    device: &wgpu::Device,
    fft_pl: &wgpu::PipelineLayout,
    mega_pl: &wgpu::PipelineLayout,
    cache: Option<&wgpu::PipelineCache>,
) -> Option<ExtraPipelines> {
    let mk_mod = |label, src: &'static str| {
        device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(label),
            source: wgpu::ShaderSource::Wgsl(src.into()),
        })
    };
    let tone_mod = mk_mod("fft-screentone-wgsl", FFT_SCREENTONE_WGSL);
    let polish_mod = mk_mod("luma-polish-wgsl", LUMA_POLISH_WGSL);
    let up_mod = mk_mod("upscale-wgsl", UPSCALE_WGSL);
    let pal_mod = mk_mod("palette-map-wgsl", PALETTE_MAP_WGSL);
    let st_mod = mk_mod("screentone-wgsl", SCREENTONE_WGSL);

    std::thread::scope(|s| {
        let t1 =
            s.spawn(|| compile_extra(device, fft_pl, &tone_mod, "pass2a_col_fft_store", cache));
        let t2 = s.spawn(|| {
            compile_extra(
                device,
                fft_pl,
                &tone_mod,
                "pass2b_screentone_notch_ifft",
                cache,
            )
        });
        let t3 = s.spawn(|| {
            compile_extra(
                device,
                fft_pl,
                &tone_mod,
                "pass2b_screentone_rainbow_ifft",
                cache,
            )
        });
        let p1 = s.spawn(|| compile_extra(device, mega_pl, &polish_mod, "pass_luma_polish", cache));
        let u1 = s.spawn(|| compile_extra(device, mega_pl, &up_mod, "pass_deblock_8x8_rgb", cache));
        let u2 =
            s.spawn(|| compile_extra(device, mega_pl, &up_mod, "pass_deblock_8x8_gray", cache));
        let u3 = s.spawn(|| compile_extra(device, mega_pl, &up_mod, "pass_edi_tighten_rgb", cache));
        let u4 =
            s.spawn(|| compile_extra(device, mega_pl, &up_mod, "pass_edi_tighten_gray", cache));
        let s1 = s.spawn(|| {
            compile_extra(
                device,
                mega_pl,
                &st_mod,
                "pass_screentone_detect_8x8",
                cache,
            )
        });
        let s2 = s.spawn(|| {
            compile_extra(
                device,
                mega_pl,
                &st_mod,
                "pass_screentone_smooth_3x3",
                cache,
            )
        });
        let s3 = s.spawn(|| {
            compile_extra(
                device,
                mega_pl,
                &st_mod,
                "pass_screentone_apply_gray",
                cache,
            )
        });
        let s4 =
            s.spawn(|| compile_extra(device, mega_pl, &st_mod, "pass_screentone_apply_rgb", cache));
        let pm = compile_extra(device, mega_pl, &pal_mod, "pass_palette_map_rgb", cache);

        Some(ExtraPipelines {
            fft_pass2a_store: t1.join().ok()?,
            fft_pass2b_screentone: t2.join().ok()?,
            fft_pass2b_screentone_rainbow: t3.join().ok()?,
            luma_polish: p1.join().ok()?,
            deblock_8x8_rgb: u1.join().ok()?,
            deblock_8x8_gray: u2.join().ok()?,
            edi_tighten_rgb: u3.join().ok()?,
            edi_tighten_gray: u4.join().ok()?,
            palette_map_rgb: pm,
            screentone_detect: s1.join().ok()?,
            screentone_smooth: s2.join().ok()?,
            screentone_apply_gray: s3.join().ok()?,
            screentone_apply_rgb: s4.join().ok()?,
        })
    })
}

fn polish_uniforms(
    w: u32,
    h: u32,
    px_count: usize,
    num_tiles: usize,
    polish: LumaPolishParams,
) -> GpuMegaUniforms {
    let flags = (u32::from(polish.despeckle) * LUMA_POLISH_FLAG_DESPECKLE)
        | (u32::from(polish.carta_curve) * LUMA_POLISH_FLAG_CARTA_CURVE)
        | (u32::from(polish.deadzone_snap) * LUMA_POLISH_FLAG_DEADZONE);
    let sharp_q = if polish.sharpen_amount.is_finite() && polish.sharpen_amount > 0.001 {
        (polish.sharpen_amount.clamp(0.0, 64.0) * 4096.0).round() as i32
    } else {
        0
    };
    let ink_q = (polish.ink_weight.strength() * 4096.0).round() as u32;
    GpuMegaUniforms {
        width: w,
        height: h,
        pixel_count: px_count as u32,
        num_tiles: num_tiles as u32,
        amount_q12: sharp_q,
        polish_flags: flags,
        ink_strength_q12: ink_q,
        _pad2: 0,
    }
}

impl GpuCompute {
    #[allow(clippy::too_many_arguments)]
    fn record_fft_chunk_mode(
        &self,
        cp: &mut wgpu::ComputePass<'_>,
        slot: &MegaGpuSlot,
        num_pairs: usize,
        num_tiles: usize,
        apply_rainbow: bool,
        adaptive_screentone: bool,
    ) {
        cp.set_bind_group(0, &slot.fft_bg, &[]);
        cp.set_pipeline(&self.pass1);
        cp.dispatch_workgroups(FFT_TILE as u32, num_pairs as u32, 1);
        if adaptive_screentone {
            cp.set_pipeline(&self.extra.fft_pass2a_store);
            cp.dispatch_workgroups(FFT_TILE as u32, num_pairs as u32, 1);
            cp.set_pipeline(if apply_rainbow {
                &self.extra.fft_pass2b_screentone_rainbow
            } else {
                &self.extra.fft_pass2b_screentone
            });
            cp.dispatch_workgroups(FFT_TILE as u32, num_pairs as u32, 1);
        } else {
            cp.set_pipeline(&self.pass2);
            cp.dispatch_workgroups(FFT_TILE as u32, num_pairs as u32, 1);
        }
        cp.set_pipeline(&self.pass3);
        cp.dispatch_workgroups(FFT_STRIDE as u32, num_pairs as u32, 1);
        cp.set_bind_group(0, &slot.mega_in_to_work, &[]);
        cp.set_pipeline(&self.mega_scatter_tiles);
        cp.dispatch_workgroups(FFT_STRIDE as u32, num_tiles as u32, 1);
    }

    #[allow(clippy::too_many_arguments)]
    fn write_fft_polish_uniforms(
        &self,
        slot: &MegaGpuSlot,
        w: u32,
        h: u32,
        px_count: usize,
        polish: LumaPolishParams,
        pairs: &[TilePair],
        num_tiles: usize,
    ) {
        let fp = FftParams {
            width: w,
            height: h,
            num_pairs: pairs.len() as u32,
            _pad: 0,
        };
        let mp = polish_uniforms(w, h, px_count, num_tiles, polish);
        self.queue
            .write_buffer(&slot.fft_params_buf, 0, bytemuck::bytes_of(&fp));
        self.queue
            .write_buffer(&slot.pairs_buf, 0, bytemuck::cast_slice(pairs));
        self.queue
            .write_buffer(&slot.mega_params_buf, 0, bytemuck::bytes_of(&mp));
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_luma_fft_chunks(
        &self,
        slot: &MegaGpuSlot,
        w: u32,
        h: u32,
        px_count: usize,
        apply_rainbow: bool,
        adaptive_screentone: bool,
        polish: LumaPolishParams,
    ) -> (usize, usize, bool) {
        let cols = (w as usize).div_ceil(FFT_STRIDE);
        let rows = (h as usize).div_ceil(FFT_STRIDE);
        let mut tiles = Vec::with_capacity(cols * rows);
        for ty in 0..rows {
            for tx in 0..cols {
                tiles.push((tx * FFT_STRIDE, ty * FFT_STRIDE));
            }
        }
        let mut pair_buf = [TilePair::zeroed(); MAX_BATCH_PAIRS];
        let chunks: Vec<&[(usize, usize)]> = tiles.chunks(MAX_BATCH_PAIRS * 2).collect();
        let multi_chunk = chunks.len() > 1;
        if multi_chunk {
            let init_mp = polish_uniforms(w, h, px_count, 0, polish);
            self.queue
                .write_buffer(&slot.mega_params_buf, 0, bytemuck::bytes_of(&init_mp));
            let mut enc = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mega-luma-init"),
                });
            {
                let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
                cp.set_bind_group(0, &slot.mega_in_to_work, &[]);
                cp.set_pipeline(&self.mega_luma_init);
                dispatch_1d_4px(&mut cp, px_count);
            }
            self.queue.submit(Some(enc.finish()));
            for chunk in &chunks[..chunks.len() - 1] {
                let np = fill_tile_pairs(chunk, &mut pair_buf);
                self.write_fft_polish_uniforms(
                    slot,
                    w,
                    h,
                    px_count,
                    polish,
                    &pair_buf[..np],
                    chunk.len(),
                );
                let mut enc = self
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("mega-luma-fft"),
                    });
                {
                    let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
                    self.record_fft_chunk_mode(
                        &mut cp,
                        slot,
                        np,
                        chunk.len(),
                        apply_rainbow,
                        adaptive_screentone,
                    );
                }
                self.queue.submit(Some(enc.finish()));
            }
        }
        let last = chunks.last().copied().unwrap_or(&[]);
        let last_np = fill_tile_pairs(last, &mut pair_buf);
        self.write_fft_polish_uniforms(
            slot,
            w,
            h,
            px_count,
            polish,
            &pair_buf[..last_np],
            last.len(),
        );
        (last_np, last.len(), !multi_chunk)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_postprocess_luma_full_in_slot(
        &self,
        slot: &mut MegaGpuSlot,
        luma: &mut [u8],
        w: u32,
        h: u32,
        apply_rainbow: bool,
        adaptive_screentone: bool,
        clarity_strength: f32,
        polish: LumaPolishParams,
    ) -> bool {
        let Some(px_count) = (w as usize).checked_mul(h as usize) else {
            return false;
        };
        if px_count == 0 || luma.len() != px_count {
            return false;
        }
        let do_fft = (apply_rainbow || adaptive_screentone)
            && (w as usize) >= FFT_HALO
            && (h as usize) >= FFT_HALO;
        let do_clarity = clarity_strength > 0.001 && w >= 32 && h >= 32;
        let do_polish = !polish.is_noop() && w >= 3 && h >= 3;
        let pass_count = u8::from(do_fft) + u8::from(do_clarity) + u8::from(do_polish);
        if pass_count == 0 {
            return true;
        }

        let packed_needed = px_count.div_ceil(4) * 4;
        let luma_needed = if do_fft || do_clarity {
            px_count.div_ceil(4) * 16
        } else {
            16
        };
        if !self.ensure_mega_capacity(slot, packed_needed, luma_needed) {
            return false;
        }
        let (hw, hh) = (w.div_ceil(2), h.div_ceil(2));
        if do_clarity && (hh > 65535 || hw.div_ceil(ENHANCE_WG_SIZE) > 65535) {
            return false;
        }
        if !self.upload_slot_in(slot, luma) {
            return false;
        }

        let fft_tail = if do_fft {
            Some(self.prepare_luma_fft_chunks(
                slot,
                w,
                h,
                px_count,
                apply_rainbow,
                adaptive_screentone,
                polish,
            ))
        } else {
            if do_polish {
                let mp = polish_uniforms(w, h, px_count, 0, polish);
                self.queue
                    .write_buffer(&slot.mega_params_buf, 0, bytemuck::bytes_of(&mp));
            }
            None
        };
        if do_clarity {
            let eu = build_luma_clarity_uniforms(w, h, px_count, clarity_strength);
            self.queue
                .write_buffer(&slot.enh_params_buf, 0, bytemuck::bytes_of(&eu));
        }

        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("mega-luma-full"),
            });
        {
            let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            if let Some((last_np, last_nt, need_init)) = fft_tail {
                if need_init {
                    cp.set_bind_group(0, &slot.mega_in_to_work, &[]);
                    cp.set_pipeline(&self.mega_luma_init);
                    dispatch_1d_4px(&mut cp, px_count);
                }
                self.record_fft_chunk_mode(
                    &mut cp,
                    slot,
                    last_np,
                    last_nt,
                    apply_rainbow,
                    adaptive_screentone,
                );
                // 1 pass -> out; 2 passes -> work; 3 passes -> out (clarity reads out -> work, polish reads work -> out)
                let bg = if pass_count == 2 {
                    &slot.mega_in_to_work
                } else {
                    &slot.mega_in_to_out
                };
                cp.set_bind_group(0, bg, &[]);
                cp.set_pipeline(&self.mega_pack_luma_filt);
                dispatch_1d_4px(&mut cp, px_count);
            }
            if do_clarity {
                let bg = match (do_fft, do_polish) {
                    (false, false) => &slot.enh_in_to_out,
                    (false, true) => &slot.enh_in_to_work,
                    (true, false) => &slot.enh_work_to_out,
                    (true, true) => &slot.enh_out_to_work,
                };
                cp.set_bind_group(0, bg, &[]);
                record_half_clarity_blur(self, &mut cp, false, w, h);
                cp.set_pipeline(&self.enhance_luma_final);
                dispatch_1d_4px(&mut cp, px_count);
            }
            if do_polish {
                let bg = if pass_count == 1 {
                    &slot.mega_in_to_out
                } else {
                    &slot.mega_work_to_out
                };
                cp.set_bind_group(0, bg, &[]);
                cp.set_pipeline(&self.extra.luma_polish);
                dispatch_1d_4px(&mut cp, px_count);
            }
        }
        self.submit_and_readback(slot, enc, luma)
    }
}

/// Fused single-submission GPU B&W comic/manga post-processing:
/// Adaptive 2D-FFT Periodic Screentone Peak Notching (and/or Colorsoft Rainbow FFT)
/// + Half-Res Clarity + Fused Luma Polish (Despeckle + Semantic Ink/Text Weight + Carta Curve
/// + Screentone-Safe Sharpen + Dead-Zone Conditioning).
pub fn try_postprocess_luma_full_gpu(
    luma: &mut [u8],
    w: u32,
    h: u32,
    apply_rainbow: bool,
    adaptive_screentone: bool,
    clarity_strength: f32,
    polish: LumaPolishParams,
) -> bool {
    let do_fft = apply_rainbow || adaptive_screentone;
    let do_clarity = clarity_strength > 0.001 && w >= 32 && h >= 32;
    let do_polish = !polish.is_noop() && w >= 3 && h >= 3;
    if !do_fft && !do_clarity && !do_polish {
        return true;
    }
    let Some(pixels) = (w as usize).checked_mul(h as usize) else {
        return false;
    };
    if pixels < GPU_ENHANCE_MIN_PIXELS
        || luma.len() != pixels
        || pixels.saturating_mul(4) > MAX_GPU_SRC_BYTES
        || (do_fft && ((w as usize) < FFT_HALO || (h as usize) < FFT_HALO))
    {
        return false;
    }
    let Some(gpu) = GpuCompute::get() else {
        return false;
    };
    let Some(mut slot) = gpu.mega_slots.acquire(|| gpu.create_mega_slot()) else {
        return false;
    };
    gpu.run_postprocess_luma_full_in_slot(
        &mut slot,
        luma,
        w,
        h,
        apply_rainbow,
        adaptive_screentone,
        clarity_strength,
        polish,
    )
}
