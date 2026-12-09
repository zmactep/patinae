//! Gpu config for the native application.

use super::*;

#[cfg(any(target_os = "windows", test))]
pub(super) fn patinae_wgpu_settings() -> slint::wgpu_30::WGPUSettings {
    let mut settings = slint::wgpu_30::WGPUSettings::default();
    settings.power_preference = patinae_native::gpu_startup::POWER_PREFERENCE;
    settings.backends = patinae_native::gpu_startup::patinae_wgpu_backends(
        slint::wgpu_30::wgpu::Backends::from_env(),
        cfg!(target_os = "windows"),
    );
    settings.device_required_limits = slint::wgpu_30::wgpu::Limits::default();
    settings
        .device_required_limits
        .max_storage_buffers_per_shader_stage = RENDER_COMPUTE_STORAGE_BUFFERS_PER_STAGE;
    settings
}

#[cfg(target_os = "windows")]
pub(super) fn patinae_wgpu_configuration(
) -> Result<slint::wgpu_30::WGPUConfiguration, Box<dyn std::error::Error>> {
    let mut settings = patinae_wgpu_settings();
    // Slint's automatic path selects the adapter after creating the window
    // surface. On Windows this avoids choosing a headless-incompatible adapter
    // before winit has a surface, while still giving Patinae native compute and
    // storage-buffer limits.
    if std::env::var_os("SLINT_WGPU_CPU").is_some() {
        return Err(cpu_wgpu_adapter_error().into());
    }

    settings.device_required_features = patinae_native::gpu_startup::optional_device_features();
    settings.device_required_limits = patinae_windows_required_limits(&settings)?;
    log_windows_wgpu_limits("wgpu Windows configuration", &settings);

    log::info!("wgpu Windows automatic configuration: hardware adapter preflight succeeded");
    Ok(slint::wgpu_30::WGPUConfiguration::Automatic(settings))
}

#[cfg(not(target_os = "windows"))]
pub(super) fn patinae_wgpu_configuration(
) -> Result<slint::wgpu_30::WGPUConfiguration, Box<dyn std::error::Error>> {
    let (instance, adapter, memory) = patinae_native::gpu_startup::select_adapter()?;
    log_selected_gpu(&adapter.get_info());
    crate::allocator_startup::apply(memory.profile)?;
    if let Some(notice) = crate::allocator_startup::restart_notice(memory.profile) {
        log::info!("{notice}");
    }
    let (device, queue) = patinae_native::gpu_startup::request_device(&adapter, memory)?;

    Ok(slint::wgpu_30::WGPUConfiguration::Manual {
        instance,
        adapter,
        device,
        queue,
    })
}

#[cfg(target_os = "windows")]
pub(super) fn log_windows_wgpu_limits(prefix: &str, settings: &slint::wgpu_30::WGPUSettings) {
    log::info!(
        "{prefix}: backends={:?} requested max_storage_buffer_binding_size={} \
         max_buffer_size={} max_storage_buffers_per_shader_stage={}",
        settings.backends,
        settings
            .device_required_limits
            .max_storage_buffer_binding_size,
        settings.device_required_limits.max_buffer_size,
        settings
            .device_required_limits
            .max_storage_buffers_per_shader_stage,
    );
}

#[cfg(target_os = "windows")]
fn patinae_windows_required_limits(
    settings: &slint::wgpu_30::WGPUSettings,
) -> Result<slint::wgpu_30::wgpu::Limits, Box<dyn std::error::Error>> {
    let instance = patinae_native::gpu_startup::instance(settings.backends);
    let adapters = pollster::block_on(instance.enumerate_adapters(settings.backends));
    let mut candidates = Vec::with_capacity(adapters.len());
    for adapter in &adapters {
        let info = adapter.get_info();
        let limits = adapter.limits();
        log::info!(
            "wgpu Windows adapter preflight: name={} backend={:?} type={:?} max_buffer_size={} max_storage_buffer_binding_size={} max_storage_buffers_per_shader_stage={}",
            info.name,
            info.backend,
            info.device_type,
            limits.max_buffer_size,
            limits.max_storage_buffer_binding_size,
            limits.max_storage_buffers_per_shader_stage,
        );
        candidates.push((info, limits));
    }
    let desired_name = std::env::var("WGPU_ADAPTER_NAME").ok();
    let limits = windows_candidate_limits(&candidates, desired_name.as_deref())?;
    for (info, candidate) in &candidates {
        if info.device_type != slint::wgpu_30::wgpu::DeviceType::Cpu
            && desired_name
                .as_deref()
                .is_none_or(|name| patinae_native::gpu_startup::adapter_name_matches(info, name))
            && (candidate.max_buffer_size > limits.max_buffer_size
                || candidate.max_storage_buffer_binding_size
                    > limits.max_storage_buffer_binding_size)
        {
            log::info!("wgpu Windows candidate {} has higher limits than the shared request; Patinae targets and the weakest matching hardware candidate cap the request", info.name);
        }
    }
    log::info!("wgpu Windows shared candidate limits: max_buffer_size={} max_storage_buffer_binding_size={}; automatic surface-compatible adapter selection retained", limits.max_buffer_size, limits.max_storage_buffer_binding_size);
    Ok(limits)
}

