//! Central registry for built-in render representations.
//!
//! The renderer does not expose a custom-representation extension point. This
//! table is the crate-local source of truth for built-in representation
//! construction and per-pass pipeline routing.

use patinae_mol::{DirtyFlags, RepMask};

use crate::compute::cull::CullPipeline;
use crate::context::RenderContext;
use crate::memory::{RepBudgetRequest, RepMemoryEstimate, RepQualityLevel};
use crate::picking::pass::{IdPassPurpose, PickingPass};
use crate::picking::{ObjectId, RepKind};
use crate::pipelines::DrawPass;
use crate::render_input::RenderObjectInput;
use crate::render_state::state::GeometryRuntime;
use crate::representations::cartoon::CartoonRep;
use crate::representations::dot::DotRep;
use crate::representations::ellipsoid::EllipsoidRep;
use crate::representations::line::LineRep;
use crate::representations::sphere::SphereRep;
use crate::representations::stick::StickRep;
use crate::representations::surface::SurfaceRep;
use crate::representations::{DrawPhase, Representation};
use crate::scene_store::SceneStore;

pub(crate) fn uses_native_lines(rep: &dyn Representation) -> bool {
    rep.as_any()
        .downcast_ref::<LineRep>()
        .is_some_and(LineRep::uses_native_lines)
}

type RepConstructor = fn(&wgpu::Device) -> Box<dyn Representation>;
type RepEstimator =
    fn(&RenderObjectInput<'_>, &patinae_settings::ResolvedSettings) -> Vec<RepMemoryEstimate>;

pub(crate) struct RepCatalogEntry {
    pub(crate) kind: RepKind,
    pub(crate) mask: RepMask,
    constructor: RepConstructor,
    estimator: RepEstimator,
    budget_invalidating_dirty: DirtyFlags,
    pub(crate) cullable: bool,
}

impl RepCatalogEntry {
    pub(crate) fn construct(&self, device: &wgpu::Device) -> Box<dyn Representation> {
        (self.constructor)(device)
    }

    pub(crate) fn budget_request(
        &self,
        input: &RenderObjectInput<'_>,
        settings: &patinae_settings::ResolvedSettings,
    ) -> RepBudgetRequest {
        let mut estimates = (self.estimator)(input, settings);
        if estimates.is_empty() {
            estimates.push(RepMemoryEstimate {
                required_bytes: 0,
                scratch_bytes: 0,
                capacity_bytes: 0,
                quality: RepQualityLevel::Full,
                can_chunk: false,
                can_skip: true,
            });
        }
        RepBudgetRequest::new(input.object_id, self.kind, estimates)
    }

    pub(crate) fn budget_estimate_invalidated_by(&self, dirty: DirtyFlags) -> bool {
        dirty.intersects(self.budget_invalidating_dirty)
    }

    pub(crate) fn draw_pipeline<'a>(
        &self,
        ctx: &RenderContext,
        geometry: &'a GeometryRuntime,
        store: &SceneStore,
        object: ObjectId,
        pass: DrawPass,
        rep: &dyn Representation,
    ) -> Option<&'a wgpu::RenderPipeline> {
        let standard = match self.kind {
            RepKind::Sphere => &geometry.sphere_pipeline,
            RepKind::Stick => &geometry.stick_pipeline,
            RepKind::Line if uses_native_lines(rep) => &geometry.line_pipeline.native,
            RepKind::Line => &geometry.line_pipeline.standard,
            RepKind::Dot => {
                return matches!(pass, DrawPass::Color(DrawPhase::FastOverlay))
                    .then_some(&geometry.dot_pipeline);
            }
            RepKind::Mesh => &geometry.mesh_pipeline,
            RepKind::Surface | RepKind::Cartoon | RepKind::Ribbon => {
                let surface = self.kind == RepKind::Surface;
                let triangles = if surface {
                    &geometry.surface_pipeline
                } else {
                    &geometry.cartoon_pipeline
                };
                // Only surface also benefits from specializing the translucent pass.
                match pass {
                    DrawPass::Color(phase)
                        if (surface || phase == DrawPhase::Opaque)
                            && store.can_draw_unfiltered(object, self.mask) =>
                    {
                        return triangles.unfiltered(ctx, phase);
                    }
                    _ => &triangles.filtered,
                }
            }
            RepKind::Ellipsoid => &geometry.ellipsoid_pipeline,
            _ => return None,
        };
        match pass {
            DrawPass::Color(DrawPhase::Opaque) => Some(&standard.opaque),
            DrawPass::Color(DrawPhase::Wboit) => standard.translucent.as_ref(),
            DrawPass::Color(DrawPhase::FastOverlay) => None,
            DrawPass::Shadow => standard.shadow.as_ref(),
        }
    }

    pub(crate) fn picking_pipeline<'a>(
        &self,
        id_pass: &'a PickingPass,
        purpose: IdPassPurpose,
        native_lines: bool,
    ) -> Option<&'a wgpu::RenderPipeline> {
        match self.kind {
            RepKind::Sphere => Some(&id_pass.sphere_pipeline),
            RepKind::Stick => Some(&id_pass.stick_pipeline),
            RepKind::Line => Some(match purpose {
                IdPassPurpose::HitTest if native_lines => &id_pass.line_thin_pipeline,
                IdPassPurpose::HitTest => &id_pass.line_pipeline,
                IdPassPurpose::Overlay if native_lines => &id_pass.line_native_overlay_pipeline,
                IdPassPurpose::Overlay => &id_pass.line_overlay_pipeline,
            }),
            RepKind::Dot => Some(&id_pass.dot_pipeline),
            RepKind::Mesh => Some(&id_pass.std_vertex_line_pipeline),
            RepKind::Surface | RepKind::Cartoon | RepKind::Ribbon => {
                Some(&id_pass.std_vertex_pipeline)
            }
            RepKind::Ellipsoid => Some(&id_pass.ellipsoid_pipeline),
            _ => None,
        }
    }

    pub(crate) fn cull_pipeline<'a>(
        &self,
        cull: &'a CullPipeline,
    ) -> Option<&'a wgpu::ComputePipeline> {
        match self.kind {
            RepKind::Sphere => Some(&cull.pipeline_sphere),
            RepKind::Stick => Some(&cull.pipeline_stick),
            RepKind::Line => Some(&cull.pipeline_line),
            RepKind::Dot => Some(&cull.pipeline_dot),
            RepKind::Ellipsoid => Some(&cull.pipeline_ellipsoid),
            _ => None,
        }
    }

    pub(crate) fn cull_label(&self) -> &'static str {
        match self.kind {
            RepKind::Sphere => "patinae.cull.sphere",
            RepKind::Stick => "patinae.cull.stick",
            RepKind::Line => "patinae.cull.line",
            RepKind::Dot => "patinae.cull.dot",
            RepKind::Ellipsoid => "patinae.cull.ellipsoid",
            _ => "patinae.cull.unknown",
        }
    }
}

