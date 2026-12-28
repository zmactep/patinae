//! WebViewer — the main WASM-exported type.
//!
//! Mirrors patinae's viewport: owns a `Session` + `CommandExecutor` and a
//! `patinae_render::RenderState` (held by `GpuState`).

use patinae_scene::manipulation::{
    label_target, TargetHighlight, ViewportBounds, ViewportCursor, ViewportManipulation,
    ViewportTargetId,
};
use std::cell::RefCell;
use std::collections::HashMap;

use serde::Serialize;
use wasm_bindgen::prelude::*;

use patinae_cmd::CommandExecutor;
use patinae_render::picking::readback::{PendingPick, PickReadbackTarget};
use patinae_render::{
    render_memory_policy_from_settings, FrameStatsHistory, PickOutcome, PickingMode,
    PickingStateKey, RenderConfig, RenderMemoryPolicy, RenderMemoryProfile,
    RenderMemoryRecoveryStage,
};
use patinae_scene::bridge::{CachedRenderScene, ProjectedAnnotationLabel, ProjectedSceneLabels};
use patinae_scene::{
    label_object_view, resolve_annotation_bundles, AnnotationColorSummary, CameraDelta, InputState,
    MeasurementKind, Object, PickHit, ResolvedAnnotationBundle, Session, SessionAdapter,
};

use crate::picking::PickHitInfo;

use crate::event;
use crate::gpu::GpuState;
use crate::render_loop;

#[path = "png.rs"]
mod png;
#[path = "tasks.rs"]
mod tasks;
use tasks::browser_task_runner;

// ---------------------------------------------------------------------------
// Serializable types returned to JS
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct OutputBatch {
    messages: Vec<OutputMsg>,
}

#[derive(Serialize)]
struct OutputMsg {
    level: &'static str,
    text: String,
}

#[derive(Serialize)]
struct ObjectInfo {
    name: String,
    object_type: &'static str,
    atom_count: usize,
    storage_mode: String,
    displayed_atom_count: usize,
    instance_count: usize,
    enabled: bool,
    measurement_kind: Option<&'static str>,
    entity_count: usize,
    has_unresolved_entities: bool,
    focus_disabled_reason: Option<&'static str>,
    color: [f32; 3],
    multicolor: bool,
    parent_group: Option<String>,
    has_representations: bool,
    can_focus: bool,
    can_color: bool,
    can_rename: bool,
    can_delete: bool,
    can_group: bool,
}

#[derive(Serialize)]
struct SequenceChain {
    object_name: String,
    chain_id: String,
    residues: Vec<SequenceResidue>,
}

#[derive(Serialize)]
struct SequenceResidue {
    resn: String,
    resv: i32,
    one_letter: String,
}

#[derive(Serialize)]
struct SelectionInfo {
    name: String,
    expression: String,
    visible: bool,
}

#[derive(serde::Deserialize)]
struct LabelBoundsInfo {
    owner_id: u32,
    insertion_ordinal: usize,
    width: f32,
    height: f32,
}

#[derive(Serialize)]
struct LabelInfo {
    x: f32,
    y: f32,
    text: String,
    color: [f32; 4],
    size: f32,
    alignment: &'static str,
    anchor_x: f32,
    anchor_y: f32,
    owner_id: u32,
    insertion_ordinal: usize,
    display_order: f64,
}

impl From<&ProjectedAnnotationLabel> for LabelInfo {
    fn from(label: &ProjectedAnnotationLabel) -> Self {
        let (anchor_x, anchor_y) = label.alignment.anchor_factors();
        Self {
            x: label.x,
            y: label.y,
            text: label.text.clone(),
            color: label.color,
            size: label.size,
            alignment: label.alignment.as_str(),
            anchor_x,
            anchor_y,
            owner_id: label.owner_id.get(),
            insertion_ordinal: label.insertion_ordinal,
            display_order: label.display_order as f64,
        }
    }
}

#[derive(Serialize)]
struct WebPerformanceSnapshot {
    render_count: u64,
    avg_render_ms: f32,
    median_render_ms: f32,
    p95_render_ms: f32,
    last_render_ms: f32,
    last_poll_picks_ms: f32,
    last_uniforms_ms: f32,
    last_prepare_ms: f32,
    last_sync_ms: f32,
    last_sync_scene_store_object_ms: f32,
    last_sync_scene_store_flush_ms: f32,
    last_sync_marking_resources_ms: f32,
    last_sync_rep_ms: f32,
    last_sync_map_ms: f32,
    last_sync_order_bounds_ms: f32,
    last_sync_compute_dispatch_ms: f32,
    last_sync_marker_lut_upload_bytes: u64,
    last_sync_marker_lut_upload_ranges: u32,
    last_sync_marker_lut_reallocated: bool,
    last_sync_scene_store_live_atoms: u64,
    last_sync_scene_store_allocated_atoms: u64,
    last_sync_scene_store_orphaned_atoms: u64,
    last_sync_scene_store_live_bonds: u64,
    last_sync_scene_store_allocated_bonds: u64,
    last_sync_scene_store_orphaned_bonds: u64,
    last_sync_scene_store_live_table_slots: u64,
    last_sync_scene_store_allocated_table_slots: u64,
    last_sync_scene_store_orphaned_table_slots: u64,
    last_sync_scene_store_live_bytes: u64,
    last_sync_scene_store_allocated_bytes: u64,
    last_sync_scene_store_orphaned_bytes: u64,
    last_sync_scene_store_capacity_bytes: u64,
    last_sync_scene_store_capacity_slack_bytes: u64,
    last_sync_scene_store_compacted: bool,
    last_sync_scene_store_compaction_reclaimed_bytes: u64,
    last_sync_scene_store_compaction_capacity_before_bytes: u64,
    last_sync_scene_store_compaction_capacity_after_bytes: u64,
    last_sync_scene_store_compaction_orphaned_before_bytes: u64,
    last_sync_scene_store_compaction_moved_objects: u64,
    sphere_lod_active: bool,
    sphere_lod_sample_shift: u32,
    sphere_lod_sample_stride: u32,
    sphere_lod_base_sample_shift: u32,
    sphere_lod_source_atom_count: u64,
    sphere_lod_instance_upper_bound: u64,
    sphere_lod_cull_upper_bound: u64,
    sphere_lod_viewport_visible_count: u64,
    sphere_lod_viewport_full_detail: bool,
    stick_lod_active: bool,
    stick_lod_sample_shift: u32,
    stick_lod_sample_stride: u32,
    stick_lod_base_sample_shift: u32,
    stick_lod_source_bond_count: u64,
    stick_lod_sampled_bond_upper_bound: u64,
    stick_lod_cull_upper_bound: u64,
    stick_lod_viewport_visible_count: u64,
    stick_lod_viewport_full_detail: bool,
    overlay_id_marked_only: bool,
    last_settings_ms: f32,
    last_acquire_ms: f32,
    last_encode_ms: f32,
    last_submit_present_ms: f32,
    hover_submitted: u64,
    hover_completed: u64,
    hover_stale: u64,
    hover_queued: u64,
    hover_deferred: u64,
    hover_throttle_active: bool,
    hover_cancelled: u64,
    click_submitted: u64,
    click_completed: u64,
    hover_pending: bool,
    click_pending: bool,
}

/// True when the hover state should be re-applied (the hit identity changed).
fn performance_now_ms() -> f64 {
    web_sys::window()
        .and_then(|window| window.performance())
        .map(|performance| performance.now())
        .unwrap_or(0.0)
}

fn parse_memory_profile_override(value: &str) -> Result<Option<RenderMemoryProfile>, JsValue> {
    let value = value.trim();
    if value.is_empty()
        || value.eq_ignore_ascii_case("auto")
        || value.eq_ignore_ascii_case("default")
    {
        return Ok(None);
    }
    value.parse::<RenderMemoryProfile>().map(Some).map_err(|_| {
        JsValue::from_str(&format!(
            "invalid render memory profile {value:?}: expected auto, performance, balanced, lite, or manual:<MiB>"
        ))
    })
}

async fn create_web_viewer(
    canvas_id: &str,
    picking_enabled: bool,
    selection_overlay_enabled: bool,
    memory_profile_override: Option<RenderMemoryProfile>,
) -> Result<WebViewer, JsValue> {
    let render_config = RenderConfig {
        picking: if picking_enabled {
            PickingMode::FullTarget
        } else {
            PickingMode::Disabled
        },
        selection_overlay: selection_overlay_enabled,
        ..Default::default()
    };
    let gpu = GpuState::from_canvas(canvas_id, render_config, memory_profile_override)
        .await
        .map_err(|e| JsValue::from_str(&e))?;

    let size = (gpu.surface_config.width, gpu.surface_config.height);
    let mut state = WebState::new(
        size,
        gpu.config.memory,
        picking_enabled,
        browser_task_runner(),
    );
    state.gpu = Some(gpu);
    Ok(WebViewer {
        state: std::rc::Rc::new(RefCell::new(state)),
    })
}

