use super::math::hash_view_proj;
use super::picking_budget::{plan_picking_budget, uses_lazy_manual_picking};
use super::state::RepPickingState;
use super::RenderState;
use crate::memory::bytes_to_mib;
use crate::picking::pass::IdPassPurpose;
use crate::picking::pass::PickingParams;
use crate::picking::readback::{PendingPick, PickReadbackTarget};
use crate::picking::readback::{PickReadbacks, PickRegion};
use crate::picking::{ObjectId, PickHit, PickOutcome, PickingMode, PickingStateKey, RepKind};
use crate::render_input::{RenderInput, RenderObjectInput};
use crate::representations::catalog;

/// Time the picking state (camera, scene and viewport) must stay unchanged
/// before automatic hover records an ID pass.
///
/// Several pointer polls can run within one display frame.
const HOVER_SETTLE: web_time::Duration = web_time::Duration::from_millis(50);
/// Pace cursor sweeps while large representations use level-of-detail thinning.
const LOD_HOVER_INTERVAL: web_time::Duration = web_time::Duration::from_millis(33);

impl RenderState {
    /// Returns the active hit-test picking mode.
    pub fn picking_mode(&self) -> PickingMode {
        self.picking.picking_mode
    }

    /// Returns an opaque key representing the current picking validity state.
    ///
    /// Changes whenever scene geometry, LOD, viewport size, picking resources,
    /// or the active camera `view_proj` change.
    pub fn picking_state_key(&self) -> PickingStateKey {
        self.picking.state_key(
            hash_view_proj(&self.uniforms.view_proj),
            (self.targets.width, self.targets.height),
        )
    }

    /// Clicks belong to the view at submission. Hover also requires the current camera to match.
    fn is_pick_fresh(&self, pending: &PendingPick) -> bool {
        pending.matches_state(self.picking_state_key())
    }
    pub(super) fn line_hit_half_width(&self) -> f32 {
        use crate::representations::line::{
            LINE_PICK_MIN_HALF_WIDTH_PX, LINE_PICK_MIN_TEXEL_RADIUS,
        };
        let (width, height) = self.targets.picking_dims();
        let pixel_size = (self.targets.width as f32 / width as f32)
            .max(self.targets.height as f32 / height as f32);
        LINE_PICK_MIN_HALF_WIDTH_PX.max(LINE_PICK_MIN_TEXEL_RADIUS * pixel_size)
    }

    pub(super) fn ensure_id_pass(&mut self) {
        if self.picking.id_pass.is_none() {
            self.picking.id_pass = Some(crate::picking::PickingPass::new(
                &self.ctx,
                &self.scene.scene_layout,
                &self.geometry.dot_params_layout,
            ));
        }

        let line_half_width = self.line_hit_half_width();
        let Some(id_pass) = self.picking.id_pass.as_ref() else {
            return;
        };
        for ((object_id, kind), entry) in self.scene.reps.iter_mut() {
            if let Some(picking) = entry.picking.as_mut() {
                if picking.line_half_width != line_half_width {
                    self.ctx.queue.write_buffer(
                        &picking.buffer,
                        std::mem::offset_of!(PickingParams, line_half_width) as u64,
                        bytemuck::bytes_of(&line_half_width),
                    );
                    picking.line_half_width = line_half_width;
                }
                continue;
            }
            let mut params = PickingParams::new(*kind, ObjectId(*object_id));
            params.line_half_width = line_half_width;
            let (buffer, bind_group) = id_pass.make_params(&self.ctx.device, params);
            entry.picking = Some(RepPickingState {
                buffer,
                bind_group,
                line_half_width,
            });
        }
    }

