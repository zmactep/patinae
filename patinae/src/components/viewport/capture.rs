//! Capture and geometry export using the live renderer resources.

use super::*;

impl ViewportRenderer {
    fn prepare_capture(
        &mut self,
        settings: &Settings,
        registry: &mut ObjectRegistry,
    ) -> Result<(), ViewerError> {
        self.refresh_recovery_for_scene_change(registry);
        if let Some(message) = self.apply_runtime_memory_policy(settings, registry) {
            log::info!("{message}");
        }
        if self.recovery.is_blocked() {
            return Err(ViewerError::capture_error(
                "Rendering is blocked after GPU memory exhaustion",
            ));
        }
        Ok(())
    }
}

impl CaptureRenderer for ViewportRenderer {
    fn gpu_handles(&self) -> Option<(&wgpu::Device, &wgpu::Queue)> {
        Some((&self.state.ctx.device, &self.state.ctx.queue))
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
        self.prepare_capture(settings, registry)?;
        crate::raster::capture_png(
            &mut self.state,
            &self.wgpu_errors,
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

    fn set_viewport_gpu_image_from_buffer(
        &mut self,
        buffer: &wgpu::Buffer,
        buffer_size: u64,
        width: u32,
        height: u32,
    ) -> Result<(), ViewerError> {
        self.viewport_gpu_image.set(
            &self.state,
            &self.wgpu_errors,
            buffer,
            buffer_size,
            width,
            height,
        )
    }

    fn save_viewport_gpu_image(&mut self, path: &Path) -> Result<Option<(u32, u32)>, ViewerError> {
        self.viewport_gpu_image
            .save(&self.state, &self.wgpu_errors, path)
    }

    fn clear_viewport_gpu_image(&mut self) {
        self.viewport_gpu_image.clear();
    }

    fn export_displayed_geometry(
        &mut self,
        _camera: &mut Camera,
        registry: &mut ObjectRegistry,
        settings: &Settings,
        named: &NamedPalette,
        themed: &ThemedPalette,
        _clear_color: [f32; 3],
        options: &GeometryExportOptions,
    ) -> Result<DisplayedGeometry, ViewerError> {
        let markers = ResolvedSceneMarkers::default();
        let mut object_inputs = Vec::new();
        let mut map_inputs = Vec::new();
        visit_render_scene_deferred(
            registry,
            settings,
            named,
            themed,
            &markers,
            &mut |_name, obj| object_inputs.push(obj),
            &mut |_name, map| map_inputs.push(map),
        );

        let resolved = ResolvedSettings::resolve(settings, None);
        let lod = object_inputs
            .first()
            .map(|o| o.lod)
            .unwrap_or(SceneLod::Auto);
        let input = RenderInput {
            objects: &object_inputs,
            maps: &map_inputs,
            strokes: &[],
            settings: &resolved,
            lod,
        };

        let geometry = self
            .state
            .export_displayed_geometry(&input, options)
            .map_err(|e| ViewerError::capture_error(e.to_string()))?;
        drop(object_inputs);
        registry.clear_all_dirty_objects();

        // Restore live viewport size on the next frame, matching capture.
        self.last_viewport_size = None;
        Ok(geometry)
    }

    fn for_each_trace_geometry_chunk(
        &mut self,
        _camera: &mut Camera,
        registry: &mut ObjectRegistry,
        settings: &Settings,
        named: &NamedPalette,
        themed: &ThemedPalette,
        _clear_color: [f32; 3],
        options: &GeometryExportOptions,
        visitor: &mut dyn FnMut(TraceGeometryChunk) -> Result<(), String>,
    ) -> Result<(), ViewerError> {
        let markers = ResolvedSceneMarkers::default();
        let mut object_inputs = Vec::new();
        let mut map_inputs = Vec::new();
        visit_render_scene_deferred(
            registry,
            settings,
            named,
            themed,
            &markers,
            &mut |_name, obj| object_inputs.push(obj),
            &mut |_name, map| map_inputs.push(map),
        );

        let resolved = ResolvedSettings::resolve(settings, None);
        let lod = object_inputs
            .first()
            .map(|o| o.lod)
            .unwrap_or(SceneLod::Auto);
        let input = RenderInput {
            objects: &object_inputs,
            maps: &map_inputs,
            strokes: &[],
            settings: &resolved,
            lod,
        };

        self.state
            .for_each_trace_geometry_chunk(&input, options, visitor)
            .map_err(|e| ViewerError::capture_error(e.to_string()))?;
        drop(object_inputs);
        registry.clear_all_dirty_objects();

        self.last_viewport_size = None;
        Ok(())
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
        self.prepare_capture(settings, registry)?;
        crate::raster::visit_render_artifacts(
            &mut self.state,
            &self.wgpu_errors,
            frame,
            registry,
            settings,
            named,
            themed,
            visitor,
        )?;
        self.last_viewport_size = None;
        Ok(())
    }
}