// ---------------------------------------------------------------------------
// WebViewer
// ---------------------------------------------------------------------------

/// The main web viewer — owns scene state, command executor, and GPU resources.
#[wasm_bindgen]
pub struct WebViewer {
    state: std::rc::Rc<RefCell<WebState>>,
}

struct WebState {
    png_in_progress: bool,
    closed: bool,
    tasks: patinae_cmd::tasks::TaskRunner,
    aborts: HashMap<patinae_cmd::tasks::TaskId, web_sys::AbortController>,
    task_listener: Option<js_sys::Function>,
    session: Session,
    executor: CommandExecutor,
    gpu: Option<GpuState>,
    auto_memory_policy: RenderMemoryPolicy,
    recovery: RenderMemoryRecoveryStage,
    last_registry_generation: u64,
    render_scene: CachedRenderScene,
    projected_labels: RefCell<ProjectedSceneLabels>,
    input: InputState,
    manipulation: ViewportManipulation,
    interaction_macos: bool,
    display_scale: f32,
    needs_redraw: bool,
    width: u32,
    height: u32,
    picking_enabled: bool,
    hover_hit: Option<PickHit>,
    /// In-flight GPU hover pick. New hover events while this is `Some` replace
    /// `queued_hover`, so the GPU readback pipeline never has more than one
    /// hover request in flight.
    pending_hover: Option<PendingPick>,
    /// Latest hover position received while a readback is in flight.
    queued_hover: Option<(u32, u32)>,
    /// Last in-viewport hover cursor position, used to re-query when the
    /// camera, scene, LOD, or viewport changes under a stationary pointer.
    last_hover_pos: Option<(u32, u32)>,
    /// Renderer picking state key captured when the last hover pick submitted.
    last_hover_state: Option<PickingStateKey>,
    /// In-flight GPU click pick. Same drop-while-busy rule.
    pending_click: Option<PendingPick>,
    /// Click hit collected by `poll_pending_picks` but not yet pulled by JS.
    /// Drained by `take_completed_pick`.
    last_completed_click: Option<Option<PickHitInfo>>,
    perf_history: FrameStatsHistory,
    last_render_ms: f32,
    last_poll_picks_ms: f32,
    last_render_timings: render_loop::WebRenderTimings,
    render_count: u64,
    hover_submitted: u64,
    hover_completed: u64,
    hover_stale: u64,
    hover_queued: u64,
    hover_deferred: u64,
    hover_cancelled: u64,
    click_submitted: u64,
    click_completed: u64,
    pending_warnings: Vec<String>,
    pending_output: Vec<OutputMsg>,
}

#[wasm_bindgen]
impl WebViewer {
    /// Create a new WebViewer bound to a `<canvas>` element.
    ///
    /// `picking_enabled = false` (default) drops hit-test picking readbacks
    /// and the half-res picking target. Selection overlay is controlled
    /// separately; silhouettes remain command/settings-driven.
    #[wasm_bindgen]
    pub async fn create(
        canvas_id: &str,
        picking_enabled: bool,
        selection_overlay_enabled: bool,
    ) -> Result<WebViewer, JsValue> {
        create_web_viewer(canvas_id, picking_enabled, selection_overlay_enabled, None).await
    }

    /// Create a WebViewer with an explicit renderer memory profile.
    ///
    /// Pass `"auto"` or an empty string to use adapter-based selection.
    /// Accepted forced profiles are `"performance"`, `"balanced"`, and `"lite"`.
    #[wasm_bindgen(js_name = createWithMemoryProfile)]
    pub async fn create_with_memory_profile(
        canvas_id: &str,
        picking_enabled: bool,
        selection_overlay_enabled: bool,
        memory_profile: &str,
    ) -> Result<WebViewer, JsValue> {
        create_web_viewer(
            canvas_id,
            picking_enabled,
            selection_overlay_enabled,
            parse_memory_profile_override(memory_profile)?,
        )
        .await
    }

    #[wasm_bindgen]
    pub fn render_frame(&mut self) {
        self.state.borrow_mut().render_frame()
    }

    #[wasm_bindgen]
    pub fn needs_redraw(&self) -> bool {
        self.state.borrow().needs_redraw()
    }

    #[wasm_bindgen]
    pub fn update_animations(&mut self, dt: f32) {
        self.state.borrow_mut().update_animations(dt)
    }

    #[wasm_bindgen]
    pub fn resize(&mut self, width: u32, height: u32) {
        self.state.borrow_mut().resize(width, height)
    }

    #[wasm_bindgen]
    /// Configures the host platform and physical pixels per logical UI pixel.
    pub fn configure_interaction(&mut self, macos: bool, scale: f32) {
        let mut state = self.state.borrow_mut();
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        if state.display_scale != scale {
            state.cancel_pointer();
        }
        state.interaction_macos = macos;
        state.display_scale = scale;
        state.input.set_macos(macos);
        state.needs_redraw = true;
    }

    /// Updates manipulation affordances even when the pointer is stationary.
    pub fn on_modifiers(&mut self, bits: u32) {
        self.state.borrow_mut().on_modifiers(bits);
    }

    /// Cancels input after focus loss, Escape, or lost pointer capture.
    pub fn cancel_pointer(&mut self) {
        self.state.borrow_mut().cancel_pointer();
    }

    /// Clears hover when the pointer leaves the viewport.
    pub fn leave_pointer(&mut self) {
        self.state.borrow_mut().manipulation.leave();
    }

    /// Returns the shared controller's cursor for the canvas.
    pub fn manipulation_cursor(&self) -> String {
        match self.state.borrow().manipulation.feedback().cursor {
            ViewportCursor::Default => "default",
            ViewportCursor::Grab => "grab",
            ViewportCursor::Grabbing => "grabbing",
        }
        .to_string()
    }

    /// Returns highlight strengths in the projected labels' paint order.
    pub fn label_highlights(&self) -> Vec<u8> {
        let state = self.state.borrow();
        let feedback = state.manipulation.feedback();
        let projected = state.projected_labels.borrow();
        projected
            .labels()
            .iter()
            .map(|label| {
                let id = ViewportTargetId::Label {
                    owner: label.owner_id,
                    entity: label.insertion_ordinal,
                };
                match feedback.highlight(id) {
                    TargetHighlight::None => 0,
                    TargetHighlight::Available => 1,
                    TargetHighlight::Active => 2,
                }
            })
            .collect()
    }

    /// Accepts actual DOM text extents; target selection remains in shared Rust.
    pub fn set_label_bounds(&mut self, bounds: JsValue) -> Result<(), JsValue> {
        let bounds: Vec<LabelBoundsInfo> = serde_wasm_bindgen::from_value(bounds)
            .map_err(|error| JsValue::from_str(&error.to_string()))?;
        let bounds: HashMap<_, _> = bounds
            .into_iter()
            .map(|bounds| ((bounds.owner_id, bounds.insertion_ordinal), bounds))
            .collect();
        let mut state = self.state.borrow_mut();
        let targets = state
            .projected_labels
            .borrow()
            .labels()
            .iter()
            .filter_map(|label| {
                let metrics = bounds.get(&(label.owner_id.get(), label.insertion_ordinal))?;
                let (ax, ay) = label.alignment.anchor_factors();
                label_target(
                    &state.session.registry,
                    label.owner_id,
                    label.insertion_ordinal,
                    ViewportBounds {
                        x: label.x / state.display_scale - ax * metrics.width,
                        y: label.y / state.display_scale - ay * metrics.height,
                        width: metrics.width,
                        height: metrics.height,
                    },
                    label.display_order,
                )
            })
            .collect();
        state.manipulation.set_targets(targets);
        Ok(())
    }

    pub fn on_mouse_down(&mut self, x: f32, y: f32, button: u32, modifiers: u32) {
        self.state
            .borrow_mut()
            .on_mouse_down(x, y, button, modifiers)
    }

    #[wasm_bindgen]
    pub fn on_mouse_move(&mut self, x: f32, y: f32, modifiers: u32) {
        self.state.borrow_mut().on_mouse_move(x, y, modifiers)
    }

