//! Emits marching-cubes tiles in reusable slots and keeps exact-sized output buffers.
//! A logical overflow restores the entire part for the ordinary coarsening path.

use wgpu::util::DeviceExt;

use super::{
    build_compute_scratch, create_vertex_buffer, PackedSurface, PendingDispatch, SurfaceFields,
    SurfacePart, SurfaceRep, TileGeometry, TileRange,
};
use crate::compute::triangle_expand::StorageWindow;
use crate::compute::{read_words, readback_buffer};
use crate::representations::{mesh::StdVertex, BuildCtx};

/// Budget in full flat tiles and the threshold for using slot emission.
/// The actual number of indexed slots also accounts for shared scratch.
const EXACT_SLOT_COUNT: usize = 8;

/// Minimum atom count of the object for exact-size buffers.
///
/// Smaller objects rarely span more than [`EXACT_SLOT_COUNT`] tiles and keep the regular
/// path without any synchronous readback.
const MIN_EXACT_ATOMS: usize = 100_000;

/// Decides whether a part is emitted through the exact slots.
///
/// Requires exact builds to be enabled by the renderer, triangle-list surfaces (mesh mode
/// emits line lists), an object of at least [`MIN_EXACT_ATOMS`] atoms and more tiles than
/// slots.
pub(super) fn uses_slot_emission(
    enabled: bool,
    is_triangle_surface: bool,
    object_atoms: usize,
    tiles: usize,
) -> bool {
    enabled && is_triangle_surface && object_atoms >= MIN_EXACT_ATOMS && tiles > EXACT_SLOT_COUNT
}

/// Fit the indexed slots and shared scratch within the old eight flat-slot allocation.
fn indexed_slot_count(limit: u32) -> usize {
    let corners = u64::from(limit);
    let budget = EXACT_SLOT_COUNT as u64 * corners * StdVertex::SIZE;
    let scratch = crate::compute::surface_index::TileStream::scratch_bytes(limit);
    let slot = corners * (StdVertex::SIZE + 4);
    ((budget - scratch) / slot).min(EXACT_SLOT_COUNT as u64) as usize
}

#[test]
fn indexed_staging_fits_flat_budget_at_tile_limits() {
    for limit in [64, 4095, 65_536, 2_097_153, super::MAX_VERTICES] {
        let slots = indexed_slot_count(limit);
        assert!(slots > 0);
        let mut bytes = crate::compute::surface_index::TileStream::scratch_bytes(limit);
        bytes += slots as u64 * u64::from(limit) * (StdVertex::SIZE + 4);
        assert!(bytes <= EXACT_SLOT_COUNT as u64 * u64::from(limit) * StdVertex::SIZE);
    }
}

struct IndexedSlot {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
}

