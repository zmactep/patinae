//! Native GPU renderer for desktop presentation and batch capture.

mod capture;
#[cfg(feature = "gui")]
mod frame;
#[cfg(feature = "gui")]
mod picking;
mod preparation;
mod recovery;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use patinae_color::{NamedPalette, ThemedPalette};
use patinae_render::{
    copy_rgba_buffer_to_viewport_texture, is_wgpu_oom, render_memory_policy_from_settings,
    DisplayedGeometry, GeometryExportOptions, GpuViewportImage, RenderArtifactSnapshot,
    RenderConfig, RenderInput, RenderMemoryPolicy, RenderMemoryProfile, RenderMemoryRecoveryAction,
    RenderMemoryRecoveryStage, RenderState, SceneLod, TraceGeometryChunk,
};
#[cfg(feature = "gui")]
use patinae_render::{
    estimate_texture_2d_bytes, picking::readback::PendingPick, GpuMemoryCategory,
    GpuMemorySnapshot, GpuMemoryUsage, RenderSyncTimings,
};
use patinae_scene::bridge::{
    configure_frame_effects, frame_uniforms_from_camera, visit_render_scene_deferred,
    ResolvedSceneMarkers, ResolvedSceneStrokes,
};
#[cfg(feature = "gui")]
use patinae_scene::{
    bridge::{
        frame_uniforms_from_session, resolve_pick, CachedRenderScene, ProjectedAnnotationLabel,
        ProjectedSceneLabels,
    },
    PickHit, Session,
};
use patinae_scene::{Camera, CaptureRenderer, ObjectRegistry, ViewerError};
use patinae_settings::{ResolvedSettings, Settings};

const VIEWPORT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
#[cfg(feature = "gui")]
const LARGE_LOD_HOVER_PICK_INTERVAL: Duration = Duration::from_millis(33);

pub struct AdapterInfo {
    pub device_name: String,
    pub backend: String,
}

#[derive(Debug, Clone, Default)]
struct WgpuErrorFlags {
    oom: Arc<AtomicBool>,
    device_lost: Arc<AtomicBool>,
    diagnostic: Arc<Mutex<Option<String>>>,
}

impl WgpuErrorFlags {
    fn take_diagnostic(&self) -> Option<String> {
        self.diagnostic.lock().unwrap().take()
    }

    fn pending_error(&self) -> Option<String> {
        if self.device_lost() {
            return Some("GPU device lost".into());
        }
        if self.oom.load(Ordering::Relaxed) {
            return Some("GPU out of memory".into());
        }
        self.diagnostic.lock().unwrap().clone()
    }

    fn mark_oom(&self) {
        self.oom.store(true, Ordering::Relaxed);
    }

    fn mark_device_lost(&self) {
        self.device_lost.store(true, Ordering::Relaxed);
    }

    fn take_oom(&self) -> bool {
        self.oom.swap(false, Ordering::Relaxed)
    }

    fn device_lost(&self) -> bool {
        self.device_lost.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(feature = "gui")]
enum ViewportRenderFailure {
    OutOfMemory,
    DeviceLost,
    ResourceLimit,
}

#[cfg(feature = "gui")]
pub(crate) struct ViewportRenderOutcome {
    pub(crate) image: Option<slint::Image>,
    pub(crate) warning: Option<String>,
    pub(crate) request_redraw: bool,
    pub(crate) present_frame: bool,
}

#[cfg(feature = "gui")]
impl ViewportRenderOutcome {
    fn frame(image: Option<slint::Image>) -> Self {
        Self {
            image,
            warning: None,
            request_redraw: false,
            present_frame: true,
        }
    }

