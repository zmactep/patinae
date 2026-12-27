//! Regular surfaces draw from a GPU count. Packed batches draw once and retain
//! each tile's bounded vertex and index ranges for export.

use super::{create_counter_buffer, make_indirect_buf, SurfaceMode, SurfacePart};
use crate::memory::{buffer_usage, GpuMemoryUsage};
use crate::representations::mesh::{
    CornerOwners, IndexedDraw, MeshDraw, MeshPart, MeshTopology, StdVertex,
};

pub(super) struct PackedSurface {
    pub(super) vertices: wgpu::Buffer,
    pub(super) indices: wgpu::Buffer,
    pub(super) index_count: u32,
}

pub(super) struct SurfaceBatch {
    pub mesh: PackedSurface,
    pub tiles: Vec<IndexedDraw>,
}

pub(super) struct RegularDraw {
    pub mesh: PackedSurface,
    pub counter_buf: wgpu::Buffer,
    pub indirect_buf: wgpu::Buffer,
    max_indices: u32,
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

    fn bind<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        pass.set_vertex_buffer(0, self.vertices.slice(..));
        pass.set_index_buffer(self.indices.slice(..), wgpu::IndexFormat::Uint32);
    }

    fn part<'a>(&'a self, topology: MeshTopology, draw: MeshDraw<'a>) -> MeshPart<'a> {
        MeshPart {
            topology,
            vertices: &self.vertices,
            indices: &self.indices,
            owners: match topology {
                MeshTopology::Triangles => CornerOwners::Provoking,
                MeshTopology::Lines => CornerOwners::PerCorner,
            },
            draw,
        }
    }

    pub(super) fn account(&self, usage: &mut GpuMemoryUsage) {
        usage.add(buffer_usage(&self.vertices));
        usage.add(buffer_usage(&self.indices));
    }
}

impl SurfacePart {
    /// Also used when the exact pass was skipped or reported overflow.
    pub(super) fn prepare_regular(&mut self, device: &wgpu::Device, mode: SurfaceMode) {
        self.slot_emission = false;
        self.batches.clear();
        self.draws.truncate(self.pending.len());
        for (index, prep) in self.pending.iter().enumerate() {
            let max_indices = prep.mc_params.max_indices;
            if let Some(draw) = self.draws.get_mut(index) {
                if draw.mesh.index_count < max_indices {
                    draw.mesh =
                        PackedSurface::new(device, mode.vertex_capacity(max_indices), max_indices);
                }
                draw.max_indices = max_indices;
            } else {
                self.draws.push(RegularDraw {
                    mesh: PackedSurface::new(
                        device,
                        mode.vertex_capacity(max_indices),
                        max_indices,
                    ),
                    counter_buf: create_counter_buffer(device),
                    indirect_buf: make_indirect_buf(device),
                    max_indices,
                });
            }
        }
    }

    pub(super) fn record<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        for batch in &self.batches {
            batch.mesh.bind(pass);
            pass.draw_indexed(0..batch.mesh.index_count, 0, 0..1);
        }
        for draw in &self.draws {
            draw.mesh.bind(pass);
            pass.draw_indexed_indirect(&draw.indirect_buf, 0);
        }
    }

    pub(super) fn mesh_parts(&self, topology: MeshTopology) -> impl Iterator<Item = MeshPart<'_>> {
        let tiled = self.batches.iter().flat_map(move |batch| {
            batch
                .tiles
                .iter()
                .map(move |&range| batch.mesh.part(topology, MeshDraw::Direct(range)))
        });
        let regular = self.draws.iter().map(move |draw| {
            draw.mesh.part(
                topology,
                MeshDraw::Indirect {
                    buffer: &draw.indirect_buf,
                    range: IndexedDraw {
                        first_index: 0,
                        index_count: draw.max_indices,
                        base_vertex: 0,
                        first_vertex: 0,
                        vertex_count: (draw.mesh.vertices.size() / StdVertex::SIZE) as u32,
                    },
                },
            )
        });
        tiled.chain(regular)
    }
}
