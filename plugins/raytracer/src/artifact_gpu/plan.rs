use patinae_scene::{
    CornerOwners, MeshTopology, RenderArtifactBufferDescriptor, RenderArtifactBufferRole,
    RenderArtifactDraw, RenderArtifactIndexCount, RenderArtifactIndexRange,
    RenderArtifactInstanceTopology, RenderArtifactRepDescriptor, RenderArtifactRepKind,
    RenderArtifactSnapshotDescriptor,
};

use super::layout::{
    PrimitiveCounts, TriangleSourceParams, ATOM_STRIDE, COLOR_LUT_STRIDE, LINE_INSTANCE_STRIDE,
    MAX_ENCODED_PRIMITIVE_INDEX, SPHERE_INSTANCE_STRIDE, STD_VERTEX_STRIDE, STICK_INSTANCE_STRIDE,
    TRIANGLE_INDEX_STRIDE,
};
use super::reps::{ArtifactPlan, InstanceArtifactRep, TriangleArtifactRep, TriangleIndexBinding};

pub(super) fn plan_artifact_primitives<'a>(
    snapshot: &'a RenderArtifactSnapshotDescriptor,
) -> Result<ArtifactPlan<'a>, String> {
    if snapshot.layout_version != patinae_render::RENDER_ARTIFACT_LAYOUT_VERSION {
        return Err(format!(
            "unsupported render artifact layout version {}; expected {}",
            snapshot.layout_version,
            patinae_render::RENDER_ARTIFACT_LAYOUT_VERSION,
        ));
    }
    let color_lut = snapshot
        .buffers
        .iter()
        .find(|buffer| buffer.role == RenderArtifactBufferRole::SceneColorLut)
        .ok_or_else(|| "render artifact snapshot is missing SceneColorLut".to_string())?;
    validate_color_lut(color_lut)?;
    let scene_atoms = snapshot
        .buffers
        .iter()
        .find(|buffer| buffer.role == RenderArtifactBufferRole::SceneAtoms);
    if let Some(scene_atoms) = scene_atoms {
        validate_scene_atoms(scene_atoms)?;
    }

    let mut sphere_reps = Vec::new();
    let mut cylinder_reps = Vec::new();
    let mut capsule_reps = Vec::new();
    let mut triangle_reps = Vec::new();
    let mut counts = PrimitiveCounts::default();
    let mut surface_rep_count = 0;
    let mut surface_triangle_count = 0;
    for rep in &snapshot.reps {
        match rep.draw {
            RenderArtifactDraw::Instances {
                topology,
                count,
                indirect,
                element_count,
                max_element_count,
            } => {
                use RenderArtifactBufferRole as Role;
                use RenderArtifactInstanceTopology as Topology;
                use RenderArtifactRepKind as Kind;

                let (label, role, stride, rep_slot, reps, total) = match (topology, rep.rep_kind) {
                    (Topology::Spheres, Kind::Sphere) => (
                        "sphere",
                        Role::SphereInstances,
                        SPHERE_INSTANCE_STRIDE,
                        0,
                        &mut sphere_reps,
                        &mut counts.spheres,
                    ),
                    (Topology::Cylinders, Kind::Stick) => (
                        "capsule",
                        Role::StickInstances,
                        STICK_INSTANCE_STRIDE,
                        1,
                        &mut capsule_reps,
                        &mut counts.capsules,
                    ),
                    (Topology::Lines, Kind::Line) => (
                        "line",
                        Role::LineInstances,
                        LINE_INSTANCE_STRIDE,
                        2,
                        &mut cylinder_reps,
                        &mut counts.cylinders,
                    ),
                    _ => {
                        reject_nonempty_rep(rep)?;
                        continue;
                    }
                };
                let requested = if indirect.is_some() {
                    if !snapshot.cull_pass_initialized {
                        return Err(format!("render artifact snapshot cull pass is not initialized for {:?} {label} artifacts", rep.rep_kind));
                    }
                    max_element_count
                } else if count.is_some() {
                    return Err(format!("native GPU artifact ray path requires indirect draw args for {:?} {label} artifacts", rep.rep_kind));
                } else {
                    element_count
                };
                if requested == 0 {
                    continue;
                }
                let requested = u32::try_from(requested)
                    .map_err(|_| format!("{label} artifact capacity exceeds u32"))?;
                let instance_capacity =
                    effective_rep_geometry_elements(snapshot, rep, role, stride, requested, label)?;
                if instance_capacity == 0 {
                    continue;
                }
                if let Some(buffer) = indirect {
                    validate_draw_args(
                        snapshot,
                        buffer,
                        rep.rep_kind,
                        Role::IndirectDraw,
                        16,
                        "instance draw args",
                    )?;
                }
                ensure_encoded_index(instance_capacity, label)?;
                reps.push(InstanceArtifactRep {
                    rep,
                    offset: *total,
                    instance_capacity,
                    geometry_binding_size: u64::from(instance_capacity) * stride,
                    rep_slot,
                    indirect,
                });
                *total = total
                    .checked_add(instance_capacity)
                    .ok_or_else(|| format!("artifact {label} count overflow"))?;
            }
            RenderArtifactDraw::IndexedMesh(range) => {
                if range.topology == MeshTopology::Lines {
                    reject_nonempty_rep(rep)?;
                    continue;
                }
                let Some(rep_slot) = triangle_rep_slot(rep.rep_kind) else {
                    reject_nonempty_rep(rep)?;
                    continue;
                };
                let Some(mut triangles) =
                    plan_indexed_triangles(snapshot, rep, &range, rep_slot, counts.triangles)?
                else {
                    continue;
                };
                counts.triangles = counts
                    .triangles
                    .checked_add(triangles.triangle_count)
                    .ok_or_else(|| "artifact triangle count overflow".to_string())?;
                if rep.rep_kind == RenderArtifactRepKind::Surface {
                    // Every accepted draw has at least one triangle, so the checked total bounds both counts.
                    triangles.visibility_counter_index = Some(surface_rep_count);
                    surface_rep_count += 1;
                    surface_triangle_count += triangles.triangle_count;
                }
                triangle_reps.push(triangles);
            }
        }
    }

    if !triangle_reps.is_empty() && scene_atoms.is_none() {
        return Err(
            "render artifact snapshot is missing SceneAtoms for triangle artifacts".to_string(),
        );
    }

    Ok(ArtifactPlan {
        color_lut: color_lut.handle,
        scene_atoms: scene_atoms.map(|buffer| buffer.handle),
        sphere_reps,
        cylinder_reps,
        capsule_reps,
        triangle_reps,
        counts,
        surface_rep_count,
        surface_triangle_count,
    })
}

