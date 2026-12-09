//! Per-slot GPU buffer management and batched Radix-4 FFT dispatch.

use super::{
    GpuCompute,
    shader::{FFT_STRIDE, FFT_TILE, FftParams, MAX_BATCH_PAIRS, TILE_OUT_U32S, TilePair},
};
use bytemuck::Zeroable as _;

pub(super) struct GpuSlot {
    pub(super) params_buf: wgpu::Buffer,
    pub(super) pairs_buf: wgpu::Buffer,
    pub(super) src_buf: wgpu::Buffer,
    pub(super) src_cap_bytes: usize,
    pub(super) buf_a: wgpu::Buffer,
    pub(super) buf_b: wgpu::Buffer,
    pub(super) out_buf: wgpu::Buffer,
    pub(super) staging_buf: wgpu::Buffer,
    pub(super) bind_group: wgpu::BindGroup,
}

/// Upload `src` into a 4-byte-aligned GPU buffer without any heap scratch allocation or full copy.
fn write_packed_u8_buffer(queue: &wgpu::Queue, buf: &wgpu::Buffer, src: &[u8]) {
    let aligned_len = src.len() & !3;
    if aligned_len > 0 {
        queue.write_buffer(buf, 0, &src[..aligned_len]);
    }
    let rem = src.len() - aligned_len;
    if rem > 0 {
        let mut tail = [0u8; 4];
        tail[..rem].copy_from_slice(&src[aligned_len..]);
        queue.write_buffer(buf, aligned_len as u64, &tail);
    }
}

impl GpuCompute {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn create_bind_group(
        device: &wgpu::Device,
        bgl: &wgpu::BindGroupLayout,
        params_buf: &wgpu::Buffer,
        pairs_buf: &wgpu::Buffer,
        src_buf: &wgpu::Buffer,
        mask_buf: &wgpu::Buffer,
        buf_a: &wgpu::Buffer,
        buf_b: &wgpu::Buffer,
        out_buf: &wgpu::Buffer,
        twiddle_buf: &wgpu::Buffer,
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
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: twiddle_buf.as_entire_binding(),
                },
            ],
        })
    }

    pub(super) fn create_slot(
        device: &wgpu::Device,
        bgl: &wgpu::BindGroupLayout,
        mask_buf: &wgpu::Buffer,
        twiddle_buf: &wgpu::Buffer,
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
        let initial_src_cap = 4 * 1024 * 1024; // 4 MiB covers up to ~2048x2048 without realloc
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
        // `buf_b` only stores the 192 valid interior rows per pair (12 MiB, 25% less VRAM)
        let buf_b_bytes = (MAX_BATCH_PAIRS * FFT_STRIDE * FFT_TILE * 8) as u64;
        let buf_b = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fft-buf-b"),
            size: buf_b_bytes,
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
            twiddle_buf,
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
        }
    }

    pub(super) fn run_luma_in_slot(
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
                &self.twiddle_buf,
            );
        }

        write_packed_u8_buffer(&self.queue, &slot.src_buf, src);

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
                cpass.dispatch_workgroups(FFT_STRIDE as u32, num_pairs as u32, 1);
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
