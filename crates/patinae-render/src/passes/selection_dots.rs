//! Compact selected-atom dots and recent-atom spheres.

use std::collections::{BTreeMap, HashSet};
use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};
use patinae_mol::DirtyFlags;

use crate::context::RenderContext;
use crate::frame::DEPTH_FORMAT;
use crate::memory::{buffer_usage, GpuMemoryUsage};
use crate::memory::{RenderMemoryPolicy, RenderMemoryProfile};
use crate::picking::ObjectId;
use crate::render_input::{
    CopyAtomRange, CopyMarkers, CopySelection, MarkerUpdate, RecentAtomMarker,
};
use crate::scene_store::marker::{MARKER_RECENT, MARKER_SELECTED};
use crate::scene_store::{ObjectSlot, SceneStore, SceneStoreLayout};
use crate::{shader_source, BufferSizeError};

const MARKER_INSTANCE_MIN_CAPACITY: usize = 16;
const DOT_RADIUS_BASE_PX: f32 = 7.0;
const DOT_RADIUS_PER_MARKING_PX: f32 = 3.0;
const DOT_RADIUS_MIN_PX: f32 = 8.0;
const DOT_RADIUS_MAX_PX: f32 = 20.0;
// Push the dot center slightly toward the camera so selected atoms remain
// visible on top of their own molecular surface without becoming X-ray marks.
const DOT_VIEW_BIAS_ANGSTROM: f32 = 0.25;
// Keep the marker outside visible sphere reps without adding a bulky halo.
const RECENT_SPHERE_SHELL_ANGSTROM: f32 = 0.12;
const MARKER_KIND_SELECTED: u32 = 0;
const MARKER_KIND_RECENT: u32 = 1;
// Legacy source masks and selection dots apply to every displayed copy.
const ALL_COPIES: u32 = u32::MAX;
// Instance tables and packed picking IDs support at most 65,535 copies.
const MAX_COPIES: u32 = 65_535;
const MARKER_INSTANCES_LABEL: &str = "patinae.atom_markers.instances";

#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct AtomMarkerParams {
    radius_px: f32,
    view_bias: f32,
    recent_shell: f32,
    _pad0: f32,
}

impl AtomMarkerParams {
    const SIZE: u64 = std::mem::size_of::<Self>() as u64;
}

struct AtomMarkerObject {
    state: MarkerState,
    buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    capacity: usize,
}

/// CPU mirror of one object's marker instances.
///
/// Instances `..shared` are drawn for every copy. Each `CopyDraw` range is
/// drawn only with the scene table row of its copy, so copy-limited markers
/// cost one instance per distinct membership rather than per displayed copy.
#[derive(Debug, Default, PartialEq)]
struct MarkerState {
    /// Source atoms selected in at least one copy, sorted.
    selected_indices: Vec<u32>,
    /// Source atoms with the recent marker bit, sorted.
    recent_indices: Vec<u32>,
    instances: Vec<MarkerInstance>,
    shared: u32,
    /// Instances of atoms selected only in some copies.
    copy_selected: std::ops::Range<u32>,
    /// Copy-limited instance ranges, sorted by copy.
    draws: Vec<CopyDraw>,
    /// Host copy ranges of `copy_selected`, compared on selection changes.
    selected_copies: Vec<CopyAtomRange>,
    /// Exact recent picks, compared every frame.
    recent: Vec<RecentAtomMarker>,
    recent_radius_scale: f32,
}

impl MarkerState {
    fn legacy(
        selected_indices: Vec<u32>,
        recent_indices: Vec<u32>,
        recent_radius_scale: f32,
    ) -> Self {
        let instances = marker_instances(&selected_indices, &recent_indices, recent_radius_scale);
        Self {
            selected_indices,
            recent_indices,
            shared: instances.len() as u32,
            instances,
            recent_radius_scale,
            ..Self::default()
        }
    }