fn validate_color_lut(buffer: &RenderArtifactBufferDescriptor) -> Result<(), String> {
    if buffer.stride != COLOR_LUT_STRIDE {
        return Err(format!(
            "SceneColorLut stride {} does not match expected {}",
            buffer.stride, COLOR_LUT_STRIDE
        ));
    }
    if buffer.size < COLOR_LUT_STRIDE || buffer.element_count == 0 {
        return Err(format!(
            "SceneColorLut buffer size {} is too small for stride {}",
            buffer.size, COLOR_LUT_STRIDE
        ));
    }
    Ok(())
}

fn validate_scene_atoms(buffer: &RenderArtifactBufferDescriptor) -> Result<(), String> {
    if buffer.stride != ATOM_STRIDE {
        return Err(format!(
            "SceneAtoms stride {} does not match expected {}",
            buffer.stride, ATOM_STRIDE
        ));
    }
    if buffer.size < ATOM_STRIDE || buffer.element_count == 0 {
        return Err(format!(
            "SceneAtoms buffer size {} is too small for stride {}",
            buffer.size, ATOM_STRIDE
        ));
    }
    Ok(())
}

fn effective_rep_geometry_elements(
    snapshot: &RenderArtifactSnapshotDescriptor,
    rep: &RenderArtifactRepDescriptor,
    expected_role: RenderArtifactBufferRole,
    expected_stride: u64,
    requested_elements: u32,
    label: &str,
) -> Result<u32, String> {
    let buffer = artifact_buffer(
        snapshot,
        rep.geometry,
        expected_role,
        expected_stride,
        rep.rep_kind,
        label,
    )?;
    let physical_elements = buffer.size / expected_stride;
    let available_elements = buffer.element_count.min(physical_elements);
    let effective_elements = u64::from(requested_elements).min(available_elements);
    if effective_elements < u64::from(requested_elements) {
        log::warn!(
            "native GPU artifact ray path clamped {:?} {} geometry from {} to {} elements because buffer size={} stride={} element_count={}",
            rep.rep_kind,
            label,
            requested_elements,
            effective_elements,
            buffer.size,
            expected_stride,
            buffer.element_count
        );
    }
    u32::try_from(effective_elements).map_err(|_| {
        format!(
            "{:?} {label} artifact geometry capacity exceeds u32",
            rep.rep_kind
        )
    })
}

fn validate_draw_args(
    snapshot: &RenderArtifactSnapshotDescriptor,
    buffer: patinae_scene::GpuHandle,
    kind: RenderArtifactRepKind,
    role: RenderArtifactBufferRole,
    stride: u64,
    label: &str,
) -> Result<(), String> {
    let args = artifact_buffer(snapshot, buffer, role, stride, kind, label)?;
    if args.size != stride || args.element_count != 1 {
        return Err(format!("{kind:?} {label} must contain one record"));
    }
    Ok(())
}

