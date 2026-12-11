//! Geometry owned by a tile, or its window in a part's shared indexed batch.

use super::{PackedSurface, SurfaceDrawChunk};
use crate::compute::triangle_expand::{IndexWindow, TriangleBuffers};
use crate::memory::{buffer_usage, GpuMemoryUsage};
use crate::representations::mesh::StdVertex;

#[derive(Clone, Copy)]
pub(super) struct TileRange {
    pub vertex: u32,
    pub vertices: u32,
    pub index: u32,
    pub batch: usize,
    pub first: bool,
}

pub(super) enum TileGeometry {
    Flat(wgpu::Buffer),
    Indexed(PackedSurface),
    Batch(TileRange),
}

impl PackedSurface {
    fn record<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        pass.set_vertex_buffer(0, self.vertices.slice(..));
        pass.set_index_buffer(self.indices.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..self.index_count, 0, 0..1);
    }

    pub(super) fn account(&self, usage: &mut GpuMemoryUsage) {
        usage.add(buffer_usage(&self.vertices));
        usage.add(buffer_usage(&self.indices));
    }
}

impl TileGeometry {
    pub(super) fn flat(&self) -> Option<&wgpu::Buffer> {
        if let Self::Flat(buffer) = self {
            Some(buffer)
        } else {
            None
        }
    }

    pub(super) fn account(&self, usage: &mut GpuMemoryUsage) {
        match self {
            Self::Flat(buffer) => usage.add(buffer_usage(buffer)),
            Self::Indexed(packed) => packed.account(usage),
            Self::Batch(_) => {}
        }
    }
}

impl SurfaceDrawChunk {
    pub(super) fn record<'a>(
        &'a self,
        batches: &'a [PackedSurface],
        pass: &mut wgpu::RenderPass<'a>,
    ) {
        match &self.draw.geometry {
            TileGeometry::Flat(buffer) => {
                pass.set_vertex_buffer(0, buffer.slice(..));
                pass.draw_indirect(&self.draw.indirect_buf, 0);
            }
            TileGeometry::Indexed(packed) => packed.record(pass),
            TileGeometry::Batch(range) if range.first => batches[range.batch].record(pass),
            TileGeometry::Batch(_) => {}
        }
    }

    pub(super) fn buffers<'a>(&'a self, batches: &'a [PackedSurface]) -> TriangleBuffers<'a> {
        let corners = self.draw.max_vertices;
        let (vertices, indexing) = match &self.draw.geometry {
            TileGeometry::Flat(buffer) => (buffer, None),
            TileGeometry::Indexed(packed) => (
                &packed.vertices,
                Some(IndexWindow {
                    buffer: &packed.indices,
                    first_index: 0,
                    first_vertex: 0,
                    vertex_count: (packed.vertices.size() / StdVertex::SIZE) as u32,
                }),
            ),
            TileGeometry::Batch(range) => {
                let packed = &batches[range.batch];
                (
                    &packed.vertices,
                    Some(IndexWindow {
                        buffer: &packed.indices,
                        first_index: range.index,
                        first_vertex: range.vertex,
                        vertex_count: range.vertices,
                    }),
                )
            }
        };
        TriangleBuffers {
            vertices,
            indexing,
            corners,
        }
    }
}