    /// Lays out selection dots and recent spheres with exact copy identity.
    fn with_copies(
        selected_indices: Vec<u32>,
        recent_indices: Vec<u32>,
        markers: CopyMarkers<'_>,
        include_selection: bool,
        recent_radius_scale: f32,
    ) -> Self {
        let CopySelection {
            atoms,
            copies,
            partial_mask,
        } = if include_selection {
            markers.selection
        } else {
            CopySelection::default()
        };
        let mut instances =
            Vec::with_capacity(selected_indices.len() + atoms.len() + markers.recent.len());
        instances.extend(
            selected_indices
                .iter()
                .copied()
                .filter(|&atom| !is_partial_atom(partial_mask, atom))
                .map(|atom_index| MarkerInstance {
                    atom_index,
                    kind: MARKER_KIND_SELECTED,
                    radius_scale: 1.0,
                    copy_id: ALL_COPIES,
                }),
        );
        instances.extend(recent_marker_instances(
            markers
                .recent
                .iter()
                .filter(|marker| marker.instance.is_none()),
            recent_radius_scale,
        ));
        let shared = instances.len() as u32;
        // Membership is restricted by the draw range, not by instance copy IDs.
        instances.extend(atoms.iter().map(|&atom_index| MarkerInstance {
            atom_index,
            kind: MARKER_KIND_SELECTED,
            radius_scale: 1.0,
            copy_id: ALL_COPIES,
        }));
        let copy_selected = shared..instances.len() as u32;
        let mut draws = copies
            .iter()
            .filter(|range| {
                range.copy < MAX_COPIES
                    && range.start < range.end
                    && range.end as usize <= atoms.len()
            })
            .map(|range| CopyDraw {
                copy: range.copy,
                start: shared + range.start,
                end: shared + range.end,
            })
            .collect::<Vec<_>>();
        let mut picks = markers
            .recent
            .iter()
            .filter(|marker| marker.instance.is_some_and(|copy| copy < MAX_COPIES))
            .collect::<Vec<_>>();
        picks.sort_by_key(|marker| marker.instance);
        for group in picks.chunk_by(|a, b| a.instance == b.instance) {
            let start = instances.len() as u32;
            instances.extend(recent_marker_instances(
                group.iter().copied(),
                recent_radius_scale,
            ));
            draws.push(CopyDraw {
                copy: group[0].instance.unwrap_or_default(),
                start,
                end: instances.len() as u32,
            });
        }
        draws.sort_by_key(|draw| draw.copy);
        Self {
            selected_indices,
            recent_indices,
            instances,
            shared,
            copy_selected,
            draws,
            selected_copies: copies.to_vec(),
            recent: markers.recent.to_vec(),
            recent_radius_scale,
        }
    }

    /// Whether copy markers are unchanged; selected ranges are compared only after selection edits.
    fn matches_copies(
        &self,
        markers: CopyMarkers<'_>,
        recent_radius_scale: f32,
        selection_changed: bool,
    ) -> bool {
        self.recent == markers.recent
            && self.recent_radius_scale == recent_radius_scale
            && (!selection_changed
                || (self.selected_copies == markers.selection.copies
                    && self.instances
                        [self.copy_selected.start as usize..self.copy_selected.end as usize]
                        .iter()
                        .map(|instance| instance.atom_index)
                        .eq(markers.selection.atoms.iter().copied())))
    }
}

/// Instance range drawn only for one copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CopyDraw {
    copy: u32,
    start: u32,
    end: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
struct MarkerInstance {
    atom_index: u32,
    kind: u32,
    radius_scale: f32,
    copy_id: u32,
}

pub(crate) struct AtomMarkersPass {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    params_buffer: wgpu::Buffer,
    objects: BTreeMap<u32, AtomMarkerObject>,
}

