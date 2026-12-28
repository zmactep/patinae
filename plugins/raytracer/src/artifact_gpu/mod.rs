//! GPU artifact ray path for command-runtime handles.
//!
//! The product `ray` command must not pull displayed geometry back through the
//! ABI. This module consumes renderer-owned artifact handles, builds the ray
//! sphere, cylinder, capsule, triangle, and BVH buffers on the host GPU, and dispatches
//! the ray shader via the safe GPU command callbacks.
//!
//! The generic artifact contract ends at `RenderArtifactSnapshotDescriptor`.
//! Ray-specific logic starts here: renderer sphere/stick/line instances and
//! supported `StdVertices` triangle-list representations are converted into
//! ray primitives, then the plugin builds a BVH and dispatches the ray shader
//! through the portable GPU batch API.
//!
//! Supported input is intentionally renderer-neutral: sphere instances become
//! `GpuSphere`, stick instances become `GpuCapsule`, line instances become
//! `GpuCylinder`. Indexed triangle lists use direct or GPU-supplied index counts.
//! Mesh line lists are unsupported.
//!
//! Work buffers and bind groups remain temporary command resources. Shader
//! modules, bind-group layouts, pipeline layouts, and compute pipelines use the
//! persistent host cache exposed by the GPU runtime.

use patinae_plugin::prelude::ViewerLike;
use patinae_scene::{GpuBatchCommand, RenderArtifactSnapshotDescriptor};

use crate::gpu::RaytraceParams;

mod batch;
mod bvh;
mod dispatch;
mod layout;
mod metadata;
mod plan;
mod reps;
mod resources;
mod streaming;
mod visibility;

use layout::{BvhBuildInput, RaytraceDispatchInput};

pub(crate) use dispatch::{RayOutputLayout, RaytraceDispatchTarget};

pub(crate) enum RaytraceArtifactOutput {
    CpuImage {
        data: Vec<u8>,
        profile_lines: Vec<String>,
    },
    ViewportGpu {
        profile_lines: Vec<String>,
    },
}

#[derive(Default)]
struct ArtifactProfile {
    plan_ms: u128,
    temp_resource_setup_ms: u128,
    primitive_command_setup_ms: u128,
    bvh_resource_setup_ms: u128,
    bvh_command_setup_ms: u128,
    dispatch_call_ms: u128,
    total_ms: u128,
}

pub(super) const PROFILE_SCOPE_PRIMITIVE_BUILD: &str = "primitive_build";
pub(super) const PROFILE_SCOPE_SURFACE_COMPACT: &str = "surface_compact";
pub(super) const PROFILE_SCOPE_METADATA_FINALIZE: &str = "metadata_finalize";
pub(super) const PROFILE_SCOPE_BVH_BUILD: &str = "bvh_build";
pub(super) const PROFILE_SCOPE_RAYTRACE: &str = "raytrace";
pub(super) const PROFILE_SCOPE_DOWNSAMPLE: &str = "downsample";

pub(super) fn set_profile_scope(batch_commands: &mut Vec<GpuBatchCommand>, name: &'static str) {
    batch_commands.push(GpuBatchCommand::SetProfileScope {
        name: name.to_string(),
    });
}

/// Raytrace renderer GPU artifacts through the command-runtime GPU ABI.
///
/// This function consumes a command-scoped renderer artifact snapshot. It
/// validates supported layouts, records all conversion/BVH/raytrace work into
/// one ordered GPU batch, then either returns RGBA bytes for export or promotes
/// the final GPU buffer into the native viewport.
pub(crate) fn raytrace_artifacts(
    viewer: &mut dyn ViewerLike,
    snapshot: &RenderArtifactSnapshotDescriptor,
    params: &RaytraceParams,
    output_layout: RayOutputLayout,
) -> Result<RaytraceArtifactOutput, String> {
    if params.settings.ray_trace_mode != 0 {
        return Err(
            "native GPU artifact ray path currently supports ray_trace_mode=0 (Normal)".to_string(),
        );
    }

    output_layout.validate_device(&snapshot.device_limits)?;
    let total_start = std::time::Instant::now();
    let mut profile = ArtifactProfile::default();
    let stage_start = std::time::Instant::now();
    let plan = plan::plan_artifact_primitives(snapshot)?;
    profile.plan_ms = stage_start.elapsed().as_millis();

    let primitive_count = plan.counts.primitive_count()?;
    if primitive_count == 0 {
        return Err("GPU artifact snapshot contains no raytraceable GPU primitives".to_string());
    }
    if streaming::choose_artifact_ray_plan(&plan, &snapshot.device_limits)
        == streaming::ArtifactRayPlan::StreamingFallback
    {
        if rt_profile_enabled() {
            log::info!(
                "patinae.rt_profile plugin.artifact_streaming_fallback triangles={} primitive_count={} surface_visibility_reps={}",
                plan.counts.triangles,
                primitive_count,
                plan.surface_rep_count
            );
        }
        return streaming::raytrace_streamed_artifacts(
            viewer,
            &plan,
            &snapshot.device_limits,
            params,
            output_layout,
        );
    }

    let stage_start = std::time::Instant::now();
    let mut batch_commands = Vec::new();
    let mut profile_lines = Vec::new();
    let device_limits = &snapshot.device_limits;
    let primitive_buffers =
        resources::create_primitive_buffers(viewer, plan.counts, device_limits)?;
    let surface_visibility = visibility::create_surface_visibility_counters(
        viewer,
        plan.surface_rep_count,
        device_limits,
    )?;
    profile.temp_resource_setup_ms = stage_start.elapsed().as_millis();

    let stage_start = std::time::Instant::now();
    let max_dispatch_dimension = snapshot.device_limits.max_compute_workgroups_per_dimension;
    let primitive_metadata = metadata::create_primitive_metadata(
        viewer,
        "ray.artifact.primitive_metadata",
        plan.counts,
        plan.counts.triangles,
        device_limits,
    )?;
    set_profile_scope(&mut batch_commands, PROFILE_SCOPE_PRIMITIVE_BUILD);
    batch::build_instances(
        viewer,
        &plan,
        primitive_buffers,
        max_dispatch_dimension,
        &mut batch_commands,
    )?;
    let mut triangles = batch::TriangleBuilder::new(
        &plan,
        primitive_buffers.triangles,
        surface_visibility.as_ref(),
        params,
        max_dispatch_dimension,
    );
    for rep in &plan.triangle_reps {
        triangles.record(
            viewer,
            rep,
            batch::TriangleBuildWindow::full(rep, rep.triangle_offset),
            &mut batch_commands,
        )?;
    }
    profile.primitive_command_setup_ms = stage_start.elapsed().as_millis();

    let stage_start = std::time::Instant::now();
    let bvh_shape = bvh::bvh_shape_for(primitive_count)?;
    let bvh_buffers = resources::create_bvh_buffers(
        viewer,
        bvh_shape.node_count,
        primitive_count,
        device_limits,
    )?;
    profile.bvh_resource_setup_ms = stage_start.elapsed().as_millis();

    let stage_start = std::time::Instant::now();
    bvh::build_bvh(
        viewer,
        BvhBuildInput {
            primitives: primitive_buffers,
            bvh: bvh_buffers,
            metadata: primitive_metadata,
            leaf_dispatch_args: None,
            shape: &bvh_shape,
            max_dispatch_dimension,
        },
        &mut batch_commands,
    )?;
    profile.bvh_command_setup_ms = stage_start.elapsed().as_millis();
    push_profile_line(
        &mut profile_lines,
        format!(
            "patinae.rt_profile plugin.artifact_prepare plan_ms={} temp_resource_setup_ms={} primitive_command_setup_ms={} bvh_resource_setup_ms={} bvh_command_setup_ms={} spheres={} cylinders={} capsules={} triangles={} primitive_count={} bvh_nodes={} surface_visibility_reps={} pre_dispatch_commands={}",
            profile.plan_ms,
            profile.temp_resource_setup_ms,
            profile.primitive_command_setup_ms,
            profile.bvh_resource_setup_ms,
            profile.bvh_command_setup_ms,
            plan.counts.spheres,
            plan.counts.cylinders,
            plan.counts.capsules,
            plan.counts.triangles,
            primitive_count,
            bvh_shape.node_count,
            plan.surface_rep_count,
            batch_commands.len()
        ),
    );

    let stage_start = std::time::Instant::now();
    let output = dispatch::dispatch_raytrace(
        viewer,
        RaytraceDispatchInput {
            params,
            primitives: primitive_buffers,
            bvh: bvh_buffers,
            counts: plan.counts,
            metadata: primitive_metadata,
            bvh_node_count: bvh_shape.node_count,
            max_dispatch_dimension,
        },
        &mut batch_commands,
        output_layout,
    )?;
    profile.dispatch_call_ms = stage_start.elapsed().as_millis();
    profile.total_ms = total_start.elapsed().as_millis();
    let output_bytes = match &output {
        dispatch::RaytraceDispatchOutput::CpuImage { data, .. } => data.len(),
        dispatch::RaytraceDispatchOutput::ViewportGpu { .. } => 0,
    };
    push_profile_line(
        &mut profile_lines,
        format!(
            "patinae.rt_profile plugin.artifact_total total_ms={} dispatch_call_ms={} output_bytes={} output_width={} output_height={} antialias={}",
            profile.total_ms,
            profile.dispatch_call_ms,
            output_bytes,
            params.width,
            params.height,
            params.antialias.max(1)
        ),
    );

    match output {
        dispatch::RaytraceDispatchOutput::CpuImage {
            data,
            profile_lines: mut dispatch_profile_lines,
        } => {
            profile_lines.append(&mut dispatch_profile_lines);
            Ok(RaytraceArtifactOutput::CpuImage {
                data,
                profile_lines,
            })
        }
        dispatch::RaytraceDispatchOutput::ViewportGpu {
            profile_lines: mut dispatch_profile_lines,
        } => {
            profile_lines.append(&mut dispatch_profile_lines);
            Ok(RaytraceArtifactOutput::ViewportGpu { profile_lines })
        }
    }
}

