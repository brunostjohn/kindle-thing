//! Cross-platform `wgpu` + WGSL GPU compute accelerator (Metal on macOS, DX12/Vulkan on Windows,
//! Vulkan on Linux) with automatic, silent SIMD CPU fallback when no GPU adapter is available.
//!
//! Accelerates:
//! - Hardware separable linear-light resizing (`CatmullRom` / `Lanczos3`, RGB & Grayscale)
//! - Single-submission fused comic post-processing: Rainbow 2D Radix-4 FFT + Half-Res Clarity
//!   + Oklab Kaleido 3 + Vintage Paper WB + Gamma + 3×3 Unsharp Mask (RGB & Grayscale)

mod adapter;
mod cache;
mod enhance_shader;
mod fft_screentone_shader;
mod init;
mod kaleido_opt_shader;
mod luma_polish_shader;
mod mega_dispatch;
mod mega_extra;
mod mega_shader;
mod mega_slot;
mod palette_shader;
mod resize_shader;
mod resize_slot;
mod screentone_shader;
mod shader;
mod slot;
mod upscale_dispatch;
mod upscale_shader;

pub use mega_extra::try_postprocess_luma_full_gpu;
pub use palette_shader::try_palette_map_rgb_gpu;
pub use screentone_shader::{
    try_prefilter_screentones_gray_gpu, try_prefilter_screentones_rgb_gpu,
};
pub use upscale_dispatch::{
    try_deblock_8x8_gray_gpu, try_deblock_8x8_rgb_gpu, try_edi_tighten_gray_gpu,
    try_edi_tighten_rgb_gpu,
};

use crate::filters::clarity::RgbEnhanceParams;
use image::{GrayImage, RgbImage};
use mega_slot::MegaGpuSlot;
use pic_scale::ResamplingFunction;
use resize_slot::{ResizeGpuSlot, filter_kind_code};
use shader::FFT_HALO;
use slot::GpuSlot;
use std::{
    ops::{Deref, DerefMut},
    sync::{
        Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering as AtomicOrdering},
    },
};

/// 8 concurrent GPU slots saturate the GPU (~600 pages/sec on Apple Silicon) while cutting cold
/// VRAM & buffer allocation overhead in half; a condvar free-list hands the very next returned
/// slot immediately to any waiting worker with zero head-of-line blocking or CPU fallback.
pub(super) const MAX_GPU_SLOTS: usize = 8;

struct PoolState<T> {
    free: Vec<T>,
    in_flight: usize,
}

pub(super) struct GpuSlotPool<T> {
    state: Mutex<PoolState<T>>,
    cv: Condvar,
    max_slots: usize,
}

struct SlotLease<'a, T> {
    pool: &'a GpuSlotPool<T>,
    slot: Option<T>,
}

impl<T> Deref for SlotLease<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.slot.as_ref().expect("slot lease active")
    }
}

impl<T> DerefMut for SlotLease<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.slot.as_mut().expect("slot lease active")
    }
}

impl<T> Drop for SlotLease<'_, T> {
    fn drop(&mut self) {
        if let Ok(mut st) = self.pool.state.lock() {
            if let Some(slot) = self.slot.take() {
                st.free.push(slot);
            }
            st.in_flight = st.in_flight.saturating_sub(1);
            self.pool.cv.notify_one();
        }
    }
}

impl<T> GpuSlotPool<T> {
    pub(super) fn new(max_slots: usize) -> Self {
        Self {
            state: Mutex::new(PoolState {
                free: Vec::with_capacity(max_slots),
                in_flight: 0,
            }),
            cv: Condvar::new(),
            max_slots,
        }
    }

