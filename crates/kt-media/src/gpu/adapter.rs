//! Multi-adapter hardware GPU selection for headless `wgpu` compute (Metal, DX12, Vulkan, GLES).
//!
//! On Linux (especially multi-GPU laptops and AppImages with Mesa/NVIDIA/llvmpipe), enumerating
//! every adapter, skipping CPU software renderers, sorting native compute backends first, and
//! trying each candidate in order avoids silently failing when a single default adapter is
//! software (`llvmpipe`), powered down, or has stricter buffer alignment limits.

use super::{
    MAX_GPU_SRC_BYTES,
    shader::{FFT_TILE, MAX_BATCH_PAIRS},
};

pub(super) struct SelectedComputeDevice {
    pub adapter_info: wgpu::AdapterInfo,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub max_src_bytes: usize,
    pub supports_cache: bool,
    pub unified_memory: bool,
}

fn backend_rank(backend: wgpu::Backend) -> u8 {
    match backend {
        wgpu::Backend::Metal | wgpu::Backend::Vulkan | wgpu::Backend::Dx12 => 0,
        wgpu::Backend::Gl => 1,
        _ => 2,
    }
}

fn device_type_rank(device_type: wgpu::DeviceType) -> u8 {
    match device_type {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Other => 3,
        wgpu::DeviceType::Cpu => 4,
    }
}

pub(super) fn adapter_priority_key(info: &wgpu::AdapterInfo) -> (u8, u8) {
    (
        backend_rank(info.backend),
        device_type_rank(info.device_type),
    )
}

fn meets_compute_limits(lim: &wgpu::Limits, min_buf: u64) -> bool {
    lim.max_compute_workgroup_size_x >= 256
        && lim.max_compute_workgroup_size_y >= 16
        && lim.max_compute_invocations_per_workgroup >= 256
        && lim.max_compute_workgroups_per_dimension >= 256
        && lim.max_compute_workgroup_storage_size >= 8192
        && lim.max_storage_buffers_per_shader_stage >= 7
        && lim.max_storage_buffer_binding_size >= min_buf
        && lim.max_buffer_size >= min_buf
}

pub(super) fn select_compute_device() -> Option<SelectedComputeDevice> {
    let backends =
        wgpu::Backends::from_env().unwrap_or(wgpu::Backends::PRIMARY | wgpu::Backends::GL);
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = backends;
    let instance = wgpu::Instance::new(desc);

    let mut adapters: Vec<_> = smol::block_on(instance.enumerate_adapters(backends))
        .into_iter()
        .filter(|adapter| adapter.get_info().device_type != wgpu::DeviceType::Cpu)
        .collect();
    adapters.sort_by_key(|adapter| adapter_priority_key(&adapter.get_info()));

    let min_buf = (MAX_BATCH_PAIRS * FFT_TILE * FFT_TILE * 8) as u64;
    for adapter in adapters {
        let adapter_info = adapter.get_info();
        let lim = adapter.limits();
        if !meets_compute_limits(&lim, min_buf) {
            continue;
        }

        let max_src_bytes = (MAX_GPU_SRC_BYTES as u64)
            .min(lim.max_storage_buffer_binding_size)
            .min(lim.max_buffer_size) as usize;
        let mut req = wgpu::Limits::downlevel_defaults()
            .using_resolution(lim.clone())
            .using_alignment(lim);
        req.max_storage_buffers_per_shader_stage = req.max_storage_buffers_per_shader_stage.max(7);
        req.max_storage_buffer_binding_size = max_src_bytes as u64;
        req.max_buffer_size = max_src_bytes as u64;
        req.max_compute_workgroup_size_x = req.max_compute_workgroup_size_x.max(256);
        req.max_compute_workgroup_size_y = req.max_compute_workgroup_size_y.max(16);
        req.max_compute_invocations_per_workgroup =
            req.max_compute_invocations_per_workgroup.max(256);
        req.max_compute_workgroups_per_dimension =
            req.max_compute_workgroups_per_dimension.max(256);
        req.max_compute_workgroup_storage_size = req.max_compute_workgroup_storage_size.max(8192);

        let supports_cache = adapter.features().contains(wgpu::Features::PIPELINE_CACHE);
        let unified_memory = adapter_info.device_type == wgpu::DeviceType::IntegratedGpu
            && adapter
                .features()
                .contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS);
        let mut required_features = wgpu::Features::empty();
        if supports_cache {
            required_features |= wgpu::Features::PIPELINE_CACHE;
        }
        if unified_memory {
            required_features |= wgpu::Features::MAPPABLE_PRIMARY_BUFFERS;
        }

        let Ok((device, queue)) = smol::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("kindle-thing-compute"),
            required_features,
            required_limits: req,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        })) else {
            continue;
        };

        return Some(SelectedComputeDevice {
            adapter_info,
            device,
            queue,
            max_src_bytes,
            supports_cache,
            unified_memory,
        });
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_info(backend: wgpu::Backend, device_type: wgpu::DeviceType) -> wgpu::AdapterInfo {
        wgpu::AdapterInfo {
            name: String::new(),
            vendor: 0,
            device: 0,
            device_type,
            device_pci_bus_id: String::new(),
            driver: String::new(),
            driver_info: String::new(),
            backend,
            subgroup_min_size: 4,
            subgroup_max_size: 64,
            transient_saves_memory: false,
        }
    }

    #[test]
    fn ranks_native_hardware_gpus_before_gl_and_cpu() {
        let vk_discrete = fake_info(wgpu::Backend::Vulkan, wgpu::DeviceType::DiscreteGpu);
        let vk_igpu = fake_info(wgpu::Backend::Vulkan, wgpu::DeviceType::IntegratedGpu);
        let gl_discrete = fake_info(wgpu::Backend::Gl, wgpu::DeviceType::DiscreteGpu);
        let vk_cpu = fake_info(wgpu::Backend::Vulkan, wgpu::DeviceType::Cpu);

        assert!(adapter_priority_key(&vk_discrete) < adapter_priority_key(&vk_igpu));
        assert!(adapter_priority_key(&vk_igpu) < adapter_priority_key(&gl_discrete));
        assert!(adapter_priority_key(&vk_igpu) < adapter_priority_key(&vk_cpu));
    }
}
