//! Run native PML from a file or standard input.
mod input;
mod renderer;
mod scripts;
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fmt::Display;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use patinae_framework::kernel::AppKernel;
use patinae_framework::message::AppMessage;
use patinae_framework::model::OutputKind;
use patinae_plugin_host::{PluginHost, PluginLoadSession};

// Use the native host timer cadence while waiting for plugin or worker replies.
const POLL_INTERVAL: Duration = Duration::from_millis(16);
// Match the initial native scripting viewport before any explicit resize.
const INITIAL_VIEWPORT: (u32, u32) = (1024, 768);

enum Launch {
    Batch(PathBuf),
    Stdin(Option<PathBuf>),
}

impl Launch {
    fn parse(args: impl Iterator<Item = OsString>) -> Option<Self> {
        let mut args = args.peekable();
        let stdin = args.next_if(|arg| arg == "--stdin").is_some();
        let path = args.next().map(PathBuf::from);
        if args.next().is_some()
            || path
                .as_ref()
                .is_some_and(|p| p.extension() != Some(OsStr::new("pml")))
        {
            return None;
        }
        if stdin {
            Some(Self::Stdin(path))
        } else {
            path.map(Self::Batch)
        }
    }
}

/// Runs a PML file or reads commands from stdin after an optional startup file.
pub fn run_headless_cli(args: impl Iterator<Item = OsString>, invocation: &str) -> ExitCode {
    crate::init_logging("warn");
    let Some(launch) = Launch::parse(args) else {
        let _ = writeln!(
            io::stderr(),
            "Usage: {invocation} FILE.pml\n       {invocation} --stdin [FILE.pml]"
        );
        return ExitCode::from(2);
    };
    match run(launch) {
        Ok(status) => status,
        Err(error) => {
            let _ = writeln!(io::stderr(), "{error}");
            ExitCode::FAILURE
        }
    }
}

struct OutputPipe<W> {
    writer: Option<W>,
    allow_disconnect: bool,
}

impl<W: Write> OutputPipe<W> {
    fn new(writer: W, allow_disconnect: bool) -> Self {
        Self {
            writer: Some(writer),
            allow_disconnect,
        }
    }

    fn line(&mut self, text: impl Display) -> io::Result<()> {
        if let Some(writer) = &mut self.writer {
            match writeln!(writer, "{text}") {
                Err(error)
                    if self.allow_disconnect && error.kind() == io::ErrorKind::BrokenPipe =>
                {
                    self.writer = None
                }
                result => return result,
            }
        }
        Ok(())
    }
}

fn load_plugins(
    kernel: &mut AppKernel,
    terminate: &AtomicBool,
    wait_on_error: bool,
) -> Result<Option<PluginHost>, Box<dyn Error>> {
    let mut plugins = PluginHost::new();
    let mut loading = PluginLoadSession::discover(crate::native_plugin_discovery(kernel))?;
    while !loading.finished() {
        if terminate.load(Ordering::Relaxed) {
            loading.cancel_and_wait();
            return Ok(None);
        }
        let update = loading.tick(&mut plugins, &mut kernel.executor);
        if let Some(error) = update.error {
            if wait_on_error {
                loading.cancel_and_wait();
            }
            return Err(error.into());
        }
        if !loading.finished() {
            std::thread::sleep(POLL_INTERVAL);
        }
    }
    Ok(Some(plugins))
}

