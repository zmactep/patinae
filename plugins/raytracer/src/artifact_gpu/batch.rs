use patinae_plugin::prelude::ViewerLike;
use patinae_scene::{
    GpuBatchCommand, GpuBindGroupDescriptor, GpuBindGroupLayoutDescriptor, GpuBufferBindingType,
    GpuComputePipelineDescriptor, GpuHandle, GpuPipelineLayoutDescriptor,
    GpuShaderModuleDescriptor,
};

use super::dispatch::dispatch_grid_for;
use super::layout::{
    ArtifactInstanceParams, ArtifactTriangleParams, ArtifactVisibleTriangleParams,
    PrimitiveBuffers, RAY_LINE_RADIUS,
};
use super::reps::{ArtifactPlan, TriangleArtifactRep};
use super::resources::{buffer_entry, create_buffer, storage_layout, uniform_usage};
use super::visibility::SurfaceVisibility;
use crate::gpu::RaytraceParams;
use crate::shaders;
use patinae_scene::GpuBufferBindingType::{StorageReadOnly, StorageReadWrite, Uniform};

#[derive(Clone, Copy)]
struct BuildPipeline {
    pipeline: GpuHandle,
    layout: GpuHandle,
    params_buffer: GpuHandle,
}

#[derive(Clone, Copy)]
pub(super) struct TriangleBuildWindow {
    pub(super) source_triangle_start: u32,
    pub(super) source_triangle_count: u32,
    pub(super) triangle_offset: u32,
    pub(super) output_triangle_count: u32,
    pub(super) counter_index: Option<u32>,
}

impl TriangleBuildWindow {
    pub(super) fn full(rep: &TriangleArtifactRep<'_>, triangle_offset: u32) -> Self {
        Self {
            source_triangle_start: 0,
            source_triangle_count: rep.triangle_count,
            triangle_offset,
            output_triangle_count: rep.triangle_count,
            counter_index: rep.visibility_counter_index,
        }
    }
}

pub(super) fn build_instances(
    viewer: &mut dyn ViewerLike,
    plan: &ArtifactPlan<'_>,
    buffers: PrimitiveBuffers,
    max_dispatch_dimension: u32,
    batch_commands: &mut Vec<GpuBatchCommand>,
) -> Result<(), String> {
    for (reps, output, entry_point, shader) in [
        (
            &plan.sphere_reps,
            buffers.spheres,
            "build_spheres",
            shaders::artifact_spheres as fn() -> String,
        ),
        (
            &plan.cylinder_reps,
            buffers.cylinders,
            "build_cylinders",
            shaders::artifact_line_cylinders,
        ),
        (
            &plan.capsule_reps,
            buffers.capsules,
            "build_capsules",
            shaders::artifact_stick_capsules,
        ),
    ] {
        if reps.is_empty() {
            continue;
        }
        let pipeline = build_pipeline::<ArtifactInstanceParams>(
            viewer,
            entry_point,
            shader(),
            &[
                StorageReadOnly,
                StorageReadOnly,
                StorageReadOnly,
                StorageReadWrite,
                Uniform,
            ],
        )?;
        for rep in reps {
            let grid = dispatch_grid_for(rep.instance_capacity, max_dispatch_dimension)?;
            let draw_args = rep.draw_args(viewer, "ray.artifact.instance.shader_args")?;
            let params = ArtifactInstanceParams {
                instance_capacity: rep.instance_capacity,
                output_offset: rep.offset,
                atom_offset: rep.rep.atom_offset,
                rep_slot: rep.rep_slot,
                transparency: rep.rep.transparency,
                line_radius: RAY_LINE_RADIUS,
                dispatch_width: grid.invocation_width,
                _pad0: 0,
            };
            batch_commands.push(GpuBatchCommand::WriteBuffer {
                buffer: pipeline.params_buffer,
                offset: 0,
                data: bytemuck::bytes_of(&params).to_vec(),
            });
            let bind_group = viewer.gpu_create_bind_group(GpuBindGroupDescriptor {
                label: Some(format!("ray.artifact.{entry_point}.bind_group")),
                layout: pipeline.layout,
                entries: vec![
                    buffer_entry(0, rep.rep.geometry, 0, Some(rep.geometry_binding_size)),
                    buffer_entry(1, plan.color_lut, 0, None),
                    buffer_entry(2, draw_args, 0, None),
                    buffer_entry(3, output, 0, None),
                    buffer_entry(
                        4,
                        pipeline.params_buffer,
                        0,
                        Some(std::mem::size_of::<ArtifactInstanceParams>() as u64),
                    ),
                ],
            })?;
            batch_commands.push(GpuBatchCommand::DispatchCompute {
                pipeline: pipeline.pipeline,
                bind_groups: vec![bind_group],
                workgroups: grid.workgroups,
            });
        }
    }
    Ok(())
}

