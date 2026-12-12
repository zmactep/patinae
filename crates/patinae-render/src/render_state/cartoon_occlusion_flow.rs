//! Draw large opaque surfaces first so their depth can reject entire cartoon clusters.
use super::state::{RenderFrame, RenderState};
use crate::passes::cartoon_occlusion::CartoonOcclusionPass;
use crate::picking::{ObjectId, RepKind};
use crate::representations::cartoon::CartoonRep;
use crate::representations::surface::SurfaceRep;
use crate::representations::DrawPhase;
use patinae_mol::RepMask;

impl RenderState {
    fn occludable_cartoon_count(&self) -> usize {
        let scene = &self.scene;
        if !self.unbudgeted_metal()
            || !scene.map_draw_order.is_empty()
            || scene
                .draw_order
                .last()
                .is_none_or(|key| key.1 != RepKind::Surface)
            || self.uniforms.viewport[..2]
                != [self.targets.width as f32, self.targets.height as f32]
        {
            return 0;
        }
        // draw_order sorts by kind and then by object. Reversing just this prefix
        // preserves depth ties when the cartoon pass changes from Less to LessEqual.
        let count = scene
            .draw_order
            .iter()
            .take_while(|key| key.1 == RepKind::Cartoon)
            .count();
        if count == 0 {
            return 0;
        }

        let mut large_surface = false;
        for &(id, kind) in &scene.draw_order {
            let entry = &scene.reps[&(id, kind)];
            let mask = match kind {
                RepKind::Surface => {
                    large_surface |= entry
                        .rep
                        .as_any()
                        .downcast_ref::<SurfaceRep>()
                        .is_some_and(SurfaceRep::is_large_occluder);
                    RepMask::SURFACE
                }
                RepKind::Cartoon => RepMask::CARTOON,
                _ => return 0,
            };
            if entry.draw_phase != DrawPhase::Opaque
                || scene.scene_store.needs_raw_draw(ObjectId(id))
                || !scene.scene_store.can_draw_unfiltered(ObjectId(id), mask)
            {
                return 0;
            }
        }
        if large_surface {
            count
        } else {
            0
        }
    }

    /// Releases depth-bound pyramid and cluster caches while keeping compiled
    /// pipelines alive. Runs in O(1) without touching `scene.reps` once cleared.
    pub(super) fn release_cartoon_occlusion_targets(&mut self) {
        if self
            .screen
            .cartoon_occlusion
            .as_mut()
            .is_some_and(CartoonOcclusionPass::clear_depth_cache)
        {
            for entry in self.scene.reps.values_mut() {
                if let Some(rep) = entry.rep.as_any_mut().downcast_mut::<CartoonRep>() {
                    rep.clear_clusters();
                }
            }
        }
    }

    /// Return the prefix to defer only after every draw has a usable replacement.
    pub(super) fn prepare_cartoon_occlusion(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
    ) -> usize {
        let count = self.occludable_cartoon_count();
        if count == 0 {
            self.release_cartoon_occlusion_targets();
            return 0;
        }
        let pass = self.screen.cartoon_occlusion.get_or_insert_with(|| {
            CartoonOcclusionPass::new(
                &self.ctx,
                &self.scene.scene_layout,
                &self.geometry.cartoon_pipeline,
            )
        });
        let targets = &self.targets;
        if !pass.prepare_depth(
            &self.ctx.device,
            &targets.depth,
            targets.width,
            targets.height,
        ) {
            return 0;
        }
        for key in &self.scene.draw_order[..count] {
            let entry = self.scene.reps.get_mut(key).expect("cartoon in draw order");
            let Some(rep) = entry.rep.as_any_mut().downcast_mut::<CartoonRep>() else {
                return 0;
            };
            if !rep.prepare_clusters(pass, encoder, &self.ctx.device) {
                return 0;
            }
        }
        count
    }

    pub(super) fn record_occluded_cartoons(
        &self,
        frame: &RenderFrame<'_>,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        keys: &[(u32, RepKind)],
        timestamp_writes: Option<wgpu::RenderPassTimestampWrites<'_>>,
    ) {
        let occlusion = self
            .screen
            .cartoon_occlusion
            .as_ref()
            .expect("prepared depth pyramid");
        let store = &self.scene.scene_store;
        let cartoons = keys.iter().rev().map(|key| {
            let rep = self.scene.reps[key]
                .rep
                .as_any()
                .downcast_ref::<CartoonRep>()
                .and_then(CartoonRep::clusters)
                .expect("prepared cartoon clusters");
            (ObjectId(key.0), rep)
        });
        occlusion.record_depth_pyramid(encoder);
        for (_, rep) in cartoons.clone() {
            occlusion.record_cull(encoder, frame.uniform_bind_group, rep);
        }
        let load = wgpu::LoadOp::Load;
        let mut draw = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("patinae.cartoon.after_surface"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &frame.targets.depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes,
            ..Default::default()
        });
        draw.set_pipeline(occlusion.draw_pipeline());
        draw.set_bind_group(0, frame.uniform_bind_group, &[]);
        draw.set_bind_group(1, &self.ctx.lighting.bind_group, &[]);
        let objects = store.bind_group().expect("prepared scene");
        for (id, rep) in cartoons {
            for &offset in store.draw_offsets(id).iter().rev() {
                draw.set_bind_group(2, objects, &[offset]);
                rep.draw(&mut draw);
            }
        }
    }
}
