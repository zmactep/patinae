use super::math::hash_object_ids;
use super::state::*;
use crate::map_contour::MapEntry;
use crate::memory::bytes_to_mib;
use crate::memory::GpuMemoryUsage;
use crate::memory::{
    current_warning_keys, plan_rep_budget, RepBudgetDiagnostic, RepBudgetInput, RepBuildDecision,
    RepQualityLevel,
};
use crate::picking::pass::PickingParams;
use crate::picking::RepKind;
use crate::render_input::{RenderInput, RenderMapInput, RenderObjectInput, RenderStrokeInput};
use crate::representations::catalog::{self, RepCatalogEntry};
use crate::scene_store::SceneStoreCompactionStats;
use crate::BufferSizeError;
use patinae_mol::{AtomIndex, DirtyFlags};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RepSyncOutcome {
    Unchanged,
    Updated,
    Created,
}

impl RepSyncOutcome {
    fn created(self) -> bool {
        matches!(self, Self::Created)
    }
}

impl RenderState {
    /// Pull-based scene update. Rebuilds dirty representations and uploads
    /// material LUTs.
    ///
    /// # Errors
    /// Returns a resource size error; callers must not render the failed update.
    pub fn sync(&mut self, input: &RenderInput) -> Result<(), BufferSizeError> {
        self.sync_checked(input, None)
    }

    /// Synchronizes the scene with timing instrumentation.
    ///
    /// # Errors
    /// Returns a resource size error; callers must not render the failed update.
    pub fn sync_with_timer<F>(
        &mut self,
        input: &RenderInput,
        mut now_ms: F,
    ) -> Result<(), BufferSizeError>
    where
        F: FnMut() -> f64,
    {
        let timer: &mut dyn FnMut() -> f64 = &mut now_ms;
        self.sync_checked(input, Some(timer))
    }

    fn sync_checked(
        &mut self,
        input: &RenderInput,
        now_ms: Option<&mut dyn FnMut() -> f64>,
    ) -> Result<(), BufferSizeError> {
        let result = self.sync_impl(input, now_ms);
        if let Err(error) = result {
            if self.memory.sync_error != Some(error) {
                let message =
                    format!("Rendering paused: {error}. Reduce the scene size to resume.");
                log::warn!("{message}");
                self.memory.pending_warnings.push(message);
            }
        }
        self.memory.sync_error = result.err();
        result
    }

    pub fn last_sync_timings(&self) -> RenderSyncTimings {
        self.last_sync_timings
    }

