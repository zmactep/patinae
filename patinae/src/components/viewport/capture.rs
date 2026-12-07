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
        patinae_native::raster::capture_png(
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
        let geometry = with_export_input(registry, settings, named, themed, Vec::new(), |input| {
            self.state.export_displayed_geometry(input, options)
        })
        .map_err(|error| ViewerError::capture_error(error.to_string()))?;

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
        with_export_input(registry, settings, named, themed, Vec::new(), |input| {
            self.state
                .for_each_trace_geometry_chunk(input, options, visitor)
        })
        .map_err(|error| ViewerError::capture_error(error.to_string()))?;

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
        patinae_native::raster::visit_render_artifacts(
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

#[test]
#[ignore = "requires a native GPU for viewport geometry export"]
fn gpu_geometry_export_keeps_failed_chunks_retryable() {
    use lin_alg::f32::Vec3;
    use patinae_mol::{Atom, CoordSet, Element, ObjectMolecule};

    let (_instance, adapter, memory) = patinae_native::gpu_startup::select_adapter().unwrap();
    let (device, queue) = patinae_native::gpu_startup::request_device(&adapter, memory).unwrap();
    let (mut viewport, _) = ViewportRenderer::prepare(device, queue).finish();
    let mut kernel = patinae_native::native_kernel();
    let mut molecule = ObjectMolecule::new("iron");
    molecule.add_atom(Atom::new("FE", Element::Iron));
    molecule.add_coord_set(CoordSet::from_vec3(&[Vec3::new(0.0, 0.0, 0.0)]));
    kernel
        .session
        .registry
        .add(patinae_scene::MoleculeObject::new(molecule));

    let size = (64, 64);
    let options = GeometryExportOptions::default();
    viewport.last_viewport_size = Some(size);
    let error = kernel
        .mutate_viewer(Some(&mut viewport), size, |viewer| {
            viewer.for_each_trace_geometry_chunk(&options, &mut |_| Err("visitor stopped".into()))
        })
        .unwrap_err();
    assert!(error.contains("visitor stopped"));
    assert!(kernel
        .session
        .registry
        .get_molecule("iron")
        .unwrap()
        .is_dirty());
    assert_eq!(viewport.last_viewport_size, Some(size));

    kernel.mutate_viewer(Some(&mut viewport), size, |viewer| {
        let mut spheres = 0;
        viewer
            .for_each_trace_geometry_chunk(&options, &mut |chunk| {
                spheres += chunk.spheres.len();
                Ok(())
            })
            .unwrap();
        assert_eq!(spheres, 1);
        assert!(!viewer.objects().get_molecule("iron").unwrap().is_dirty());
        assert_eq!(
            viewer
                .export_displayed_geometry(&options)
                .unwrap()
                .primitive_count(),
            1
        );
    });
    assert_eq!(viewport.last_viewport_size, None);
}