/// Bind only the declared ranges, widened at the front for device alignment.
fn plan_indexed_triangles<'a>(
    snapshot: &RenderArtifactSnapshotDescriptor,
    rep: &'a RenderArtifactRepDescriptor,
    indexing: &RenderArtifactIndexRange,
    rep_slot: u32,
    triangle_offset: u32,
) -> Result<Option<TriangleArtifactRep<'a>>, String> {
    let kind = rep.rep_kind;
    let (corners, capacity, indirect) = match indexing.index_count {
        RenderArtifactIndexCount::Direct(count) => (count, count, None),
        RenderArtifactIndexCount::Indirect { buffer, capacity } => {
            validate_draw_args(
                snapshot,
                buffer,
                kind,
                RenderArtifactBufferRole::IndexedIndirectDraw,
                20,
                "indexed draw args",
            )?;
            (capacity / 3 * 3, capacity, Some(buffer))
        }
    };
    if corners == 0 {
        return Ok(None);
    }
    if !corners.is_multiple_of(3) {
        return Err(format!(
            "{kind:?} indexed triangle corner count {corners} is not divisible by 3"
        ));
    }
    if indexing.vertex_count == 0 {
        return Err(format!(
            "{kind:?} indexed triangle artifact declares no vertices for {corners} corners"
        ));
    }
    let expected = if kind == RenderArtifactRepKind::Surface {
        CornerOwners::Provoking
    } else {
        CornerOwners::PerCorner
    };
    if indexing.owners != expected {
        return Err(format!("{kind:?} unexpected corner ownership"));
    }
    let limits = &snapshot.device_limits;
    let geometry = artifact_buffer(
        snapshot,
        rep.geometry,
        RenderArtifactBufferRole::StdVertices,
        STD_VERTEX_STRIDE,
        kind,
        "indexed triangle geometry",
    )?;
    let vertex_end = u64::from(indexing.first_vertex) + u64::from(indexing.vertex_count);
    let (geometry_offset, geometry_size) = bound_range(
        geometry,
        u64::from(indexing.first_vertex),
        vertex_end,
        STD_VERTEX_STRIDE,
        limits,
        kind,
        "indexed triangle geometry",
    )?;
    let indices = artifact_buffer(
        snapshot,
        indexing.indices,
        RenderArtifactBufferRole::Indices,
        TRIANGLE_INDEX_STRIDE,
        kind,
        "triangle indices",
    )?;
    let index_end = u64::from(indexing.first_index) + u64::from(capacity);
    let (index_offset, index_size) = bound_range(
        indices,
        u64::from(indexing.first_index),
        index_end,
        TRIANGLE_INDEX_STRIDE,
        limits,
        kind,
        "triangle indices",
    )?;
    let word = |bytes: u64| {
        u32::try_from(bytes / 4)
            .map_err(|_| format!("{kind:?} indexed triangle offset exceeds u32"))
    };
    let triangle_count = corners / 3;
    ensure_encoded_index(triangle_count, "triangle")?;
    Ok(Some(TriangleArtifactRep {
        rep,
        rep_slot,
        triangle_offset,
        triangle_count,
        indirect,
        visibility_counter_index: None,
        geometry_binding_offset: geometry_offset,
        geometry_binding_size: geometry_size,
        index_binding: TriangleIndexBinding {
            indices: indexing.indices,
            offset: index_offset,
            size: index_size,
        },
        source: TriangleSourceParams {
            base_vertex: indexing.base_vertex,
            index_word_base: indexing.first_index - word(index_offset)?,
            vertex_word_base: word(geometry_offset)?,
            vertex_begin: indexing.first_vertex,
            vertex_end: u32::try_from(vertex_end)
                .map_err(|_| format!("{kind:?} indexed triangle vertex range exceeds u32"))?,
            ..TriangleSourceParams::default()
        },
    }))
}

fn artifact_buffer<'s>(
    snapshot: &'s RenderArtifactSnapshotDescriptor,
    handle: patinae_scene::GpuHandle,
    role: RenderArtifactBufferRole,
    stride: u64,
    kind: RenderArtifactRepKind,
    label: &str,
) -> Result<&'s RenderArtifactBufferDescriptor, String> {
    let buffer = snapshot
        .buffers
        .iter()
        .find(|buffer| buffer.handle == handle)
        .ok_or_else(|| {
            format!("{kind:?} {label} buffer {handle:?} is missing from the snapshot")
        })?;
    if buffer.role != role {
        return Err(format!(
            "{kind:?} {label} buffer role {:?} does not match expected {role:?}",
            buffer.role
        ));
    }
    if buffer.stride != stride {
        return Err(format!(
            "{kind:?} {label} stride {} does not match expected {stride}",
            buffer.stride
        ));
    }
    Ok(buffer)
}

/// Binding `(offset, size)` covering elements `[first, end)` of `buffer`.
///
fn bound_range(
    buffer: &RenderArtifactBufferDescriptor,
    first: u64,
    end: u64,
    stride: u64,
    limits: &patinae_scene::GpuDeviceLimits,
    kind: RenderArtifactRepKind,
    label: &str,
) -> Result<(u64, u64), String> {
    let available = buffer.element_count.min(buffer.size / stride);
    if end > available || end > u64::from(u32::MAX) {
        return Err(format!(
            "{kind:?} {label} range [{first}, {end}) exceeds {available} available elements"
        ));
    }
    let first_byte = first * stride;
    let alignment = u64::from(limits.min_storage_buffer_offset_alignment);
    if !alignment.is_power_of_two() {
        return Err(format!("invalid storage offset alignment {alignment}"));
    }
    let offset = first_byte - first_byte % alignment;
    let size = end * stride - offset;
    let max_binding = limits.max_storage_buffer_binding_size;
    if size > max_binding || buffer.size > limits.max_buffer_size {
        return Err(format!(
            "{kind:?} {label} binding of {size} bytes exceeds the storage binding limit {max_binding}"
        ));
    }
    Ok((offset, size))
}

fn triangle_rep_slot(kind: RenderArtifactRepKind) -> Option<u32> {
    match kind {
        RenderArtifactRepKind::Cartoon => Some(4),
        RenderArtifactRepKind::Ribbon => Some(5),
        RenderArtifactRepKind::Surface => Some(6),
        _ => None,
    }
}

