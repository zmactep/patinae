use super::math::hash_view_proj;
use super::state::*;
use crate::picking::RepKind;
use crate::representations::sphere::{SphereLodDiagnostics, SphereRep};
use crate::representations::stick::{StickLodDiagnostics, StickRep};
#[cfg(feature = "stats")]
use crate::stats::FrameStats;

impl RenderState {
    /// Return aggregate sphere Auto-LOD diagnostics for hosts and benches.
    pub fn sphere_lod_diagnostics(&self) -> SphereLodDiagnostics {
        let mut out = SphereLodDiagnostics::default();
        for entry in self.scene.reps.values() {
            if entry.rep.kind() != RepKind::Sphere {
                continue;
            }
            if let Some(rep) = entry.rep.as_any().downcast_ref::<SphereRep>() {
                out.include(rep.lod_diagnostics());
            }
        }
        out
    }

    /// Return aggregate stick Auto-LOD diagnostics for hosts and benches.
    pub fn stick_lod_diagnostics(&self) -> StickLodDiagnostics {
        let mut out = StickLodDiagnostics::default();
        for entry in self.scene.reps.values() {
            if entry.rep.kind() != RepKind::Stick {
                continue;
            }
            if let Some(rep) = entry.rep.as_any().downcast_ref::<StickRep>() {
                out.include(rep.lod_diagnostics());
            }
        }
        out
    }

    /// Take the most recent fully-resolved frame's instrumentation. Returns
    /// `None` until the GPU has caught up with the first ~2 frames after
    /// startup. Compiled out when the `stats` feature is off.
    #[cfg(feature = "stats")]
    pub fn take_frame_stats(&self) -> Option<FrameStats> {
        self.stats.take_latest()
    }

    pub(super) fn prepare_instance_draws(&self, encoder: &mut wgpu::CommandEncoder) {
        for key in &self.scene.draw_order {
            if self
                .scene
                .scene_store
                .needs_raw_draw(crate::picking::ObjectId(key.0))
            {
                if let Some(entry) = self.scene.reps.get(key) {
                    entry.rep.prepare_shadow_depth(encoder, &self.ctx.queue);
                }
            }
        }
    }

    /// Run the full frame: culling, lighting, optional visual overlays,
    /// visible geometry, postprocess, and stats resolution.
    pub fn render(&mut self, target: &wgpu::TextureView, encoder: &mut wgpu::CommandEncoder) {
        if self.memory.sync_error.is_some() {
            return;
        }
        let needs_overlay_id = self.prepare_viewport_targets();
        let uniforms = self.uniforms;
        let hash = self.prepare_frame_geometry(encoder, &uniforms, FramePurpose::Viewport);
        if needs_overlay_id {
            self.refresh_overlay_id_texture(encoder, hash);
        }

        let phase = (self.screen.ssao_frame_counter as f32 * 0.618_034).fract();
        if self.screen.ssao_enabled {
            self.screen.ssao_frame_counter = self.screen.ssao_frame_counter.wrapping_add(1);
        }
        let deferred_cartoons = self.prepare_cartoon_occlusion(encoder);
        self.render_frame(
            encoder,
            RenderFrame {
                deferred_cartoons,
                targets: &self.targets,
                bindings: &self.screen.bindings,
                uniform_bind_group: &self.ctx.frame.bind_group,
                output: target,
                background: self.screen.clear_color,
                purpose: FramePurpose::Viewport,
                ssao_phase: phase,
            },
        );
        self.scene.scene_dirty = false;
        #[cfg(feature = "stats")]
        self.finish_frame_stats(encoder);
    }

    pub(super) fn wants_selection_overlay(&self) -> bool {
        self.screen.selection_overlay_enabled
            && self.memory.policy.overlays.selection_enabled
            && self.scene.has_any_marker
            && self.screen.marking.is_some()
    }