    fn sync_impl(
        &mut self,
        input: &RenderInput,
        mut now_ms: Option<&mut dyn FnMut() -> f64>,
    ) -> Result<(), BufferSizeError> {
        #[cfg(feature = "stats")]
        {
            self.stats.frame_begin();

            self.stats.mark_sync_start();
        }

        let mut timings = RenderSyncTimings::default();
        let t0 = sync_now(&mut now_ms);

        // Track representation cache lifetime separately from the reps drawn
        // this frame. Surface/mesh/cartoon/ribbon can stay cached while
        // hidden because their shaders discard per-rep visibility, but
        // render passes must only iterate `draw_keep`.

        let mut keep: HashSet<(u32, RepKind)> = HashSet::with_capacity(self.scene.reps.len());
        let mut draw_keep: HashSet<(u32, RepKind)> = HashSet::with_capacity(self.scene.reps.len());
        let mut effective_dirty_by_object: HashMap<u32, DirtyFlags> =
            HashMap::with_capacity(input.objects.len());

        let object_hash = hash_object_ids(input.objects.iter().map(|o| o.object_id.0));

        let marker_dirty = self.memory.sync_error.is_some()
            || object_hash != self.scene.marker_object_hash
            || input.objects.iter().any(|o| {
                !self.scene.scene_store.has_slot(o.object_id)
                    || o.dirty.intersects(
                        patinae_mol::DirtyFlags::SELECTION
                            | patinae_mol::DirtyFlags::HOVER
                            | patinae_mol::DirtyFlags::TOPOLOGY,
                    )
            });

        if marker_dirty {
            self.scene.has_any_marker = input.objects.iter().any(|o| o.has_markers);

            self.scene.marker_object_hash = object_hash;
        }

        // Detect objects whose molecule content was swapped under the same

        // `ObjectId` (host re-loaded into the same slot — atom count

        // changed). Drop per-rep state for those objects so the reps

        // re-create their instance / indirect buffers against the new

        // atom count. SceneStore handles its own orphaning in `ensure_slot`.

        let mut evict_object_ids: Vec<u32> = Vec::new();

        for obj in input.objects {
            if let Some(existing) = self.scene.scene_store.slot(obj.object_id) {
                let new_atom_count = obj.molecule.atom_count() as u32;

                if existing.atom_count != new_atom_count
                    || existing.bond_count != obj.molecule.bond_count() as u32
                {
                    evict_object_ids.push(obj.object_id.0);
                }
            }
        }

        if !evict_object_ids.is_empty() {
            self.scene
                .reps
                .retain(|(obj_id, _), _| !evict_object_ids.contains(obj_id));

            self.scene.scene_dirty = true;
        }

        // Marker LUT changes do not rebuild representation buffers or scene
        // ordering/bounds. The host still requests a redraw so the marking
        // overlay sees the updated LUT; geometry / visibility changes
        // additionally invalidate cached id textures below.
        let lod_dirty = self.scene.lod != input.lod;
        if lod_dirty {
            self.scene.lod = input.lod;
        }

        let retry = self.memory.sync_error.is_some();
        let mut scene_changed = retry || !evict_object_ids.is_empty() || lod_dirty;
        let mut picking_cache_dirty = retry || !evict_object_ids.is_empty() || lod_dirty;
        let mut draw_order_dirty = retry || !evict_object_ids.is_empty();
        let mut map_order_dirty = false;
        let mut stroke_order_dirty = false;
        let mut bounds_dirty = retry || !evict_object_ids.is_empty();

        let scene_affecting_dirty = patinae_mol::DirtyFlags::COORDS
            | patinae_mol::DirtyFlags::REPS
            | patinae_mol::DirtyFlags::VISIBILITY
            | patinae_mol::DirtyFlags::DRAW_MASK
            | patinae_mol::DirtyFlags::TOPOLOGY
            | patinae_mol::DirtyFlags::LOD;
        let draw_order_affecting_dirty = patinae_mol::DirtyFlags::REPS
            | patinae_mol::DirtyFlags::VISIBILITY
            | patinae_mol::DirtyFlags::DRAW_MASK
            | patinae_mol::DirtyFlags::TOPOLOGY
            | patinae_mol::DirtyFlags::LOD;
        let bounds_affecting_dirty = patinae_mol::DirtyFlags::COORDS
            | patinae_mol::DirtyFlags::REPS
            | patinae_mol::DirtyFlags::VISIBILITY
            | patinae_mol::DirtyFlags::TOPOLOGY;

        let mut object_offsets_changed = false;

        if self
            .scene
            .scene_store
            .retain_objects(input.objects.iter().map(|obj| obj.object_id))
        {
            scene_changed = true;
            picking_cache_dirty = true;
            draw_order_dirty = true;
            bounds_dirty = true;
            object_offsets_changed = true;
        }

        // Push every input object into the scene store first — every rep

        // reads its data from there.

        for obj in input.objects {
            let was_evicted = evict_object_ids.contains(&obj.object_id.0);

            let slot_was_new = !self.scene.scene_store.has_slot(obj.object_id);

            let effective_dirty = if retry || was_evicted || slot_was_new {
                // Brand-new slot OR slot replaced under same id ⇒ rewrite

                // everything (atoms, coords, color, mask, marker, bonds, csr,

                // obj_table). The host's incoming `dirty` may underreport

                // (e.g. only COORDS) when the molecule content was swapped.

                patinae_mol::DirtyFlags::ALL
            } else {
                let mut dirty = obj.dirty;
                if lod_dirty {
                    dirty |= DirtyFlags::LOD;
                }
                dirty
            };
            effective_dirty_by_object.insert(obj.object_id.0, effective_dirty);

            if slot_was_new || effective_dirty.intersects(scene_affecting_dirty) {
                scene_changed = true;
                picking_cache_dirty = true;
            }

            if slot_was_new || was_evicted || effective_dirty.intersects(draw_order_affecting_dirty)
            {
                draw_order_dirty = true;
            }

            if slot_was_new || was_evicted || effective_dirty.intersects(bounds_affecting_dirty) {
                bounds_dirty = true;
            }

            if slot_was_new || was_evicted {
                object_offsets_changed = true;
            }

            self.scene.scene_store.sync_object(obj, effective_dirty);
        }
        let scene_store_compaction = if retry
            || self
                .scene
                .scene_store
                .should_compact(self.memory.policy.scene_store.compaction)
        {
            self.scene.scene_store.compact()
        } else {
            Default::default()
        };
        if scene_store_compaction.ran {
            scene_changed = true;
            picking_cache_dirty = true;
            draw_order_dirty = true;
            bounds_dirty = true;
            object_offsets_changed = true;
            self.memory.rep_budget_request_cache.clear();
        }
        timings.scene_store_object_sync_ms = sync_elapsed(&mut now_ms, t0);

        if object_offsets_changed {
            self.screen.marking_offsets_dirty = true;
        }
        self.flush_scene_store(scene_store_compaction, &mut timings, &mut now_ms)?;

        let t0 = sync_now(&mut now_ms);
        let selection_changed = object_offsets_changed
            || self.screen.atom_markers_rebuild_all
            || marker_dirty
                && effective_dirty_by_object
                    .values()
                    .any(|flags| flags.intersects(DirtyFlags::TOPOLOGY | DirtyFlags::SELECTION));
        if selection_changed {
            if let Some(marking) = &mut self.screen.marking {
                if marking.sync_copy_selections(&self.ctx, input.objects)? {
                    self.screen.marking_bindings_dirty = true;
                    self.screen.marking_offsets_dirty = true;
                }
            }
        }
        self.sync_atom_markers(input, &effective_dirty_by_object)?;
        self.refresh_marking_resources();
        timings.marking_resources_ms = sync_elapsed(&mut now_ms, t0);

        let rep_budget_diagnostics = self.plan_rep_budget_for_input(
            input,
            &effective_dirty_by_object,
            &mut timings,
            &mut now_ms,
        )?;
        let t0 = sync_now(&mut now_ms);
        let budget_plans = rep_budget_plan_map(&rep_budget_diagnostics);
        self.update_rep_budget_diagnostics(rep_budget_diagnostics);

        for obj in input.objects {
            for rep in catalog::active_entries(obj.draw_reps) {
                if let Some(table) = obj.instances.filter(|_| {
                    matches!(
                        rep.kind,
                        RepKind::Cartoon | RepKind::Ribbon | RepKind::Surface | RepKind::Mesh
                    )
                }) {
                    let canonical = crate::render_input::canonical_instance_groups(table);
                    let groups: std::collections::BTreeSet<u32> = table
                        .copies
                        .iter()
                        .map(|copy| canonical[copy.group as usize])
                        .collect();
                    for group in groups {
                        let subset = obj.for_subset(group);
                        let key = (subset.object_id.0, rep.kind);
                        let budget_plan = budget_plans
                            .get(&(obj.object_id.0, rep.kind))
                            .copied()
                            .unwrap_or_else(RepBudgetPlan::build);
                        if budget_plan.decision.is_skip() {
                            continue;
                        }
                        if self
                            .sync_rep(&subset, input.settings, rep, lod_dirty, budget_plan)
                            .created()
                        {
                            scene_changed = true;
                            picking_cache_dirty = true;
                            draw_order_dirty = true;
                            bounds_dirty = true;
                        }
                        keep.insert(key);
                        draw_keep.insert(key);
                    }
                    continue;
                }
                let key = (obj.object_id.0, rep.kind);
                let budget_plan = budget_plans
                    .get(&key)
                    .copied()
                    .unwrap_or_else(RepBudgetPlan::build);
                if budget_plan.decision.is_skip() {
                    continue;
                }
                if self
                    .sync_rep(obj, input.settings, rep, lod_dirty, budget_plan)
                    .created()
                {
                    scene_changed = true;
                    picking_cache_dirty = true;
                    draw_order_dirty = true;
                    bounds_dirty = true;
                }
                keep.insert(key);
                draw_keep.insert(key);
            }
        }

        for obj in input.objects {
            let dirty = effective_dirty_by_object
                .get(&obj.object_id.0)
                .copied()
                .unwrap_or(obj.dirty);
            if !can_retain_hidden_rep_cache(dirty) {
                continue;
            }
            let hidden_cached_keys: Vec<(u32, RepKind)> = self
                .scene
                .reps
                .keys()
                .copied()
                .filter(|key| key.0 == obj.object_id.0)
                .filter(|key| hidden_rep_cacheable(key.1))
                .filter(|key| {
                    catalog::entry(key.1)
                        .is_some_and(|entry| obj.visible_reps.is_visible(entry.mask))
                })
                .filter(|key| !draw_keep.contains(key))
                .filter(|key| {
                    hidden_cache_allowed_by_budget(
                        *key,
                        &budget_plans,
                        self.memory.policy.budget_bytes.is_some(),
                    )
                })
                .collect();
            keep.extend(hidden_cached_keys);
        }
        timings.rep_sync_ms += sync_elapsed(&mut now_ms, t0);

        // Drop reps for objects/representations no longer in the input.

        let t0 = sync_now(&mut now_ms);
        if rep_key_set_changed(
            self.scene.reps.keys().copied(),
            self.scene.reps.len(),
            &keep,
        ) {
            scene_changed = true;
            picking_cache_dirty = true;
            draw_order_dirty = true;
            bounds_dirty = true;

            self.scene.reps.retain(|k, _| keep.contains(k));
        }
        timings.order_bounds_ms += sync_elapsed(&mut now_ms, t0);

        let t0 = sync_now(&mut now_ms);
        let mut keep_maps: HashSet<u32> = HashSet::with_capacity(input.maps.len());
        for map in input.maps {
            keep_maps.insert(map.object_id.0);
            let entry_existed = self.scene.maps.contains_key(&map.object_id.0);
            if !entry_existed {
                let entry = MapEntry::new(
                    map,
                    &self.ctx.device,
                    &self.ctx.queue,
                    &self.geometry.map_params_layout,
                );
                self.scene.maps.insert(map.object_id.0, entry);
                scene_changed = true;
                map_order_dirty = true;
                bounds_dirty = true;
                continue;
            }
            let Some(entry) = self.scene.maps.get_mut(&map.object_id.0) else {
                continue;
            };
            if entry.sync(map, &self.ctx.device, &self.ctx.queue) {
                scene_changed = true;
                bounds_dirty = true;
            }
        }

        if self.scene.maps.len() != keep_maps.len() {
            scene_changed = true;
            map_order_dirty = true;
            bounds_dirty = true;
            self.scene
                .maps
                .retain(|object_id, _| keep_maps.contains(object_id));
        }

        if !map_order_dirty
            && !self
                .scene
                .map_draw_order
                .iter()
                .copied()
                .eq(input.maps.iter().map(|map| map.object_id.0))
        {
            scene_changed = true;
            map_order_dirty = true;
        }
        timings.map_sync_ms = sync_elapsed(&mut now_ms, t0);

        let t0 = sync_now(&mut now_ms);
        let stroke_bounds_hash = hash_stroke_bounds(input.strokes);
        if self.scene.stroke_bounds_hash != stroke_bounds_hash {
            self.scene.stroke_bounds_hash = stroke_bounds_hash;
            bounds_dirty = true;
            scene_changed = true;
        }
        let mut keep_strokes: HashSet<u32> = HashSet::with_capacity(input.strokes.len());
        for stroke in input
            .strokes
            .iter()
            .filter(|stroke| has_drawable_strokes(stroke))
        {
            keep_strokes.insert(stroke.object_id.0);
            let entry_existed = self.scene.strokes.contains_key(&stroke.object_id.0);
            if !entry_existed {
                let entry = crate::stroke::StrokeEntry::new(stroke, &self.ctx.device);
                self.scene.strokes.insert(stroke.object_id.0, entry);
                scene_changed = true;
                stroke_order_dirty = true;
                bounds_dirty = true;
                continue;
            }
            let Some(entry) = self.scene.strokes.get_mut(&stroke.object_id.0) else {
                continue;
            };
            if entry.sync(stroke, &self.ctx.device, &self.ctx.queue) {
                scene_changed = true;
                bounds_dirty = true;
            }
        }
        if self.scene.strokes.len() != keep_strokes.len() {
            self.scene
                .strokes
                .retain(|object_id, _| keep_strokes.contains(object_id));
            scene_changed = true;
            stroke_order_dirty = true;
            bounds_dirty = true;
        }
        if !stroke_order_dirty
            && !self.scene.stroke_draw_order.iter().copied().eq(input
                .strokes
                .iter()
                .filter(|stroke| has_drawable_strokes(stroke))
                .map(|stroke| stroke.object_id.0))
        {
            scene_changed = true;
            stroke_order_dirty = true;
        }
        timings.stroke_sync_ms = sync_elapsed(&mut now_ms, t0);

        // Rebuild stable draw order. Sort by `RepKind` discriminant first so

        // every pass groups pipeline switches; tie-break by `object_id` for

        // deterministic ordering across runs.

        let t0 = sync_now(&mut now_ms);
        if draw_order_dirty {
            self.scene.draw_order.clear();

            self.scene.draw_order.extend(draw_keep.iter().copied());

            self.scene
                .draw_order
                .sort_by_key(|(obj_id, kind)| (*kind as u32, *obj_id));
        }

        if map_order_dirty {
            self.scene.map_draw_order.clear();
            self.scene
                .map_draw_order
                .extend(input.maps.iter().map(|map| map.object_id.0));
        }

        if stroke_order_dirty {
            self.scene.stroke_draw_order.clear();
            self.scene.stroke_draw_order.extend(
                input
                    .strokes
                    .iter()
                    .filter(|stroke| has_drawable_strokes(stroke))
                    .map(|stroke| stroke.object_id.0),
            );
        }

        if bounds_dirty || self.scene.scene_bounds.is_none() {
            self.scene.scene_bounds =
                compute_scene_bounds(input.objects, input.maps, input.strokes);
        }

        if self.sync_manual_picking(input, draw_keep.len()) {
            picking_cache_dirty = true;
        }
        timings.order_bounds_ms += sync_elapsed(&mut now_ms, t0);

        // Dispatch GPU instance-build compute for SceneStore-resident

        // reps (sphere today; stick/line/dot/ellipsoid follow). One

        // command encoder per sync; submitted iff at least one rep

        // recorded work.

        let t0 = sync_now(&mut now_ms);
        let compute_dispatched = self.dispatch_pending_compute_builds();
        timings.compute_dispatch_ms = sync_elapsed(&mut now_ms, t0);
        if compute_dispatched {
            scene_changed = true;
            picking_cache_dirty = true;
        }

        if scene_changed {
            self.scene.scene_dirty = true;
            self.invalidate_cull_cache();
        }

        if picking_cache_dirty {
            self.picking.invalidate_geometry();
        }

        #[cfg(feature = "stats")]
        self.stats.mark_sync_end();

        self.last_sync_timings = timings;
        Ok(())
    }