impl AtomMarkersPass {
    pub(crate) fn new(ctx: &RenderContext, scene_layout: &SceneStoreLayout) -> Self {
        let device = &ctx.device;
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("patinae.atom_markers.bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(AtomMarkerParams::SIZE),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let params_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("patinae.atom_markers.params"),
            size: AtomMarkerParams::SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("patinae.atom_markers.shader"),
            source: wgpu::ShaderSource::Wgsl(
                shader_source::expand(shader_source::SELECTION_DOTS_WGSL).into(),
            ),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("patinae.atom_markers.pipeline_layout"),
            bind_group_layouts: &[
                Some(&ctx.frame.bind_group_layout),
                Some(&ctx.lighting.bind_group_layout),
                Some(&scene_layout.bind_group_layout),
                Some(&bind_group_layout),
            ],
            immediate_size: 0,
        });
        let color_targets = [Some(wgpu::ColorTargetState {
            format: ctx.color_format,
            blend: Some(wgpu::BlendState::ALPHA_BLENDING),
            write_mask: wgpu::ColorWrites::ALL,
        })];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("patinae.atom_markers.pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(false),
                depth_compare: Some(crate::frame::MAIN_DEPTH.closer_or_equal()),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &color_targets,
            }),
            multiview_mask: None,
            cache: None,
        });

        Self {
            pipeline,
            bind_group_layout,
            params_buffer,
            objects: BTreeMap::new(),
        }
    }

    pub(crate) fn upload_params(&self, queue: &wgpu::Queue, marking_width: f32) {
        let radius_px = selection_dot_radius_px(marking_width);
        queue.write_buffer(
            &self.params_buffer,
            0,
            bytemuck::bytes_of(&AtomMarkerParams {
                radius_px,
                view_bias: DOT_VIEW_BIAS_ANGSTROM,
                recent_shell: RECENT_SPHERE_SHELL_ANGSTROM,
                _pad0: 0.0,
            }),
        );
    }

    pub(crate) fn selected_indices(&self, object_id: u32) -> &[u32] {
        self.objects
            .get(&object_id)
            .map(|object| object.state.selected_indices.as_slice())
            .unwrap_or(&[])
    }

    pub(crate) fn recent_indices(&self, object_id: u32) -> &[u32] {
        self.objects
            .get(&object_id)
            .map(|object| object.state.recent_indices.as_slice())
            .unwrap_or(&[])
    }

    pub(crate) fn sync_object(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        object_id: u32,
        marker_bits: &[u32],
        include_selection: bool,
        recent_radius_scale: f32,
    ) -> Result<bool, BufferSizeError> {
        let (selected_indices, recent_indices) =
            collect_marker_indices(marker_bits, include_selection);
        let state = MarkerState::legacy(selected_indices, recent_indices, recent_radius_scale);
        self.sync_instances(device, queue, object_id, state)
    }

    pub(crate) fn sync_object_updates(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        object_id: u32,
        marker_updates: &[MarkerUpdate],
        include_selection: bool,
        recent_radius_scale: f32,
    ) -> Result<bool, BufferSizeError> {
        let (mut selected_indices, mut recent_indices) = self
            .objects
            .get(&object_id)
            .map(|object| {
                (
                    object.state.selected_indices.clone(),
                    object.state.recent_indices.clone(),
                )
            })
            .unwrap_or_default();
        for update in marker_updates {
            set_sorted_membership(
                &mut selected_indices,
                update.atom_index,
                include_selection && update.bits & MARKER_SELECTED != 0,
            );
            set_sorted_membership(
                &mut recent_indices,
                update.atom_index,
                update.bits & MARKER_RECENT != 0,
            );
        }
        let state = MarkerState::legacy(selected_indices, recent_indices, recent_radius_scale);
        self.sync_instances(device, queue, object_id, state)
    }

    /// Syncs exact copy markers.
    ///
    /// Without `marker_bits`, the source selection is unchanged. Selected copy
    /// ranges are compared only when `selection_changed`, so steady frames
    /// compare just the short recent pick list.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the sibling sync entry points"
    )]
    pub(crate) fn sync_object_copies(
        &mut self,
        ctx: &RenderContext,
        object_id: u32,
        marker_bits: Option<&[u32]>,
        include_selection: bool,
        recent_radius_scale: f32,
        markers: CopyMarkers<'_>,
        selection_changed: bool,
    ) -> Result<bool, BufferSizeError> {
        let selection_changed = include_selection && selection_changed;
        if marker_bits.is_none()
            && self.objects.get(&object_id).map_or_else(
                || {
                    markers.recent.is_empty()
                        && (!selection_changed || markers.selection.copies.is_empty())
                },
                |object| {
                    object
                        .state
                        .matches_copies(markers, recent_radius_scale, selection_changed)
                },
            )
        {
            return Ok(false);
        }
        let (selected, recent_indices) = marker_bits.map_or_else(
            || {
                (
                    self.selected_indices(object_id).to_vec(),
                    self.recent_indices(object_id).to_vec(),
                )
            },
            |bits| collect_marker_indices(bits, include_selection),
        );
        let state = MarkerState::with_copies(
            selected,
            recent_indices,
            markers,
            include_selection,
            recent_radius_scale,
        );
        self.sync_instances(&ctx.device, &ctx.queue, object_id, state)
    }

    fn sync_instances(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        object_id: u32,
        state: MarkerState,
    ) -> Result<bool, BufferSizeError> {
        let Some(existing) = self.objects.get_mut(&object_id) else {
            if state.instances.is_empty() {
                return Ok(false);
            }
            let object = make_atom_markers_object(
                device,
                queue,
                &self.bind_group_layout,
                &self.params_buffer,
                state,
            )?;
            self.objects.insert(object_id, object);
            return Ok(true);
        };

        if existing.state == state {
            return Ok(false);
        }
        if state.instances.is_empty() {
            self.objects.remove(&object_id);
            return Ok(true);
        }

        if state.instances.len() > existing.capacity {
            *existing = make_atom_markers_object(
                device,
                queue,
                &self.bind_group_layout,
                &self.params_buffer,
                state,
            )?;
        } else {
            queue.write_buffer(&existing.buffer, 0, bytemuck::cast_slice(&state.instances));
            existing.state = state;
        }
        Ok(true)
    }

    pub(crate) fn retain_objects<I>(&mut self, live_object_ids: I) -> bool
    where
        I: IntoIterator<Item = u32>,
    {
        if self.objects.is_empty() {
            return false;
        }
        let live: HashSet<u32> = live_object_ids.into_iter().collect();
        let before = self.objects.len();
        self.objects.retain(|object_id, _| live.contains(object_id));
        self.objects.len() != before
    }

    pub(crate) fn has_markers(&self) -> bool {
        !self.objects.is_empty()
    }

    pub(crate) fn memory_usage(&self) -> GpuMemoryUsage {
        let mut usage = buffer_usage(&self.params_buffer);
        for object in self.objects.values() {
            usage.add(buffer_usage(&object.buffer));
        }
        usage
    }

    pub(crate) fn record(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        depth: &wgpu::TextureView,
        frame_bind_group: &wgpu::BindGroup,
        lighting_bind_group: &wgpu::BindGroup,
        scene_store: &SceneStore,
    ) {
        if !self.has_markers() {
            return;
        }
        let Some(scene_bind_group) = scene_store.bind_group() else {
            return;
        };

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("patinae.atom_markers_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, frame_bind_group, &[]);
        pass.set_bind_group(1, lighting_bind_group, &[]);
        for (&object_id, object) in &self.objects {
            let state = &object.state;
            pass.set_bind_group(3, &object.bind_group, &[]);
            let mut draws = state.draws.iter().peekable();
            // Scene table rows of an instanced object are stored in copy order.
            for (copy, &offset) in scene_store
                .draw_offsets(ObjectId(object_id))
                .iter()
                .enumerate()
            {
                pass.set_bind_group(2, scene_bind_group, &[offset]);
                if state.shared > 0 {
                    pass.draw(0..6, 0..state.shared);
                }
                while let Some(draw) = draws.next_if(|draw| draw.copy as usize <= copy) {
                    if draw.copy as usize == copy {
                        pass.draw(0..6, draw.start..draw.end);
                    }
                }
            }
        }
    }
}

