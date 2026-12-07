//! Run native PML from a file or standard input.
mod input;
mod renderer;
use std::error::Error;
use std::ffi::OsString;
use std::fmt::Display;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use patinae_cmd::tasks::{TaskId, TaskOutcomeStatus};
use patinae_framework::kernel::AppKernel;
use patinae_framework::message::AppMessage;
use patinae_framework::model::OutputKind;
use patinae_plugin_host::{PluginHost, PluginLoadSession};

// Use the native host timer cadence while waiting for plugin or worker replies.
const POLL_INTERVAL: Duration = Duration::from_millis(16);
// Match the initial native scripting viewport before any explicit resize.
const INITIAL_VIEWPORT: (u32, u32) = (1024, 768);

/// Runs a PML file or reads commands from stdin after an optional startup file.
pub fn run_headless_cli(args: impl Iterator<Item = OsString>, invocation: &str) -> ExitCode {
    crate::init_logging("warn");
    let mut args = args.peekable();
    let stdin = args.next_if(|arg| arg == "--stdin").is_some();
    let script = match (args.next().map(PathBuf::from), args.next()) {
        (Some(path), None) if path.extension().is_some_and(|ext| ext == "pml") => Some(path),
        (None, None) if stdin => None,
        _ => {
            let _ = writeln!(
                io::stderr(),
                "Usage: {invocation} FILE.pml\n       {invocation} --stdin [FILE.pml]"
            );
            return ExitCode::from(2);
        }
    };
    match run(script.as_deref(), stdin) {
        Ok(status) => status,
        Err(error) => {
            let _ = writeln!(io::stderr(), "{error}");
            ExitCode::FAILURE
        }
    }
}

fn start_script(
    path: &Path,
    kernel: &mut AppKernel,
    renderer: &mut renderer::RasterTarget,
) -> Result<TaskId, Box<dyn Error>> {
    // Use the same command quoting as a nested PML include.
    let command = format!("run {}", serde_json::to_string(path)?);
    let execution = kernel.execute_command(&command, false, Some(renderer), INITIAL_VIEWPORT)?;
    let &[root] = execution.task_ids.as_slice() else {
        return Err("run did not start a script task".into());
    };
    Ok(root)
}

fn task_finished(kernel: &AppKernel, root: TaskId) -> Result<bool, Box<dyn Error>> {
    match kernel
        .tasks
        .get(root)?
        .outcome
        .map(|outcome| outcome.status)
    {
        None => Ok(false),
        Some(TaskOutcomeStatus::Success { .. }) => Ok(true),
        Some(TaskOutcomeStatus::Failure { error }) => Err(error.into()),
        Some(TaskOutcomeStatus::Cancelled { reason }) => Err(reason.into()),
    }
}

fn write_line<W: Write>(stream: &mut Option<W>, text: impl Display, stdin: bool) -> io::Result<()> {
    if let Some(writer) = stream {
        match writeln!(writer, "{text}") {
            Err(error) if stdin && error.kind() == io::ErrorKind::BrokenPipe => *stream = None,
            result => return result,
        }
    }
    Ok(())
}

fn run(path: Option<&Path>, stdin: bool) -> Result<ExitCode, Box<dyn Error>> {
    let terminate = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    if stdin {
        signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&terminate))?;
    }
    let mut kernel = crate::native_kernel();
    kernel.session.camera.set_immediate_transitions(true);
    kernel.resize(INITIAL_VIEWPORT.0, INITIAL_VIEWPORT.1);
    let mut renderer = renderer::RasterTarget::new(INITIAL_VIEWPORT);
    let mut plugins = PluginHost::new();
    let mut loading = PluginLoadSession::discover(crate::native_plugin_discovery(&mut kernel))?;
    while !loading.finished() {
        if terminate.load(Ordering::Relaxed) {
            loading.cancel_and_wait();
            return Ok(ExitCode::SUCCESS);
        }
        let update = loading.tick(&mut plugins, &mut kernel.executor);
        if let Some(error) = update.error {
            if stdin {
                loading.cancel_and_wait();
            }
            return Err(error.into());
        }
        if !loading.finished() {
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    let mut command_names = kernel
        .executor
        .registry()
        .names()
        .map(str::to_owned)
        .collect();
    let setting_names = patinae_settings::setting_names();
    let stream = kernel.output.stream_messages();
    let mut stdout = Some(io::stdout());
    let mut stderr = Some(io::stderr());
    let mut input = stdin.then(input::StdinCommands::open).transpose()?;
    let mut eof_status = ExitCode::SUCCESS;
    let mut root = match path
        .map(|p| start_script(p, &mut kernel, &mut renderer))
        .transpose()
    {
        Err(error) if stdin => {
            write_line(&mut stderr, error, stdin)?;
            eof_status = ExitCode::FAILURE;
            None
        }
        result => result?,
    };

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
                OutputKind::Normal | OutputKind::Info => {
                    write_line(&mut stdout, message.text, stdin)?
                }
                OutputKind::Warning | OutputKind::Error => {
                    write_line(&mut stderr, message.text, stdin)?
                }
                OutputKind::Command | OutputKind::Timing => {}
            }
        }
        if let Some(id) = root {
            match task_finished(&kernel, id) {
                Ok(false) => {}
                result if !stdin => return result.map(|_| ExitCode::SUCCESS),
                result => {
                    if let Err(error) = result {
                        write_line(&mut stderr, error, stdin)?;
                        eof_status = ExitCode::FAILURE;
                    }
                    // Terminal task records expire while the session continues polling.
                    root = None;
                }
            }
        }
        if quit {
            return Ok(ExitCode::SUCCESS);
        }
        if let Some(input) = input.as_mut().filter(|_| root.is_none()) {
            let timeout = if progressed {
                Duration::ZERO
            } else {
                POLL_INTERVAL
            };
            match input.next(kernel.executor.registry(), timeout)? {
                input::Input::Command { line, text } => {
                    match kernel.start_pml_command("<stdin>", line, text) {
                        Ok(id) => root = Some(id),
                        Err(error) => {
                            write_line(&mut stderr, error, stdin)?;
                            eof_status = ExitCode::FAILURE;
                        }
                    }
                }
                input::Input::Eof => return Ok(eof_status),
                input::Input::Pending => {}
            }
            continue;
        }
        if !progressed {
            std::thread::sleep(POLL_INTERVAL);
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[test]
#[ignore = "reads the native CLI captures produced by make test-gpu"]
fn headless_raster_images_follow_viewport_camera_and_color() {
    use patinae_color::{VIEWPORT_BG_DARK, VIEWPORT_BG_LIGHT};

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
