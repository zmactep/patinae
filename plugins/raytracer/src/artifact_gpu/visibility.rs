use patinae_plugin::prelude::ViewerLike;
use patinae_scene::{GpuDeviceLimits, GpuHandle};

use super::layout::ArtifactVisibleTriangleParams;
use super::reps::TriangleArtifactRep;
use super::resources::{create_buffer, storage_bytes_for_device, storage_usage};
use crate::gpu::RaytraceParams;

pub(super) struct SurfaceVisibility {
    pub(super) counter_buffer: GpuHandle,
    pub(super) counter_bytes: u64,
}

pub(super) fn create_surface_visibility_counters(
    viewer: &mut dyn ViewerLike,
    counter_count: u32,
    device_limits: &GpuDeviceLimits,
) -> Result<Option<SurfaceVisibility>, String> {
    if counter_count == 0 {
        return Ok(None);
    }

    let counter_bytes = storage_bytes_for_device::<u32>(
        counter_count,
        device_limits,
        "surface visibility counters",
    )?;
    let counter_buffer = create_buffer(
        viewer,
        "ray.artifact.surface_visible_counts",
        counter_bytes,
        storage_usage(),
        None,
    )?;

    Ok(Some(SurfaceVisibility {
        counter_buffer,
        counter_bytes,
    }))
}

pub(super) fn visible_triangle_params(
    params: &RaytraceParams,
    rep: &TriangleArtifactRep<'_>,
    window: super::batch::TriangleBuildWindow,
    counter_index: u32,
    dispatch_width: u32,
) -> ArtifactVisibleTriangleParams {
    ArtifactVisibleTriangleParams {
        view_matrix: params.view_matrix,
        proj_matrix: params.proj_matrix,
        source_corner_count: rep.corner_count(),
        source_triangle_start: window.source_triangle_start,
        source_triangle_count: window.source_triangle_count,
        triangle_offset: window.triangle_offset,
        output_triangle_capacity: window.output_triangle_count,
        atom_offset: rep.rep.atom_offset,
        rep_slot: rep.rep_slot,
        transparency: rep.rep.transparency,
        dispatch_width,
        counter_index,
        _pad0: 0,
        _pad1: 0,
        source: rep.source,
    }
}
