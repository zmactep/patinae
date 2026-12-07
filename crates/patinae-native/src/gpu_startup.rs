//! Native host configuration and diagnostics for renderer startup decisions.

use patinae_render::{
    select_render_memory_policy, NativeGpuMemoryBudget, RenderMemoryPolicy, RenderMemoryProfile,
    RenderMemorySelectionInput,
};

/// Applies the host override and logs the selector's evidence without reinterpreting it.
pub(crate) fn memory_policy(
    adapter: &wgpu::AdapterInfo,
    limits: &wgpu::Limits,
    budget: Option<NativeGpuMemoryBudget>,
    phase: &str,
) -> RenderMemoryPolicy {
    const ENV_PROFILE: &str = "PATINAE_RENDER_MEMORY_PROFILE";
    let override_profile = std::env::var(ENV_PROFILE).ok().and_then(|value| {
        match value.parse::<RenderMemoryProfile>() {
            Ok(profile) => Some(profile),
            Err(error) => {
                log::warn!("ignoring invalid {ENV_PROFILE}={value:?}: {error}");
                None
            }
        }
    });
    let selection = select_render_memory_policy(
        RenderMemorySelectionInput::from_wgpu(adapter, limits, false),
        budget,
        override_profile,
    );
    log::debug!(
        "render memory selection: phase={phase} adapter={} backend={:?} profile={} reason={:?} max_buffer_size={} max_storage_buffer_binding_size={} native_headroom={:?}",
        adapter.name, adapter.backend, selection.policy.profile, selection.reason,
        limits.max_buffer_size, limits.max_storage_buffer_binding_size, selection.headroom,
    );
    selection.policy
}

pub const POWER_PREFERENCE: wgpu::PowerPreference = wgpu::PowerPreference::HighPerformance;

pub fn patinae_wgpu_backends(
    env_backends: Option<wgpu::Backends>,
    is_windows: bool,
) -> wgpu::Backends {
    let backends = if is_windows {
        env_backends.unwrap_or(wgpu::Backends::DX12)
    } else {
        env_backends.unwrap_or_default()
    };
    backends & !wgpu::Backends::GL
}

fn no_hardware_wgpu_adapter_error(
    backends: wgpu::Backends,
    selected_cpu_adapter: Option<&wgpu::AdapterInfo>,
) -> std::io::Error {
    let selected = selected_cpu_adapter
        .map(|info| format!("; selected adapter was {} ({:?})", info.name, info.backend))
        .unwrap_or_default();
    std::io::Error::other(format!(
        "No hardware-accelerated WGPU adapter is available for {backends:?}{selected}. \
         CPU/WARP/llvmpipe software rendering is disabled."
    ))
}

pub fn instance(backends: wgpu::Backends) -> wgpu::Instance {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
    descriptor.backends = backends;
    pollster::block_on(wgpu::util::new_instance_with_webgpu_detection(descriptor))
}

/// Matches the case-insensitive substring supplied through `WGPU_ADAPTER_NAME`.
pub fn adapter_name_matches(info: &wgpu::AdapterInfo, requested: &str) -> bool {
    info.name.to_lowercase().contains(&requested.to_lowercase())
}

/// Select a hardware adapter without requiring a window surface.
pub fn select_adapter(
) -> Result<(wgpu::Instance, wgpu::Adapter, RenderMemoryPolicy), Box<dyn std::error::Error>> {
    let backends = patinae_wgpu_backends(wgpu::Backends::from_env(), cfg!(target_os = "windows"));
    if backends.is_empty() {
        return Err("No GPU adapter can be selected: WGPU_BACKEND enables no supported native backend (OpenGL is disabled)".into());
    }
    let instance = instance(backends);
    let adapter = if let Ok(name) = std::env::var("WGPU_ADAPTER_NAME") {
        // wgpu's environment helper panics if the named adapter is missing.
        pollster::block_on(instance.enumerate_adapters(backends))
            .into_iter()
            .find(|adapter| adapter_name_matches(&adapter.get_info(), &name))
            .ok_or_else(|| {
                format!("No GPU adapter matches WGPU_ADAPTER_NAME={name:?} for {backends:?}")
            })?
    } else {
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: POWER_PREFERENCE,
            compatible_surface: None,
            ..Default::default()
        }))?
    };
    let adapter_info = adapter.get_info();
    if adapter_info.device_type == wgpu::DeviceType::Cpu {
        return Err(no_hardware_wgpu_adapter_error(backends, Some(&adapter_info)).into());
    }
    let memory = memory_policy(
        &adapter_info,
        &adapter.limits(),
        patinae_render::adapter_memory_budget(&adapter),
        "provisional-adapter",
    );
    Ok((instance, adapter, memory))
}

