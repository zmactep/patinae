//! Cartoon / ribbon color pipeline — `StdVertex` triangle list, scene-store
//! group 2, per-rep alpha multiplier on group 3.
//!
//! Bind groups:
//! - 0: `FrameUniforms` (`RenderContext`)
//! - 1: shadow placeholder (`RenderContext`)
//! - 2: [`SceneStoreLayout`] — scene-wide LUTs + `obj` dynamic-uniform
//! - 3: [`CartoonParamsLayout`] — per-rep alpha multiplier
//!
//! Reuses `StdVertex` from the mesh module. `cartoon.wgsl` reads atom
//! state from the scene-wide `SceneStore` via `INCLUDE_SCENE`.

use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};

use crate::context::RenderContext;
use crate::frame::DEPTH_FORMAT;
use crate::pipelines::{opaque_color_target, DrawShader, TrianglePipelines};
use crate::representations::mesh::StdVertex;
use crate::scene_store::SceneStoreLayout;
use crate::shader_source::CARTOON_WGSL;

/// Mirror of `CartoonParams` in `shaders/representations/cartoon.wgsl`.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct CartoonParams {
    pub alpha_mul: f32,
    pub color_slot: u32,
    pub _pad1: u32,
    pub _pad2: u32,
}

impl CartoonParams {
    pub const SIZE: u64 = std::mem::size_of::<Self>() as u64;
}

impl Default for CartoonParams {
    fn default() -> Self {
        Self {
            alpha_mul: 1.0,
            color_slot: 0,
            _pad1: 0,
            _pad2: 0,
        }
    }
}

pub struct CartoonParamsLayout {
    pub bind_group_layout: wgpu::BindGroupLayout,
}

impl CartoonParamsLayout {
    pub fn new(device: &wgpu::Device) -> Self {
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("patinae.cartoon.params_layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(CartoonParams::SIZE),
                },
                count: None,
            }],
        });
        Self { bind_group_layout }
    }
}

impl TrianglePipelines {
    pub(crate) fn cartoon(
        ctx: &RenderContext,
        scene_layout: &SceneStoreLayout,
        cartoon_layout: &CartoonParamsLayout,
    ) -> Self {
        let shader = DrawShader::new(
            ctx,
            "patinae.cartoon",
            CARTOON_WGSL,
            &[
                &ctx.frame.bind_group_layout,
                &ctx.lighting.bind_group_layout,
                &scene_layout.bind_group_layout,
                &cartoon_layout.bind_group_layout,
            ],
            StdVertex::vertex_layout(),
            wgpu::PrimitiveTopology::TriangleList,
        );
        Self::new(ctx, shader)
    }
}

pub(crate) struct OccludedCartoonPipeline {
    pub(crate) layout: wgpu::BindGroupLayout,
    pub(crate) pipeline: wgpu::RenderPipeline,
}

impl OccludedCartoonPipeline {
    pub(crate) fn new(
        ctx: &RenderContext,
        scene_layout: &SceneStoreLayout,
        cartoon: &TrianglePipelines,
    ) -> Self {
        let layout = create_occluded_pull_layout(&ctx.device);
        let pipeline =
            build_occluded_pull_pipeline(ctx, scene_layout, &layout, &cartoon.shader.module);
        Self { layout, pipeline }
    }
}

/// Bind group layout (group 3) for occluded cartoon vertex-pulling draws.
///
/// Keeps all resources within the four standard bind groups:
/// - binding 0: `CartoonParams` uniform
/// - binding 1: `StdVertex` storage buffer
/// - binding 2: compacted visible cluster IDs (`array<u32>`)
/// - binding 3: pull metadata uniform `vec4<u32>(corner_count, chunk_verts, 0, indexed)`
/// - binding 4: triangle indices for compact geometry
fn create_occluded_pull_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("patinae.cartoon.occluded_pull_layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(CartoonParams::SIZE),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(16),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    })
}

/// Reverse primitive order and an inclusive depth test preserve the original winner on depth ties.
fn build_occluded_pull_pipeline(
    ctx: &RenderContext,
    scene_layout: &SceneStoreLayout,
    pull_layout: &wgpu::BindGroupLayout,
    module: &wgpu::ShaderModule,
) -> wgpu::RenderPipeline {
    let bgls = [
        Some(&ctx.frame.bind_group_layout),
        Some(&ctx.lighting.bind_group_layout),
        Some(&scene_layout.bind_group_layout),
        Some(pull_layout),
    ];
    let pipeline_layout = ctx
        .device
        .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("patinae.cartoon.occluded_pull_layout"),
            bind_group_layouts: &bgls,
            immediate_size: 0,
        });
    let targets = opaque_color_target(ctx.color_format);
    ctx.device
        .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("patinae.cartoon.occluded_pull.pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module,
                entry_point: Some("vs_pull_reverse"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(crate::frame::MAIN_DEPTH.closer_or_equal()),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module,
                entry_point: Some("fs_opaque_full_vis"),
                compilation_options: Default::default(),
                targets: &targets,
            }),
            multiview_mask: None,
            cache: None,
        })
}
