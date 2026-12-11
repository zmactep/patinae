//! Preparation for ViewportRenderer.

use super::*;

impl ViewportRenderer {
    pub(super) fn from_prepared(
        state: RenderState,
        config: RenderConfig,
        wgpu_errors: WgpuErrorFlags,
    ) -> Self {
        let memory_policy = config.memory;
        let recovery = RenderMemoryRecoveryStage::normal(memory_policy.profile);
        Self {
            state,
            config,
            auto_memory_policy: memory_policy,
            recovery,
            wgpu_errors,
            last_viewport_size: None,
            render_scene: CachedRenderScene::default(),
            projected_labels: ProjectedSceneLabels::default(),
            last_registry_generation: 0,
            pending_hover: None,
            last_completed_hover_key: None,
            color_textures: Vec::new(),
            color_textures_next: 0,
            viewport_gpu_image: Default::default(),
        }
    }

    /// Capture owned GPU handles; defer all preparation until after the first frame.
    pub(crate) fn schedule(
        api: &slint::GraphicsAPI,
    ) -> Option<crate::renderer_startup::RendererStartup<PreparedViewport>> {
        let slint::GraphicsAPI::WGPU30 { device, queue, .. } = api else {
            return None;
        };
        let (device, queue) = (device.clone(), queue.clone());
        Some(crate::renderer_startup::RendererStartup::new(move || {
            Self::prepare(device, queue)
        }))
    }

    pub(super) fn prepare(device: wgpu::Device, queue: wgpu::Queue) -> PreparedViewport {
        // Explicit diagnostic fault injection, bounded to avoid accidental long stalls.
        if let Some(delay) = std::env::var("PATINAE_DEBUG_RENDER_PREPARE_DELAY_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|delay| *delay > 0)
        {
            let delay = delay.min(30_000);
            log::info!("Viewport diagnostic preparation delay: {delay} ms");
            std::thread::sleep(Duration::from_millis(delay));
        }
        let started = Instant::now();
        let adapter_info = device.adapter_info();
        let info = Some(AdapterInfo {
            device_name: adapter_info.name.clone(),
            backend: format!("{:?}", adapter_info.backend),
        });
        let raster = patinae_native::raster::PreparedRaster::new(device, queue, None);
        log::debug!(
            "Viewport preparation: {:.3} ms",
            started.elapsed().as_secs_f64() * 1000.0
        );
        PreparedViewport { raster, info }
    }
}