    pub(super) fn sync_manual_picking(
        &mut self,
        input: &RenderInput<'_>,
        active_rep_count: usize,
    ) -> bool {
        if self.picking.picking_mode == PickingMode::Disabled
            || !uses_lazy_manual_picking(self.memory.policy)
        {
            return false;
        }

        let snapshot = self.memory_snapshot();
        let fixed_reserved_bytes = super::picking_budget::fixed_reserved_without_picking(&snapshot)
            .saturating_sub(self.capture.resident_bytes())
            // Only picking readbacks are replaceable here.
            .saturating_add(self.capture.staging_bytes());
        let total_atoms = total_atom_count(input.objects);
        let decision = plan_picking_budget(
            self.memory.policy,
            fixed_reserved_bytes,
            (self.targets.width, self.targets.height),
            active_rep_count,
            total_atoms,
        );
        if decision.allowed {
            self.reserve_viewport_bytes(
                fixed_reserved_bytes.saturating_add(decision.estimated_bytes),
            );
        }

        if !decision.allowed {
            if !self.memory.warned_picking_budget_denied {
                let headroom = decision
                    .budget_bytes
                    .unwrap_or(0)
                    .saturating_sub(decision.fixed_reserved_bytes);
                let message = format!(
                    "Hit-test picking disabled by render memory profile {}: estimated {:.2} MiB, headroom {:.2} MiB, budget {:.2} MiB, atoms {}, active reps {}.",
                    self.memory.policy.profile,
                    bytes_to_mib(decision.estimated_bytes),
                    bytes_to_mib(headroom),
                    bytes_to_mib(decision.budget_bytes.unwrap_or(0)),
                    decision.total_atoms,
                    decision.active_rep_count
                );
                log::warn!("patinae-render: {message}");
                self.memory.pending_warnings.push(message);
                self.memory.warned_picking_budget_denied = true;
            }
            return self.clear_hit_test_picking_resources();
        }

        self.memory.warned_picking_budget_denied = false;
        let targets_allocated = self.targets.ensure_picking_targets(&self.ctx.device);
        let newly_admitted = self.picking.readbacks.is_none();
        self.picking
            .readbacks
            .get_or_insert_with(|| PickReadbacks::new(&self.ctx.device));
        if targets_allocated || newly_admitted {
            self.picking.invalidate_hit_test();
            return true;
        }
        false
    }

    pub(super) fn clear_hit_test_picking_resources(&mut self) -> bool {
        let had_resources = self.targets.picking_texture.is_some()
            || self.targets.picking_depth_texture.is_some()
            || self.picking.readbacks.is_some()
            || self.picking.id_pass.is_some()
            || self
                .scene
                .reps
                .values()
                .any(|entry| entry.picking.is_some());

        self.targets.clear_picking_targets();
        self.picking.readbacks = None;
        self.picking.id_pass = None;
        for entry in self.scene.reps.values_mut() {
            entry.picking = None;
        }
        self.picking.invalidate_hit_test();
        had_resources
    }

    pub(super) fn refresh_overlay_id_texture(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        view_proj_hash: u64,
    ) {
        if self.picking.overlay_id_cache_matches(view_proj_hash) {
            return;
        }

        if self.picking.id_pass.is_none()
            || self.targets.overlay_id.is_none()
            || self.targets.overlay_id_depth.is_none()
        {
            self.picking.invalidate_overlay_id();
            return;
        }

        self.record_overlay_id_pass(encoder, &self.targets, &self.ctx.frame.bind_group);
        self.picking.record_overlay_id_pass(view_proj_hash);
    }

    fn record_picking_region(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        region: Option<PickRegion>,
    ) {
        let (Some(id_pass), Some(picking_view), Some(picking_depth_view)) = (
            self.picking.id_pass.as_ref(),
            self.targets.picking.as_ref(),
            self.targets.picking_depth.as_ref(),
        ) else {
            return;
        };
        self.record_id_pass_to(
            encoder,
            id_pass,
            (picking_view, picking_depth_view),
            &self.ctx.frame.bind_group,
            IdPassPurpose::HitTest,
            region,
        );
    }

