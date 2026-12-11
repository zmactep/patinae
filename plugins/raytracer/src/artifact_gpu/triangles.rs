use super::reps::ArtifactPlan;

pub(super) fn prepare_triangle_gpu_metadata(plan: &mut ArtifactPlan<'_>) -> Result<usize, String> {
    let mut counter_index = 0_u32;

    for rep in &mut plan.triangle_reps {
        if rep.uses_surface_visibility_culling() {
            rep.visibility_counter_index = Some(counter_index);
            counter_index = counter_index
                .checked_add(1)
                .ok_or_else(|| "surface visibility counter index overflow".to_string())?;
        }
    }

    Ok(counter_index as usize)
}

#[cfg(test)]
use super::layout::{COLOR_LUT_STRIDE, STD_VERTEX_STRIDE};

#[cfg(test)]
use patinae_scene::{
    RenderArtifactBufferDescriptor, RenderArtifactBufferRole, RenderArtifactPrimitiveTopology,
    RenderArtifactRepDescriptor, RenderArtifactRepKind, RenderArtifactSnapshotDescriptor,
};

#[cfg(test)]
use super::{fixture_limits, handle, plan, scene_atoms_descriptor};

#[test]
fn surface_visibility_assigns_gpu_cursor_metadata_without_compacting_cpu_offsets() {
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
            scene_atoms_descriptor(90, 16),
            RenderArtifactBufferDescriptor {
                handle: handle(11),
                role: RenderArtifactBufferRole::StdVertices,
                size: 6 * STD_VERTEX_STRIDE,
                stride: STD_VERTEX_STRIDE,
                element_count: 6,
            },
            RenderArtifactBufferDescriptor {
                handle: handle(12),
                role: RenderArtifactBufferRole::StdVertices,
                size: 9 * STD_VERTEX_STRIDE,
                stride: STD_VERTEX_STRIDE,
                element_count: 9,
            },
        ],
        reps: vec![
            RenderArtifactRepDescriptor {
                object_id: 1,
                rep_kind: RenderArtifactRepKind::Cartoon,
                topology: RenderArtifactPrimitiveTopology::TriangleList,
                geometry: handle(11),
                count: None,
                indirect: None,
                element_count: 6,
                max_element_count: 6,
                atom_offset: 5,
                atom_count: 1,
                material_rgba: [1.0, 0.0, 0.0, 1.0],
                transparency: 0.0,
                indexing: None,
            },
            RenderArtifactRepDescriptor {
                object_id: 1,
                rep_kind: RenderArtifactRepKind::Surface,
                topology: RenderArtifactPrimitiveTopology::TriangleList,
                geometry: handle(12),
                count: None,
                indirect: None,
                element_count: 9,
                max_element_count: 9,
                atom_offset: 6,
                atom_count: 1,
                material_rgba: [0.5, 0.5, 0.5, 1.0],
                transparency: 0.25,
                indexing: None,
            },
        ],
    };
    let mut plan = plan::plan_artifact_primitives(&snapshot).expect("plan");

    let surface_rep_count = prepare_triangle_gpu_metadata(&mut plan).expect("surface metadata");

    assert_eq!(surface_rep_count, 1);
    assert_eq!(plan.triangle_count, 5);
    assert_eq!(plan.triangle_reps.len(), 2);
    assert_eq!(plan.triangle_reps[0].triangle_offset, 0);
    assert_eq!(plan.triangle_reps[0].triangle_count, 2);
    assert_eq!(plan.triangle_reps[0].visibility_counter_index, None);
    assert_eq!(plan.triangle_reps[1].triangle_offset, 2);
    assert_eq!(plan.triangle_reps[1].triangle_count, 3);
    assert_eq!(plan.triangle_reps[1].source_triangle_count(), 3);
    assert_eq!(plan.triangle_reps[1].visibility_counter_index, Some(0));
    assert_eq!(
        plan.triangle_reps[1].geometry_binding_size,
        9 * STD_VERTEX_STRIDE
    );
}
