//! Builds neutral renderer artifact snapshots for plugins.
//!
//! This layer maps renderer representation buffers into role-tagged artifact
//! descriptors without adding plugin-specific concepts. It synchronizes the
//! renderer first, exposes shared scene-store buffers when present, then lists
//! visible representation buffers with enough metadata for a plugin to decide
//! whether it understands each layout.
//!
//! Mesh draws borrow the same vertex and index ranges used for rendering.

use std::collections::HashMap;

use super::state::*;
use crate::picking::{ObjectId, RepKind};
use crate::render_artifacts::{
    RenderArtifactBufferRef, RenderArtifactBufferRole, RenderArtifactDraw,
    RenderArtifactIndexCount, RenderArtifactInstanceTopology, RenderArtifactRep,
    RenderArtifactSnapshot, RENDER_ARTIFACT_LAYOUT_VERSION,
};
use crate::render_input::{ColorLutEntry, RenderInput};
use crate::representations::cullable::CullableBuffers;
use crate::representations::mesh::{MeshDraw, MeshPart, StdVertex};
use crate::representations::representation_transparency;
use crate::scene_store::{AtomGpu, BondGpu, ObjectEntry};

impl RenderState {
    /// Snapshot renderer-owned GPU artifacts for command-scoped plugin use.
    ///
    /// The snapshot borrows renderer buffers and the draw ranges that address them. Hosts turn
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

        let mut sink = ArtifactSink::default();
        let overrides: HashMap<_, _> = input
            .objects
            .iter()
            .filter_map(|obj| Some((obj.object_id.0, obj.object_settings.as_ref()?)))
            .collect();
        let (scene_bounds_min, scene_bounds_max) = scene_bounds_min_max(self);
        push_scene_store_buffers(self, &mut sink.buffers);

        for &(object_id, rep_kind) in &self.scene.draw_order {
            let Some(entry) = self.scene.reps.get(&(object_id, rep_kind)) else {
                continue;
            };
            let store = &self.scene.scene_store;
            let (atom_offset, atom_count) = store
                .slot(ObjectId(object_id))
                .map_or((0, 0), |slot| (slot.atom_offset, slot.atom_count));
            let settings = overrides.get(&object_id).copied().unwrap_or(input.settings);
            let metadata = ArtifactRepMetadata {
                object_id,
                rep_kind,
                atom_offset,
                atom_count,
                material_rgba: if atom_count > 0 {
                    store.color_lut.cpu()[atom_offset as usize].base
                } else {
                    [0.55, 0.85, 0.95, 1.0]
                },
                transparency: representation_transparency(rep_kind, settings),
            };
            if let Some(instances) = entry.rep.instance_buffers() {
                sink.push_instance(metadata, instances);
            } else {
                for part in entry.rep.mesh_parts() {
                    sink.push_mesh(metadata, part);
                }
            }
        }