    pub(super) fn record_overlay_id_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        targets: &crate::frame::FrameTargets,
        uniform_bind_group: &wgpu::BindGroup,
    ) {
        let (Some(id_pass), Some(overlay_view), Some(overlay_depth_view)) = (
            self.picking.id_pass.as_ref(),
            targets.overlay_id.as_ref(),
            targets.overlay_id_depth.as_ref(),
        ) else {
            return;
        };
        self.record_id_pass_to(
            encoder,
            id_pass,
            (overlay_view, overlay_depth_view),
            uniform_bind_group,
            IdPassPurpose::Overlay,
            None,
        );
    }

    fn record_id_pass_to(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        id_pass: &crate::picking::PickingPass,
        (target, depth): (&wgpu::TextureView, &wgpu::TextureView),
        uniform_bind_group: &wgpu::BindGroup,
        purpose: IdPassPurpose,
        region: Option<PickRegion>,
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(purpose.label()),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 0.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth,
                depth_ops: Some(wgpu::Operations {
                    load: crate::frame::MAIN_DEPTH.clear(),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });

        if let Some(region) = region {
            pass.set_scissor_rect(region.x, region.y, region.width, region.height);
        }
        pass.set_bind_group(0, uniform_bind_group, &[]);
        pass.set_bind_group(1, &self.ctx.lighting.bind_group, &[]);
        let mut current = None;
        for key in &self.scene.draw_order {
            let Some(entry) = self.scene.reps.get(key) else {
                continue;
            };
            let kind = entry.rep.kind();
            let native_lines = catalog::uses_native_lines(entry.rep.as_ref());
            if current != Some((kind, native_lines)) {
                let Some(pipeline) = catalog::entry(kind)
                    .and_then(|rep| rep.picking_pipeline(id_pass, purpose, native_lines))
                else {
                    continue;
                };
                pass.set_pipeline(pipeline);
                current = Some((kind, native_lines));
            }
            let Some(rep_picking) = entry.picking.as_ref() else {
                continue;
            };
            pass.set_bind_group(2, &rep_picking.bind_group, &[]);
            let store = &self.scene.scene_store;
            let Some(bg) = store.bind_group() else {
                continue;
            };
            let group = if kind == RepKind::Dot { 1 } else { 3 };
            // Dot parameters occupy group 3; its scene data uses group 1.
            if kind != RepKind::Dot {
                pass.set_bind_group(1, &self.ctx.lighting.bind_group, &[]);
            }
            for &offset in store.draw_offsets(ObjectId(key.0)) {
                pass.set_bind_group(group, bg, &[offset]);
                if store.needs_raw_draw(ObjectId(key.0)) {
                    entry.rep.record_raw_picking(&mut pass);
                } else {
                    entry.rep.record_picking(&mut pass);
                }
            }
        }
    }

    pub fn submit_pick(&mut self, x: u32, y: u32) -> Option<PendingPick> {
        self.submit_pick_with_target(x, y, PickReadbackTarget::Hover)
    }

    /// Submits an asynchronous pick readback.
    ///
    /// Click picks are submitted immediately. Hover picks return `None` until
    /// the picking state has settled. With active LOD, cursor sweeps are also
    /// rate-limited. Hosts retry the latest pointer position on their next frame.
    pub fn submit_pick_with_target(
        &mut self,
        x: u32,
        y: u32,
        target: PickReadbackTarget,
    ) -> Option<PendingPick> {
        self.submit_pick_at(x, y, target, web_time::Instant::now())
    }

    fn submit_pick_at(
        &mut self,
        x: u32,
        y: u32,
        target: PickReadbackTarget,
        now: web_time::Instant,
    ) -> Option<PendingPick> {
        if self.memory.sync_error.is_some() || !self.hit_test_picking_available() {
            return None;
        }
        if target == PickReadbackTarget::Hover && !self.hover_due(now) {
            return None;
        }
        let readback = self.picking.readbacks.as_ref()?.get(target);
        // Do not claim a new cached region if a busy readback would prevent
        // submission of the encoder that produces it.
        if !readback.is_idle() {
            return None;
        }
        self.ensure_id_pass();
        let pick_x = ((x as f32) * self.targets.picking_scale) as u32;
        let pick_y = ((y as f32) * self.targets.picking_scale) as u32;
        let mut encoder = self
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("patinae.pick.submit"),
            });
        let view_hash = self.refresh_picking_for_pick(&mut encoder, pick_x, pick_y)?;
        let state_key = self
            .picking
            .state_key(view_hash, (self.targets.width, self.targets.height));
        let readback = self.picking.readbacks.as_ref()?.get(target);
        let picking_texture = self.targets.picking_texture.as_ref()?;
        let pending = readback.issue_copy(
            &mut encoder,
            picking_texture,
            pick_x,
            pick_y,
            target,
            state_key,
        )?;
        self.ctx.queue.submit(std::iter::once(encoder.finish()));
        readback.map_async(&pending);
        if target == PickReadbackTarget::Hover {
            self.picking.last_hover_submit = Some(now);
        }
        Some(pending)
    }

    /// Whether automatic hover may record a pass for the current picking state.
    ///
    /// The first observation of a state starts its settle time; every change
    /// of camera, scene or viewport restarts it.
    fn hover_due(&mut self, now: web_time::Instant) -> bool {
        let key = self.picking_state_key();
        hover_settled(&mut self.picking.hover_settle, key, now)
            && self.picking.last_hover_submit.is_none_or(|last| {
                now.duration_since(last) >= LOD_HOVER_INTERVAL || !self.hover_throttle_active()
            })
    }

    /// Whether level-of-detail thinning limits the rate of hover submissions.
    pub fn hover_throttle_active(&self) -> bool {
        self.sphere_lod_diagnostics().active || self.stick_lod_diagnostics().active
    }

    fn refresh_picking_for_pick(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        x: u32,
        y: u32,
    ) -> Option<u64> {
        let uniforms = self.uniforms;
        let view_proj_hash = self.prepare_visible_geometry(encoder, &uniforms);
        let (width, height) = self.targets.picking_dims();
        let region = PickRegion::around(x, y, width, height);
        if self.picking.hit_test_cache_matches(view_proj_hash, region) {
            return Some(view_proj_hash);
        }

        let target_region = match self.picking.picking_mode {
            PickingMode::Disabled => return None,
            PickingMode::FullTarget => None,
            PickingMode::ScissorRegion => Some(region),
        };
        self.record_picking_region(encoder, target_region);
        self.picking
            .record_hit_test_pass(view_proj_hash, target_region);
        Some(view_proj_hash)
    }

    /// Poll a request, releasing its staging slot even if the result is stale.
    pub fn try_collect_pick(&self, pending: &PendingPick) -> Option<PickOutcome> {
        let Some(slots) = &self.picking.readbacks else {
            return Some(PickOutcome::Discarded);
        };
        // Always drain and unmap a completed readback so the staging buffer
        // returns to idle even when the result is discarded as stale.
        let collected = slots.get(pending.target()).try_collect(pending)?;
        if self.memory.sync_error.is_some()
            || !self.hit_test_picking_available()
            || !self.is_pick_fresh(pending)
        {
            return Some(PickOutcome::Discarded);
        }
        Some(collected)
    }

    /// Synchronous click pick returning a typed [`PickOutcome`].
    ///
    /// Returns [`PickOutcome::Discarded`] when hit-test picking is unavailable,
    /// the click staging slot is busy, or the GPU device poll fails — never
    /// conflating those conditions with an empty-background [`PickOutcome::Miss`].
    pub fn pick_outcome(&mut self, x: u32, y: u32) -> PickOutcome {
        let Some(pending) = self.submit_pick_with_target(x, y, PickReadbackTarget::Click) else {
            return PickOutcome::Discarded;
        };
        loop {
            if let Err(err) = self.ctx.device.poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            }) {
                log::warn!("patinae-render: synchronous pick device poll failed: {err}");
                let _ = self.try_collect_pick(&pending);
                return PickOutcome::Discarded;
            }
            if let Some(outcome) = self.try_collect_pick(&pending) {
                return outcome;
            }
        }
    }

    pub fn pick(&mut self, x: u32, y: u32) -> Option<PickHit> {
        self.pick_outcome(x, y).hit()
    }

    fn hit_test_picking_available(&self) -> bool {
        self.picking.picking_mode != PickingMode::Disabled
            && self.targets.picking_texture.is_some()
            && self.targets.picking_depth_texture.is_some()
            && self.picking.readbacks.is_some()
    }
}