pub(super) fn push_profile_line(lines: &mut Vec<String>, line: String) {
    if rt_profile_enabled() {
        log::info!("{line}");
        lines.push(line);
    }
}

fn rt_profile_enabled() -> bool {
    std::env::var_os("PATINAE_RT_PROFILE").is_some()
}

fn rt_profile_counts_enabled() -> bool {
    rt_profile_enabled() && std::env::var_os("PATINAE_RT_PROFILE_COUNTS").is_some()
}

#[cfg(test)]
use patinae_scene::{
    GpuHandle, GpuHandleKind, RenderArtifactBufferDescriptor, RenderArtifactBufferRole,
};

#[cfg(test)]
use self::layout::{
    ArtifactPrimitiveMetadata, ArtifactTriangle, ArtifactVisibleTriangleParams, ATOM_STRIDE,
};

#[cfg(test)]
use crate::shaders;

#[cfg(test)]
use crate::primitive::{GpuCapsule, GpuCylinder, GpuSphere, GpuTriangle};

#[cfg(test)]
fn handle(id: u64) -> GpuHandle {
    GpuHandle {
        id,
        kind: GpuHandleKind::Buffer,
        generation: 1,
    }
}

#[cfg(test)]
fn fixture_limits(
    max_buffer_size: u64,
    max_storage_buffer_binding_size: u64,
) -> patinae_scene::GpuDeviceLimits {
    patinae_scene::GpuDeviceLimits {
        min_storage_buffer_offset_alignment: 256,
        max_buffer_size,
        max_storage_buffer_binding_size,
        max_compute_workgroups_per_dimension: 65_535,
        max_compute_invocations_per_workgroup: 256,
        max_compute_workgroup_size_x: 256,
        max_compute_workgroup_size_y: 1,
        max_compute_workgroup_size_z: 1,
        buffer_binding_array: false,
        storage_resource_binding_array: false,
    }
}

#[cfg(test)]
fn index_descriptor(id: u64, count: u64) -> RenderArtifactBufferDescriptor {
    RenderArtifactBufferDescriptor {
        handle: handle(id),
        role: RenderArtifactBufferRole::Indices,
        size: count * 4,
        stride: 4,
        element_count: count,
    }
}

#[cfg(test)]
fn indexed_args_descriptor(id: u64) -> RenderArtifactBufferDescriptor {
    RenderArtifactBufferDescriptor {
        handle: handle(id),
        role: RenderArtifactBufferRole::IndexedIndirectDraw,
        size: 20,
        stride: 20,
        element_count: 1,
    }
}

#[cfg(test)]
fn scene_atoms_descriptor(id: u64, element_count: u64) -> RenderArtifactBufferDescriptor {
    RenderArtifactBufferDescriptor {
        handle: handle(id),
        role: RenderArtifactBufferRole::SceneAtoms,
        size: element_count * ATOM_STRIDE,
        stride: ATOM_STRIDE,
        element_count,
    }
}