    fn sync_rep(
        &mut self,

        obj: &RenderObjectInput<'_>,

        settings: &patinae_settings::ResolvedSettings,

        rep_catalog: &'static RepCatalogEntry,

        lod_dirty: bool,

        budget_plan: RepBudgetPlan,
    ) -> RepSyncOutcome {
        let kind = rep_catalog.kind;
        let key = (obj.object_id.0, kind);
        // A rejected sync may have consumed CPU-side changes without updating
        // existing geometry. Rebuild it on the first successful retry as well.
        let object_dirty = if self.memory.sync_error.is_some() {
            DirtyFlags::ALL
        } else {
            obj.dirty
        };

        let entry_existed = self.scene.reps.contains_key(&key);
        let budget_dirty = if entry_existed {
            self.scene.reps.get_mut(&key).is_some_and(|entry| {
                entry
                    .rep
                    .apply_budget_decision(budget_plan.decision, budget_plan.quality)
            })
        } else {
            false
        };

        // Fast path: entry already exists and the host has no pending dirty
        // bits for this object. Skip the entire build — no atom iteration,
        // no `write_buffer`. Dominant cost on assemblies with hundreds of
        // chain copies; rotating the camera redraws the same geometry
        // without any per-rep CPU work.

        if entry_existed && object_dirty.is_empty() && !lod_dirty && !budget_dirty {
            return RepSyncOutcome::Unchanged;
        }

        let marker_or_draw_only = object_dirty
            .difference(
                patinae_mol::DirtyFlags::SELECTION
                    | patinae_mol::DirtyFlags::HOVER
                    | patinae_mol::DirtyFlags::DRAW_MASK,
            )
            .is_empty();

        if entry_existed && marker_or_draw_only && !lod_dirty && !budget_dirty {
            return RepSyncOutcome::Unchanged;
        }

        let exact_surface = self.unbudgeted_metal();
        let line_half_width = self.line_hit_half_width();
        let entry = self.scene.reps.entry(key).or_insert_with(|| {
            let rep = rep_catalog.construct(&self.ctx.device);

            let picking = self.picking.id_pass.as_ref().map(|pp| {
                let mut params = PickingParams::new(kind, obj.object_id);
                params.line_half_width = line_half_width;

                let (buffer, bind_group) = pp.make_params(&self.ctx.device, params);

                RepPickingState {
                    buffer,
                    bind_group,
                    line_half_width,
                }
            });

            RepEntry {
                rep,

                picking,

                draw_phase: crate::representations::DrawPhase::Opaque,
            }
        });

        if !entry_existed {
            entry
                .rep
                .apply_budget_decision(budget_plan.decision, budget_plan.quality);
        }

        // For a freshly-created rep the host's dirty mask may be empty

        // (e.g. visible_reps just toggled SPHERES on without touching atoms).

        // Force a full rebuild on first sight so the rep has buffers.

        let effective_dirty = if entry_existed {
            let mut dirty = object_dirty;
            if lod_dirty {
                dirty |= patinae_mol::DirtyFlags::LOD;
            }
            dirty
        } else {
            patinae_mol::DirtyFlags::ALL
        };

        if kind == RepKind::Surface {
            // The exact surface build is a renderer policy; apply it before every build.
            if let Some(surface) = entry
                .rep
                .as_any_mut()
                .downcast_mut::<crate::representations::surface::SurfaceRep>()
            {
                surface.set_exact_build_enabled(exact_surface);
            }
        }

        entry.rep.build(
            obj,
            settings,
            effective_dirty,
            &self.ctx.device,
            &self.ctx.queue,
        );

        entry.draw_phase = entry.rep.draw_phase();
        if entry_existed {
            RepSyncOutcome::Updated
        } else {
            RepSyncOutcome::Created
        }
    }

    fn flush_scene_store(
        &mut self,
        mut compaction: SceneStoreCompactionStats,
        timings: &mut RenderSyncTimings,
        now_ms: &mut Option<&mut dyn FnMut() -> f64>,
    ) -> Result<(), BufferSizeError> {
        let start = sync_now(now_ms);
        let flush = self.scene.scene_store.flush(
            &self.ctx.device,
            &self.ctx.queue,
            &self.scene.scene_layout,
            self.memory.policy.scene_store.growth,
        )?;
        timings.scene_store_flush_ms += sync_elapsed(now_ms, start);
        timings.marker_lut_upload_bytes += flush.marker_lut_upload_bytes;
        timings.marker_lut_upload_ranges += flush.marker_lut_upload_ranges;
        timings.marker_lut_reallocated |= flush.marker_lut_reallocated;
        timings.scene_store_fragmentation = flush.fragmentation;
        if compaction.ran {
            compaction.finish_after_flush(flush.fragmentation.capacity_bytes);
            timings.scene_store_compaction = compaction;
            log_scene_store_compaction(compaction, self.memory.policy.profile);
        }
        self.screen.marking_bindings_dirty |= flush.marker_lut_reallocated;
        Ok(())
    }

    fn plan_rep_budget_for_input(
        &mut self,
        input: &RenderInput,
        effective_dirty_by_object: &HashMap<u32, DirtyFlags>,
        timings: &mut RenderSyncTimings,
        now_ms: &mut Option<&mut dyn FnMut() -> f64>,
    ) -> Result<Vec<RepBudgetDiagnostic>, BufferSizeError> {
        let mut plan_start = sync_now(now_ms);
        let active_rep_count = input
            .objects
            .iter()
            .map(|obj| catalog::active_entries(obj.draw_reps).count())
            .sum();
        let mut requests = Vec::with_capacity(active_rep_count);
        let mut active_budget_keys = HashSet::with_capacity(active_rep_count);
        for obj in input.objects {
            for rep in catalog::active_entries(obj.draw_reps) {
                let key = (obj.object_id.0, rep.kind);
                active_budget_keys.insert(key);
                let dirty = effective_dirty_by_object
                    .get(&obj.object_id.0)
                    .copied()
                    .unwrap_or(obj.dirty);
                if should_reuse_budget_request(rep, dirty) {
                    if let Some(cached) = self.memory.rep_budget_request_cache.get(&key) {
                        requests.push(cached.clone());
                        continue;
                    }
                }

                let request = rep.budget_request(obj, input.settings);
                self.memory
                    .rep_budget_request_cache
                    .insert(key, request.clone());
                requests.push(request);
            }
        }
        self.memory
            .rep_budget_request_cache
            .retain(|key, _| active_budget_keys.contains(key));
        let limits = self.ctx.device.limits();
        let (diagnostics, fixed_reserved_bytes) = loop {
            let fixed_reserved_bytes = self
                .memory_snapshot()
                .total_capacity_bytes()
                .saturating_sub(replaceable_rep_capacity_bytes(&self.scene))
                .saturating_sub(self.capture.resident_bytes());
            let plan = RepBudgetInput {
                policy: self.memory.policy,
                fixed_reserved_bytes,
                device_limits: &limits,
                requests: &requests,
                active_rep_count,
            };
            let diagnostics = plan_rep_budget(plan);
            let savings = self.scene.scene_store.reclaimable_reused_bytes();
            if savings == 0
                || plan.policy.budget_bytes.is_none()
                || diagnostics
                    .iter()
                    .all(|rep| rep.decision == RepBuildDecision::Build)
            {
                break (diagnostics, fixed_reserved_bytes);
            }
            // Reclaim the previous scene's buffers only if doing so changes a build decision.
            if diagnostics
                == plan_rep_budget(RepBudgetInput {
                    fixed_reserved_bytes: fixed_reserved_bytes.saturating_sub(savings),
                    ..plan
                })
            {
                break (diagnostics, fixed_reserved_bytes);
            }
            // Compaction clears the reuse flag. Replan once using the actual new allocations.
            timings.rep_sync_ms += sync_elapsed(now_ms, plan_start);
            let start = sync_now(now_ms);
            let compaction = self.force_scene_store_compaction();
            timings.scene_store_object_sync_ms += sync_elapsed(now_ms, start);
            self.flush_scene_store(compaction, timings, now_ms)?;
            let start = sync_now(now_ms);
            self.refresh_marking_resources();
            timings.marking_resources_ms += sync_elapsed(now_ms, start);
            plan_start = sync_now(now_ms);
        };
        if self.capture.resident_bytes() != 0 {
            let reserved = diagnostics
                .iter()
                .filter(|rep| !rep.decision.is_skip())
                .fold(fixed_reserved_bytes, |used, rep| {
                    used.saturating_add(rep.estimate.reserved_bytes())
                });
            self.reserve_viewport_bytes(reserved);
        }
        timings.rep_sync_ms += sync_elapsed(now_ms, plan_start);
        Ok(diagnostics)
    }

    fn update_rep_budget_diagnostics(&mut self, diagnostics: Vec<RepBudgetDiagnostic>) {
        let current_warning_keys = current_warning_keys(&diagnostics);
        for diagnostic in &diagnostics {
            let Some(key) = diagnostic.warning_key() else {
                continue;
            };
            if !self.memory.warned_rep_budget.contains(&key) {
                let message = rep_budget_warning(*diagnostic, self.memory.policy.profile);
                log::warn!("patinae-render: {message}");
                self.memory.pending_warnings.push(message);
            }
        }
        self.memory
            .warned_rep_budget
            .retain(|key| current_warning_keys.contains(key));
        self.memory.warned_rep_budget.extend(current_warning_keys);
        self.memory.rep_budget_diagnostics = diagnostics;
    }
}

fn should_reuse_budget_request(rep: &'static RepCatalogEntry, dirty: DirtyFlags) -> bool {
    dirty.is_empty() || !rep.budget_estimate_invalidated_by(dirty)
}

#[derive(Debug, Clone, Copy)]
struct RepBudgetPlan {
    decision: RepBuildDecision,
    quality: RepQualityLevel,
}

impl RepBudgetPlan {
    const fn build() -> Self {
        Self {
            decision: RepBuildDecision::Build,
            quality: RepQualityLevel::Full,
        }
    }

    const fn from_diagnostic(diagnostic: RepBudgetDiagnostic) -> Self {
        Self {
            decision: diagnostic.decision,
            quality: diagnostic.estimate.quality,
        }
    }
}

fn rep_budget_plan_map(
    diagnostics: &[RepBudgetDiagnostic],
) -> HashMap<(u32, RepKind), RepBudgetPlan> {
    let mut decisions = HashMap::with_capacity(diagnostics.len());
    decisions.extend(diagnostics.iter().map(|diagnostic| {
        (
            (diagnostic.object_id.0, diagnostic.kind),
            RepBudgetPlan::from_diagnostic(*diagnostic),
        )
    }));
    decisions
}

fn hidden_cache_allowed_by_budget(
    key: (u32, RepKind),
    decisions: &HashMap<(u32, RepKind), RepBudgetPlan>,
    budget_enforced: bool,
) -> bool {
    decisions
        .get(&key)
        .map_or(!budget_enforced, |plan| !plan.decision.is_skip())
}

