//! Scene preparation shared by native viewport and windowless raster captures.
use std::io::Seek;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use patinae_color::{NamedPalette, ThemedPalette};
use patinae_render::{
    copy_rgba_buffer_to_viewport_texture, is_wgpu_oom, render_memory_policy_from_settings,
    GpuViewportImage, PreparedRenderState, RenderArtifactSnapshot, RenderConfig, RenderInput,
    RenderMemoryPolicy, RenderState, SceneLod,
};
use patinae_scene::bridge::{
    configure_frame_effects, frame_uniforms_from_camera, visit_render_scene_deferred,
    ResolvedSceneMarkers, ResolvedSceneStrokes,
};
use patinae_scene::{Camera, ObjectRegistry, ViewerError};
use patinae_settings::{ResolvedSettings, Settings};

#[allow(clippy::too_many_arguments)]
pub(crate) fn capture_png(
    state: &mut RenderState,
    errors: &WgpuErrorFlags,
    path: &Path,
    width: u32,
    height: u32,
    camera: &Camera,
    registry: &mut ObjectRegistry,
    settings: &Settings,
    named: &NamedPalette,
    themed: &ThemedPalette,
    clear_color: [f32; 3],
) -> Result<(), ViewerError> {
    // Build per-atom colours + render objects via the same bridges the
    // live frame uses, so the captured PNG matches the on-screen scene
    // (modulo resolution).
    // Capture path doesn't have access to a `Session`; render with no
    // markers (selection / hover overlays are interactive UI affordances
    // and don't belong in offscreen captures).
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
    let mut resolved_strokes = ResolvedSceneStrokes::default();
    resolved_strokes.rebuild(registry, settings, named);
    let stroke_inputs = resolved_strokes.render_inputs();

    let frame = frame_uniforms_from_camera(camera, settings, (width, height), clear_color);

    let resolved = ResolvedSettings::resolve(settings, None);
    let lod = object_inputs
        .first()
        .map(|o| o.lod)
        .unwrap_or(SceneLod::Auto);
    let input = RenderInput {
        objects: &object_inputs,
        maps: &map_inputs,
        strokes: &stroke_inputs,
        settings: &resolved,
        lod,
    };

    let device = state.ctx.device.clone();
    let image = errors.checked(&device, || {
        configure_frame_effects(state, settings, named);
        state.set_clear_color(clear_color, settings.ui.opaque_background);
        patinae_render::capture::capture_image(state, width, height, &frame, &input)
    })?;
    publish_png(path, &image)
        .map_err(|error| ViewerError::capture_error(format!("PNG {}: {error}", path.display())))?;
    drop(object_inputs);
    registry.clear_all_dirty_objects();

    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn visit_render_artifacts(
    state: &mut RenderState,
    errors: &WgpuErrorFlags,
    frame: &patinae_render::FrameUniforms,
    registry: &mut ObjectRegistry,
    settings: &Settings,
    named: &NamedPalette,
    themed: &ThemedPalette,
    visitor: &mut dyn FnMut(RenderArtifactSnapshot<'_>) -> Result<(), String>,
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

    if object_inputs
        .iter()
        .any(|object| object.instances.is_some())
    {
        return Err(ViewerError::capture_error(
            "Render artifact export requires explicit objects; run materialize first",
        ));
    }
    let device = state.ctx.device.clone();
    let snapshot = errors.checked(&device, || state.render_artifact_snapshot(&input, frame))?;
    visitor(snapshot).map_err(ViewerError::capture_error)?;
    drop(object_inputs);
    registry.clear_all_dirty_objects();

    Ok(())
}

/// Complete device validation before making the result of a GPU operation available.
pub(crate) fn checked_gpu<T>(
    device: &wgpu::Device,
    work: impl FnOnce() -> T,
) -> Result<T, wgpu::Error> {
    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let result = work();
    let validation = pollster::block_on(validation.pop());
    let internal = pollster::block_on(internal.pop());
    let oom = pollster::block_on(oom.pop());
    match oom.or(internal).or(validation) {
        Some(error) => Err(error),
        None => Ok(result),
    }
}

/// The last completed image supplied to a native viewport.
#[derive(Default)]
pub(crate) struct StoredViewportImage(Option<GpuViewportImage>);

impl StoredViewportImage {
    pub(crate) fn as_ref(&self) -> Option<&GpuViewportImage> {
        self.0.as_ref()
    }

    pub(crate) fn clear(&mut self) -> bool {
        self.0.take().is_some()
    }

    pub(crate) fn set(
        &mut self,
        state: &RenderState,
        errors: &WgpuErrorFlags,
        buffer: &wgpu::Buffer,
        buffer_size: u64,
        width: u32,
        height: u32,
    ) -> Result<(), ViewerError> {
        let ctx = &state.ctx;
        let image = errors.checked(&ctx.device, || {
            copy_rgba_buffer_to_viewport_texture(
                &ctx.device,
                &ctx.queue,
                buffer,
                buffer_size,
                width,
                height,
            )
        })?;
        self.0 = Some(image);
        Ok(())
    }

    pub(crate) fn save(
        &self,
        state: &RenderState,
        errors: &WgpuErrorFlags,
        path: &Path,
    ) -> Result<Option<(u32, u32)>, ViewerError> {
        let Some(image) = &self.0 else {
            return Ok(None);
        };
        let ctx = &state.ctx;
        let rgba = errors.checked(&ctx.device, || image.read_rgba(&ctx.device, &ctx.queue))?;
        let pixels = image::RgbaImage::from_raw(image.width, image.height, rgba)
            .ok_or_else(|| ViewerError::capture_error("Invalid viewport image size"))?;
        publish_png(path, &pixels).map_err(|error| {
            ViewerError::capture_error(format!("PNG {}: {error}", path.display()))
        })?;
        Ok(Some(pixels.dimensions()))
    }
}

/// Finish encoding before opening the destination. Writing through the original
/// file keeps the operating system's ACL, symlink and hard-link semantics.
fn publish_png(path: &Path, image: &image::RgbaImage) -> Result<(), image::ImageError> {
    let mut encoded = tempfile::spooled_tempfile(1024 * 1024);
    image.write_to(&mut encoded, image::ImageFormat::Png)?;
    encoded.rewind()?;
    std::io::copy(&mut encoded, &mut std::fs::File::create(path)?)?;
    Ok(())
}

#[test]
fn writing_png_preserves_existing_file_identity() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("capture.png");
    let alias = dir.path().join("alias.png");
    std::fs::write(&path, "original").unwrap();
    std::fs::hard_link(&path, &alias).unwrap();
    let pixels = image::RgbaImage::from_pixel(2, 1, image::Rgba([1, 2, 3, 255]));
    publish_png(&path, &pixels).unwrap();
    assert_eq!(image::open(alias).unwrap().to_rgba8(), pixels);
}

pub(crate) const VIEWPORT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

#[test]
#[ignore = "requires a native GPU for validation and readback"]
fn gpu_capture_validation_returns_command_error_before_publication() {
    let (device, queue) = crate::gpu_startup::offscreen_device().unwrap();
    let result = checked_gpu(&device, || {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("invalid capture fixture"),
            size: 4,
            usage: wgpu::BufferUsages::empty(),
            mapped_at_creation: false,
        })
    });
    assert!(matches!(result, Err(wgpu::Error::Validation { .. })));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("existing.png");
    std::fs::write(&path, b"prior contents").unwrap();
    let prepared = PreparedRaster::new(device, queue, None);
    let mut state = prepared.state.finish();
    let mut session = patinae_scene::Session::new();
    prepared.errors.mark_device_lost();
    let result = capture_png(
        &mut state,
        &prepared.errors,
        &path,
        8,
        8,
        &session.camera,
        &mut session.registry,
        &session.settings,
        &session.named_palette,
        &session.palette,
        session.clear_color,
    );
    assert!(result.unwrap_err().to_string().contains("device lost"));
    assert_eq!(std::fs::read(path).unwrap(), b"prior contents");
}

