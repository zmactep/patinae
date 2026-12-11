//! Builds neutral renderer artifact snapshots for plugins.
//!
//! This layer maps renderer representation buffers into role-tagged artifact
//! descriptors without adding plugin-specific concepts. It synchronizes the
//! renderer first, exposes shared scene-store buffers when present, then lists
//! visible representation buffers with enough metadata for a plugin to decide
//! whether it understands each layout.
//!
//! Instance and flat surface draws may expose GPU count or indirect buffers.
//! Indexed surfaces, cartoons and ribbons expose their resident vertex and
//! index buffers with direct corner counts. Mesh wireframes expose line lists.

use std::collections::HashMap;

use super::state::*;
use crate::picking::RepKind;
use crate::render_artifacts::{
    RenderArtifactBufferRef, RenderArtifactBufferRole, RenderArtifactPrimitiveTopology,
    RenderArtifactRep, RenderArtifactSnapshot, RENDER_ARTIFACT_LAYOUT_VERSION,
};
use crate::render_input::{ColorLutEntry, RenderInput};
use crate::representations::cartoon::CartoonRep;
use crate::representations::line::LineRep;
use crate::representations::mesh::StdVertex;
use crate::representations::sphere::{SphereInstance, SphereRep};
use crate::representations::stick::{StickInstance, StickRep};
use crate::representations::surface::SurfaceRep;
use crate::scene_store::{AtomGpu, BondGpu, ObjectEntry};