fn make_atom_markers_object(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    bind_group_layout: &wgpu::BindGroupLayout,
    params_buffer: &wgpu::Buffer,
    state: MarkerState,
) -> Result<AtomMarkerObject, BufferSizeError> {
    let limits = device.limits();
    let limit = limits
        .max_buffer_size
        .min(limits.max_storage_buffer_binding_size);
    let capacity = checked_marker_instance_capacity(state.instances.len(), limit)?;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(MARKER_INSTANCES_LABEL),
        size: (capacity * std::mem::size_of::<MarkerInstance>()) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&buffer, 0, bytemuck::cast_slice(&state.instances));
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("patinae.atom_markers.bg"),
        layout: bind_group_layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: params_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: buffer.as_entire_binding(),
            },
        ],
    });
    Ok(AtomMarkerObject {
        state,
        buffer,
        bind_group,
        capacity,
    })
}

fn checked_marker_instance_capacity(
    instance_count: usize,
    limit_bytes: u64,
) -> Result<usize, BufferSizeError> {
    let stride = std::mem::size_of::<MarkerInstance>() as u64;
    let required_bytes = (instance_count as u64).checked_mul(stride);
    let Some(required_bytes) = required_bytes.filter(|&bytes| bytes <= limit_bytes) else {
        return Err(BufferSizeError {
            label: MARKER_INSTANCES_LABEL,
            required_bytes,
            limit_bytes,
        });
    };
    let max_capacity = usize::try_from(limit_bytes / stride).unwrap_or(usize::MAX);
    if max_capacity == 0 {
        return Err(BufferSizeError {
            label: MARKER_INSTANCES_LABEL,
            required_bytes: Some(required_bytes.max(stride)),
            limit_bytes,
        });
    }
    let capacity = instance_count
        .checked_next_power_of_two()
        .unwrap_or(max_capacity)
        .max(MARKER_INSTANCE_MIN_CAPACITY)
        .min(max_capacity);
    Ok(capacity)
}

