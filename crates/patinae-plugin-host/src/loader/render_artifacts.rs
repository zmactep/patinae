use super::*;

pub(super) fn render_artifact_buffer_usage(role: RenderArtifactBufferRole) -> GpuBufferUsage {
    match role {
        RenderArtifactBufferRole::FrameUniforms => GpuBufferUsage::UNIFORM,
        RenderArtifactBufferRole::SphereInstances
        | RenderArtifactBufferRole::StickInstances
        | RenderArtifactBufferRole::LineInstances
        | RenderArtifactBufferRole::StdVertices => {
            GpuBufferUsage::VERTEX.union(GpuBufferUsage::STORAGE)
        }
        RenderArtifactBufferRole::Indices => GpuBufferUsage::INDEX
            .union(GpuBufferUsage::STORAGE)
            .union(GpuBufferUsage::COPY_SRC),
        RenderArtifactBufferRole::IndexedIndirectDraw => GpuBufferUsage::INDIRECT
            .union(GpuBufferUsage::STORAGE)
            .union(GpuBufferUsage::COPY_SRC),
        RenderArtifactBufferRole::IndirectDraw => {
            GpuBufferUsage::INDIRECT.union(GpuBufferUsage::STORAGE)
        }
        RenderArtifactBufferRole::InstanceCount => GpuBufferUsage::STORAGE,
        RenderArtifactBufferRole::SceneAtoms
        | RenderArtifactBufferRole::SceneCoords
        | RenderArtifactBufferRole::SceneBonds
        | RenderArtifactBufferRole::SceneColorLut
        | RenderArtifactBufferRole::SceneMaskLut
        | RenderArtifactBufferRole::SceneMarkerLut
        | RenderArtifactBufferRole::SceneCsrOffsets
        | RenderArtifactBufferRole::SceneCsrIndices
        | RenderArtifactBufferRole::SceneObjectTable => GpuBufferUsage::STORAGE,
    }
}

pub(super) fn map_render_artifact_buffer_role(
    role: patinae_render::RenderArtifactBufferRole,
) -> RenderArtifactBufferRole {
    match role {
        patinae_render::RenderArtifactBufferRole::FrameUniforms => {
            RenderArtifactBufferRole::FrameUniforms
        }
        patinae_render::RenderArtifactBufferRole::SceneAtoms => {
            RenderArtifactBufferRole::SceneAtoms
        }
        patinae_render::RenderArtifactBufferRole::SceneCoords => {
            RenderArtifactBufferRole::SceneCoords
        }
        patinae_render::RenderArtifactBufferRole::SceneBonds => {
            RenderArtifactBufferRole::SceneBonds
        }
        patinae_render::RenderArtifactBufferRole::SceneColorLut => {
            RenderArtifactBufferRole::SceneColorLut
        }
        patinae_render::RenderArtifactBufferRole::SceneMaskLut => {
            RenderArtifactBufferRole::SceneMaskLut
        }
        patinae_render::RenderArtifactBufferRole::SceneMarkerLut => {
            RenderArtifactBufferRole::SceneMarkerLut
        }
        patinae_render::RenderArtifactBufferRole::SceneCsrOffsets => {
            RenderArtifactBufferRole::SceneCsrOffsets
        }
        patinae_render::RenderArtifactBufferRole::SceneCsrIndices => {
            RenderArtifactBufferRole::SceneCsrIndices
        }
        patinae_render::RenderArtifactBufferRole::SceneObjectTable => {
            RenderArtifactBufferRole::SceneObjectTable
        }
        patinae_render::RenderArtifactBufferRole::SphereInstances => {
            RenderArtifactBufferRole::SphereInstances
        }
        patinae_render::RenderArtifactBufferRole::StickInstances => {
            RenderArtifactBufferRole::StickInstances
        }
        patinae_render::RenderArtifactBufferRole::LineInstances => {
            RenderArtifactBufferRole::LineInstances
        }
        patinae_render::RenderArtifactBufferRole::Indices => RenderArtifactBufferRole::Indices,
        patinae_render::RenderArtifactBufferRole::StdVertices => {
            RenderArtifactBufferRole::StdVertices
        }
        patinae_render::RenderArtifactBufferRole::InstanceCount => {
            RenderArtifactBufferRole::InstanceCount
        }
        patinae_render::RenderArtifactBufferRole::IndexedIndirectDraw => {
            RenderArtifactBufferRole::IndexedIndirectDraw
        }
        patinae_render::RenderArtifactBufferRole::IndirectDraw => {
            RenderArtifactBufferRole::IndirectDraw
        }
    }
}