impl RenderState {
    /// Snapshot renderer-owned GPU artifacts for command-scoped plugin use.
    ///
    /// The snapshot holds renderer buffers and command-scoped triangle-list views. Hosts turn
    /// these refs into command-scoped opaque handles and expire them before
    /// the next mutable renderer operation. The returned roles and strides are
    /// the renderer/plugin ABI; representation-specific shader bindings and
    /// pipeline details stay private to `patinae-render`.
    /// Inputs must be explicit: hosts must require materialization before
    /// exporting instanced objects through this artifact ABI.
    ///
    /// # Errors
    /// Returns a resource size error rather than exporting a partially synced scene.
    pub fn render_artifact_snapshot<'a>(
        &'a mut self,
        input: &RenderInput<'_>,
        frame: &crate::FrameUniforms,
    ) -> Result<RenderArtifactSnapshot<'a>, crate::BufferSizeError> {
        self.sync(input)?;
        self.uniforms = *frame;
        self.ctx.upload_frame(frame);
        let mut encoder = self
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("patinae.artifacts.prepare"),
            });
        self.prepare_visible_geometry(&mut encoder, frame);
        self.ctx.queue.submit([encoder.finish()]);

        let mut buffers = Vec::new();
        let mut reps = Vec::new();
        let mut mesh_buffers = HashMap::new();
        let object_metadata = object_metadata(input, self);
        let (scene_bounds_min, scene_bounds_max) = scene_bounds_min_max(self);
        push_scene_store_buffers(self, &mut buffers);

        for &(object_id, rep_kind) in &self.scene.draw_order {
            let Some(entry) = self.scene.reps.get(&(object_id, rep_kind)) else {
                continue;
            };
            match rep_kind {
                RepKind::Sphere => {
                    let Some(rep) = entry.rep.as_any().downcast_ref::<SphereRep>() else {
                        continue;
                    };
                    push_instance_rep(
                        InstanceArtifactSource {
                            object_id,
                            rep_kind,
                            topology: RenderArtifactPrimitiveTopology::SphereInstances,
                            geometry_role: RenderArtifactBufferRole::SphereInstances,
                            stride: SphereInstance::SIZE,
                            exported: rep.export_instances(),
                            metadata: object_metadata.get(&object_id).copied().unwrap_or_default(),
                        },
                        InstanceArtifactSink {
                            buffers: &mut buffers,
                            reps: &mut reps,
                        },
                    );
                }
                RepKind::Stick => {
                    let Some(rep) = entry.rep.as_any().downcast_ref::<StickRep>() else {
                        continue;
                    };
                    push_instance_rep(
                        InstanceArtifactSource {
                            object_id,
                            rep_kind,
                            topology: RenderArtifactPrimitiveTopology::CylinderInstances,
                            geometry_role: RenderArtifactBufferRole::StickInstances,
                            stride: StickInstance::SIZE,
                            exported: rep.export_instances(),
                            metadata: object_metadata.get(&object_id).copied().unwrap_or_default(),
                        },
                        InstanceArtifactSink {
                            buffers: &mut buffers,
                            reps: &mut reps,
                        },
                    );
                }
                RepKind::Line => {
                    let Some(rep) = entry.rep.as_any().downcast_ref::<LineRep>() else {
                        continue;
                    };
                    push_instance_rep(
                        InstanceArtifactSource {
                            object_id,
                            rep_kind,
                            topology: RenderArtifactPrimitiveTopology::LineInstances,
                            geometry_role: RenderArtifactBufferRole::LineInstances,
                            stride: crate::representations::line::LineInstance::SIZE,
                            exported: rep.export_instances(),
                            metadata: object_metadata.get(&object_id).copied().unwrap_or_default(),
                        },
                        InstanceArtifactSink {
                            buffers: &mut buffers,
                            reps: &mut reps,
                        },
                    );
                }
                RepKind::Cartoon | RepKind::Ribbon | RepKind::Surface | RepKind::Mesh => {
                    let metadata = object_metadata.get(&object_id).copied().unwrap_or_default();
                    let mut push =
                        |mesh: crate::compute::triangle_expand::TriangleBuffers<'a>,
                         indirect: Option<&'a wgpu::Buffer>| {
                            let mut intern = |buffer, role, stride| {
                                // Each tile borrows the same buffer field of its resident batch.
                                let key = std::ptr::from_ref(buffer);
                                *mesh_buffers.entry(key).or_insert_with(|| {
                                    push_buffer(
                                        &mut buffers,
                                        role,
                                        buffer,
                                        stride,
                                        buffer.size() / stride,
                                    )
                                })
                            };
                            let geometry_buffer_index = intern(
                                mesh.vertices,
                                RenderArtifactBufferRole::StdVertices,
                                StdVertex::SIZE,
                            );
                            let indexing =
                                mesh.indexing.map(|range| crate::RenderArtifactIndexRange {
                                    index_buffer_index: intern(
                                        range.buffer,
                                        RenderArtifactBufferRole::TriangleIndices,
                                        4,
                                    ),
                                    first_index: range.first_index,
                                    first_vertex: range.first_vertex,
                                    vertex_count: range.vertex_count,
                                });
                            let indirect_buffer_index = indirect.map(|buffer| {
                                push_buffer(
                                    &mut buffers,
                                    RenderArtifactBufferRole::IndirectDraw,
                                    buffer,
                                    16,
                                    1,
                                )
                            });
                            reps.push(RenderArtifactRep {
                                object_id,
                                rep_kind,
                                topology: if rep_kind == RepKind::Mesh {
                                    RenderArtifactPrimitiveTopology::LineList
                                } else {
                                    RenderArtifactPrimitiveTopology::TriangleList
                                },
                                geometry_buffer_index,
                                indexing,
                                count_buffer_index: None,
                                indirect_buffer_index,
                                element_count: if indirect_buffer_index.is_some() {
                                    0
                                } else {
                                    u64::from(mesh.corners)
                                },
                                max_element_count: u64::from(mesh.corners),
                                atom_offset: metadata.atom_offset,
                                atom_count: metadata.atom_count,
                                material_rgba: metadata.material_rgba,
                                transparency: metadata.transparency_for(rep_kind),
                            });
                        };
                    if let Some(rep) = entry.rep.as_any().downcast_ref::<SurfaceRep>() {
                        for (mesh, indirect) in rep.geometry_parts() {
                            push(mesh, mesh.indexing.is_none().then_some(indirect));
                        }
                    } else if let Some(mesh) = entry
                        .rep
                        .as_any()
                        .downcast_ref::<CartoonRep>()
                        .and_then(CartoonRep::artifact_triangles)
                    {
                        push(mesh, None);
                    }
                }
                _ => {}
            }
        }

        Ok(RenderArtifactSnapshot {
            layout_version: RENDER_ARTIFACT_LAYOUT_VERSION,
            scene_generation: 0,
            scene_bounds_min,
            scene_bounds_max,
            cull_pass_initialized: self.scene.cull_pass_initialized,
            buffers,
            reps,
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct ArtifactObjectMetadata {
    atom_offset: u32,
    atom_count: u32,
    material_rgba: [f32; 4],
    sphere_transparency: f32,
    stick_transparency: f32,
    line_transparency: f32,
    cartoon_transparency: f32,
    surface_transparency: f32,
    mesh_transparency: f32,
    ellipsoid_transparency: f32,
}

impl Default for ArtifactObjectMetadata {
    fn default() -> Self {
        Self {
            atom_offset: 0,
            atom_count: 0,
            material_rgba: [0.55, 0.85, 0.95, 1.0],
            sphere_transparency: 0.0,
            stick_transparency: 0.0,
            line_transparency: 0.0,
            cartoon_transparency: 0.0,
            surface_transparency: 0.0,
            mesh_transparency: 0.0,
            ellipsoid_transparency: 0.0,
        }
    }
}

impl ArtifactObjectMetadata {
    fn transparency_for(self, rep_kind: RepKind) -> f32 {
        match rep_kind {
            RepKind::Sphere => self.sphere_transparency,
            RepKind::Stick => self.stick_transparency,
            RepKind::Line => self.line_transparency,
            RepKind::Cartoon | RepKind::Ribbon => self.cartoon_transparency,
            RepKind::Surface => self.surface_transparency,
            RepKind::Mesh => self.mesh_transparency,
            RepKind::Ellipsoid => self.ellipsoid_transparency,
            _ => 0.0,
        }
    }
}

fn object_metadata(
    input: &RenderInput<'_>,
    state: &RenderState,
) -> HashMap<u32, ArtifactObjectMetadata> {
    let mut out = HashMap::with_capacity(input.objects.len());
    for object in input.objects {
        let mut metadata = ArtifactObjectMetadata::default();
        if let Some(slot) = state.scene.scene_store.slot(object.object_id) {
            metadata.atom_offset = slot.atom_offset;
            metadata.atom_count = slot.atom_count;
            if slot.atom_count > 0 {
                metadata.material_rgba =
                    state.scene.scene_store.color_lut.cpu()[slot.atom_offset as usize].base;
            }
        }
        let settings = object.object_settings.as_ref().unwrap_or(input.settings);
        metadata.sphere_transparency = settings.sphere.transparency;
        metadata.stick_transparency = settings.stick.transparency;
        metadata.line_transparency = 0.0;
        metadata.cartoon_transparency = settings.cartoon.transparency;
        metadata.surface_transparency = settings.surface.transparency;
        metadata.mesh_transparency = settings.mesh.transparency;
        metadata.ellipsoid_transparency = settings.ellipsoid.transparency;
        out.insert(object.object_id.0, metadata);
    }
    out
}

fn scene_bounds_min_max(state: &RenderState) -> ([f32; 3], [f32; 3]) {
    if let Some(bounds) = state.scene.scene_bounds {
        let r = bounds.radius;
        let c = bounds.center;
        (
            [c[0] - r, c[1] - r, c[2] - r],
            [c[0] + r, c[1] + r, c[2] + r],
        )
    } else {
        ([0.0, 0.0, 0.0], [0.0, 0.0, 0.0])
    }
}

fn push_scene_store_buffers<'a>(
    state: &'a RenderState,
    buffers: &mut Vec<RenderArtifactBufferRef<'a>>,
) {
    // Scene-store buffers are shared inputs for many representations. They are
    // listed before per-representation geometry so consumers can locate global
    // metadata such as atom colors and object ranges without knowing draw
    // order.
    let store = &state.scene.scene_store;
    push_optional_buffer(
        buffers,
        RenderArtifactBufferRole::FrameUniforms,
        Some(&state.ctx.frame.buffer),
        crate::FrameUniforms::SIZE,
        1,
    );
    push_optional_buffer(
        buffers,
        RenderArtifactBufferRole::SceneAtoms,
        store.atoms.buffer(),
        std::mem::size_of::<AtomGpu>() as u64,
        store.atoms.capacity_entries() as u64,
    );
    push_optional_buffer(
        buffers,
        RenderArtifactBufferRole::SceneCoords,
        store.coords.buffer(),
        16,
        store.coords.capacity_entries() as u64,
    );
    push_optional_buffer(
        buffers,
        RenderArtifactBufferRole::SceneBonds,
        store.bonds.buffer(),
        std::mem::size_of::<BondGpu>() as u64,
        store.bonds.capacity_entries() as u64,
    );
    push_optional_buffer(
        buffers,
        RenderArtifactBufferRole::SceneColorLut,
        store.color_lut.buffer(),
        std::mem::size_of::<ColorLutEntry>() as u64,
        store.color_lut.capacity_entries() as u64,
    );
    push_optional_buffer(
        buffers,
        RenderArtifactBufferRole::SceneMaskLut,
        store.mask_lut.buffer(),
        4,
        store.mask_lut.capacity_entries() as u64,
    );
    push_optional_buffer(
        buffers,
        RenderArtifactBufferRole::SceneMarkerLut,
        store.marker_lut.buffer(),
        4,
        store.marker_lut.capacity_entries() as u64,
    );
    push_optional_buffer(
        buffers,
        RenderArtifactBufferRole::SceneCsrOffsets,
        store.csr_offsets.buffer(),
        4,
        store.csr_offsets.capacity_entries() as u64,
    );
    push_optional_buffer(
        buffers,
        RenderArtifactBufferRole::SceneCsrIndices,
        store.csr_indices.buffer(),
        4,
        store.csr_indices.capacity_entries() as u64,
    );
    push_optional_buffer(
        buffers,
        RenderArtifactBufferRole::SceneObjectTable,
        store.obj_table_buffer(),
        ObjectEntry::STRIDE,
        store
            .obj_table_buffer()
            .map(|buffer| buffer.size() / ObjectEntry::STRIDE)
            .unwrap_or(0),
    );
}

struct InstanceArtifactSource<'a> {
    object_id: u32,
    rep_kind: RepKind,
    topology: RenderArtifactPrimitiveTopology,
    geometry_role: RenderArtifactBufferRole,
    stride: u64,
    exported: Option<(
        &'a wgpu::Buffer,
        Option<&'a wgpu::Buffer>,
        Option<&'a wgpu::Buffer>,
        u32,
    )>,
    metadata: ArtifactObjectMetadata,
}