fn reject_nonempty_rep(rep: &RenderArtifactRepDescriptor) -> Result<(), String> {
    let nonempty = match rep.draw {
        RenderArtifactDraw::Instances {
            max_element_count,
            element_count,
            ..
        } => max_element_count > 0 || element_count > 0,
        RenderArtifactDraw::IndexedMesh(range) => {
            !matches!(range.index_count, RenderArtifactIndexCount::Direct(0))
        }
    };
    if nonempty {
        return Err(format!(
            "native GPU artifact ray path does not yet support {:?} {:?} artifacts",
            rep.rep_kind, rep.draw
        ));
    }
    Ok(())
}

fn ensure_encoded_index(count: u32, label: &str) -> Result<(), String> {
    if count > MAX_ENCODED_PRIMITIVE_INDEX {
        return Err(format!(
            "{label} primitive count {count} exceeds BVH encoding limit {MAX_ENCODED_PRIMITIVE_INDEX}",
        ));
    }
    Ok(())
}

#[cfg(test)]
use super::{fixture_limits, handle, scene_atoms_descriptor};

#[cfg(test)]
use super::layout::EMPTY_STORAGE_BYTES;

#[cfg(test)]
use patinae_render::mib_to_bytes;

#[test]
fn artifact_plan_rejects_incompatible_atom_layouts() {
    let mut snapshot = RenderArtifactSnapshotDescriptor {
        snapshot_id: 1,
        layout_version: patinae_render::RENDER_ARTIFACT_LAYOUT_VERSION,
        scene_generation: 0,
        scene_bounds_min: [0.0; 3],
        scene_bounds_max: [1.0; 3],
        cull_pass_initialized: true,
        device_limits: fixture_limits(1024, 1024),
        buffers: vec![
            RenderArtifactBufferDescriptor {
                handle: handle(10),
                role: RenderArtifactBufferRole::SceneColorLut,
                size: 64,
                stride: COLOR_LUT_STRIDE,
                element_count: 1,
            },
            scene_atoms_descriptor(11, 2),
        ],
        reps: Vec::new(),
    };
    assert!(plan_artifact_primitives(&snapshot).is_ok());
    snapshot.buffers[1].stride = 32;
    let error = plan_artifact_primitives(&snapshot).err().unwrap();
    assert!(error.contains("SceneAtoms stride 32"));
    snapshot.buffers[1].stride = ATOM_STRIDE;
    for version in [2, 3, 4, u32::MAX] {
        snapshot.layout_version = version;
        let error = plan_artifact_primitives(&snapshot).err().unwrap();
        assert!(error.contains("unsupported render artifact layout version"));
    }
}

#[test]
fn artifact_plan_uses_scene_color_lut_and_cartoon_slot() {
    let snapshot = RenderArtifactSnapshotDescriptor {
        snapshot_id: 1,
        layout_version: patinae_render::RENDER_ARTIFACT_LAYOUT_VERSION,
        scene_generation: 7,
        scene_bounds_min: [0.0, 0.0, 0.0],
        scene_bounds_max: [1.0, 1.0, 1.0],
        cull_pass_initialized: true,
        device_limits: fixture_limits(1024, 1024),
        buffers: vec![
            RenderArtifactBufferDescriptor {
                handle: handle(10),
                role: RenderArtifactBufferRole::SceneColorLut,
                size: 64,
                stride: COLOR_LUT_STRIDE,
                element_count: 1,
            },
            scene_atoms_descriptor(90, 8),
            RenderArtifactBufferDescriptor {
                handle: handle(11),
                role: RenderArtifactBufferRole::StdVertices,
                size: 72,
                stride: STD_VERTEX_STRIDE,
                element_count: 3,
            },
            super::index_descriptor(111, 3),
        ],
        reps: vec![RenderArtifactRepDescriptor {
            object_id: 1,
            rep_kind: RenderArtifactRepKind::Cartoon,
            geometry: handle(11),
            draw: RenderArtifactDraw::IndexedMesh(RenderArtifactIndexRange {
                topology: MeshTopology::Triangles,
                indices: handle(111),
                first_index: 0,
                first_vertex: 0,
                base_vertex: 0,
                vertex_count: 3,
                index_count: RenderArtifactIndexCount::Direct(3),
                owners: CornerOwners::PerCorner,
            }),
            atom_offset: 5,
            atom_count: 1,
            material_rgba: [1.0, 0.0, 0.0, 1.0],
            transparency: 0.0,
        }],
    };

    let plan = plan_artifact_primitives(&snapshot).expect("plan");

    assert_eq!(plan.color_lut, handle(10));
    assert_eq!(plan.scene_atoms, Some(handle(90)));
    assert_eq!(plan.counts.triangles, 1);
    assert_eq!(plan.triangle_reps[0].rep_slot, 4);
    assert_eq!(plan.counts.primitive_count().expect("primitive count"), 1);
}