    fn acquire(&self, create: impl FnOnce() -> T) -> Option<SlotLease<'_, T>> {
        let mut st = self.state.lock().ok()?;
        loop {
            if let Some(slot) = st.free.pop() {
                st.in_flight += 1;
                return Some(SlotLease {
                    pool: self,
                    slot: Some(slot),
                });
            }
            if st.in_flight < self.max_slots {
                st.in_flight += 1;
                drop(st);
                let mut lease = SlotLease {
                    pool: self,
                    slot: None,
                };
                lease.slot = Some(create());
                return Some(lease);
            }
            st = self.cv.wait(st).ok()?;
        }
    }

    fn release_idle(&self) -> bool {
        if let Ok(mut st) = self.state.lock() {
            let had = !st.free.is_empty();
            st.free.clear();
            return had;
        }
        false
    }
}
const GPU_MIN_PIXELS: usize = 512 * 512;
pub(super) const GPU_ENHANCE_MIN_PIXELS: usize = 128 * 128;
const GPU_RESIZE_MIN_PIXELS: usize = 256 * 256;
pub(super) const MAX_GPU_SRC_BYTES: usize = 128 * 1024 * 1024;

struct GpuCompute {
    device: wgpu::Device,
    queue: wgpu::Queue,
    bgl: wgpu::BindGroupLayout,
    mask_buf: wgpu::Buffer,
    twiddle_buf: wgpu::Buffer,
    srgb_lut_buf: wgpu::Buffer,
    pass1: wgpu::ComputePipeline,
    pass2: wgpu::ComputePipeline,
    pass3: wgpu::ComputePipeline,
    enhance_bgl: wgpu::BindGroupLayout,
    enhance_p1_hblur: wgpu::ComputePipeline,
    enhance_p1_luma_hblur: wgpu::ComputePipeline,
    enhance_p2_vblur: wgpu::ComputePipeline,
    enhance_p3_hblur: wgpu::ComputePipeline,
    enhance_final: wgpu::ComputePipeline,
    enhance_luma_final: wgpu::ComputePipeline,
    resize_bgl: wgpu::BindGroupLayout,
    resize_h_rgb: wgpu::ComputePipeline,
    resize_v_rgb: wgpu::ComputePipeline,
    resize_v_rgb_2d: wgpu::ComputePipeline,
    resize_h_gray: wgpu::ComputePipeline,
    resize_v_gray: wgpu::ComputePipeline,
    resize_v_gray_2d: wgpu::ComputePipeline,
    mega_bgl: wgpu::BindGroupLayout,
    mega_rgb_to_luma: wgpu::ComputePipeline,
    mega_luma_init: wgpu::ComputePipeline,
    mega_scatter_tiles: wgpu::ComputePipeline,
    mega_apply_rainbow_rgb: wgpu::ComputePipeline,
    mega_pack_luma_filt: wgpu::ComputePipeline,
    mega_unsharp_rgb: wgpu::ComputePipeline,
    mega_chroma_denoise: wgpu::ComputePipeline,
    mega_equiluminant_pop: wgpu::ComputePipeline,
    extra: mega_extra::ExtraPipelines,
    max_src_bytes: usize,
    unified_memory: bool,
    slots: GpuSlotPool<GpuSlot>,
    resize_slots: GpuSlotPool<ResizeGpuSlot>,
    mega_slots: GpuSlotPool<MegaGpuSlot>,
}

static GPU_INSTANCE: OnceLock<Option<GpuCompute>> = OnceLock::new();

