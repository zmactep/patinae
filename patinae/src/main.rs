mod allocator_startup;
mod app;
use app::bridges;
mod clipboard;
mod components;
#[cfg(target_os = "macos")]
mod cv_display_link;
mod display_recovery;
mod fetch;
mod gpu_startup;
mod headless;
#[cfg(target_os = "macos")]
mod macos;
mod native_file_actions;
mod native_file_dialogs;
use app::native_menu;
mod plugin_startup;
mod raster;
mod recent_files;
mod recent_thumbnails;
mod renderer_startup;
mod startup_alert;

slint::include_modules!();

fn native_kernel() -> patinae_framework::kernel::AppKernel {
    let mut kernel = patinae_framework::kernel::AppKernel::new();
    kernel.set_async_command_handler(Some(Box::new(fetch::task_from_request)));
    kernel
}

/// Apply the session theme and use the same configuration for plugin discovery.
fn native_plugin_discovery(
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    allocator_startup::initialize();
    let started = std::time::Instant::now();
    let mut args = std::env::args_os().skip(1);
    let batch = args.next().is_some_and(|arg| arg == "--headless");
    let filter = if batch { "warn" } else { "info" };
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(filter))
        .filter_module("wgpu_core", log::LevelFilter::Warn)
        .filter_module("wgpu_hal", log::LevelFilter::Warn)
        .filter_module("naga", log::LevelFilter::Warn)
        .init();

    if batch {
        let script = match (args.next().map(std::path::PathBuf::from), args.next()) {
            (Some(path), None) if path.extension().is_some_and(|ext| ext == "pml") => path,
            _ => {
                eprintln!("Usage: patinae --headless FILE.pml");
                std::process::exit(2);
            }
        };
        if let Err(error) = headless::run(&script) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return Ok(());
    }

    log::info!("Starting Patinae");
    app::run(started)
}