pub(crate) fn active_entries(
    visible_reps: RepMask,
) -> impl Iterator<Item = &'static RepCatalogEntry> {
    REPS.iter()
        .filter(move |entry| visible_reps.is_visible(entry.mask))
}

pub(crate) fn entry(kind: RepKind) -> Option<&'static RepCatalogEntry> {
    REPS.iter().find(|entry| entry.kind == kind)
}

fn sphere(device: &wgpu::Device) -> Box<dyn Representation> {
    Box::new(SphereRep::new(device))
}

fn estimate_sphere(
    input: &RenderObjectInput<'_>,
    _settings: &patinae_settings::ResolvedSettings,
) -> Vec<RepMemoryEstimate> {
    crate::representations::sphere::budget_estimates(input)
}

fn stick(device: &wgpu::Device) -> Box<dyn Representation> {
    Box::new(StickRep::new(device))
}

fn estimate_stick(
    input: &RenderObjectInput<'_>,
    settings: &patinae_settings::ResolvedSettings,
) -> Vec<RepMemoryEstimate> {
    crate::representations::stick::budget_estimates(input, settings)
}

fn line(device: &wgpu::Device) -> Box<dyn Representation> {
    Box::new(LineRep::new(device))
}

fn estimate_line(
    input: &RenderObjectInput<'_>,
    _settings: &patinae_settings::ResolvedSettings,
) -> Vec<RepMemoryEstimate> {
    crate::representations::line::budget_estimates(input)
}

fn dot(device: &wgpu::Device) -> Box<dyn Representation> {
    Box::new(DotRep::new(device))
}

fn estimate_dot(
    input: &RenderObjectInput<'_>,
    _settings: &patinae_settings::ResolvedSettings,
) -> Vec<RepMemoryEstimate> {
    crate::representations::dot::budget_estimates(input)
}

fn surface(device: &wgpu::Device) -> Box<dyn Representation> {
    Box::new(SurfaceRep::new(device))
}

fn estimate_surface(
    input: &RenderObjectInput<'_>,
    settings: &patinae_settings::ResolvedSettings,
) -> Vec<RepMemoryEstimate> {
    crate::representations::surface::budget_estimates(
        input,
        settings,
        crate::representations::surface::SurfaceMode::Surface,
    )
}

fn mesh(device: &wgpu::Device) -> Box<dyn Representation> {
    Box::new(SurfaceRep::new_mesh(device))
}

fn estimate_mesh(
    input: &RenderObjectInput<'_>,
    settings: &patinae_settings::ResolvedSettings,
) -> Vec<RepMemoryEstimate> {
    crate::representations::surface::budget_estimates(
        input,
        settings,
        crate::representations::surface::SurfaceMode::Mesh,
    )
}

fn cartoon(device: &wgpu::Device) -> Box<dyn Representation> {
    Box::new(CartoonRep::new(device))
}

fn estimate_cartoon(
    input: &RenderObjectInput<'_>,
    settings: &patinae_settings::ResolvedSettings,
) -> Vec<RepMemoryEstimate> {
    crate::representations::cartoon::budget_estimates(
        input,
        settings,
        crate::representations::cartoon::CartoonMode::Cartoon,
    )
}