    #[wasm_bindgen]
    pub fn on_mouse_up(&mut self, x: f32, y: f32, button: u32) -> bool {
        self.state.borrow_mut().on_mouse_up(x, y, button)
    }

    #[wasm_bindgen]
    pub fn on_wheel(&mut self, delta_y: f32, modifiers: u32) {
        self.state.borrow_mut().on_wheel(delta_y, modifiers)
    }

    #[wasm_bindgen]
    pub fn set_picking_enabled(&mut self, enabled: bool) {
        self.state.borrow_mut().set_picking_enabled(enabled)
    }

    #[wasm_bindgen]
    pub fn set_selection_overlay_enabled(&mut self, enabled: bool) {
        self.state
            .borrow_mut()
            .set_selection_overlay_enabled(enabled)
    }

    #[wasm_bindgen]
    pub fn process_hover(&mut self, screen_x: f32, screen_y: f32) {
        self.state.borrow_mut().process_hover(screen_x, screen_y)
    }

    #[wasm_bindgen]
    pub fn pick_at_screen(&mut self, screen_x: f32, screen_y: f32) -> JsValue {
        self.state.borrow_mut().pick_at_screen(screen_x, screen_y)
    }

    #[wasm_bindgen]
    pub fn take_completed_pick(&mut self) -> JsValue {
        self.state.borrow_mut().take_completed_pick()
    }

    #[wasm_bindgen]
    pub fn get_performance_snapshot(&self) -> JsValue {
        self.state.borrow().get_performance_snapshot()
    }

    #[wasm_bindgen]
    pub fn reset_performance_stats(&mut self) {
        self.state.borrow_mut().reset_performance_stats()
    }

    #[wasm_bindgen]
    pub fn poll_pending_picks(&mut self) {
        self.state.borrow_mut().poll_pending_picks()
    }

    #[wasm_bindgen]
    pub fn process_input(&mut self) {
        self.state.borrow_mut().process_input()
    }

    #[wasm_bindgen(js_name = takeWarnings)]
    pub fn take_warnings(&mut self) -> JsValue {
        self.state.borrow_mut().take_warnings()
    }

    #[wasm_bindgen]
    pub fn get_object_names(&self) -> JsValue {
        self.state.borrow().get_object_names()
    }

    #[wasm_bindgen]
    pub fn get_object_info(&self, name: &str) -> JsValue {
        self.state.borrow().get_object_info(name)
    }

    #[wasm_bindgen]
    pub fn get_object_infos(&self) -> JsValue {
        self.state.borrow().get_object_infos()
    }

    #[wasm_bindgen]
    pub fn get_label_object(&self, name: &str) -> JsValue {
        self.state.borrow().get_label_object(name)
    }

    #[wasm_bindgen]
    pub fn get_sequence_data(&self) -> JsValue {
        self.state.borrow().get_sequence_data()
    }

    #[wasm_bindgen]
    pub fn get_movie_state(&self) -> JsValue {
        self.state.borrow().get_movie_state()
    }

    #[wasm_bindgen]
    pub fn get_selection_list(&self) -> JsValue {
        self.state.borrow().get_selection_list()
    }

    #[wasm_bindgen]
    pub fn count_atoms(&self, selection: &str) -> Result<usize, JsValue> {
        self.state.borrow_mut().count_atoms(selection)
    }

    #[wasm_bindgen]
    pub fn get_labels(&self) -> JsValue {
        self.state.borrow().get_labels()
    }
}

impl WebState {
    fn new(
        (width, height): (u32, u32),
        auto_memory_policy: RenderMemoryPolicy,
        picking_enabled: bool,
        tasks: patinae_cmd::tasks::TaskRunner,
    ) -> Self {
        let mut session = Session::new();
        session.camera.resize_viewport(width, height);

        let recovery = RenderMemoryRecoveryStage::normal(auto_memory_policy.profile);
        let last_registry_generation = session.registry.generation();
        let mut executor = CommandExecutor::new();
        patinae_cmd::commands::io::register_download_handler(
            executor.registry_mut(),
            tasks::download_file,
        );

        Self {
            session,
            executor,
            gpu: None,
            auto_memory_policy,
            recovery,
            last_registry_generation,
            render_scene: CachedRenderScene::default(),
            projected_labels: RefCell::new(ProjectedSceneLabels::default()),
            input: InputState::new(),
            manipulation: ViewportManipulation::default(),
            interaction_macos: false,
            display_scale: 1.0,
            needs_redraw: true,
            width,
            height,
            picking_enabled,
            hover_hit: None,
            pending_hover: None,
            queued_hover: None,
            last_hover_pos: None,
            last_hover_state: None,
            pending_click: None,
            last_completed_click: None,
            perf_history: FrameStatsHistory::with_default_capacity(),
            last_render_ms: 0.0,
            last_poll_picks_ms: 0.0,
            last_render_timings: render_loop::WebRenderTimings::default(),
            render_count: 0,
            hover_submitted: 0,
            hover_completed: 0,
            hover_stale: 0,
            hover_queued: 0,
            hover_deferred: 0,
            hover_cancelled: 0,
            click_submitted: 0,
            click_completed: 0,
            pending_warnings: Vec::new(),
            pending_output: Vec::new(),
            tasks,
            aborts: HashMap::new(),
            task_listener: None,
            png_in_progress: false,
            closed: false,
        }
    }

    // =======================================================================
    // Rendering
    // =======================================================================

    /// Render one frame to the canvas.
    pub fn render_frame(&mut self) {
        let t0 = performance_now_ms();
        if self.prepare_frame_memory().is_err() {
            self.needs_redraw = false;
            return;
        }
        // Drain any GPU pick readbacks that completed since the last frame.
        let poll_t0 = performance_now_ms();
        self.poll_pending_picks();
        self.last_poll_picks_ms = (performance_now_ms() - poll_t0).max(0.0) as f32;

        let result = match &mut self.gpu {
            Some(gpu) => render_loop::render_frame(gpu, &mut self.session, &mut self.render_scene),
            None => return,
        };

        match result {
            Ok(timings) => {
                self.last_render_timings = timings;
                self.needs_redraw = false;
                self.recovery.record_success();
                self.drain_memory_warnings();
            }
            Err(e) => {
                log::warn!("Render error: {:?}", e);
                match e {
                    render_loop::WebSurfaceStatus::ResourceLimit => {
                        // A scene or setting change can trigger a new attempt.
                        self.needs_redraw = false;
                    }
                    render_loop::WebSurfaceStatus::Lost
                    | render_loop::WebSurfaceStatus::Outdated => {
                        if let Some(gpu) = &mut self.gpu {
                            gpu.resize(self.width, self.height);
                        }
                        self.needs_redraw = true;
                    }
                    render_loop::WebSurfaceStatus::Timeout
                    | render_loop::WebSurfaceStatus::Occluded
                    | render_loop::WebSurfaceStatus::Validation => {
                        self.needs_redraw = true;
                    }
                }
                self.drain_memory_warnings();
            }
        }
        let render_ms = (performance_now_ms() - t0).max(0.0) as f32;
        self.last_render_ms = render_ms;
        self.perf_history.push(render_ms);
        self.render_count = self.render_count.saturating_add(1);
    }