fn replaceable_rep_capacity_bytes(scene: &SceneRuntime) -> u64 {
    scene.reps.values().fold(0_u64, |bytes, entry| {
        let rep = entry.rep.memory_usage();
        let picking = entry
            .picking
            .as_ref()
            .map(|picking| GpuMemoryUsage::allocation(picking.buffer.size()))
            .unwrap_or_default();
        bytes
            .saturating_add(rep.capacity_bytes)
            .saturating_add(picking.capacity_bytes)
    })
}

fn rep_budget_warning(
    diagnostic: RepBudgetDiagnostic,
    profile: crate::RenderMemoryProfile,
) -> String {
    match diagnostic.decision {
        RepBuildDecision::Downgrade => format!(
            "{:?} for object {} downgraded by render memory profile {} to {:?} ({:.2} MiB estimated).",
            diagnostic.kind,
            diagnostic.object_id.0,
            profile,
            diagnostic.estimate.quality,
            bytes_to_mib(diagnostic.estimate.reserved_bytes())
        ),
        RepBuildDecision::Chunk { max_chunk_bytes } => format!(
            "{:?} for object {} chunked by render memory profile {} to {:.2} MiB chunks ({:.2} MiB estimated).",
            diagnostic.kind,
            diagnostic.object_id.0,
            profile,
            bytes_to_mib(max_chunk_bytes),
            bytes_to_mib(diagnostic.estimate.reserved_bytes())
        ),
        RepBuildDecision::Skip { reason } => format!(
            "{:?} for object {} skipped by render memory profile {}: {:?} ({:.2} MiB estimated).",
            diagnostic.kind,
            diagnostic.object_id.0,
            profile,
            reason,
            bytes_to_mib(diagnostic.estimate.reserved_bytes())
        ),
        RepBuildDecision::Build => String::new(),
    }
}

fn log_scene_store_compaction(
    compaction: SceneStoreCompactionStats,
    profile: crate::RenderMemoryProfile,
) {
    let largest = compaction
        .largest_orphaned_buffer
        .map(|kind| kind.label())
        .unwrap_or("none");
    log::info!(
        "patinae-render: [gpu-mem] scene_store compacted profile={} reclaimed={:.2} MiB capacity_before={:.2} MiB capacity_after={:.2} MiB orphaned_before={:.2} MiB moved_objects={} largest_orphaned={}",
        profile,
        bytes_to_mib(compaction.reclaimed_bytes),
        bytes_to_mib(compaction.capacity_before_bytes),
        bytes_to_mib(compaction.capacity_after_bytes),
        bytes_to_mib(compaction.orphaned_before_bytes),
        compaction.moved_objects,
        largest
    );
}

fn rep_key_set_changed(
    mut current_keys: impl Iterator<Item = (u32, RepKind)>,
    current_len: usize,
    keep: &HashSet<(u32, RepKind)>,
) -> bool {
    current_len != keep.len() || current_keys.any(|key| !keep.contains(&key))
}

fn hidden_rep_cacheable(kind: RepKind) -> bool {
    matches!(
        kind,
        RepKind::Surface | RepKind::Mesh | RepKind::Cartoon | RepKind::Ribbon
    )
}

fn has_drawable_strokes(input: &RenderStrokeInput<'_>) -> bool {
    !input.segments.is_empty()
}