#[test]
fn artifact_plan_accepts_native_instance_artifacts() {
    let mut snapshot = RenderArtifactSnapshotDescriptor {
        snapshot_id: 1,
        layout_version: patinae_render::RENDER_ARTIFACT_LAYOUT_VERSION,
        scene_generation: 7,
        scene_bounds_min: [0.0, 0.0, 0.0],
        scene_bounds_max: [1.0, 1.0, 1.0],
        cull_pass_initialized: true,
        device_limits: fixture_limits(4096, 4096),
        buffers: vec![
            RenderArtifactBufferDescriptor {
                handle: handle(10),
                role: RenderArtifactBufferRole::SceneColorLut,
                size: 64,
                stride: COLOR_LUT_STRIDE,
                element_count: 1,
            },
            RenderArtifactBufferDescriptor {
                handle: handle(11),
                role: RenderArtifactBufferRole::SphereInstances,
                size: 5 * SPHERE_INSTANCE_STRIDE,
                stride: SPHERE_INSTANCE_STRIDE,
                element_count: 5,
            },
            RenderArtifactBufferDescriptor {
                handle: handle(21),
                role: RenderArtifactBufferRole::StickInstances,
                size: 7 * STICK_INSTANCE_STRIDE,
                stride: STICK_INSTANCE_STRIDE,
                element_count: 7,
            },
            RenderArtifactBufferDescriptor {
                handle: handle(31),
                role: RenderArtifactBufferRole::LineInstances,
                size: 11 * LINE_INSTANCE_STRIDE,
                stride: LINE_INSTANCE_STRIDE,
                element_count: 11,
            },
        ],
        reps: vec![
            RenderArtifactRepDescriptor {
                object_id: 1,
                rep_kind: RenderArtifactRepKind::Sphere,
                geometry: handle(11),
                draw: RenderArtifactDraw::Instances {
                    topology: RenderArtifactInstanceTopology::Spheres,
                    count: None,
                    indirect: Some(handle(13)),
                    element_count: 0,
                    max_element_count: 5,
                },
                atom_offset: 0,
                atom_count: 5,
                material_rgba: [1.0, 0.0, 0.0, 1.0],
                transparency: 0.0,
            },
            RenderArtifactRepDescriptor {
                object_id: 1,
                rep_kind: RenderArtifactRepKind::Stick,
                geometry: handle(21),
                draw: RenderArtifactDraw::Instances {
                    topology: RenderArtifactInstanceTopology::Cylinders,
                    count: None,
                    indirect: Some(handle(23)),
                    element_count: 0,
                    max_element_count: 7,
                },
                atom_offset: 0,
                atom_count: 5,
                material_rgba: [0.0, 1.0, 0.0, 1.0],
                transparency: 0.25,
            },
            RenderArtifactRepDescriptor {
                object_id: 1,
                rep_kind: RenderArtifactRepKind::Line,
                geometry: handle(31),
                draw: RenderArtifactDraw::Instances {
                    topology: RenderArtifactInstanceTopology::Lines,
                    count: None,
                    indirect: Some(handle(33)),
                    element_count: 0,
                    max_element_count: 11,
                },
                atom_offset: 0,
                atom_count: 5,
                material_rgba: [0.0, 0.0, 1.0, 1.0],
                transparency: 0.0,
            },
        ],
    };

    snapshot
        .buffers
        .extend([13, 23, 33].map(|id| RenderArtifactBufferDescriptor {
            handle: handle(id),
            role: RenderArtifactBufferRole::IndirectDraw,
            stride: 16,
            size: 16,
            element_count: 1,
        }));
    let plan = plan_artifact_primitives(&snapshot).expect("plan");

    assert_eq!(plan.counts.spheres, 5);
    assert_eq!(plan.counts.cylinders, 11);
    assert_eq!(plan.counts.capsules, 7);
    assert_eq!(plan.counts.triangles, 0);
    assert_eq!(plan.sphere_reps[0].rep_slot, 0);
    assert_eq!(
        plan.sphere_reps[0].geometry_binding_size,
        5 * SPHERE_INSTANCE_STRIDE
    );
    assert_eq!(plan.capsule_reps[0].rep_slot, 1);
    assert_eq!(
        plan.capsule_reps[0].geometry_binding_size,
        7 * STICK_INSTANCE_STRIDE
    );
    assert_eq!(plan.cylinder_reps[0].rep_slot, 2);
    assert_eq!(plan.cylinder_reps[0].indirect, Some(handle(33)));
    assert_eq!(
        plan.cylinder_reps[0].geometry_binding_size,
        11 * LINE_INSTANCE_STRIDE
    );
    assert_eq!(plan.counts.primitive_count().expect("primitive count"), 23);
    snapshot.buffers.last_mut().unwrap().size = 4;
    assert!(
        matches!(plan_artifact_primitives(&snapshot), Err(message) if message.contains("instance draw args"))
    );
}