    /// Applies current session settings before any live or offscreen GPU work.
    fn prepare_frame_memory(&mut self) -> Result<(), &'static str> {
        self.refresh_recovery_for_scene_change();
        self.apply_runtime_memory_policy();
        if self.recovery.is_blocked() {
            return Err("Rendering is blocked after GPU memory exhaustion");
        }
        Ok(())
    }

    fn apply_runtime_memory_policy(&mut self) {
        let requested =
            render_memory_policy_from_settings(&self.session.settings, self.auto_memory_policy);
        if self.gpu.is_none() || !self.recovery.request_profile(requested.profile) {
            return;
        }
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.rebuild_with_memory_policy(requested);
            gpu.resize(self.width, self.height);
        }
        self.reset_pending_gpu_picks_for_new_renderer();
        self.session.registry.mark_all_dirty();
        self.last_registry_generation = self.session.registry.generation();
        self.needs_redraw = true;
        self.pending_warnings.push(format!(
            "Renderer memory profile switched to {} by user setting.",
            requested.profile
        ));
    }

    fn drain_memory_warnings(&mut self) {
        if let Some(gpu) = self.gpu.as_mut() {
            self.pending_warnings.extend(gpu.take_memory_warnings());
        }
    }

    fn refresh_recovery_for_scene_change(&mut self) {
        let generation = self.session.registry.generation();
        if generation == self.last_registry_generation {
            return;
        }
        self.last_registry_generation = generation;
        if self.recovery.is_normal() {
            return;
        }

        let base_profile = self.recovery.base_profile();
        let previous_profile = self.recovery.effective_profile();
        self.recovery.reset(base_profile);
        if previous_profile != base_profile {
            if let Some(gpu) = &mut self.gpu {
                gpu.rebuild_with_memory_profile(base_profile);
                gpu.resize(self.width, self.height);
            }
            self.reset_pending_gpu_picks_for_new_renderer();
        } else {
            self.cancel_pending_gpu_picks();
        }
        self.session.registry.mark_all_dirty();
        self.last_registry_generation = self.session.registry.generation();
        self.needs_redraw = true;
        log::info!(
            "WebGPU memory recovery reset after scene generation changed; baseline profile={}",
            base_profile
        );
    }

    /// Keep cancelled tokens until the GPU readbacks have been drained.
    fn cancel_pending_gpu_picks(&mut self) {
        if let Some(pending) = &mut self.pending_hover {
            pending.cancel();
        }
        if let Some(pending) = &mut self.pending_click {
            pending.cancel();
        }
        self.queued_hover = None;
        self.last_hover_state = None;
    }

    /// Release all pending pick tokens immediately after the renderer itself
    /// has been rebuilt or replaced (so previous GPU readback slots no longer
    /// exist).
    fn reset_pending_gpu_picks_for_new_renderer(&mut self) {
        self.pending_hover = None;
        self.queued_hover = None;
        self.last_hover_state = None;
        self.pending_click = None;
    }

    /// Returns true when the scene has changed and needs a re-render.
    pub fn needs_redraw(&self) -> bool {
        self.needs_redraw
    }

    /// Advance movie playback, rock animation, and camera interpolation.
    pub fn update_animations(&mut self, dt: f32) {
        if self.session.update_animations(dt).needs_redraw {
            self.needs_redraw = true;
        }
    }

    /// Handle canvas resize.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.width = width.max(1);
        self.height = height.max(1);
        if let Some(gpu) = &mut self.gpu {
            gpu.resize(self.width, self.height);
        }
        self.session.camera.resize_viewport(self.width, self.height);
        self.needs_redraw = true;
    }

    // =======================================================================
    // Input events
    // =======================================================================

    fn on_modifiers(&mut self, bits: u32) {
        let modifiers = event::modifiers_from_bits(bits);
        self.input.handle_modifiers(modifiers);
        self.manipulation
            .set_modifiers(modifiers, self.interaction_macos);
        if self.manipulation.is_reserved() {
            self.cancel_pending_gpu_picks();
            self.apply_hover_hit(None);
        }
    }

    fn cancel_pointer(&mut self) {
        self.manipulation.cancel();
        self.input.reset();
        self.clear_pointer_picks();
    }

    fn clear_pointer_picks(&mut self) {
        self.cancel_pending_gpu_picks();
        self.last_hover_pos = None;
        self.apply_hover_hit(None);
    }

    pub fn on_mouse_down(&mut self, x: f32, y: f32, button: u32, modifiers: u32) {
        self.on_modifiers(modifiers);
        if button == 0 {
            self.manipulation.press([x, y], &self.session.registry);
        }
        event::handle_mouse_down(&mut self.input, x, y, button, modifiers);
        self.needs_redraw = true;
    }

    pub fn on_mouse_move(&mut self, x: f32, y: f32, modifiers: u32) {
        self.on_modifiers(modifiers);
        event::handle_manipulation_motion(
            &mut self.manipulation,
            &mut self.session.registry,
            [x, y],
            [
                self.width as f32 / self.display_scale,
                self.height as f32 / self.display_scale,
            ],
        );
        event::handle_mouse_move(&mut self.input, x, y, modifiers);
        if self.input.any_button_pressed() {
            self.needs_redraw = true;
        }
    }

    pub fn on_mouse_up(&mut self, x: f32, y: f32, button: u32) -> bool {
        event::handle_manipulation_motion(
            &mut self.manipulation,
            &mut self.session.registry,
            [x, y],
            [
                self.width as f32 / self.display_scale,
                self.height as f32 / self.display_scale,
            ],
        );
        let mut consumed = self.input.manipulation_reserved() || self.manipulation.is_reserved();
        if button == 0 {
            consumed |= self.manipulation.release();
        }
        event::handle_mouse_up(&mut self.input, x, y, button);
        self.needs_redraw = true;
        consumed
    }

    pub fn on_wheel(&mut self, delta_y: f32, modifiers: u32) {
        event::handle_wheel(&mut self.input, delta_y, modifiers);
        self.needs_redraw = true;
    }

    // =======================================================================
    // Picking
    // =======================================================================

    /// Enable or disable cursor-based atom picking (default: disabled).
    pub fn set_picking_enabled(&mut self, enabled: bool) {
        if self.picking_enabled && !enabled {
            self.clear_pointer_picks();
        }
        self.picking_enabled = enabled;
    }

    /// Enable or disable the visible selection / hover overlay. Hit-test
    /// picking remains controlled by `set_picking_enabled`.
    pub fn set_selection_overlay_enabled(&mut self, enabled: bool) {
        if let Some(gpu) = &mut self.gpu {
            gpu.config.selection_overlay = enabled;
            gpu.state.set_selection_overlay_enabled(enabled);
        }
        self.needs_redraw = true;
    }

    /// Update hover indicators by submitting a GPU pick at physical-pixel
    /// coordinates.
    pub fn process_hover(&mut self, screen_x: f32, screen_y: f32) {
        if !self.picking_enabled
            || self.input.any_button_pressed()
            || self.manipulation.is_reserved()
        {
            return;
        }
        if screen_x < 0.0 || screen_y < 0.0 {
            self.cancel_hover_request();
            return;
        }
        let x = screen_x as u32;
        let y = screen_y as u32;
        if x >= self.width || y >= self.height {
            self.cancel_hover_request();
            return;
        }
        if self.gpu.is_none() {
            return;
        }

        self.last_hover_pos = Some((x, y));
        self.queue_or_submit_hover(x, y);
    }

    fn cancel_hover_request(&mut self) {
        if let Some(pending) = &mut self.pending_hover {
            pending.cancel();
        }
        self.hover_cancelled = self.hover_cancelled.saturating_add(1);
        self.queued_hover = None;
        self.last_hover_pos = None;
        self.last_hover_state = None;
        self.apply_hover_hit(None);
    }

    /// Apply the hover-target / sele-overlap effects of a hover pick result.
    fn apply_hover_hit(&mut self, new_hit: Option<PickHit>) {
        let mode = self.session.settings.ui.mouse_selection_mode;
        self.session.set_hover_from_pick(new_hit.as_ref(), mode);
        self.hover_hit = new_hit;
        self.needs_redraw = true;
    }

    /// Submit a GPU click pick at physical-pixel canvas coordinates.
    /// Returns `null` immediately — the actual hit lands asynchronously
    /// via `take_completed_pick()`.
    pub fn pick_at_screen(&mut self, screen_x: f32, screen_y: f32) -> JsValue {
        if !self.picking_enabled
            || self.manipulation.is_reserved()
            || self.input.manipulation_reserved()
        {
            return JsValue::NULL;
        }
        if self.pending_click.is_none() {
            let x = screen_x.max(0.0) as u32;
            let y = screen_y.max(0.0) as u32;
            if x < self.width && y < self.height {
                self.submit_gpu_pick(x, y, PickReadbackTarget::Click);
            }
        }
        JsValue::NULL
    }

    /// Drain the most recent GPU click pick result.
    pub fn take_completed_pick(&mut self) -> JsValue {
        match self.last_completed_click.take() {
            Some(Some(info)) => serde_wasm_bindgen::to_value(&info).unwrap_or(JsValue::NULL),
            Some(None) => JsValue::NULL,
            None => JsValue::UNDEFINED,
        }
    }

    /// Return debug performance counters for browser-side perf harnesses.
    pub fn get_performance_snapshot(&self) -> JsValue {
        let sphere_lod = self
            .gpu
            .as_ref()
            .map(|gpu| gpu.state.sphere_lod_diagnostics())
            .unwrap_or_default();
        let stick_lod = self
            .gpu
            .as_ref()
            .map(|gpu| gpu.state.stick_lod_diagnostics())
            .unwrap_or_default();
        let scene_fragmentation = self
            .last_render_timings
            .sync_detail
            .scene_store_fragmentation;
        let scene_compaction = self.last_render_timings.sync_detail.scene_store_compaction;
        let snapshot = WebPerformanceSnapshot {
            render_count: self.render_count,
            avg_render_ms: self.perf_history.avg_ms(),
            median_render_ms: self.perf_history.percentile_ms(0.5),
            p95_render_ms: self.perf_history.percentile_ms(0.95),
            last_render_ms: self.last_render_ms,
            last_poll_picks_ms: self.last_poll_picks_ms,
            last_uniforms_ms: self.last_render_timings.uniforms_ms,
            last_prepare_ms: self.last_render_timings.prepare_ms,
            last_sync_ms: self.last_render_timings.sync_ms,
            last_sync_scene_store_object_ms: self
                .last_render_timings
                .sync_detail
                .scene_store_object_sync_ms,
            last_sync_scene_store_flush_ms: self
                .last_render_timings
                .sync_detail
                .scene_store_flush_ms,
            last_sync_marking_resources_ms: self
                .last_render_timings
                .sync_detail
                .marking_resources_ms,
            last_sync_rep_ms: self.last_render_timings.sync_detail.rep_sync_ms,
            last_sync_map_ms: self.last_render_timings.sync_detail.map_sync_ms,
            last_sync_order_bounds_ms: self.last_render_timings.sync_detail.order_bounds_ms,
            last_sync_compute_dispatch_ms: self.last_render_timings.sync_detail.compute_dispatch_ms,
            last_sync_marker_lut_upload_bytes: self
                .last_render_timings
                .sync_detail
                .marker_lut_upload_bytes,
            last_sync_marker_lut_upload_ranges: self
                .last_render_timings
                .sync_detail
                .marker_lut_upload_ranges,
            last_sync_marker_lut_reallocated: self
                .last_render_timings
                .sync_detail
                .marker_lut_reallocated,
            last_sync_scene_store_live_atoms: scene_fragmentation.live_atoms,
            last_sync_scene_store_allocated_atoms: scene_fragmentation.allocated_atoms,
            last_sync_scene_store_orphaned_atoms: scene_fragmentation.orphaned_atoms,
            last_sync_scene_store_live_bonds: scene_fragmentation.live_bonds,
            last_sync_scene_store_allocated_bonds: scene_fragmentation.allocated_bonds,
            last_sync_scene_store_orphaned_bonds: scene_fragmentation.orphaned_bonds,
            last_sync_scene_store_live_table_slots: scene_fragmentation.live_table_slots,
            last_sync_scene_store_allocated_table_slots: scene_fragmentation.allocated_table_slots,
            last_sync_scene_store_orphaned_table_slots: scene_fragmentation.orphaned_table_slots,
            last_sync_scene_store_live_bytes: scene_fragmentation.live_bytes,
            last_sync_scene_store_allocated_bytes: scene_fragmentation.allocated_bytes,
            last_sync_scene_store_orphaned_bytes: scene_fragmentation.orphaned_bytes,
            last_sync_scene_store_capacity_bytes: scene_fragmentation.capacity_bytes,
            last_sync_scene_store_capacity_slack_bytes: scene_fragmentation.capacity_slack_bytes,
            last_sync_scene_store_compacted: scene_compaction.ran,
            last_sync_scene_store_compaction_reclaimed_bytes: scene_compaction.reclaimed_bytes,
            last_sync_scene_store_compaction_capacity_before_bytes: scene_compaction
                .capacity_before_bytes,
            last_sync_scene_store_compaction_capacity_after_bytes: scene_compaction
                .capacity_after_bytes,
            last_sync_scene_store_compaction_orphaned_before_bytes: scene_compaction
                .orphaned_before_bytes,
            last_sync_scene_store_compaction_moved_objects: scene_compaction.moved_objects,
            sphere_lod_active: sphere_lod.active,
            sphere_lod_sample_shift: sphere_lod.sample_shift,
            sphere_lod_sample_stride: sphere_lod.sample_stride,
            sphere_lod_base_sample_shift: sphere_lod.base_sample_shift,
            sphere_lod_source_atom_count: sphere_lod.source_atom_count,
            sphere_lod_instance_upper_bound: sphere_lod.instance_upper_bound,
            sphere_lod_cull_upper_bound: sphere_lod.cull_upper_bound,
            sphere_lod_viewport_visible_count: sphere_lod.viewport_visible_count,
            sphere_lod_viewport_full_detail: sphere_lod.viewport_full_detail,
            stick_lod_active: stick_lod.active,
            stick_lod_sample_shift: stick_lod.sample_shift,
            stick_lod_sample_stride: stick_lod.sample_stride,
            stick_lod_base_sample_shift: stick_lod.base_sample_shift,
            stick_lod_source_bond_count: stick_lod.source_bond_count,
            stick_lod_sampled_bond_upper_bound: stick_lod.sampled_bond_upper_bound,
            stick_lod_cull_upper_bound: stick_lod.cull_upper_bound,
            stick_lod_viewport_visible_count: stick_lod.viewport_visible_count,
            stick_lod_viewport_full_detail: stick_lod.viewport_full_detail,
            overlay_id_marked_only: false,
            last_settings_ms: self.last_render_timings.settings_ms,
            last_acquire_ms: self.last_render_timings.acquire_ms,
            last_encode_ms: self.last_render_timings.encode_ms,
            last_submit_present_ms: self.last_render_timings.submit_present_ms,
            hover_submitted: self.hover_submitted,
            hover_completed: self.hover_completed,
            hover_stale: self.hover_stale,
            hover_queued: self.hover_queued,
            hover_deferred: self.hover_deferred,
            hover_throttle_active: self
                .gpu
                .as_ref()
                .is_some_and(|gpu| gpu.state.hover_throttle_active()),
            hover_cancelled: self.hover_cancelled,
            click_submitted: self.click_submitted,
            click_completed: self.click_completed,
            hover_pending: self.pending_hover.is_some(),
            click_pending: self.pending_click.is_some(),
        };
        serde_wasm_bindgen::to_value(&snapshot).unwrap_or(JsValue::NULL)
    }

    /// Clear debug performance counters for the next harness scenario.
    pub fn reset_performance_stats(&mut self) {
        self.perf_history.clear();
        self.last_render_ms = 0.0;
        self.last_poll_picks_ms = 0.0;
        self.last_render_timings = render_loop::WebRenderTimings::default();
        self.render_count = 0;
        self.hover_submitted = 0;
        self.hover_completed = 0;
        self.hover_stale = 0;
        self.hover_queued = 0;
        self.hover_deferred = 0;
        self.hover_cancelled = 0;
        self.click_submitted = 0;
        self.click_completed = 0;
    }

    /// Run the same session-side effects that the CPU `pick_at_screen` runs
    /// for a click hit (selection command + indicator hit info).
    fn apply_click_hit(&mut self, hit: Option<PickHit>) -> Option<PickHitInfo> {
        let hit_info = hit.as_ref().and_then(|hit| {
            let object = self.session.registry.get_molecule(&hit.object_name)?;
            let mode = self.session.settings.ui.mouse_selection_mode.into();
            Some(PickHitInfo::from_hit(hit, mode, object.molecule()))
        });
        let mut adapter = SessionAdapter {
            session: &mut self.session,
            render_context: None,
            default_size: (self.width, self.height),
            needs_redraw: &mut self.needs_redraw,
        };
        let result =
            patinae_cmd::commands::picking::selection_command_for_pick(&adapter, hit.as_ref())
                .and_then(|command| {
                    if let Some(command) = command {
                        self.executor
                            .do_with_options(&mut adapter, &command, true)?;
                    }
                    Ok(())
                });
        if let Err(error) = result {
            log::warn!("Selection pick failed: {error}");
        }

        self.needs_redraw = true;
        hit_info
    }

    /// Submit a GPU pick pass via patinae-render's async API. The resulting
    /// `PendingPick` is stored in either `pending_hover` or `pending_click`;
    /// `poll_pending_picks` drains it once the GPU readback lands.
    fn submit_gpu_pick(&mut self, x: u32, y: u32, target: PickReadbackTarget) {
        if !self.picking_enabled {
            return;
        }
        let gpu = match self.gpu.as_mut() {
            Some(g) => g,
            None => return,
        };
        let Some(pending) = gpu.state.submit_pick_with_target(x, y, target) else {
            return;
        };
        if target == PickReadbackTarget::Click {
            self.click_submitted = self.click_submitted.saturating_add(1);
            self.pending_click = Some(pending);
        } else {
            self.queued_hover = None;
            self.hover_submitted = self.hover_submitted.saturating_add(1);
            self.last_hover_state = Some(gpu.state.picking_state_key());
            self.pending_hover = Some(pending);
        }
    }

    fn queue_or_submit_hover(&mut self, x: u32, y: u32) {
        self.queued_hover = Some((x, y));
        if self.pending_hover.is_some() {
            self.hover_queued = self.hover_queued.saturating_add(1);
            return;
        }
        self.submit_queued_hover_if_due();
        if self.queued_hover.is_some() {
            self.hover_deferred = self.hover_deferred.saturating_add(1);
        }
    }

    fn submit_queued_hover_if_due(&mut self) {
        if self.pending_hover.is_some() {
            return;
        }
        let Some((x, y)) = self.queued_hover else {
            return;
        };
        self.submit_gpu_pick(x, y, PickReadbackTarget::Hover);
    }

    fn finish_hover_pick(&mut self, outcome: PickOutcome) {
        self.pending_hover = None;

        let hit = self
            .render_scene
            .resolve_pick(outcome, &self.session)
            .resolved();
        if let Some(hit) = hit {
            self.hover_completed = self.hover_completed.saturating_add(1);
            if self.hover_hit.as_ref().map(PickHit::source_atom)
                != hit.as_ref().map(PickHit::source_atom)
            {
                self.apply_hover_hit(hit);
            }
        } else {
            self.hover_stale = self.hover_stale.saturating_add(1);
            if self.queued_hover.is_none()
                && !self.input.any_button_pressed()
                && !self.manipulation.is_reserved()
            {
                self.queued_hover = self.last_hover_pos;
            }
        }
    }

    fn finish_click_pick(&mut self, outcome: PickOutcome) {
        self.pending_click = None;
        if let Some(hit) = self
            .render_scene
            .resolve_pick(outcome, &self.session)
            .resolved()
        {
            self.last_completed_click = Some(self.apply_click_hit(hit));
            self.click_completed = self.click_completed.saturating_add(1);
        }
    }

    /// Try to drain any in-flight GPU picks. JS calls this every rAF so
    /// readbacks complete even when no visible redraw is pending.
    pub fn poll_pending_picks(&mut self) {
        // Hover.
        let hover_outcome = match (self.pending_hover.as_ref(), self.gpu.as_ref()) {
            (Some(pending), Some(gpu)) => gpu.state.try_collect_pick(pending),
            _ => None,
        };
        if let Some(outcome) = hover_outcome {
            self.finish_hover_pick(outcome);
        }
        if self.pending_hover.is_none()
            && self.queued_hover.is_none()
            && !self.input.any_button_pressed()
            && !self.manipulation.is_reserved()
        {
            if let (Some((x, y)), Some(gpu)) = (self.last_hover_pos, self.gpu.as_ref()) {
                if self.last_hover_state != Some(gpu.state.picking_state_key()) {
                    self.queued_hover = Some((x, y));
                }
            }
        }
        self.submit_queued_hover_if_due();

        // Click.
        let click_outcome = match (self.pending_click.as_ref(), self.gpu.as_ref()) {
            (Some(pending), Some(gpu)) => gpu.state.try_collect_pick(pending),
            _ => None,
        };
        if let Some(outcome) = click_outcome {
            self.finish_click_pick(outcome);
        }
    }

    /// Process accumulated input deltas and update the camera.
    pub fn process_input(&mut self) {
        let deltas = self.input.take_camera_deltas();
        let screen_vertex_scale = self.session.camera.screen_vertex_scale(self.height as f32);
        for delta in deltas {
            match delta {
                CameraDelta::Rotate { x, y } => {
                    self.session.camera.rotate_x(x);
                    self.session.camera.rotate_y(y);
                }
                CameraDelta::Translate(v) => {
                    let scaled = lin_alg::f32::Vec3::new(
                        v.x * screen_vertex_scale * self.input.pan_sensitivity,
                        v.y * screen_vertex_scale * self.input.pan_sensitivity,
                        v.z * screen_vertex_scale * self.input.pan_sensitivity,
                    );
                    self.session.camera.translate(scaled);
                }
                CameraDelta::Zoom(z) => {
                    self.session.camera.zoom(z);
                }
                CameraDelta::Clip { front, back } => {
                    let view = self.session.camera.view_mut();
                    view.clip_front = (view.clip_front + front).max(0.01);
                    view.clip_back = (view.clip_back + back).max(view.clip_front + 0.01);
                }
                CameraDelta::SlabScale(raw_delta) => {
                    let mws = self.session.settings.ui.mouse_wheel_scale;
                    let scale = (1.0 + 0.04 * mws * raw_delta).clamp(0.5, 2.0);

                    let view = self.session.camera.view_mut();
                    let distance = view.position.z;
                    let half = ((view.clip_back - view.clip_front) * 0.5).max(0.1);
                    let new_half = (half * scale).max(2.0);

                    view.clip_front = (distance - new_half).max(0.01);
                    view.clip_back = (distance + new_half).max(view.clip_front + 0.1);
                }
            }
            self.needs_redraw = true;
        }
    }

    // =======================================================================
    // Commands
    // =======================================================================

    /// Drain renderer warnings produced outside direct command execution.
    pub fn take_warnings(&mut self) -> JsValue {
        self.drain_memory_warnings();
        let messages = self
            .pending_warnings
            .drain(..)
            .map(|text| OutputMsg {
                level: "warning",
                text,
            })
            .chain(self.pending_output.drain(..))
            .collect();
        serde_wasm_bindgen::to_value(&OutputBatch { messages }).unwrap_or(JsValue::NULL)
    }

    /// Load molecular or map data from bytes.
    fn load_data(&mut self, data: &[u8], name: &str, format: &str) -> Result<(), JsValue> {
        let options = patinae_cmd::loading::LoadOptions::from(&self.session.settings);
        let mut adapter = SessionAdapter {
            session: &mut self.session,
            render_context: None,
            default_size: (self.width, self.height),
            needs_redraw: &mut self.needs_redraw,
        };
        let warnings = patinae_cmd::commands::io::apply_loaded_data(
            &mut adapter,
            data,
            name,
            format,
            options,
            Some(self.executor.dynamic_settings()),
        )
        .map_err(|error| JsValue::from_str(&error.to_string()))?;
        self.pending_warnings.extend(warnings);
        self.needs_redraw = true;
        Ok(())
    }

    // =======================================================================
    // State queries
    // =======================================================================

    pub fn get_object_names(&self) -> JsValue {
        let names: Vec<String> = self
            .session
            .registry
            .names()
            .map(|s| s.to_string())
            .collect();
        serde_wasm_bindgen::to_value(&names).unwrap_or(JsValue::NULL)
    }

    pub fn get_object_info(&self, name: &str) -> JsValue {
        object_info_for_session(&self.session, name)
            .and_then(|info| serde_wasm_bindgen::to_value(&info).ok())
            .unwrap_or(JsValue::NULL)
    }

    pub fn get_object_infos(&self) -> JsValue {
        serde_wasm_bindgen::to_value(&object_infos_for_session(&self.session))
            .unwrap_or(JsValue::NULL)
    }

    pub fn get_label_object(&self, name: &str) -> JsValue {
        label_object_view(
            &self.session.registry,
            &self.session.settings,
            &self.session.named_palette,
            name,
        )
        .and_then(|label| serde_wasm_bindgen::to_value(&label).ok())
        .unwrap_or(JsValue::NULL)
    }

    pub fn get_sequence_data(&self) -> JsValue {
        let mut chains: Vec<SequenceChain> = Vec::new();

        for name in self.session.registry.names() {
            if let Some(mol_obj) = self.session.registry.get_molecule(name) {
                let mol = mol_obj.molecule();
                let mut chain_map: std::collections::BTreeMap<String, Vec<SequenceResidue>> =
                    std::collections::BTreeMap::new();

                let mut last_resv: Option<(String, i32)> = None;
                for atom in mol.atoms() {
                    let chain = atom.residue.key.chain.clone();
                    let resv = atom.residue.key.resv;
                    if last_resv.as_ref() == Some(&(chain.clone(), resv)) {
                        continue;
                    }
                    last_resv = Some((chain.clone(), resv));

                    if patinae_mol::is_water(&atom.residue.resn)
                        || patinae_mol::is_ion(&atom.residue.resn)
                    {
                        continue;
                    }

                    let one_letter = patinae_mol::residue_to_char(&atom.residue.resn).to_string();

                    chain_map
                        .entry(chain.clone())
                        .or_default()
                        .push(SequenceResidue {
                            resn: atom.residue.resn.clone(),
                            resv,
                            one_letter,
                        });
                }

                for (chain_id, residues) in chain_map {
                    chains.push(SequenceChain {
                        object_name: name.to_string(),
                        chain_id,
                        residues,
                    });
                }
            }
        }

        serde_wasm_bindgen::to_value(&chains).unwrap_or(JsValue::NULL)
    }

    pub fn get_movie_state(&self) -> JsValue {
        serde_wasm_bindgen::to_value(&self.session.movie_state_snapshot()).unwrap_or(JsValue::NULL)
    }

    pub fn get_selection_list(&self) -> JsValue {
        let mut list: Vec<SelectionInfo> = self
            .session
            .selections
            .iter()
            .map(|(name, entry)| SelectionInfo {
                name: name.clone(),
                expression: entry.expression.clone(),
                visible: entry.visible,
            })
            .collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        serde_wasm_bindgen::to_value(&list).unwrap_or(JsValue::NULL)
    }

    pub fn count_atoms(&mut self, selection: &str) -> Result<usize, JsValue> {
        let adapter = SessionAdapter {
            session: &mut self.session,
            render_context: None,
            default_size: (self.width, self.height),
            needs_redraw: &mut self.needs_redraw,
        };
        patinae_cmd::commands::selecting::evaluate_selection(&adapter, selection)
            .map(|results| results.iter().map(|(_, mask)| mask.count()).sum())
            .map_err(|error| JsValue::from_str(&error.to_string()))
    }

    pub fn get_labels(&self) -> JsValue {
        let Some(gpu) = &self.gpu else {
            return JsValue::NULL;
        };
        let viewport = (0.0, 0.0, self.width as f32, self.height as f32);
        let mut projected = self.projected_labels.borrow_mut();
        projected.rebuild_for_frame(
            &gpu.state.uniforms.view_proj,
            viewport,
            self.render_scene.annotation_bundles(),
            self.display_scale,
        );
        let labels = projected
            .labels()
            .iter()
            .map(LabelInfo::from)
            .collect::<Vec<_>>();

        serde_wasm_bindgen::to_value(&labels).unwrap_or(JsValue::NULL)
    }
}

