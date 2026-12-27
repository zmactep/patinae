#[cfg(target_os = "macos")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> std::process::ExitCode {
    #[cfg(target_os = "macos")]
    patinae_native::register_mimalloc!();
    patinae_native::run_headless_cli(std::env::args_os().skip(1), "patinae-headless")
}