fn hash_stroke_bounds(strokes: &[RenderStrokeInput<'_>]) -> u64 {
    let mut hasher = DefaultHasher::new();
    strokes.len().hash(&mut hasher);
    for stroke in strokes {
        stroke.object_id.0.hash(&mut hasher);
        stroke.geometry_revision.hash(&mut hasher);
        match stroke.bounds {
            Some((min, max)) => {
                1_u8.hash(&mut hasher);
                for value in min.into_iter().chain(max) {
                    value.to_bits().hash(&mut hasher);
                }
            }
            None => 0_u8.hash(&mut hasher),
        }
    }
    hasher.finish()
}

fn can_retain_hidden_rep_cache(dirty: DirtyFlags) -> bool {
    const RETAINABLE_WHILE_HIDDEN: DirtyFlags = DirtyFlags::COLOR
        .union(DirtyFlags::VISIBILITY)
        .union(DirtyFlags::DRAW_MASK)
        .union(DirtyFlags::SELECTION)
        .union(DirtyFlags::HOVER);
    dirty.is_empty() || dirty.difference(RETAINABLE_WHILE_HIDDEN).is_empty()
}

fn compute_scene_bounds(
    objects: &[RenderObjectInput<'_>],
    maps: &[RenderMapInput<'_>],
    strokes: &[RenderStrokeInput<'_>],
) -> Option<SceneBounds> {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    let mut any = false;
    for obj in objects {
        if obj.draw_reps.0 == 0 {
            continue;
        }
        for atom_idx in 0..obj.molecule.atom_count() {
            let idx = AtomIndex(atom_idx as u32);
            let Some(atom) = obj.molecule.get_atom(idx) else {
                continue;
            };
            if (atom.repr.visible_reps.0 & obj.draw_reps.0) == 0 {
                continue;
            }
            let Some(pos) = obj.coord_set.get_atom_coord(idx) else {
                continue;
            };
            let pad = atom.effective_vdw().max(0.1);
            let mut include = |position: [f32; 3]| {
                let p = transform_point(&obj.transform, position);
                for axis in 0..3 {
                    min[axis] = min[axis].min(p[axis] - pad);
                    max[axis] = max[axis].max(p[axis] + pad);
                }
                any = true;
            };
            if let Some(table) = obj.instances {
                for copy in &table.copies {
                    if table.groups.get(copy.group as usize).is_some_and(|group| {
                        group.indices.is_empty() || group.indices.binary_search(&idx.0).is_ok()
                    }) {
                        include(transform_point(&copy.transform, [pos.x, pos.y, pos.z]));
                    }
                }
            } else {
                include([pos.x, pos.y, pos.z]);
            }
        }
    }
    for map in maps {
        let vd = map.grid.vertex_dims();
        let min_grid = map.grid.origin;
        let max_grid = [
            min_grid[0] + (vd[0] - 1) as f32 * map.grid.spacing[0],
            min_grid[1] + (vd[1] - 1) as f32 * map.grid.spacing[1],
            min_grid[2] + (vd[2] - 1) as f32 * map.grid.spacing[2],
        ];
        for corner in bbox_corners(min_grid, max_grid) {
            let p = transform_point(&map.transform, corner);
            for axis in 0..3 {
                min[axis] = min[axis].min(p[axis]);
                max[axis] = max[axis].max(p[axis]);
            }
            any = true;
        }
    }
    for stroke in strokes {
        let Some((stroke_min, stroke_max)) = stroke.bounds else {
            continue;
        };
        for axis in 0..3 {
            min[axis] = min[axis].min(stroke_min[axis]);
            max[axis] = max[axis].max(stroke_max[axis]);
        }
        any = true;
    }
    if !any {
        return None;
    }
    let center = [
        0.5 * (min[0] + max[0]),
        0.5 * (min[1] + max[1]),
        0.5 * (min[2] + max[2]),
    ];
    let extent = [max[0] - min[0], max[1] - min[1], max[2] - min[2]];
    let radius = (0.5
        * (extent[0] * extent[0] + extent[1] * extent[1] + extent[2] * extent[2]).sqrt())
    .max(1.0);
    Some(SceneBounds { center, radius })
}

fn bbox_corners(min: [f32; 3], max: [f32; 3]) -> [[f32; 3]; 8] {
    [
        [min[0], min[1], min[2]],
        [max[0], min[1], min[2]],
        [min[0], max[1], min[2]],
        [max[0], max[1], min[2]],
        [min[0], min[1], max[2]],
        [max[0], min[1], max[2]],
        [min[0], max[1], max[2]],
        [max[0], max[1], max[2]],
    ]
}

fn transform_point(m: &[[f32; 4]; 4], p: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * p[0] + m[1][0] * p[1] + m[2][0] * p[2] + m[3][0],
        m[0][1] * p[0] + m[1][1] * p[1] + m[2][1] * p[2] + m[3][1],
        m[0][2] * p[0] + m[1][2] * p[1] + m[2][2] * p[2] + m[3][2],
    ]
}

fn sync_now(now_ms: &mut Option<&mut dyn FnMut() -> f64>) -> f64 {
    match now_ms.as_deref_mut() {
        Some(now) => now(),
        None => 0.0,
    }
}

fn sync_elapsed(now_ms: &mut Option<&mut dyn FnMut() -> f64>, start_ms: f64) -> f32 {
    if now_ms.is_none() {
        0.0
    } else {
        (sync_now(now_ms) - start_ms).max(0.0) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn performance_does_not_retain_a_cache_rejected_by_device_limits() {
        let key = (1, RepKind::Surface);
        let mut plans = HashMap::new();
        assert!(hidden_cache_allowed_by_budget(key, &plans, false));
        assert!(!hidden_cache_allowed_by_budget(key, &plans, true));
        plans.insert(
            key,
            RepBudgetPlan {
                decision: RepBuildDecision::Skip {
                    reason: crate::memory::RepSkipReason::DeviceLimitExceeded,
                },
                quality: RepQualityLevel::Full,
            },
        );
        assert!(!hidden_cache_allowed_by_budget(key, &plans, false));
        assert!(!hidden_cache_allowed_by_budget(key, &plans, true));
    }

    #[test]
    fn rep_key_set_changed_detects_same_length_key_replacement() {
        let keep = HashSet::from([(2, RepKind::Sphere)]);

        assert!(rep_key_set_changed(
            [(1, RepKind::Sphere)].into_iter(),
            1,
            &keep
        ));
    }

    #[test]
    fn rep_key_set_changed_accepts_matching_keys() {
        let keep = HashSet::from([(1, RepKind::Sphere), (1, RepKind::Stick)]);

        assert!(!rep_key_set_changed(
            [(1, RepKind::Sphere), (1, RepKind::Stick)].into_iter(),
            2,
            &keep
        ));
    }

    #[test]
    fn hidden_cache_only_keeps_shader_gated_heavy_reps() {
        assert!(hidden_rep_cacheable(RepKind::Surface));
        assert!(hidden_rep_cacheable(RepKind::Mesh));
        assert!(hidden_rep_cacheable(RepKind::Cartoon));
        assert!(hidden_rep_cacheable(RepKind::Ribbon));
        assert!(!hidden_rep_cacheable(RepKind::Sphere));
        assert!(!hidden_rep_cacheable(RepKind::Stick));
    }

    #[test]
    fn hidden_cache_retention_is_lut_only() {
        assert!(can_retain_hidden_rep_cache(DirtyFlags::empty()));
        assert!(can_retain_hidden_rep_cache(DirtyFlags::VISIBILITY));
        assert!(can_retain_hidden_rep_cache(DirtyFlags::DRAW_MASK));
        assert!(can_retain_hidden_rep_cache(
            DirtyFlags::COLOR | DirtyFlags::SELECTION | DirtyFlags::DRAW_MASK
        ));
        assert!(!can_retain_hidden_rep_cache(DirtyFlags::TRANSPARENCY));
        assert!(!can_retain_hidden_rep_cache(DirtyFlags::REPS));
        assert!(!can_retain_hidden_rep_cache(DirtyFlags::COORDS));
        assert!(!can_retain_hidden_rep_cache(DirtyFlags::LOD));
        assert!(!can_retain_hidden_rep_cache(DirtyFlags::TOPOLOGY));
    }

    #[test]
    fn budget_request_cache_reuses_clean_and_lut_only_dirty() {
        let cartoon = catalog::entry(RepKind::Cartoon).expect("cartoon catalog entry");

        assert!(should_reuse_budget_request(cartoon, DirtyFlags::empty()));
        assert!(should_reuse_budget_request(cartoon, DirtyFlags::COLOR));
        assert!(should_reuse_budget_request(cartoon, DirtyFlags::SELECTION));
        assert!(should_reuse_budget_request(cartoon, DirtyFlags::HOVER));
        assert!(should_reuse_budget_request(
            cartoon,
            DirtyFlags::TRANSPARENCY
        ));
    }

    #[test]
    fn budget_request_cache_refreshes_geometry_bounds_on_coords_dirty() {
        let cartoon = catalog::entry(RepKind::Cartoon).expect("cartoon catalog entry");
        let surface = catalog::entry(RepKind::Surface).expect("surface catalog entry");

        assert!(!should_reuse_budget_request(cartoon, DirtyFlags::COORDS));
        assert!(!should_reuse_budget_request(surface, DirtyFlags::COORDS));
    }

    #[test]
    fn budget_request_cache_reuses_count_reps_on_coords_dirty() {
        let sphere = catalog::entry(RepKind::Sphere).expect("sphere catalog entry");
        let stick = catalog::entry(RepKind::Stick).expect("stick catalog entry");
        let ellipsoid = catalog::entry(RepKind::Ellipsoid).expect("ellipsoid catalog entry");

        assert!(should_reuse_budget_request(sphere, DirtyFlags::COORDS));
        assert!(should_reuse_budget_request(stick, DirtyFlags::COORDS));
        assert!(should_reuse_budget_request(ellipsoid, DirtyFlags::COORDS));
    }

    #[test]
    fn budget_request_cache_recomputes_relevant_shape_dirty() {
        let cartoon = catalog::entry(RepKind::Cartoon).expect("cartoon catalog entry");
        let sphere = catalog::entry(RepKind::Sphere).expect("sphere catalog entry");

        for dirty in [
            DirtyFlags::TOPOLOGY,
            DirtyFlags::REPS,
            DirtyFlags::VISIBILITY,
            DirtyFlags::LOD,
        ] {
            assert!(!should_reuse_budget_request(cartoon, dirty));
            assert!(!should_reuse_budget_request(sphere, dirty));
        }
    }

    #[test]
    fn scene_bounds_include_stroke_only_payloads() {
        let input = RenderStrokeInput {
            object_id: crate::ObjectId(1),
            segments: &[],
            bounds: Some(([-2.0, -1.0, 0.0], [4.0, 3.0, 2.0])),
            geometry_revision: 1,
            material_revision: 1,
        };

        assert!(!has_drawable_strokes(&input));
        let bounds = compute_scene_bounds(&[], &[], &[input]).unwrap();
        assert_eq!(bounds.center, [1.0, 1.0, 1.0]);
        assert!((bounds.radius - 3.741_657_5).abs() < 1.0e-6);
    }

    #[test]
    fn label_only_bounds_have_an_independent_scene_fingerprint() {
        let first = RenderStrokeInput {
            object_id: crate::ObjectId(1),
            segments: &[],
            bounds: Some(([1.0, 2.0, 3.0], [1.0, 2.0, 3.0])),
            geometry_revision: 7,
            material_revision: 9,
        };
        let moved = RenderStrokeInput {
            object_id: crate::ObjectId(1),
            segments: &[],
            bounds: Some(([4.0, 5.0, 6.0], [4.0, 5.0, 6.0])),
            geometry_revision: 8,
            material_revision: 9,
        };

        assert_ne!(hash_stroke_bounds(&[first]), hash_stroke_bounds(&[moved]));
    }
}

#[cfg(test)]
use std::sync::Arc;

#[cfg(test)]
use lin_alg::f32::Vec3;

#[cfg(test)]
use patinae_mol::{
    Atom, AtomFlags, AtomResidue, BondOrder, Element, MoleculeBuilder, ObjectMolecule, RepMask,
};

#[cfg(test)]
use patinae_mol::instancing::{materialize_molecule, InstanceGroup, InstanceTable, ObjectInstance};

#[cfg(test)]
use crate::{
    ObjectId, PickingMode, RenderAtomColors, RenderConfig, RenderMemoryPolicy, RenderState,
    SceneLod, IDENTITY_TRANSFORM,
};

#[cfg(test)]
use patinae_settings::{ResolvedSettings, Settings};

#[cfg(test)]
use crate::capture::capture_rgba;

#[cfg(test)]
pub(super) fn instance_test_molecule(rep: RepMask) -> ObjectMolecule {
    let mut builder = MoleculeBuilder::new("copy-parity");
    for chain in ["A", "B"] {
        for residue in 0..4 {
            let residue_data =
                Arc::new(AtomResidue::from_parts(chain, "ALA", residue + 1, ' ', ""));
            for (name, delta, element) in [
                ("CA", [0.0, 0.0, 0.0], Element::Carbon),
                ("C", [0.7, 0.4, 0.0], Element::Carbon),
                ("O", [0.0, 0.6, 0.8], Element::Oxygen),
            ] {
                let mut atom = Atom::new(name, element);
                atom.residue = Arc::clone(&residue_data);
                atom.state.flags = AtomFlags::PROTEIN;
                atom.repr.visible_reps = rep;
                atom.anisou = Some([0.4, 0.8, 1.2, 0.0, 0.0, 0.0]);
                // The full source is far outside every tested camera frustum.
                let position = Vec3::new(
                    1000.0 + residue as f32 * 0.4 + delta[0],
                    (residue as f32 - 1.5) * 2.0 + delta[1] + if chain == "B" { 10.0 } else { 0.0 },
                    delta[2],
                );
                builder = builder.add_atom(atom, position);
            }
        }
    }
    let mut molecule = builder.build();
    for start in (0..24).step_by(3) {
        molecule
            .add_bond(AtomIndex(start), AtomIndex(start + 1), BondOrder::Single)
            .unwrap();
        molecule
            .add_bond(
                AtomIndex(start + 1),
                AtomIndex(start + 2),
                BondOrder::Single,
            )
            .unwrap();
    }
    molecule
}

#[cfg(test)]
pub(super) fn instance_test_object<'a>(
    molecule: &'a ObjectMolecule,
    colors: &'a [[f32; 4]],
    rep: RepMask,
    id: u32,
    instances: Option<&'a InstanceTable>,
) -> RenderObjectInput<'a> {
    RenderObjectInput {
        object_id: ObjectId(id),
        instances,
        molecule,
        coord_set: molecule.get_coord_set(0).unwrap(),
        transform: IDENTITY_TRANSFORM,
        visible_reps: rep,
        draw_reps: rep,
        object_settings: None,
        colors: RenderAtomColors::Separate {
            base: colors,
            reps: &[],
        },
        atom_markers: &[],
        copy_markers: None,
        marker_updates: &[],
        has_markers: false,
        lod: SceneLod::Auto,
        dirty: DirtyFlags::ALL,
    }
}

#[test]
#[ignore = "requires a real GPU; validates resource failure, atomic scene upload, and recovery"]
fn gpu_scene_resource_limit_stops_upload_and_recovers_after_scene_shrinks() {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let mut limits = crate::required_device_limits(&adapter.limits())
        .expect("GPU must support renderer compute requirements");
    limits.max_buffer_size = 1 << 20;
    limits.max_storage_buffer_binding_size = 64 << 10;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_limits: limits,
        ..Default::default()
    }))
    .unwrap();
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut renderer = RenderState::with_config(
        Arc::new(device),
        Arc::new(queue),
        wgpu::TextureFormat::Rgba8Unorm,
        (16, 16),
        RenderConfig {
            memory: RenderMemoryPolicy::performance(),
            ..Default::default()
        },
    );
    let mut builder = MoleculeBuilder::new("too large for test limits");
    for _ in 0..5000 {
        builder = builder.add_atom(Atom::new("C", Element::Carbon), Vec3::new(0.0, 0.0, 0.0));
    }
    let molecule = builder.build();
    let colors = vec![[0.4, 0.4, 0.4, 1.0]; molecule.atom_count()];
    let settings = ResolvedSettings::resolve(&Settings::default(), None);
    let objects_for_large = [instance_test_object(
        &molecule,
        &colors,
        RepMask::SPHERES,
        1,
        None,
    )];
    let input = RenderInput {
        objects: &objects_for_large,
        maps: &[],
        strokes: &[],
        settings: &settings,
        lod: SceneLod::Auto,
    };
    renderer.take_memory_warnings();
    assert!(renderer.sync(&input).is_err());
    assert_eq!(renderer.scene.scene_store.memory_stats().capacity_bytes, 0);
    assert_eq!(renderer.take_memory_warnings().len(), 1);
    assert!(renderer.sync(&input).is_err());
    assert!(renderer.take_memory_warnings().is_empty());
    assert!(renderer.pick(0, 0).is_none());
    let uniforms = renderer.uniforms;
    assert!(renderer
        .render_artifact_snapshot(&input, &uniforms)
        .is_err());
    assert!(capture_rgba(&mut renderer, 16, 16, &uniforms, &input).is_err());
    // No dirty flags are required to recover after shrinking the failed object
    // under the same id, or after replacing it with a different object.
    let small = MoleculeBuilder::new("small")
        .add_atom(Atom::new("C", Element::Carbon), Vec3::new(0.0, 0.0, 0.0))
        .build();
    let mut small_object = instance_test_object(&small, &colors[..1], RepMask::SPHERES, 1, None);
    small_object.dirty = DirtyFlags::empty();
    let objects = [small_object];
    let input = RenderInput {
        objects: &objects,
        ..input
    };
    assert!(renderer.sync(&input).is_ok());
    assert!(renderer.memory.sync_error.is_none());
    assert_eq!(renderer.scene.draw_order.len(), 1);
    assert!(capture_rgba(&mut renderer, 16, 16, &uniforms, &input).is_ok());
    assert!(renderer
        .sync(&RenderInput {
            objects: &objects_for_large,
            ..input
        })
        .is_err());
    let mut replacement = instance_test_object(&small, &colors[..1], RepMask::SPHERES, 2, None);
    replacement.dirty = DirtyFlags::empty();
    let objects = [replacement];
    let input = RenderInput {
        objects: &objects,
        ..input
    };
    assert!(renderer.sync(&input).is_ok());
    assert_eq!(renderer.scene.draw_order.len(), 1);
    assert!(capture_rgba(&mut renderer, 16, 16, &uniforms, &input).is_ok());
    assert!(pollster::block_on(scope.pop()).is_none());
}