/// A full draw and a streaming window use the same bindings and per-batch pipelines.
pub(super) struct TriangleBuilder<'a> {
    scene_atoms: Option<GpuHandle>,
    color_lut: GpuHandle,
    triangle_buffer: GpuHandle,
    visibility: Option<&'a SurfaceVisibility>,
    ray_params: &'a RaytraceParams,
    max_dispatch_dimension: u32,
    direct: Option<BuildPipeline>,
    visible: Option<BuildPipeline>,
}

impl<'a> TriangleBuilder<'a> {
    pub(super) fn new(
        plan: &ArtifactPlan<'_>,
        triangle_buffer: GpuHandle,
        visibility: Option<&'a SurfaceVisibility>,
        ray_params: &'a RaytraceParams,
        max_dispatch_dimension: u32,
    ) -> Self {
        Self {
            scene_atoms: plan.scene_atoms,
            color_lut: plan.color_lut,
            triangle_buffer,
            visibility,
            ray_params,
            max_dispatch_dimension,
            direct: None,
            visible: None,
        }
    }

    pub(super) fn record(
        &mut self,
        viewer: &mut dyn ViewerLike,
        rep: &TriangleArtifactRep<'_>,
        window: TriangleBuildWindow,
        batch_commands: &mut Vec<GpuBatchCommand>,
    ) -> Result<(), String> {
        if window.source_triangle_count == 0 || window.output_triangle_count == 0 {
            return Ok(());
        }
        let scene_atoms = self.scene_atoms.ok_or_else(|| {
            "render artifact snapshot is missing SceneAtoms for triangle artifacts".to_string()
        })?;
        let grid = dispatch_grid_for(window.source_triangle_count, self.max_dispatch_dimension)?;
        let draw_args = rep.draw_args(viewer, "ray.artifact.triangle.shader_args")?;
        let mut entries = vec![
            rep.geometry_entry(0),
            buffer_entry(1, self.color_lut, 0, None),
            buffer_entry(2, self.triangle_buffer, 0, None),
            buffer_entry(3, scene_atoms, 0, None),
            buffer_entry(4, draw_args, 0, None),
        ];
        let (pipeline, data) = if let Some(counter_index) = window.counter_index {
            let visibility = self.visibility.ok_or_else(|| {
                "surface triangle visibility counters are missing for visible surface reps"
                    .to_string()
            })?;
            super::set_profile_scope(batch_commands, super::PROFILE_SCOPE_SURFACE_COMPACT);
            let pipeline = match self.visible {
                Some(pipeline) => pipeline,
                None => {
                    // Windows of the same surface append to the same counter.
                    batch_commands.push(GpuBatchCommand::WriteBuffer {
                        buffer: visibility.counter_buffer,
                        offset: 0,
                        data: vec![0; visibility.counter_bytes as usize],
                    });
                    *self
                        .visible
                        .insert(build_pipeline::<ArtifactVisibleTriangleParams>(
                            viewer,
                            "build_visible_triangles",
                            shaders::artifact_visible_triangles(),
                            &[
                                StorageReadOnly,
                                StorageReadOnly,
                                StorageReadWrite,
                                StorageReadOnly,
                                StorageReadOnly,
                                StorageReadWrite,
                                Uniform,
                                StorageReadOnly,
                            ],
                        )?)
                }
            };
            entries.push(buffer_entry(
                5,
                visibility.counter_buffer,
                0,
                Some(visibility.counter_bytes),
            ));
            let params = super::visibility::visible_triangle_params(
                self.ray_params,
                rep,
                window,
                counter_index,
                grid.invocation_width,
            );
            (pipeline, bytemuck::bytes_of(&params).to_vec())
        } else {
            super::set_profile_scope(batch_commands, super::PROFILE_SCOPE_PRIMITIVE_BUILD);
            let pipeline = match self.direct {
                Some(pipeline) => pipeline,
                None => *self.direct.insert(build_pipeline::<ArtifactTriangleParams>(
                    viewer,
                    "build_triangles",
                    shaders::artifact_triangles(),
                    &[
                        StorageReadOnly,
                        StorageReadOnly,
                        StorageReadWrite,
                        StorageReadOnly,
                        StorageReadOnly,
                        Uniform,
                        StorageReadOnly,
                    ],
                )?),
            };
            let params = ArtifactTriangleParams {
                corner_capacity: rep.corner_count(),
                triangle_offset: window.triangle_offset,
                source_triangle_start: window.source_triangle_start,
                output_triangle_count: window.output_triangle_count,
                atom_offset: rep.rep.atom_offset,
                rep_slot: rep.rep_slot,
                transparency: rep.rep.transparency,
                dispatch_width: grid.invocation_width,
                source: rep.source,
            };
            (pipeline, bytemuck::bytes_of(&params).to_vec())
        };
        let params_binding = entries.len() as u32;
        entries.push(buffer_entry(
            params_binding,
            pipeline.params_buffer,
            0,
            Some(data.len() as u64),
        ));
        entries.push(rep.index_entry(params_binding + 1));
        batch_commands.push(GpuBatchCommand::WriteBuffer {
            buffer: pipeline.params_buffer,
            offset: 0,
            data,
        });
        let bind_group = viewer.gpu_create_bind_group(GpuBindGroupDescriptor {
            label: Some("ray.artifact.build_triangle_window.bind_group".to_string()),
            layout: pipeline.layout,
            entries,
        })?;
        batch_commands.push(GpuBatchCommand::DispatchCompute {
            pipeline: pipeline.pipeline,
            bind_groups: vec![bind_group],
            workgroups: grid.workgroups,
        });
        Ok(())
    }
}

