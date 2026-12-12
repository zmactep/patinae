//! Native one-pixel and adjustable-width line color pipelines.
//! Wider lines use an eight-vertex cap/body strip per bond.
//!
//! Bind groups:
//! - 0: `FrameUniforms` (`RenderContext`)
//! - 1: shadow placeholder (`RenderContext`)
//! - 2: [`SceneStoreLayout`] — scene-wide LUTs + `obj` dynamic-uniform
//!
//! Lines always write opaque color and can cast shadows.

use crate::context::RenderContext;
use crate::pipelines::{DrawPass, DrawPipelines, DrawShader};
use crate::representations::line::{LineInstance, LINE_TOPOLOGY};
use crate::representations::DrawPhase;
use crate::scene_store::SceneStoreLayout;
use crate::shader_source::{LINE_NATIVE_WGSL, LINE_WGSL};

pub(crate) struct LinePipeline {
    pub(crate) standard: DrawPipelines,
    pub(crate) native: DrawPipelines,
}

impl LinePipeline {
    pub fn new(ctx: &RenderContext, scene_layout: &SceneStoreLayout) -> Self {
        let shader = DrawShader::new(
            ctx,
            "patinae.line",
            LINE_WGSL,
            &[
                &ctx.frame.bind_group_layout,
                &ctx.lighting.bind_group_layout,
                &scene_layout.bind_group_layout,
            ],
            LineInstance::vertex_layout(),
            LINE_TOPOLOGY,
        );
        let native = DrawShader::new(
            ctx,
            "patinae.line.native",
            LINE_NATIVE_WGSL,
            &[
                &ctx.frame.bind_group_layout,
                &ctx.lighting.bind_group_layout,
                &scene_layout.bind_group_layout,
            ],
            LineInstance::vertex_layout(),
            wgpu::PrimitiveTopology::LineList,
        );
        let line = |shader: DrawShader| DrawPipelines {
            opaque: shader.color(ctx, DrawPhase::Opaque),
            translucent: None,
            shadow: Some(shader.pipeline(ctx, DrawPass::Shadow, false)),
        };
        Self {
            standard: line(shader),
            native: line(native),
        }
    }
}
