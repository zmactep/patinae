use patinae_plugin::prelude::ViewerLike;
use patinae_scene::{GpuBindGroupEntry, GpuHandle, RenderArtifactRepDescriptor};

use super::layout::{PrimitiveCounts, TriangleSourceParams};
use super::resources::{buffer_entry, direct_draw_args_buffer};

pub(super) struct InstanceArtifactRep<'a> {
    pub(super) rep: &'a RenderArtifactRepDescriptor,
    pub(super) offset: u32,
    pub(super) instance_capacity: u32,
    pub(super) geometry_binding_size: u64,
    pub(super) rep_slot: u32,
    pub(super) indirect: Option<GpuHandle>,
}

impl InstanceArtifactRep<'_> {
    pub(super) fn draw_args(
        &self,
        viewer: &mut dyn ViewerLike,
        label: &str,
    ) -> Result<GpuHandle, String> {
        match self.indirect {
            Some(buffer) => Ok(buffer),
            None => direct_draw_args_buffer(viewer, label, [0, self.instance_capacity, 0, 0]),
        }
    }
}

/// Bound index range of an indexed triangle artifact.
///
/// The bindings start at offsets rounded down to the device's storage alignment;
/// `source` carries the word offsets that address the declared range inside them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TriangleIndexBinding {
    pub(super) indices: GpuHandle,
    pub(super) offset: u64,
    pub(super) size: u64,
}

pub(super) struct TriangleArtifactRep<'a> {
    pub(super) rep: &'a RenderArtifactRepDescriptor,
    pub(super) triangle_offset: u32,
    pub(super) triangle_count: u32,
    pub(super) indirect: Option<GpuHandle>,
    pub(super) geometry_binding_offset: u64,
    pub(super) geometry_binding_size: u64,
    pub(super) index_binding: TriangleIndexBinding,
    pub(super) source: TriangleSourceParams,
    pub(super) rep_slot: u32,
    pub(super) visibility_counter_index: Option<u32>,
}

impl TriangleArtifactRep<'_> {
    pub(super) fn geometry_entry(&self, binding: u32) -> GpuBindGroupEntry {
        buffer_entry(
            binding,
            self.rep.geometry,
            self.geometry_binding_offset,
            Some(self.geometry_binding_size),
        )
    }

    pub(super) fn index_entry(&self, binding: u32) -> GpuBindGroupEntry {
        let index = self.index_binding;
        buffer_entry(binding, index.indices, index.offset, Some(index.size))
    }

    /// The shader reads only the count at word zero of the resident draw arguments.
    pub(super) fn draw_args(
        &self,
        viewer: &mut dyn ViewerLike,
        label: &str,
    ) -> Result<GpuHandle, String> {
        match self.indirect {
            Some(buffer) => Ok(buffer),
            None => direct_draw_args_buffer(viewer, label, [self.corner_count(), 1, 0, 0]),
        }
    }

    pub(super) fn corner_count(&self) -> u32 {
        self.triangle_count * 3
    }
}

pub(super) struct ArtifactPlan<'a> {
    pub(super) color_lut: GpuHandle,
    pub(super) scene_atoms: Option<GpuHandle>,
    pub(super) sphere_reps: Vec<InstanceArtifactRep<'a>>,
    pub(super) cylinder_reps: Vec<InstanceArtifactRep<'a>>,
    pub(super) capsule_reps: Vec<InstanceArtifactRep<'a>>,
    pub(super) triangle_reps: Vec<TriangleArtifactRep<'a>>,
    pub(super) counts: PrimitiveCounts,
    pub(super) surface_rep_count: u32,
    pub(super) surface_triangle_count: u32,
}

impl ArtifactPlan<'_> {
    pub(super) fn direct_triangle_count(&self) -> u32 {
        self.counts.triangles - self.surface_triangle_count
    }
}