pub(super) fn map_render_artifact_draw(
    draw: patinae_render::RenderArtifactDraw,
    handle: impl Fn(usize) -> Result<GpuHandle, String>,
) -> Result<patinae_scene::RenderArtifactDraw, String> {
    use patinae_render as r;
    use patinae_scene as s;
    Ok(match draw {
        r::RenderArtifactDraw::Instances {
            topology,
            count,
            indirect,
            element_count,
            max_element_count,
        } => s::RenderArtifactDraw::Instances {
            topology: match topology {
                r::RenderArtifactInstanceTopology::Spheres => {
                    s::RenderArtifactInstanceTopology::Spheres
                }
                r::RenderArtifactInstanceTopology::Cylinders => {
                    s::RenderArtifactInstanceTopology::Cylinders
                }
                r::RenderArtifactInstanceTopology::Lines => {
                    s::RenderArtifactInstanceTopology::Lines
                }
            },
            count: count.map(&handle).transpose()?,
            indirect: indirect.map(&handle).transpose()?,
            element_count,
            max_element_count,
        },
        r::RenderArtifactDraw::IndexedMesh(range) => {
            s::RenderArtifactDraw::IndexedMesh(s::RenderArtifactIndexRange {
                indices: handle(range.index_buffer_index)?,
                first_index: range.first_index,
                index_count: match range.index_count {
                    r::RenderArtifactIndexCount::Direct(count) => {
                        s::RenderArtifactIndexCount::Direct(count)
                    }
                    r::RenderArtifactIndexCount::Indirect { buffer, capacity } => {
                        s::RenderArtifactIndexCount::Indirect {
                            buffer: handle(buffer)?,
                            capacity,
                        }
                    }
                },
                base_vertex: range.base_vertex,
                first_vertex: range.first_vertex,
                vertex_count: range.vertex_count,
                topology: match range.topology {
                    r::MeshTopology::Lines => s::MeshTopology::Lines,
                    r::MeshTopology::Triangles => s::MeshTopology::Triangles,
                },
                owners: match range.owners {
                    r::CornerOwners::PerCorner => s::CornerOwners::PerCorner,
                    r::CornerOwners::Provoking => s::CornerOwners::Provoking,
                },
            })
        }
    })
}

pub(super) fn map_render_artifact_rep_kind(kind: patinae_render::RepKind) -> RenderArtifactRepKind {
    match kind {
        patinae_render::RepKind::Sphere => RenderArtifactRepKind::Sphere,
        patinae_render::RepKind::Stick => RenderArtifactRepKind::Stick,
        patinae_render::RepKind::Line => RenderArtifactRepKind::Line,
        patinae_render::RepKind::Cartoon => RenderArtifactRepKind::Cartoon,
        patinae_render::RepKind::Ribbon => RenderArtifactRepKind::Ribbon,
        patinae_render::RepKind::Surface => RenderArtifactRepKind::Surface,
        patinae_render::RepKind::Mesh => RenderArtifactRepKind::Mesh,
        patinae_render::RepKind::Dot => RenderArtifactRepKind::Dot,
        patinae_render::RepKind::Ellipsoid => RenderArtifactRepKind::Ellipsoid,
        _ => RenderArtifactRepKind::Other,
    }
}
