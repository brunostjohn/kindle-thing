//! Single-pass GPU WGSL dispatches for fast comic upscaling (`pass_deblock_8x8_*` and
//! `pass_edi_tighten_*`), sharing [`MegaGpuSlot`] with zero extra VRAM allocation.

use super::{
    GPU_ENHANCE_MIN_PIXELS, GpuCompute, MAX_GPU_SRC_BYTES, mega_dispatch::dispatch_1d_4px,
    mega_shader::GpuMegaUniforms, mega_slot::MegaGpuSlot,
};
use image::RgbImage;

impl GpuCompute {
    #[allow(clippy::too_many_arguments)]
    fn run_mega_single_pass_in_slot(
        &self,
        slot: &mut MegaGpuSlot,
        raw: &mut [u8],
        w: u32,
        h: u32,
        channels: usize,
        amount_q12: i32,
        pipeline: &wgpu::ComputePipeline,
    ) -> bool {
        let Some(px_count) = (w as usize).checked_mul(h as usize) else {
            return false;
        };
        if px_count == 0 || raw.len() != px_count.saturating_mul(channels) {
            return false;
        }
        let buf_needed = px_count.div_ceil(4) * (4 * channels);
        if !self.ensure_mega_capacity(slot, buf_needed, 16) {
            return false;
        }
        if !self.upload_bytes_to_buf(&slot.in_buf, raw) {
            return false;
        }
        let mp = GpuMegaUniforms {
            width: w,
            height: h,
            pixel_count: px_count as u32,
            num_tiles: 0,
            amount_q12,
            polish_flags: 0,
            ink_strength_q12: 0,
            _pad2: 0,
        };
        self.queue
            .write_buffer(&slot.mega_params_buf, 0, bytemuck::bytes_of(&mp));
        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("mega-single"),
            });
        {
            let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            cp.set_bind_group(0, &slot.mega_in_to_out, &[]);
            cp.set_pipeline(pipeline);
            dispatch_1d_4px(&mut cp, px_count);
        }
        self.submit_and_readback(slot, enc, raw)
    }
}

pub fn try_deblock_8x8_rgb_gpu(rgb: &mut RgbImage) -> bool {
    let (w, h) = rgb.dimensions();
    let Some(pixels) = (w as usize).checked_mul(h as usize) else {
        return false;
    };
    if pixels < GPU_ENHANCE_MIN_PIXELS
        || w < 16
        || h < 16
        || rgb.as_raw().len() + 12 > MAX_GPU_SRC_BYTES
    {
        return false;
    }
    let Some(gpu) = GpuCompute::get() else {
        return false;
    };
    let Some(mut slot) = gpu.mega_slots.acquire(|| gpu.create_mega_slot()) else {
        return false;
    };
    gpu.run_mega_single_pass_in_slot(
        &mut slot,
        rgb.as_mut(),
        w,
        h,
        3,
        0,
        &gpu.extra.deblock_8x8_rgb,
    )
}

pub fn try_deblock_8x8_gray_gpu(luma: &mut [u8], w: u32, h: u32) -> bool {
    let Some(pixels) = (w as usize).checked_mul(h as usize) else {
        return false;
    };
    if pixels < GPU_ENHANCE_MIN_PIXELS
        || w < 16
        || h < 16
        || luma.len() != pixels
        || pixels + 4 > MAX_GPU_SRC_BYTES
    {
        return false;
    }
    let Some(gpu) = GpuCompute::get() else {
        return false;
    };
    let Some(mut slot) = gpu.mega_slots.acquire(|| gpu.create_mega_slot()) else {
        return false;
    };
    gpu.run_mega_single_pass_in_slot(&mut slot, luma, w, h, 1, 0, &gpu.extra.deblock_8x8_gray)
}

pub fn try_edi_tighten_rgb_gpu(rgb: &mut RgbImage, strength: f32) -> bool {
    if !strength.is_finite() || strength <= 0.001 {
        return true;
    }
    let (w, h) = rgb.dimensions();
    let Some(pixels) = (w as usize).checked_mul(h as usize) else {
        return false;
    };
    if pixels < GPU_ENHANCE_MIN_PIXELS
        || w < 4
        || h < 4
        || rgb.as_raw().len() + 12 > MAX_GPU_SRC_BYTES
    {
        return false;
    }
    let Some(gpu) = GpuCompute::get() else {
        return false;
    };
    let Some(mut slot) = gpu.mega_slots.acquire(|| gpu.create_mega_slot()) else {
        return false;
    };
    let q12 = (strength.clamp(0.0, 0.55) * 4096.0).round() as i32;
    gpu.run_mega_single_pass_in_slot(
        &mut slot,
        rgb.as_mut(),
        w,
        h,
        3,
        q12,
        &gpu.extra.edi_tighten_rgb,
    )
}

pub fn try_edi_tighten_gray_gpu(luma: &mut [u8], w: u32, h: u32, strength: f32) -> bool {
    if !strength.is_finite() || strength <= 0.001 {
        return true;
    }
    let Some(pixels) = (w as usize).checked_mul(h as usize) else {
        return false;
    };
    if pixels < GPU_ENHANCE_MIN_PIXELS
        || w < 4
        || h < 4
        || luma.len() != pixels
        || pixels + 4 > MAX_GPU_SRC_BYTES
    {
        return false;
    }
    let Some(gpu) = GpuCompute::get() else {
        return false;
    };
    let Some(mut slot) = gpu.mega_slots.acquire(|| gpu.create_mega_slot()) else {
        return false;
    };
    let q12 = (strength.clamp(0.0, 0.65) * 4096.0).round() as i32;
    gpu.run_mega_single_pass_in_slot(&mut slot, luma, w, h, 1, q12, &gpu.extra.edi_tighten_gray)
}
