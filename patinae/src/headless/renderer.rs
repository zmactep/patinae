//! Session-owned raster target. Reading the viewport and polling plugins are CPU-only.
use std::path::Path;

use patinae_color::{NamedPalette, ThemedPalette};
use patinae_render::{
    render_memory_policy_from_settings, RenderConfig, RenderMemoryPolicy, RenderState,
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
        let gpu = match &mut self.gpu {
            Some(gpu) => gpu,
            slot @ None => {
                let (device, queue) = crate::gpu_startup::offscreen_device().map_err(|e| {
                    ViewerError::capture_error(format!("Cannot initialize GPU for PNG: {e}"))
                })?;
                let gpu = raster::checked_gpu(&device.clone(), || {
                    let prepared = PreparedRaster::new(device, queue, Some(settings));
                    RasterGpu {
                        state: prepared.state.finish(),
                        auto_memory: prepared.auto_memory,
                        errors: prepared.errors,
                    }
                })
                .map_err(|error| ViewerError::capture_error(error.to_string()))?;
                slot.insert(gpu)
            }
        };
        gpu.errors.check_capture()?;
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
            registry.mark_all_dirty();
        }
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