#[test]
fn artifact_wgsl_modules_parse_and_validate() {
    let modules: [(&str, String); 11] = [
        ("ray.main", shaders::raytrace()),
        (
            "ray.standalone.downsample",
            shaders::STANDALONE_DOWNSAMPLE.to_string(),
        ),
        ("ray.artifact.spheres", shaders::artifact_spheres()),
        (
            "ray.artifact.stick_capsules",
            shaders::artifact_stick_capsules(),
        ),
        (
            "ray.artifact.line_cylinders",
            shaders::artifact_line_cylinders(),
        ),
        ("ray.artifact.triangles", shaders::artifact_triangles()),
        (
            "ray.artifact.visible_triangles",
            shaders::artifact_visible_triangles(),
        ),
        (
            "ray.artifact.finalize_streaming_metadata",
            shaders::artifact_finalize_streaming_metadata(),
        ),
        ("ray.artifact.bvh", shaders::artifact_bvh()),
        (
            "ray.artifact.raytrace",
            shaders::artifact_raytrace_output_buffer(),
        ),
        (
            "ray.artifact.downsample",
            shaders::ARTIFACT_DOWNSAMPLE.to_string(),
        ),
    ];

    let mut failures = Vec::new();

    for (label, source) in modules {
        let module = match naga::front::wgsl::parse_str(&source) {
            Ok(module) => module,
            Err(err) => {
                failures.push(format!(
                    "{label}: WGSL parse failed\n{}",
                    err.emit_to_string_with_path(&source, label)
                ));
                continue;
            }
        };

        for (_, ty) in module.types.iter() {
            if ty.name.as_deref() == Some("AtomGpu") {
                let naga::TypeInner::Struct { ref members, span } = ty.inner else {
                    panic!("{label}: AtomGpu must be a struct");
                };
                assert_eq!(u64::from(span), ATOM_STRIDE, "{label}: atom stride");
                assert_eq!(
                    span as usize,
                    std::mem::size_of::<patinae_render::scene_store::AtomGpu>()
                );
                assert_eq!(
                    members
                        .iter()
                        .map(|m| (m.name.as_deref(), m.offset))
                        .collect::<Vec<_>>(),
                    [
                        (Some("vdw"), 0),
                        (Some("repr_flags"), 4),
                        (Some("alpha_pack_a"), 8),
                        (Some("alpha_pack_b"), 12)
                    ]
                );
            }
        }
        let mut validator = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        );
        if let Err(err) = validator.validate(&module) {
            failures.push(format!("{label}: WGSL validation failed\n{err:#?}"));
        }
    }

    assert!(
        failures.is_empty(),
        "invalid ray artifact WGSL modules:\n{}",
        failures.join("\n\n")
    );
}

#[cfg(test)]
struct ArtifactGpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
}

#[cfg(test)]
impl ArtifactGpu {
    fn new() -> Self {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
            .expect("explicit artifact GPU tests require an adapter; never silently skip");
        eprintln!("Artifact GPU adapter: {:?}", adapter.get_info());
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: adapter.limits(),
            ..Default::default()
        }))
        .expect("artifact GPU device");
        Self { device, queue }
    }

    fn buffer<T: bytemuck::Pod>(&self, values: &[T], uniform: bool) -> wgpu::Buffer {
        use wgpu::util::DeviceExt;
        self.device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("artifact test fixture"),
                contents: bytemuck::cast_slice(values),
                usage: if uniform {
                    wgpu::BufferUsages::UNIFORM
                } else {
                    wgpu::BufferUsages::STORAGE
                } | wgpu::BufferUsages::COPY_SRC
                    | wgpu::BufferUsages::COPY_DST,
            })
    }

    fn dispatch(&self, source: &str, entry: &str, buffers: &[(u32, &wgpu::Buffer)]) {
        let module = self
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(entry),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
        let pipeline = self
            .device
            .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: None,
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            });
        let entries: Vec<_> = buffers
            .iter()
            .map(|(binding, buffer)| wgpu::BindGroupEntry {
                binding: *binding,
                resource: buffer.as_entire_binding(),
            })
            .collect();
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(entry),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &entries,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(1, 1, 1);
        }
        self.queue.submit([encoder.finish()]);
    }

    fn read<T: bytemuck::Pod>(&self, buffer: &wgpu::Buffer) -> Vec<T> {
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("artifact readback"),
            size: buffer.size(),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_buffer_to_buffer(buffer, 0, &staging, 0, buffer.size());
        self.queue.submit([encoder.finish()]);
        let (send, recv) = std::sync::mpsc::channel();
        staging
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                send.send(result).unwrap()
            });
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .unwrap();
        recv.recv().unwrap().unwrap();
        bytemuck::cast_slice(
            &staging
                .slice(..)
                .get_mapped_range()
                .expect("readback range is mapped and has no overlapping views"),
        )
        .to_vec()
    }
}

#[cfg(test)]
const TILTED_NORMAL_OCT: u32 = 14043 << 16;

#[cfg(test)]
fn fixture_vertices() -> Vec<[u32; 6]> {
    [3.0_f32, 0.0, 0.0, 0.0]
        .iter()
        .enumerate()
        .flat_map(|(index, x)| {
            [
                [-0.4 + x, -0.4, 0.2 + index as f32 * 0.1],
                [0.4 + x, -0.4, 0.2 + index as f32 * 0.1],
                [*x, 0.4, 0.2 + index as f32 * 0.1],
            ]
            .map(|position| {
                [
                    position[0].to_bits(),
                    position[1].to_bits(),
                    position[2].to_bits(),
                    TILTED_NORMAL_OCT,
                    0,
                    0,
                ]
            })
        })
        .collect()
}

#[cfg(test)]
fn triangle_material_buffers(gpu: &ArtifactGpu) -> (wgpu::Buffer, wgpu::Buffer) {
    use patinae_render::scene_store::AtomGpu;
    use patinae_render::{ColorLutEntry, RepColorLutEntry};
    let colors = gpu.buffer(
        &[
            ColorLutEntry::default(),
            ColorLutEntry::new([0.2, 0.4, 0.8, 1.0], RepColorLutEntry::inherit_all()),
        ],
        false,
    );
    let atoms = gpu.buffer(
        &[
            AtomGpu {
                vdw: 1.0,
                repr_flags: 0,
                alpha_pack_a: u32::MAX,
                alpha_pack_b: u32::MAX,
            },
            AtomGpu {
                vdw: 1.0,
                repr_flags: 0,
                alpha_pack_a: 0x00ff_ffff, // Fully transparent cartoon.
                alpha_pack_b: 127,
            },
        ],
        false,
    );
    (colors, atoms)
}