/// Records the first observation of `key` and reports whether it has held for
/// [`HOVER_SETTLE`]. Repeated polls within one frame cannot shorten the wait.
fn hover_settled(
    settle: &mut Option<(PickingStateKey, web_time::Instant)>,
    key: PickingStateKey,
    now: web_time::Instant,
) -> bool {
    match *settle {
        Some((seen, since)) if seen == key => now.duration_since(since) >= HOVER_SETTLE,
        _ => {
            *settle = Some((key, now));
            false
        }
    }
}

fn total_atom_count(objects: &[RenderObjectInput<'_>]) -> u64 {
    objects
        .iter()
        .map(|object| object.molecule.atom_count() as u64)
        .sum()
}

#[cfg(test)]
fn picking_test_renderer(
    mode: PickingMode,
    viewport: (u32, u32),
    selection_overlay: bool,
) -> RenderState {
    use std::sync::Arc;
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
        .expect("GPU adapter required for picking tests");
    let (device, queue) = pollster::block_on(
        adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: crate::required_device_limits(&adapter.limits())
                .expect("GPU must support renderer compute requirements"),
            ..Default::default()
        }),
    )
    .expect("device creation");
    RenderState::with_config(
        Arc::new(device),
        Arc::new(queue),
        wgpu::TextureFormat::Rgba8Unorm,
        viewport,
        crate::RenderConfig {
            picking: mode,
            selection_overlay,
            memory: crate::RenderMemoryPolicy::performance(),
        },
    )
}