#[test]
#[ignore = "requires a real GPU; verifies cached representation and map transparency transitions"]
fn gpu_representation_transparency_updates_cached_draw_phase() {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let memory = RenderMemoryPolicy::performance();
    let (device, queue) = pollster::block_on(
        adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: crate::required_device_limits(&adapter.limits())
                .expect("GPU must support renderer compute requirements"),
            ..Default::default()
        }),
    )
    .unwrap();
    let mut renderer = RenderState::with_config(
        Arc::new(device),
        Arc::new(queue),
        wgpu::TextureFormat::Rgba8Unorm,
        (128, 128),
        RenderConfig {
            memory,
            ..Default::default()
        },
    );
    for (setting_name, rep) in [
        ("sphere_transparency", RepMask::SPHERES),
        ("stick_transparency", RepMask::STICKS),
        ("ellipsoid_transparency", RepMask::ELLIPSOIDS),
        ("cartoon_transparency", RepMask::CARTOON),
        ("ribbon_transparency", RepMask::RIBBON),
        ("surface_transparency", RepMask::SURFACE),
        ("mesh_transparency", RepMask::MESH),
    ] {
        let molecule = instance_test_molecule(rep);
        let colors = vec![[0.4, 0.4, 0.4, 1.0]; molecule.atom_count()];
        let descriptor = patinae_settings::registry::lookup_by_name(setting_name).unwrap();
        let dirty = descriptor
            .side_effects
            .iter()
            .fold(DirtyFlags::empty(), |dirty, effect| {
                dirty
                    | match effect {
                        patinae_settings::SideEffectCategory::SurfaceTransparency => {
                            DirtyFlags::TRANSPARENCY
                        }
                        patinae_settings::SideEffectCategory::ColorRebuild => DirtyFlags::COLOR,
                        _ => panic!("unexpected {setting_name} side effect: {effect:?}"),
                    }
            });
        for object_override in [false, true] {
            for (index, transparency) in [0.0, 0.5, 0.8, 0.0].into_iter().enumerate() {
                let mut settings = Settings::default();
                descriptor
                    .set(
                        &mut settings,
                        patinae_settings::SettingValue::Float(transparency),
                    )
                    .unwrap();
                let resolved = ResolvedSettings::resolve(&settings, None);
                let defaults = ResolvedSettings::resolve(&Settings::default(), None);
                let mut input_object = instance_test_object(&molecule, &colors, rep, 1, None);
                input_object.dirty = if index == 0 { DirtyFlags::ALL } else { dirty };
                if object_override {
                    input_object.object_settings = Some(resolved.clone());
                }
                renderer
                    .sync(&RenderInput {
                        objects: &[input_object],
                        maps: &[],
                        strokes: &[],
                        settings: if object_override {
                            &defaults
                        } else {
                            &resolved
                        },
                        lod: SceneLod::Auto,
                    })
                    .unwrap();
                assert_eq!(
                    renderer.wboit_plan(&renderer.targets).count,
                    u32::from(transparency > 0.0),
                    "{setting_name}={transparency}, object_override={object_override}",
                );
                assert_eq!(
                    renderer.count_fast_overlay_reps(),
                    0,
                    "{setting_name}={transparency}, object_override={object_override}",
                );
            }
        }
    }
    let grid = patinae_algos::surface::Grid3D::from_dims(
        [0.0; 3],
        [1.0; 3],
        [1; 3],
        vec![-1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0],
    );
    let settings = ResolvedSettings::resolve(&Settings::default(), None);
    for mode in [
        crate::RenderMapMode::Isosurface,
        crate::RenderMapMode::Isomesh,
        crate::RenderMapMode::Isosurface,
    ] {
        for alpha in [1.0, 0.5, 0.2, 1.0] {
            let map = crate::RenderMapInput {
                object_id: ObjectId(2),
                grid: &grid,
                mode,
                level: 0.0,
                color: [0.4, 0.4, 0.4, alpha],
                transform: IDENTITY_TRANSFORM,
                geometry_revision: 1,
                material_revision: 1,
                dirty: false,
            };
            // Material comparison must notice alpha even with unchanged geometry/revisions.
            renderer
                .sync(&RenderInput {
                    objects: &[],
                    maps: &[map],
                    strokes: &[],
                    settings: &settings,
                    lod: SceneLod::Auto,
                })
                .unwrap();
            assert_eq!(
                renderer.wboit_plan(&renderer.targets).count,
                u32::from(alpha < 1.0),
                "{mode:?}: alpha={alpha}"
            );
        }
    }
}

#[test]
#[ignore = "requires a real GPU; verifies copy-specific recent marker pixels"]
fn gpu_recent_atom_markers_render_only_on_picked_copies() {
    use crate::{FrameUniforms, RecentAtomMarker};

    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(
        adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: crate::required_device_limits(&adapter.limits())
                .expect("GPU must support renderer compute requirements"),
            ..Default::default()
        }),
    )
    .unwrap();
    let device = Arc::new(device);
    let queue = Arc::new(queue);
    let molecule = MoleculeBuilder::new("markers")
        .add_atom(Atom::new("CA", Element::Carbon), Vec3::new(0.0, 0.0, 0.0))
        .build();
    let table = InstanceTable {
        groups: vec![InstanceGroup { indices: vec![] }],
        copies: [-4.0, 4.0]
            .into_iter()
            .map(|x| {
                let mut transform = IDENTITY_TRANSFORM;
                transform[3][0] = x;
                ObjectInstance {
                    group: 0,
                    transform,
                }
            })
            .collect(),
    };
    let colors = [[0.4, 0.4, 0.4, 1.0]];
    let settings = ResolvedSettings::resolve(&Settings::default(), None);
    let marker = |copy| RecentAtomMarker {
        atom_index: 0,
        instance: Some(copy),
    };
    for memory in [
        RenderMemoryPolicy::performance(),
        RenderMemoryPolicy::lite(),
    ] {
        let mut renderer = RenderState::with_config(
            Arc::clone(&device),
            Arc::clone(&queue),
            wgpu::TextureFormat::Rgba8Unorm,
            (256, 256),
            RenderConfig {
                memory,
                ..Default::default()
            },
        );
        let frame = renderer
            .uniforms
            .with_test_camera(100.0, 10.0, false, (0.0, 1000.0));
        for (selection, x_shift) in [(false, 0.0), (false, 1.0), (true, 0.0), (true, 1.0)] {
            let mut molecule = molecule.clone();
            if selection && !matches!(memory.profile, crate::RenderMemoryProfile::Lite) {
                molecule
                    .get_atom_mut(AtomIndex(0))
                    .unwrap()
                    .repr
                    .visible_reps = RepMask::SPHERES;
            }

            let mut capture = |frame: &FrameUniforms, recent: &[RecentAtomMarker], dirty| {
                let ranges: Vec<_> = recent
                    .iter()
                    .map(|marker| crate::CopyAtomRange {
                        copy: marker.instance.unwrap(),
                        start: 0,
                        end: 1,
                    })
                    .collect();
                let mut input_object =
                    instance_test_object(&molecule, &colors, RepMask::SPHERES, 1, Some(&table));
                input_object.transform[3][0] = x_shift;
                if selection {
                    input_object.has_markers = !recent.is_empty();
                    input_object.atom_markers = if recent.is_empty() {
                        &[0]
                    } else {
                        &[crate::scene_store::marker::MARKER_SELECTED]
                    };
                    input_object.copy_markers = Some(crate::CopyMarkers {
                        selection: if recent.len() == 1 {
                            crate::CopySelection {
                                atoms: &[0],
                                copies: &ranges,
                                partial_mask: &[1],
                            }
                        } else {
                            Default::default()
                        },
                        ..Default::default()
                    });
                    input_object.dirty = dirty | DirtyFlags::SELECTION;
                } else {
                    input_object.atom_markers = &[crate::scene_store::marker::MARKER_RECENT];
                    input_object.copy_markers = Some(crate::CopyMarkers {
                        recent,
                        ..Default::default()
                    });
                    input_object.dirty = dirty;
                }
                let objects = [input_object];
                capture_rgba(
                    &mut renderer,
                    256,
                    256,
                    frame,
                    &RenderInput {
                        objects: &objects,
                        maps: &[],
                        strokes: &[],
                        settings: &settings,
                        lod: SceneLod::Auto,
                    },
                )
                .unwrap()
            };
            let baseline = capture(&frame, &[], DirtyFlags::ALL);
            for (recent, expected) in [
                (vec![marker(0)], [true, false]),
                (vec![marker(1)], [false, true]),
                (vec![marker(0), marker(1)], [true, true]),
                (vec![marker(1)], [false, true]),
                (vec![], [false, false]),
            ] {
                // Switch copies while the source marker stays set.
                let pixels = capture(&frame, &recent, DirtyFlags::empty());
                let mut changed = [0usize; 2];
                for (index, (actual, base)) in pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(baseline.as_chunks::<4>().0)
                    .enumerate()
                {
                    if actual != base {
                        changed[usize::from(index % 256 >= 128)] += 1;
                    }
                }
                for side in 0..2 {
                    if expected[side] {
                        assert!(
                            changed[side] > 20,
                            "missing marker: {memory:?}/{x_shift}/{selection}/{recent:?}: {changed:?}"
                        );
                    } else {
                        assert_eq!(
                            changed[side], 0,
                            "marker leaked to another copy: {memory:?}/{x_shift}/{selection}/{recent:?}"
                        );
                    }
                }
            }
            if !selection && x_shift == 0.0 {
                let both = [marker(0), marker(1)];
                let near = capture(&frame, &both, DirtyFlags::empty());
                let distant = frame.with_test_camera(4096.0, 10.0, false, (0.01, 8192.0));
                let far = capture(&distant, &both, DirtyFlags::empty());
                let divergent = near
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(far.as_chunks::<4>().0)
                    .filter(|(a, b)| a.iter().zip(*b).any(|(x, y)| x.abs_diff(*y) > 3))
                    .count();
                assert!(
                    divergent <= 8,
                    "{divergent} marker pixels changed with camera distance"
                );

                // The near plane cuts off the entry point, but the shell's exit remains visible.
                let clipped = frame.with_test_camera(100.0, 10.0, false, (99.5, 200.0));
                let bare = capture(&clipped, &[], DirtyFlags::empty());
                let shell = capture(&clipped, &both, DirtyFlags::empty());
                let center = 4 * (128 * 256 + 77);
                assert_ne!(bare[center..center + 3], shell[center..center + 3]);
            }
        }
    }
}