#[test]
#[ignore = "requires a real GPU; run make test-gpu"]
fn gpu_artifact_triangles_respect_draw_capacity_offsets_normals_and_alpha() {
    use self::layout::ArtifactTriangleParams;
    let gpu = ArtifactGpu::new();
    let vertices = fixture_vertices();
    let source = gpu.buffer(&vertices, false);
    let (colors, atoms) = triangle_material_buffers(&gpu);
    for (label, draw_count, capacity, start, expected_count, rep_slot, alpha) in [
        ("draw truncates", 8, 12, 1, 1, 6, 0.5),
        ("capacity truncates", 12, 8, 1, 1, 6, 0.5),
        ("nonzero source and destination", 12, 12, 2, 2, 6, 0.5),
        ("empty", 0, 12, 0, 0, 6, 0.5),
        ("cartoon uses atom alpha", 12, 12, 1, 2, 4, 0.0),
        ("ribbon uses draw alpha", 12, 12, 1, 2, 5, 0.75),
    ] {
        let output = gpu.buffer(&[0xdead_beef_u32; 5 * 20], false);
        let draw = gpu.buffer(&[draw_count, 1, 0, 0], false);
        let params = gpu.buffer(
            &[ArtifactTriangleParams {
                corner_capacity: capacity,
                triangle_offset: 1,
                source_triangle_start: start,
                output_triangle_count: 2,
                atom_offset: 1,
                rep_slot,
                transparency: 0.25,
                dispatch_width: 128,
                source: layout::TriangleSourceParams {
                    vertex_end: 12,
                    ..Default::default()
                },
            }],
            true,
        );
        gpu.dispatch(
            &shaders::artifact_triangles(),
            "build_triangles",
            &[
                (0, &source),
                (1, &colors),
                (2, &output),
                (3, &atoms),
                (4, &draw),
                (5, &params),
                (6, &gpu.buffer(&(0..12u32).collect::<Vec<_>>(), false)),
            ],
        );
        let words = gpu.read::<u32>(&output);
        assert_eq!(&words[..20], &[0xdead_beef; 20], "{label}: prefix guard");
        for i in 0..expected_count {
            let offset = (i + 1) * 20;
            for vertex in 0..3 {
                assert_eq!(
                    &words[offset + vertex * 4..offset + vertex * 4 + 3],
                    &vertices[(start as usize + i) * 3 + vertex][..3],
                    "{label}: positions"
                );
                assert_eq!(
                    words[offset + 16 + vertex],
                    vertices[(start as usize + i) * 3 + vertex][3],
                    "{label}: normal"
                );
            }
            assert_eq!(
                &words[offset + 12..offset + 16],
                &[0.2_f32, 0.4, 0.8, alpha].map(f32::to_bits),
                "{label}: atom-offset color and resolved alpha"
            );
        }
        assert!(
            words[(expected_count + 1) * 20..]
                .iter()
                .all(|word| *word == 0xdead_beef),
            "{label}: unwritten tail"
        );
    }
}

#[test]
#[ignore = "requires a real GPU; run make test-gpu"]
fn gpu_artifact_visible_compaction_counts_overflow_and_keeps_guards() {
    let gpu = ArtifactGpu::new();
    let source = gpu.buffer(&fixture_vertices(), false);
    let (colors, atoms) = triangle_material_buffers(&gpu);
    let identity = crate::gpu::RaytraceParams::new(1, 1).view_matrix;
    for (label, draw_count, source_count, start, count, capacity, visible) in [
        ("compaction", 12, 12, 0, 4, 3, 3),
        ("overflow", 12, 12, 0, 4, 1, 3),
        ("draw limit", 6, 12, 0, 4, 3, 1),
        ("source limit", 12, 6, 0, 4, 3, 1),
        ("source slice", 12, 12, 2, 1, 3, 1),
    ] {
        let output = gpu.buffer(&[0xdead_beef_u32; 6 * 20], false);
        let counters = gpu.buffer(&[91_u32, 0, 93], false);
        let draw = gpu.buffer(&[draw_count, 1, 0, 0], false);
        let params = gpu.buffer(
            &[ArtifactVisibleTriangleParams {
                view_matrix: identity,
                proj_matrix: identity,
                source_corner_count: source_count,
                source_triangle_start: start,
                source_triangle_count: count,
                triangle_offset: 1,
                output_triangle_capacity: capacity,
                atom_offset: 1,
                rep_slot: 6,
                transparency: 0.25,
                dispatch_width: 128,
                counter_index: 1,
                _pad0: 0,
                _pad1: 0,
                source: layout::TriangleSourceParams {
                    vertex_end: 12,
                    ..Default::default()
                },
            }],
            true,
        );
        gpu.dispatch(
            &shaders::artifact_visible_triangles(),
            "build_visible_triangles",
            &[
                (0, &source),
                (1, &colors),
                (2, &output),
                (3, &atoms),
                (4, &draw),
                (5, &counters),
                (6, &params),
                (7, &gpu.buffer(&(0..12u32).collect::<Vec<_>>(), false)),
            ],
        );
        assert_eq!(
            gpu.read::<u32>(&counters),
            [91, visible, 93],
            "{label}: selected counter"
        );
        let words = gpu.read::<u32>(&output);
        let stored = visible.min(capacity) as usize;
        assert!(
            words[..20].iter().all(|word| *word == 0xdead_beef),
            "{label}: prefix guard"
        );
        assert!(
            words[(stored + 1) * 20..]
                .iter()
                .all(|word| *word == 0xdead_beef),
            "{label}: capacity guard"
        );
        let mut depths: Vec<_> = (0..stored)
            .map(|i| f32::from_bits(words[(i + 1) * 20 + 2]))
            .collect();
        depths.sort_by(f32::total_cmp);
        assert!(
            depths.iter().all(|depth| *depth >= 0.3 && *depth <= 0.5),
            "{label}: only visible geometry"
        );
        assert!(
            depths.windows(2).all(|pair| pair[0] != pair[1]),
            "{label}: compacted triangles are unique"
        );
        if capacity >= visible {
            let expected: Vec<_> = (start..(start + count).min(draw_count.min(source_count) / 3))
                .filter(|index| *index != 0)
                .map(|index| 0.2 + index as f32 * 0.1)
                .collect();
            assert_eq!(depths, expected, "{label}: visible set");
        }
    }
}

/// Packs `fixture_vertices` as one shared vertex range behind `padding` unused
/// vertices, the way a renderer tile sits inside a larger buffer. Every corner
/// of triangle `t` maps to the compact vertex holding the same flat corner.
#[cfg(test)]
fn indexed_fixture(padding: u32) -> (Vec<[u32; 6]>, Vec<u32>) {
    let flat = fixture_vertices();
    let mut vertices = vec![[0xbad0_0000_u32; 6]; padding as usize];
    vertices.extend(flat.iter().rev().copied());
    let last = padding + flat.len() as u32 - 1;
    // Reverse storage order so indices differ from corner numbers.
    let indices = (0..flat.len() as u32).map(|corner| last - corner).collect();
    (vertices, indices)
}

