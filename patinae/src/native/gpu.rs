use patinae_render::required_device_limits;

pub(crate) fn patinae_wgpu_backends(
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

pub(crate) fn choose_adapter(
    instance: &wgpu::Instance,
    power_preference: wgpu::PowerPreference,
    backends: wgpu::Backends,
    allow_software: bool,
) -> Result<wgpu::Adapter, Box<dyn std::error::Error>> {
    let adapter = pollster::block_on(async {
        match wgpu::util::initialize_adapter_from_env(instance, None).await {
            Ok(adapter) => Ok(adapter),
            Err(_) => {
                instance
                    .request_adapter(&wgpu::RequestAdapterOptions {
                        power_preference,
                        force_fallback_adapter: false,
                        compatible_surface: None,
                        ..Default::default()
                    })
                    .await
            }
        }
    })?;
    let info = adapter.get_info();
    if info.device_type == wgpu::DeviceType::Cpu && !allow_software {
        return Err(no_hardware_wgpu_adapter_error(backends, Some(&info)).into());
    }
    Ok(adapter)
}

pub(crate) fn no_hardware_wgpu_adapter_error(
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

pub(crate) fn request_device(
    adapter: &wgpu::Adapter,
    mut descriptor: wgpu::DeviceDescriptor<'_>,
) -> Result<(wgpu::Device, wgpu::Queue), Box<dyn std::error::Error>> {
    let adapter_info = adapter.get_info();
    let adapter_limits = adapter.limits();
    let adapter_features = adapter.features();
    let memory_policy = crate::gpu_startup::memory_policy(
        &adapter_info,
        &adapter_limits,
        patinae_render::adapter_memory_budget(adapter),
        "provisional-adapter",
    );
    #[cfg(not(target_os = "windows"))]
    crate::allocator_startup::apply(memory_policy.profile)?;
    if let Some(notice) = crate::allocator_startup::restart_notice(memory_policy.profile) {
        log::info!("{notice}");
    }
    descriptor.memory_hints = memory_policy.wgpu_memory_hints();
    let binding_array_features =
        wgpu::Features::BUFFER_BINDING_ARRAY | wgpu::Features::STORAGE_RESOURCE_BINDING_ARRAY;
    let requested_binding_array_features = adapter_features & binding_array_features;
    let requested_timestamp_query_feature = adapter_features & wgpu::Features::TIMESTAMP_QUERY;
    descriptor.required_features |=
        requested_binding_array_features | requested_timestamp_query_feature;
    let required_limits = required_device_limits(&adapter_limits)?;
    log::info!(
        "wgpu limits: adapter max_storage_buffer_binding_size={} max_buffer_size={}; \
         requested max_storage_buffer_binding_size={} max_buffer_size={} \
         max_storage_buffers_per_shader_stage={}",
        adapter_limits.max_storage_buffer_binding_size,
        adapter_limits.max_buffer_size,
        required_limits.max_storage_buffer_binding_size,
        required_limits.max_buffer_size,
        required_limits.max_storage_buffers_per_shader_stage,
    );
    log::info!(
        "wgpu optional features: buffer_binding_array={} storage_resource_binding_array={} timestamp_query={}",
        requested_binding_array_features
            .contains(wgpu::Features::BUFFER_BINDING_ARRAY),
        requested_binding_array_features
            .contains(wgpu::Features::STORAGE_RESOURCE_BINDING_ARRAY),
        requested_timestamp_query_feature.contains(wgpu::Features::TIMESTAMP_QUERY),
    );
    log::info!(
        "render memory profile: profile={} allocation_budget={:?} memory_hints={:?}",
        memory_policy.profile,
        memory_policy.budget_bytes,
        descriptor.memory_hints
    );

    descriptor.required_limits = required_limits;
    Ok(pollster::block_on(adapter.request_device(&descriptor))?)
}