#[cfg(test)]
pub(super) fn instance_test_device() -> (Arc<wgpu::Device>, Arc<wgpu::Queue>) {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .expect("GPU required");
    eprintln!("Instance parity adapter: {:?}", adapter.get_info());
    let (device, queue) = pollster::block_on(
        adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: crate::required_device_limits(&adapter.limits())
                .expect("GPU must support renderer compute requirements"),
            ..Default::default()
        }),
    )
    .unwrap();
    (Arc::new(device), Arc::new(queue))
}

#[cfg(test)]
fn drawn_mesh_parts(
    state: &RenderState,
) -> impl Iterator<Item = (&wgpu::Buffer, &wgpu::Buffer, &wgpu::Buffer, u32)> {
    use crate::representations::mesh::MeshDraw;

    state
        .scene
        .draw_order
        .iter()
        .filter(|key| key.1 == RepKind::Mesh)
        .flat_map(|key| state.scene.reps[key].rep.mesh_parts())
        .map(|part| {
            let MeshDraw::Indirect { buffer, range } = part.draw else {
                panic!("mesh edges must use indirect draws");
            };
            (part.vertices, part.indices, buffer, range.index_count)
        })
}

#[cfg(test)]
fn capture_mesh_in_edge_order(state: &mut RenderState) -> Vec<u8> {
    use super::geometry_export_flow::{read_buffer_range, read_indirect_count};
    use crate::representations::mesh::StdVertex;

    let (device, queue) = (&state.ctx.device, &state.ctx.queue);
    for (vertices, indices, indirect, capacity) in drawn_mesh_parts(state) {
        let n = read_indirect_count(device, queue, indirect, capacity).unwrap();
        assert_eq!(n % 2, 0, "LineList requires complete edges");
        if n == 0 {
            continue;
        }
        let mut edges = read_buffer_range::<[u32; 2]>(
            device,
            queue,
            indices,
            0,
            n as usize / 2,
            "mesh parity edges",
        )
        .unwrap();
        let data = read_buffer_range::<StdVertex>(
            device,
            queue,
            vertices,
            0,
            n as usize / 2,
            "mesh parity vertices",
        )
        .unwrap();
        // Sort directed edges by endpoint attributes independently of GPU emission order.
        edges.sort_unstable_by_key(|edge| {
            edge.map(|i| bytemuck::cast::<_, [u8; 24]>(data[i as usize]))
        });
        queue.write_buffer(indices, 0, bytemuck::cast_slice(&edges));
    }
    crate::capture::capture_synced_rgba(state).unwrap()
}

#[test]
#[ignore = "requires a real GPU; validates depth between opaque wireframe edges"]
fn gpu_nearest_opaque_mesh_edge_wins_in_both_orders() {
    use crate::representations::mesh::StdVertex;
    let (device, queue) = instance_test_device();
    let mut state = RenderState::new(device, queue, wgpu::TextureFormat::Rgba8Unorm, (64, 64));
    let molecule = instance_test_molecule(RepMask::MESH);
    let mut colors = vec![[1.0, 0.0, 0.0, 1.0]; molecule.atom_count()];
    colors[1] = [0.0, 1.0, 0.0, 1.0];
    let mut object = instance_test_object(&molecule, &colors, RepMask::MESH, 1, None);
    object.transform[3][0] = -1000.0;
    let settings = ResolvedSettings::resolve(&Settings::default(), None);
    let input = RenderInput {
        objects: &[object],
        maps: &[],
        strokes: &[],
        settings: &settings,
        lod: SceneLod::Auto,
    };
    let frame = state
        .uniforms
        .with_test_camera(10.0, 4.0, false, (0.0, 20.0))
        .with_flat_lighting();
    capture_rgba(&mut state, 64, 64, &frame, &input).unwrap();
    let (vertices, indices, draw_args) = {
        let mut parts = drawn_mesh_parts(&state);
        let (vertices, indices, indirect, _) = parts.next().unwrap();
        assert!(parts.next().is_none());
        (vertices.clone(), indices.clone(), indirect.clone())
    };
    let edge = |z, owner| {
        [-2.0, 2.0].map(|x| StdVertex {
            position: [1000.0 + x, 0.0, z],
            normal_oct: 0,
            group_id: owner,
            flags: owner,
        })
    };
    let front = edge(1.0, 0);
    let back = edge(-1.0, 1);
    let mut draw = |edges: &[[StdVertex; 2]]| {
        state
            .ctx
            .queue
            .write_buffer(&vertices, 0, bytemuck::cast_slice(edges));
        state
            .ctx
            .queue
            .write_buffer(&indices, 0, bytemuck::cast_slice(&[0_u32, 1, 2, 3]));
        let args = [edges.len() as u32 * 2, 1, 0, 0, 0];
        state
            .ctx
            .queue
            .write_buffer(&draw_args, 0, bytemuck::cast_slice(&args));
        crate::capture::capture_synced_rgba(&mut state).unwrap()
    };
    let front_only = draw(&[front]);
    let back_only = draw(&[back]);
    assert!(
        front_only
            .as_chunks::<4>()
            .0
            .iter()
            .zip(back_only.as_chunks::<4>().0)
            .any(|(a, b)| { a != b && a != &front_only[..4] && b != &back_only[..4] }),
        "expected overlapping edges with distinct colors"
    );
    for order in [[front, back], [back, front]] {
        assert!(
            draw(&order) == front_only,
            "the nearer opaque edge must win in both orders"
        );
    }
}

