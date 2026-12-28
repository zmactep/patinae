//! Pipeline construction helpers.
//!
//! Two color-target shapes are supported:
//!
//! - **Opaque fast-path** — single host-format target with `depth_write =
//!   true` and no blending. Reps default to this when their material LUT
//!   contains no per-atom α < 1 and no global transparency setting. This
//!   skips the WBOIT accum/reveal bandwidth and the composite pass for
//!   the common all-opaque scene.
//! - **WBOIT translucent** — twin (accum, reveal) targets with the
//!   blend modes documented below. Activated per-rep when transparency
//!   is present; final composite pass alpha-blends the result on top of
//!   the opaque content already written to the host target.
//!
//! Use `opaque_color_target(host_format)` for the opaque path and
//! `translucent_color_targets()` for the WBOIT path.

pub mod cartoon;
pub mod dot;
pub mod ellipsoid;
pub mod line;
pub mod map;
pub mod mesh;
pub mod sphere;
pub mod stick;
pub mod stroke;
pub mod surface;
pub mod wboit_composite;

use crate::context::RenderContext;
use crate::frame::{ACCUM_FORMAT, DEPTH_FORMAT, REVEAL_FORMAT};
use crate::representations::DrawPhase;
use crate::shader_source;

/// Reuse one shader module and layout for all passes over the same geometry.
struct DrawShader {
    module: wgpu::ShaderModule,
    layout: wgpu::PipelineLayout,
    vertex: wgpu::VertexBufferLayout<'static>,
    topology: wgpu::PrimitiveTopology,
    label: &'static str,
}

#[derive(Clone, Copy)]
pub(crate) enum DrawPass {
    Color(DrawPhase),
    Shadow,
}

impl DrawShader {
    fn new(
        ctx: &RenderContext,
        label: &'static str,
        wgsl: &str,
        layouts: &[&wgpu::BindGroupLayout],
        vertex: wgpu::VertexBufferLayout<'static>,
        topology: wgpu::PrimitiveTopology,
    ) -> Self {
        let module = ctx
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(&format!("{label}.shader")),
                source: wgpu::ShaderSource::Wgsl(shader_source::expand(wgsl).into()),
            });
        let layout = ctx
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(&format!("{label}.pipeline_layout")),
                bind_group_layouts: &layouts.iter().copied().map(Some).collect::<Vec<_>>(),
                immediate_size: 0,
            });
        Self {
            module,
            layout,
            vertex,
            topology,
            label,
        }
    }

    fn pipeline(
        &self,
        ctx: &RenderContext,
        pass: DrawPass,
        unfiltered: bool,
    ) -> wgpu::RenderPipeline {
        use crate::frame::{LIGHT_DEPTH, MAIN_DEPTH};
        let (suffix, fragment, write, compare, targets): (_, _, _, _, &[_]) = match pass {
            DrawPass::Color(DrawPhase::Opaque) => (
                "pipeline_opaque",
                "fs_opaque",
                true,
                MAIN_DEPTH.closer(),
                &opaque_color_target(ctx.color_format),
            ),
            DrawPass::Color(DrawPhase::Wboit) => (
                "pipeline",
                "fs_main",
                false,
                MAIN_DEPTH.closer_or_equal(),
                &translucent_color_targets(),
            ),
            // Opaque dot samples overlap in arbitrary GPU compaction order.
            // Keep the nearest sample's color and fog depth, as in picking.
            DrawPass::Color(DrawPhase::FastOverlay) => (
                "fast_overlay.pipeline",
                "fs_opaque",
                true,
                MAIN_DEPTH.closer_or_equal(),
                &opaque_color_target(ctx.color_format),
            ),
            DrawPass::Shadow => ("shadow", "fs_depth", true, LIGHT_DEPTH.closer(), &[]),
        };
        let variant = if unfiltered { ".unfiltered" } else { "" };
        ctx.device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(&format!("{}.{suffix}{variant}", self.label)),
                layout: Some(&self.layout),
                vertex: wgpu::VertexState {
                    module: &self.module,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[Some(self.vertex.clone())],
                },
                primitive: wgpu::PrimitiveState {
                    topology: self.topology,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(write),
                    depth_compare: Some(compare),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &self.module,
                    entry_point: Some(fragment),
                    compilation_options: wgpu::PipelineCompilationOptions {
                        constants: if unfiltered {
                            &[("FULL_VISIBILITY", 1.0)]
                        } else {
                            &[]
                        },
                        ..Default::default()
                    },
                    targets,
                }),
                multiview_mask: None,
                cache: None,
            })
    }

    fn color(&self, ctx: &RenderContext, phase: DrawPhase) -> wgpu::RenderPipeline {
        self.pipeline(ctx, DrawPass::Color(phase), false)
    }

    fn pipelines(&self, ctx: &RenderContext) -> DrawPipelines {
        DrawPipelines {
            opaque: self.color(ctx, DrawPhase::Opaque),
            translucent: Some(self.color(ctx, DrawPhase::Wboit)),
            shadow: Some(self.pipeline(ctx, DrawPass::Shadow, false)),
        }
    }
}

