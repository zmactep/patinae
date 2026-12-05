use super::renderer::NativeRenderer;
use patinae_framework::{component::SharedContext, kernel::AppKernel};
use patinae_plugin_host::PluginHost;
use patinae_scene::CaptureRenderer;

pub(crate) struct PluginPump<'a> {
    pub kernel: &'a mut AppKernel,
    pub plugins: &'a mut PluginHost,
    pub renderer: Option<&'a mut NativeRenderer>,
    pub command_names_cache: &'a mut Vec<String>,
    pub setting_names_cache: &'a [&'static str],
}

pub(crate) fn scene_generation(kernel: &AppKernel) -> u64 {
    kernel
        .session
        .registry
        .generation()
        .wrapping_add(kernel.session.selections.generation().rotate_left(1))
        .wrapping_add(kernel.session.movie.generation().rotate_left(2))
        .wrapping_add(kernel.session.recent_atoms.generation().rotate_left(3))
}

impl PluginPump<'_> {
    pub(crate) fn poll(&mut self, viewport_size: (u32, u32)) {
        // Drain ready acknowledgements without waiting for another host tick.
        // No wait or speculative polling: stop as soon as transport is empty.
        self.plugins.prepare_task_dispatch(self.kernel);
        for pass in 0..self.kernel.tasks.config().batch_size {
            self.poll_plugins_once(viewport_size, pass == 0);
            self.plugins.prepare_task_dispatch(self.kernel);
            if !self.plugins.has_ready_task_delivery() {
                break;
            }
        }
    }

    fn poll_plugins_once(&mut self, viewport_size: (u32, u32), first_pass: bool) {
        if self.plugins.plugin_count() == 0 {
            return;
        }

        let scene_generation = scene_generation(self.kernel);
        {
            let gpu_device = self.renderer.as_ref().map(|r| r.gpu_device().as_ref());
            let gpu_queue = self.renderer.as_ref().map(|r| r.gpu_queue().as_ref());
            let kernel = &mut *self.kernel;
            let shared = SharedContext {
                registry: &kernel.session.registry,
                camera: &kernel.session.camera,
                selections: &kernel.session.selections,
                recent_atoms: &kernel.session.recent_atoms,
                named_palette: &kernel.session.named_palette,
                movie: &kernel.session.movie,
                settings: &kernel.session.settings,
                clear_color: kernel.session.clear_color,
                gpu_device,
                gpu_queue,
                scene_generation,
                viewport_image: kernel.session.viewport_image.as_ref(),
                command_names: self.command_names_cache,
                command_registry: kernel.executor.registry(),
                setting_names: self.setting_names_cache,
                dynamic_settings: Some(kernel.executor.dynamic_settings()),
                tasks: Some(&kernel.tasks),
            };
            if first_pass {
                self.plugins.poll_all(&shared, &mut kernel.bus);
            } else {
                self.plugins.poll_task_deliveries(&shared, &mut kernel.bus);
            }
        }

        let rc = self
            .renderer
            .as_deref_mut()
            .map(|r| r as &mut dyn CaptureRenderer);
        self.plugins
            .apply_task_controls(self.kernel, rc, viewport_size);

        let mut results = Vec::new();
        for request in self.plugins.take_pending_executions() {
            let rc: Option<&mut dyn CaptureRenderer> = self
                .renderer
                .as_deref_mut()
                .map(|r| r as &mut dyn CaptureRenderer);
            let result = self.kernel.execute_command_captured(
                &request.command,
                request.silent,
                rc,
                viewport_size,
            );
            results.push(patinae_plugin_host::CommandResult::from_execution(
                request.id, result,
            ));
        }
        self.plugins.store_command_results(results);

        for mutation in self.plugins.take_pending_mutations() {
            let rc: Option<&mut dyn CaptureRenderer> = self
                .renderer
                .as_deref_mut()
                .map(|r| r as &mut dyn CaptureRenderer);
            self.kernel.mutate_viewer(rc, viewport_size, mutation);
        }

        if self
            .plugins
            .apply_dynamic_command_changes(&mut self.kernel.executor)
        {
            *self.command_names_cache = self
                .kernel
                .executor
                .registry()
                .names()
                .map(str::to_owned)
                .collect();
            self.plugins.invalidate_panel_ui();
        }
        self.plugins.apply_hotkey_changes();
    }
}