/// Negotiate limits before Slint selects a surface-compatible hardware adapter.
#[cfg(any(target_os = "windows", test))]
pub(super) fn windows_candidate_limits(
    candidates: &[(
        slint::wgpu_30::wgpu::AdapterInfo,
        slint::wgpu_30::wgpu::Limits,
    )],
    desired_name: Option<&str>,
) -> Result<slint::wgpu_30::wgpu::Limits, String> {
    use slint::wgpu_30::wgpu::{DeviceType, Limits};
    let mut common: Option<Limits> = None;
    for (info, limits) in candidates {
        if desired_name
            .is_some_and(|name| !patinae_native::gpu_startup::adapter_name_matches(info, name))
        {
            continue;
        }
        if info.device_type == DeviceType::Cpu {
            // Slint's name override can select a CPU before a similarly named GPU.
            if desired_name.is_some() {
                return Err(format!(
                    "WGPU_ADAPTER_NAME matches CPU adapter {}; select a hardware GPU",
                    info.name
                ));
            }
            continue;
        }
        let candidate = required_device_limits(limits).map_err(|error| {
            format!(
                "GPU candidate {}: {error}. Select a compatible GPU with WGPU_ADAPTER_NAME",
                info.name
            )
        })?;
        match &mut common {
            None => common = Some(candidate),
            Some(required) => {
                required.max_buffer_size = required.max_buffer_size.min(candidate.max_buffer_size);
                required.max_storage_buffer_binding_size = required
                    .max_storage_buffer_binding_size
                    .min(candidate.max_storage_buffer_binding_size);
                required.max_texture_dimension_1d = required
                    .max_texture_dimension_1d
                    .min(candidate.max_texture_dimension_1d);
                required.max_texture_dimension_2d = required
                    .max_texture_dimension_2d
                    .min(candidate.max_texture_dimension_2d);
                required.max_texture_dimension_3d = required
                    .max_texture_dimension_3d
                    .min(candidate.max_texture_dimension_3d);
            }
        }
    }
    common.ok_or_else(|| format!("No hardware GPU matches the enabled WGPU backends and WGPU_ADAPTER_NAME={desired_name:?}"))
}

#[cfg(test)]
mod windows_tests {
    use super::*;
    use slint::wgpu_30::wgpu::{AdapterInfo, Backend, DeviceType, Limits};

    fn candidate(
        name: &str,
        device_type: DeviceType,
        buffer: u64,
        storage: u64,
    ) -> (AdapterInfo, Limits) {
        (
            AdapterInfo {
                name: name.into(),
                ..AdapterInfo::new(device_type, Backend::Dx12)
            },
            Limits {
                max_buffer_size: buffer,
                max_storage_buffer_binding_size: storage,
                max_storage_buffers_per_shader_stage: RENDER_COMPUTE_STORAGE_BUFFERS_PER_STAGE,
                ..Default::default()
            },
        )
    }

    #[test]
    fn dx12_candidates_request_native_limits_without_cpu_restriction() {
        let candidates = [
            candidate(
                "RTX 5070 Ti",
                DeviceType::DiscreteGpu,
                i32::MAX as u64,
                i32::MAX as u64,
            ),
            candidate(
                "AMD Radeon",
                DeviceType::IntegratedGpu,
                i32::MAX as u64,
                i32::MAX as u64,
            ),
            candidate(
                "Microsoft Basic Render Driver",
                DeviceType::Cpu,
                256 << 20,
                128 << 20,
            ),
        ];
        let limits = windows_candidate_limits(&candidates, None).unwrap();
        assert_eq!(limits.max_buffer_size, i32::MAX as u64);
        assert_eq!(limits.max_storage_buffer_binding_size, i32::MAX as u64);
        assert_eq!(
            limits.max_storage_buffers_per_shader_stage,
            RENDER_COMPUTE_STORAGE_BUFFERS_PER_STAGE
        );
    }

