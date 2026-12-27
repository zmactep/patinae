use patinae_plugin::prelude::ViewerLike;
use patinae_scene::GpuDeviceLimits;

use super::batch::TriangleBuildWindow;
use super::dispatch::{self, RayOutputLayout};
use super::layout::{
    ArtifactTriangle, BvhBuildInput, BvhShape, FinalizeStreamingMetadataParams, PrimitiveCounts,
    RaytraceDispatchInput, MAX_ENCODED_PRIMITIVE_INDEX,
};
use super::reps::ArtifactPlan;
use super::resources::{self, storage_bytes_for_device};
use super::{batch, bvh, metadata, visibility, RaytraceArtifactOutput};
use crate::bvh::BvhNode;
use crate::gpu::RaytraceParams;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ArtifactRayPlan {
    SingleGlobal,
    StreamingFallback,
}

struct StreamingChunkShape {
    counts: PrimitiveCounts,
    primitive_capacity: u32,
    bvh: BvhShape,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StreamingTriangleBudget {
    direct_triangle_count: u32,
    skipped_direct_triangle_count: u32,
    visible_triangle_capacity: u32,
    include_direct_triangles: bool,
}

pub(super) fn choose_artifact_ray_plan(
    plan: &ArtifactPlan<'_>,
    limits: &GpuDeviceLimits,
) -> ArtifactRayPlan {
    if storage_bytes_for_device::<ArtifactTriangle>(
        plan.counts.triangles,
        limits,
        "ray artifact triangles",
    )
    .is_ok()
    {
        ArtifactRayPlan::SingleGlobal
    } else {
        ArtifactRayPlan::StreamingFallback
    }
}

fn choose_streaming_chunk_shape(
    plan: &ArtifactPlan<'_>,
    limits: &GpuDeviceLimits,
    max_dispatch_dimension: u32,
) -> Result<StreamingChunkShape, String> {
    if plan.counts.triangles == 0 {
        return Err("streaming ray fallback requires triangle artifacts".to_string());
    }

    let storage_limit = limits
        .max_buffer_size
        .min(limits.max_storage_buffer_binding_size);
    let max_by_triangle_bytes =
        (storage_limit / std::mem::size_of::<ArtifactTriangle>() as u64).max(1);
    let mut candidate = u32::try_from(max_by_triangle_bytes.min(u64::from(u32::MAX)))
        .unwrap_or(u32::MAX)
        .clamp(1, MAX_ENCODED_PRIMITIVE_INDEX);

    while candidate > 0 {
        let counts = PrimitiveCounts {
            triangles: candidate,
            ..plan.counts
        };
        let primitive_capacity = counts.primitive_count()?;
        if storage_bytes_for_device::<ArtifactTriangle>(
            candidate,
            limits,
            "streaming ray triangle chunk",
        )
        .is_ok()
        {
            let shape = bvh::bvh_shape_for(primitive_capacity)?;
            let bvh_nodes_ok = storage_bytes_for_device::<BvhNode>(
                shape.node_count,
                limits,
                "streaming ray BVH nodes",
            )
            .is_ok();
            let bvh_indices_ok = storage_bytes_for_device::<u32>(
                primitive_capacity,
                limits,
                "streaming ray BVH indices",
            )
            .is_ok();
            let dispatch_ok = dispatch::dispatch_grid_for(shape.leaf_slots, max_dispatch_dimension)
                .is_ok()
                && dispatch::dispatch_grid_for(candidate, max_dispatch_dimension).is_ok();
            if bvh_nodes_ok && bvh_indices_ok && dispatch_ok {
                return Ok(StreamingChunkShape {
                    counts,
                    primitive_capacity,
                    bvh: shape,
                });
            }
        }
        candidate /= 2;
    }

    Err(format!(
        "streaming ray fallback cannot allocate a one-triangle chunk below GPU storage buffer limit {storage_limit}"
    ))
}

pub(super) fn raytrace_streamed_artifacts(
    viewer: &mut dyn ViewerLike,
    plan: &ArtifactPlan<'_>,
    device_limits: &GpuDeviceLimits,
    params: &RaytraceParams,
    output_layout: RayOutputLayout,
) -> Result<RaytraceArtifactOutput, String> {
    let max_dispatch_dimension = device_limits.max_compute_workgroups_per_dimension;
    let chunk_shape = choose_streaming_chunk_shape(plan, device_limits, max_dispatch_dimension)?;
    let mut batch_commands = Vec::new();

    let triangle_capacity = chunk_shape.counts.triangles;
    let triangle_budget = streaming_triangle_budget(plan, triangle_capacity)?;
    let primitive_buffers =
        resources::create_primitive_buffers(viewer, chunk_shape.counts, device_limits)?;
    super::set_profile_scope(&mut batch_commands, super::PROFILE_SCOPE_PRIMITIVE_BUILD);
    batch::build_instances(
        viewer,
        plan,
        primitive_buffers,
        max_dispatch_dimension,
        &mut batch_commands,
    )?;
    let bvh_buffers = resources::create_bvh_buffers(
        viewer,
        chunk_shape.bvh.node_count,
        chunk_shape.primitive_capacity,
        device_limits,
    )?;
    // All surface windows append to the same output range and share counter zero.
    let visibility = visibility::create_surface_visibility_counters(
        viewer,
        plan.surface_rep_count.min(1),
        device_limits,
    )?;
    if triangle_budget.skipped_direct_triangle_count > 0 {
        log::warn!(
            "native GPU artifact streaming fallback skipped {} direct triangles to reserve reusable triangle capacity for visible surfaces",
            triangle_budget.skipped_direct_triangle_count
        );
    }
    let active_counts = PrimitiveCounts {
        triangles: triangle_budget.direct_triangle_count,
        ..plan.counts
    };
    let primitive_metadata = metadata::create_primitive_metadata(
        viewer,
        "ray.artifact.streaming.primitive_metadata",
        active_counts,
        triangle_capacity,
        device_limits,
    )?;
    let mut direct_offset = 0_u32;
    let mut surface_window_count = 0_u32;
    let mut triangles = batch::TriangleBuilder::new(
        plan,
        primitive_buffers.triangles,
        visibility.as_ref(),
        params,
        max_dispatch_dimension,
    );
    for rep in &plan.triangle_reps {
        if rep.visibility_counter_index.is_none() {
            if !triangle_budget.include_direct_triangles {
                continue;
            }
            triangles.record(
                viewer,
                rep,
                TriangleBuildWindow::full(rep, direct_offset),
                &mut batch_commands,
            )?;
            direct_offset = direct_offset
                .checked_add(rep.triangle_count)
                .ok_or_else(|| "streaming ray direct triangle offset overflow".to_string())?;
            continue;
        }

        let mut source_start = 0_u32;
        let source_total = rep.triangle_count;
        while source_start < source_total {
            let remaining = source_total - source_start;
            let source_count = remaining.min(triangle_capacity);
            triangles.record(
                viewer,
                rep,
                TriangleBuildWindow {
                    source_triangle_start: source_start,
                    source_triangle_count: source_count,
                    triangle_offset: triangle_budget.direct_triangle_count,
                    output_triangle_count: triangle_budget.visible_triangle_capacity,
                    counter_index: Some(0),
                },
                &mut batch_commands,
            )?;
            source_start = source_start
                .checked_add(source_count)
                .ok_or_else(|| "streaming ray source window overflow".to_string())?;
            surface_window_count = surface_window_count
                .checked_add(1)
                .ok_or_else(|| "streaming ray source window count overflow".to_string())?;
        }
    }

    let leaf_dispatch_args = if let Some(visibility) = &visibility {
        let leaf_dispatch_args = metadata::create_dispatch_indirect_args(
            viewer,
            "ray.artifact.streaming.bvh_leaf_dispatch_args",
        )?;
        metadata::finalize_streaming_metadata(
            viewer,
            metadata::FinalizeStreamingMetadataInput {
                metadata: primitive_metadata,
                visible_counter: visibility.counter_buffer,
                visible_counter_bytes: visibility.counter_bytes,
                leaf_dispatch_args,
                params: FinalizeStreamingMetadataParams {
                    direct_triangle_count: triangle_budget.direct_triangle_count,
                    visible_triangle_capacity: triangle_budget.visible_triangle_capacity,
                    counter_index: 0,
                    bvh_leaf_size: super::layout::BVH_LEAF_SIZE,
                    max_workgroups_per_dimension: max_dispatch_dimension,
                    _pad0: 0,
                    _pad1: 0,
                    _pad2: 0,
                },
                max_dispatch_dimension,
            },
            &mut batch_commands,
        )?;
        Some(leaf_dispatch_args)
    } else {
        None
    };

    bvh::build_bvh(
        viewer,
        BvhBuildInput {
            primitives: primitive_buffers,
            bvh: bvh_buffers,
            metadata: primitive_metadata,
            leaf_dispatch_args,
            shape: &chunk_shape.bvh,
            max_dispatch_dimension,
        },
        &mut batch_commands,
    )?;
    let mut profile_lines = Vec::new();
    super::push_profile_line(
        &mut profile_lines,
        format!(
            "patinae.rt_profile plugin.artifact_path=streaming_fallback_active_counts bvh_leaf_dispatch={} plugin.streaming_compact_prepare_commands={} surface_reps={} surface_windows={} direct_source_triangles={} surface_source_triangles={} direct_triangles={} visible_triangle_capacity={} chunk_triangle_capacity={} primitive_capacity={} bvh_nodes={}",
            if leaf_dispatch_args.is_some() {
                "indirect_active"
            } else {
                "direct_capacity"
            },
            batch_commands.len(),
            plan.surface_rep_count,
            surface_window_count,
            plan.direct_triangle_count(),
            plan.surface_triangle_count,
            triangle_budget.direct_triangle_count,
            triangle_budget.visible_triangle_capacity,
            triangle_capacity,
            chunk_shape.primitive_capacity,
            chunk_shape.bvh.node_count
        ),
    );

    match dispatch::dispatch_raytrace(
        viewer,
        RaytraceDispatchInput {
            params,
            primitives: primitive_buffers,
            bvh: bvh_buffers,
            counts: chunk_shape.counts,
            metadata: primitive_metadata,
            bvh_node_count: chunk_shape.bvh.node_count,
            max_dispatch_dimension,
        },
        &mut batch_commands,
        output_layout,
    )? {
        dispatch::RaytraceDispatchOutput::CpuImage {
            data,
            profile_lines: mut dispatch_profile_lines,
        } => {
            profile_lines.append(&mut dispatch_profile_lines);
            Ok(RaytraceArtifactOutput::CpuImage {
                data,
                profile_lines,
            })
        }
        dispatch::RaytraceDispatchOutput::ViewportGpu {
            profile_lines: mut dispatch_profile_lines,
        } => {
            profile_lines.append(&mut dispatch_profile_lines);
            Ok(RaytraceArtifactOutput::ViewportGpu { profile_lines })
        }
    }
}

fn streaming_triangle_budget(
    plan: &ArtifactPlan<'_>,
    triangle_capacity: u32,
) -> Result<StreamingTriangleBudget, String> {
    let requested_direct_triangle_count = plan.direct_triangle_count();
    let has_visible_surfaces = plan.surface_rep_count > 0;
    let include_direct_triangles =
        !has_visible_surfaces || requested_direct_triangle_count < triangle_capacity;
    if requested_direct_triangle_count > triangle_capacity && !has_visible_surfaces {
        return Err(format!(
            "streaming ray fallback has {} direct triangles, exceeding reusable triangle capacity {}",
            requested_direct_triangle_count, triangle_capacity
        ));
    }
    let direct_triangle_count = if include_direct_triangles {
        requested_direct_triangle_count
    } else {
        0
    };
    let visible_triangle_capacity = triangle_capacity
        .checked_sub(direct_triangle_count)
        .ok_or_else(|| "streaming ray visible triangle capacity underflow".to_string())?;
    if visible_triangle_capacity == 0 && has_visible_surfaces {
        return Err(
            "streaming ray fallback has no remaining triangle capacity for visible surfaces"
                .to_string(),
        );
    }
    Ok(StreamingTriangleBudget {
        direct_triangle_count,
        skipped_direct_triangle_count: requested_direct_triangle_count - direct_triangle_count,
        visible_triangle_capacity,
        include_direct_triangles,
    })
}

#[cfg(test)]
use super::layout::{COLOR_LUT_STRIDE, STD_VERTEX_STRIDE};

#[cfg(test)]
use patinae_scene::{
    CornerOwners, MeshTopology, RenderArtifactBufferDescriptor, RenderArtifactBufferRole,
    RenderArtifactDraw, RenderArtifactIndexCount, RenderArtifactIndexRange,
    RenderArtifactRepDescriptor, RenderArtifactRepKind, RenderArtifactSnapshotDescriptor,
};

#[cfg(test)]
use super::{fixture_limits, handle, plan, scene_atoms_descriptor};

#[test]
fn planner_selects_streaming_fallback_for_reported_3j3q_surface_capacity() {
    let source_triangles = 143_029_960_u64;
    let source_vertices = source_triangles * 3;
    let limits = fixture_limits(4_294_967_296, 2_147_483_647);
    let snapshot = RenderArtifactSnapshotDescriptor {
        snapshot_id: 1,
        layout_version: patinae_render::RENDER_ARTIFACT_LAYOUT_VERSION,
        scene_generation: 7,
        scene_bounds_min: [0.0, 0.0, 0.0],
        scene_bounds_max: [1.0, 1.0, 1.0],
        cull_pass_initialized: true,
        device_limits: limits,
        buffers: vec![
            RenderArtifactBufferDescriptor {
                handle: handle(10),
                role: RenderArtifactBufferRole::SceneColorLut,
                size: 64,
                stride: COLOR_LUT_STRIDE,
                element_count: 1,
            },
            scene_atoms_descriptor(90, 16),
            RenderArtifactBufferDescriptor {
                handle: handle(11),
                role: RenderArtifactBufferRole::StdVertices,
                size: source_triangles / 2 * STD_VERTEX_STRIDE,
                stride: STD_VERTEX_STRIDE,
                element_count: source_triangles / 2,
            },
            super::index_descriptor(111, source_vertices),
            super::indexed_args_descriptor(12),
        ],
        reps: vec![RenderArtifactRepDescriptor {
            object_id: 1,
            rep_kind: RenderArtifactRepKind::Surface,
            geometry: handle(11),
            draw: RenderArtifactDraw::IndexedMesh(RenderArtifactIndexRange {
                topology: MeshTopology::Triangles,
                indices: handle(111),
                first_index: 0,
                first_vertex: 0,
                base_vertex: 0,
                vertex_count: (source_triangles / 2) as u32,
                index_count: RenderArtifactIndexCount::Indirect {
                    buffer: handle(12),
                    capacity: (source_vertices) as u32,
                },
                owners: CornerOwners::Provoking,
            }),
            atom_offset: 5,
            atom_count: 8,
            material_rgba: [0.5, 0.5, 0.5, 1.0],
            transparency: 0.5,
        }],
    };
    let plan = plan::plan_artifact_primitives(&snapshot).expect("plan");

    assert_eq!(plan.counts.triangles, source_triangles as u32);
    assert_eq!(
        choose_artifact_ray_plan(&plan, &limits),
        ArtifactRayPlan::StreamingFallback
    );
    let shape =
        choose_streaming_chunk_shape(&plan, &limits, limits.max_compute_workgroups_per_dimension)
            .expect("streaming chunk shape");

    assert!(shape.counts.triangles < plan.counts.triangles);
    assert!(
        u64::from(shape.counts.triangles) * std::mem::size_of::<ArtifactTriangle>() as u64
            <= limits.max_storage_buffer_binding_size
    );
}

#[cfg(test)]
fn mixed_triangle_snapshot(
    direct_triangles: u64,
    surface_triangles: u64,
) -> RenderArtifactSnapshotDescriptor {
    let limits = fixture_limits(4_294_967_296, 2_147_483_647);
    RenderArtifactSnapshotDescriptor {
        snapshot_id: 1,
        layout_version: patinae_render::RENDER_ARTIFACT_LAYOUT_VERSION,
        scene_generation: 7,
        scene_bounds_min: [0.0, 0.0, 0.0],
        scene_bounds_max: [1.0, 1.0, 1.0],
        cull_pass_initialized: true,
        device_limits: limits,
        buffers: vec![
            RenderArtifactBufferDescriptor {
                handle: handle(10),
                role: RenderArtifactBufferRole::SceneColorLut,
                size: 64,
                stride: COLOR_LUT_STRIDE,
                element_count: 1,
            },
            scene_atoms_descriptor(90, 16),
            RenderArtifactBufferDescriptor {
                handle: handle(11),
                role: RenderArtifactBufferRole::StdVertices,
                size: direct_triangles * 3 * STD_VERTEX_STRIDE,
                stride: STD_VERTEX_STRIDE,
                element_count: direct_triangles * 3,
            },
            RenderArtifactBufferDescriptor {
                handle: handle(12),
                role: RenderArtifactBufferRole::StdVertices,
                size: surface_triangles * 3 * STD_VERTEX_STRIDE,
                stride: STD_VERTEX_STRIDE,
                element_count: surface_triangles * 3,
            },
            super::index_descriptor(111, direct_triangles * 3),
            super::index_descriptor(112, surface_triangles * 3),
            super::indexed_args_descriptor(13),
        ],
        reps: vec![
            RenderArtifactRepDescriptor {
                object_id: 1,
                rep_kind: RenderArtifactRepKind::Cartoon,
                geometry: handle(11),
                draw: RenderArtifactDraw::IndexedMesh(RenderArtifactIndexRange {
                    topology: MeshTopology::Triangles,
                    indices: handle(111),
                    first_index: 0,
                    first_vertex: 0,
                    base_vertex: 0,
                    vertex_count: (direct_triangles * 3) as u32,
                    index_count: RenderArtifactIndexCount::Direct((direct_triangles * 3) as u32),
                    owners: CornerOwners::PerCorner,
                }),
                atom_offset: 5,
                atom_count: 8,
                material_rgba: [0.5, 0.5, 0.5, 1.0],
                transparency: 0.0,
            },
            RenderArtifactRepDescriptor {
                object_id: 1,
                rep_kind: RenderArtifactRepKind::Surface,
                geometry: handle(12),
                draw: RenderArtifactDraw::IndexedMesh(RenderArtifactIndexRange {
                    topology: MeshTopology::Triangles,
                    indices: handle(112),
                    first_index: 0,
                    first_vertex: 0,
                    base_vertex: 0,
                    vertex_count: (surface_triangles * 3) as u32,
                    index_count: RenderArtifactIndexCount::Indirect {
                        buffer: handle(13),
                        capacity: (surface_triangles * 3) as u32,
                    },
                    owners: CornerOwners::Provoking,
                }),
                atom_offset: 5,
                atom_count: 8,
                material_rgba: [0.5, 0.5, 0.5, 1.0],
                transparency: 0.5,
            },
        ],
    }
}

#[test]
fn streaming_chunk_uses_storage_limit_not_largest_source_rep() {
    let direct_triangles = 64;
    let snapshot = mixed_triangle_snapshot(direct_triangles, 64);
    let limits = snapshot.device_limits;
    let plan = plan::plan_artifact_primitives(&snapshot).expect("plan");

    let shape =
        choose_streaming_chunk_shape(&plan, &limits, limits.max_compute_workgroups_per_dimension)
            .expect("streaming chunk shape");
    let budget = streaming_triangle_budget(&plan, shape.counts.triangles).expect("budget");

    assert!(shape.counts.triangles > direct_triangles as u32);
    assert!(budget.include_direct_triangles);
    assert!(budget.visible_triangle_capacity > 0);
}

#[test]
fn streaming_budget_reserves_surface_capacity_when_direct_fills_chunk() {
    let direct_triangles = 64;
    let snapshot = mixed_triangle_snapshot(direct_triangles, 64);
    let plan = plan::plan_artifact_primitives(&snapshot).expect("plan");

    let budget =
        streaming_triangle_budget(&plan, direct_triangles as u32).expect("surface-first budget");

    assert!(!budget.include_direct_triangles);
    assert_eq!(budget.direct_triangle_count, 0);
    assert_eq!(
        budget.skipped_direct_triangle_count,
        direct_triangles as u32
    );
    assert_eq!(budget.visible_triangle_capacity, direct_triangles as u32);
}