        Ok(RenderArtifactSnapshot {
            layout_version: RENDER_ARTIFACT_LAYOUT_VERSION,
            scene_bounds_min,
            scene_bounds_max,
            cull_pass_initialized: self.scene.cull_pass_initialized,
            buffers: sink.buffers,
            reps: sink.reps,
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct ArtifactRepMetadata {
    object_id: u32,
    rep_kind: RepKind,
    atom_offset: u32,
    atom_count: u32,
    material_rgba: [f32; 4],
    transparency: f32,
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

#[derive(Default)]
struct ArtifactSink<'a> {
    buffers: Vec<RenderArtifactBufferRef<'a>>,
    reps: Vec<RenderArtifactRep>,
    mesh_buffers: HashMap<&'a wgpu::Buffer, usize>,
}

impl<'a> ArtifactSink<'a> {
    fn intern(
        &mut self,
        buffer: &'a wgpu::Buffer,
        role: RenderArtifactBufferRole,
        stride: u64,
    ) -> usize {
        // Each tile borrows the same buffer field of its resident batch for the entire snapshot.
        *self.mesh_buffers.entry(buffer).or_insert_with(|| {
            push_buffer(
                &mut self.buffers,
                role,
                buffer,
                stride,
                buffer.size() / stride,
            )
        })
    }

    fn push_rep(
        &mut self,
        metadata: ArtifactRepMetadata,
        geometry_buffer_index: usize,
        draw: RenderArtifactDraw,
    ) {
        self.reps.push(RenderArtifactRep {
            object_id: metadata.object_id,
            rep_kind: metadata.rep_kind,
            geometry_buffer_index,
            draw,
            atom_offset: metadata.atom_offset,
            atom_count: metadata.atom_count,
            material_rgba: metadata.material_rgba,
            transparency: metadata.transparency,
        });
    }

    fn push_mesh(&mut self, metadata: ArtifactRepMetadata, part: MeshPart<'a>) {
        let geometry_buffer_index = self.intern(
            part.vertices,
            RenderArtifactBufferRole::StdVertices,
            StdVertex::SIZE,
        );
        let index_buffer_index = self.intern(part.indices, RenderArtifactBufferRole::Indices, 4);
        for range in part.draw.ranges() {
            let index_count = match part.draw {
                MeshDraw::Indirect { buffer, .. } => RenderArtifactIndexCount::Indirect {
                    buffer: push_buffer(
                        &mut self.buffers,
                        RenderArtifactBufferRole::IndexedIndirectDraw,
                        buffer,
                        20,
                        1,
                    ),
                    capacity: range.index_count,
                },
                _ => RenderArtifactIndexCount::Direct(range.index_count),
            };
            self.push_rep(
                metadata,
                geometry_buffer_index,
                RenderArtifactDraw::IndexedMesh(crate::RenderArtifactIndexRange {
                    index_buffer_index,
                    first_index: range.first_index,
                    index_count,
                    base_vertex: range.base_vertex,
                    first_vertex: range.first_vertex,
                    vertex_count: range.vertex_count,
                    owners: part.owners,
                    topology: part.topology,
                }),
            );
        }
    }

    fn push_instance(&mut self, metadata: ArtifactRepMetadata, gpu: &'a CullableBuffers) {
        use RenderArtifactBufferRole as Role;
        use RenderArtifactInstanceTopology as Topology;
        let (topology, role) = match metadata.rep_kind {
            RepKind::Sphere => (Topology::Spheres, Role::SphereInstances),
            RepKind::Stick => (Topology::Cylinders, Role::StickInstances),
            RepKind::Line => (Topology::Lines, Role::LineInstances),
            _ => return,
        };
        let (Some(geometry), Some(indirect)) =
            (gpu.compacted_instance_buffer(), gpu.indirect_buffer())
        else {
            return;
        };
        let capacity = u64::from(gpu.instance_capacity_count());
        let geometry_index = push_buffer(
            &mut self.buffers,
            role,
            geometry,
            gpu.instance_stride(),
            capacity,
        );
        // Only the indirect draw counts instances in the compacted buffer.
        let args = push_buffer(&mut self.buffers, Role::IndirectDraw, indirect, 16, 1);
        self.push_rep(
            metadata,
            geometry_index,
            RenderArtifactDraw::Instances {
                topology,
                count: None,
                indirect: Some(args),
                element_count: 0,
                max_element_count: capacity,
            },
        );
    }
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
#[ignore = "requires a GPU to read the instance count after frustum culling"]
fn gpu_compacted_instances_publish_only_the_visible_count() {
    use super::geometry_export_flow::read_buffer_range;
    use super::sync_flow::{instance_test_device, instance_test_object};
    use lin_alg::f32::Vec3;
    use patinae_mol::{Atom, Element, MoleculeBuilder, RepMask};
    use patinae_settings::{ResolvedSettings, Settings};

    let (device, queue) = instance_test_device();
    let mut state = RenderState::new(
        device.clone(),
        queue.clone(),
        wgpu::TextureFormat::Rgba8Unorm,
        (64, 64),
    );
    let mut atom = Atom::new("C", Element::Carbon);
    atom.repr.visible_reps = RepMask::SPHERES;
    let mol = MoleculeBuilder::new("culling")
        .add_atom(atom.clone(), Vec3::new(0., 0., 0.))
        .add_atom(atom, Vec3::new(100., 0., 0.))
        .build();
    let mut object = instance_test_object(&mol, &[[1.; 4]; 2], RepMask::SPHERES, 1, None);
    let settings = ResolvedSettings::resolve(&Settings::default(), None);
    let mut local = settings.clone();
    local.sphere.transparency = 0.25;
    object.object_settings = Some(local);
    let input = RenderInput {
        objects: &[object],
        maps: &[],
        strokes: &[],
        settings: &settings,
        lod: crate::render_input::SceneLod::Auto,
    };
    let snapshot = state
        .render_artifact_snapshot(&input, &crate::FrameUniforms::default())
        .unwrap();
    let [rep] = snapshot.reps.as_slice() else {
        panic!("expected a sphere draw")
    };
    assert_eq!(rep.transparency, 0.25);
    let RenderArtifactDraw::Instances {
        indirect: Some(args),
        count,
        ..
    } = rep.draw
    else {
        panic!("expected indirect instance draw")
    };
    let args = &snapshot.buffers[args];
    assert_eq!(args.role, RenderArtifactBufferRole::IndirectDraw);
    let visible =
        read_buffer_range::<u32>(&device, &queue, args.buffer, 1, 1, "visible count").unwrap();
    assert_eq!(visible, [1]);
    assert!(count.is_none());
    assert!(!snapshot
        .buffers
        .iter()
        .any(|b| b.role == RenderArtifactBufferRole::InstanceCount));
}

#[test]
#[ignore = "requires a GPU; checks triangle lists through the public export entry points"]
fn gpu_cartoon_artifact_matches_displayed_geometry_and_trace() {
    use super::sync_flow::{instance_test_molecule, instance_test_object};
    use crate::compute::{read_words, readback_buffer};
    use crate::geometry_export::{DisplayedPrimitive, GeometryExportOptions};
    use crate::render_input::SceneLod;
    use crate::representations::DrawPhase;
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
    let mut loop_corners = None;
    for (mask, kind, transparency, phase) in [
        (RepMask::CARTOON, RepKind::Cartoon, 0.0, DrawPhase::Opaque),
        (RepMask::RIBBON, RepKind::Ribbon, 0.0, DrawPhase::Opaque),
        (RepMask::RIBBON, RepKind::Ribbon, 0.25, DrawPhase::Wboit),
    ] {
        let mut mol = instance_test_molecule(mask);
        let mut settings = Settings::default();
        if kind == RepKind::Ribbon {
            settings.ribbon.transparency = transparency;
            settings.cartoon.transparency = 0.6;
            settings.cartoon.refine = 0;
            for atom in mol.atoms_mut() {
                atom.repr.cartoon_transparency = Some(0.5);
            }
        } else {
            settings.ribbon.transparency = 0.75;
        }
        let settings = ResolvedSettings::resolve(&settings, None);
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
        let resident = |s: &RenderState| s.scene.reps[&(1, kind)].rep.memory_usage().capacity_bytes;
        state.sync(&input).unwrap();
        let compact = resident(&state);
        let displayed = state.export_displayed_geometry(&input, &options).unwrap();
        assert_eq!(resident(&state), compact);
        assert_eq!(state.scene.reps[&(1, kind)].draw_phase, phase);
        let [DisplayedPrimitive::Mesh { rep, mesh }] = displayed.objects[0].primitives.as_slice()
        else {
            panic!("expected one displayed mesh")
        };
        assert_eq!(*rep, kind);
        assert!(!mesh.vertices.is_empty());
        // Both chains are loops. Compare every corner, including caps and owner
        // changes, against cartoon's independent mixed-profile compute path.
        let corners: Vec<_> = mesh
            .vertices
            .iter()
            .map(|v| {
                (
                    v.position.map(f32::to_bits),
                    v.normal.map(f32::to_bits),
                    v.owner_atom_id,
                    v.flags,
                )
            })
            .collect();
        if let Some(reference) = loop_corners.replace(corners) {
            let actual = loop_corners.as_ref().unwrap();
            assert_eq!(reference.len(), actual.len());
            for (index, (a, b)) in reference.iter().zip(actual).enumerate() {
                assert_eq!(a, b, "exported ribbon corner {index}");
            }
        }
        let device = state.ctx.device.clone();
        let queue = state.ctx.queue.clone();
        let snapshot = state.render_artifact_snapshot(&input, &frame).unwrap();
        assert_eq!(snapshot.layout_version, 5);
        let rep = &snapshot.reps[0];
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
        let vertices = words.as_chunks::<6>().0;
        let mut corners = mesh.vertices.iter();
        let mut shared = None;
        for rep in &snapshot.reps {
            assert_eq!(rep.rep_kind, kind);
            assert_eq!(rep.transparency, transparency);
            let RenderArtifactDraw::IndexedMesh(range) = rep.draw else {
                panic!("expected mesh")
            };
            assert_eq!(range.topology, crate::MeshTopology::Triangles);
            let RenderArtifactIndexCount::Direct(count) = range.index_count else {
                panic!("expected direct draw")
            };
            let index_buffer = &snapshot.buffers[range.index_buffer_index];
            assert_eq!(index_buffer.role, RenderArtifactBufferRole::Indices);
            let indices = read(index_buffer);
            if kind == RepKind::Ribbon {
                let key = (
                    rep.geometry_buffer_index,
                    range.index_buffer_index,
                    range.first_index,
                    count,
                );
                if let Some(previous) = shared.replace(key) {
                    assert_eq!(previous, key);
                    assert!(range.base_vertex > 0);
                }
            }
            for i in range.first_index..range.first_index + count {
                let v = corners.next().unwrap();
                let index = indices[i as usize]
                    .checked_add_signed(range.base_vertex)
                    .unwrap();
                assert!(
                    (range.first_vertex..range.first_vertex + range.vertex_count).contains(&index)
                );
                let index = index as usize;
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
                assert_eq!(v.material.rgba[3], 1.0 - transparency);
            }
        }
        assert!(corners.next().is_none());
        if kind == RepKind::Ribbon {
            assert_eq!(snapshot.reps.len(), 2);
        }
        let original = buf.buffer.clone();
        let indices = snapshot
            .buffers
            .iter()
            .find(|b| b.role == RenderArtifactBufferRole::Indices)
            .unwrap()
            .buffer
            .clone();
        assert_eq!(resident(&state), compact);
        state.sync(&input).unwrap();
        let again = state.render_artifact_snapshot(&input, &frame).unwrap();
        for (role, buffer) in [
            (RenderArtifactBufferRole::StdVertices, original),
            (RenderArtifactBufferRole::Indices, indices),
        ] {
            assert_eq!(
                again
                    .buffers
                    .iter()
                    .find(|b| b.role == role)
                    .unwrap()
                    .buffer,
                &buffer
            );
        }
        assert_eq!(resident(&state), compact);
        let mut triangles = Vec::new();
        state
            .for_each_trace_geometry_chunk(&input, &options, &mut |chunk| {
                triangles.extend(chunk.triangles);
                Ok(())
            })
            .unwrap();
        assert_eq!(triangles.len() * 3, mesh.vertices.len());
        for (triangle, corners) in triangles.iter().zip(mesh.vertices.as_chunks::<3>().0) {
            assert_eq!(triangle.material.transparency, transparency);
            for (position, corner) in triangle.positions.iter().zip(corners) {
                assert_eq!(*position, corner.position);
            }
        }
        assert_eq!(resident(&state), compact);
    }
}

#[test]
#[ignore = "requires a GPU for the resident surface and wireframe draw buffers"]
fn gpu_indirect_surface_and_mesh_snapshots_use_drawn_indices() {
    use super::geometry_export_flow::read_buffer_range;
    use super::sync_flow::{instance_test_device, instance_test_molecule, instance_test_object};
    use crate::{CornerOwners, MeshTopology};
    use patinae_mol::RepMask;
    use patinae_settings::{ResolvedSettings, Settings};

    let (device, queue) = instance_test_device();
    let mut state = RenderState::new(
        device.clone(),
        queue.clone(),
        wgpu::TextureFormat::Rgba8Unorm,
        (64, 64),
    );
    let frame = state.uniforms;
    let mask = RepMask::SURFACE.union(RepMask::MESH);
    let mol = instance_test_molecule(mask);
    let colors = vec![[1.; 4]; mol.atom_count()];
    let settings = ResolvedSettings::resolve(&Settings::default(), None);
    let input = RenderInput {
        objects: &[instance_test_object(&mol, &colors, mask, 1, None)],
        maps: &[],
        strokes: &[],
        settings: &settings,
        lod: crate::render_input::SceneLod::Auto,
    };
    let snapshot = state.render_artifact_snapshot(&input, &frame).unwrap();
    for (kind, topology, owners) in [
        (
            RepKind::Surface,
            MeshTopology::Triangles,
            CornerOwners::Provoking,
        ),
        (RepKind::Mesh, MeshTopology::Lines, CornerOwners::PerCorner),
    ] {
        let rep = snapshot
            .reps
            .iter()
            .find(|rep| rep.rep_kind == kind)
            .unwrap();
        let RenderArtifactDraw::IndexedMesh(range) = rep.draw else {
            panic!("expected indexed geometry")
        };
        assert_eq!((range.topology, range.owners), (topology, owners));
        let RenderArtifactIndexCount::Indirect { buffer, capacity } = range.index_count else {
            panic!("expected a GPU count")
        };
        let args = &snapshot.buffers[buffer];
        assert_eq!(
            (args.role, args.size),
            (RenderArtifactBufferRole::IndexedIndirectDraw, 20)
        );
        assert!(args
            .buffer
            .usage()
            .contains(wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::INDIRECT));
        let words =
            read_buffer_range::<u32>(&device, &queue, args.buffer, 0, 5, "draw arguments").unwrap();
        let count = words[0];
        assert!(count > 0 && count <= capacity);
        assert_eq!(
            &words[1..],
            &[1, range.first_index, range.base_vertex as u32, 0]
        );
        let indices = &snapshot.buffers[range.index_buffer_index];
        assert_eq!(indices.role, RenderArtifactBufferRole::Indices);
        let corners = read_buffer_range::<u32>(
            &device,
            &queue,
            indices.buffer,
            0,
            count as usize,
            "draw indices",
        )
        .unwrap();
        assert!(corners.iter().all(|&index| index < range.vertex_count));
        if kind == RepKind::Mesh {
            assert_eq!(count % 6, 0);
            for &[a, b, c, d, e, f] in corners.as_chunks::<6>().0 {
                assert_eq!([a, b, d], [f, c, e]);
            }
        } else {
            assert_eq!(count % 3, 0);
            let unique: std::collections::HashSet<_> = corners.iter().collect();
            assert!(unique.len() < corners.len());
        }
    }
}

#[cfg(target_vendor = "apple")]
#[test]
#[ignore = "requires Metal and builds an exact multi-tile surface"]
fn gpu_indexed_surface_snapshot_tracks_rebuilds_and_opacity() {
    use super::sync_flow::instance_test_object;
    use crate::representations::surface::SurfaceRep;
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
            .map(|rep| {
                let RenderArtifactDraw::IndexedMesh(range) = rep.draw else {
                    panic!("expected mesh")
                };
                assert!(matches!(
                    range.index_count,
                    RenderArtifactIndexCount::Direct(_)
                ));
                assert_eq!(range.base_vertex, 0);
                range
            })
            .map(|range| {
                assert!(range.vertex_count > 0);
                let b = &snapshot.buffers[range.index_buffer_index];
                assert_eq!(b.role, RenderArtifactBufferRole::Indices);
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
