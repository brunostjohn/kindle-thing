//! Buffer management and bind-group setup for [`MegaGpuSlot`].
//!
//! Uses separate WriteCombined input (`in_buf`), GPU-Private scratch (`work_buf`), and cached
//! ReadBack output (`out_buf`) on Unified Memory GPUs to avoid `MAP_READ | MAP_WRITE` CPU cache
//! coherency snooping during GPU writes.

use super::{
    GpuCompute,
    enhance_shader::GpuEnhanceUniforms,
    mega_shader::GpuMegaUniforms,
    shader::{FFT_STRIDE, FFT_TILE, FftParams, MAX_BATCH_PAIRS, TILE_OUT_U32S, TilePair},
};

pub(super) struct MegaGpuSlot {
    pub(super) mega_params_buf: wgpu::Buffer,
    pub(super) fft_params_buf: wgpu::Buffer,
    pub(super) pairs_buf: wgpu::Buffer,
    pub(super) enh_params_buf: wgpu::Buffer,
    pub(super) in_buf: wgpu::Buffer,
    pub(super) work_buf: wgpu::Buffer,
    pub(super) out_buf: wgpu::Buffer,
    pub(super) luma_packed_buf: wgpu::Buffer,
    pub(super) luma_a_buf: wgpu::Buffer,
    pub(super) luma_b_buf: wgpu::Buffer,
    pub(super) fft_buf_a: wgpu::Buffer,
    pub(super) fft_buf_b: wgpu::Buffer,
    pub(super) fft_out_buf: wgpu::Buffer,
    pub(super) staging_buf: Option<wgpu::Buffer>,
    pub(super) in_mapped: bool,
    pub(super) rgb_cap: usize,
    pub(super) luma_cap: usize,
    pub(super) fft_bg: wgpu::BindGroup,
    pub(super) mega_in_to_work: wgpu::BindGroup,
    pub(super) mega_in_to_out: wgpu::BindGroup,
    pub(super) mega_work_to_out: wgpu::BindGroup,
    pub(super) mega_out_to_work: wgpu::BindGroup,
    pub(super) enh_in_to_work: wgpu::BindGroup,
    pub(super) enh_in_to_out: wgpu::BindGroup,
    pub(super) enh_work_to_out: wgpu::BindGroup,
    pub(super) enh_out_to_work: wgpu::BindGroup,
}