#[test]
#[ignore = "requires a real GPU; run make test-gpu"]
fn gpu_artifact_indexed_triangles_match_flat_and_reject_foreign_vertices() {
    use self::layout::{ArtifactTriangleParams, TriangleSourceParams};
    let gpu = ArtifactGpu::new();
    let (colors, atoms) = triangle_material_buffers(&gpu);
    let flat_vertices = fixture_vertices();
    // 70 padding vertices = 1680 bytes: the bound range starts at 1536 (word 384).
    let padding = 70_u32;
    let (vertices, mut indices) = indexed_fixture(padding);
    let words: Vec<u32> = vertices.iter().flatten().copied().collect();
    let bound_vertices = gpu.buffer(&words[384..], false);
    // Index prefix of 5 words; the last triangle points outside the declared range.
    let mut index_words = vec![u32::MAX; 5];
    for i in &mut indices {
        *i -= padding;
    }
    indices[10] = u32::MAX;
    index_words.extend(&indices);
    let bound_indices = gpu.buffer(&index_words, false);
    let run = |source: &wgpu::Buffer, index: &wgpu::Buffer, source_params: TriangleSourceParams| {
        let output = gpu.buffer(&[0xdead_beef_u32; 5 * 20], false);
        let draw = gpu.buffer(&[12_u32, 1, 0, 0], false);
        let params = gpu.buffer(
            &[ArtifactTriangleParams {
                corner_capacity: 12,
                triangle_offset: 1,
                source_triangle_start: 0,
                output_triangle_count: 4,
                atom_offset: 1,
                rep_slot: 4,
                transparency: 0.0,
                dispatch_width: 128,
                source: source_params,
            }],
            true,
        );
        gpu.dispatch(
            &shaders::artifact_triangles(),
            "build_triangles",
            &[
                (0, source),
                (1, &colors),
                (2, &output),
                (3, &atoms),
                (4, &draw),
                (5, &params),
                (6, index),
            ],
        );
        gpu.read::<u32>(&output)
    };
    let flat_source = gpu.buffer(&flat_vertices, false);
    let flat = run(
        &flat_source,
        &gpu.buffer(&(0..12u32).collect::<Vec<_>>(), false),
        TriangleSourceParams {
            vertex_end: 12,
            ..Default::default()
        },
    );
    let indexed = run(
        &bound_vertices,
        &bound_indices,
        TriangleSourceParams {
            base_vertex: padding as i32,
            index_word_base: 5,
            vertex_word_base: 384,
            vertex_begin: padding,
            vertex_end: padding + flat_vertices.len() as u32,
            ..TriangleSourceParams::default()
        },
    );
    assert_eq!(
        &indexed[..4 * 20],
        &flat[..4 * 20],
        "valid triangles match the flat list"
    );
    assert!(
        indexed[4 * 20..5 * 20].iter().all(|word| *word == 0),
        "a triangle with a vertex outside the declared range stays inert"
    );
}

#[test]
#[ignore = "requires a real GPU; run make test-gpu"]
fn gpu_artifact_indexed_visible_compaction_matches_flat() {
    use self::layout::TriangleSourceParams;
    let gpu = ArtifactGpu::new();
    let (colors, atoms) = triangle_material_buffers(&gpu);
    let identity = crate::gpu::RaytraceParams::new(1, 1).view_matrix;
    let padding = 70_u32;
    let (vertices, indices) = indexed_fixture(padding);
    let words: Vec<u32> = vertices.iter().flatten().copied().collect();
    let bound_vertices = gpu.buffer(&words[384..], false);
    let shifted: Vec<_> = indices.iter().map(|i| i + 5).collect();
    let bound_indices = gpu.buffer(&shifted, false);
    let flat_source = gpu.buffer(&fixture_vertices(), false);
    let run = |source: &wgpu::Buffer, index: &wgpu::Buffer, source_params: TriangleSourceParams| {
        let output = gpu.buffer(&[0xdead_beef_u32; 6 * 20], false);
        let counters = gpu.buffer(&[0_u32], false);
        let draw = gpu.buffer(&[12_u32, 1, 0, 0], false);
        let params = gpu.buffer(
            &[ArtifactVisibleTriangleParams {
                view_matrix: identity,
                proj_matrix: identity,
                source_corner_count: 12,
                source_triangle_start: 0,
                source_triangle_count: 4,
                triangle_offset: 1,
                output_triangle_capacity: 4,
                atom_offset: 1,
                rep_slot: 6,
                transparency: 0.25,
                dispatch_width: 128,
                counter_index: 0,
                _pad0: 0,
                _pad1: 0,
                source: source_params,
            }],
            true,
        );
        gpu.dispatch(
            &shaders::artifact_visible_triangles(),
            "build_visible_triangles",
            &[
                (0, source),
                (1, &colors),
                (2, &output),
                (3, &atoms),
                (4, &draw),
                (5, &counters),
                (6, &params),
                (7, index),
            ],
        );
        let count = gpu.read::<u32>(&counters)[0] as usize;
        let words = gpu.read::<u32>(&output);
        let mut triangles: Vec<Vec<u32>> = (0..count)
            .map(|i| words[(i + 1) * 20..(i + 2) * 20].to_vec())
            .collect();
        triangles.sort();
        triangles
    };
    let flat = run(
        &flat_source,
        &gpu.buffer(&(0..12u32).collect::<Vec<_>>(), false),
        TriangleSourceParams {
            vertex_end: 12,
            ..Default::default()
        },
    );
    let indexed = run(
        &bound_vertices,
        &bound_indices,
        TriangleSourceParams {
            base_vertex: -5,
            index_word_base: 0,
            vertex_word_base: 384,
            vertex_begin: padding,
            vertex_end: padding + 12,
            ..TriangleSourceParams::default()
        },
    );
    assert_eq!(flat.len(), 3, "the fixture keeps three visible triangles");
    assert_eq!(indexed, flat, "indexed visibility emits the flat triangles");
}