struct InstanceArtifactSink<'a, 'b> {
    buffers: &'b mut Vec<RenderArtifactBufferRef<'a>>,
    reps: &'b mut Vec<RenderArtifactRep>,
}

fn push_instance_rep<'a>(source: InstanceArtifactSource<'a>, sink: InstanceArtifactSink<'a, '_>) {
    let Some((geometry, count, indirect, capacity)) = source.exported else {
        return;
    };
    // Instance representations keep renderer-native instance formats. Plugins
    // that need triangles must either understand the instance role or reject
    // the representation instead of assuming `StdVertex` packing.
    let geometry_index = push_buffer(
        sink.buffers,
        source.geometry_role,
        geometry,
        source.stride,
        u64::from(capacity),
    );
    let count_buffer_index = count.map(|buffer| {
        push_buffer(
            sink.buffers,
            RenderArtifactBufferRole::InstanceCount,
            buffer,
            4,
            1,
        )
    });
    let indirect_buffer_index = indirect.map(|buffer| {
        push_buffer(
            sink.buffers,
            RenderArtifactBufferRole::IndirectDraw,
            buffer,
            16,
            1,
        )
    });
    sink.reps.push(RenderArtifactRep {
        object_id: source.object_id,
        rep_kind: source.rep_kind,
        topology: source.topology,
        geometry_buffer_index: geometry_index,
        indexing: None,
        count_buffer_index,
        indirect_buffer_index,
        element_count: 0,
        max_element_count: u64::from(capacity),
        atom_offset: source.metadata.atom_offset,
        atom_count: source.metadata.atom_count,
        material_rgba: source.metadata.material_rgba,
        transparency: source.metadata.transparency_for(source.rep_kind),
    });
}