const fn measurement_kind_name(kind: MeasurementKind) -> &'static str {
    match kind {
        MeasurementKind::Distance => "distance",
        MeasurementKind::Angle => "angle",
        MeasurementKind::Dihedral => "dihedral",
    }
}

fn object_info_for_session(session: &Session, name: &str) -> Option<ObjectInfo> {
    let annotations = if session.registry.get_measurement(name).is_some()
        || session.registry.get_label(name).is_some()
    {
        resolve_annotation_bundles(&session.registry, &session.settings, &session.named_palette)
    } else {
        Vec::new()
    };
    let bundle = annotations.iter().find(|bundle| bundle.owner_name == name);
    object_info_for_session_with_bundle(session, name, bundle)
}

fn object_infos_for_session(session: &Session) -> Vec<ObjectInfo> {
    let annotations =
        resolve_annotation_bundles(&session.registry, &session.settings, &session.named_palette);
    let annotations_by_owner = annotations
        .iter()
        .map(|bundle| (bundle.owner_name.as_str(), bundle))
        .collect::<HashMap<_, _>>();
    session
        .registry
        .names()
        .filter_map(|name| {
            object_info_for_session_with_bundle(
                session,
                name,
                annotations_by_owner.get(name).copied(),
            )
        })
        .collect()
}