#[test]
#[ignore = "requires a real GPU; run make test-gpu"]
fn gpu_artifact_metadata_caps_counts_marks_overflow_and_tiles_dispatch() {
    use self::layout::FinalizeStreamingMetadataParams;
    let gpu = ArtifactGpu::new();
    for (visible, capacity, expected_visible, overflow, dispatch) in [
        (0, 10, 0, 0, [1, 1, 1]),
        (7, 3, 3, 1, [1, 1, 1]),
        (2048, 2048, 2048, 0, [2, 3, 1]),
    ] {
        let metadata = gpu.buffer(
            &[ArtifactPrimitiveMetadata {
                sphere_count: 1,
                cylinder_count: 2,
                capsule_count: 3,
                triangle_count: 999,
                primitive_count: 999,
                triangle_capacity: capacity + 2,
                visible_triangle_count: 999,
                overflow: 99,
            }],
            false,
        );
        let counters = gpu.buffer(&[999_u32, visible], false);
        let params = gpu.buffer(
            &[FinalizeStreamingMetadataParams {
                direct_triangle_count: 2,
                visible_triangle_capacity: capacity,
                counter_index: 1,
                bvh_leaf_size: 4,
                max_workgroups_per_dimension: 2,
                _pad0: 0,
                _pad1: 0,
                _pad2: 0,
            }],
            true,
        );
        let args = gpu.buffer(&[0_u32; 3], false);
        gpu.dispatch(
            &shaders::artifact_finalize_streaming_metadata(),
            "finalize_streaming_metadata",
            &[(0, &metadata), (1, &counters), (2, &params), (3, &args)],
        );
        let actual = gpu.read::<u32>(&metadata);
        assert_eq!(
            actual,
            [
                1,
                2,
                3,
                2 + expected_visible,
                8 + expected_visible,
                capacity + 2,
                expected_visible,
                overflow
            ]
        );
        assert_eq!(gpu.read::<u32>(&args), dispatch);
    }
}

#[cfg(test)]
fn compact_triangle(z: f32, alpha: f32) -> ArtifactTriangle {
    let mut words = [0_u32; 20];
    for (index, vertex) in [
        [-1.0, -1.0, z, 0.0],
        [1.0, -1.0, z, 0.0],
        [0.0, 1.0, z, 0.0],
    ]
    .iter()
    .enumerate()
    {
        words[index * 4..index * 4 + 4].copy_from_slice(&vertex.map(f32::to_bits));
    }
    words[12..16].copy_from_slice(&[0.2_f32, 0.4, 0.8, alpha].map(f32::to_bits));
    words[16..19].fill(TILTED_NORMAL_OCT);
    bytemuck::pod_read_unaligned(bytemuck::cast_slice(&words))
}

#[cfg(test)]
const ARTIFACT_HIT_PROBE: &str = r#"
@compute @workgroup_size(1)
fn probe() {
    let ray = Ray(vec3<f32>(0.0, 0.0, 2.0), vec3<f32>(0.0, 0.0, -1.0));
    let hit = trace_ray(ray, false);
    output_pixels[0] = select(0u, 1u, hit.hit);
    output_pixels[1] = bitcast<u32>(hit.t);
    output_pixels[2] = bitcast<u32>(hit.normal.x);
    output_pixels[3] = bitcast<u32>(hit.normal.y);
    output_pixels[4] = bitcast<u32>(hit.normal.z);
    output_pixels[5] = bitcast<u32>(hit.transparency);
    output_pixels[6] = select(0u, 1u, should_cast_shadow_for_hit(hit));
    let opaque = trace_ray(ray, true);
    output_pixels[7] = select(0u, 1u, opaque.hit);
    output_pixels[8] = bitcast<u32>(opaque.t);
    output_pixels[9] = select(0u, 1u, trace_shadow(ray, 1.5));
    output_pixels[10] = select(0u, 1u, trace_shadow(ray, 0.5));
    let shaded = shade(ray, hit);
    output_pixels[11] = bitcast<u32>(shaded.x);
    output_pixels[12] = bitcast<u32>(shaded.y);
    output_pixels[13] = bitcast<u32>(shaded.z);
}
"#;

#[test]
#[ignore = "requires a real GPU; run make test-gpu"]
fn gpu_artifact_bvh_and_raytrace_obey_metadata_nearest_hit_normals_and_alpha() {
    use self::layout::ArtifactBvhParams;
    use crate::bvh::BvhNode;
    use crate::gpu::uniforms::RaytraceUniforms;
    use bytemuck::Zeroable;
    let gpu = ArtifactGpu::new();
    let spheres = gpu.buffer(&[GpuSphere::zeroed()], false);
    let cylinders = gpu.buffer(&[GpuCylinder::zeroed()], false);
    let capsules = gpu.buffer(&[GpuCapsule::zeroed()], false);
    // Far opaque triangle first: nearest-hit search must not return the first entry.
    let triangles = gpu.buffer(
        &[compact_triangle(0.0, 1.0), compact_triangle(1.0, 0.5)],
        false,
    );
    let params = gpu.buffer(
        &[ArtifactBvhParams {
            leaf_slots: 1,
            leaf_start: 0,
            level_start: 0,
            level_count: 0,
            dispatch_width: 128,
            _pad0: 0,
            _pad1: 0,
        }],
        true,
    );
    for count in [0_u32, 1, 2] {
        let metadata = gpu.buffer(
            &[ArtifactPrimitiveMetadata {
                sphere_count: 0,
                cylinder_count: 0,
                capsule_count: 0,
                triangle_count: count,
                primitive_count: count,
                triangle_capacity: 2,
                visible_triangle_count: 0,
                overflow: 0,
            }],
            false,
        );
        let nodes = gpu.buffer(&[BvhNode::zeroed()], false);
        let indices = gpu.buffer(&[u32::MAX; 4], false);
        gpu.dispatch(
            &shaders::artifact_bvh(),
            "build_leaves",
            &[
                (0, &spheres),
                (1, &cylinders),
                (2, &capsules),
                (3, &triangles),
                (4, &nodes),
                (5, &indices),
                (6, &params),
                (7, &metadata),
            ],
        );
        let node = gpu.read::<BvhNode>(&nodes)[0];
        assert_eq!(node.count, count, "metadata count {count}");
        if count == 0 {
            assert_eq!(node.left_or_first, u32::MAX);
        } else {
            assert_eq!(node.min, [-1.0, -1.0, 0.0]);
            assert_eq!(node.max, [1.0, 1.0, (count - 1) as f32]);
            assert_eq!(
                &gpu.read::<u32>(&indices)[..count as usize],
                &(0..count).map(|i| (2 << 30) | i).collect::<Vec<_>>()
            );
        }
        for (shadows, transparent_shadows) in [(false, false), (true, false), (true, true)] {
            let mut settings = crate::gpu::RaytraceParams::new(3, 2);
            settings.settings.ray_shadow = shadows;
            settings.settings.ray_transparency_shadows = transparent_shadows;
            settings.settings.bg_color = [1.0, 0.0, 0.0, 1.0];
            settings.settings.ray_opaque_background = true;
            let uniforms = gpu.buffer(
                &[RaytraceUniforms::from_counts(&settings, 0, 0, 0, 2, 1)],
                true,
            );
            let output = gpu.buffer(&[0xdead_beef_u32; 16], false);
            let bindings = [
                (0, &uniforms),
                (1, &spheres),
                (2, &cylinders),
                (3, &capsules),
                (4, &triangles),
                (5, &nodes),
                (6, &indices),
                (7, &output),
                (8, &metadata),
            ];
            if count == 0 {
                gpu.dispatch(
                    &shaders::artifact_raytrace_output_buffer(),
                    "main",
                    &bindings,
                );
                let pixels = gpu.read::<u32>(&output);
                assert_eq!(
                    &pixels[..6],
                    &[0xff00_00ff; 6],
                    "empty BVH writes every background pixel"
                );
                assert_eq!(&pixels[6..], &[0xdead_beef; 10], "viewport bounds guard");
                continue;
            }
            let source = shaders::artifact_raytrace_output_buffer() + ARTIFACT_HIT_PROBE;
            gpu.dispatch(&source, "probe", &bindings);
            let words = gpu.read::<u32>(&output);
            assert_eq!(words[0], 1);
            assert_eq!(
                f32::from_bits(words[1]),
                if count == 2 { 1.0 } else { 2.0 },
                "nearest hit honors metadata, not uniform capacity"
            );
            for (actual, expected) in words[2..5]
                .iter()
                .map(|w| f32::from_bits(*w))
                .zip([0.0, 0.6, 0.8])
            {
                assert!(
                    (actual - expected).abs() < 1e-4,
                    "oct normal {actual} != {expected}"
                );
            }
            assert_eq!(f32::from_bits(words[5]), if count == 2 { 0.5 } else { 0.0 });
            assert_eq!(
                words[6],
                u32::from(shadows && (count == 1 || transparent_shadows))
            );
            assert_eq!(words[7], 1);
            assert_eq!(
                f32::from_bits(words[8]),
                2.0,
                "opaque-only traversal skips transparent foreground"
            );
            assert_eq!(words[10], 0, "shadow distance excludes all geometry");
        }
    }
}