/// Emits the pending tiles of `part` through reusable staging slots into exact buffers.
///
/// Every batch is recorded into an own command buffer and submitted, then its counts are read
/// back. The final copies are submitted as well, so the exact buffers are complete before
/// anything recorded into `ctx.encoder` runs. A logical overflow or a failed readback restores
/// the part for the regular path and clears `part.slot_emission`.
///
/// # Panics
///
/// Panics if the GPU reports more emitted vertices than the logical limit or a count that is
/// not a whole number of triangles; both violate the marching-cubes contract.
fn emit_part_in_slots(part: &mut SurfacePart, ctx: &mut BuildCtx<'_>, fields: &SurfaceFields) {
    let pending: Vec<(usize, PendingDispatch)> = part
        .chunks
        .iter_mut()
        .enumerate()
        .filter_map(|(index, chunk)| chunk.pending.take().map(|p| (index, p)))
        .collect();
    let Some(limit) = pending.iter().map(|(_, p)| p.mc_params.max_vertices).max() else {
        return;
    };
    let (device, queue) = (ctx.device, ctx.queue);
    let mc = &ctx.pipelines.surface_mc_compute;
    let slots: Vec<_> = (0..indexed_slot_count(limit).min(pending.len()))
        .map(|_| IndexedSlot {
            vertices: create_vertex_buffer(device, limit),
            indices: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("patinae.surface.index_slot"),
                size: u64::from(limit) * 4,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            }),
        })
        .collect();
    let stream = crate::compute::surface_index::TileStream::new(device, limit);
    // Written by marching cubes, copied into `staging` after every batch.
    let overflow = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("patinae.surface.exact.overflow"),
        contents: bytemuck::bytes_of(&0u32),
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
    });
    // Each slot returns the corner and unique vertex counts. The last word reports overflow.
    let staging = readback_buffer(device, "patinae.surface.exact.counts", 2 * slots.len() + 1);
    let mask_offset = slots.len() as u64 * 8;
    let mut encoder = device.create_command_encoder(&Default::default());
    let mut restored = false;
    for batch in pending.chunks(slots.len()) {
        {
            let mut sub = BuildCtx {
                encoder: &mut encoder,
                ..*ctx
            };
            for (slot, (index, prep)) in batch.iter().enumerate() {
                let draw = &part.chunks[*index].draw;
                mc.reset_counter(queue, &draw.counter_buf);
                sub.encoder.clear_buffer(&draw.counter_buf, 8, Some(4));
                let scratch = build_compute_scratch(
                    device,
                    prep,
                    &stream.flat,
                    &draw.counter_buf,
                    fields,
                    &overflow,
                    &ctx.pipelines.surface_density_compute,
                    &ctx.pipelines.surface_vdw_sdf_compute,
                    &ctx.pipelines.surface_ses_morph_compute,
                    mc,
                );
                scratch.record_field(&mut sub, None);
                {
                    let mut pass = sub.encoder.begin_compute_pass(&Default::default());
                    pass.set_pipeline(&mc.exact_pipeline);
                    pass.set_bind_group(0, &scratch.mc_inputs.bind_group, &[]);
                    crate::compute::surface_density::dispatch_surface_grid(
                        &mut pass,
                        scratch.mc_inputs.dims,
                        None,
                    );
                }
                ctx.pipelines.surface_index_compute.stream(
                    device,
                    sub.encoder,
                    &stream,
                    &draw.counter_buf,
                    &slots[slot].vertices,
                    &slots[slot].indices,
                );
                sub.encoder.copy_buffer_to_buffer(
                    &draw.counter_buf,
                    8,
                    &staging,
                    (slot as u64) * 8 + 4,
                    4,
                );
                sub.encoder
                    .copy_buffer_to_buffer(&draw.counter_buf, 0, &draw.indirect_buf, 0, 4);
                sub.encoder.copy_buffer_to_buffer(
                    &draw.counter_buf,
                    0,
                    &staging,
                    slot as u64 * 8,
                    4,
                );
            }
        }
        encoder.copy_buffer_to_buffer(&overflow, 0, &staging, mask_offset, 4);
        let finished = std::mem::replace(
            &mut encoder,
            device.create_command_encoder(&Default::default()),
        );
        queue.submit([finished.finish()]);
        let Some(counts) = read_words(device, &staging) else {
            restored = true;
            break;
        };
        if counts[slots.len() * 2] & 1 != 0 {
            restored = true;
            break;
        }
        // The readback already provides both exact sizes. Copy each slot once into
        // its final batch and retire it before the next group is emitted.
        let sizes = counts[..batch.len() * 2].as_chunks::<2>().0;
        pack_tiles(part, ctx, &mut encoder, batch, sizes, &slots);
    }
    queue.submit([encoder.finish()]);
    // Submitted copies keep their sources alive; release the slots before any reallocation.
    drop(slots);
    drop(stream);
    if restored {
        // Logical overflow keeps the semantics of the regular path: logical buffers and the
        // shared coarser retry of the whole part.
        part.batches.clear();
        for (index, prep) in pending {
            let chunk = &mut part.chunks[index];
            chunk.draw.geometry =
                TileGeometry::Flat(create_vertex_buffer(device, prep.mc_params.max_vertices));
            chunk.draw.max_vertices = prep.mc_params.max_vertices;
            chunk.pending = Some(prep);
        }
        part.slot_emission = false;
    }
}

impl SurfaceRep {
    /// Emit and index eligible tiled surfaces during scene sync.
    /// Returns true if the entire build finished. Any remaining parts use regular emission.
    pub(super) fn try_build_in_slots(&mut self, ctx: &mut BuildCtx<'_>) -> bool {
        // A policy withdrawn after `build()` leaves pending slot parts to the regular path.
        if !self.exact_enabled
            || !self
                .parts
                .iter()
                .any(|part| part.slot_emission && part.chunks.iter().any(|c| c.pending.is_some()))
        {
            return false;
        }
        let (dims, ses) = self
            .parts
            .iter()
            .filter(|part| part.slot_emission)
            .flat_map(|part| &part.chunks)
            .filter_map(|chunk| chunk.pending.as_ref())
            .fold(([0u32; 3], false), |(dims, ses), tile| {
                (
                    SurfaceFields::extend_dims(dims, tile.dims),
                    ses || tile.is_ses,
                )
            });
        let fields = SurfaceFields::new(ctx.device, dims, ses);
        for part in self.parts.iter_mut().filter(|part| part.slot_emission) {
            emit_part_in_slots(part, ctx, &fields);
        }
        let regular_pending = self
            .parts
            .iter()
            .flat_map(|p| &p.chunks)
            .any(|c| c.pending.is_some());
        if regular_pending {
            return false;
        }
        self.needs_dispatch = false;

        true
    }
}