fn build_pipeline<Params: bytemuck::Pod>(
    viewer: &mut dyn ViewerLike,
    entry_point: &str,
    wgsl: String,
    bindings: &[GpuBufferBindingType],
) -> Result<BuildPipeline, String> {
    let shader = viewer
        .gpu_create_cached_shader_module(GpuShaderModuleDescriptor {
            label: Some(format!("ray.artifact.{entry_point}.shader")),
            wgsl,
        })?
        .handle;
    let layout = viewer
        .gpu_create_cached_bind_group_layout(GpuBindGroupLayoutDescriptor {
            label: Some(format!("ray.artifact.{entry_point}.layout")),
            entries: bindings
                .iter()
                .enumerate()
                .map(|(index, &ty)| storage_layout(index as u32, ty))
                .collect(),
        })?
        .handle;
    let pipeline_layout = viewer
        .gpu_create_cached_pipeline_layout(GpuPipelineLayoutDescriptor {
            label: Some(format!("ray.artifact.{entry_point}.pipeline_layout")),
            bind_group_layouts: vec![layout],
        })?
        .handle;
    let pipeline = viewer
        .gpu_create_cached_compute_pipeline(GpuComputePipelineDescriptor {
            label: Some(format!("ray.artifact.{entry_point}.pipeline")),
            layout: pipeline_layout,
            module: shader,
            entry_point: entry_point.to_string(),
        })?
        .handle;
    let params_buffer = create_buffer(
        viewer,
        &format!("ray.artifact.{entry_point}.params"),
        std::mem::size_of::<Params>() as u64,
        uniform_usage(),
        None,
    )?;

    Ok(BuildPipeline {
        pipeline,
        layout,
        params_buffer,
    })
}