fn ribbon(device: &wgpu::Device) -> Box<dyn Representation> {
    Box::new(CartoonRep::new_ribbon(device))
}

fn estimate_ribbon(
    input: &RenderObjectInput<'_>,
    settings: &patinae_settings::ResolvedSettings,
) -> Vec<RepMemoryEstimate> {
    crate::representations::cartoon::budget_estimates(
        input,
        settings,
        crate::representations::cartoon::CartoonMode::Ribbon,
    )
}

fn ellipsoid(device: &wgpu::Device) -> Box<dyn Representation> {
    Box::new(EllipsoidRep::new(device))
}

fn estimate_ellipsoid(
    input: &RenderObjectInput<'_>,
    _settings: &patinae_settings::ResolvedSettings,
) -> Vec<RepMemoryEstimate> {
    crate::representations::ellipsoid::budget_estimates(input)
}

// Count-based instance estimates remain valid during coordinate-only updates.
const COUNT_BUDGET_DIRTY: DirtyFlags = DirtyFlags::TOPOLOGY
    .union(DirtyFlags::REPS)
    .union(DirtyFlags::VISIBILITY)
    .union(DirtyFlags::LOD);
// Surface tiles and backbone runs depend on coordinates. Their cached resource
// bounds cannot authorize allocations after the geometry changes.
const GEOMETRY_BUDGET_DIRTY: DirtyFlags = COUNT_BUDGET_DIRTY.union(DirtyFlags::COORDS);

pub(crate) const REPS: &[RepCatalogEntry] = &[
    RepCatalogEntry {
        kind: RepKind::Sphere,
        mask: RepMask::SPHERES,
        constructor: sphere,
        estimator: estimate_sphere,
        budget_invalidating_dirty: COUNT_BUDGET_DIRTY,
        cullable: true,
    },
    RepCatalogEntry {
        kind: RepKind::Stick,
        mask: RepMask::STICKS,
        constructor: stick,
        estimator: estimate_stick,
        budget_invalidating_dirty: COUNT_BUDGET_DIRTY,
        cullable: true,
    },
    RepCatalogEntry {
        kind: RepKind::Line,
        mask: RepMask::LINES,
        constructor: line,
        estimator: estimate_line,
        budget_invalidating_dirty: COUNT_BUDGET_DIRTY,
        cullable: true,
    },
    RepCatalogEntry {
        kind: RepKind::Dot,
        mask: RepMask::DOTS,
        constructor: dot,
        estimator: estimate_dot,
        budget_invalidating_dirty: COUNT_BUDGET_DIRTY,
        cullable: true,
    },
    RepCatalogEntry {
        kind: RepKind::Surface,
        mask: RepMask::SURFACE,
        constructor: surface,
        estimator: estimate_surface,
        budget_invalidating_dirty: GEOMETRY_BUDGET_DIRTY,
        cullable: false,
    },
    RepCatalogEntry {
        kind: RepKind::Mesh,
        mask: RepMask::MESH,
        constructor: mesh,
        estimator: estimate_mesh,
        budget_invalidating_dirty: GEOMETRY_BUDGET_DIRTY,
        cullable: false,
    },
    RepCatalogEntry {
        kind: RepKind::Cartoon,
        mask: RepMask::CARTOON,
        constructor: cartoon,
        estimator: estimate_cartoon,
        budget_invalidating_dirty: GEOMETRY_BUDGET_DIRTY,
        cullable: false,
    },
    RepCatalogEntry {
        kind: RepKind::Ribbon,
        mask: RepMask::RIBBON,
        constructor: ribbon,
        estimator: estimate_ribbon,
        budget_invalidating_dirty: GEOMETRY_BUDGET_DIRTY,
        cullable: false,
    },
    RepCatalogEntry {
        kind: RepKind::Ellipsoid,
        mask: RepMask::ELLIPSOIDS,
        constructor: ellipsoid,
        estimator: estimate_ellipsoid,
        budget_invalidating_dirty: COUNT_BUDGET_DIRTY,
        cullable: true,
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_resource_bounds_are_invalidated_by_coordinate_changes() {
        for kind in [
            RepKind::Surface,
            RepKind::Mesh,
            RepKind::Cartoon,
            RepKind::Ribbon,
        ] {
            let entry = entry(kind).expect("catalog entry");
            assert!(
                entry.budget_estimate_invalidated_by(DirtyFlags::COORDS),
                "{kind:?} must re-estimate on COORDS"
            );
            for dirty in [
                DirtyFlags::TOPOLOGY,
                DirtyFlags::REPS,
                DirtyFlags::VISIBILITY,
                DirtyFlags::LOD,
            ] {
                assert!(
                    entry.budget_estimate_invalidated_by(dirty),
                    "{kind:?} should re-estimate on {dirty:?}"
                );
            }
        }
    }

    #[test]
    fn count_resource_bounds_are_reused_on_coordinate_changes() {
        for entry in REPS.iter().filter(|entry| entry.cullable) {
            assert!(
                !entry.budget_estimate_invalidated_by(DirtyFlags::COORDS),
                "{:?} must not re-estimate on COORDS",
                entry.kind
            );
        }
    }
}