fn push_optional_buffer<'a>(
    buffers: &mut Vec<RenderArtifactBufferRef<'a>>,
    role: RenderArtifactBufferRole,
    buffer: Option<&'a wgpu::Buffer>,
    stride: u64,
    element_count: u64,
) -> Option<usize> {
    let buffer = buffer?;
    Some(push_buffer(buffers, role, buffer, stride, element_count))
}

fn push_buffer<'a>(
    buffers: &mut Vec<RenderArtifactBufferRef<'a>>,
    role: RenderArtifactBufferRole,
    buffer: &'a wgpu::Buffer,
    stride: u64,
    element_count: u64,
) -> usize {
    let index = buffers.len();
    buffers.push(RenderArtifactBufferRef::new(
        role,
        buffer,
        stride,
        element_count,
    ));
    index
}

#[test]
#[ignore = "requires a GPU; checks triangle lists through the public export entry points"]
fn gpu_cartoon_artifact_matches_displayed_geometry_and_trace() {
    use super::sync_flow::{instance_test_molecule, instance_test_object};
    use crate::compute::{read_words, readback_buffer};
    use crate::geometry_export::{DisplayedPrimitive, GeometryExportOptions};
    use crate::render_input::SceneLod;
    use patinae_mol::RepMask;
    use patinae_settings::{ResolvedSettings, Settings};

    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let mut state = RenderState::new(
        device.into(),
        queue.into(),
        wgpu::TextureFormat::Rgba8Unorm,
        (64, 64),
    );
    let frame = state.uniforms;
    let settings = ResolvedSettings::resolve(&Settings::default(), None);
    for (mask, kind) in [
        (RepMask::CARTOON, RepKind::Cartoon),
        (RepMask::RIBBON, RepKind::Ribbon),
    ] {
        let mol = instance_test_molecule(mask);
        let colors: Vec<_> = (0..mol.atom_count())
            .map(|i| [i as f32 / 24., 0.3, 0.7, 1.])
            .collect();
        let objects = [instance_test_object(&mol, &colors, mask, 1, None)];
        let input = RenderInput {
            objects: &objects,
            maps: &[],
            strokes: &[],
            settings: &settings,
            lod: SceneLod::Auto,
        };
        let options = GeometryExportOptions::default();
        let displayed = state.export_displayed_geometry(&input, &options).unwrap();
        let [DisplayedPrimitive::Mesh { rep, mesh }] = displayed.objects[0].primitives.as_slice()
        else {
            panic!("expected one displayed mesh")
        };
        assert_eq!(*rep, kind);
        assert!(!mesh.vertices.is_empty());
        let device = state.ctx.device.clone();
        let queue = state.ctx.queue.clone();
        let snapshot = state.render_artifact_snapshot(&input, &frame).unwrap();
        let [rep] = snapshot.reps.as_slice() else {
            panic!("expected one GPU representation")
        };
        assert_eq!(rep.rep_kind, kind);
        assert_eq!(rep.topology, RenderArtifactPrimitiveTopology::TriangleList);
        assert_eq!(rep.count_buffer_index, None);
        assert_eq!(rep.indirect_buffer_index, None);
        assert_eq!(rep.element_count, mesh.vertices.len() as u64);
        let buf = &snapshot.buffers[rep.geometry_buffer_index];
        assert_eq!(buf.role, RenderArtifactBufferRole::StdVertices);
        assert_eq!(buf.stride, StdVertex::SIZE);
        for buffer in &snapshot.buffers {
            assert_eq!(buffer.size, buffer.buffer.size());
        }
        assert!(buf
            .buffer
            .usage()
            .contains(wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::VERTEX));
        let read = |b: &RenderArtifactBufferRef<'_>| {
            let staging = readback_buffer(&device, "snapshot check", (b.size / 4) as usize);
            let mut encoder = device.create_command_encoder(&Default::default());
            encoder.copy_buffer_to_buffer(b.buffer, 0, &staging, 0, b.size);
            queue.submit([encoder.finish()]);
            read_words(&device, &staging).unwrap()
        };
        let words = read(buf);
        let indices = rep.indexing.map(|range| {
            let index_buffer = &snapshot.buffers[range.index_buffer_index];
            assert_eq!(index_buffer.role, RenderArtifactBufferRole::TriangleIndices);
            read(index_buffer)
        });
        let vertices = words.as_chunks::<6>().0;
        for (corner, v) in mesh.vertices.iter().enumerate() {
            let index = indices
                .as_ref()
                .map_or(corner, |values| values[corner] as usize);
            let raw = vertices[index];
            assert_eq!(v.position.map(f32::to_bits), raw[..3]);
            let normal = crate::geometry_export::analytic::oct_decode(raw[3]);
            assert!(v
                .normal
                .iter()
                .zip(normal)
                .all(|(a, b)| (a - b).abs() < 1e-6));
            assert_eq!(v.owner_atom_id, raw[4]);
            assert_eq!(v.flags, raw[5]);
            assert_eq!(v.material.base_rgba, colors[v.owner_atom_id as usize]);
        }
        let mut triangles = Vec::new();
        state
            .for_each_trace_geometry_chunk(&input, &options, &mut |chunk| {
                triangles.extend(chunk.triangles);
                Ok(())
            })
            .unwrap();
        assert_eq!(triangles.len() * 3, mesh.vertices.len());
        for (triangle, corners) in triangles.iter().zip(mesh.vertices.as_chunks::<3>().0) {
            for (position, corner) in triangle.positions.iter().zip(corners) {
                assert_eq!(*position, corner.position);
            }
        }
    }
}

