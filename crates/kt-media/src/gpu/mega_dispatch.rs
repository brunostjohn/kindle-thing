//! Single-submission command encoding and dispatch for [`MegaGpuSlot`] (fused RGB and grayscale
//! post-processing: Rainbow 2D Radix-4 FFT + Half-Res Clarity + Oklab + WB + Gamma + Unsharp).

use super::{
    GpuCompute,
    enhance_shader::{ENHANCE_WG_SIZE, GpuEnhanceUniforms, VBLUR_TILE_X, VBLUR_TILE_Y},
    mega_shader::GpuMegaUniforms,
    mega_slot::MegaGpuSlot,
    shader::{FFT_STRIDE, FFT_TILE, FftParams, MAX_BATCH_PAIRS, TilePair},
};
use crate::filters::{clarity::RgbEnhanceParams, oklab::KaleidoColorParams};
use bytemuck::Zeroable as _;
use image::RgbImage;
use kt_core::settings::PreviewSoftProof;

const CLARITY_HALF_RADIUS: u32 = 6;

pub(super) fn dispatch_1d_4px(cpass: &mut wgpu::ComputePass<'_>, pixel_count: usize) {
    let groups = pixel_count.div_ceil(4);
    let total_wg = (groups as u32).div_ceil(ENHANCE_WG_SIZE);
    let wg_x = total_wg.clamp(1, 65535);
    let wg_y = total_wg.div_ceil(wg_x).max(1);
    cpass.dispatch_workgroups(wg_x, wg_y, 1);
}

fn build_enhance_uniforms(
    w: u32,
    h: u32,
    px_count: usize,
    enhance: RgbEnhanceParams,
) -> GpuEnhanceUniforms {
    let kaleido = KaleidoColorParams::for_profile(enhance.color_profile);
    let gamma_exp = enhance.gamma_exponent();
    let has_clarity = enhance.needs_clarity_blur();
    let has_kaleido = kaleido.is_some();
    let has_gamma = (gamma_exp - 1.0).abs() > 1e-4;
    let has_paper = enhance.paper_cast.strength > 0.001
        && (enhance.paper_cast.paper_a.abs() > 1e-4 || enhance.paper_cast.paper_b.abs() > 1e-4);
    let flags = u32::from(has_clarity)
        | (u32::from(has_kaleido) << 1)
        | (u32::from(has_gamma) << 2)
        | (u32::from(has_paper) << 3);
    let kp = kaleido.unwrap_or(KaleidoColorParams {
        vibrance_boost: 0.0,
        shadow_lift: 0.0,
        midtone_contrast: 0.0,
    });
    GpuEnhanceUniforms {
        width: w,
        height: h,
        pixel_count: px_count as u32,
        blur_radius: CLARITY_HALF_RADIUS,
        vibrance_boost: kp.vibrance_boost,
        shadow_lift: kp.shadow_lift,
        midtone_contrast: kp.midtone_contrast,
        clarity_strength: enhance.clarity_strength,
        gamma_exp,
        paper_a: enhance.paper_cast.paper_a,
        paper_b: enhance.paper_cast.paper_b,
        paper_strength: enhance.paper_cast.strength,
        soft_proof_mode: match enhance.soft_proof {
            PreviewSoftProof::Off => 0,
            PreviewSoftProof::Kaleido3 => 1,
            PreviewSoftProof::Carta16 => 2,
        },
        flags,
        sharpen_amount: 0.0,
        _pad1: 0,
    }
}

pub(super) fn build_luma_clarity_uniforms(
    w: u32,
    h: u32,
    px_count: usize,
    strength: f32,
) -> GpuEnhanceUniforms {
    GpuEnhanceUniforms {
        width: w,
        height: h,
        pixel_count: px_count as u32,
        blur_radius: CLARITY_HALF_RADIUS,
        vibrance_boost: 0.0,
        shadow_lift: 0.0,
        midtone_contrast: 0.0,
        clarity_strength: strength,
        gamma_exp: 1.0,
        paper_a: 0.0,
        paper_b: 0.0,
        paper_strength: 0.0,
        soft_proof_mode: 0,
        flags: 1,
        sharpen_amount: 0.0,
        _pad1: 0,
    }
}