    fn prepare_viewport_targets(&mut self) -> bool {
        let wants_selection_overlay = self.wants_selection_overlay();
        let has_silhouette = self.memory.policy.overlays.silhouette_enabled
            && self.screen.silhouette_params.is_some()
            && self.screen.silhouette.is_some();
        let wants_overlay_id = wants_selection_overlay || has_silhouette;
        let needs_color_scratch = self.screen.aa.mode().enabled() || wants_selection_overlay;
        if needs_color_scratch {
            let color_allocated = self.targets.ensure_color_scratch(&self.ctx.device);
            if color_allocated {
                self.refresh_aa_bindings();
                self.screen.marking_bindings_dirty = true;
            }
        }

        if wants_overlay_id {
            self.ensure_id_pass();
            let id_allocated = self.targets.ensure_overlay_id_targets(&self.ctx.device);
            if id_allocated {
                self.picking.invalidate_overlay_id();
            }
            let marking_allocated = if wants_selection_overlay {
                self.targets.ensure_marking_targets(
                    &self.ctx.device,
                    self.ctx.color_format,
                    self.screen.aa.mode().enabled(),
                )
            } else {
                self.targets.clear_marking_targets();
                self.screen.bindings.marking_bind_groups = None;
                self.screen.bindings.aa_overlay_bindings = None;
                false
            };
            if id_allocated || marking_allocated {
                self.screen.marking_bindings_dirty = true;
                self.screen.marking_params_dirty = true;
            }
            if id_allocated
                || marking_allocated
                || self.screen.bindings.silhouette_bind_group.is_none() && has_silhouette
                || self.screen.bindings.marking_bind_groups.is_none() && wants_selection_overlay
                || self.screen.bindings.aa_overlay_bindings.is_none()
                    && wants_selection_overlay
                    && self.screen.aa.mode().enabled()
            {
                self.refresh_overlay_bind_groups();
            }
        } else if self.targets.overlay_id.is_some() {
            self.targets.clear_overlay_targets();
            self.screen.bindings.silhouette_bind_group = None;
            self.screen.bindings.marking_bind_groups = None;
            self.screen.bindings.aa_overlay_bindings = None;
            self.picking.invalidate_overlay_id();
        }

        has_silhouette
            || wants_selection_overlay && self.screen.bindings.marking_bind_groups.is_some()
    }

    pub(super) fn prepare_frame_geometry(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        uniforms: &crate::FrameUniforms,
        purpose: FramePurpose,
    ) -> u64 {
        #[cfg(feature = "stats")]
        self.stats.mark_record_start();
        if purpose == FramePurpose::Viewport {
            self.poll_viewport_lod();
        }
        let hash = self.prepare_visible_geometry(encoder, uniforms);
        if purpose == FramePurpose::Viewport {
            self.record_viewport_lod_readbacks(encoder);
        }
        self.record_shadow_pass(encoder, uniforms);
        hash
    }

    /// Record the geometry builds and visibility counts consumed by draws, picks and snapshots.
    pub(super) fn prepare_visible_geometry(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        uniforms: &crate::FrameUniforms,
    ) -> u64 {
        let hash = hash_view_proj(&uniforms.view_proj);
        let rebuilt =
            self.record_pending_compute_builds(encoder, crate::representations::BuildStage::Frame);
        if rebuilt {
            self.picking.invalidate_geometry();
        }
        self.prepare_instance_draws(encoder);
        self.dispatch_cull(encoder, uniforms, hash, rebuilt);
        hash
    }

    #[cfg(feature = "stats")]
    pub(super) fn finish_frame_stats(&mut self, encoder: &mut wgpu::CommandEncoder) {
        self.stats.mark_record_end();
        self.stats.resolve_and_map(encoder, &self.ctx.queue);
    }

    pub(super) fn render_frame(&self, encoder: &mut wgpu::CommandEncoder, frame: RenderFrame<'_>) {
        let has_selection_overlay =
            frame.bindings.marking_bind_groups.is_some() && self.wants_selection_overlay();
        let effective_target = if self.screen.aa.mode().enabled() || has_selection_overlay {
            frame
                .targets
                .color_scratch_view
                .as_ref()
                .unwrap_or(frame.output)
        } else {
            frame.output
        };
        let n_fast_overlay = self.count_fast_overlay_reps();
        self.record_opaque_pass(&frame, encoder, effective_target);
        self.record_ssao_chain(&frame, encoder, effective_target);
        self.record_fast_overlay_pass(&frame, encoder, effective_target, n_fast_overlay);
        let wboit = self.wboit_plan(frame.targets);
        if wboit.count != 0 {
            if let Some(split) = wboit.split_at {
                self.record_translucent_pass(&frame, encoder, 0..split);
            }
            self.record_translucent_pass(
                &frame,
                encoder,
                wboit.split_at.unwrap_or(0)..self.scene.draw_order.len(),
            );
            self.record_wboit_composite(&frame, encoder, effective_target);
        }
        self.record_stroke_overlay(&frame, encoder, effective_target);
        self.record_silhouette_overlay(&frame, encoder, effective_target);
        if frame.purpose == FramePurpose::Viewport {
            self.record_atom_markers(&frame, encoder, effective_target);
        }
        if has_selection_overlay {
            if let Some(overlay_target) = if self.screen.aa.mode().enabled() {
                frame.targets.overlay_color_scratch.as_ref()
            } else {
                Some(frame.output)
            } {
                self.record_marking_overlay(&frame, encoder, overlay_target);
            }
        }
        self.record_raster_aa(&frame, encoder, has_selection_overlay);
    }
}

