//! `CaptureRenderer` — abstract render-target trait used by `SessionAdapter`
//! and the command kernel.
//!
//! Hosts plug in their own implementation: the interactive viewport uses
//! `patinae_render::RenderState`, while headless callers can provide any
//! renderer that can produce a PNG from the current scene state.

use std::path::Path;
use std::sync::Arc;

use patinae_color::{NamedPalette, ThemedPalette};
use patinae_settings::Settings;

use crate::camera::Camera;
use crate::error::ViewerError;
use crate::object::ObjectRegistry;

#[cfg(feature = "render-bridge")]
use patinae_render::{
    DisplayedGeometry, GeometryExportOptions, RenderArtifactSnapshot, TraceGeometryChunk,
};

/// Headless-renderable target. The host owns the GPU resources and
/// implements `capture_png` however it wishes.
pub trait CaptureRenderer {
    /// Observe a reported error before publishing output, without releasing GPU resources.
    fn pending_gpu_error(&self) -> Option<String> {
        None
    }

    /// Observe device errors outside plugin artifact lifetimes and advance recovery.
    fn check_gpu_health(
        &mut self,
        _registry: &mut ObjectRegistry,
        _settings: &Settings,
        _completed: bool,
    ) -> Result<(), ViewerError> {
        Ok(())
    }

    /// Shared device, exposed for commands that need raw GPU handles.
    fn gpu_device(&self) -> &Arc<wgpu::Device>;
    /// Shared queue, exposed for commands that need raw GPU handles.
    fn gpu_queue(&self) -> &Arc<wgpu::Queue>;

    /// Render the current scene state into a PNG file. Width/height come
    /// from the caller (defaults from the viewport when unset upstream).
    /// Implementations are free to mutate `camera` (animation interpolation
    /// already happens upstream in `capture_frame_png`) and `registry`
    /// (rep rebuilds on dirty flags).
    ///
    /// # Errors
    ///
    /// Returns an error if the renderer cannot capture or write the image.
    #[allow(clippy::too_many_arguments)]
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
    ) -> Result<(), ViewerError>;

    /// Promote a tightly packed RGBA8 GPU buffer into a viewport texture.
    ///
    /// # Errors
    ///
    /// Returns an error if this renderer does not support GPU viewport images
    /// or if the source buffer is too small for the requested dimensions.
    fn set_viewport_gpu_image_from_buffer(
        &mut self,
        _buffer: &wgpu::Buffer,
        _buffer_size: u64,
        _width: u32,
        _height: u32,
    ) -> Result<(), ViewerError> {
        Err(ViewerError::capture_error(
            "GPU viewport images are not supported by this renderer",
        ))
    }

    /// Save the current GPU viewport image as PNG, if one is active.
    ///
    /// # Errors
    ///
    /// Returns an error if GPU readback or PNG encoding fails.
    fn save_viewport_gpu_image(&mut self, _path: &Path) -> Result<Option<(u32, u32)>, ViewerError> {
        Ok(None)
    }

    /// Clear any transient GPU viewport image owned by this renderer.
    fn clear_viewport_gpu_image(&mut self) {}

    /// Export the current displayed scene as renderer-neutral geometry.
    ///
    /// # Errors
    ///
    /// Returns an error if the renderer does not support geometry export.
    #[cfg(feature = "render-bridge")]
    #[allow(clippy::too_many_arguments)]
    fn export_displayed_geometry(
        &mut self,
        camera: &mut Camera,
        registry: &mut ObjectRegistry,
        settings: &Settings,
        named: &NamedPalette,
        themed: &ThemedPalette,
        clear_color: [f32; 3],
        options: &GeometryExportOptions,
    ) -> Result<DisplayedGeometry, ViewerError> {
        let _ = (
            camera,
            registry,
            settings,
            named,
            themed,
            clear_color,
            options,
        );
        Err(ViewerError::capture_error(
            "Displayed geometry export not supported by this renderer",
        ))
    }

    /// Visit compact trace geometry for the current displayed scene.
    ///
    /// # Errors
    ///
    /// Returns an error if the renderer does not support trace export.
    #[cfg(feature = "render-bridge")]
    #[allow(clippy::too_many_arguments)]
    fn for_each_trace_geometry_chunk(
        &mut self,
        camera: &mut Camera,
        registry: &mut ObjectRegistry,
        settings: &Settings,
        named: &NamedPalette,
        themed: &ThemedPalette,
        clear_color: [f32; 3],
        options: &GeometryExportOptions,
        visitor: &mut dyn FnMut(TraceGeometryChunk) -> Result<(), String>,
    ) -> Result<(), ViewerError> {
        let displayed = self.export_displayed_geometry(
            camera,
            registry,
            settings,
            named,
            themed,
            clear_color,
            options,
        )?;
        visitor(TraceGeometryChunk::from_displayed(&displayed)).map_err(ViewerError::capture_error)
    }

    /// Visit renderer-owned GPU artifacts for the current displayed scene.
    ///
    /// # Errors
    ///
    /// Returns an error if the renderer cannot expose artifact handles.
    #[cfg(feature = "render-bridge")]
    #[allow(clippy::too_many_arguments)]
    fn visit_render_artifacts(
        &mut self,
        camera: &mut Camera,
        registry: &mut ObjectRegistry,
        settings: &Settings,
        named: &NamedPalette,
        themed: &ThemedPalette,
        clear_color: [f32; 3],
        visitor: &mut dyn FnMut(RenderArtifactSnapshot<'_>) -> Result<(), String>,
    ) -> Result<(), ViewerError> {
        let _ = (
            camera,
            registry,
            settings,
            named,
            themed,
            clear_color,
            visitor,
        );
        Err(ViewerError::capture_error(
            "Render artifact snapshot not supported by this renderer",
        ))
    }
}