#[cfg(test)]
fn picking_test_uniforms(viewport: (u32, u32), camera_z: f32) -> crate::FrameUniforms {
    let half_height = camera_z * 7.0_f32.to_radians().tan();
    let mut uniforms = crate::FrameUniforms::default().with_test_camera(
        camera_z,
        half_height,
        true,
        ((camera_z - 20.0).max(0.5), camera_z + 20.0),
    );
    uniforms.set_viewport(viewport.0, viewport.1);
    uniforms
}

#[cfg(test)]
fn picking_test_pair(left: f32, right: f32) -> patinae_mol::ObjectMolecule {
    use lin_alg::f32::Vec3;
    use patinae_mol::{AtomBuilder, MoleculeBuilder, RepMask};
    let mut pair = MoleculeBuilder::new("pair");
    for (element, x) in [("C", left), ("O", right)] {
        let mut atom = AtomBuilder::new()
            .name(element)
            .element_symbol(element)
            .build();
        atom.repr.visible_reps = RepMask::SPHERES;
        pair = pair.add_atom(atom, Vec3::new(x, 0.0, 0.0));
    }
    pair.build()
}

#[cfg(test)]
fn sync_two_spheres(
    renderer: &mut RenderState,
    molecule: &patinae_mol::ObjectMolecule,
    lod: crate::SceneLod,
    dirty: patinae_mol::DirtyFlags,
    markers: &[u32],
) {
    let settings =
        patinae_settings::ResolvedSettings::resolve(&patinae_settings::Settings::default(), None);
    let colors = [[1.0; 4]; 2];
    let object = RenderObjectInput {
        object_id: ObjectId(1),
        instances: None,
        molecule,
        coord_set: molecule.get_coord_set(0).expect("coord set"),
        transform: crate::IDENTITY_TRANSFORM,
        visible_reps: patinae_mol::RepMask::SPHERES,
        draw_reps: patinae_mol::RepMask::SPHERES,
        object_settings: None,
        colors: crate::RenderAtomColors::Separate {
            base: &colors,
            reps: &[],
        },
        atom_markers: markers,
        recent_atom_markers: None,
        marker_updates: &[],
        has_markers: markers.iter().any(|&m| m != 0),
        lod,
        dirty,
    };
    renderer
        .sync(&RenderInput {
            objects: &[object],
            maps: &[],
            strokes: &[],
            settings: &settings,
            lod,
        })
        .expect("sync spheres");
}

#[cfg(test)]
/// Submits a hover pick as a host would once the current state has settled.
#[cfg(test)]
fn submit_settled_hover(renderer: &mut RenderState, x: u32, y: u32) -> Option<PendingPick> {
    renderer.submit_pick(x, y).or_else(|| {
        std::thread::sleep(HOVER_SETTLE);
        renderer.submit_pick(x, y)
    })
}

#[cfg(test)]
fn wait_collect_pick(renderer: &RenderState, pending: &PendingPick) -> PickOutcome {
    loop {
        renderer
            .ctx
            .device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .expect("device poll");
        if let Some(outcome) = renderer.try_collect_pick(pending) {
            return outcome;
        }
    }
}

