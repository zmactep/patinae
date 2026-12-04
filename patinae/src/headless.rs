//! Run a native command script to completion without a display surface.
use std::path::Path;
use std::time::Duration;

use patinae_cmd::tasks::TaskOutcomeStatus;
use patinae_framework::{kernel::AppKernel, message::AppMessage};
use patinae_plugin_host::{PluginDiscovery, PluginHost, PluginLoadSession};

use crate::native::{gpu, plugins::PluginPump, renderer::NativeRenderer};

use crate::native::DEFAULT_VIEWPORT as VIEWPORT;

pub(crate) fn run(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let script = path.to_str().ok_or("script path must be UTF-8")?;
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle().with_env();
    descriptor.backends = gpu::patinae_wgpu_backends(wgpu::Backends::from_env(), cfg!(windows));
    let instance = wgpu::Instance::new(descriptor);
    let adapter = gpu::choose_adapter(&instance, wgpu::PowerPreference::HighPerformance)?;

    let (device, queue) = gpu::request_device(&adapter, Default::default())?;
    let (mut renderer, info) = NativeRenderer::prepare(device, queue).finish();

    if let Some(info) = info {
        log::info!("Headless adapter: {} ({})", info.device_name, info.backend);
    }
    let mut kernel = AppKernel::new();
    kernel.resize(VIEWPORT.0, VIEWPORT.1);
    kernel.set_async_command_handler(Some(Box::new(crate::fetch::task_from_request)));
    let discovery = PluginDiscovery::from_process_env();
    let config = discovery.load_config();
    if let Ok(config) = &config {
        kernel.session.settings.ui.theme = config.theme;
    }
    let mut plugins = PluginHost::new();
    let mut loading = PluginLoadSession::discover(discovery.with_config(config))?;
    while !loading.finished() {
        let update = loading.tick(&mut plugins, &mut kernel.executor);
        if let Some(error) = update.error {
            log::warn!("{error}");
        }
        if !update.changed && !loading.finished() {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    let mut command_names = kernel
        .executor
        .registry()
        .names()
        .map(str::to_owned)
        .collect();
    let setting_names = patinae_settings::setting_names();
    plugins.prepare_task_dispatch(&mut kernel);
    let command = format!("run {}", serde_json::to_string(script)?);
    let receipt = kernel.execute_command(&command, false, Some(&mut renderer), VIEWPORT)?;
    let [root] = receipt.task_ids.as_slice() else {
        return Err("script did not start a root task".into());
    };
    loop {
        PluginPump {
            kernel: &mut kernel,
            plugins: &mut plugins,
            renderer: Some(&mut renderer),
            command_names_cache: &mut command_names,
            setting_names_cache: &setting_names,
        }
        .poll(VIEWPORT);
        for message in kernel.process_messages(Some(&mut renderer), VIEWPORT) {
            if matches!(message, AppMessage::Quit) {
                return Err("quit interrupted the batch before completion".into());
            }
            plugins.broadcast(&message, &mut kernel.bus);
        }
        let progressed = kernel.process_async_tasks(Some(&mut renderer), VIEWPORT);
        let task = kernel.tasks.get(*root).map_err(|e| e.to_string())?;
        if let Some(outcome) = task.outcome {
            return match outcome.status {
                TaskOutcomeStatus::Success { .. } => Ok(()),
                TaskOutcomeStatus::Failure { error } => {
                    Err(format!("{}: {}", error.code, error.message).into())
                }
                TaskOutcomeStatus::Cancelled { reason } => Err(reason.into()),
            };
        }
        if !progressed {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