#[test]
#[ignore = "requires a real GPU; explicit compact/materialized parity acceptance"]
fn gpu_compact_copies_match_materialized_all_representations() {
    let (device, queue) = instance_test_device();
    let memory = RenderMemoryPolicy::performance();
    let make_state = || {
        RenderState::with_config(
            Arc::clone(&device),
            Arc::clone(&queue),
            wgpu::TextureFormat::Rgba8Unorm,
            (256, 256),
            RenderConfig {
                picking: PickingMode::ScissorRegion,
                memory,
                ..Default::default()
            },
        )
    };
    let mut compact = make_state();
    let mut explicit = make_state();
    let mut settings = ResolvedSettings::resolve(&Settings::default(), None);
    settings.surface.individual_chains = true;
    // Uniform colors isolate geometry and lighting from ownership seams.
    let colors = vec![[0.3, 0.7, 0.9, 1.0]; 24];
    for rep in [
        RepMask::SPHERES,
        RepMask::STICKS,
        RepMask::LINES,
        RepMask::DOTS,
        RepMask::ELLIPSOIDS,
        RepMask::CARTOON,
        RepMask::RIBBON,
        RepMask::SURFACE,
        RepMask::MESH,
    ] {
        let source = instance_test_molecule(rep);
        for count in [1usize, 10, 100] {
            let side = (count as f32).sqrt().ceil() as usize;
            let table = InstanceTable {
                groups: vec![InstanceGroup {
                    indices: (0..12).collect(),
                }],
                copies: (0..count)
                    .map(|copy| {
                        // Exact quarter turn tests both positions and ellipsoid axes.
                        let mut transform = [
                            [0.0, 1.0, 0.0, 0.0],
                            [-1.0, 0.0, 0.0, 0.0],
                            [0.0, 0.0, 1.0, 0.0],
                            [0.0, -1000.0, 0.0, 1.0],
                        ];
                        transform[3][0] += (copy % side) as f32 * 12.0 - (side - 1) as f32 * 6.0;
                        transform[3][1] += (copy / side) as f32 * 12.0 - (side - 1) as f32 * 6.0;
                        ObjectInstance {
                            group: 0,
                            transform,
                        }
                    })
                    .collect(),
            };
            let materialized: Vec<_> = table
                .copies
                .iter()
                .map(|copy| {
                    materialize_molecule(
                        &source,
                        0,
                        &InstanceTable {
                            groups: table.groups.clone(),
                            copies: vec![copy.clone()],
                        },
                    )
                    .unwrap()
                })
                .collect();
            let compact_objects = [instance_test_object(&source, &colors, rep, 1, Some(&table))];
            let explicit_objects: Vec<_> = materialized
                .iter()
                .enumerate()
                .map(|(index, molecule)| {
                    instance_test_object(molecule, &colors[..12], rep, index as u32 + 1, None)
                })
                .collect();
            let input = |objects| RenderInput {
                objects,
                maps: &[],
                strokes: &[],
                settings: &settings,
                lod: SceneLod::Auto,
            };
            let half = side as f32 * 6.0 + 5.0;
            let frame = compact
                .uniforms
                .with_test_camera(100.0, half, false, (0.0, 1000.0));
            let compact_pixels =
                capture_rgba(&mut compact, 256, 256, &frame, &input(&compact_objects)).unwrap();
            let explicit_pixels =
                capture_rgba(&mut explicit, 256, 256, &frame, &input(&explicit_objects)).unwrap();
            assert!(
                compact_pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|pixel| pixel != &compact_pixels[..4]),
                "empty compact {rep:?}/{count}"
            );
            let error: u64 = compact_pixels
                .iter()
                .zip(&explicit_pixels)
                .map(|(a, b)| u64::from(a.abs_diff(*b)))
                .sum();
            let mean_error = error as f64 / compact_pixels.len() as f64;
            eprintln!("compact parity {rep:?}, copies={count}, mean channel error={mean_error:.5}");
            let source_buffers = |state: &RenderState| {
                [
                    state.scene.scene_store.atoms.buffer().unwrap().size(),
                    state.scene.scene_store.coords.buffer().unwrap().size(),
                    state.scene.scene_store.color_lut.buffer().unwrap().size(),
                    state.scene.scene_store.bonds.buffer().unwrap().size(),
                ]
            };
            let compact_stats = compact.scene.scene_store.memory_stats();
            let explicit_stats = explicit.scene.scene_store.memory_stats();
            let compact_rep_bytes: u64 = compact
                .scene
                .reps
                .values()
                .map(|entry| entry.rep.memory_usage().capacity_bytes)
                .sum();
            eprintln!("GPU bytes {rep:?}/{count}: compact atom/coord/color/bond={:?}, explicit={:?}; store live/allocated/capacity compact={}/{}/{}, explicit={}/{}/{}; compact rep capacity={compact_rep_bytes}",
    source_buffers(&compact), source_buffers(&explicit), compact_stats.live_bytes, compact_stats.allocated_bytes, compact_stats.capacity_bytes,
    explicit_stats.live_bytes, explicit_stats.allocated_bytes, explicit_stats.capacity_bytes);

            if rep == RepMask::MESH {
                for (name, pixels) in [
                    ("compact", &compact_pixels),
                    ("materialized", &explicit_pixels),
                ] {
                    image::RgbaImage::from_raw(256, 256, pixels.clone())
                        .unwrap()
                        .save(format!(
                            "/tmp/patinae-instance-{}-{count}-{name}.png",
                            rep.0
                        ))
                        .unwrap();
                }
            }
            let compact_bounds = pixel_bounds(&compact_pixels);
            let materialized_bounds = pixel_bounds(&explicit_pixels);
            eprintln!("pixel bounds {rep:?}/{count}: compact={compact_bounds:?}, materialized={materialized_bounds:?}");
            for (compact_axis, explicit_axis) in compact_bounds.into_iter().zip(materialized_bounds)
            {
                assert!(
                    compact_axis.abs_diff(explicit_axis) <= 2,
                    "materialization changes projected extent: {rep:?}/{count}"
                );
            }
            if rep != RepMask::MESH {
                assert!(
                    mean_error < 1.0,
                    "compact/materialized image mismatch: {rep:?}/{count}: {mean_error}"
                );
            }
            // A materialized surface is tessellated again on a world-aligned
            // voxel grid. Wireframe triangle diagonals therefore need not be
            // invariant under rotation. Isolate renderer transform correctness
            // with explicit objects retaining exactly the source geometry.
            let subset_source = materialize_molecule(
                &source,
                0,
                &InstanceTable {
                    groups: table.groups.clone(),
                    copies: vec![ObjectInstance {
                        group: 0,
                        transform: IDENTITY_TRANSFORM,
                    }],
                },
            )
            .unwrap();
            let controls: Vec<_> = table
                .copies
                .iter()
                .enumerate()
                .map(|(index, copy)| {
                    let mut result = instance_test_object(
                        &subset_source,
                        &colors[..12],
                        rep,
                        index as u32 + 1,
                        None,
                    );
                    result.transform = copy.transform;
                    result
                })
                .collect();
            let control_pixels =
                capture_rgba(&mut explicit, 256, 256, &frame, &input(&controls)).unwrap();
            let (compact_pixels, control_pixels) = if rep == RepMask::MESH {
                image::RgbaImage::from_raw(256, 256, control_pixels.clone())
                    .unwrap()
                    .save(format!("/tmp/patinae-instance-256-{count}-control.png"))
                    .unwrap();
                let background = &compact_pixels[..4];
                assert!(
                    compact_pixels
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(control_pixels.as_chunks::<4>().0)
                        .all(|(a, b)| (a == background) == (b == background)),
                    "independently built meshes differ in coverage: {count} copies"
                );
                // MC appends voxels in arbitrary order. Give equal-depth fragments the
                // same draw order in both paths before comparing transform and lighting.
                (
                    capture_mesh_in_edge_order(&mut compact),
                    capture_mesh_in_edge_order(&mut explicit),
                )
            } else {
                (compact_pixels, control_pixels)
            };
            assert!(
                compact_pixels == control_pixels,
                "same-geometry explicit transform differs: {rep:?}/{count}"
            );

            assert_eq!(
                compact.scene.scene_store.atoms.cpu().len(),
                source.atom_count()
            );
            assert_eq!(
                compact.scene.scene_store.coords.cpu().len(),
                source.atom_count()
            );
            assert_eq!(
                compact.scene.scene_store.color_lut.cpu().len(),
                source.atom_count()
            );
            if rep == RepMask::SPHERES {
                let mut hits = 0;
                for y in (8..248).step_by(8) {
                    for x in (8..248).step_by(8) {
                        if let Some(hit) = compact.pick(x, y) {
                            let other = explicit
                                .pick(x, y)
                                .expect("materialized copy at same pixel");
                            assert_eq!(hit.object_id, ObjectId(1));
                            assert_eq!(hit.instance, Some(other.object_id.0 - 1));
                            assert_eq!(hit.atom_id, other.atom_id);
                            hits += 1;
                        }
                    }
                }
                assert!(hits > 0, "visible offscreen-source copy must be pickable");
            }
        }
    }
}

#[cfg(test)]
fn pixel_bounds(pixels: &[u8]) -> [u32; 4] {
    let mut bounds = [256, 256, 0, 0];
    for (index, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
        if pixel == &pixels[..4] {
            continue;
        }
        let x = index as u32 % 256;
        let y = index as u32 / 256;
        bounds[0] = bounds[0].min(x);
        bounds[1] = bounds[1].min(y);
        bounds[2] = bounds[2].max(x);
        bounds[3] = bounds[3].max(y);
    }
    bounds
}

#[test]
#[ignore = "requires a real GPU; exercises scene buffer reuse under a memory budget"]
fn gpu_replaced_scene_releases_excess_capacity_for_visible_representations() {
    const BUDGET: u64 = 8 << 20;
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_limits: crate::required_device_limits(&adapter.limits()).unwrap(),
        ..Default::default()
    }))
    .unwrap();
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut renderer = RenderState::with_config(
        Arc::new(device),
        Arc::new(queue),
        wgpu::TextureFormat::Rgba8Unorm,
        (16, 16),
        RenderConfig {
            memory: RenderMemoryPolicy::manual(BUDGET),
            ..Default::default()
        },
    );
    let mut atom = Atom::new("C", Element::Carbon);
    atom.repr.visible_reps = RepMask::SPHERES;
    let pos = Vec3::new(0.0, 0.0, 0.0);
    let mut builder = MoleculeBuilder::new("large");
    for _ in 0..100_000 {
        builder = builder.add_atom(atom.clone(), pos);
    }
    let large = builder.build();
    let small = MoleculeBuilder::new("small").add_atom(atom, pos).build();
    let colors = vec![[1.0; 4]; large.atom_count()];
    let settings = ResolvedSettings::resolve(&Settings::default(), None);
    let sync = |renderer: &mut RenderState, mol: &ObjectMolecule, id, reps| {
        let objects = [instance_test_object(
            mol,
            &colors[..mol.atom_count()],
            reps,
            id,
            None,
        )];
        renderer
            .sync(&RenderInput {
                objects: &objects,
                maps: &[],
                strokes: &[],
                settings: &settings,
                lod: SceneLod::Auto,
            })
            .unwrap();
    };
    sync(&mut renderer, &small, 1, RepMask::SPHERES);
    let cold_capacity = renderer.scene.scene_store.memory_stats().capacity_bytes;
    sync(&mut renderer, &large, 1, RepMask::NONE);
    let large_capacity = renderer.scene.scene_store.memory_stats().capacity_bytes;
    assert!(large_capacity > BUDGET);
    // Without a representation request the old capacity is still reusable.
    sync(&mut renderer, &small, 2, RepMask::NONE);
    assert_eq!(
        renderer.scene.scene_store.memory_stats().capacity_bytes,
        large_capacity
    );
    sync(&mut renderer, &small, 2, RepMask::SPHERES);
    assert_eq!(
        renderer.last_rep_budget_diagnostics()[0].decision,
        crate::RepBuildDecision::Build
    );
    assert_eq!(renderer.scene.draw_order.len(), 1);
    let small_capacity = renderer.scene.scene_store.memory_stats().capacity_bytes;
    assert_eq!(small_capacity, cold_capacity);
    assert!(renderer.last_sync_timings().scene_store_compaction.ran);
    // Subsequent same-size replacements keep the shared storage buffer.
    let coords = renderer.scene.scene_store.coords.buffer().unwrap().clone();
    sync(&mut renderer, &small, 3, RepMask::SPHERES);
    assert_eq!(renderer.scene.scene_store.coords.buffer(), Some(&coords));
    assert_eq!(
        renderer.scene.scene_store.memory_stats().capacity_bytes,
        small_capacity
    );
    assert!(pollster::block_on(validation.pop()).is_none());
}