pub(crate) fn rebuild(
    state: &RenderState,
    viewport: (u32, u32),
    config: RenderConfig,
) -> RenderState {
    RenderState::with_config(
        state.ctx.device.clone(),
        state.ctx.queue.clone(),
        VIEWPORT_FORMAT,
        viewport,
        config,
    )
}

#[derive(Debug, Clone)]
pub(crate) struct WgpuErrorFlags {
    oom: Arc<AtomicBool>,
    device_lost: Arc<AtomicBool>,
}

impl Default for WgpuErrorFlags {
    fn default() -> Self {
        Self {
            oom: Arc::new(AtomicBool::new(false)),
            device_lost: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl WgpuErrorFlags {
    fn checked<T, E: std::fmt::Display>(
        &self,
        device: &wgpu::Device,
        work: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, ViewerError> {
        self.check_capture()?;
        let result = checked_gpu(device, work).map_err(|error| {
            if is_wgpu_oom(&error) {
                self.mark_oom();
            }
            ViewerError::capture_error(error.to_string())
        })?;
        self.check_capture()?;
        result.map_err(|error| ViewerError::capture_error(error.to_string()))
    }

    /// Observe asynchronous device errors without consuming the viewport's recovery signal.
    pub(crate) fn check_capture(&self) -> Result<(), ViewerError> {
        if self.device_lost.load(Ordering::Relaxed) {
            return Err(ViewerError::capture_error("GPU device lost during capture"));
        }
        if self.oom.load(Ordering::Relaxed) {
            return Err(ViewerError::capture_error(
                "GPU out of memory during capture",
            ));
        }
        Ok(())
    }

    fn mark_oom(&self) {
        self.oom.store(true, Ordering::Relaxed);
    }

    fn mark_device_lost(&self) {
        self.device_lost.store(true, Ordering::Relaxed);
    }

    pub(crate) fn take_oom(&self) -> bool {
        self.oom.swap(false, Ordering::Relaxed)
    }

    pub(crate) fn take_device_lost(&self) -> bool {
        self.device_lost.swap(false, Ordering::Relaxed)
    }
}

/// Common device setup; the desktop finishes preparation when the first frame is ready.
pub(crate) struct PreparedRaster {
    pub(crate) state: PreparedRenderState,
    pub(crate) config: RenderConfig,
    pub(crate) errors: WgpuErrorFlags,
    pub(crate) auto_memory: RenderMemoryPolicy,
}

impl PreparedRaster {
    pub(crate) fn new(
        device: wgpu::Device,
        queue: wgpu::Queue,
        settings: Option<&Settings>,
    ) -> Self {
        let auto_memory = crate::gpu_startup::memory_policy(
            &device.adapter_info(),
            &device.limits(),
            patinae_render::device_memory_budget(&device),
            "created-device",
        );
        let memory_policy = settings.map_or(auto_memory, |s| {
            render_memory_policy_from_settings(s, auto_memory)
        });
        log::debug!(
            "render memory profile: profile={} allocation_budget={:?} handoff_ring={}",
            memory_policy.profile,
            memory_policy.budget_bytes,
            memory_policy.frame_targets.viewport_handoff_ring
        );
        log_wgpu_device_diagnostics(&device);
        let wgpu_errors = install_wgpu_error_handlers(&device);

        let config = RenderConfig {
            memory: memory_policy,
            ..Default::default()
        };
        let state = RenderState::prepare_with_config(
            Arc::new(device),
            Arc::new(queue),
            VIEWPORT_FORMAT,
            (1, 1),
            config,
        );
        Self {
            state,
            config,
            auto_memory,
            errors: wgpu_errors,
        }
    }
}

fn log_wgpu_device_diagnostics(device: &wgpu::Device) {
    let limits = device.limits();
    let features = device.features();
    log::debug!(
        "wgpu device limits: max_storage_buffer_binding_size={} max_buffer_size={} \
         max_compute_workgroups_per_dimension={} max_texture_dimension_2d={}",
        limits.max_storage_buffer_binding_size,
        limits.max_buffer_size,
        limits.max_compute_workgroups_per_dimension,
        limits.max_texture_dimension_2d,
    );
    log::debug!(
        "wgpu device features: buffer_binding_array={} storage_resource_binding_array={} timestamp_query={}",
        features.contains(wgpu::Features::BUFFER_BINDING_ARRAY),
        features.contains(wgpu::Features::STORAGE_RESOURCE_BINDING_ARRAY),
        features.contains(wgpu::Features::TIMESTAMP_QUERY),
    );
}

fn install_wgpu_error_handlers(device: &wgpu::Device) -> WgpuErrorFlags {
    let flags = WgpuErrorFlags::default();
    let uncaptured = flags.clone();
    device.on_uncaptured_error(Arc::new(move |error| {
        if is_wgpu_oom(&error) {
            uncaptured.mark_oom();
            log::warn!("Uncaptured WGPU OOM: {error}");
        } else {
            log::error!("Uncaptured WGPU error: {error}");
        }
    }));
    let lost = flags.clone();
    device.set_device_lost_callback(move |reason, message| {
        lost.mark_device_lost();
        log::error!("WGPU device lost: {reason:?}: {message}");
    });
    flags
}
