//! Geometry owned by a tile, or its window in a part's shared indexed batch.

use super::SurfaceDrawChunk;
use crate::memory::{buffer_usage, GpuMemoryUsage};
use crate::representations::mesh::{
    CornerOwners, IndexWindow, MeshDraw, MeshPart, MeshTopology, StdVertex,
};

pub(super) struct PackedSurface {
    pub(super) vertices: wgpu::Buffer,
    pub(super) indices: wgpu::Buffer,
    index_count: u32,
}

#[derive(Clone, Copy)]
pub(super) struct TileRange {
    pub vertex: u32,
    pub vertices: u32,
    pub index: u32,
    pub batch: usize,
}

pub(super) enum TileGeometry {
    Flat(wgpu::Buffer),
    Batch(TileRange),
}

impl PackedSurface {
    pub(super) fn new(device: &wgpu::Device, vertices: u32, corners: u32) -> Self {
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
        Self {
            vertices: make(
                "surface.batch.vertices",
                u64::from(vertices) * StdVertex::SIZE,
                wgpu::BufferUsages::VERTEX,
            ),
            indices: make(
                "surface.batch.indices",
                u64::from(corners) * 4,
                wgpu::BufferUsages::INDEX,
            ),
            index_count: corners,
        }
    }

    pub(super) fn triangle_count(&self) -> u64 {
        u64::from(self.index_count / 3)
    }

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
        if let Some(buffer) = self.flat() {
            usage.add(buffer_usage(buffer));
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
            TileGeometry::Batch(range) if range.index == 0 => batches[range.batch].record(pass),
            TileGeometry::Batch(_) => {}
        }
    }

    pub(super) fn buffers<'a>(
        &'a self,
        batches: &'a [PackedSurface],
        topology: MeshTopology,
    ) -> MeshPart<'a> {
        match &self.draw.geometry {
            TileGeometry::Flat(vertices) => MeshPart {
                topology,
                vertices,
                draw: MeshDraw::Indirect {
                    buffer: &self.draw.indirect_buf,
                    capacity: self.draw.max_vertices,
                },
            },
            TileGeometry::Batch(range) => {
                let packed = &batches[range.batch];
                MeshPart {
                    topology,
                    vertices: &packed.vertices,
                    draw: MeshDraw::Direct {
                        count: self.draw.max_vertices,
                        indexing: Some(IndexWindow {
                            buffer: &packed.indices,
                            first_index: range.index,
                            first_vertex: range.vertex,
                            vertex_count: range.vertices,
                            owners: CornerOwners::Provoking,
                        }),
                    },
                }
            }
        }
    }
}