#[test]
fn artifact_plan_skips_undersized_instance_geometry() {
    let snapshot = RenderArtifactSnapshotDescriptor {
        snapshot_id: 1,
        layout_version: patinae_render::RENDER_ARTIFACT_LAYOUT_VERSION,
        scene_generation: 7,
        scene_bounds_min: [0.0, 0.0, 0.0],
        scene_bounds_max: [1.0, 1.0, 1.0],
        cull_pass_initialized: true,
        device_limits: fixture_limits(4096, 4096),
        buffers: vec![
            RenderArtifactBufferDescriptor {
                handle: handle(10),
                role: RenderArtifactBufferRole::SceneColorLut,
                size: 64,
                stride: COLOR_LUT_STRIDE,
                element_count: 1,
            },
            RenderArtifactBufferDescriptor {
                handle: handle(21),
                role: RenderArtifactBufferRole::StickInstances,
                size: EMPTY_STORAGE_BYTES,
                stride: STICK_INSTANCE_STRIDE,
                element_count: 1,
            },
        ],
        reps: vec![RenderArtifactRepDescriptor {
            object_id: 1,
            rep_kind: RenderArtifactRepKind::Stick,
            geometry: handle(21),
            draw: RenderArtifactDraw::Instances {
                topology: RenderArtifactInstanceTopology::Cylinders,
                count: None,
                indirect: Some(handle(23)),
                element_count: 0,
                max_element_count: 1,
            },
            atom_offset: 0,
            atom_count: 2,
            material_rgba: [0.0, 1.0, 0.0, 1.0],
            transparency: 0.0,
        }],
    };

    let plan = plan_artifact_primitives(&snapshot).expect("plan");

    assert_eq!(plan.counts.cylinders, 0);
    assert_eq!(plan.counts.capsules, 0);
    assert!(plan.cylinder_reps.is_empty());
    assert!(plan.capsule_reps.is_empty());
    assert_eq!(plan.counts.primitive_count().expect("primitive count"), 0);
}

#[test]
fn artifact_plan_accepts_indirect_surface_capacity() {
    let surface_capacity = 4_000_000;
    let snapshot = RenderArtifactSnapshotDescriptor {
        snapshot_id: 1,
        layout_version: patinae_render::RENDER_ARTIFACT_LAYOUT_VERSION,
        scene_generation: 7,
        scene_bounds_min: [0.0, 0.0, 0.0],
        scene_bounds_max: [1.0, 1.0, 1.0],
        cull_pass_initialized: true,
        device_limits: fixture_limits(mib_to_bytes(128), mib_to_bytes(128)),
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
                size: surface_capacity * STD_VERTEX_STRIDE,
                stride: STD_VERTEX_STRIDE,
                element_count: surface_capacity,
            },
            super::index_descriptor(111, surface_capacity),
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
                vertex_count: (surface_capacity) as u32,
                index_count: RenderArtifactIndexCount::Indirect {
                    buffer: handle(12),
                    capacity: (surface_capacity) as u32,
                },
                owners: CornerOwners::Provoking,
            }),
            atom_offset: 5,
            atom_count: 8,
            material_rgba: [0.5, 0.5, 0.5, 1.0],
            transparency: 0.5,
        }],
    };

    let plan = plan_artifact_primitives(&snapshot).expect("plan");

    assert_eq!(plan.counts.triangles, 1_333_333);
    assert_eq!(plan.triangle_reps[0].rep_slot, 6);
    assert_eq!(plan.triangle_reps[0].corner_count(), 3_999_999);
    assert_eq!(plan.triangle_reps[0].visibility_counter_index, Some(0));
    assert_eq!(
        plan.triangle_reps[0].geometry_binding_size,
        surface_capacity * STD_VERTEX_STRIDE
    );
}

#[test]
fn artifact_plan_rejects_direct_triangle_count_not_divisible_by_three() {
    let snapshot = RenderArtifactSnapshotDescriptor {
        snapshot_id: 1,
        layout_version: patinae_render::RENDER_ARTIFACT_LAYOUT_VERSION,
        scene_generation: 7,
        scene_bounds_min: [0.0, 0.0, 0.0],
        scene_bounds_max: [1.0, 1.0, 1.0],
        cull_pass_initialized: true,
        device_limits: fixture_limits(4096, 4096),
        buffers: vec![
            RenderArtifactBufferDescriptor {
                handle: handle(10),
                role: RenderArtifactBufferRole::SceneColorLut,
                size: 64,
                stride: COLOR_LUT_STRIDE,
                element_count: 1,
            },
            RenderArtifactBufferDescriptor {
                handle: handle(11),
                role: RenderArtifactBufferRole::StdVertices,
                size: 4 * STD_VERTEX_STRIDE,
                stride: STD_VERTEX_STRIDE,
                element_count: 4,
            },
            super::index_descriptor(111, 4),
        ],
        reps: vec![RenderArtifactRepDescriptor {
            object_id: 1,
            rep_kind: RenderArtifactRepKind::Cartoon,
            geometry: handle(11),
            draw: RenderArtifactDraw::IndexedMesh(RenderArtifactIndexRange {
                topology: MeshTopology::Triangles,
                indices: handle(111),
                first_index: 0,
                first_vertex: 0,
                base_vertex: 0,
                vertex_count: 4,
                index_count: RenderArtifactIndexCount::Direct(4),
                owners: CornerOwners::PerCorner,
            }),
            atom_offset: 5,
            atom_count: 1,
            material_rgba: [1.0, 0.0, 0.0, 1.0],
            transparency: 0.0,
        }],
    };

    let err = match plan_artifact_primitives(&snapshot) {
        Ok(_) => panic!("plan should fail"),
        Err(err) => err,
    };

    assert!(err.contains("corner count 4 is not divisible by 3"));
}