#[test]
#[ignore = "requires a GPU for picking"]
fn full_target_and_scissor_modes_cache_only_their_recorded_pixels() {
    use patinae_mol::DirtyFlags;

    let viewport = (128, 128);
    let molecule = picking_test_pair(-3.0, 3.0);

    for mode in [PickingMode::FullTarget, PickingMode::ScissorRegion] {
        let mut renderer = picking_test_renderer(mode, viewport, false);
        assert_eq!(renderer.picking_mode(), mode);

        renderer.uniforms = picking_test_uniforms(viewport, 45.0);
        renderer.ctx.upload_frame(&renderer.uniforms);
        sync_two_spheres(
            &mut renderer,
            &molecule,
            crate::SceneLod::High,
            DirtyFlags::ALL,
            &[0, 0],
        );

        let left_hit = renderer.pick(36, 64).expect("left sphere hit");
        assert_eq!(left_hit.atom_id, 0);
        assert_eq!(renderer.picking.record_count, 1);

        // Same pixel hits cache in both profiles.
        let left_again = renderer.pick(36, 64).expect("cached left sphere hit");
        assert_eq!(left_again.atom_id, 0);
        assert_eq!(renderer.picking.record_count, 1);

        // Distant pixel reuses full-target cache (0 extra passes) and re-records scissor.
        let right_hit = renderer.pick(92, 64).expect("right sphere hit");
        assert_eq!(right_hit.atom_id, 1);
        let expected_after_move = match mode {
            PickingMode::FullTarget => 1,
            PickingMode::ScissorRegion => 2,
            PickingMode::Disabled => unreachable!(),
        };
        assert_eq!(renderer.picking.record_count, expected_after_move);

        // Pure zoom (0 angular drift) forces an exact re-record in both profiles.
        renderer.uniforms = picking_test_uniforms(viewport, 30.0);
        renderer.ctx.upload_frame(&renderer.uniforms);
        let zoomed_hit = renderer.pick(22, 64).expect("zoomed left sphere hit");
        assert_eq!(zoomed_hit.atom_id, 0);
        assert_eq!(renderer.picking.record_count, expected_after_move + 1);

        // Marker-only hover update keeps the picking cache valid.
        let key_before_marker = renderer.picking_state_key();
        sync_two_spheres(
            &mut renderer,
            &molecule,
            crate::SceneLod::High,
            DirtyFlags::HOVER,
            &[crate::scene_store::marker::MARKER_HOVER, 0],
        );
        assert_eq!(renderer.picking_state_key(), key_before_marker);
        let after_marker = renderer.pick(22, 64).expect("cached after hover marker");
        assert_eq!(after_marker.atom_id, 0);
        assert_eq!(renderer.picking.record_count, expected_after_move + 1);
    }
}

#[test]
#[ignore = "requires a GPU for picking"]
fn async_pick_discards_stale_results_across_camera_scene_lod_and_resize() {
    use lin_alg::f32::Vec3;
    use patinae_mol::{AtomIndex, DirtyFlags};

    let viewport = (128, 128);
    let mut molecule = picking_test_pair(0.0, 6.0);

    let mut renderer = picking_test_renderer(PickingMode::FullTarget, viewport, false);
    renderer.uniforms = picking_test_uniforms(viewport, 45.0);
    renderer.ctx.upload_frame(&renderer.uniforms);
    sync_two_spheres(
        &mut renderer,
        &molecule,
        crate::SceneLod::High,
        DirtyFlags::ALL,
        &[0, 0],
    );

    // 1. Fresh async hover pick resolves accurately, and background returns Miss.
    let pending = submit_settled_hover(&mut renderer, 64, 64).expect("submit fresh pick");
    assert!(renderer.is_pick_fresh(&pending));
    let hit = wait_collect_pick(&renderer, &pending)
        .hit()
        .expect("fresh hit");
    assert_eq!(hit.atom_id, 0);
    assert!(renderer.picking.readbacks.as_ref().unwrap().hover.is_idle());
    assert_eq!(renderer.pick_outcome(2, 2), PickOutcome::Miss);

    for target in [PickReadbackTarget::Hover, PickReadbackTarget::Click] {
        let mut pending = renderer.submit_pick_with_target(64, 64, target).unwrap();
        pending.cancel();
        assert!(!renderer.is_pick_fresh(&pending));
        assert_eq!(
            wait_collect_pick(&renderer, &pending),
            PickOutcome::Discarded
        );
        let next = renderer.submit_pick_with_target(64, 64, target).unwrap();
        assert_eq!(
            renderer.try_collect_pick(&pending),
            Some(PickOutcome::Discarded)
        );
        assert_eq!(
            wait_collect_pick(&renderer, &next).hit().unwrap().atom_id,
            0
        );
    }

    // Zoom invalidates hover, while a click resolves against the view the user clicked.
    let pending = submit_settled_hover(&mut renderer, 64, 64).expect("submit before zoom");
    let click = renderer
        .submit_pick_with_target(64, 64, PickReadbackTarget::Click)
        .unwrap();
    renderer.uniforms = picking_test_uniforms(viewport, 28.0);
    renderer.ctx.upload_frame(&renderer.uniforms);
    assert!(!renderer.is_pick_fresh(&pending));
    assert_eq!(
        wait_collect_pick(&renderer, &pending),
        PickOutcome::Discarded
    );
    assert!(renderer.picking.readbacks.as_ref().unwrap().hover.is_idle());
    assert_eq!(
        wait_collect_pick(&renderer, &click).hit().unwrap().atom_id,
        0
    );

    // 3. Scene coordinate mutation invalidates an in-flight pick.
    let pending = submit_settled_hover(&mut renderer, 64, 64).expect("submit before coords");
    let click = renderer
        .submit_pick_with_target(64, 64, PickReadbackTarget::Click)
        .unwrap();
    assert!(molecule.set_coord(AtomIndex(0), 0, Vec3::new(-4.0, 0.0, 0.0)));
    sync_two_spheres(
        &mut renderer,
        &molecule,
        crate::SceneLod::High,
        DirtyFlags::COORDS,
        &[0, 0],
    );
    assert!(!renderer.is_pick_fresh(&pending));
    assert_eq!(
        wait_collect_pick(&renderer, &pending),
        PickOutcome::Discarded
    );
    assert!(!renderer.is_pick_fresh(&click));
    assert_eq!(wait_collect_pick(&renderer, &click), PickOutcome::Discarded);
    assert!(renderer.picking.readbacks.as_ref().unwrap().hover.is_idle());

    // 4. LOD change invalidates an in-flight pick.
    let pending = submit_settled_hover(&mut renderer, 64, 64).expect("submit before lod");
    sync_two_spheres(
        &mut renderer,
        &molecule,
        crate::SceneLod::Minimum,
        DirtyFlags::empty(),
        &[0, 0],
    );
    assert!(!renderer.is_pick_fresh(&pending));
    assert_eq!(
        wait_collect_pick(&renderer, &pending),
        PickOutcome::Discarded
    );
    assert!(renderer.picking.readbacks.as_ref().unwrap().hover.is_idle());

    // 5. Viewport resize invalidates an in-flight pick.
    let pending = submit_settled_hover(&mut renderer, 64, 64).expect("submit before resize");
    renderer.resize((96, 96));
    assert!(!renderer.is_pick_fresh(&pending));
    assert_eq!(
        wait_collect_pick(&renderer, &pending),
        PickOutcome::Discarded
    );
    assert!(renderer.picking.readbacks.as_ref().unwrap().hover.is_idle());

    // 6. Disabled picking returns Discarded, never Miss.
    let mut disabled = picking_test_renderer(PickingMode::Disabled, viewport, false);
    assert_eq!(disabled.pick_outcome(64, 64), PickOutcome::Discarded);
}

