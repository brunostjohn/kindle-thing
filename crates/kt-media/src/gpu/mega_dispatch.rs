//! Single-submission command encoding and dispatch for [`MegaGpuSlot`] (fused RGB and grayscale
//! post-processing: Rainbow 2D Radix-4 FFT + Half-Res Clarity + Oklab + WB + Gamma + Unsharp).

use super::{
    GpuCompute,
    enhance_shader::{ENHANCE_WG_SIZE, VBLUR_TILE_X, VBLUR_TILE_Y},
    kaleido_opt_shader::{build_enhance_uniforms, build_luma_clarity_uniforms},
    mega_shader::GpuMegaUniforms,
    mega_slot::MegaGpuSlot,
    shader::{FFT_STRIDE, FFT_TILE, FftParams, MAX_BATCH_PAIRS, TilePair, fill_tile_pairs},
};
use crate::filters::clarity::RgbEnhanceParams;
use bytemuck::Zeroable as _;
use image::RgbImage;

pub(super) fn dispatch_1d_4px(cpass: &mut wgpu::ComputePass<'_>, pixel_count: usize) {
    let groups = pixel_count.div_ceil(4);
    let total_wg = (groups as u32).div_ceil(ENHANCE_WG_SIZE);
    let wg_x = total_wg.clamp(1, 65535);
    let wg_y = total_wg.div_ceil(wg_x).max(1);
    cpass.dispatch_workgroups(wg_x, wg_y, 1);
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
        slot: &mut MegaGpuSlot,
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
        if !self.unified_memory {
            return self.readback_bytes_from_buf(read_buf, submission, dst);
        }
        let copy_bytes = ((dst.len() + 3) & !3) as u64;
        let out_slice = read_buf.slice(..copy_bytes);
        let (out_tx, out_rx) = std::sync::mpsc::channel();
        out_slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = out_tx.send(res);
        });
        let in_rx = (!slot.in_mapped).then(|| {
            let (in_tx, rx) = std::sync::mpsc::channel();
            slot.in_buf
                .slice(..)
                .map_async(wgpu::MapMode::Write, move |res| {
                    let _ = in_tx.send(res);
                });
            rx
        });
        if self
            .device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(std::time::Duration::from_secs(30)),
            })
            .is_err()
        {
            read_buf.unmap();
            slot.in_buf.unmap();
            slot.in_mapped = false;
            return false;
        }
        if let Some(rx) = in_rx {
            if matches!(rx.try_recv(), Ok(Ok(()))) {
                slot.in_mapped = true;
            } else {
                slot.in_buf.unmap();
                slot.in_mapped = false;
            }
        }
        if !matches!(out_rx.recv(), Ok(Ok(()))) {
            return false;
        }
        {
            let mapped = out_slice.get_mapped_range();
            dst.copy_from_slice(&mapped[..dst.len()]);
        }
        read_buf.unmap();
        true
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
        let do_chroma = enhance.chroma_denoise && w >= 3 && h >= 3;
        let do_core = enhance.has_core_enhance();
        let do_pop = enhance.equiluminant_pop && w >= 3 && h >= 3;
        let do_sharpen = sharpen_amount.is_finite() && sharpen_amount > 0.001 && w >= 3 && h >= 3;
        let mut rem = u8::from(apply_rainbow)
            + u8::from(do_chroma)
            + u8::from(do_core)
            + u8::from(do_pop)
            + u8::from(do_sharpen);
        if rem == 0 {
            return true;
        }
        let rgb_needed = px_count.div_ceil(4) * 12;
        let has_clarity = do_core && enhance.needs_clarity_blur();
        let luma_needed = if apply_rainbow || has_clarity {
            px_count.div_ceil(4) * 16
        } else {
            16
        };
        if !self.ensure_mega_capacity(slot, rgb_needed, luma_needed) {
            return false;
        }
        let (hw, hh) = (w.div_ceil(2), h.div_ceil(2));
        if has_clarity && (hh > 65535 || hw.div_ceil(ENHANCE_WG_SIZE) > 65535) {
            return false;
        }
        if !self.upload_slot_in(slot, rgb.as_raw()) {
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
            if do_chroma || do_pop || do_sharpen {
                let sp = mega_uniforms(w, h, px_count, 0, amount_q12);
                self.queue
                    .write_buffer(&slot.mega_params_buf, 0, bytemuck::bytes_of(&sp));
            }
            None
        };
        if do_core {
            let eu = build_enhance_uniforms(w, h, px_count, enhance);
            self.queue
                .write_buffer(&slot.enh_params_buf, 0, bytemuck::bytes_of(&eu));
        }

        // Parity ping-pong: `0 = In, 1 = Work, 2 = Out`; always lands in `Out` on the final pass.
        let mut cur = 0u8;
        let pick_bg = |cur: &mut u8, rem: &mut u8, is_enh: bool| -> &wgpu::BindGroup {
            let next = match *cur {
                0 => {
                    if (*rem & 1) == 1 {
                        2
                    } else {
                        1
                    }
                }
                1 => 2,
                _ => 1,
            };
            let prev = *cur;
            *cur = next;
            *rem -= 1;
            if is_enh {
                match (prev, next) {
                    (0, 1) => &slot.enh_in_to_work,
                    (0, 2) => &slot.enh_in_to_out,
                    (1, 2) => &slot.enh_work_to_out,
                    _ => &slot.enh_out_to_work,
                }
            } else {
                match (prev, next) {
                    (0, 1) => &slot.mega_in_to_work,
                    (0, 2) => &slot.mega_in_to_out,
                    (1, 2) => &slot.mega_work_to_out,
                    _ => &slot.mega_out_to_work,
                }
            }
        };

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
                cp.set_bind_group(0, pick_bg(&mut cur, &mut rem, false), &[]);
                cp.set_pipeline(&self.mega_apply_rainbow_rgb);
                dispatch_1d_4px(&mut cp, px_count);
            }
            if do_chroma {
                cp.set_bind_group(0, pick_bg(&mut cur, &mut rem, false), &[]);
                cp.set_pipeline(&self.mega_chroma_denoise);
                dispatch_1d_4px(&mut cp, px_count);
            }
            if do_core {
                cp.set_bind_group(0, pick_bg(&mut cur, &mut rem, true), &[]);
                if has_clarity {
                    record_half_clarity_blur(self, &mut cp, true, w, h);
                }
                cp.set_pipeline(&self.enhance_final);
                dispatch_1d_4px(&mut cp, px_count);
            }
            if do_pop {
                cp.set_bind_group(0, pick_bg(&mut cur, &mut rem, false), &[]);
                cp.set_pipeline(&self.mega_equiluminant_pop);
                dispatch_1d_4px(&mut cp, px_count);
            }
            if do_sharpen {
                cp.set_bind_group(0, pick_bg(&mut cur, &mut rem, false), &[]);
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

        if !self.upload_slot_in(slot, luma) {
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