fn object_info_for_session_with_bundle(
    session: &Session,
    name: &str,
    bundle: Option<&ResolvedAnnotationBundle>,
) -> Option<ObjectInfo> {
    let parent_group = session.registry.parent_group(name).map(str::to_string);
    if let Some(molecule) = session.registry.get_molecule(name) {
        return Some(ObjectInfo {
            name: name.to_string(),
            object_type: "molecule",
            atom_count: molecule.molecule().atom_count(),
            storage_mode: molecule.storage_mode().to_string(),
            displayed_atom_count: molecule.displayed_atom_count(),
            instance_count: molecule
                .state()
                .instances
                .as_ref()
                .map_or(1, |table| table.copies.len()),
            enabled: molecule.is_enabled(),
            measurement_kind: None,
            entity_count: 0,
            has_unresolved_entities: false,
            focus_disabled_reason: None,
            color: [1.0, 1.0, 1.0],
            multicolor: false,
            parent_group,
            has_representations: true,
            can_focus: true,
            can_color: true,
            can_rename: true,
            can_delete: true,
            can_group: true,
        });
    }
    if let Some(map) = session.registry.get_map(name) {
        return Some(ObjectInfo {
            name: name.to_string(),
            object_type: "map",
            atom_count: 0,
            storage_mode: map.state().storage_mode().to_string(),
            displayed_atom_count: 0,
            instance_count: map
                .state()
                .instances
                .as_ref()
                .map_or(1, |table| table.copies.len()),
            enabled: map.is_enabled(),
            measurement_kind: None,
            entity_count: 0,
            has_unresolved_entities: false,
            focus_disabled_reason: None,
            color: [1.0, 1.0, 1.0],
            multicolor: false,
            parent_group,
            has_representations: false,
            can_focus: true,
            can_color: false,
            can_rename: true,
            can_delete: true,
            can_group: true,
        });
    }
    if let Some(measurement) = session.registry.get_measurement(name) {
        return Some(annotation_object_info(
            name,
            "measurement",
            measurement.is_enabled(),
            Some(measurement_kind_name(measurement.kind())),
            measurement.len(),
            bundle,
            parent_group,
        ));
    }
    let label = session.registry.get_label(name)?;
    Some(annotation_object_info(
        name,
        "label",
        label.is_enabled(),
        None,
        label.len(),
        bundle,
        parent_group,
    ))
}