#[cfg(target_vendor = "apple")]
#[test]
#[ignore = "requires Metal and builds an exact multi-tile surface"]
fn gpu_indexed_surface_snapshot_tracks_rebuilds_and_opacity() {
    use super::sync_flow::instance_test_object;
    use crate::{FrameUniforms, RenderConfig, RenderMemoryPolicy};
    use lin_alg::f32::Vec3;
    use patinae_mol::{Atom, Element, MoleculeBuilder, RepMask};
    use patinae_settings::{ResolvedSettings, Settings};

    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_limits: crate::required_device_limits(&adapter.limits()).unwrap(),
        ..Default::default()
    }))
    .unwrap();
    let mut state = RenderState::with_config(
        std::sync::Arc::new(device),
        std::sync::Arc::new(queue),
        wgpu::TextureFormat::Rgba8Unorm,
        (64, 64),
        RenderConfig {
            memory: RenderMemoryPolicy::performance(),
            ..Default::default()
        },
    );
    let mut builder = MoleculeBuilder::new("sparse surface");
    for i in 0..100_000 {
        let mut atom = Atom::new("C", Element::Carbon);
        let x = if i < 12 {
            atom.repr.visible_reps = RepMask::SURFACE;
            i as f32 * 180.0
        } else {
            atom.repr.visible_reps = RepMask::NONE;
            0.0
        };
        builder = builder.add_atom(atom, Vec3::new(x, 0., 0.));
    }
    let mut mol = builder.build();
    let colors = vec![[1.; 4]; mol.atom_count()];
    let frame = FrameUniforms::default();
    let mut settings = ResolvedSettings::resolve(&Settings::default(), None);
    settings.surface.mode = patinae_settings::SurfaceMode::Visible;
    settings.surface.solvent = true;
    let mut previous = Vec::new();
    for (opacity, budgeted) in [(0.0, false), (0.5, false), (0.0, true)] {
        settings.surface.transparency = opacity;
        if budgeted {
            state.memory.policy.budget_bytes = Some(8 << 30);
        }
        let mut obj = instance_test_object(&mol, &colors, RepMask::SURFACE, 1, None);
        if !previous.is_empty() {
            obj.dirty = patinae_mol::DirtyFlags::TRANSPARENCY;
        }
        let input = RenderInput {
            objects: &[obj],
            maps: &[],
            strokes: &[],
            settings: &settings,
            lod: crate::render_input::SceneLod::Auto,
        };
        let snapshot = state.render_artifact_snapshot(&input, &frame).unwrap();
        let indices: Vec<_> = snapshot
            .reps
            .iter()
            .filter_map(|r| r.indexing)
            .map(|range| {
                assert!(range.vertex_count > 0);
                let b = &snapshot.buffers[range.index_buffer_index];
                assert_eq!(b.role, RenderArtifactBufferRole::TriangleIndices);
                (b.buffer.clone(), range.first_index, range.first_vertex)
            })
            .collect();
        assert!(
            indices.len() > 8,
            "{} indexed tiles, transparency {opacity}, budgeted {budgeted}",
            indices.len()
        );
        assert!(indices.iter().any(|x| x.1 > 0 && x.2 > 0));
        if !previous.is_empty() {
            assert_eq!(previous, indices);
        }
        previous = indices;
        let rep = state.scene.reps[&(1, RepKind::Surface)]
            .rep
            .as_any()
            .downcast_ref::<SurfaceRep>()
            .unwrap();
        assert!(
            !rep.is_large_occluder(),
            "sparse exact tiles do not justify Hi-Z"
        );
    }
    for atom in mol.atoms_mut() {
        atom.repr.visible_reps = RepMask::NONE;
    }
    let obj = instance_test_object(&mol, &colors, RepMask::SURFACE, 1, None);
    let input = RenderInput {
        objects: &[obj],
        maps: &[],
        strokes: &[],
        settings: &settings,
        lod: crate::render_input::SceneLod::Auto,
    };
    let snapshot = state.render_artifact_snapshot(&input, &frame).unwrap();
    assert!(snapshot.reps.is_empty());
}
