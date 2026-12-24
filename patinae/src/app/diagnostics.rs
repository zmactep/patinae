//! Diagnostics for the native application.

use super::*;

impl App {
    /// Apply visibility changes immediately and throttle subsequent metric updates.
    pub(super) fn update_performance_hud(
        &mut self,
        vp: &ViewportState,
        gpu_stats: Option<&patinae_render::FrameStats>,
    ) {
        const REFRESH_EVERY: u32 = 10;
        if !self.kernel.session.settings.ui.performance_hud {
            if vp.get_perf_visible() {
                vp.set_perf_visible(false);
                vp.set_perf_gpu_text(Default::default());
            }
            return;
        }
        if vp.get_perf_visible() {
            self.diagnostics.perf_update_counter += 1;
            if self.diagnostics.perf_update_counter < REFRESH_EVERY {
                return;
            }
        }
        let history = self.diagnostics.perf_history.borrow();
        if history.is_empty() {
            return;
        }
        self.diagnostics.perf_update_counter = 0;
        let avg_ms = history.avg_ms();
        let low_1 = history.low_1pct_ms();
        let low_01 = history.low_0_1pct_ms();
        vp.set_perf_visible(true);
        // Labels ("avg" / "1% low" / "0.1% low") live in the HUD; feed values only.
        vp.set_perf_avg_text(format!("{:.2} ms", avg_ms).into());
        vp.set_perf_low_1pct_text(format!("{:.2} ms", low_1).into());
        vp.set_perf_low_0_1pct_text(format!("{:.2} ms", low_01).into());
        if let Some(renderer) = self.rendering.renderer.as_ref() {
            let profile = renderer.memory_profile();
            let memory = renderer.memory_snapshot();
            vp.set_perf_memory_profile_label(memory_profile_hud_label(profile).into());
            vp.set_perf_memory_total_text(
                memory_total_hud_text(memory.total_capacity_bytes(), profile.budget_bytes()).into(),
            );
            vp.set_perf_memory_live_text(format_hud_mib(memory.total_live_bytes()).into());
            vp.set_perf_memory_fill(memory_budget_fill(
                memory.total_capacity_bytes(),
                profile.budget_bytes(),
            ));
        }
        if let Some(s) = gpu_stats {
            // Sentinel `-1.0` means the pass didn't run this frame.
            let fmt = |label: &str, ms: f32| -> String {
                if ms < 0.0 {
                    String::new()
                } else {
                    format!("{label} {ms:.2}")
                }
            };
            let mut parts: Vec<String> = Vec::with_capacity(6);
            for (label, ms) in [
                ("cull", s.gpu_cull_ms),
                ("shadow", s.gpu_shadow_ms),
                ("atlas_ao", s.gpu_atlas_ao_ms),
                ("opaque", s.gpu_opaque_ms),
                ("mark", s.gpu_marking_ms),
                ("translucent", s.gpu_translucent_ms),
            ] {
                let s = fmt(label, ms);
                if !s.is_empty() {
                    parts.push(s);
                }
            }
            vp.set_perf_gpu_text(parts.join(" · ").into());
        }
    }
}

#[test]
fn performance_hud_follows_commands_on_the_next_frame() {
    i_slint_backend_testing::init_no_event_loop();
    let window = AppWindow::new().unwrap();
    let vp = window.global::<ViewportState>();
    let mut app = App::new();
    app.diagnostics.perf_history.borrow_mut().push(8.0);

    for (command, visible) in [
        ("get performance_hud", false),
        ("set performance_hud, 1", true),
        ("get performance_hud", true),
        ("set performance_hud, 0", false),
        ("set performance_hud, 1", true),
        ("unset performance_hud", false),
    ] {
        let output = app
            .kernel
            .execute_command(command, false, None, (800, 600))
            .unwrap();
        app.update_performance_hud(&vp, None);
        assert_eq!(vp.get_perf_visible(), visible, "{command}");
        if visible {
            assert_eq!(vp.get_perf_avg_text(), "8.00 ms");
        }
        if command == "get performance_hud" {
            let value = if visible { "on" } else { "off" };
            let expected = format!("performance_hud (bool) = {value}");
            assert!(output.messages.iter().any(|m| m.text.trim() == expected));
        }
    }
}

pub(super) fn format_mib(bytes: u64) -> String {
    format!("{:.2} MiB", bytes_to_mib(bytes))
}

pub(super) fn format_hud_mib(bytes: u64) -> String {
    let mib = bytes_to_mib(bytes);
    if mib >= 100.0 {
        format!("{mib:.0} MiB")
    } else {
        format!("{mib:.1} MiB")
    }
}

pub(super) fn memory_profile_hud_label(profile: RenderMemoryProfile) -> &'static str {
    match profile {
        RenderMemoryProfile::Performance => "PERF",
        RenderMemoryProfile::Balanced => "BAL",
        RenderMemoryProfile::Lite => "LITE",
        RenderMemoryProfile::Manual { .. } => "MAN",
    }
}

pub(super) fn memory_total_hud_text(total_bytes: u64, budget_bytes: Option<u64>) -> String {
    let total = format_hud_mib(total_bytes);
    match budget_bytes {
        Some(budget_bytes) => format!("{total} / {}", format_hud_mib(budget_bytes)),
        None => total,
    }
}

/// Fraction of the memory budget currently allocated, clamped to `0..=1`.
/// Returns `-1.0` when the profile has no budget (unbounded) so the HUD can
/// hide the usage bar.
pub(super) fn memory_budget_fill(total_bytes: u64, budget_bytes: Option<u64>) -> f32 {
    match budget_bytes {
        Some(budget) if budget > 0 => (total_bytes as f32 / budget as f32).clamp(0.0, 1.0),
        _ => -1.0,
    }
}

/// Owns diagnostics state.
pub(super) struct Diagnostics {
    pub(super) last_frame_instant: Cell<Option<Instant>>,
    pub(super) perf_history: RefCell<FrameStatsHistory>,
    pub(super) perf_update_counter: u32,
}