impl GpuCompute {
    fn create_enhance_bg(
        &self,
        params_buf: &wgpu::Buffer,
        src_buf: &wgpu::Buffer,
        luma_a_buf: &wgpu::Buffer,
        luma_b_buf: &wgpu::Buffer,
        dst_buf: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("enhance-bg"),
            layout: &self.enhance_bgl,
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
                    resource: luma_a_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: luma_b_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: dst_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: self.srgb_lut_buf.as_entire_binding(),
                },
            ],
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn create_mega_bg(
        &self,
        params_buf: &wgpu::Buffer,
        src_rgb: &wgpu::Buffer,
        luma_packed: &wgpu::Buffer,
        luma_filt: &wgpu::Buffer,
        dst_rgb: &wgpu::Buffer,
        pairs_buf: &wgpu::Buffer,
        fft_out: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mega-bg"),
            layout: &self.mega_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: src_rgb.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: luma_packed.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: luma_filt.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: dst_rgb.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: pairs_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: fft_out.as_entire_binding(),
                },
            ],
        })
    }

    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn make_slot_bind_groups(
        &self,
        mega_params_buf: &wgpu::Buffer,
        fft_params_buf: &wgpu::Buffer,
        pairs_buf: &wgpu::Buffer,
        enh_params_buf: &wgpu::Buffer,
        in_buf: &wgpu::Buffer,
        work_buf: &wgpu::Buffer,
        out_buf: &wgpu::Buffer,
        luma_packed_buf: &wgpu::Buffer,
        luma_a_buf: &wgpu::Buffer,
        luma_b_buf: &wgpu::Buffer,
        fft_buf_a: &wgpu::Buffer,
        fft_buf_b: &wgpu::Buffer,
        fft_out_buf: &wgpu::Buffer,
    ) -> (
        wgpu::BindGroup,
        wgpu::BindGroup,
        wgpu::BindGroup,
        wgpu::BindGroup,
        wgpu::BindGroup,
        wgpu::BindGroup,
        wgpu::BindGroup,
        wgpu::BindGroup,
        wgpu::BindGroup,
    ) {
        let fft_bg = Self::create_bind_group(
            &self.device,
            &self.bgl,
            fft_params_buf,
            pairs_buf,
            luma_packed_buf,
            &self.mask_buf,
            fft_buf_a,
            fft_buf_b,
            fft_out_buf,
            &self.twiddle_buf,
        );
        let mega_in_to_work = self.create_mega_bg(
            mega_params_buf,
            in_buf,
            luma_packed_buf,
            luma_a_buf,
            work_buf,
            pairs_buf,
            fft_out_buf,
        );
        let mega_in_to_out = self.create_mega_bg(
            mega_params_buf,
            in_buf,
            luma_packed_buf,
            luma_a_buf,
            out_buf,
            pairs_buf,
            fft_out_buf,
        );
        let mega_work_to_out = self.create_mega_bg(
            mega_params_buf,
            work_buf,
            luma_packed_buf,
            luma_a_buf,
            out_buf,
            pairs_buf,
            fft_out_buf,
        );
        let mega_out_to_work = self.create_mega_bg(
            mega_params_buf,
            out_buf,
            luma_packed_buf,
            luma_a_buf,
            work_buf,
            pairs_buf,
            fft_out_buf,
        );
        let enh_in_to_work =
            self.create_enhance_bg(enh_params_buf, in_buf, luma_a_buf, luma_b_buf, work_buf);
        let enh_in_to_out =
            self.create_enhance_bg(enh_params_buf, in_buf, luma_a_buf, luma_b_buf, out_buf);
        let enh_work_to_out =
            self.create_enhance_bg(enh_params_buf, work_buf, luma_a_buf, luma_b_buf, out_buf);
        let enh_out_to_work =
            self.create_enhance_bg(enh_params_buf, out_buf, luma_a_buf, luma_b_buf, work_buf);
        (
            fft_bg,
            mega_in_to_work,
            mega_in_to_out,
            mega_work_to_out,
            mega_out_to_work,
            enh_in_to_work,
            enh_in_to_out,
            enh_work_to_out,
            enh_out_to_work,
        )
    }

    fn mega_in_usage(&self) -> wgpu::BufferUsages {
        if self.unified_memory {
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::MAP_WRITE
        } else {
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST
        }
    }

    fn mega_out_usage(&self) -> wgpu::BufferUsages {
        if self.unified_memory {
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::MAP_READ
        } else {
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC
        }
    }

    pub(super) fn create_mega_slot(&self) -> MegaGpuSlot {
        let d = &self.device;
        let mk = |label, size: usize, usage| {
            d.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: size as u64,
                usage,
                mapped_at_creation: false,
            })
        };
        let u_usage = wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST;
        let priv_s = wgpu::BufferUsages::STORAGE;
        let rgb_cap = 8 * 1024 * 1024;
        let luma_cap = 10 * 1024 * 1024;
        let mega_params_buf = mk(
            "mega-params",
            std::mem::size_of::<GpuMegaUniforms>(),
            u_usage,
        );
        let fft_params_buf = mk("mega-fft-params", std::mem::size_of::<FftParams>(), u_usage);
        let pairs_buf = mk(
            "mega-pairs",
            (MAX_BATCH_PAIRS * std::mem::size_of::<TilePair>()).max(1024),
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        );
        let enh_params_buf = mk(
            "mega-enh-params",
            std::mem::size_of::<GpuEnhanceUniforms>(),
            u_usage,
        );
        let in_buf = d.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mega-in"),
            size: rgb_cap as u64,
            usage: self.mega_in_usage(),
            mapped_at_creation: self.unified_memory,
        });
        let work_buf = mk("mega-work", rgb_cap, priv_s);
        let out_buf = mk("mega-out", rgb_cap, self.mega_out_usage());
        let luma_packed_buf = mk(
            "mega-luma-packed",
            (luma_cap / 4).max(2 * 1024 * 1024),
            priv_s,
        );
        let luma_a_buf = mk("mega-luma-a", luma_cap, priv_s);
        let luma_b_buf = mk("mega-luma-b", (luma_cap / 4).max(2 * 1024 * 1024), priv_s);
        let fft_buf_a = mk(
            "mega-fft-a",
            MAX_BATCH_PAIRS * FFT_TILE * FFT_TILE * 8,
            priv_s,
        );
        let fft_buf_b = mk(
            "mega-fft-b",
            MAX_BATCH_PAIRS * FFT_STRIDE * FFT_TILE * 8,
            priv_s,
        );
        let fft_out_buf = mk(
            "mega-fft-out",
            MAX_BATCH_PAIRS * 2 * TILE_OUT_U32S * 4,
            priv_s,
        );
        let staging_buf = (!self.unified_memory).then(|| {
            mk(
                "mega-staging",
                rgb_cap,
                wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            )
        });
        let bgs = self.make_slot_bind_groups(
            &mega_params_buf,
            &fft_params_buf,
            &pairs_buf,
            &enh_params_buf,
            &in_buf,
            &work_buf,
            &out_buf,
            &luma_packed_buf,
            &luma_a_buf,
            &luma_b_buf,
            &fft_buf_a,
            &fft_buf_b,
            &fft_out_buf,
        );
        MegaGpuSlot {
            mega_params_buf,
            fft_params_buf,
            pairs_buf,
            enh_params_buf,
            in_buf,
            work_buf,
            out_buf,
            luma_packed_buf,
            luma_a_buf,
            luma_b_buf,
            fft_buf_a,
            fft_buf_b,
            fft_out_buf,
            staging_buf,
            in_mapped: self.unified_memory,
            rgb_cap,
            luma_cap,
            fft_bg: bgs.0,
            mega_in_to_work: bgs.1,
            mega_in_to_out: bgs.2,
            mega_work_to_out: bgs.3,
            mega_out_to_work: bgs.4,
            enh_in_to_work: bgs.5,
            enh_in_to_out: bgs.6,
            enh_work_to_out: bgs.7,
            enh_out_to_work: bgs.8,
        }
    }

    pub(super) fn ensure_mega_capacity(
        &self,
        slot: &mut MegaGpuSlot,
        rgb_needed: usize,
        luma_needed: usize,
    ) -> bool {
        if rgb_needed > self.max_src_bytes || luma_needed > self.max_src_bytes {
            return false;
        }
        let d = &self.device;
        let priv_s = wgpu::BufferUsages::STORAGE;
        let mut rebuild = false;
        if rgb_needed > slot.rgb_cap {
            let cap = rgb_needed
                .next_power_of_two()
                .min(self.max_src_bytes)
                .max(rgb_needed);
            slot.in_buf = d.create_buffer(&wgpu::BufferDescriptor {
                label: Some("mega-in"),
                size: cap as u64,
                usage: self.mega_in_usage(),
                mapped_at_creation: self.unified_memory,
            });
            slot.in_mapped = self.unified_memory;
            slot.work_buf = d.create_buffer(&wgpu::BufferDescriptor {
                label: Some("mega-work"),
                size: cap as u64,
                usage: priv_s,
                mapped_at_creation: false,
            });
            slot.out_buf = d.create_buffer(&wgpu::BufferDescriptor {
                label: Some("mega-out"),
                size: cap as u64,
                usage: self.mega_out_usage(),
                mapped_at_creation: false,
            });
            slot.staging_buf = (!self.unified_memory).then(|| {
                d.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("mega-staging"),
                    size: cap as u64,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            });
            slot.rgb_cap = cap;
            rebuild = true;
        }
        if luma_needed > slot.luma_cap {
            let cap = luma_needed
                .next_power_of_two()
                .min(self.max_src_bytes)
                .max(luma_needed);
            slot.luma_packed_buf = d.create_buffer(&wgpu::BufferDescriptor {
                label: Some("mega-luma-packed"),
                size: (cap / 4).max(2 * 1024 * 1024) as u64,
                usage: priv_s,
                mapped_at_creation: false,
            });
            slot.luma_a_buf = d.create_buffer(&wgpu::BufferDescriptor {
                label: Some("mega-luma-a"),
                size: cap as u64,
                usage: priv_s,
                mapped_at_creation: false,
            });
            slot.luma_b_buf = d.create_buffer(&wgpu::BufferDescriptor {
                label: Some("mega-luma-b"),
                size: (cap / 4).max(2 * 1024 * 1024) as u64,
                usage: priv_s,
                mapped_at_creation: false,
            });
            slot.luma_cap = cap;
            rebuild = true;
        }
        if rebuild {
            let bgs = self.make_slot_bind_groups(
                &slot.mega_params_buf,
                &slot.fft_params_buf,
                &slot.pairs_buf,
                &slot.enh_params_buf,
                &slot.in_buf,
                &slot.work_buf,
                &slot.out_buf,
                &slot.luma_packed_buf,
                &slot.luma_a_buf,
                &slot.luma_b_buf,
                &slot.fft_buf_a,
                &slot.fft_buf_b,
                &slot.fft_out_buf,
            );
            slot.fft_bg = bgs.0;
            slot.mega_in_to_work = bgs.1;
            slot.mega_in_to_out = bgs.2;
            slot.mega_work_to_out = bgs.3;
            slot.mega_out_to_work = bgs.4;
            slot.enh_in_to_work = bgs.5;
            slot.enh_in_to_out = bgs.6;
            slot.enh_work_to_out = bgs.7;
            slot.enh_out_to_work = bgs.8;
        }
        true
    }

    /// Upload `src` into `slot.in_buf`, writing straight into pre-mapped UMA memory with zero
    /// `map_async` and zero `device.poll` lock contention whenever `slot.in_mapped` is active.
    pub(super) fn upload_slot_in(&self, slot: &mut MegaGpuSlot, src: &[u8]) -> bool {
        let aligned = (src.len() + 3) & !3;
        if aligned == 0 {
            return true;
        }
        if self.unified_memory && slot.in_mapped {
            {
                let mut mapped = slot.in_buf.slice(..aligned as u64).get_mapped_range_mut();
                mapped.slice(..src.len()).copy_from_slice(src);
                if aligned > src.len() {
                    mapped.slice(src.len()..aligned).fill(0);
                }
            }
            slot.in_buf.unmap();
            slot.in_mapped = false;
            return true;
        }
        self.upload_bytes_to_buf(&slot.in_buf, src)
    }
}