impl GpuCompute {
    fn get() -> Option<&'static Self> {
        GPU_INSTANCE.get_or_init(Self::try_init).as_ref()
    }

    pub(super) fn upload_bytes_to_buf(&self, buf: &wgpu::Buffer, src: &[u8]) -> bool {
        let aligned = (src.len() + 3) & !3;
        if aligned == 0 {
            return true;
        }
        if self.unified_memory {
            let slice = buf.slice(..aligned as u64);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Write, move |res| {
                let _ = tx.send(res);
            });
            let _ = self.device.poll(wgpu::PollType::Poll);
            let ready = match rx.try_recv() {
                Ok(res) => res,
                Err(_) => {
                    if self
                        .device
                        .poll(wgpu::PollType::Wait {
                            submission_index: None,
                            timeout: Some(std::time::Duration::from_secs(10)),
                        })
                        .is_err()
                    {
                        buf.unmap();
                        return false;
                    }
                    match rx.recv() {
                        Ok(res) => res,
                        Err(_) => return false,
                    }
                }
            };
            if ready.is_err() {
                return false;
            }
            {
                let mut mapped = slice.get_mapped_range_mut();
                mapped.slice(..src.len()).copy_from_slice(src);
                if aligned > src.len() {
                    mapped.slice(src.len()..aligned).fill(0);
                }
            }
            buf.unmap();
            true
        } else {
            let full = src.len() & !3;
            if full > 0 {
                self.queue.write_buffer(buf, 0, &src[..full]);
            }
            let rem = src.len() - full;
            if rem > 0 {
                let mut tail = [0u8; 4];
                tail[..rem].copy_from_slice(&src[full..]);
                self.queue.write_buffer(buf, full as u64, &tail);
            }
            true
        }
    }

    pub(super) fn readback_bytes_from_buf(
        &self,
        buf: &wgpu::Buffer,
        submission: wgpu::SubmissionIndex,
        dst: &mut [u8],
    ) -> bool {
        let copy_bytes = ((dst.len() + 3) & !3) as u64;
        let slice = buf.slice(..copy_bytes);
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
            buf.unmap();
            return false;
        }
        if !matches!(rx.recv(), Ok(Ok(()))) {
            return false;
        }
        {
            let mapped = slice.get_mapped_range();
            dst.copy_from_slice(&mapped[..dst.len()]);
        }
        buf.unmap();
        true
    }

    pub(super) fn readback_bytes_into_vec(
        &self,
        buf: &wgpu::Buffer,
        submission: wgpu::SubmissionIndex,
        len: usize,
    ) -> Option<Vec<u8>> {
        let copy_bytes = ((len + 3) & !3) as u64;
        let slice = buf.slice(..copy_bytes);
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
            buf.unmap();
            return None;
        }
        if !matches!(rx.recv(), Ok(Ok(()))) {
            return None;
        }
        let mut out = Vec::with_capacity(len);
        {
            let mapped = slice.get_mapped_range();
            out.extend_from_slice(&mapped[..len]);
        }
        buf.unmap();
        Some(out)
    }
}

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
    let Some(mut slot) = gpu.slots.acquire(|| {
        GpuCompute::create_slot(&gpu.device, &gpu.bgl, &gpu.mask_buf, &gpu.twiddle_buf)
    }) else {
        return false;
    };
    gpu.run_luma_in_slot(&mut slot, src, dst, width, height, active_tiles)
}

pub fn try_postprocess_rgb_gpu(
    rgb: &mut RgbImage,
    apply_rainbow: bool,
    enhance: RgbEnhanceParams,
    sharpen_amount: f32,
) -> bool {
    let do_sharpen = sharpen_amount.is_finite() && sharpen_amount > 0.001;
    if !apply_rainbow && enhance.is_noop() && !do_sharpen {
        return true;
    }
    let (w, h) = rgb.dimensions();
    let Some(pixels) = (w as usize).checked_mul(h as usize) else {
        return false;
    };
    if pixels < GPU_ENHANCE_MIN_PIXELS
        || rgb.as_raw().len() + 12 > MAX_GPU_SRC_BYTES
        || (apply_rainbow && ((w as usize) < FFT_HALO || (h as usize) < FFT_HALO))
    {
        return false;
    }
    let Some(gpu) = GpuCompute::get() else {
        return false;
    };
    let Some(mut slot) = gpu.mega_slots.acquire(|| gpu.create_mega_slot()) else {
        return false;
    };
    gpu.run_postprocess_rgb_in_slot(&mut slot, rgb, apply_rainbow, enhance, sharpen_amount)
}