fn annotation_object_info(
    name: &str,
    object_type: &'static str,
    enabled: bool,
    measurement_kind: Option<&'static str>,
    entity_count: usize,
    bundle: Option<&ResolvedAnnotationBundle>,
    parent_group: Option<String>,
) -> ObjectInfo {
    let can_focus = bundle.is_some_and(|bundle| bundle.bounds.is_some());
    let (color, multicolor) = annotation_swatch(bundle);
    ObjectInfo {
        name: name.to_string(),
        object_type,
        atom_count: 0,
        storage_mode: "explicit".to_string(),
        displayed_atom_count: 0,
        instance_count: 1,
        enabled,
        measurement_kind,
        entity_count,
        has_unresolved_entities: bundle.is_some_and(|bundle| bundle.unresolved_count != 0),
        focus_disabled_reason: (!can_focus).then_some("No resolvable anchors"),
        color,
        multicolor,
        parent_group,
        has_representations: false,
        can_focus,
        can_color: true,
        can_rename: true,
        can_delete: true,
        can_group: true,
    }
}

fn annotation_swatch(bundle: Option<&ResolvedAnnotationBundle>) -> ([f32; 3], bool) {
    match bundle.map(ResolvedAnnotationBundle::color_summary) {
        Some(AnnotationColorSummary::Uniform(color)) => (color, false),
        Some(AnnotationColorSummary::Mixed) => ([0.13, 0.83, 0.93], true),
        Some(AnnotationColorSummary::Empty) | None => ([0.13, 0.83, 0.93], false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lin_alg::f32::Vec3;
    use patinae_color::ColorValue;
    use patinae_mol::{Atom, AtomIndex, CoordSet, Element, ObjectMolecule};
    use patinae_scene::{
        AtomAnchor, LabelAlignment, LabelEntity, LabelEntityPresentation, LabelObject,
        MeasurementObject, MoleculeObject, RenderObjectId,
    };

    #[test]
    fn loaded_session_replacement_validates_rows_and_invalidates_colliding_generation() {
        let mut current = Session::new();
        let old_generation = current.recent_atoms.generation();
        current.replace_contents(Session::new());
        assert_ne!(current.recent_atoms.generation(), old_generation);

        let mut replacement = Session::new();
        replacement.recent_atoms.insert(
            "not a canonical atom path",
            patinae_settings::groups::RecentPickLimit::Unlimited,
        );
        current.replace_contents(replacement);
        assert!(current.recent_atoms.is_empty());
    }

    #[test]
    fn projected_label_info_preserves_shared_style_alignment_and_order() {
        let projected = ProjectedAnnotationLabel {
            x: 12.5,
            y: 24.0,
            text: "CA".to_string(),
            color: [0.1, 0.2, 0.3, 0.4],
            size: 18.0,
            alignment: LabelAlignment::TopRight,
            owner_id: RenderObjectId::new(7).expect("render id"),
            insertion_ordinal: 9,
            display_order: 11,
        };

        let info = LabelInfo::from(&projected);

        assert_eq!((info.x, info.y), (12.5, 24.0));
        assert_eq!(info.text, "CA");
        assert_eq!(info.color, [0.1, 0.2, 0.3, 0.4]);
        assert_eq!(info.size, 18.0);
        assert_eq!(info.alignment, "top-right");
        assert_eq!((info.anchor_x, info.anchor_y), (1.0, 0.0));
        assert_eq!(info.owner_id, 7);
        assert_eq!(info.insertion_ordinal, 9);
        assert_eq!(info.display_order, 11.0);
    }

    #[test]
    fn measurement_object_info_exposes_all_three_kinds_without_molecular_controls() {
        let mut session = Session::new();
        for (name, kind, expected) in [
            ("distance", MeasurementKind::Distance, "distance"),
            ("angle", MeasurementKind::Angle, "angle"),
            ("dihedral", MeasurementKind::Dihedral, "dihedral"),
        ] {
            session.registry.add(MeasurementObject::new(name, kind));
            let info = object_info_for_session(&session, name).expect("measurement object info");
            assert_eq!(info.object_type, "measurement");
            assert_eq!(info.measurement_kind, Some(expected));
            assert_eq!(info.entity_count, 0);
            assert!(!info.has_representations);
            assert!(!info.can_focus);
            assert_eq!(info.focus_disabled_reason, Some("No resolvable anchors"));
            assert!(info.can_color);
            assert!(info.can_rename);
            assert!(info.can_delete);
            assert!(info.can_group);
        }
    }

    #[test]
    fn label_object_info_tracks_grouping_resolution_and_annotation_capabilities() {
        let mut molecule = ObjectMolecule::new("source");
        molecule.add_atom(Atom::new("CA", Element::Carbon));
        molecule.add_coord_set(CoordSet::from_vec3(&[Vec3::new(0.0, 0.0, 0.0)]));
        let atom_index = AtomIndex(0);

        let mut session = Session::new();
        session
            .registry
            .add(MoleculeObject::with_name(molecule, "source"));
        session.registry.add(LabelObject::with_entities(
            "labels",
            vec![LabelEntity::new(
                AtomAnchor::new("source", atom_index),
                "CA",
            )],
        ));
        assert!(session.registry.add_to_group("annotations", "labels"));

        let resolved = object_info_for_session(&session, "labels").expect("label object info");
        assert_eq!(resolved.object_type, "label");
        assert_eq!(resolved.entity_count, 1);
        assert_eq!(resolved.parent_group.as_deref(), Some("annotations"));
        assert!(resolved.can_focus);
        assert!(resolved.focus_disabled_reason.is_none());
        assert!(!resolved.has_representations);
        assert!(resolved.can_color && resolved.can_rename && resolved.can_delete);

        session.registry.remove("source");
        let unresolved = object_info_for_session(&session, "labels").expect("orphaned label row");
        assert!(unresolved.has_unresolved_entities);
        assert!(!unresolved.can_focus);
        assert_eq!(
            unresolved.focus_disabled_reason,
            Some("No resolvable anchors")
        );
    }

    #[test]
    fn bulk_object_infos_resolve_mixed_annotation_swatch_once_in_render_order() {
        let mut molecule = ObjectMolecule::new("source");
        molecule.add_atom(Atom::new("CA", Element::Carbon));
        molecule.add_coord_set(CoordSet::from_vec3(&[Vec3::new(0.0, 0.0, 0.0)]));
        let atom_index = AtomIndex(0);

        let mut session = Session::new();
        session
            .registry
            .add(MoleculeObject::with_name(molecule, "source"));
        let red = session.named_palette.get_by_name("red").unwrap().0;
        let blue = session.named_palette.get_by_name("blue").unwrap().0;
        let mut red_style = LabelEntityPresentation::default();
        red_style.set_color(ColorValue::palette(red)).unwrap();
        let mut blue_style = LabelEntityPresentation::default();
        blue_style.set_color(ColorValue::palette(blue)).unwrap();
        session.registry.add(LabelObject::with_entities(
            "labels",
            vec![
                LabelEntity::with_presentation(
                    AtomAnchor::new("source", atom_index),
                    "red",
                    red_style,
                ),
                LabelEntity::with_presentation(
                    AtomAnchor::new("source", atom_index),
                    "blue",
                    blue_style,
                ),
            ],
        ));

        let infos = object_infos_for_session(&session);

        assert_eq!(
            infos
                .iter()
                .map(|info| info.name.as_str())
                .collect::<Vec<_>>(),
            ["source", "labels"]
        );
        let labels = infos.iter().find(|info| info.name == "labels").unwrap();
        assert!(labels.multicolor);
        assert_eq!(labels.color, [0.13, 0.83, 0.93]);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
fn web_test_state(size: (u32, u32)) -> WebState {
    let runner = patinae_cmd::tasks::TaskRunner::new(
        0,
        patinae_cmd::tasks::TaskConfig::default(),
        Box::new(patinae_cmd::tasks::TaskTime::default),
    );
    WebState::new(size, RenderMemoryPolicy::performance(), true, runner)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn framing_keeps_canvas_projection_on_session_replacement() {
    let mut host = web_test_state((320, 640));
    host.session.replace_contents(Session::new());
    assert_eq!(host.session.camera.aspect(), 0.5);
    assert_eq!(host.session.camera.framing_viewport(), Some((320, 640)));
    host.resize(900, 600);
    host.session.replace_contents(Session::new());
    assert_eq!(host.session.camera.aspect(), 1.5);
    assert_eq!(host.session.camera.framing_viewport(), Some((900, 600)));
}

#[cfg(all(test, not(target_arch = "wasm32")))]
fn web_picking_test_state() -> WebState {
    use patinae_mol::{Atom, CoordSet, Element, ObjectMolecule};
    use patinae_scene::MoleculeObject;

    let mut mol = ObjectMolecule::new("m1");
    mol.add_atom(Atom::new("CA", Element::Carbon));
    mol.add_coord_set(CoordSet::from_vec3(&[lin_alg::f32::Vec3::new(
        0.0, 0.0, 0.0,
    )]));

    let mut state = web_test_state((64, 64));
    state
        .session
        .registry
        .add(MoleculeObject::with_name(mol, "m1"));
    state.render_scene.prepare(&mut state.session);
    state
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn disabling_web_picking_forgets_hover_before_the_next_poll() {
    let mut state = web_picking_test_state();
    let id = state.session.registry.render_id("m1").unwrap();
    state.finish_hover_pick(PickOutcome::Hit(patinae_render::PickHit {
        rep_kind: patinae_render::RepKind::Sphere,
        object_id: patinae_render::ObjectId(id.get()),
        atom_id: 0,
        instance: None,
    }));
    assert!(state.session.hover_target.is_some());
    state.last_hover_pos = Some((16, 16));
    state.queue_or_submit_hover(16, 16);
    state.set_picking_enabled(false);
    state.poll_pending_picks();
    assert!(state.session.hover_target.is_none());
    assert!(state.queued_hover.is_none());
    assert!(state.last_hover_pos.is_none());
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn web_discarded_and_unresolved_clicks_preserve_sele_while_miss_clears_it() {
    use patinae_render::{ObjectId, PickHit as RawPickHit, RepKind};
    let mut state = web_picking_test_state();
    {
        let mut adapter = SessionAdapter {
            session: &mut state.session,
            render_context: None,
            default_size: (state.width, state.height),
            needs_redraw: &mut state.needs_redraw,
        };
        state
            .executor
            .do_with_options(&mut adapter, "select sele, all", true)
            .expect("select sele, all");
    }
    assert!(state.session.selections.contains("sele"));

    // 1. Discarded click (READBACK_FAILED / sync_error / cancelled / stale) preserves sele.
    state.finish_click_pick(PickOutcome::Discarded);
    assert!(state.session.selections.contains("sele"));
    assert!(state.last_completed_click.is_none());
    assert_eq!(state.click_completed, 0);

    // 2. Unresolved raw hit (unknown ObjectId) becomes Discarded and preserves sele.
    state.finish_click_pick(PickOutcome::Hit(RawPickHit {
        rep_kind: RepKind::Sphere,
        object_id: ObjectId(99),
        atom_id: 0,
        instance: None,
    }));
    assert!(state.session.selections.contains("sele"));
    assert!(state.last_completed_click.is_none());
    assert_eq!(state.click_completed, 0);

    // 3. Genuine background Miss clears sele and records completed click.
    state.finish_click_pick(PickOutcome::Miss);
    assert!(!state.session.selections.contains("sele"));
    assert_eq!(
        state.last_completed_click.as_ref().map(Option::is_none),
        Some(true)
    );
    assert_eq!(state.click_completed, 1);
}