#[test]
#[ignore = "requires a real GPU"]
fn gpu_fog_uses_linear_depth_for_lit_and_unlit_geometry() {
    use super::sync_flow::{instance_test_device, instance_test_molecule, instance_test_object};
    use crate::{capture::capture_rgba, FrameUniforms, RenderInput, SceneLod};
    use patinae_mol::RepMask;
    use patinae_settings::{ResolvedSettings, Settings};

    let (device, queue) = instance_test_device();
    let mut state = RenderState::new(device, queue, wgpu::TextureFormat::Rgba8Unorm, (128, 128));
    for (rep, width) in [
        (RepMask::LINES, 1.0),
        (RepMask::LINES, 4.0),
        (RepMask::DOTS, 1.0),
        (RepMask::SPHERES, 1.0),
        (RepMask::STICKS, 1.0),
    ] {
        let molecule = instance_test_molecule(rep);
        let colors = vec![[1.; 4]; molecule.atom_count()];
        let mut object = instance_test_object(&molecule, &colors, rep, 1, None);
        object.transform[3][0] = -1001.;
        object.transform[3][1] = -5.;
        let mut settings = ResolvedSettings::resolve(&Settings::default(), None);
        settings.line.width = width;
        let input = RenderInput {
            objects: &[object],
            maps: &[],
            strokes: &[],
            settings: &settings,
            lod: SceneLod::Auto,
        };
        for perspective in [false, true] {
            let mut draw = |clip, amount, pivot| {
                let mut frame = FrameUniforms::default()
                    .with_test_camera(40., 12., perspective, clip)
                    .with_flat_lighting();
                frame.fog = [pivot, 12., amount, 0.];
                capture_rgba(&mut state, 128, 128, &frame, &input).unwrap()
            };
            let clear = draw((30., 50.), 0., 40.);
            let fogged = draw((30., 50.), 1., 40.);
            let wide = draw((0.1, 1000.), 1., 40.);
            let distant = draw((0.1, 1000.), 1., 28.);
            let red = |pixels: &[u8]| pixels.iter().step_by(4).map(|&v| f32::from(v)).sum::<f32>();
            // At the pivot, a ramp starting at zero mixes 50% background.
            let ratio = red(&fogged) / red(&clear);
            assert!(red(&distant) < red(&fogged) * 0.5);
            assert!(
                (0.3..0.7).contains(&ratio),
                "{rep:?} width={width}, perspective={perspective}: {ratio}"
            );
            assert!(
                (red(&wide) / red(&fogged) - 1.).abs() < 0.01,
                "{rep:?} width={width}"
            );
            assert!(clear[3..]
                .iter()
                .step_by(4)
                .eq(fogged[3..].iter().step_by(4)));
        }
    }
}

#[test]
#[ignore = "requires a real GPU"]
fn gpu_fog_on_overlapping_dots_uses_the_nearest_sample_in_either_order() {
    use super::sync_flow::{instance_test_device, instance_test_molecule, instance_test_object};
    use crate::{capture::capture_rgba, FrameUniforms, RenderInput, SceneLod};
    use patinae_mol::RepMask;
    use patinae_settings::{ResolvedSettings, Settings};

    let (device, queue) = instance_test_device();
    let mut state = RenderState::new(device, queue, wgpu::TextureFormat::Rgba8Unorm, (128, 128));
    let molecule = instance_test_molecule(RepMask::DOTS);
    let colors = vec![[1.; 4]; molecule.atom_count()];
    let settings = ResolvedSettings::resolve(&Settings::default(), None);
    let mut frame = FrameUniforms::default().with_test_camera(40., 12., false, (1., 80.));
    frame.fog = [40., 12., 1., 0.];
    // In orthographic projection the two layers cover exactly the same pixels.
    for offsets in [[10., -10.], [-10., 10.]] {
        let objects = [0, 1].map(|i| {
            let mut object = instance_test_object(&molecule, &colors, RepMask::DOTS, i + 1, None);
            object.transform[3] = [-1001., -5., offsets[i as usize], 1.];
            object
        });
        let input = RenderInput {
            objects: &objects,
            maps: &[],
            strokes: &[],
            settings: &settings,
            lod: SceneLod::Auto,
        };
        let pixels = capture_rgba(&mut state, 128, 128, &frame, &input).unwrap();
        let mut covered = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[3] != 0)
            .peekable();
        assert!(covered.peek().is_some());
        assert!(
            covered.all(|pixel| pixel[0] > 128),
            "far layer won: {offsets:?}"
        );
    }
}