pub fn try_postprocess_luma_gpu(
    luma: &mut [u8],
    w: u32,
    h: u32,
    apply_rainbow: bool,
    clarity_strength: f32,
) -> bool {
    let do_clarity = clarity_strength > 0.001 && w >= 32 && h >= 32;
    if !apply_rainbow && !do_clarity {
        return true;
    }
    let Some(pixels) = (w as usize).checked_mul(h as usize) else {
        return false;
    };
    if pixels < GPU_ENHANCE_MIN_PIXELS
        || luma.len() != pixels
        || pixels.saturating_mul(4) > MAX_GPU_SRC_BYTES
        || (apply_rainbow && ((w as usize) < FFT_HALO || (h as usize) < FFT_HALO))
    {
        return false;
    }
    let Some(gpu) = GpuCompute::get() else {
        return false;
    };
    let Some(mut slot) = gpu.mega_slots.acquire(|| gpu.create_mega_slot()) else {
        return false;
    };
    gpu.run_postprocess_luma_in_slot(&mut slot, luma, w, h, apply_rainbow, clarity_strength)
}

pub fn try_enhance_rgb_gpu(rgb: &mut RgbImage, params: RgbEnhanceParams) -> bool {
    try_postprocess_rgb_gpu(rgb, false, params, 0.0)
}

pub fn try_clarity_luma_gpu(luma: &mut [u8], w: u32, h: u32, strength: f32) -> bool {
    try_postprocess_luma_gpu(luma, w, h, false, strength)
}

pub fn try_resize_rgb_linear_gpu(
    src: &RgbImage,
    dst_w: u32,
    dst_h: u32,
    filter: ResamplingFunction,
) -> Option<RgbImage> {
    let filter_kind = filter_kind_code(filter)?;
    let (src_w, src_h) = src.dimensions();
    let src_px = (src_w as usize).checked_mul(src_h as usize)?;
    let dst_px = (dst_w as usize).checked_mul(dst_h as usize)?;
    if src_px.max(dst_px) < GPU_RESIZE_MIN_PIXELS {
        return None;
    }
    let gpu = GpuCompute::get()?;
    let mut slot = gpu.resize_slots.acquire(|| gpu.create_resize_slot())?;
    let raw = gpu.run_resize_in_slot(
        &mut slot,
        src.as_raw(),
        src_w,
        src_h,
        dst_w,
        dst_h,
        3,
        filter_kind,
    )?;
    RgbImage::from_raw(dst_w, dst_h, raw)
}

pub fn try_resize_gray_linear_gpu(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    filter: ResamplingFunction,
) -> Option<GrayImage> {
    let filter_kind = filter_kind_code(filter)?;
    let src_px = (src_w as usize).checked_mul(src_h as usize)?;
    let dst_px = (dst_w as usize).checked_mul(dst_h as usize)?;
    if src.len() != src_px || src_px.max(dst_px) < GPU_RESIZE_MIN_PIXELS {
        return None;
    }
    let gpu = GpuCompute::get()?;
    let mut slot = gpu.resize_slots.acquire(|| gpu.create_resize_slot())?;
    let raw = gpu.run_resize_in_slot(&mut slot, src, src_w, src_h, dst_w, dst_h, 1, filter_kind)?;
    GrayImage::from_raw(dst_w, dst_h, raw)
}

pub fn release_idle_buffers() {
    let Some(Some(gpu)) = GPU_INSTANCE.get() else {
        return;
    };
    let freed =
        gpu.slots.release_idle() | gpu.resize_slots.release_idle() | gpu.mega_slots.release_idle();
    if freed {
        let _ = gpu.device.poll(wgpu::PollType::Poll);
    }
}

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

pub fn is_gpu_compute_available() -> bool {
    GpuCompute::get().is_some()
}