fn is_partial_atom(partial_mask: &[u32], atom: u32) -> bool {
    partial_mask
        .get((atom >> 5) as usize)
        .is_some_and(|&word| word & (1u32 << (atom & 31)) != 0)
}

pub(crate) fn uses_selection_dots_fallback(policy: RenderMemoryPolicy) -> bool {
    matches!(
        policy.profile,
        RenderMemoryProfile::Lite | RenderMemoryProfile::Manual { .. }
    ) && !policy.overlays.selection_enabled
}

pub(crate) fn should_rebuild_marker_indices(
    dirty: DirtyFlags,
    old_selected_indices: &[u32],
    old_recent_indices: &[u32],
    marker_updates: &[MarkerUpdate],
    include_selection: bool,
) -> bool {
    if dirty.intersects(DirtyFlags::TOPOLOGY | DirtyFlags::REPS | DirtyFlags::DRAW_MASK) {
        return true;
    }
    if !marker_updates.is_empty() {
        return marker_updates_change_visible(
            old_selected_indices,
            old_recent_indices,
            marker_updates,
            include_selection,
        );
    }
    dirty.contains(DirtyFlags::SELECTION)
}

pub(crate) fn object_marker_bits(marker_lut: &[u32], slot: ObjectSlot) -> &[u32] {
    let start = slot.atom_offset as usize;
    if start >= marker_lut.len() {
        return &[];
    }
    let end = start
        .saturating_add(slot.atom_count as usize)
        .min(marker_lut.len());
    &marker_lut[start..end]
}

