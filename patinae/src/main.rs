mod allocator_startup;
#[cfg(feature = "gui")]
mod app;
#[cfg(feature = "gui")]
use app::bridges;
#[cfg(feature = "gui")]
mod clipboard;
#[cfg(all(feature = "gui", target_os = "macos"))]
mod cv_display_link;
#[cfg(feature = "gui")]
mod display_recovery;
mod fetch;
mod gpu_startup;
#[cfg(feature = "headless")]
mod headless;
#[cfg(all(feature = "gui", target_os = "macos"))]
mod macos;
mod native;
#[cfg(feature = "gui")]
mod native_file_actions;
#[cfg(feature = "gui")]
mod native_file_dialogs;
#[cfg(feature = "gui")]
use app::native_menu;
#[cfg(feature = "gui")]
mod plugin_startup;
#[cfg(feature = "gui")]
mod recent_files;
#[cfg(feature = "gui")]
mod recent_thumbnails;
#[cfg(feature = "gui")]
mod renderer_startup;
#[cfg(feature = "gui")]
mod startup_alert;

#[cfg(feature = "gui")]
slint::include_modules!();

fn main() -> Result<(), Box<dyn std::error::Error>> {
    allocator_startup::initialize();
    #[cfg(feature = "gui")]
    let started = std::time::Instant::now();
    let mut args = std::env::args_os().skip(1);
    let headless = args.next().as_deref() == Some(std::ffi::OsStr::new("--headless"));
    let filter = if headless && args.len() == 1 {
        "info,patinae_cmd::command=off"
    } else {
        "info"
    };
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(filter))
        .filter_module("wgpu_core", log::LevelFilter::Warn)
        .filter_module("wgpu_hal", log::LevelFilter::Warn)
        .filter_module("naga", log::LevelFilter::Warn)
        .init();

    if headless {
        #[cfg(feature = "headless")]
        {
            let path = args.next();
            if args.next().is_some() {
                return Err("usage: patinae --headless [SCRIPT]".into());
            }
            return headless::run(path.as_deref().map(std::path::Path::new));
        }
        #[cfg(not(feature = "headless"))]
        return Err("this build does not include headless support".into());
    }
    #[cfg(feature = "gui")]
    {
        app::run(started)
    }
    #[cfg(not(feature = "gui"))]
    {
        Err("usage: patinae --headless [SCRIPT]".into())
    }
}