    #[test]
    fn mixed_candidates_use_common_limits_and_respect_name_override() {
        let mut high = candidate("RTX", DeviceType::DiscreteGpu, 8 << 30, 4 << 30);
        high.0.backend = Backend::Vulkan;
        let candidates = [
            high,
            candidate("Intel", DeviceType::IntegratedGpu, 1 << 30, 512 << 20),
        ];
        let limits = windows_candidate_limits(&candidates, None).unwrap();
        assert_eq!(limits.max_buffer_size, 1 << 30);
        assert_eq!(limits.max_storage_buffer_binding_size, 512 << 20);
        let selected = windows_candidate_limits(&candidates, Some("tX")).unwrap();
        assert_eq!(
            selected.max_buffer_size,
            patinae_render::DEVICE_BUFFER_TARGET_BYTES
        );
        assert_eq!(
            selected.max_storage_buffer_binding_size,
            patinae_render::DEVICE_STORAGE_BINDING_TARGET_BYTES
        );
        assert!(windows_candidate_limits(&candidates, Some("missing")).is_err());
    }

    #[test]
    fn missing_hardware_or_compute_support_is_reported_before_window_creation() {
        assert!(windows_candidate_limits(&[], None).is_err());
        let cpu = candidate("CPU", DeviceType::Cpu, 1 << 30, 512 << 20);
        assert!(windows_candidate_limits(std::slice::from_ref(&cpu), None).is_err());
        assert!(windows_candidate_limits(&[cpu], Some("CPU")).is_err());
        let mut low = candidate("GPU", DeviceType::IntegratedGpu, 1 << 30, 512 << 20);
        low.1.max_storage_buffers_per_shader_stage = RENDER_COMPUTE_STORAGE_BUFFERS_PER_STAGE - 1;
        assert!(windows_candidate_limits(&[low], None)
            .unwrap_err()
            .contains(&format!(
                "requires {RENDER_COMPUTE_STORAGE_BUFFERS_PER_STAGE}"
            )));
    }
}

#[cfg(test)]
use patinae_render::{
    gib_to_bytes, mib_to_bytes, DEVICE_BUFFER_TARGET_BYTES, DEVICE_STORAGE_BINDING_TARGET_BYTES,
};

#[cfg(test)]
fn adapter_limits(
    max_buffer_size: u64,
    max_storage_buffer_binding_size: u64,
) -> slint::wgpu_30::wgpu::Limits {
    slint::wgpu_30::wgpu::Limits {
        max_buffer_size,
        max_storage_buffer_binding_size,
        max_storage_buffers_per_shader_stage: 10,
        max_texture_dimension_1d: 16_384,
        max_texture_dimension_2d: 32_768,
        max_texture_dimension_3d: 2_048,
        ..slint::wgpu_30::wgpu::Limits::default()
    }
}

#[test]
fn wgpu_settings_requests_compute_capable_limits() {
    let settings = patinae_wgpu_settings();
    let limits = settings.device_required_limits;

    assert!(limits.max_compute_workgroups_per_dimension > 0);
    assert!(limits.max_compute_workgroup_size_x >= 64);
    assert!(limits.max_compute_invocations_per_workgroup >= 64);
    assert!(limits.max_storage_buffer_binding_size > 0);
    assert!(limits.max_storage_textures_per_shader_stage > 0);
}

#[test]
fn wgpu_required_limits_clamp_to_intel_storage_limit() {
    let adapter_limits = adapter_limits(DEVICE_BUFFER_TARGET_BYTES, gib_to_bytes(1) - 4);

    let required = required_device_limits(&adapter_limits).unwrap();

    assert_eq!(required.max_storage_buffer_binding_size, 1_073_741_820);
    assert!(
        required.max_storage_buffer_binding_size <= adapter_limits.max_storage_buffer_binding_size
    );
}

#[test]
fn wgpu_required_limits_preserve_high_end_target() {
    let adapter_limits = adapter_limits(gib_to_bytes(8), u64::MAX);

    let required = required_device_limits(&adapter_limits).unwrap();

    assert_eq!(required.max_buffer_size, DEVICE_BUFFER_TARGET_BYTES);
    assert_eq!(
        required.max_storage_buffer_binding_size,
        DEVICE_STORAGE_BINDING_TARGET_BYTES
    );
}

#[test]
fn wgpu_required_limits_use_adapter_resolution_limits() {
    let adapter_buffer_size = mib_to_bytes(512);
    let adapter_storage_binding_size = mib_to_bytes(512);
    let adapter_limits = adapter_limits(adapter_buffer_size, adapter_storage_binding_size);

    let required = required_device_limits(&adapter_limits).unwrap();

    assert_eq!(required.max_buffer_size, adapter_buffer_size);
    assert_eq!(
        required.max_storage_buffer_binding_size,
        adapter_storage_binding_size
    );
    assert_eq!(required.max_texture_dimension_1d, 16_384);
    assert_eq!(required.max_texture_dimension_2d, 32_768);
    assert_eq!(required.max_texture_dimension_3d, 2_048);
}