#[test]
fn artifact_plan_rejects_uninitialized_cull_counts() {
    let snapshot = RenderArtifactSnapshotDescriptor {
        snapshot_id: 1,
        layout_version: patinae_render::RENDER_ARTIFACT_LAYOUT_VERSION,
        scene_generation: 7,
        scene_bounds_min: [0.0, 0.0, 0.0],
        scene_bounds_max: [1.0, 1.0, 1.0],
        cull_pass_initialized: false,
        device_limits: fixture_limits(4096, 4096),
        buffers: vec![RenderArtifactBufferDescriptor {
            handle: handle(10),
            role: RenderArtifactBufferRole::SceneColorLut,
            size: 64,
            stride: COLOR_LUT_STRIDE,
            element_count: 1,
        }],
        reps: vec![RenderArtifactRepDescriptor {
            object_id: 1,
            rep_kind: RenderArtifactRepKind::Sphere,
            geometry: handle(11),
            draw: RenderArtifactDraw::Instances {
                topology: RenderArtifactInstanceTopology::Spheres,
                count: None,
                indirect: Some(handle(13)),
                element_count: 0,
                max_element_count: 5,
            },
            atom_offset: 0,
            atom_count: 5,
            material_rgba: [1.0, 0.0, 0.0, 1.0],
            transparency: 0.0,
        }],
    };

    let err = match plan_artifact_primitives(&snapshot) {
        Ok(_) => panic!("plan should fail"),
        Err(err) => err,
    };

    assert!(err.contains("cull pass is not initialized"));
}

#[cfg(test)]
fn indexed_triangle_snapshot(
    rep_kind: RenderArtifactRepKind,
    corners: u64,
    indexing: RenderArtifactIndexRange,
) -> RenderArtifactSnapshotDescriptor {
    RenderArtifactSnapshotDescriptor {
        snapshot_id: 1,
        layout_version: patinae_render::RENDER_ARTIFACT_LAYOUT_VERSION,
        scene_generation: 7,
        scene_bounds_min: [0.0; 3],
        scene_bounds_max: [1.0; 3],
        cull_pass_initialized: true,
        device_limits: fixture_limits(1 << 20, 1 << 20),
        buffers: vec![
            RenderArtifactBufferDescriptor {
                handle: handle(10),
                role: RenderArtifactBufferRole::SceneColorLut,
                size: 64,
                stride: COLOR_LUT_STRIDE,
                element_count: 1,
            },
            scene_atoms_descriptor(11, 4),
            RenderArtifactBufferDescriptor {
                handle: handle(20),
                role: RenderArtifactBufferRole::StdVertices,
                size: 1000 * STD_VERTEX_STRIDE,
                stride: STD_VERTEX_STRIDE,
                element_count: 1000,
            },
            RenderArtifactBufferDescriptor {
                handle: handle(21),
                role: RenderArtifactBufferRole::Indices,
                size: 600 * TRIANGLE_INDEX_STRIDE,
                stride: TRIANGLE_INDEX_STRIDE,
                element_count: 600,
            },
        ],
        reps: vec![RenderArtifactRepDescriptor {
            object_id: 1,
            rep_kind,
            geometry: handle(20),
            draw: RenderArtifactDraw::IndexedMesh(RenderArtifactIndexRange {
                owners: if rep_kind == RenderArtifactRepKind::Surface {
                    CornerOwners::Provoking
                } else {
                    CornerOwners::PerCorner
                },
                index_count: RenderArtifactIndexCount::Direct(corners as u32),
                ..indexing
            }),
            atom_offset: 2,
            atom_count: 2,
            material_rgba: [1.0; 4],
            transparency: 0.0,
        }],
    }
}

#[cfg(test)]
fn tile_range() -> RenderArtifactIndexRange {
    RenderArtifactIndexRange {
        topology: MeshTopology::Triangles,
        owners: CornerOwners::Provoking,
        indices: handle(21),
        index_count: RenderArtifactIndexCount::Direct(96),
        first_index: 300,
        base_vertex: 0,
        first_vertex: 100,
        vertex_count: 50,
    }
}

#[test]
fn surface_visibility_assigns_gpu_cursor_metadata_without_compacting_cpu_offsets() {
    let mut snapshot = indexed_triangle_snapshot(RenderArtifactRepKind::Cartoon, 6, tile_range());
    let surface = indexed_triangle_snapshot(RenderArtifactRepKind::Surface, 9, tile_range());
    let empty = indexed_triangle_snapshot(RenderArtifactRepKind::Surface, 0, tile_range());
    snapshot.reps.extend(empty.reps);
    snapshot.reps.push(surface.reps[0].clone());
    snapshot.reps.extend(surface.reps);

    let plan = plan_artifact_primitives(&snapshot).unwrap();
    assert_eq!(plan.counts.triangles, 8);
    assert_eq!(plan.surface_rep_count, 2);
    assert_eq!(plan.surface_triangle_count, 6);
    assert_eq!(plan.direct_triangle_count(), 2);
    let [cartoon, first, second] = plan.triangle_reps.as_slice() else {
        panic!("expected three nonempty draws")
    };
    assert_eq!(
        (cartoon.triangle_offset, cartoon.visibility_counter_index),
        (0, None)
    );
    assert_eq!(
        (first.triangle_offset, first.visibility_counter_index),
        (2, Some(0))
    );
    assert_eq!(
        (second.triangle_offset, second.visibility_counter_index),
        (5, Some(1))
    );
}

