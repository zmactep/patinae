//! Emits marching-cubes tiles in reusable slots and keeps exact-sized output buffers.
//! A logical overflow restores the entire part for the ordinary coarsening path.

use wgpu::util::DeviceExt;

use super::{
    build_compute_scratch, create_vertex_buffer, PendingDispatch, SurfaceFields, SurfacePart,
    SurfaceRep, TileGeometry,
};
use crate::compute::{read_words, readback_buffer};
use crate::representations::{mesh::StdVertex, BuildCtx};

/// Number of reusable logical-size staging slots used by slot emission.
///
/// Parts with at most this many tiles keep the regular path, because one batch would not
/// reduce the transient allocation. Each slot holds vertices and indices, and all slots share
/// one tile of marching-cubes scratch. There is one blocking count readback per batch.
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

/// Creates the exact flat buffer for `corners` vertices.
fn exact_flat_buffer(device: &wgpu::Device, corners: u32) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("patinae.surface.exact_flat"),
        size: u64::from(corners.max(1)) * StdVertex::SIZE,
        usage: wgpu::BufferUsages::VERTEX
            | wgpu::BufferUsages::STORAGE
            | wgpu::BufferUsages::COPY_DST
            | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    })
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
        if finish_batch(
            part,
            device,
            &mut encoder,
            &ctx.pipelines.surface_index_compute,
            batch,
            &counts,
            &slots,
        ) {
            continue;
        }

        for (slot, (index, prep)) in batch.iter().enumerate() {
            let corners = counts[slot * 2];
            let unique = counts[slot * 2 + 1];
            assert!(unique <= corners);
            assert!(
                corners <= prep.mc_params.max_vertices && corners.is_multiple_of(3),
                "emitted count must be whole triangles within the logical limit"
            );
            if corners == 0 {
                continue;
            }
            let compact = exact_flat_buffer(device, unique);
            let indices = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("patinae.surface.tile.indices"),
                size: u64::from(corners.max(1)) * 4,
                usage: wgpu::BufferUsages::INDEX
                    | wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::COPY_DST
                    | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            encoder.copy_buffer_to_buffer(
                &slots[slot].vertices,
                0,
                &compact,
                0,
                u64::from(unique) * StdVertex::SIZE,
            );
            encoder.copy_buffer_to_buffer(
                &slots[slot].indices,
                0,
                &indices,
                0,
                u64::from(corners) * 4,
            );
            let draw = &mut part.chunks[*index].draw;
            draw.geometry = TileGeometry::Indexed(super::PackedSurface {
                vertices: compact,
                indices,
                index_count: corners,
            });
            draw.max_vertices = corners;
        }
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

fn finish_batch(
    part: &mut SurfacePart,
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    indexer: &crate::compute::surface_index::SurfaceIndexCompute,
    batch: &[(usize, PendingDispatch)],
    counts: &[u32],
    slots: &[IndexedSlot],
) -> bool {
    use crate::compute::surface_index::PackedSurface;
    let limits = device.limits();
    let alignment = u64::from(limits.min_storage_buffer_offset_alignment);
    let stride = StdVertex::SIZE;
    let vertex_alignment = alignment / alignment.min(8);
    let mut vertices = 0u64;
    let mut corners = 0u64;
    let mut ranges = Vec::with_capacity(batch.len());
    for (slot, (_, prep)) in batch.iter().enumerate() {
        let n = counts[slot * 2];
        let unique = counts[slot * 2 + 1];
        assert!(n <= prep.mc_params.max_vertices && n.is_multiple_of(3) && unique <= n);
        vertices = vertices.next_multiple_of(vertex_alignment);
        if vertices + u64::from(unique) > u64::from(u32::MAX)
            || corners + u64::from(n) > u64::from(u32::MAX)
            || (corners * 4) % alignment + u64::from(n) * 4 > limits.max_storage_buffer_binding_size
        {
            return false;
        }
        ranges.push(super::TileRange {
            vertex: vertices as u32,
            vertices: unique,
            index: corners as u32,
            batch: part.batches.len(),
            first: corners == 0 && n > 0,
        });
        vertices += u64::from(unique);
        corners += u64::from(n);
    }
    if corners == 0
        || vertices * stride > limits.max_buffer_size
        || corners * 4 > limits.max_buffer_size
    {
        return false;
    }
    let make = |label, size, usage| {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage: usage
                | wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    };
    let packed = PackedSurface {
        vertices: make(
            "surface.batch.vertices",
            vertices * stride,
            wgpu::BufferUsages::VERTEX,
        ),
        indices: make(
            "surface.batch.indices",
            corners * 4,
            wgpu::BufferUsages::INDEX,
        ),
        index_count: corners as u32,
    };
    for (slot, ((tile, _), range)) in batch.iter().zip(ranges).enumerate() {
        let n = counts[slot * 2];
        if n > 0 {
            indexer.rebase_tile(device, encoder, &slots[slot].indices, range.vertex, n);
            encoder.copy_buffer_to_buffer(
                &slots[slot].indices,
                0,
                &packed.indices,
                u64::from(range.index) * 4,
                u64::from(n) * 4,
            );
            encoder.copy_buffer_to_buffer(
                &slots[slot].vertices,
                0,
                &packed.vertices,
                u64::from(range.vertex) * stride,
                u64::from(range.vertices) * stride,
            );
        }
        if n != 0 {
            part.chunks[*tile].draw.geometry = TileGeometry::Batch(range);
        }
        part.chunks[*tile].draw.max_vertices = n;
    }
    part.batches.push(packed);
    true
}
