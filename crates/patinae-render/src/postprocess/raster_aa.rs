//! Select and dispatch the raster antialiasing method for viewport and capture.
use super::{
    fxaa::FxaaPass,
    smaa::{SmaaBindings, SmaaPass},
};
use crate::{
    context::RenderContext,
    frame::{FrameTargets, SmaaTargets},
    GpuMemoryUsage, RasterAntialias,
};

pub(crate) enum RasterAaPass {
    Off,
    Fxaa(FxaaPass),
    Smaa(SmaaPass),
}

pub(crate) enum RasterBindings {
    Fxaa(wgpu::BindGroup),
    Smaa(SmaaBindings),
}

impl RasterAaPass {
    pub(crate) fn new(ctx: &RenderContext, mode: RasterAntialias) -> Self {
        match mode {
            RasterAntialias::Off => Self::Off,
            RasterAntialias::Fxaa => Self::Fxaa(FxaaPass::new(ctx)),
            RasterAntialias::Smaa => Self::Smaa(SmaaPass::new(ctx)),
        }
    }

    pub(crate) fn mode(&self) -> RasterAntialias {
        match self {
            Self::Off => RasterAntialias::Off,
            Self::Fxaa(_) => RasterAntialias::Fxaa,
            Self::Smaa(_) => RasterAntialias::Smaa,
        }
    }

    pub(crate) fn fixed_usage(&self) -> GpuMemoryUsage {
        if matches!(self, Self::Smaa(_)) {
            SmaaPass::TABLE_USAGE
        } else {
            GpuMemoryUsage::default()
        }
    }

    /// FXAA filters the original coverage and composites in its resolve.
    /// Off and SMAA use the ordinary scene passes to composite materials once.
    pub(crate) fn scene_clear_color(&self, background: wgpu::Color) -> wgpu::Color {
        match self {
            Self::Fxaa(_) => wgpu::Color::TRANSPARENT,
            Self::Off | Self::Smaa(_) => background,
        }
    }

    /// Choose the requested mode or the highest fallback that fits the viewport budget.
    pub(crate) fn fitting_mode(
        &self,
        requested: RasterAntialias,
        frame: &FrameTargets,
        budget: u64,
        viewport_bytes: u64,
    ) -> RasterAntialias {
        let maps = SmaaTargets::usage(frame.width, frame.height).capacity_bytes;
        let reclaimable =
            self.fixed_usage().capacity_bytes + if frame.smaa.is_some() { maps } else { 0 };
        let fxaa_bytes = viewport_bytes.saturating_sub(reclaimable);
        if fxaa_bytes > budget {
            RasterAntialias::Off
        } else if requested == RasterAntialias::Smaa
            && fxaa_bytes + maps + SmaaPass::TABLE_USAGE.capacity_bytes > budget
        {
            RasterAntialias::Fxaa
        } else {
            requested
        }
    }

    pub(crate) fn bindings(
        &self,
        device: &wgpu::Device,
        frame: &FrameTargets,
        source: Option<&wgpu::TextureView>,
    ) -> Option<RasterBindings> {
        let source = source?;
        match self {
            Self::Off => None,
            Self::Fxaa(pass) => Some(RasterBindings::Fxaa(pass.make_bind_group(device, source))),
            Self::Smaa(pass) => {
                let targets = frame.smaa.as_ref().expect("prepared SMAA targets");
                Some(RasterBindings::Smaa(
                    pass.make_bindings(device, targets, source),
                ))
            }
        }
    }

    pub(crate) fn record(
        &self,
        frame: &FrameTargets,
        output: &wgpu::TextureView,
        encoder: &mut wgpu::CommandEncoder,
        bindings: &RasterBindings,
        background: wgpu::Color,
        timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>,
    ) {
        match (self, bindings) {
            (Self::Fxaa(pass), RasterBindings::Fxaa(group)) => {
                pass.record(output, encoder, group, background, timestamps)
            }
            (Self::Smaa(pass), RasterBindings::Smaa(group)) => {
                let targets = frame.smaa.as_ref().expect("prepared SMAA targets");
                pass.record(targets, output, encoder, group, timestamps);
            }
            _ => unreachable!("AA bindings must match active method"),
        }
    }
}
