//! Per-slot GPU buffers and dispatch for hardware linear-light separable resizing.
//! On Unified Memory GPUs (Apple Silicon / APUs), uses zero-copy `MAPPABLE_PRIMARY_BUFFERS`
//! (`STORAGE | MAP_WRITE` input and `STORAGE | MAP_READ` output) with zero staging belt or blits!

use super::{
    GpuCompute,
    resize_shader::{GpuResizeUniforms, RESIZE_WG_X, RESIZE_WG_Y},
};
use pic_scale::ResamplingFunction;

pub(super) struct ResizeGpuSlot {
    pub(super) params_buf: wgpu::Buffer,
    pub(super) src_buf: wgpu::Buffer,
    pub(super) mid_buf: wgpu::Buffer,
    pub(super) dst_buf: wgpu::Buffer,
    pub(super) staging_buf: Option<wgpu::Buffer>,
    pub(super) src_cap: usize,
    pub(super) mid_cap: usize,
    pub(super) dst_cap: usize,
    pub(super) bind_group: wgpu::BindGroup,
}

pub(super) fn filter_kind_code(filter: ResamplingFunction) -> Option<u32> {
    match filter {
        ResamplingFunction::CatmullRom => Some(0),
        ResamplingFunction::Lanczos3 => Some(1),
        _ => None,
    }
}

impl GpuCompute {
    fn src_usage(&self) -> wgpu::BufferUsages {
        if self.unified_memory {
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::MAP_WRITE
        } else {
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST
        }
    }

    fn dst_usage(&self) -> wgpu::BufferUsages {
        if self.unified_memory {
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::MAP_READ
        } else {
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC
        }
    }