#[test]
#[ignore = "requires a GPU for picking"]
fn marker_only_hover_and_selection_reuse_overlay_id_cache_without_redraw() {
    use lin_alg::f32::Vec3;
    use patinae_mol::{AtomIndex, DirtyFlags};

    let viewport = (128, 128);
    let mut renderer = picking_test_renderer(PickingMode::FullTarget, viewport, true);
    let mut molecule = picking_test_pair(-2.0, 2.0);
    let color_target = renderer
        .ctx
        .device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("patinae.test.overlay_target"),
            size: wgpu::Extent3d {
                width: viewport.0,
                height: viewport.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&Default::default());

    let render_once = |r: &mut RenderState| {
        let mut encoder = r
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("patinae.test.overlay_render"),
            });
        r.render(&color_target, &mut encoder);
        r.ctx.queue.submit(std::iter::once(encoder.finish()));
    };

    renderer.uniforms = picking_test_uniforms(viewport, 45.0);
    renderer.ctx.upload_frame(&renderer.uniforms);
    sync_two_spheres(
        &mut renderer,
        &molecule,
        crate::SceneLod::High,
        DirtyFlags::ALL,
        &[crate::scene_store::marker::MARKER_HOVER, 0],
    );
    render_once(&mut renderer);
    assert_eq!(renderer.picking.overlay_record_count, 1);

    // Moving hover to another atom must reuse the cached full-res overlay ID target.
    sync_two_spheres(
        &mut renderer,
        &molecule,
        crate::SceneLod::High,
        DirtyFlags::HOVER,
        &[0, crate::scene_store::marker::MARKER_HOVER],
    );
    render_once(&mut renderer);
    assert_eq!(renderer.picking.overlay_record_count, 1);

    // Clicking to select an atom must also reuse the cached full-res overlay ID target.
    sync_two_spheres(
        &mut renderer,
        &molecule,
        crate::SceneLod::High,
        DirtyFlags::SELECTION | DirtyFlags::HOVER,
        &[crate::scene_store::marker::MARKER_SELECTED, 0],
    );
    render_once(&mut renderer);
    assert_eq!(renderer.picking.overlay_record_count, 1);

    // Geometry change must invalidate and re-record the overlay ID target.
    assert!(molecule.set_coord(AtomIndex(0), 0, Vec3::new(-3.0, 0.0, 0.0)));
    sync_two_spheres(
        &mut renderer,
        &molecule,
        crate::SceneLod::High,
        DirtyFlags::COORDS,
        &[crate::scene_store::marker::MARKER_SELECTED, 0],
    );
    render_once(&mut renderer);
    assert_eq!(renderer.picking.overlay_record_count, 2);

    // Camera zoom must also invalidate and re-record the overlay ID target.
    renderer.uniforms = picking_test_uniforms(viewport, 30.0);
    renderer.ctx.upload_frame(&renderer.uniforms);
    render_once(&mut renderer);
    assert_eq!(renderer.picking.overlay_record_count, 3);
}

