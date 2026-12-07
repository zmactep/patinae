//! `CaptureRenderer` — abstract render-target trait used by `SessionAdapter`
//! and the command kernel.
//!
//! Hosts plug in their own implementation: the interactive viewport uses
//! `patinae_render::RenderState`, while headless callers can provide any
//! renderer that can produce a PNG from the current scene state.

use std::path::Path;

use patinae_color::{NamedPalette, ThemedPalette};
use patinae_settings::Settings;

use crate::camera::Camera;
use crate::error::ViewerError;
use crate::object::ObjectRegistry;

#[cfg(feature = "render-bridge")]
use patinae_render::{
    DisplayedGeometry, GeometryExportOptions, RenderArtifactSnapshot, TraceGeometryChunk,
};

/// Resolve pixel dimensions against a viewport, preserving its aspect ratio
/// when only one axis is specified.
///
/// # Errors
/// Returns an error for zero dimensions or a scaled axis that exceeds the pixel range.
pub fn resolve_pixel_dimensions(
    viewport: (u32, u32),
    width: Option<u32>,
    height: Option<u32>,
) -> Result<(u32, u32), &'static str> {
    let scaled = |specified, numerator, denominator| {
        if denominator == 0 || numerator == 0 {
            return Err("viewport dimensions must be positive");
        }
        let value = (u64::from(specified) * u64::from(numerator) + u64::from(denominator) / 2)
            / u64::from(denominator);
        u32::try_from(value.max(1)).map_err(|_| "dimensions exceed the pixel range")
    };
    let (w, h) = match (width, height) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, scaled(w, viewport.1, viewport.0)?),
        (None, Some(h)) => (scaled(h, viewport.0, viewport.1)?, h),
        (None, None) => viewport,
    };
    (w > 0 && h > 0)
        .then_some((w, h))
        .ok_or("dimensions must be positive")
}

#[test]
fn resolves_physical_pixel_dimensions() {
    let viewport = (800, 600);
    assert_eq!(resolve_pixel_dimensions(viewport, None, None), Ok(viewport));
    assert_eq!(
        resolve_pixel_dimensions(viewport, Some(1600), None),
        Ok((1600, 1200))
    );
    assert_eq!(
        resolve_pixel_dimensions(viewport, None, Some(300)),
        Ok((400, 300))
    );
    assert_eq!(
        resolve_pixel_dimensions((0, 0), Some(801), Some(509)),
        Ok((801, 509))
    );
    assert_eq!(resolve_pixel_dimensions((1, 9), None, Some(1)), Ok((1, 1)));
    assert!(resolve_pixel_dimensions(viewport, Some(0), None).is_err());
    assert!(resolve_pixel_dimensions((0, 9), Some(1), None).is_err());
    assert!(resolve_pixel_dimensions((1, 10), Some(u32::MAX), None).is_err());
}

/// Headless-renderable target. The host owns the GPU resources and
/// implements `capture_png` however it wishes.
pub trait CaptureRenderer {
    /// Dimensions in physical pixels when the target owns its viewport size.
    /// Window-backed targets use the dimensions supplied by the frontend.
    fn viewport_size(&self) -> Option<(u32, u32)> {
        None
    }

    /// Resize a target-owned viewport without allocating capture resources.
    fn set_viewport_size(&mut self, _width: u32, _height: u32) {}

    /// Make this target's GPU device and queue available to a command.
    ///
    /// # Errors
    /// Returns an error when the target cannot supply GPU handles.
    fn ensure_gpu(&mut self, _settings: &Settings) -> Result<(), ViewerError> {
        self.gpu_handles().map(|_| ()).ok_or_else(|| {
            ViewerError::gpu_init_failed("render target has no GPU device and queue")
        })
    }

    /// Borrow an already initialized GPU without starting one during command or plugin polling.
    fn gpu_handles(&self) -> Option<(&wgpu::Device, &wgpu::Queue)> {
        None
    }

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
        frame: &patinae_render::FrameUniforms,
        registry: &mut ObjectRegistry,
        settings: &Settings,
        named: &NamedPalette,
        themed: &ThemedPalette,
        visitor: &mut dyn FnMut(RenderArtifactSnapshot<'_>) -> Result<(), String>,
    ) -> Result<(), ViewerError> {
        let _ = (frame, registry, settings, named, themed, visitor);
        Err(ViewerError::capture_error(
            "Render artifact snapshot not supported by this renderer",
        ))
    }
}