#[test]
#[ignore = "requires a real GPU; run make test-gpu"]
fn gpu_fog_uses_camera_depth_for_each_layer_in_both_paths() {
    use crate::bvh::Bvh;
    use crate::gpu::{uniforms::RaytraceUniforms, RaytraceContext, RaytraceParams};
    use crate::primitive::Primitives;
    use bytemuck::Zeroable;
    use patinae_render::frame::DepthRange;
    use patinae_scene::{bridge::CameraMatrices, Projection, SceneView};

    let gpu = ArtifactGpu::new();
    let mut standalone = RaytraceContext::new(&gpu.device).unwrap();
    // Two planes at depths 0.3 and 0.6. Oblique rays travel further to
    // reach the same depths, and the second ray starts on the first plane.
    let layers = [(1.7, 0.5), (1.4, 0.5)];
    let mut primitives = Primitives::new();
    for (z, alpha) in layers {
        primitives.triangles.push(GpuTriangle::flat(
            [-1., -1., z],
            [1., -1., z],
            [0., 1., z],
            [0.2, 0.4, 0.8, alpha],
            1. - alpha,
        ));
    }
    let bvh = Bvh::build(&primitives).unwrap();
    let nodes = gpu.buffer(&bvh.nodes, false);
    let indices = gpu.buffer(&bvh.primitive_indices, false);
    let triangles = gpu.buffer(&layers.map(|(z, a)| compact_triangle(z, a)), false);
    let spheres = gpu.buffer(&[GpuSphere::zeroed()], false);
    let cylinders = gpu.buffer(&[GpuCylinder::zeroed()], false);
    let capsules = gpu.buffer(&[GpuCapsule::zeroed()], false);
    let metadata = gpu.buffer(
        &[ArtifactPrimitiveMetadata {
            triangle_count: 2,
            primitive_count: 2,
            triangle_capacity: 2,
            ..ArtifactPrimitiveMetadata::zeroed()
        }],
        false,
    );
    let output = gpu.buffer(&[0_u32; 3], false);
    let mut params = RaytraceParams::new(3, 1);
    params.view_matrix[3][2] = -2.;
    params.view_inv_matrix[3][2] = 2.;
    params.camera_pos[2] = 2.;
    params.settings.ambient = 1.;
    params.settings.direct = 0.;
    params.settings.specular = 0.;
    params.settings.light_count = 1;
    params.settings.ray_shadow = false;
    params.settings.ray_opaque_background = false;
    params.settings.transparency_mode = 1;
    params.settings.fog = [0.3, 0.3, 1., 0.];
    let perspective = (params.proj_matrix, params.proj_inv_matrix);
    let mut view = SceneView::new();
    view.position.z = 2.;
    view.fov = 90.;
    let ortho = CameraMatrices::from_view(
        &view,
        (1, 1),
        Projection::Orthographic,
        DepthRange::Standard,
    );
    let ortho = (ortho.proj, ortho.proj_inv);
    // With fog, smoothstep at 0.5 and 0.75 leaves 50% and 15.625%
    // of the color respectively. The layers contribute 1/2 and 1/4
    // to the premultiplied color, with a combined alpha of 3/4.
    let fogged = [15, 29, 59, 191];
    for (proj, enabled, tint, expected) in [
        (perspective, false, 0., [[38, 77, 153, 191]; 3]),
        (perspective, true, 0., [fogged; 3]),
        // Parallel side rays start at x = ±4/3 and miss both layers.
        (ortho, true, 0., [[0; 4], fogged, [0; 4]]),
        (perspective, true, 1., [[132, 147, 177, 191]; 3]),
    ] {
        (params.proj_matrix, params.proj_inv_matrix) = proj;
        params.settings.ray_trace_fog = enabled;
        params.settings.fog_color = [tint, tint, tint, 1.];
        let rgba = standalone
            .raytrace(&gpu.device, &gpu.queue, &primitives, &bvh, &params)
            .unwrap();
        let uniforms = gpu.buffer(
            &[RaytraceUniforms::from_params(&params, &primitives, &bvh)],
            true,
        );
        gpu.dispatch(
            &shaders::artifact_raytrace_output_buffer(),
            "main",
            &[
                (0, &uniforms),
                (1, &spheres),
                (2, &cylinders),
                (3, &capsules),
                (4, &triangles),
                (5, &nodes),
                (6, &indices),
                (7, &output),
                (8, &metadata),
            ],
        );
        let packed = gpu.read::<u32>(&output);
        for (path, pixels) in [
            ("standalone", rgba.as_slice()),
            ("artifact", bytemuck::cast_slice(&packed)),
        ] {
            assert_eq!(pixels.len(), 12);
            for (pixel, expected) in pixels.as_chunks::<4>().0.iter().zip(expected) {
                assert!(
                    pixel.iter().zip(expected).all(|(&a, b)| a.abs_diff(b) <= 1),
                    "{path} fog={enabled} tint={tint}: {pixel:?}, expected {expected:?}"
                );
            }
        }
    }
}

