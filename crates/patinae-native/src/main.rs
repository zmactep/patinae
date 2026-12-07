fn main() -> std::process::ExitCode {
    patinae_native::run_headless_cli(std::env::args_os().skip(1), "patinae-headless")
}
