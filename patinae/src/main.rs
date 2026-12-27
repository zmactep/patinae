mod allocator_startup;
mod app;
use app::bridges;
mod clipboard;
mod components;
#[cfg(target_os = "macos")]
mod cv_display_link;
mod display_recovery;
#[cfg(target_os = "macos")]
mod macos;
mod native_file_actions;
mod native_file_dialogs;
use app::native_menu;
mod plugin_startup;
mod recent_files;
mod recent_thumbnails;
mod renderer_startup;
mod startup_alert;

slint::include_modules!();

#[cfg(target_os = "macos")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> Result<std::process::ExitCode, Box<dyn std::error::Error>> {
    allocator_startup::initialize();
    #[cfg(target_os = "macos")]
    patinae_native::register_mimalloc!();
    let started = std::time::Instant::now();
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|arg| arg == "--headless") {
        return Ok(patinae_native::run_headless_cli(args, "patinae --headless"));
    }

    patinae_native::init_logging("info");
    log::info!("Starting Patinae");
    app::run(started)?;
    Ok(std::process::ExitCode::SUCCESS)
}