fn collect_marker_indices(marker_bits: &[u32], include_selection: bool) -> (Vec<u32>, Vec<u32>) {
    let mut selected = Vec::new();
    let mut recent = Vec::new();
    for (index, bits) in marker_bits.iter().enumerate() {
        let index = index as u32;
        if include_selection && bits & MARKER_SELECTED != 0 {
            selected.push(index);
        }
        if bits & MARKER_RECENT != 0 {
            recent.push(index);
        }
    }
    (selected, recent)
}

fn recent_marker_instances<'a>(
    recent: impl Iterator<Item = &'a RecentAtomMarker> + 'a,
    radius_scale: f32,
) -> impl Iterator<Item = MarkerInstance> + 'a {
    recent
        .filter(|marker| marker.instance.is_none_or(|copy| copy < MAX_COPIES))
        .map(move |marker| MarkerInstance {
            atom_index: marker.atom_index,
            kind: MARKER_KIND_RECENT,
            radius_scale,
            // ObjectEntry flags use zero for explicit objects and copy + 1 otherwise.
            copy_id: marker.instance.map_or(0, |copy| copy + 1),
        })
}

fn marker_instances(
    selected_indices: &[u32],
    recent_indices: &[u32],
    recent_radius_scale: f32,
) -> Vec<MarkerInstance> {
    let mut instances = Vec::with_capacity(selected_indices.len() + recent_indices.len());
    instances.extend(selected_indices.iter().map(|&atom_index| MarkerInstance {
        atom_index,
        kind: MARKER_KIND_SELECTED,
        radius_scale: 1.0,
        copy_id: ALL_COPIES,
    }));
    instances.extend(recent_indices.iter().map(|&atom_index| MarkerInstance {
        atom_index,
        kind: MARKER_KIND_RECENT,
        radius_scale: recent_radius_scale,
        copy_id: ALL_COPIES,
    }));
    instances
}

fn set_sorted_membership(indices: &mut Vec<u32>, atom_index: u32, present: bool) {
    match (indices.binary_search(&atom_index), present) {
        (Err(position), true) => indices.insert(position, atom_index),
        (Ok(position), false) => {
            indices.remove(position);
        }
        _ => {}
    }
}

fn marker_updates_change_visible(
    old_selected_indices: &[u32],
    old_recent_indices: &[u32],
    marker_updates: &[MarkerUpdate],
    include_selection: bool,
) -> bool {
    marker_updates.iter().any(|update| {
        let was_selected = old_selected_indices
            .binary_search(&update.atom_index)
            .is_ok();
        let is_selected = include_selection && update.bits & MARKER_SELECTED != 0;
        let was_recent = old_recent_indices.binary_search(&update.atom_index).is_ok();
        let is_recent = update.bits & MARKER_RECENT != 0;
        was_selected != is_selected || was_recent != is_recent
    })
}

fn selection_dot_radius_px(marking_width: f32) -> f32 {
    (marking_width.clamp(0.5, 20.0) * DOT_RADIUS_PER_MARKING_PX + DOT_RADIUS_BASE_PX)
        .clamp(DOT_RADIUS_MIN_PX, DOT_RADIUS_MAX_PX)
}

