use patinae_scene::{
    RenderArtifactBufferDescriptor, RenderArtifactBufferRole, RenderArtifactIndexRange,
    RenderArtifactPrimitiveTopology, RenderArtifactRepDescriptor, RenderArtifactRepKind,
    RenderArtifactSnapshotDescriptor,
};

use super::layout::{
    TriangleSourceParams, ATOM_STRIDE, COLOR_LUT_STRIDE, LINE_INSTANCE_STRIDE,
    MAX_ENCODED_PRIMITIVE_INDEX, RAY_LINE_RADIUS, SPHERE_INSTANCE_STRIDE, STD_VERTEX_STRIDE,
    STICK_INSTANCE_STRIDE, TRIANGLE_INDEX_STRIDE,
};
use super::reps::{
    ArtifactPlan, CapsuleArtifactRep, CylinderArtifactRep, SphereArtifactRep, TriangleArtifactRep,
    TriangleIndexBinding,
};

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
    let mut sphere_count = 0_u32;
    let mut cylinder_count = 0_u32;
    let mut capsule_count = 0_u32;
    let mut triangle_count = 0_u32;
    for rep in &snapshot.reps {
        match rep.topology {
            RenderArtifactPrimitiveTopology::SphereInstances => {
                let Some(rep_slot) = sphere_rep_slot(rep.rep_kind) else {
                    reject_nonempty_rep(rep)?;
                    continue;
                };
                let instance_capacity = instance_capacity_for(rep, snapshot, "sphere")?;
                if instance_capacity == 0 {
                    continue;
                }
                let instance_capacity = effective_rep_geometry_elements(
                    snapshot,
                    rep,
                    RenderArtifactBufferRole::SphereInstances,
                    SPHERE_INSTANCE_STRIDE,
                    instance_capacity,
                    "sphere",
                )?;
                if instance_capacity == 0 {
                    continue;
                }
                let geometry_binding_size =
                    binding_size_for(instance_capacity, SPHERE_INSTANCE_STRIDE, "sphere geometry")?;
                ensure_encoded_index(instance_capacity, "sphere")?;
                sphere_reps.push(SphereArtifactRep {
                    rep,
                    sphere_offset: sphere_count,
                    instance_capacity,
                    geometry_binding_size,
                    rep_slot,
                });
                sphere_count =
                    checked_add(sphere_count, instance_capacity, "artifact sphere count")?;
            }
            RenderArtifactPrimitiveTopology::CylinderInstances => {
                let Some(rep_slot) = capsule_rep_slot(rep.rep_kind) else {
                    reject_nonempty_rep(rep)?;
                    continue;
                };
                let instance_capacity = instance_capacity_for(rep, snapshot, "capsule")?;
                if instance_capacity == 0 {
                    continue;
                }
                let instance_capacity = effective_rep_geometry_elements(
                    snapshot,
                    rep,
                    RenderArtifactBufferRole::StickInstances,
                    STICK_INSTANCE_STRIDE,
                    instance_capacity,
                    "capsule",
                )?;
                if instance_capacity == 0 {
                    continue;
                }
                let geometry_binding_size =
                    binding_size_for(instance_capacity, STICK_INSTANCE_STRIDE, "capsule geometry")?;
                ensure_encoded_index(instance_capacity, "capsule")?;
                capsule_reps.push(CapsuleArtifactRep {
                    rep,
                    capsule_offset: capsule_count,
                    instance_capacity,
                    geometry_binding_size,
                    rep_slot,
                });
                capsule_count =
                    checked_add(capsule_count, instance_capacity, "artifact capsule count")?;
            }
            RenderArtifactPrimitiveTopology::LineInstances => {
                let Some(rep_slot) = line_rep_slot(rep.rep_kind) else {
                    reject_nonempty_rep(rep)?;
                    continue;
                };
                let instance_capacity = instance_capacity_for(rep, snapshot, "line")?;
                if instance_capacity == 0 {
                    continue;
                }
                let instance_capacity = effective_rep_geometry_elements(
                    snapshot,
                    rep,
                    RenderArtifactBufferRole::LineInstances,
                    LINE_INSTANCE_STRIDE,
                    instance_capacity,
                    "line",
                )?;
                if instance_capacity == 0 {
                    continue;
                }
                let geometry_binding_size =
                    binding_size_for(instance_capacity, LINE_INSTANCE_STRIDE, "line geometry")?;
                ensure_encoded_index(instance_capacity, "line")?;
                cylinder_reps.push(CylinderArtifactRep {
                    rep,
                    cylinder_offset: cylinder_count,
                    instance_capacity,
                    geometry_binding_size,
                    rep_slot,
                    radius: RAY_LINE_RADIUS,
                });
                cylinder_count =
                    checked_add(cylinder_count, instance_capacity, "artifact cylinder count")?;
            }
            RenderArtifactPrimitiveTopology::TriangleList => {
                let Some(rep_slot) = direct_triangle_rep_slot(rep.rep_kind) else {
                    reject_nonempty_rep(rep)?;
                    continue;
                };
                if rep.count.is_some() {
                    return Err(format!(
                        "native GPU artifact ray path does not support count-buffer {:?} triangle artifacts",
                        rep.rep_kind
                    ));
                }
                let binding = match &rep.indexing {
                    Some(range) => plan_indexed_triangles(snapshot, rep, range)?,
                    None => plan_flat_triangles(snapshot, rep)?,
                };
                let Some(binding) = binding else { continue };
                let rep_triangles = binding.corners / 3;
                ensure_encoded_index(rep_triangles, "triangle")?;
                triangle_reps.push(TriangleArtifactRep {
                    rep,
                    triangle_offset: triangle_count,
                    triangle_count: rep_triangles,
                    vertex_count: binding.corners,
                    geometry_binding_offset: binding.geometry_offset,
                    geometry_binding_size: binding.geometry_size,
                    index_binding: binding.index_binding,
                    source: binding.source,
                    rep_slot,
                    visibility_counter_index: None,
                });
                triangle_count = triangle_count
                    .checked_add(rep_triangles)
                    .ok_or_else(|| "artifact triangle count overflow".to_string())?;
            }
            RenderArtifactPrimitiveTopology::LineList => {
                if rep.max_element_count > 0 || rep.element_count > 0 {
                    return Err(format!(
                        "native GPU artifact ray path does not yet support {:?} line-list artifacts",
                        rep.rep_kind
                    ));
                }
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
        sphere_count,
        cylinder_count,
        capsule_count,
        triangle_count,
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

/// Buffer ranges and shader parameters for one triangle-list draw.
#[derive(Debug, PartialEq, Eq)]
struct TriangleBindings {
    corners: u32,
    geometry_offset: u64,
    geometry_size: u64,
    index_binding: Option<TriangleIndexBinding>,
    source: TriangleSourceParams,
}

fn plan_flat_triangles(
    snapshot: &RenderArtifactSnapshotDescriptor,
    rep: &RenderArtifactRepDescriptor,
) -> Result<Option<TriangleBindings>, String> {
    let requested_vertex_count = triangle_vertex_count_for(rep)?;
    if requested_vertex_count == 0 {
        return Ok(None);
    }
    if rep.indirect.is_none() && requested_vertex_count % 3 != 0 {
        return Err(format!(
            "{:?} artifact vertex count {} is not divisible by 3",
            rep.rep_kind, requested_vertex_count
        ));
    }
    let effective_vertex_count = effective_rep_geometry_elements(
        snapshot,
        rep,
        RenderArtifactBufferRole::StdVertices,
        STD_VERTEX_STRIDE,
        requested_vertex_count,
        "triangle",
    )?;
    if rep.indirect.is_none() && effective_vertex_count % 3 != 0 {
        return Err(format!(
            "{:?} artifact vertex count {} is not divisible by 3",
            rep.rep_kind, effective_vertex_count
        ));
    }
    let vertex_count = if rep.indirect.is_some() {
        effective_vertex_count / 3 * 3
    } else {
        effective_vertex_count
    };
    if vertex_count == 0 {
        return Ok(None);
    }
    let geometry_binding_size =
        binding_size_for(vertex_count, STD_VERTEX_STRIDE, "triangle geometry")?;
    Ok(Some(TriangleBindings {
        corners: vertex_count,
        geometry_offset: 0,
        geometry_size: geometry_binding_size,
        index_binding: None,
        source: TriangleSourceParams::default(),
    }))
}

/// Validates an indexed triangle artifact and binds only its declared ranges.
///
/// The corner count is direct (`element_count`); indices are absolute vertex
/// numbers that the shaders check against `[first_vertex, first_vertex + vertex_count)`.
/// Nothing is expanded: both bindings cover exactly the declared ranges, widened
/// at the front to the storage offset alignment. Returns `None` for an empty list.
fn plan_indexed_triangles(
    snapshot: &RenderArtifactSnapshotDescriptor,
    rep: &RenderArtifactRepDescriptor,
    indexing: &RenderArtifactIndexRange,
) -> Result<Option<TriangleBindings>, String> {
    let kind = rep.rep_kind;
    if rep.indirect.is_some() {
        return Err(format!(
            "{kind:?} indexed triangle artifact must use a direct corner count, not indirect draw args"
        ));
    }
    if rep.element_count > rep.max_element_count {
        return Err(format!(
            "{kind:?} indexed triangle artifact corner count {} exceeds capacity {}",
            rep.element_count, rep.max_element_count
        ));
    }
    let corners = u32::try_from(rep.element_count)
        .map_err(|_| format!("{kind:?} indexed triangle corner count exceeds u32"))?;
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
        RenderArtifactBufferRole::TriangleIndices,
        TRIANGLE_INDEX_STRIDE,
        kind,
        "triangle indices",
    )?;
    let index_end = u64::from(indexing.first_index) + u64::from(corners);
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
    Ok(Some(TriangleBindings {
        corners,
        geometry_offset,
        geometry_size,
        index_binding: Some(TriangleIndexBinding {
            indices: indexing.indices,
            offset: index_offset,
            size: index_size,
        }),
        source: TriangleSourceParams {
            index_mode: 1,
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
/// Unlike flat geometry, an indexed range is never clamped: indices address it
/// absolutely, so a range outside the buffer or the binding limit is an error.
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
    if end > available {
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
    if size > max_binding {
        return Err(format!(
            "{kind:?} {label} binding of {size} bytes exceeds the storage binding limit {max_binding}"
        ));
    }
    Ok((offset, size))
}

fn sphere_rep_slot(kind: RenderArtifactRepKind) -> Option<u32> {
    match kind {
        RenderArtifactRepKind::Sphere => Some(0),
        _ => None,
    }
}

fn capsule_rep_slot(kind: RenderArtifactRepKind) -> Option<u32> {
    match kind {
        RenderArtifactRepKind::Stick => Some(1),
        _ => None,
    }
}

fn line_rep_slot(kind: RenderArtifactRepKind) -> Option<u32> {
    match kind {
        RenderArtifactRepKind::Line => Some(2),
        _ => None,
    }
}

fn direct_triangle_rep_slot(kind: RenderArtifactRepKind) -> Option<u32> {
    match kind {
        RenderArtifactRepKind::Cartoon => Some(4),
        RenderArtifactRepKind::Ribbon => Some(5),
        RenderArtifactRepKind::Surface => Some(6),
        _ => None,
    }
}

fn reject_nonempty_rep(rep: &RenderArtifactRepDescriptor) -> Result<(), String> {
    if rep.max_element_count > 0 || rep.element_count > 0 {
        return Err(format!(
            "native GPU artifact ray path does not yet support {:?} {:?} artifacts",
            rep.rep_kind, rep.topology
        ));
    }
    Ok(())
}

fn instance_capacity_for(
    rep: &RenderArtifactRepDescriptor,
    snapshot: &RenderArtifactSnapshotDescriptor,
    label: &str,
) -> Result<u32, String> {
    if rep.indirect.is_some() {
        if !snapshot.cull_pass_initialized {
            return Err(format!(
                "render artifact snapshot cull pass is not initialized for {:?} {} artifacts",
                rep.rep_kind, label
            ));
        }
        return u32::try_from(rep.max_element_count)
            .map_err(|_| format!("{label} artifact capacity exceeds u32"));
    }
    if rep.count.is_some() {
        return Err(format!(
            "native GPU artifact ray path requires indirect draw args for {:?} {} artifacts",
            rep.rep_kind, label
        ));
    }
    u32::try_from(rep.element_count).map_err(|_| format!("{label} artifact count exceeds u32"))
}

fn triangle_vertex_count_for(rep: &RenderArtifactRepDescriptor) -> Result<u32, String> {
    let count = if rep.indirect.is_some() {
        rep.max_element_count
    } else {
        rep.element_count
    };
    u32::try_from(count).map_err(|_| "artifact vertex count exceeds u32".to_string())
}

fn ensure_encoded_index(count: u32, label: &str) -> Result<(), String> {
    if count > MAX_ENCODED_PRIMITIVE_INDEX {
        return Err(format!(
            "{label} primitive count {count} exceeds BVH encoding limit {MAX_ENCODED_PRIMITIVE_INDEX}",
        ));
    }
    Ok(())
}

fn checked_add(lhs: u32, rhs: u32, label: &str) -> Result<u32, String> {
    lhs.checked_add(rhs)
        .ok_or_else(|| format!("{label} overflow"))
}

fn binding_size_for(elements: u32, stride: u64, label: &str) -> Result<u64, String> {
    u64::from(elements)
        .checked_mul(stride)
        .ok_or_else(|| format!("{label} binding size overflow"))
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
    for version in [2, 3, u32::MAX] {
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
        ],
        reps: vec![RenderArtifactRepDescriptor {
            object_id: 1,
            rep_kind: RenderArtifactRepKind::Cartoon,
            topology: RenderArtifactPrimitiveTopology::TriangleList,
            geometry: handle(11),
            count: None,
            indirect: None,
            element_count: 3,
            max_element_count: 3,
            atom_offset: 5,
            atom_count: 1,
            material_rgba: [1.0, 0.0, 0.0, 1.0],
            transparency: 0.0,
            indexing: None,
        }],
    };

    let plan = plan_artifact_primitives(&snapshot).expect("plan");

    assert_eq!(plan.color_lut, handle(10));
    assert_eq!(plan.scene_atoms, Some(handle(90)));
    assert_eq!(plan.triangle_count, 1);
    assert_eq!(plan.triangle_reps[0].rep_slot, 4);
    assert_eq!(plan.primitive_count().expect("primitive count"), 1);
}

#[test]
fn artifact_plan_accepts_native_instance_artifacts() {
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
                topology: RenderArtifactPrimitiveTopology::SphereInstances,
                geometry: handle(11),
                count: Some(handle(12)),
                indirect: Some(handle(13)),
                element_count: 0,
                max_element_count: 5,
                atom_offset: 0,
                atom_count: 5,
                material_rgba: [1.0, 0.0, 0.0, 1.0],
                transparency: 0.0,
                indexing: None,
            },
            RenderArtifactRepDescriptor {
                object_id: 1,
                rep_kind: RenderArtifactRepKind::Stick,
                topology: RenderArtifactPrimitiveTopology::CylinderInstances,
                geometry: handle(21),
                count: Some(handle(22)),
                indirect: Some(handle(23)),
                element_count: 0,
                max_element_count: 7,
                atom_offset: 0,
                atom_count: 5,
                material_rgba: [0.0, 1.0, 0.0, 1.0],
                transparency: 0.25,
                indexing: None,
            },
            RenderArtifactRepDescriptor {
                object_id: 1,
                rep_kind: RenderArtifactRepKind::Line,
                topology: RenderArtifactPrimitiveTopology::LineInstances,
                geometry: handle(31),
                count: Some(handle(32)),
                indirect: Some(handle(33)),
                element_count: 0,
                max_element_count: 11,
                atom_offset: 0,
                atom_count: 5,
                material_rgba: [0.0, 0.0, 1.0, 1.0],
                transparency: 0.0,
                indexing: None,
            },
        ],
    };

    let plan = plan_artifact_primitives(&snapshot).expect("plan");

    assert_eq!(plan.sphere_count, 5);
    assert_eq!(plan.cylinder_count, 11);
    assert_eq!(plan.capsule_count, 7);
    assert_eq!(plan.triangle_count, 0);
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
    assert_eq!(plan.cylinder_reps[0].radius, RAY_LINE_RADIUS);
    assert_eq!(
        plan.cylinder_reps[0].geometry_binding_size,
        11 * LINE_INSTANCE_STRIDE
    );
    assert_eq!(plan.primitive_count().expect("primitive count"), 23);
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
            topology: RenderArtifactPrimitiveTopology::CylinderInstances,
            geometry: handle(21),
            count: Some(handle(22)),
            indirect: Some(handle(23)),
            element_count: 0,
            max_element_count: 1,
            atom_offset: 0,
            atom_count: 2,
            material_rgba: [0.0, 1.0, 0.0, 1.0],
            transparency: 0.0,
            indexing: None,
        }],
    };

    let plan = plan_artifact_primitives(&snapshot).expect("plan");

    assert_eq!(plan.cylinder_count, 0);
    assert_eq!(plan.capsule_count, 0);
    assert!(plan.cylinder_reps.is_empty());
    assert!(plan.capsule_reps.is_empty());
    assert_eq!(plan.primitive_count().expect("primitive count"), 0);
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
        ],
        reps: vec![RenderArtifactRepDescriptor {
            object_id: 1,
            rep_kind: RenderArtifactRepKind::Surface,
            topology: RenderArtifactPrimitiveTopology::TriangleList,
            geometry: handle(11),
            count: None,
            indirect: Some(handle(12)),
            element_count: 0,
            max_element_count: surface_capacity,
            atom_offset: 5,
            atom_count: 8,
            material_rgba: [0.5, 0.5, 0.5, 1.0],
            transparency: 0.5,
            indexing: None,
        }],
    };

    let plan = plan_artifact_primitives(&snapshot).expect("plan");

    assert_eq!(plan.triangle_count, 1_333_333);
    assert_eq!(plan.triangle_reps[0].rep_slot, 6);
    assert_eq!(plan.triangle_reps[0].vertex_count, 3_999_999);
    assert_eq!(plan.triangle_reps[0].visibility_counter_index, None);
    assert_eq!(
        plan.triangle_reps[0].geometry_binding_size,
        3_999_999 * STD_VERTEX_STRIDE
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
        ],
        reps: vec![RenderArtifactRepDescriptor {
            object_id: 1,
            rep_kind: RenderArtifactRepKind::Cartoon,
            topology: RenderArtifactPrimitiveTopology::TriangleList,
            geometry: handle(11),
            count: None,
            indirect: None,
            element_count: 4,
            max_element_count: 4,
            atom_offset: 5,
            atom_count: 1,
            material_rgba: [1.0, 0.0, 0.0, 1.0],
            transparency: 0.0,
            indexing: None,
        }],
    };

    let err = match plan_artifact_primitives(&snapshot) {
        Ok(_) => panic!("plan should fail"),
        Err(err) => err,
    };

    assert!(err.contains("Cartoon artifact vertex count 4 is not divisible by 3"));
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
            topology: RenderArtifactPrimitiveTopology::SphereInstances,
            geometry: handle(11),
            count: Some(handle(12)),
            indirect: Some(handle(13)),
            element_count: 0,
            max_element_count: 5,
            atom_offset: 0,
            atom_count: 5,
            material_rgba: [1.0, 0.0, 0.0, 1.0],
            transparency: 0.0,
            indexing: None,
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
                role: RenderArtifactBufferRole::TriangleIndices,
                size: 600 * TRIANGLE_INDEX_STRIDE,
                stride: TRIANGLE_INDEX_STRIDE,
                element_count: 600,
            },
        ],
        reps: vec![RenderArtifactRepDescriptor {
            object_id: 1,
            rep_kind,
            topology: RenderArtifactPrimitiveTopology::TriangleList,
            geometry: handle(20),
            count: None,
            indirect: None,
            element_count: corners,
            max_element_count: corners,
            atom_offset: 2,
            atom_count: 2,
            material_rgba: [1.0; 4],
            transparency: 0.0,
            indexing: Some(indexing),
        }],
    }
}