#[test]
fn slot_emission_requires_enabled_triangles_large_objects_and_many_tiles() {
    assert!(!uses_slot_emission(false, true, 2_440_800, 146));
    assert!(
        !uses_slot_emission(true, false, 2_440_800, 146),
        "mesh mode emits line lists"
    );
    assert!(
        !uses_slot_emission(true, true, MIN_EXACT_ATOMS - 1, 146),
        "small objects keep the regular path"
    );
    assert!(
        !uses_slot_emission(true, true, 2_440_800, EXACT_SLOT_COUNT),
        "one batch saves nothing"
    );
    assert!(uses_slot_emission(
        true,
        true,
        MIN_EXACT_ATOMS,
        EXACT_SLOT_COUNT + 1
    ));
}

/// Pack each tile once, splitting draws only at device limits. Empty tiles
/// keep their zero-capacity placeholder and do not claim a draw.
fn pack_tiles(
    part: &mut SurfacePart,
    ctx: &BuildCtx<'_>,
    encoder: &mut wgpu::CommandEncoder,
    batch: &[(usize, PendingDispatch)],
    sizes: &[[u32; 2]],
    slots: &[IndexedSlot],
) {
    for ((_, prep), &[corners, unique]) in batch.iter().zip(sizes) {
        assert!(corners <= prep.mc_params.max_vertices && corners.is_multiple_of(3));
        assert!(unique <= corners && (unique == 0) == (corners == 0));
    }
    let device = ctx.device;
    let limits = device.limits();
    let mut start = 0;
    while start < batch.len() {
        let layout = BatchLayout::prefix(&sizes[start..], &limits);
        let end = start + layout.tiles;
        if layout.corners > 0 {
            let packed = PackedSurface::new(device, layout.vertices, layout.corners);
            let mut vertex = 0;
            let mut index = 0;
            for slot in start..end {
                let [corners, vertices] = sizes[slot];
                if corners == 0 {
                    continue;
                }
                let range = TileRange {
                    vertex,
                    vertices,
                    index,
                    batch: part.batches.len(),
                };
                ctx.pipelines.surface_index_compute.rebase_tile(
                    device,
                    encoder,
                    &slots[slot].indices,
                    vertex,
                    corners,
                );
                slots[slot].copy_into(encoder, &packed, range, corners);
                let draw = &mut part.chunks[batch[slot].0].draw;
                draw.geometry = TileGeometry::Batch(range);
                draw.max_vertices = corners;
                vertex += vertices;
                index += corners;
            }
            part.batches.push(packed);
        }
        start = end;
    }
}

impl IndexedSlot {
    fn copy_into(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        packed: &PackedSurface,
        range: TileRange,
        corners: u32,
    ) {
        encoder.copy_buffer_to_buffer(
            &self.indices,
            0,
            &packed.indices,
            u64::from(range.index) * 4,
            u64::from(corners) * 4,
        );
        encoder.copy_buffer_to_buffer(
            &self.vertices,
            0,
            &packed.vertices,
            u64::from(range.vertex) * StdVertex::SIZE,
            u64::from(range.vertices) * StdVertex::SIZE,
        );
    }
}

#[derive(Default)]
struct BatchLayout {
    tiles: usize,
    vertices: u32,
    corners: u32,
}

impl BatchLayout {
    /// Longest contiguous draw whose individual tile windows can be bound for export.
    /// A single tile always fits because its staging slot has already been bound.
    fn prefix(sizes: &[[u32; 2]], limits: &wgpu::Limits) -> Self {
        let mut layout = Self::default();
        for &[corners, vertices] in sizes {
            let fits = |first, count, stride| {
                let window = StorageWindow::new(
                    first,
                    count,
                    stride,
                    limits.min_storage_buffer_offset_alignment,
                );
                window.size <= limits.max_storage_buffer_binding_size
                    && first
                        .checked_add(count)
                        .is_some_and(|end| u64::from(end) * stride <= limits.max_buffer_size)
            };
            if !fits(layout.vertices, vertices, StdVertex::SIZE)
                || !fits(layout.corners, corners, 4)
            {
                break;
            }
            layout.tiles += 1;
            layout.vertices += vertices;
            layout.corners += corners;
        }
        assert!(layout.tiles > 0, "an emitted tile must fit one draw");
        layout
    }
}

#[test]
fn batches_split_at_buffer_and_typed_binding_limits_without_padding() {
    let mut limits = wgpu::Limits {
        min_storage_buffer_offset_alignment: 256,
        max_storage_buffer_binding_size: 32 * StdVertex::SIZE,
        max_buffer_size: 64 * StdVertex::SIZE,
        ..Default::default()
    };
    let sizes = [[0, 0], [3, 1], [6, 5], [33, 32], [33, 32]];
    let first = BatchLayout::prefix(&sizes, &limits);
    assert_eq!((first.tiles, first.vertices, first.corners), (3, 6, 9));
    assert_eq!(BatchLayout::prefix(&sizes[first.tiles..], &limits).tiles, 2);
    limits.max_buffer_size -= 1;
    assert_eq!(BatchLayout::prefix(&sizes[first.tiles..], &limits).tiles, 1);
    assert_eq!(BatchLayout::prefix(&[[0, 0]; 3], &limits).corners, 0);
}