#[test]
fn copy_markers_draw_limited_atoms_only_for_their_copies() {
    let recent = [
        RecentAtomMarker {
            atom_index: 4,
            instance: Some(2),
        },
        RecentAtomMarker {
            atom_index: 5,
            instance: None,
        },
    ];
    // Atom 1 is selected in copies 0 and 2, atom 3 in copy 1; atom 0 everywhere.
    let partial_mask = [(1u32 << 1) | (1u32 << 3)];
    let markers = CopyMarkers {
        recent: &recent,
        selection: CopySelection {
            atoms: &[1, 3],
            copies: &[
                CopyAtomRange {
                    copy: 0,
                    start: 0,
                    end: 1,
                },
                CopyAtomRange {
                    copy: 1,
                    start: 1,
                    end: 2,
                },
                CopyAtomRange {
                    copy: 2,
                    start: 0,
                    end: 1,
                },
            ],
            partial_mask: &partial_mask,
        },
    };
    let state = MarkerState::with_copies(vec![0, 1, 3], vec![4, 5], markers, true, 2.0);
    let atoms = |range: std::ops::Range<u32>| {
        state.instances[range.start as usize..range.end as usize]
            .iter()
            .map(|instance| (instance.atom_index, instance.kind, instance.copy_id))
            .collect::<Vec<_>>()
    };

    assert_eq!(
        atoms(0..state.shared),
        [
            (0, MARKER_KIND_SELECTED, ALL_COPIES),
            (5, MARKER_KIND_RECENT, 0)
        ]
    );
    let draws = state
        .draws
        .iter()
        .map(|draw| (draw.copy, atoms(draw.start..draw.end)))
        .collect::<Vec<_>>();
    assert_eq!(
        draws,
        [
            (0, vec![(1, MARKER_KIND_SELECTED, ALL_COPIES)]),
            (1, vec![(3, MARKER_KIND_SELECTED, ALL_COPIES)]),
            (2, vec![(1, MARKER_KIND_SELECTED, ALL_COPIES)]),
            (2, vec![(4, MARKER_KIND_RECENT, 3)]),
        ]
    );
    assert!(state.matches_copies(markers, 2.0, true));
    // A copy switch with the same atom index keeps the source bits but not the ranges.
    let switched = CopyMarkers {
        selection: CopySelection {
            copies: &markers.selection.copies[1..],
            ..markers.selection
        },
        ..markers
    };
    assert!(state.matches_copies(switched, 2.0, false));
    assert!(!state.matches_copies(switched, 2.0, true));
    // Without selection dots only the recent picks are kept.
    let recent_only = MarkerState::with_copies(vec![], vec![4, 5], markers, false, 2.0);
    assert!(recent_only.draws.iter().all(|draw| draw.copy == 2));
    assert_eq!(recent_only.copy_selected, 1..1);
}