#[cfg(test)]
fn tile_range() -> RenderArtifactIndexRange {
    RenderArtifactIndexRange {
        indices: handle(21),
        first_index: 300,
        first_vertex: 100,
        vertex_count: 50,
    }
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
            (plan.triangle_count, rep.triangle_count, rep.vertex_count),
            (32, 32, 96)
        );
        // Vertices [100, 150): first byte 2400 aligns down to 2304.
        assert_eq!(rep.geometry_binding_offset, 2304);
        assert_eq!(rep.geometry_binding_size, 150 * STD_VERTEX_STRIDE - 2304);
        // Indices [300, 396): first byte 1200 aligns down to 1024.
        assert_eq!(
            rep.index_binding,
            Some(TriangleIndexBinding {
                indices: handle(21),
                offset: 1024,
                size: 396 * TRIANGLE_INDEX_STRIDE - 1024,
            })
        );
        assert_eq!(
            rep.source,
            TriangleSourceParams {
                index_mode: 1,
                index_word_base: 300 - 256,
                vertex_word_base: 2304 / 4,
                vertex_begin: 100,
                vertex_end: 150,
                ..TriangleSourceParams::default()
            }
        );
        assert_eq!(rep.source_triangle_count(), 32);
        assert_eq!(
            rep.uses_surface_visibility_culling(),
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
    assert_eq!(
        rep.index_binding.unwrap().offset,
        300 * TRIANGLE_INDEX_STRIDE
    );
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
    let cases: [(&str, Mutation); 9] = [
        ("indirect draw args", |s| {
            s.reps[0].indirect = Some(handle(30))
        }),
        ("not divisible by 3", |s| {
            s.reps[0].element_count = 95;
            s.reps[0].max_element_count = 95;
        }),
        ("exceeds capacity", |s| s.reps[0].max_element_count = 93),
        ("declares no vertices", |s| {
            s.reps[0].indexing.as_mut().unwrap().vertex_count = 0;
        }),
        ("indexed triangle geometry range", |s| {
            s.reps[0].indexing.as_mut().unwrap().first_vertex = 960;
        }),
        ("triangle indices range", |s| {
            s.reps[0].indexing.as_mut().unwrap().first_index = 520;
        }),
        ("triangle indices buffer role", |s| {
            s.buffers[3].role = RenderArtifactBufferRole::StdVertices;
        }),
        ("missing from the snapshot", |s| {
            s.reps[0].indexing.as_mut().unwrap().indices = handle(99);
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
fn indexed_and_flat_triangles_share_the_output_layout() {
    let mut snapshot = indexed_triangle_snapshot(RenderArtifactRepKind::Cartoon, 96, tile_range());
    snapshot.buffers.push(RenderArtifactBufferDescriptor {
        handle: handle(40),
        role: RenderArtifactBufferRole::StdVertices,
        size: 9 * STD_VERTEX_STRIDE,
        stride: STD_VERTEX_STRIDE,
        element_count: 9,
    });
    let mut flat = snapshot.reps[0].clone();
    flat.rep_kind = RenderArtifactRepKind::Surface;
    flat.geometry = handle(40);
    flat.element_count = 9;
    flat.max_element_count = 9;
    flat.indexing = None;
    snapshot.reps.insert(0, flat);

    let plan = plan_artifact_primitives(&snapshot).expect("mixed plan");

    assert_eq!(plan.triangle_count, 3 + 32);
    let [flat, indexed] = plan.triangle_reps.as_slice() else {
        panic!("two triangle reps")
    };
    assert_eq!((flat.triangle_offset, flat.triangle_count), (0, 3));
    assert_eq!(flat.index_binding, None);
    assert_eq!(flat.source, TriangleSourceParams::default());
    assert_eq!(
        (flat.geometry_binding_offset, flat.geometry_binding_size),
        (0, 9 * STD_VERTEX_STRIDE)
    );
    assert_eq!((indexed.triangle_offset, indexed.triangle_count), (3, 32));
}
