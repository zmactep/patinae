//! Plugins for the native application.

use super::*;

impl App {
    pub(super) fn poll_plugins(&mut self, viewport_size: (u32, u32)) {
        let renderer = self
            .rendering
            .renderer
            .as_mut()
            .map(|r| r as &mut dyn CaptureRenderer);
        self.plugin_runtime.plugins.poll_session(
            &mut self.kernel,
            renderer,
            viewport_size,
            &mut self.plugin_runtime.command_names_cache,
            &self.plugin_runtime.setting_names_cache,
        );
    }

    pub(super) fn dispatch_plugin_layout_message(
        &mut self,
        msg: &patinae_framework::message::AppMessage,
    ) -> bool {
        use patinae_framework::message::AppMessage;

        match msg {
            AppMessage::ShowPanel(id) if self.plugin_runtime.plugins.has_panel(id) => {
                self.plugin_runtime.plugins.show_panel(id);
                true
            }
            AppMessage::HidePanel(id) if self.plugin_runtime.plugins.has_panel(id) => {
                self.plugin_runtime.plugins.hide_panel(id);
                true
            }
            AppMessage::TogglePanel(id) if self.plugin_runtime.plugins.has_panel(id) => {
                self.plugin_runtime.plugins.toggle_panel(id);
                true
            }
            AppMessage::ActivateTab(id) if self.plugin_runtime.plugins.has_panel(id) => {
                self.plugin_runtime.plugins.activate_panel(id);
                true
            }
            _ => false,
        }
    }

    pub(super) fn sync_plugin_list(&mut self, app: &AppWindow) {
        if !app.global::<crate::PluginListState>().get_visible() {
            return;
        }
        self.plugin_runtime.plugin_list.sync(
            app,
            &self.plugin_runtime.plugins,
            self.plugin_runtime.plugin_startup.status(),
        );
    }

    pub(super) fn sync_plugins(&mut self, app: &AppWindow) {
        if self.plugin_runtime.plugins.plugin_count() == 0 {
            if self.plugin_runtime.last_plugin_sync_key != Some(0) {
                self.plugin_runtime.plugin_bridge.sync(Vec::new(), app);
                self.plugin_runtime.last_plugin_sync_key = Some(0);
            }
            return;
        }

        let sync_key = self.plugin_sync_key();
        if self.plugin_runtime.last_plugin_sync_key == Some(sync_key) {
            return;
        }

        let shared = SharedContext::from_session(
            &self.kernel.session,
            &self.kernel.executor,
            &self.kernel.tasks,
            self.rendering
                .renderer
                .as_ref()
                .map(|r| r as &dyn CaptureRenderer),
            &self.plugin_runtime.command_names_cache,
            &self.plugin_runtime.setting_names_cache,
        );
        let frames = self.plugin_runtime.plugins.panel_frames(&shared, sync_key);
        self.plugin_runtime.plugin_bridge.sync(frames, app);
        self.plugin_runtime.last_plugin_sync_key = Some(sync_key);
    }

    pub(super) fn refresh_command_names_cache(&mut self) {
        self.plugin_runtime.command_names_cache = self
            .kernel
            .executor
            .registry()
            .names()
            .map(|s| s.to_string())
            .collect();
    }

    pub(super) fn plugin_sync_key(&self) -> u64 {
        let mut key = self.plugin_runtime.plugins.panel_ui_generation();
        key = mix_generation(key, self.plugin_scene_generation());
        key = mix_generation(key, self.kernel.command_generation());
        key = mix_generation(
            key,
            viewport_image_signature(self.kernel.session.viewport_image.as_ref()),
        );
        key
    }

    pub(super) fn plugin_scene_generation(&self) -> u64 {
        SharedContext::session_scene_generation(&self.kernel.session)
    }
}

pub(super) fn mix_generation(acc: u64, value: u64) -> u64 {
    acc.rotate_left(13)
        .wrapping_mul(0x9E37_79B1_85EB_CA87)
        .wrapping_add(value)
}

/// Owns plugin runtime state.
pub(super) struct Plugins {
    pub(super) plugins: PluginHost,
    pub(super) plugin_bridge: PluginBridge,
    pub(super) plugin_startup: PluginStartup,
    pub(super) plugin_list: crate::bridges::plugin_list::PluginList,
    pub(super) command_names_cache: Vec<String>,
    pub(super) setting_names_cache: Vec<&'static str>,
    pub(super) last_plugin_sync_key: Option<u64>,
}

#[cfg(test)]
use patinae_mol::{Atom, Element};

#[test]
fn plugin_scene_generation_tracks_recent_atom_mutations() {
    let mut app = app_with_atoms([Atom::new("CA", Element::Carbon)]);
    let before = app.plugin_scene_generation();
    let hit = atom_hit(0);
    let path = canonical_atom_path_for_hit(
        &hit,
        app.kernel
            .session
            .registry
            .get_molecule("mol")
            .unwrap()
            .molecule(),
    )
    .unwrap();
    let limit = app.kernel.session.settings.behavior.recent_pick_limit();

    app.kernel.session.recent_atoms.insert(path, limit);

    assert_ne!(app.plugin_scene_generation(), before);
}
