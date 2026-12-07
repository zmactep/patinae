//! Session-owned raster target. Reading the viewport and polling plugins are CPU-only.
use std::path::Path;

use patinae_color::{NamedPalette, ThemedPalette};
use patinae_render::{
    render_memory_policy_from_settings, RenderArtifactSnapshot, RenderConfig, RenderMemoryPolicy,
    RenderState,
};
use patinae_scene::{Camera, CaptureRenderer, ObjectRegistry, ViewerError};
use patinae_settings::Settings;

use crate::raster::{self, PreparedRaster, WgpuErrorFlags};

pub(super) struct RasterTarget {
    viewport: (u32, u32),
    gpu: Option<RasterGpu>,
}

struct RasterGpu {
    state: RenderState,
    image: raster::StoredViewportImage,
    auto_memory: RenderMemoryPolicy,
    errors: WgpuErrorFlags,
}

impl RasterTarget {
    pub(super) fn new(viewport: (u32, u32)) -> Self {
        Self {
            viewport,
            gpu: None,
        }
    }

    fn acquire_gpu(&mut self, settings: &Settings) -> Result<&mut RasterGpu, ViewerError> {
        let gpu = match &mut self.gpu {
            Some(gpu) => gpu,
            slot @ None => {
                let (device, queue) = crate::gpu_startup::offscreen_device().map_err(|e| {
                    ViewerError::capture_error(format!("Cannot initialize GPU: {e}"))
                })?;
                let gpu = raster::checked_gpu(&device.clone(), || {
                    let prepared = PreparedRaster::new(device, queue, Some(settings));
                    RasterGpu {
                        state: prepared.state.finish(),
                        auto_memory: prepared.auto_memory,
                        errors: prepared.errors,
                        image: Default::default(),
                    }
                })
                .map_err(|error| ViewerError::capture_error(error.to_string()))?;
                slot.insert(gpu)
            }
        };
        gpu.errors.check_capture()?;
        Ok(gpu)
    }

    fn ready_for_scene(
        &mut self,
        settings: &Settings,
        registry: &mut ObjectRegistry,
    ) -> Result<&mut RasterGpu, ViewerError> {
        let gpu = self.acquire_gpu(settings)?;
        let memory = render_memory_policy_from_settings(settings, gpu.auto_memory);
        if memory != gpu.state.memory_policy() {
            gpu.state = raster::checked_gpu(&gpu.state.ctx.device, || {
                raster::rebuild(
                    &gpu.state,
                    (1, 1),
                    RenderConfig {
                        memory,
                        ..Default::default()
                    },
                )
            })
            .map_err(|error| ViewerError::capture_error(error.to_string()))?;
            gpu.image.clear();
            registry.mark_all_dirty();
        }
        Ok(gpu)
    }
}

impl CaptureRenderer for RasterTarget {
    fn viewport_size(&self) -> Option<(u32, u32)> {
        Some(self.viewport)
    }

    fn set_viewport_size(&mut self, width: u32, height: u32) {
        self.viewport = (width, height);
    }

    fn gpu_handles(&self) -> Option<(&wgpu::Device, &wgpu::Queue)> {
        let ctx = &self.gpu.as_ref()?.state.ctx;
        Some((&ctx.device, &ctx.queue))
    }

    fn ensure_gpu(&mut self, settings: &Settings) -> Result<(), ViewerError> {
        self.acquire_gpu(settings).map(|_| ())
    }

    fn visit_render_artifacts(
        &mut self,
        frame: &patinae_render::FrameUniforms,
        registry: &mut ObjectRegistry,
        settings: &Settings,
        named: &NamedPalette,
        themed: &ThemedPalette,
        visitor: &mut dyn FnMut(RenderArtifactSnapshot<'_>) -> Result<(), String>,
    ) -> Result<(), ViewerError> {
        let gpu = self.ready_for_scene(settings, registry)?;
        raster::visit_render_artifacts(
            &mut gpu.state,
            &gpu.errors,
            frame,
            registry,
            settings,
            named,
            themed,
            visitor,
        )
    }

    fn set_viewport_gpu_image_from_buffer(
        &mut self,
        buffer: &wgpu::Buffer,
        buffer_size: u64,
        width: u32,
        height: u32,
    ) -> Result<(), ViewerError> {
        let gpu = self
            .gpu
            .as_mut()
            .ok_or_else(|| ViewerError::capture_error("No active GPU for viewport image"))?;
        gpu.image
            .set(&gpu.state, &gpu.errors, buffer, buffer_size, width, height)
    }

    fn save_viewport_gpu_image(&mut self, path: &Path) -> Result<Option<(u32, u32)>, ViewerError> {
        match &self.gpu {
            Some(gpu) => gpu.image.save(&gpu.state, &gpu.errors, path),
            None => Ok(None),
        }
    }

    fn clear_viewport_gpu_image(&mut self) {
        if let Some(gpu) = &mut self.gpu {
            gpu.image.clear();
        }
    }

    fn capture_png(
        &mut self,
        path: &Path,
        width: u32,
        height: u32,
        camera: &mut Camera,
        registry: &mut ObjectRegistry,
        settings: &Settings,
        named: &NamedPalette,
        themed: &ThemedPalette,
        clear_color: [f32; 3],
    ) -> Result<(), ViewerError> {
        let gpu = self.ready_for_scene(settings, registry)?;
        raster::capture_png(
            &mut gpu.state,
            &gpu.errors,
            path,
            width,
            height,
            camera,
            registry,
            settings,
            named,
            themed,
            clear_color,
        )
    }
}

#[test]
fn logical_viewport_survives_scene_replacement_without_starting_gpu() {
    let initial = super::INITIAL_VIEWPORT;
    let mut target = RasterTarget::new(initial);
    let mut kernel = crate::native_kernel();
    for (command, expected) in [
        ("viewport 320,180", (320, 180)),
        ("viewport height=90", (160, 90)),
        ("reinitialize", (160, 90)),
    ] {
        kernel
            .execute_command(command, true, Some(&mut target), initial)
            .unwrap();
        let size =
            kernel.mutate_viewer(Some(&mut target), initial, |viewer| viewer.viewport_size());
        assert_eq!(size, expected);
        assert_eq!(kernel.session.camera.aspect(), 16.0 / 9.0);
    }
    assert!(kernel
        .execute_command("viewport -1,60", true, Some(&mut target), initial)
        .is_err());
    assert_eq!(target.viewport_size(), Some((160, 90)));
    assert!(target.gpu_handles().is_none());
}