#[test]
fn marker_instance_capacity_clamps_and_rejects_limit_overflow() {
    let stride = std::mem::size_of::<MarkerInstance>() as u64;
    assert_eq!(
        checked_marker_instance_capacity(20, 24 * stride).unwrap(),
        24
    );
    let err = checked_marker_instance_capacity(25, 24 * stride).unwrap_err();
    assert_eq!(err.required_bytes, Some(25 * stride));
    assert_eq!(err.limit_bytes, 24 * stride);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::mib_to_bytes;
    use crate::memory::RenderMemoryPolicy;
    use crate::scene_store::marker::MARKER_HOVER;

    #[test]
    fn selected_indices_ignore_hover_bits() {
        let (selected, recent) = collect_marker_indices(
            &[
                0,
                MARKER_SELECTED,
                MARKER_HOVER,
                MARKER_SELECTED | MARKER_HOVER,
            ],
            true,
        );
        assert_eq!(selected, [1, 3]);
        assert!(recent.is_empty());
    }

    #[test]
    fn recent_indices_are_kept_when_selection_dots_are_disabled() {
        let marker_bits = [
            MARKER_SELECTED,
            MARKER_RECENT,
            MARKER_SELECTED | MARKER_RECENT,
            MARKER_HOVER,
        ];

        let (selected, recent) = collect_marker_indices(&marker_bits, false);
        assert!(selected.is_empty());
        assert_eq!(recent, [1, 2]);

        let (selected, recent) = collect_marker_indices(&marker_bits, true);
        assert_eq!(selected, [0, 2]);
        assert_eq!(recent, [1, 2]);
    }

    #[test]
    fn sparse_marker_membership_stays_sorted_and_deduplicated() {
        let mut indices = vec![1, 4];

        set_sorted_membership(&mut indices, 3, true);
        set_sorted_membership(&mut indices, 1, true);
        set_sorted_membership(&mut indices, 4, false);
        set_sorted_membership(&mut indices, 9, false);

        assert_eq!(indices, [1, 3]);
    }

    #[test]
    fn recent_instances_carry_resolved_sphere_radius_scale() {
        let instances = marker_instances(&[1], &[2], 3.5);

        assert_eq!(instances[0].kind, MARKER_KIND_SELECTED);
        assert_eq!(instances[0].radius_scale, 1.0);
        assert_eq!(instances[1].kind, MARKER_KIND_RECENT);
        assert_eq!(instances[1].radius_scale, 3.5);
        assert_eq!(std::mem::size_of::<MarkerInstance>(), 16);
    }

    #[test]
    fn hover_only_dirty_reuses_selected_indices_when_selection_bits_stay_put() {
        let old_selected = [1, 3];
        let updates = [
            MarkerUpdate {
                atom_index: 0,
                bits: MARKER_HOVER,
            },
            MarkerUpdate {
                atom_index: 1,
                bits: MARKER_SELECTED | MARKER_HOVER,
            },
        ];

        assert!(!should_rebuild_marker_indices(
            DirtyFlags::HOVER,
            &old_selected,
            &[],
            &updates,
            true,
        ));
    }

    #[test]
    fn hover_dirty_rebuilds_if_sparse_update_changes_selection_bit() {
        let add_selected = [MarkerUpdate {
            atom_index: 2,
            bits: MARKER_SELECTED | MARKER_HOVER,
        }];
        let clear_selected = [MarkerUpdate {
            atom_index: 3,
            bits: MARKER_HOVER,
        }];

        assert!(should_rebuild_marker_indices(
            DirtyFlags::HOVER,
            &[],
            &[],
            &add_selected,
            true,
        ));
        assert!(should_rebuild_marker_indices(
            DirtyFlags::HOVER,
            &[3],
            &[],
            &clear_selected,
            true,
        ));
    }

    #[test]
    fn selection_and_topology_dirty_rebuild_selected_indices() {
        assert!(should_rebuild_marker_indices(
            DirtyFlags::SELECTION,
            &[],
            &[],
            &[],
            true,
        ));
        assert!(should_rebuild_marker_indices(
            DirtyFlags::TOPOLOGY,
            &[],
            &[],
            &[],
            true,
        ));
        assert!(should_rebuild_marker_indices(
            DirtyFlags::REPS | DirtyFlags::DRAW_MASK,
            &[],
            &[],
            &[],
            true,
        ));
        assert!(!should_rebuild_marker_indices(
            DirtyFlags::COLOR,
            &[],
            &[],
            &[],
            true,
        ));
        assert!(!should_rebuild_marker_indices(
            DirtyFlags::empty(),
            &[],
            &[],
            &[],
            true,
        ));
    }

    #[test]
    fn object_marker_slice_clamps_to_marker_lut_capacity() {
        let slot = ObjectSlot {
            atom_offset: 2,
            atom_count: 4,
            bond_offset: 0,
            bond_count: 0,
            table_index: 0,
        };

        assert_eq!(object_marker_bits(&[0, 0, 1, 2], slot), &[1, 2]);
    }

    #[test]
    fn selection_dots_fallback_is_only_lite_and_manual() {
        assert!(!uses_selection_dots_fallback(
            RenderMemoryPolicy::performance()
        ));
        assert!(!uses_selection_dots_fallback(RenderMemoryPolicy::balanced()));
        assert!(uses_selection_dots_fallback(RenderMemoryPolicy::lite()));
        assert!(uses_selection_dots_fallback(RenderMemoryPolicy::manual(
            mib_to_bytes(2048)
        )));
    }

    #[test]
    fn default_selection_dot_radius_is_readable() {
        assert_eq!(selection_dot_radius_px(1.0), 10.0);
        assert!(selection_dot_radius_px(0.0) >= DOT_RADIUS_MIN_PX);
        assert_eq!(selection_dot_radius_px(20.0), DOT_RADIUS_MAX_PX);
    }
}