    fn create_resize_bind_group(
        &self,
        params_buf: &wgpu::Buffer,
        src_buf: &wgpu::Buffer,
        mid_buf: &wgpu::Buffer,
        dst_buf: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("resize-bg"),
            layout: &self.resize_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: src_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: mid_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: dst_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: self.srgb_lut_buf.as_entire_binding(),
                },
            ],
        })
    }

    pub(super) fn create_resize_slot(&self) -> ResizeGpuSlot {
        let d = &self.device;
        let params_buf = d.create_buffer(&wgpu::BufferDescriptor {
            label: Some("resize-params"),
            size: std::mem::size_of::<GpuResizeUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let src_cap = 24 * 1024 * 1024;
        let mid_cap = 36 * 1024 * 1024;
        let dst_cap = 8 * 1024 * 1024;
        let src_buf = d.create_buffer(&wgpu::BufferDescriptor {
            label: Some("resize-src"),
            size: src_cap as u64,
            usage: self.src_usage(),
            mapped_at_creation: false,
        });
        let mid_buf = d.create_buffer(&wgpu::BufferDescriptor {
            label: Some("resize-mid"),
            size: mid_cap as u64,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let dst_buf = d.create_buffer(&wgpu::BufferDescriptor {
            label: Some("resize-dst"),
            size: dst_cap as u64,
            usage: self.dst_usage(),
            mapped_at_creation: false,
        });
        let staging_buf = (!self.unified_memory).then(|| {
            d.create_buffer(&wgpu::BufferDescriptor {
                label: Some("resize-staging"),
                size: dst_cap as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let bind_group = self.create_resize_bind_group(&params_buf, &src_buf, &mid_buf, &dst_buf);
        ResizeGpuSlot {
            params_buf,
            src_buf,
            mid_buf,
            dst_buf,
            staging_buf,
            src_cap,
            mid_cap,
            dst_cap,
            bind_group,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_resize_in_slot(
        &self,
        slot: &mut ResizeGpuSlot,
        src: &[u8],
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
        channels: usize,
        filter_kind: u32,
    ) -> Option<Vec<u8>> {
        let dst_px = (dst_w as usize).checked_mul(dst_h as usize)?;
        let dst_raw_len = dst_px.checked_mul(channels)?;
        let src_needed = (src.len() + 3) & !3;
        let mid_stride_u32 = if channels == 3 {
            (dst_w as usize).checked_mul(2)?
        } else {
            (dst_w as usize).div_ceil(2)
        };
        let mid_needed = mid_stride_u32.checked_mul(src_h as usize)?.checked_mul(4)?;
        let num_groups = dst_px.div_ceil(4);
        let dst_needed = num_groups.checked_mul(channels * 4)?;

        if src_needed == 0
            || dst_needed == 0
            || src_needed > self.max_src_bytes
            || mid_needed > self.max_src_bytes
            || dst_needed > self.max_src_bytes
        {
            return None;
        }
        let h_wg_x = dst_w.div_ceil(RESIZE_WG_X);
        let h_wg_y = src_h.div_ceil(RESIZE_WG_Y);
        if h_wg_x > 65535 || h_wg_y > 65535 {
            return None;
        }

        const GROW_ALIGN: usize = 4 * 1024 * 1024;
        let align_cap = |needed: usize, max: usize| -> usize {
            needed
                .div_ceil(GROW_ALIGN)
                .saturating_mul(GROW_ALIGN)
                .min(max)
                .max(needed)
        };
        let mut rebuild_bg = false;
        if src_needed > slot.src_cap {
            let cap = align_cap(src_needed, self.max_src_bytes);
            slot.src_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("resize-src"),
                size: cap as u64,
                usage: self.src_usage(),
                mapped_at_creation: false,
            });
            slot.src_cap = cap;
            rebuild_bg = true;
        }
        if mid_needed > slot.mid_cap {
            let cap = align_cap(mid_needed, self.max_src_bytes);
            slot.mid_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("resize-mid"),
                size: cap as u64,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            });
            slot.mid_cap = cap;
            rebuild_bg = true;
        }
        if dst_needed > slot.dst_cap {
            let cap = align_cap(dst_needed, self.max_src_bytes);
            slot.dst_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("resize-dst"),
                size: cap as u64,
                usage: self.dst_usage(),
                mapped_at_creation: false,
            });
            slot.staging_buf = (!self.unified_memory).then(|| {
                self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("resize-staging"),
                    size: cap as u64,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            });
            slot.dst_cap = cap;
            rebuild_bg = true;
        }
        if rebuild_bg {
            slot.bind_group = self.create_resize_bind_group(
                &slot.params_buf,
                &slot.src_buf,
                &slot.mid_buf,
                &slot.dst_buf,
            );
        }

        if !self.upload_bytes_to_buf(&slot.src_buf, src) {
            return None;
        }
        let uniforms = GpuResizeUniforms {
            src_w,
            src_h,
            dst_w,
            dst_h,
            filter_kind,
            dst_pixel_count: dst_px as u32,
            mid_stride_u32: mid_stride_u32 as u32,
            _pad1: 0,
        };
        self.queue
            .write_buffer(&slot.params_buf, 0, bytemuck::bytes_of(&uniforms));

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("resize-enc"),
            });
        {
            let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("resize-pass"),
                timestamp_writes: None,
            });
            cpass.set_bind_group(0, &slot.bind_group, &[]);
            cpass.set_pipeline(if channels == 3 {
                &self.resize_h_rgb
            } else {
                &self.resize_h_gray
            });
            cpass.dispatch_workgroups(h_wg_x, h_wg_y, 1);

            let v_wg_x = (dst_w >> 2).div_ceil(RESIZE_WG_X);
            let v_wg_y = dst_h.div_ceil(RESIZE_WG_Y);
            if dst_w.is_multiple_of(4) && v_wg_x <= 65535 && v_wg_y <= 65535 {
                cpass.set_pipeline(if channels == 3 {
                    &self.resize_v_rgb_2d
                } else {
                    &self.resize_v_gray_2d
                });
                cpass.dispatch_workgroups(v_wg_x.max(1), v_wg_y.max(1), 1);
            } else {
                let total_wg = (num_groups as u32).div_ceil(256);
                let wg_x = total_wg.clamp(1, 65535);
                let wg_y = total_wg.div_ceil(wg_x).max(1);
                cpass.set_pipeline(if channels == 3 {
                    &self.resize_v_rgb
                } else {
                    &self.resize_v_gray
                });
                cpass.dispatch_workgroups(wg_x, wg_y, 1);
            }
        }

        let read_buf = if let Some(ref staging) = slot.staging_buf {
            let copy_bytes = ((dst_raw_len + 3) & !3) as u64;
            encoder.copy_buffer_to_buffer(&slot.dst_buf, 0, staging, 0, copy_bytes);
            staging
        } else {
            &slot.dst_buf
        };
        let submission = self.queue.submit(Some(encoder.finish()));

        let out = self.readback_bytes_into_vec(read_buf, submission, dst_raw_len)?;

        // Shrink oversized buffers back to baseline after giant spreads so 8 pooled slots never
        // stay pinned at gigabytes of Unified Memory / VRAM.
        if slot.src_cap > 48 * 1024 * 1024
            || slot.mid_cap > 72 * 1024 * 1024
            || slot.dst_cap > 48 * 1024 * 1024
        {
            *slot = self.create_resize_slot();
        }
        Some(out)
    }
}