    fn recovery(warning: Option<String>, request_redraw: bool) -> Self {
        Self {
            image: None,
            warning,
            request_redraw,
            present_frame: false,
        }
    }
}

/// GPU viewport that renders a [`Session`] to an offscreen wgpu texture.
pub struct NativeRenderer {
    /// Live-render path — patinae-render.
    state: RenderState,
    /// Current renderer configuration, including temporary recovery profile.
    config: RenderConfig,
    /// Startup policy used when runtime settings select `auto`.
    auto_memory_policy: RenderMemoryPolicy,
    /// OOM recovery state relative to the sequence baseline profile.
    recovery: RenderMemoryRecoveryStage,
    /// Error signals reported outside explicit error scopes.
    wgpu_errors: WgpuErrorFlags,
    /// Logical projection size even before any frame target has been allocated.
    logical_size: (u32, u32),
    /// Last viewport size — used to detect resize before each frame.
    last_viewport_size: Option<(u32, u32)>,
    /// Persistent host-side render cache shared with the web viewer.
    #[cfg(feature = "gui")]
    render_scene: CachedRenderScene,
    /// Camera-dependent overlay cache, independent of semantic annotation resolution.
    #[cfg(feature = "gui")]
    projected_labels: ProjectedSceneLabels,
    /// Last structural object-registry generation observed by recovery logic.
    last_registry_generation: u64,
    /// In-flight async hover pick. At most one outstanding handle.
    #[cfg(feature = "gui")]
    pending_hover: Option<PendingPick>,
    /// Last hover readback submission, used to pace 3J3Q-class sphere scenes.
    #[cfg(feature = "gui")]
    last_hover_submit: Option<Instant>,
    /// Ring of offscreen color textures handed to Slint. Rotating across
    /// 3 textures lets us write the next frame's image while Slint is
    /// still reading the previous frame — otherwise the GPU serialises
    /// our write on Slint's read fence, capping fps independent of CPU.
    #[cfg(feature = "gui")]
    color_textures: Vec<wgpu::Texture>,
    #[cfg(feature = "gui")]
    color_textures_next: usize,
    /// Transient renderer-owned ray output texture for viewport `ray`.
    viewport_gpu_image: Option<GpuViewportImage>,
}

/// GPU-only preparation result; live scene caches are created on attachment.
pub(crate) struct PreparedViewport {
    state: patinae_render::PreparedRenderState,
    config: RenderConfig,
    wgpu_errors: WgpuErrorFlags,
    info: Option<AdapterInfo>,
}

impl PreparedViewport {
    pub(crate) fn finish(self) -> (NativeRenderer, Option<AdapterInfo>) {
        (
            NativeRenderer::from_prepared(self.state.finish(), self.config, self.wgpu_errors),
            self.info,
        )
    }
}

#[cfg(feature = "gui")]
impl NativeRenderer {
    /// Projects all annotation labels resolved for the latest rendered frame.
    pub(crate) fn annotation_labels(
        &mut self,
        viewport: (f32, f32, f32, f32),
        scale: f32,
    ) -> &[ProjectedAnnotationLabel] {
        self.projected_labels.rebuild_for_frame(
            &self.state.uniforms.view_proj,
            viewport,
            self.render_scene.annotation_bundles(),
            scale,
        );
        self.projected_labels.labels()
    }

    /// Clears the host overlay while a captured viewport image replaces live rendering.
    pub(crate) fn clear_annotation_labels(&mut self) {
        self.projected_labels.clear();
    }

    /// Render the scene and return the result as a Slint image.
    /// Drain whatever FrameStats are ready right now (gated by the
    /// `patinae-render/stats` feature, which patinae enables by default).
    pub fn take_frame_stats_for_log(&self) -> Option<patinae_render::FrameStats> {
        self.state.take_frame_stats()
    }

    /// Return the renderer memory profile selected at construction.
    pub fn memory_profile(&self) -> RenderMemoryProfile {
        self.config.memory.profile
    }

    /// Return a renderer memory snapshot including desktop handoff textures.
    pub fn memory_snapshot(&self) -> GpuMemorySnapshot {
        let mut snapshot = self.state.memory_snapshot();
        if let Some((width, height)) = self.last_viewport_size {
            let bytes = estimate_texture_2d_bytes(width, height, VIEWPORT_FORMAT);
            let count = self.color_textures.len() as u64;
            snapshot.add_usage(
                GpuMemoryCategory::ViewportHandoff,
                GpuMemoryUsage::new(
                    bytes.saturating_mul(count),
                    bytes.saturating_mul(count),
                    bytes.saturating_mul(count),
                    count,
                ),
            );
        }
        if let Some(image) = self.viewport_gpu_image.as_ref() {
            snapshot.add_allocation(
                GpuMemoryCategory::PluginOrArtifact,
                estimate_texture_2d_bytes(image.width, image.height, VIEWPORT_FORMAT),
            );
        }
        snapshot
    }

    /// Return timings from the most recent renderer sync.
    pub fn last_sync_timings(&self) -> RenderSyncTimings {
        self.state.last_sync_timings()
    }

    pub fn take_memory_warnings(&mut self) -> Vec<String> {
        self.state.take_memory_warnings()
    }
}

#[cfg(all(test, feature = "gui"))]
mod tests;
