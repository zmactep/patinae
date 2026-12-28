//! Offscreen WebGPU capture with asynchronous readback.

use std::{future::Future, pin::Pin};

use futures_channel::oneshot;
use patinae_render::capture::TextureReadback;
use patinae_scene::{
    bridge::{frame_uniforms_from_session, CachedRenderScene},
    Session,
};

use crate::gpu::GpuState;

pub(crate) struct PendingCapture {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) view_proj: [[f32; 4]; 4],
    mapped: Pin<Box<dyn Future<Output = Result<TextureReadback, String>>>>,
}

impl PendingCapture {
    pub(crate) async fn rgba(self, cancelled: impl FnOnce() -> bool) -> Result<Vec<u8>, String> {
        // Mapping completion fences the submitted GPU copy. Keep the capture
        // slot until then, even on cancellation, but skip the CPU readback.
        let readback = self.mapped.await?;
        if cancelled() {
            readback.buffer().unmap();
            return Err("PNG export cancelled".into());
        }
        readback
            .take_mapped_straight_rgba()
            .map_err(|e| e.to_string())
    }
}

/// Submit the capture before restoring live uniforms or yielding to JavaScript.
pub(crate) fn begin(
    gpu: &mut GpuState,
    session: &mut Session,
    render_scene: &mut CachedRenderScene,
    width: Option<u32>,
    height: Option<u32>,
    transparent: Option<bool>,
) -> Result<PendingCapture, String> {
    let viewport = session
        .camera
        .framing_viewport()
        .unwrap_or((gpu.surface_config.width, gpu.surface_config.height));
    let (width, height) = patinae_scene::resolve_pixel_dimensions(viewport, width, height)
        .map_err(|error| format!("PNG {error}"))?;
    let opaque = transparent.map_or(session.settings.ui.opaque_background, |value| !value);
    let device = gpu.state.ctx.device.clone();
    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);

    let size = (width, height);
    let frame = frame_uniforms_from_session(session, size, session.clear_color);
    let background = patinae_render::RenderState::background_color(session.clear_color, opaque);
    let readback = super::prepare_scene(gpu, session, render_scene)
        .map_err(|error| error.to_string())
        .and_then(|_| {
            gpu.state
                .submit_capture(size, frame, background)
                .map_err(|error| error.to_string())
        });
    let validation = validation.pop();
    let oom = oom.pop();
    let readback = readback?;
    let mapped = Box::pin(async move {
        if let Some(error) = validation.await.or(oom.await) {
            return Err(format!("PNG {width}x{height}: {error}"));
        }
        let (tx, rx) = oneshot::channel();
        readback
            .buffer()
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
        rx.await
            .map_err(|_| "GPU closed during PNG readback".to_owned())?
            .map_err(|error| format!("PNG buffer map failed: {error}"))?;
        Ok(readback)
    });
    Ok(PendingCapture {
        width,
        height,
        view_proj: frame.view_proj,
        mapped,
    })
}