#[test]
#[ignore = "requires a real GPU; run make test-gpu"]
fn gpu_artifact_and_standalone_transparent_receivers_gate_shadows() {
    use crate::bvh::BvhNode;
    use crate::gpu::uniforms::RaytraceUniforms;
    use bytemuck::Zeroable;
    let gpu = ArtifactGpu::new();
    // A known hit on a transparent receiver, with an opaque blocker toward the light.
    // Probing shade directly separates shadow receiving from camera occlusion.
    let spheres = gpu.buffer(
        &[GpuSphere::new([0.0, 0.0, 1.5], 0.2, [1.0; 4], 0.0)],
        false,
    );
    let cylinders = gpu.buffer(&[GpuCylinder::zeroed()], false);
    let capsules = gpu.buffer(&[GpuCapsule::zeroed()], false);
    let nodes = gpu.buffer(
        &[BvhNode {
            min: [-0.2, -0.2, 1.3],
            max: [0.2, 0.2, 1.7],
            left_or_first: 0,
            count: 1,
        }],
        false,
    );
    let indices = gpu.buffer(&[0_u32], false);
    let metadata = gpu.buffer(
        &[ArtifactPrimitiveMetadata {
            sphere_count: 1,
            cylinder_count: 0,
            capsule_count: 0,
            triangle_count: 1,
            primitive_count: 2,
            triangle_capacity: 1,
            visible_triangle_count: 0,
            overflow: 0,
        }],
        false,
    );
    let probe = r#"
@compute @workgroup_size(1)
fn shadow_probe() {
    let ray = Ray(vec3<f32>(0.0,0.0,2.0),vec3<f32>(0.0,0.0,-1.0));
    let hit = intersect_triangle(ray, triangles[0]);
    let color = shade(ray, hit);
    output_pixels[0] = bitcast<u32>(color.x);
    output_pixels[1] = bitcast<u32>(color.y);
    output_pixels[2] = bitcast<u32>(color.z);
}
"#;
    for artifact in [true, false] {
        for alpha in [1.0_f32, 0.5] {
            let triangles = if artifact {
                gpu.buffer(&[compact_triangle(1.0, alpha)], false)
            } else {
                gpu.buffer(
                    &[GpuTriangle::new(
                        [-1.0, -1.0, 1.0],
                        [1.0, -1.0, 1.0],
                        [0.0, 1.0, 1.0],
                        [0.0, 0.6, 0.8],
                        [0.0, 0.6, 0.8],
                        [0.0, 0.6, 0.8],
                        [0.2, 0.4, 0.8, alpha],
                        1.0 - alpha,
                    )],
                    false,
                )
            };

            for positional in [false, true] {
                for (shadows, transparent_shadows) in [(false, false), (true, false), (true, true)]
                {
                    let mut settings = crate::gpu::RaytraceParams::new(1, 1);
                    settings.settings.ray_shadow = shadows;
                    settings.settings.ray_transparency_shadows = transparent_shadows;
                    settings.settings.ambient = 0.1;
                    settings.settings.direct = if positional { 0.0 } else { 1.0 };
                    settings.settings.reflect = if positional { 1.0 } else { 0.0 };
                    settings.settings.specular = 0.0;
                    settings.settings.light_count = if positional { 2 } else { 1 };
                    settings.settings.light_dirs[0] = [0.0, 0.0, -1.0, 0.0];
                    let uniforms = gpu.buffer(
                        &[RaytraceUniforms::from_counts(&settings, 1, 0, 0, 1, 1)],
                        true,
                    );
                    let output = gpu.buffer(&[0_u32; 3], false);
                    let mut bindings = vec![
                        (0, &uniforms),
                        (1, &spheres),
                        (2, &cylinders),
                        (3, &capsules),
                        (4, &triangles),
                        (5, &nodes),
                        (6, &indices),
                    ];
                    let source = if artifact {
                        bindings.extend([(7, &output), (8, &metadata)]);
                        shaders::artifact_raytrace_output_buffer() + probe
                    } else {
                        bindings.push((10, &output));
                        format!("{}\n@group(0) @binding(10) var<storage, read_write> output_pixels: array<u32>;\n{probe}", shaders::raytrace())
                    };
                    gpu.dispatch(&source, "shadow_probe", &bindings);
                    let shadowed = shadows && (alpha == 1.0 || transparent_shadows);
                    let brightness = if shadowed { 0.1 } else { 0.9 };
                    for (actual, color) in gpu.read::<f32>(&output).into_iter().zip([0.2, 0.4, 0.8])
                    {
                        assert!((actual-color*brightness).abs() < 1e-4, "alpha={alpha}, positional={positional}, shadows={shadows}, transparent_shadows={transparent_shadows}: {actual}");
                    }
                }
            }
        }
    }
}

#[test]
#[ignore = "requires a real GPU; run make test-gpu"]
fn gpu_artifact_bvh_ignores_stale_inactive_leaves_in_streaming_chunks() {
    use self::layout::ArtifactBvhParams;
    use crate::bvh::BvhNode;
    let gpu = ArtifactGpu::new();
    let live = BvhNode {
        min: [-1.0; 3],
        max: [1.0; 3],
        left_or_first: 0,
        count: 1,
    };
    let stale = BvhNode {
        min: [-100.0; 3],
        max: [100.0; 3],
        left_or_first: 50,
        count: 4,
    };
    let nodes = gpu.buffer(&[stale, stale, stale, live, stale, stale, stale], false);
    let metadata = gpu.buffer(
        &[ArtifactPrimitiveMetadata {
            sphere_count: 1,
            cylinder_count: 0,
            capsule_count: 0,
            triangle_count: 0,
            primitive_count: 1,
            triangle_capacity: 0,
            visible_triangle_count: 0,
            overflow: 0,
        }],
        false,
    );
    for (level_start, level_count) in [(3, 2), (1, 1)] {
        let params = gpu.buffer(
            &[ArtifactBvhParams {
                leaf_slots: 4,
                leaf_start: 3,
                level_start,
                level_count,
                dispatch_width: 128,
                _pad0: 0,
                _pad1: 0,
            }],
            true,
        );
        gpu.dispatch(
            &shaders::artifact_bvh(),
            "build_internal",
            &[(4, &nodes), (6, &params), (7, &metadata)],
        );
    }
    let actual = gpu.read::<BvhNode>(&nodes);
    assert_eq!(actual[0].min, live.min);
    assert_eq!(actual[0].max, live.max);
    assert_eq!(actual[0].left_or_first, live.left_or_first);
    assert_eq!(actual[0].count, 1);
    assert_eq!(actual[2].count, 0);
    assert_eq!(actual[2].left_or_first, u32::MAX);
}
