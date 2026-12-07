//! Run a script to completion on the native session.
mod renderer;
use std::error::Error;
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use patinae_cmd::tasks::TaskOutcomeStatus;
use patinae_framework::message::AppMessage;
use patinae_framework::model::OutputKind;
use patinae_plugin_host::{PluginHost, PluginLoadSession};

// Use the native host timer cadence while waiting for plugin or worker replies.
const POLL_INTERVAL: Duration = Duration::from_millis(16);
// Match the initial native scripting viewport before any explicit resize.
const INITIAL_VIEWPORT: (u32, u32) = (1024, 768);

pub(crate) fn run(path: &Path) -> Result<(), Box<dyn Error>> {
    // Use the same command quoting as a nested PML include.
    let command = format!("run {}", serde_json::to_string(path)?);
    let mut kernel = crate::native_kernel();
    kernel.session.camera.set_immediate_transitions(true);
    kernel.resize(INITIAL_VIEWPORT.0, INITIAL_VIEWPORT.1);
    let mut renderer = renderer::RasterTarget::new(INITIAL_VIEWPORT);
    let mut plugins = PluginHost::new();
    let mut loading = PluginLoadSession::discover(crate::native_plugin_discovery(&mut kernel))?;
    while !loading.finished() {
        let update = loading.tick(&mut plugins, &mut kernel.executor);
        if let Some(error) = update.error {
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
    let execution =
        kernel.execute_command(&command, false, Some(&mut renderer), INITIAL_VIEWPORT)?;
    let &[root] = execution.task_ids.as_slice() else {
        return Err("run did not start a script task".into());
    };

    loop {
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
                    writeln!(io::stdout().lock(), "{}", message.text)?
                }
                OutputKind::Warning | OutputKind::Error => {
                    writeln!(io::stderr().lock(), "{}", message.text)?
                }
                OutputKind::Command | OutputKind::Timing => {}
            }
        }
        if let Some(outcome) = kernel.tasks.get(root)?.outcome {
            return match outcome.status {
                TaskOutcomeStatus::Success { .. } => Ok(()),
                TaskOutcomeStatus::Failure { error } => Err(error.into()),
                TaskOutcomeStatus::Cancelled { reason } => Err(reason.into()),
            };
        }
        if quit {
            return Ok(());
        }
        if !progressed {
            std::thread::sleep(POLL_INTERVAL);
        }
    }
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