fn run(launch: Launch) -> Result<ExitCode, Box<dyn Error>> {
    let stdin = matches!(launch, Launch::Stdin(_));
    let terminate = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    if stdin {
        signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&terminate))?;
    }
    let mut kernel = crate::native_kernel();
    kernel.session.camera.set_immediate_transitions(true);
    kernel.resize(INITIAL_VIEWPORT.0, INITIAL_VIEWPORT.1);
    let mut renderer = renderer::RasterTarget::new(INITIAL_VIEWPORT);
    let Some(mut plugins) = load_plugins(&mut kernel, &terminate, stdin)? else {
        return Ok(ExitCode::SUCCESS);
    };
    let mut command_names = kernel
        .executor
        .registry()
        .names()
        .map(str::to_owned)
        .collect();
    let setting_names = patinae_settings::setting_names();
    let stream = kernel.output.stream_messages();
    let mut stdout = OutputPipe::new(io::stdout(), stdin);
    let mut stderr = OutputPipe::new(io::stderr(), stdin);
    let mut scripts = scripts::Scripts::start(launch, &mut kernel, &mut renderer, &mut stderr)?;

    while !terminate.load(Ordering::Relaxed) {
        plugins.poll_session(
            &mut kernel,
            Some(&mut renderer),
            INITIAL_VIEWPORT,
            &mut command_names,
            &setting_names,
        );
        let mut quit = false;
        for message in kernel.process_messages(Some(&mut renderer), INITIAL_VIEWPORT) {
            match message {
                AppMessage::Quit => quit = true,
                AppMessage::ShowWindow
                | AppMessage::HideWindow
                | AppMessage::RecordRecentFile { .. } => continue,
                _ => {}
            }
            plugins.broadcast(&message, &mut kernel.bus);
        }
        let progressed = !quit && kernel.process_async_tasks(Some(&mut renderer), INITIAL_VIEWPORT);
        for message in stream.try_iter() {
            match message.kind {
                OutputKind::Normal | OutputKind::Info => stdout.line(message.text)?,
                OutputKind::Warning | OutputKind::Error => stderr.line(message.text)?,
                OutputKind::Command | OutputKind::Timing => {}
            }
        }
        let wait = if progressed {
            Duration::ZERO
        } else {
            POLL_INTERVAL
        };
        if let Some(status) = scripts.advance(&mut kernel, quit, wait, &mut stderr)? {
            return Ok(status);
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[test]
#[ignore = "reads the native CLI captures produced by make test-gpu"]
fn headless_raster_images_follow_viewport_camera_and_color() {
    use patinae_color::{VIEWPORT_BG_DARK, VIEWPORT_BG_LIGHT};
    use std::path::Path;

    let dir = std::env::var_os("PATINAE_TEST_CAPTURE_DIR").unwrap();
    let read = |name: &str| {
        image::open(Path::new(&dir).join(name))
            .unwrap_or_else(|error| panic!("cannot read capture {name}: {error}"))
            .into_rgba8()
    };
    let first = read("red.png");
    assert_eq!(first.dimensions(), (320, 180));
    assert!(
        read("plugin.png") == first,
        "plugin capture differs from PML"
    );
    let opaque = read("opaque.png");
    assert_eq!(opaque.dimensions(), first.dimensions());
    assert!(opaque.pixels().all(|pixel| pixel[3] == 255));
    let corner = |frame: &image::RgbaImage| {
        let [red, green, blue, _] = frame.get_pixel(0, 0).0;
        [red, green, blue]
    };
    assert_eq!(corner(&opaque), VIEWPORT_BG_DARK.to_rgb8());
    assert_eq!(corner(&read("light.png")), VIEWPORT_BG_LIGHT.to_rgb8());
    assert_eq!(corner(&read("explicit-bg.png")), [0, 255, 0]);
    assert_eq!(read("half.png").dimensions(), (160, 90));
    assert_eq!(read("square.png").dimensions(), (200, 200));
    assert!(
        read("restored.png") == first,
        "explicit capture changed the viewport"
    );

    let rotated = read("rotated.png");
    let blue = read("blue.png");
    assert!(
        read("recalled-scene.png") == first,
        "scene did not restore the camera"
    );
    assert!(
        read("recalled-view.png") == first,
        "view did not restore the camera"
    );
    assert!(
        read("palette-red.png") == rotated,
        "named red differs from direct red"
    );
    assert!(
        read("palette-blue.png") == blue,
        "redefined color was not rendered"
    );
    assert_eq!(rotated.dimensions(), first.dimensions());
    assert_eq!(blue.dimensions(), first.dimensions());
    for (frame, channel) in [(&first, 0), (&rotated, 0), (&blue, 2)] {
        assert!(
            frame.pixels().any(|pixel| pixel[3] == 0),
            "missing transparent background"
        );
        let colored = frame
            .pixels()
            .filter(|pixel| {
                pixel[3] > 200 && pixel[channel] > pixel[2 - channel].saturating_add(32)
            })
            .count();
        assert!(
            colored > 100,
            "expected visible molecular geometry in channel {channel}, found {colored} pixels"
        );
    }
    let moved = first
        .pixels()
        .zip(rotated.pixels())
        .filter(|(a, b)| (a[3] > 128) != (b[3] > 128))
        .count();
    assert!(moved > 100, "turn did not change the molecule silhouette");
}

#[test]
#[ignore = "reads the native CLI captures produced by scripts/test.sh gpu-headless"]
fn headless_ray_exports_match_stored_images() {
    let dir = std::path::PathBuf::from(std::env::var_os("PATINAE_TEST_CAPTURE_DIR").unwrap());
    let read = |name: &str| image::open(dir.join(name)).unwrap().into_rgba8();
    let red = read("ray-red.png");
    assert!(
        red == read("ray-stored.png"),
        "direct and stored ray images differ"
    );
    let blue = read("ray-blue.png");
    let rotated = read("ray-rotated.png");
    for frame in [&red, &blue, &rotated] {
        assert_eq!(frame.dimensions(), (320, 180));
        assert!(
            frame.pixels().any(|p| p[3] == 0),
            "missing transparent background"
        );
    }

    let is_blue = |p: &image::Rgba<u8>| p[3] > 200 && p[2] > p[0].saturating_add(32);
    let mut recolored = 0;
    let mut appeared = 0;
    let mut disappeared = 0;
    for ((r, b), turned) in red.pixels().zip(blue.pixels()).zip(rotated.pixels()) {
        assert_eq!(r[3] > 128, b[3] > 128, "recoloring changed the silhouette");
        if r[3] > 200 && r[0] > r[2].saturating_add(32) && is_blue(b) {
            recolored += 1;
        }
        match (b[3] > 128, turned[3] > 128) {
            (false, true) if is_blue(turned) => appeared += 1,
            (true, false) => disappeared += 1,
            _ => {}
        }
    }
    assert!(recolored > 100, "expected red spheres to turn blue");
    assert!(
        appeared > 100 && disappeared > 100,
        "rotation did not move the silhouette"
    );
    assert!(
        red == read("ray-restored.png"),
        "scene recall did not restore the ray image"
    );
}