fn mega_uniforms(
    w: u32,
    h: u32,
    px_count: usize,
    num_tiles: usize,
    amount_q12: i32,
) -> GpuMegaUniforms {
    GpuMegaUniforms {
        width: w,
        height: h,
        pixel_count: px_count as u32,
        num_tiles: num_tiles as u32,
        amount_q12,
        polish_flags: 0,
        ink_strength_q12: 0,
        _pad2: 0,
    }
}

pub(super) fn fill_tile_pairs(
    chunk: &[(usize, usize)],
    pair_buf: &mut [TilePair; MAX_BATCH_PAIRS],
) -> usize {
    let num_pairs = chunk.len().div_ceil(2);
    for (pi, ps) in chunk.chunks(2).enumerate() {
        let (xa, ya) = ps[0];
        let (xb, yb) = if ps.len() == 2 {
            (ps[1].0 as u32, ps[1].1 as u32)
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
    num_pairs
}

pub(super) fn record_half_clarity_blur(
    gpu: &GpuCompute,
    cp: &mut wgpu::ComputePass<'_>,
    is_rgb: bool,
    w: u32,
    h: u32,
) {
    let hw = w.div_ceil(2);
    let hh = h.div_ceil(2);
    let h_wg_x = hw.div_ceil(ENHANCE_WG_SIZE);
    let v_wg_x = hw.div_ceil(VBLUR_TILE_X);
    let v_wg_y = hh.div_ceil(VBLUR_TILE_Y);
    cp.set_pipeline(if is_rgb {
        &gpu.enhance_p1_hblur
    } else {
        &gpu.enhance_p1_luma_hblur
    });
    cp.dispatch_workgroups(h_wg_x, hh, 1);
    cp.set_pipeline(&gpu.enhance_p2_vblur);
    cp.dispatch_workgroups(v_wg_x, v_wg_y, 1);
    cp.set_pipeline(&gpu.enhance_p3_hblur);
    cp.dispatch_workgroups(h_wg_x, hh, 1);
    cp.set_pipeline(&gpu.enhance_p2_vblur);
    cp.dispatch_workgroups(v_wg_x, v_wg_y, 1);
}

impl GpuCompute {
    fn record_fft_chunk(
        &self,
        cp: &mut wgpu::ComputePass<'_>,
        slot: &MegaGpuSlot,
        num_pairs: usize,
        num_tiles: usize,
    ) {
        cp.set_bind_group(0, &slot.fft_bg, &[]);
        cp.set_pipeline(&self.pass1);
        cp.dispatch_workgroups(FFT_TILE as u32, num_pairs as u32, 1);
        cp.set_pipeline(&self.pass2);
        cp.dispatch_workgroups(FFT_TILE as u32, num_pairs as u32, 1);
        cp.set_pipeline(&self.pass3);
        cp.dispatch_workgroups(FFT_STRIDE as u32, num_pairs as u32, 1);
        cp.set_bind_group(0, &slot.mega_in_to_work, &[]);
        cp.set_pipeline(&self.mega_scatter_tiles);
        cp.dispatch_workgroups(FFT_STRIDE as u32, num_tiles as u32, 1);
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_rainbow_fft(
        &self,
        slot: &MegaGpuSlot,
        w: u32,
        h: u32,
        px_count: usize,
        amount_q12: i32,
        is_rgb: bool,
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
            let init_mp = mega_uniforms(w, h, px_count, 0, amount_q12);
            self.queue
                .write_buffer(&slot.mega_params_buf, 0, bytemuck::bytes_of(&init_mp));
            let mut enc = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mega-init"),
                });
            {
                let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
                cp.set_bind_group(0, &slot.mega_in_to_work, &[]);
                cp.set_pipeline(if is_rgb {
                    &self.mega_rgb_to_luma
                } else {
                    &self.mega_luma_init
                });
                dispatch_1d_4px(&mut cp, px_count);
            }
            self.queue.submit(Some(enc.finish()));
            for chunk in &chunks[..chunks.len() - 1] {
                let np = fill_tile_pairs(chunk, &mut pair_buf);
                self.write_fft_chunk_uniforms(
                    slot,
                    w,
                    h,
                    px_count,
                    amount_q12,
                    &pair_buf[..np],
                    chunk.len(),
                );
                let mut enc = self
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("mega-fft"),
                    });
                {
                    let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
                    self.record_fft_chunk(&mut cp, slot, np, chunk.len());
                }
                self.queue.submit(Some(enc.finish()));
            }
        }
        let last = chunks.last().copied().unwrap_or(&[]);
        let last_np = fill_tile_pairs(last, &mut pair_buf);
        self.write_fft_chunk_uniforms(
            slot,
            w,
            h,
            px_count,
            amount_q12,
            &pair_buf[..last_np],
            last.len(),
        );
        (last_np, last.len(), !multi_chunk)
    }

    #[allow(clippy::too_many_arguments)]
    fn write_fft_chunk_uniforms(
        &self,
        slot: &MegaGpuSlot,
        w: u32,
        h: u32,
        px_count: usize,
        amount_q12: i32,
        pairs: &[TilePair],
        num_tiles: usize,
    ) {
        let fp = FftParams {
            width: w,
            height: h,
            num_pairs: pairs.len() as u32,
            _pad: 0,
        };
        let mp = mega_uniforms(w, h, px_count, num_tiles, amount_q12);
        self.queue
            .write_buffer(&slot.fft_params_buf, 0, bytemuck::bytes_of(&fp));
        self.queue
            .write_buffer(&slot.pairs_buf, 0, bytemuck::cast_slice(pairs));
        self.queue
            .write_buffer(&slot.mega_params_buf, 0, bytemuck::bytes_of(&mp));
    }

    pub(super) fn submit_and_readback(
        &self,
        slot: &MegaGpuSlot,
        mut enc: wgpu::CommandEncoder,
        dst: &mut [u8],
    ) -> bool {
        let read_buf = if let Some(ref staging) = slot.staging_buf {
            let copy_bytes = ((dst.len() + 3) & !3) as u64;
            enc.copy_buffer_to_buffer(&slot.out_buf, 0, staging, 0, copy_bytes);
            staging
        } else {
            &slot.out_buf
        };
        let submission = self.queue.submit(Some(enc.finish()));
        self.readback_bytes_from_buf(read_buf, submission, dst)
    }

    pub(super) fn run_postprocess_rgb_in_slot(
        &self,
        slot: &mut MegaGpuSlot,
        rgb: &mut RgbImage,
        apply_rainbow: bool,
        enhance: RgbEnhanceParams,
        sharpen_amount: f32,
    ) -> bool {
        let (w, h) = rgb.dimensions();
        let Some(px_count) = (w as usize).checked_mul(h as usize) else {
            return false;
        };
        let raw_len = rgb.as_raw().len();
        if px_count == 0 || raw_len != px_count * 3 {
            return false;
        }
        let do_enhance = !enhance.is_noop();
        let do_sharpen = sharpen_amount.is_finite() && sharpen_amount > 0.001 && w >= 3 && h >= 3;
        let pass_count = u8::from(apply_rainbow) + u8::from(do_enhance) + u8::from(do_sharpen);
        if pass_count == 0 {
            return true;
        }
        let rgb_needed = px_count.div_ceil(4) * 12;
        let luma_needed = if apply_rainbow || (do_enhance && enhance.needs_clarity_blur()) {
            px_count.div_ceil(4) * 16
        } else {
            16
        };
        if !self.ensure_mega_capacity(slot, rgb_needed, luma_needed) {
            return false;
        }
        let has_clarity = do_enhance && enhance.needs_clarity_blur();
        let (hw, hh) = (w.div_ceil(2), h.div_ceil(2));
        if has_clarity && (hh > 65535 || hw.div_ceil(ENHANCE_WG_SIZE) > 65535) {
            return false;
        }

        if !self.upload_bytes_to_buf(&slot.in_buf, rgb.as_raw()) {
            return false;
        }
        let amount_q12 = if do_sharpen {
            (sharpen_amount.clamp(0.0, 64.0) * 4096.0).round() as i32
        } else {
            0
        };
        let rainbow_tail = if apply_rainbow {
            Some(self.prepare_rainbow_fft(slot, w, h, px_count, amount_q12, true))
        } else {
            if do_sharpen {
                let sp = mega_uniforms(w, h, px_count, 0, amount_q12);
                self.queue
                    .write_buffer(&slot.mega_params_buf, 0, bytemuck::bytes_of(&sp));
            }
            None
        };
        if do_enhance {
            let eu = build_enhance_uniforms(w, h, px_count, enhance);
            self.queue
                .write_buffer(&slot.enh_params_buf, 0, bytemuck::bytes_of(&eu));
        }

        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("mega-rgb"),
            });
        {
            let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            if let Some((last_np, last_nt, need_init)) = rainbow_tail {
                if need_init {
                    cp.set_bind_group(0, &slot.mega_in_to_work, &[]);
                    cp.set_pipeline(&self.mega_rgb_to_luma);
                    dispatch_1d_4px(&mut cp, px_count);
                }
                self.record_fft_chunk(&mut cp, slot, last_np, last_nt);
                let bg = if pass_count == 2 {
                    &slot.mega_in_to_work
                } else {
                    &slot.mega_in_to_out
                };
                cp.set_bind_group(0, bg, &[]);
                cp.set_pipeline(&self.mega_apply_rainbow_rgb);
                dispatch_1d_4px(&mut cp, px_count);
            }
            if do_enhance {
                let bg = match (apply_rainbow, do_sharpen) {
                    (false, false) => &slot.enh_in_to_out,
                    (false, true) => &slot.enh_in_to_work,
                    (true, false) => &slot.enh_work_to_out,
                    (true, true) => &slot.enh_out_to_work,
                };
                cp.set_bind_group(0, bg, &[]);
                if has_clarity {
                    record_half_clarity_blur(self, &mut cp, true, w, h);
                }
                cp.set_pipeline(&self.enhance_final);
                dispatch_1d_4px(&mut cp, px_count);
            }
            if do_sharpen {
                let bg = if pass_count == 1 {
                    &slot.mega_in_to_out
                } else {
                    &slot.mega_work_to_out
                };
                cp.set_bind_group(0, bg, &[]);
                cp.set_pipeline(&self.mega_unsharp_rgb);
                dispatch_1d_4px(&mut cp, px_count);
            }
        }
        self.submit_and_readback(slot, enc, rgb.as_mut())
    }

    pub(super) fn run_postprocess_luma_in_slot(
        &self,
        slot: &mut MegaGpuSlot,
        luma: &mut [u8],
        w: u32,
        h: u32,
        apply_rainbow: bool,
        clarity_strength: f32,
    ) -> bool {
        let Some(px_count) = (w as usize).checked_mul(h as usize) else {
            return false;
        };
        if px_count == 0 || luma.len() != px_count {
            return false;
        }
        let do_clarity = clarity_strength > 0.001 && w >= 32 && h >= 32;
        if !apply_rainbow && !do_clarity {
            return true;
        }
        let packed_needed = px_count.div_ceil(4) * 4;
        let luma_needed = px_count.div_ceil(4) * 16;
        if !self.ensure_mega_capacity(slot, packed_needed, luma_needed) {
            return false;
        }
        let (hw, hh) = (w.div_ceil(2), h.div_ceil(2));
        if do_clarity && (hh > 65535 || hw.div_ceil(ENHANCE_WG_SIZE) > 65535) {
            return false;
        }

        if !self.upload_bytes_to_buf(&slot.in_buf, luma) {
            return false;
        }
        let rainbow_tail =
            apply_rainbow.then(|| self.prepare_rainbow_fft(slot, w, h, px_count, 0, false));
        if do_clarity {
            let eu = build_luma_clarity_uniforms(w, h, px_count, clarity_strength);
            self.queue
                .write_buffer(&slot.enh_params_buf, 0, bytemuck::bytes_of(&eu));
        }

        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("mega-luma"),
            });
        {
            let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            if let Some((last_np, last_nt, need_init)) = rainbow_tail {
                if need_init {
                    cp.set_bind_group(0, &slot.mega_in_to_work, &[]);
                    cp.set_pipeline(&self.mega_luma_init);
                    dispatch_1d_4px(&mut cp, px_count);
                }
                self.record_fft_chunk(&mut cp, slot, last_np, last_nt);
                let bg = if do_clarity {
                    &slot.mega_in_to_work
                } else {
                    &slot.mega_in_to_out
                };
                cp.set_bind_group(0, bg, &[]);
                cp.set_pipeline(&self.mega_pack_luma_filt);
                dispatch_1d_4px(&mut cp, px_count);
            }
            if do_clarity {
                let bg = if apply_rainbow {
                    &slot.enh_work_to_out
                } else {
                    &slot.enh_in_to_out
                };
                cp.set_bind_group(0, bg, &[]);
                record_half_clarity_blur(self, &mut cp, false, w, h);
                cp.set_pipeline(&self.enhance_luma_final);
                dispatch_1d_4px(&mut cp, px_count);
            }
        }
        self.submit_and_readback(slot, enc, luma)
    }
}