pub(crate) struct DrawPipelines {
    pub(crate) opaque: wgpu::RenderPipeline,
    pub(crate) translucent: Option<wgpu::RenderPipeline>,
    pub(crate) shadow: Option<wgpu::RenderPipeline>,
}

/// Surface and cartoon use the same indexed geometry for either visibility mode.
pub(crate) struct TrianglePipelines {
    pub(crate) filtered: DrawPipelines,
    shader: DrawShader,
    opaque: std::sync::OnceLock<wgpu::RenderPipeline>,
    translucent: std::sync::OnceLock<wgpu::RenderPipeline>,
}

impl TrianglePipelines {
    fn new(ctx: &RenderContext, shader: DrawShader) -> Self {
        Self {
            filtered: shader.pipelines(ctx),
            shader,
            opaque: Default::default(),
            translucent: Default::default(),
        }
    }

    pub(crate) fn unfiltered(
        &self,
        ctx: &RenderContext,
        phase: DrawPhase,
    ) -> Option<&wgpu::RenderPipeline> {
        let slot = match phase {
            DrawPhase::Opaque => &self.opaque,
            DrawPhase::Wboit => &self.translucent,
            DrawPhase::FastOverlay => return None,
        };
        Some(slot.get_or_init(|| self.shader.pipeline(ctx, DrawPass::Color(phase), true)))
    }
}

/// Single host-format target with no blending and full color/depth write.
/// Use for the opaque pass — direct write into the swap-chain texture.
pub fn opaque_color_target(
    host_format: wgpu::TextureFormat,
) -> [Option<wgpu::ColorTargetState>; 1] {
    [Some(wgpu::ColorTargetState {
        format: host_format,
        blend: None,
        write_mask: wgpu::ColorWrites::ALL,
    })]
}

/// Color-target descriptors for the translucent pass. Order matters and must
/// match `TranslucentOut` in `shaders/common/wboit.wgsl`:
///   @location(0) = accum
///   @location(1) = reveal
pub fn translucent_color_targets() -> [Option<wgpu::ColorTargetState>; 2] {
    [
        Some(wgpu::ColorTargetState {
            format: ACCUM_FORMAT,
            blend: Some(wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::One,
                    dst_factor: wgpu::BlendFactor::One,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::One,
                    dst_factor: wgpu::BlendFactor::One,
                    operation: wgpu::BlendOperation::Add,
                },
            }),
            write_mask: wgpu::ColorWrites::ALL,
        }),
        Some(wgpu::ColorTargetState {
            format: REVEAL_FORMAT,
            blend: Some(wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::Zero,
                    dst_factor: wgpu::BlendFactor::OneMinusSrc,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::Zero,
                    dst_factor: wgpu::BlendFactor::OneMinusSrc,
                    operation: wgpu::BlendOperation::Add,
                },
            }),
            write_mask: wgpu::ColorWrites::RED,
        }),
    ]
}