#[test]
fn hover_settles_on_unchanged_state_regardless_of_poll_count() {
    let start = web_time::Instant::now();
    let frame = web_time::Duration::from_millis(8);
    let mut settle = None;
    // Moving camera: a new state every frame, polled three times per frame.
    for step in 0..20u32 {
        let key = PickingStateKey::new(0, u64::from(step), (64, 64));
        for _ in 0..3 {
            assert!(!hover_settled(&mut settle, key, start + frame * step));
        }
    }
    // Camera stopped: the last state settles without any further change.
    let last = PickingStateKey::new(0, 19, (64, 64));
    let stopped = start + frame * 19;
    assert!(!hover_settled(
        &mut settle,
        last,
        stopped + HOVER_SETTLE / 2
    ));
    assert!(hover_settled(&mut settle, last, stopped + HOVER_SETTLE));
    // A cursor move on a still camera keeps the same state: no extra wait.
    assert!(hover_settled(&mut settle, last, stopped + HOVER_SETTLE * 2));
    // Scene, viewport and camera changes each restart the wait.
    for key in [
        PickingStateKey::new(1, 19, (64, 64)),
        PickingStateKey::new(1, 19, (80, 64)),
        PickingStateKey::new(1, 20, (80, 64)),
    ] {
        assert!(!hover_settled(&mut settle, key, stopped + HOVER_SETTLE * 3));
    }
}

#[test]
#[ignore = "requires a GPU for picking"]
fn moving_camera_records_no_hover_passes_and_clicks_stay_immediate() {
    use patinae_mol::DirtyFlags;

    let viewport = (128, 128);
    let molecule = picking_test_pair(-3.0, 3.0);
    for mode in [PickingMode::FullTarget, PickingMode::ScissorRegion] {
        let mut renderer = picking_test_renderer(mode, viewport, false);
        renderer.uniforms = picking_test_uniforms(viewport, 45.0);
        renderer.ctx.upload_frame(&renderer.uniforms);
        sync_two_spheres(
            &mut renderer,
            &molecule,
            crate::SceneLod::High,
            DirtyFlags::ALL,
            &[0, 0],
        );
        let start = web_time::Instant::now();
        let frame = web_time::Duration::from_millis(16);
        let mut now = start;
        for step in 0..12u32 {
            now = start + frame * step;
            renderer.uniforms = picking_test_uniforms(viewport, 45.0 - step as f32 * 0.5);
            renderer.ctx.upload_frame(&renderer.uniforms);
            for _ in 0..2 {
                assert!(renderer
                    .submit_pick_at(36, 64, PickReadbackTarget::Hover, now)
                    .is_none());
            }
        }
        assert_eq!(renderer.picking.record_count, 0, "{mode:?}: moving hover");

        // A click during motion is neither delayed nor gated.
        let click = renderer
            .submit_pick_at(36, 64, PickReadbackTarget::Click, now)
            .expect("immediate click");
        assert!(wait_collect_pick(&renderer, &click).hit().is_some());
        assert_eq!(renderer.picking.record_count, 1, "{mode:?}: click");

        // After the camera stops, the pending hover completes on a later poll.
        let hover = renderer
            .submit_pick_at(36, 64, PickReadbackTarget::Hover, now + HOVER_SETTLE)
            .expect("settled hover");
        assert_eq!(
            wait_collect_pick(&renderer, &hover)
                .hit()
                .map(|hit| hit.atom_id),
            Some(0)
        );
    }
}