#[test]
fn indexed_triangles_bind_only_the_declared_ranges() {
    for rep_kind in [
        RenderArtifactRepKind::Cartoon,
        RenderArtifactRepKind::Surface,
    ] {
        let snapshot = indexed_triangle_snapshot(rep_kind, 96, tile_range());
        let plan = plan_artifact_primitives(&snapshot).expect("indexed plan");
        let [rep] = plan.triangle_reps.as_slice() else {
            panic!("one indexed rep")
        };
        assert_eq!(
            (
                plan.counts.triangles,
                rep.triangle_count,
                rep.corner_count()
            ),
            (32, 32, 96)
        );
        // Vertices [100, 150): first byte 2400 aligns down to 2304.
        assert_eq!(rep.geometry_binding_offset, 2304);
        assert_eq!(rep.geometry_binding_size, 150 * STD_VERTEX_STRIDE - 2304);
        // Indices [300, 396): first byte 1200 aligns down to 1024.
        assert_eq!(
            rep.index_binding,
            TriangleIndexBinding {
                indices: handle(21),
                offset: 1024,
                size: 396 * TRIANGLE_INDEX_STRIDE - 1024,
            }
        );
        assert_eq!(
            rep.source,
            TriangleSourceParams {
                base_vertex: 0,
                index_word_base: 300 - 256,
                vertex_word_base: 2304 / 4,
                vertex_begin: 100,
                vertex_end: 150,
                ..TriangleSourceParams::default()
            }
        );
        assert_eq!(
            rep.visibility_counter_index.is_some(),
            rep_kind == RenderArtifactRepKind::Surface
        );
    }
}

#[test]
fn indexed_ranges_fit_the_reported_device_alignment() {
    let mut snapshot = indexed_triangle_snapshot(RenderArtifactRepKind::Surface, 96, tile_range());
    snapshot.device_limits.min_storage_buffer_offset_alignment = 16;
    snapshot.device_limits.max_storage_buffer_binding_size = 50 * STD_VERTEX_STRIDE;
    let plan = plan_artifact_primitives(&snapshot).unwrap();
    let rep = &plan.triangle_reps[0];
    assert_eq!(rep.geometry_binding_offset, 100 * STD_VERTEX_STRIDE);
    assert_eq!(rep.geometry_binding_size, 50 * STD_VERTEX_STRIDE);
    assert_eq!(rep.index_binding.offset, 300 * TRIANGLE_INDEX_STRIDE);
}

#[test]
fn indexed_triangles_skip_empty_lists() {
    let snapshot = indexed_triangle_snapshot(RenderArtifactRepKind::Surface, 0, tile_range());
    let plan = plan_artifact_primitives(&snapshot).expect("empty indexed plan");
    assert!(plan.triangle_reps.is_empty());
}

#[test]
fn indexed_triangles_reject_inconsistent_ranges_and_sources() {
    let base = || indexed_triangle_snapshot(RenderArtifactRepKind::Surface, 96, tile_range());
    type Mutation = fn(&mut RenderArtifactSnapshotDescriptor);
    fn range(s: &mut RenderArtifactSnapshotDescriptor) -> &mut RenderArtifactIndexRange {
        let RenderArtifactDraw::IndexedMesh(range) = &mut s.reps[0].draw else {
            unreachable!()
        };
        range
    }
    let cases: [(&str, Mutation); 9] = [
        ("indexed draw args", |s| {
            range(s).index_count = RenderArtifactIndexCount::Indirect {
                buffer: handle(30),
                capacity: 96,
            };
        }),
        ("not divisible by 3", |s| {
            range(s).index_count = RenderArtifactIndexCount::Direct(95);
        }),
        ("ownership", |s| range(s).owners = CornerOwners::PerCorner),
        ("declares no vertices", |s| {
            range(s).vertex_count = 0;
        }),
        ("indexed triangle geometry range", |s| {
            range(s).first_vertex = 960;
        }),
        ("triangle indices range", |s| {
            range(s).first_index = 520;
        }),
        ("triangle indices buffer role", |s| {
            s.buffers[3].role = RenderArtifactBufferRole::StdVertices;
        }),
        ("missing from the snapshot", |s| {
            range(s).indices = handle(99);
        }),
        ("storage binding limit", |s| {
            s.device_limits.max_storage_buffer_binding_size = 512;
        }),
    ];
    for (expected, mutate) in cases {
        let mut snapshot = base();
        mutate(&mut snapshot);
        let error = plan_artifact_primitives(&snapshot)
            .err()
            .unwrap_or_else(|| panic!("{expected}: plan must fail"));
        assert!(error.contains(expected), "{expected}: {error}");
    }
}

#[test]
fn repeated_index_ranges_keep_distinct_bases_and_output_offsets() {
    let mut snapshot = indexed_triangle_snapshot(RenderArtifactRepKind::Ribbon, 96, tile_range());
    let mut next = snapshot.reps[0].clone();
    let RenderArtifactDraw::IndexedMesh(range) = &mut next.draw else {
        unreachable!()
    };
    range.first_vertex += 50;
    range.base_vertex = 50;
    snapshot.reps.push(next);
    let plan = plan_artifact_primitives(&snapshot).unwrap();
    let [a, b] = plan.triangle_reps.as_slice() else {
        panic!("two draws")
    };
    assert_eq!(a.index_binding, b.index_binding);
    assert_eq!((a.source.base_vertex, b.source.base_vertex), (0, 50));
    assert_eq!(
        (a.triangle_offset, b.triangle_offset, plan.counts.triangles),
        (0, 32, 64)
    );
}
