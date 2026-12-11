//! Picking for ViewportRenderer.

use super::*;

impl ViewportRenderer {
    /// Marks any in-flight hover pick as discarded and forgets the last
    /// completed hover query so re-entering at the same pixel re-picks.
    pub(crate) fn invalidate_hover_pick(&mut self) {
        self.last_completed_hover_key = None;
        if let Some(pending) = self.pending_hover.as_mut() {
            pending.pick.cancel();
        }
    }

    /// Async hover pick: skip while a previous hover readback is in flight.
    /// - `Some(Some(hit))` — fresh hit landed this frame.
    /// - `Some(None)` — fresh miss landed this frame.
    /// - `None` — no fresh result (one is in flight, being submitted, or unchanged).
    pub(crate) fn poll_hover_pick(
        &mut self,
        session: &Session,
        x: u32,
        y: u32,
    ) -> Option<Option<PickHit>> {
        let (width, height) = self.last_viewport_size?;
        if x >= width || y >= height {
            return None;
        }
        self.refresh_pick_frame_uniforms(session, (width, height));
        let current_key = HoverQueryKey {
            x,
            y,
            state: self.state.picking_state_key(),
        };

        if let Some(pending) = self.pending_hover.as_ref() {
            // Wait for the GPU to finish; never submit a second pick while busy.
            let outcome = self.state.try_collect_pick(&pending.pick)?;
            let completed = self.pending_hover.take().expect("pending hover checked");
            if let Some(hit) = self.render_scene.resolve_pick(outcome, session).resolved() {
                self.last_completed_hover_key = Some(completed.key);
                if completed.key != current_key {
                    self.submit_hover_pick(x, y);
                }
                return Some(hit);
            }
            // Stale, cancelled, failed, or unresolved readback was drained
            // and unmapped; immediately submit a fresh pick.
        }

        if self.last_completed_hover_key == Some(current_key) {
            return None;
        }
        self.submit_hover_pick(x, y);
        None
    }

    fn submit_hover_pick(&mut self, x: u32, y: u32) {
        if let Some(pick) = self.state.submit_pick(x, y) {
            let key = HoverQueryKey {
                x,
                y,
                state: self.state.picking_state_key(),
            };
            self.pending_hover = Some(PendingHover { pick, key });
        }
    }

    /// Synchronous click pick. Uses a separate renderer readback from hover,
    /// so it never waits for a pending hover query before resolving a click.
    pub(crate) fn pick_at_click(
        &mut self,
        session: &Session,
        x: u32,
        y: u32,
    ) -> patinae_render::PickOutcome<PickHit> {
        let Some((width, height)) = self.last_viewport_size else {
            return patinae_render::PickOutcome::Discarded;
        };
        if x >= width || y >= height {
            return patinae_render::PickOutcome::Discarded;
        }
        self.refresh_pick_frame_uniforms(session, (width, height));

        self.render_scene
            .resolve_pick(self.state.pick_outcome(x, y), session)
    }

    pub(super) fn refresh_pick_frame_uniforms(&mut self, session: &Session, viewport: (u32, u32)) {
        let frame = frame_uniforms_from_session(session, viewport, session.clear_color);
        self.state.uniforms = frame;
        self.state.ctx.upload_frame(&self.state.uniforms);
    }
}