pub fn optional_device_features() -> wgpu::Features {
    // Windows desktop requests the baseline device; its surface adapter is
    // selected later by Slint. Offscreen sessions use that same feature set.
    if cfg!(target_os = "windows") {
        wgpu::Features::empty()
    } else {
        wgpu::Features::BUFFER_BINDING_ARRAY
            | wgpu::Features::STORAGE_RESOURCE_BINDING_ARRAY
            | wgpu::Features::TIMESTAMP_QUERY
    }
}

pub fn request_device(
    adapter: &wgpu::Adapter,
    memory_policy: RenderMemoryPolicy,
) -> Result<(wgpu::Device, wgpu::Queue), Box<dyn std::error::Error>> {
    let adapter_limits = adapter.limits();
    // The Windows window host uses Slint's surface-selected device and memory-usage hint.
    let memory_hints = if cfg!(target_os = "windows") {
        wgpu::MemoryHints::MemoryUsage
    } else {
        memory_policy.wgpu_memory_hints()
    };
    let required_features = optional_device_features() & adapter.features();
    let required_limits = patinae_render::required_device_limits(&adapter_limits)?;
    log::debug!(
        "wgpu limits: adapter max_storage_buffer_binding_size={} max_buffer_size={}; \
         requested max_storage_buffer_binding_size={} max_buffer_size={} \
         max_storage_buffers_per_shader_stage={}",
        adapter_limits.max_storage_buffer_binding_size,
        adapter_limits.max_buffer_size,
        required_limits.max_storage_buffer_binding_size,
        required_limits.max_buffer_size,
        required_limits.max_storage_buffers_per_shader_stage,
    );
    log::debug!(
        "wgpu optional features: buffer_binding_array={} storage_resource_binding_array={} timestamp_query={}",
        required_features.contains(wgpu::Features::BUFFER_BINDING_ARRAY),
        required_features.contains(wgpu::Features::STORAGE_RESOURCE_BINDING_ARRAY),
        required_features.contains(wgpu::Features::TIMESTAMP_QUERY),
    );
    log::debug!(
        "render memory profile: profile={} allocation_budget={:?} memory_hints={:?}",
        memory_policy.profile,
        memory_policy.budget_bytes,
        memory_hints
    );

    let descriptor = wgpu::DeviceDescriptor {
        required_limits,
        required_features,
        memory_hints,
        ..Default::default()
    };
    Ok(pollster::block_on(adapter.request_device(&descriptor))?)
}

/// A running script may already have side effects, so device creation here
/// uses its existing allocator configuration throughout the session.
pub(crate) fn offscreen_device() -> Result<(wgpu::Device, wgpu::Queue), Box<dyn std::error::Error>>
{
    let (_instance, adapter, memory) = select_adapter()?;
    request_device(&adapter, memory)
}

#[test]
fn wgpu_windows_default_backend_prefers_dx12() {
    let backends = patinae_wgpu_backends(None, true);

    assert_eq!(backends, wgpu::Backends::DX12);
}

#[test]
fn wgpu_windows_backend_env_is_respected_without_gl() {
    let backends = patinae_wgpu_backends(Some(wgpu::Backends::VULKAN | wgpu::Backends::GL), true);

    assert_eq!(backends, wgpu::Backends::VULKAN);
}

#[test]
fn wgpu_non_windows_default_backend_keeps_wgpu_default_without_gl() {
    let backends = patinae_wgpu_backends(None, false);

    assert_eq!(backends, wgpu::Backends::default() & !wgpu::Backends::GL);
}

#[test]
fn wgpu_no_hardware_adapter_error_disables_cpu_fallbacks() {
    let err = no_hardware_wgpu_adapter_error(wgpu::Backends::DX12, None);
    let message = err.to_string();

    assert!(message.contains("No hardware-accelerated WGPU adapter"));
    assert!(message.contains("CPU/WARP/llvmpipe software rendering is disabled"));
}
