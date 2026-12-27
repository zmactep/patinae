//! Session setup, GPU rendering and batch execution for native Patinae hosts.

mod fetch;
pub mod gpu_startup;
mod headless;
pub mod memory;
pub mod raster;

pub use fetch::{PdbMetadataMessage, PdbMetadataTask};
pub use headless::run_headless_cli;

/// Creates a native session with asynchronous file and network command support.
pub fn native_kernel() -> patinae_framework::kernel::AppKernel {
    let mut kernel = patinae_framework::kernel::AppKernel::new();
    kernel.set_async_command_handler(Some(Box::new(fetch::task_from_request)));
    kernel
}

/// Apply the session theme and use the same configuration for plugin discovery.
pub fn native_plugin_discovery(
    kernel: &mut patinae_framework::kernel::AppKernel,
) -> patinae_plugin_host::PluginDiscovery {
    let discovery = patinae_plugin_host::PluginDiscovery::from_process_env();
    let config = discovery.load_config();
    kernel.session.settings.ui.theme = config
        .as_ref()
        .map(|config| config.theme)
        .unwrap_or_default();
    // Native hosts without a system appearance notification start with dark.
    kernel.session.sync_theme(true);
    discovery.with_config(config)
}

/// Installs the native log filters, honoring the process environment.
pub fn init_logging(filter: &str) {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(filter))
        .filter_module("wgpu_core", log::LevelFilter::Warn)
        .filter_module("wgpu_hal", log::LevelFilter::Warn)
        .filter_module("naga", log::LevelFilter::Warn)
        .init();
}
