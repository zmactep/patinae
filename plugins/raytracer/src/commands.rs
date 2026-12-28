//! Command implementations for the raytracer plugin.
//!
//! Provides the `ray` command (perform raytracing).

use patinae_plugin::prelude::*;

use crate::artifact_gpu::RaytraceDispatchTarget;
use crate::scene::{raytrace_scene, RaytraceSceneOutput};
use crate::settings::read_ray_settings;

// ---------------------------------------------------------------------------
// RayCommand
// ---------------------------------------------------------------------------

pub(crate) struct RayCommand;

impl Command for RayCommand {
    fn name(&self) -> &str {
        "ray"
    }

    fn runtime_requirements(&self) -> CommandRuntimeRequirements {
        CommandRuntimeRequirements::GPU_COMMANDS.union(CommandRuntimeRequirements::RENDER_ARTIFACTS)
    }

    command_help! {
        CMD "ray"
        DESCRIPTION [
            "performs ray-tracing and saves the resulting image to a file.",
            "Ray tracing produces high-quality images with proper shadows, lighting,",
            "and transparency effects.",
        ]
        REQUIRED []
        OPTIONAL [
            { "width", "integer", "width in pixels", "current viewport width" },
            { "height", "integer", "height in pixels", "current viewport height" },
            { "antialias", "integer", "antialiasing level 1-4", "ray_antialias setting" } => [
                "1 = no antialiasing",
                "2 = 2x2 supersampling",
                "3 = 3x3 supersampling",
                "4 = 4x4 supersampling",
            ],
            { "filename", "string", "output file path", "none (returns to display)" },
            { "quiet", "0/1", "suppress feedback", "0" },
        ]
        EXAMPLES [
            "ray                          # Raytrace at current resolution",
            "ray 1920, 1080               # Raytrace at 1080p",
            "ray 1920, 1080, 2            # Raytrace at 1080p with 2x2 AA",
            "ray width=1920, height=1080, filename=output.png",
        ]
        SEE ALSO [
            "png",
        ]
    }

    fn execute<'v, 'r>(
        &self,
        ctx: &mut CommandContext<'v, 'r, dyn ViewerLike + 'v>,
        args: &ParsedCommand,
    ) -> CmdResult {
        use std::time::Instant;

        let (width, height) = ray_dimensions(ctx.viewer.viewport_size(), args)?;

        let antialias = args
            .get_int(2)
            .or_else(|| args.get_named_int("antialias"))
            .unwrap_or_else(|| {
                i64::from(ctx.setting_int("ray_antialias", crate::DEFAULT_ANTIALIAS))
            }) as u32;

        let filename = args.get_str(3).or_else(|| args.get_named_str("filename"));
        let export_mode = filename.is_some();

        let quiet = args
            .get_bool(4)
            .or_else(|| args.get_named_bool("quiet"))
            .unwrap_or(false);

        let ray_settings = read_ray_settings(
            |name, default| ctx.setting_bool(name, default),
            |name, default| ctx.setting_int(name, default),
            |name, default| ctx.setting_float(name, default),
            ctx.setting_value("ray_trace_color")
                .and_then(|v| v.as_color())
                .unwrap_or_default(),
        );

        let start = Instant::now();

        // Perform raytracing (handles borrow-checker dance internally)
        let output = raytrace_scene(
            ctx.viewer,
            &ray_settings,
            width,
            height,
            antialias,
            if export_mode {
                RaytraceDispatchTarget::CpuReadback
            } else {
                RaytraceDispatchTarget::ViewportGpu
            },
        )
        .map_err(|e| CmdError::execution(format!("Ray tracing failed: {e}")))?;

        let elapsed = start.elapsed();

        match (filename, output) {
            (
                Some(path),
                RaytraceSceneOutput::CpuImage {
                    data: image_data,
                    width: w,
                    height: h,
                    profile_lines,
                },
            ) => {
                let path = expand_path(path);
                let path = if path.extension().map(|e| e.to_ascii_lowercase()) != Some("png".into())
                {
                    path.with_extension("png")
                } else {
                    path.to_path_buf()
                };

                std::fs::File::create(&path)
                    .map_err(png::EncodingError::from)
                    .and_then(|file| write_png(std::io::BufWriter::new(file), &image_data, w, h))
                    .map_err(|e| CmdError::execution(format!("Failed to save PNG: {e}")))?;

                if !quiet {
                    for line in &profile_lines {
                        ctx.print(line);
                    }
                    ctx.print(&format!(
                        " Ray: render time {:02}:{:02}:{:02}.{:02}  ({}x{})",
                        elapsed.as_secs() / 3600,
                        (elapsed.as_secs() % 3600) / 60,
                        elapsed.as_secs() % 60,
                        elapsed.subsec_millis() / 10,
                        w,
                        h
                    ));
                    ctx.print(&format!(" Saved \"{}\"", path.display()));
                }
            }
            (
                None,
                RaytraceSceneOutput::GpuViewport {
                    width: w,
                    height: h,
                    profile_lines,
                },
            ) => {
                ctx.viewer.request_redraw();
                if !quiet {
                    for line in &profile_lines {
                        ctx.print(line);
                    }
                    ctx.print(&format!(
                        " Ray: render time {:02}:{:02}:{:02}.{:02}  ({}x{})",
                        elapsed.as_secs() / 3600,
                        (elapsed.as_secs() % 3600) / 60,
                        elapsed.as_secs() % 60,
                        elapsed.subsec_millis() / 10,
                        w,
                        h
                    ));
                    ctx.print(
                        " Ray trace complete. Use 'png filename' to save, or interact to dismiss.",
                    );
                }
            }
            (Some(_), RaytraceSceneOutput::GpuViewport { .. }) => {
                return Err(CmdError::execution(
                    "ray export unexpectedly produced a GPU viewport result".to_string(),
                ));
            }
            (None, RaytraceSceneOutput::CpuImage { .. }) => {
                return Err(CmdError::execution(
                    "viewport ray unexpectedly produced CPU image data".to_string(),
                ));
            }
        }

        Ok(())
    }
}

fn write_png(
    output: impl std::io::Write,
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Result<(), png::EncodingError> {
    let mut encoder = png::Encoder::new(output, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_compression(png::Compression::Fast);
    encoder.set_filter(png::Filter::Adaptive);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(rgba)?;
    writer.finish()
}

fn ray_dimensions(viewport: (u32, u32), args: &ParsedCommand) -> CmdResult<(u32, u32)> {
    let width = args.pixel_dimension(0, "width")?;
    let height = args.pixel_dimension(1, "height")?;
    patinae_scene::resolve_pixel_dimensions(viewport, width, height)
        .map_err(|error| CmdError::invalid_argument("dimensions", error))
}

#[test]
fn ray_dimensions_follow_the_viewport_and_validate_requested_axes() {
    let viewport = (320, 180);
    let ray = ParsedCommand::new("ray");
    for (args, expected) in [
        (ray.clone(), viewport),
        (ray.clone().with_arg(160), (160, 90)),
        (ray.clone().with_named_arg("height", 72), (128, 72)),
        (ray.clone().with_arg(71).with_arg(57), (71, 57)),
    ] {
        assert_eq!(ray_dimensions(viewport, &args).unwrap(), expected);
    }
    let mut viewer = patinae_scene::SessionAdapter {
        session: &mut patinae_scene::Session::new(),
        render_context: None,
        default_size: viewport,
        needs_redraw: &mut false,
    };
    let mut ctx = CommandContext::new(&mut viewer as &mut dyn ViewerLike);
    for (args, reason) in [
        (ray.clone().with_arg(-1), "positive integer"),
        (ray.clone().with_named_arg("height", 0), "positive integer"),
        (ray.clone().with_arg(2.5), "positive integer"),
        (
            ray.clone().with_arg(i64::from(u32::MAX) + 1),
            "positive integer",
        ),
        (
            ray.clone().with_named_arg("height", i64::from(u32::MAX)),
            "pixel range",
        ),
        (
            ray.with_arg(i64::from(u32::MAX)).with_arg(1).with_arg(4),
            "width overflow",
        ),
    ] {
        let error = RayCommand.execute(&mut ctx, &args).unwrap_err().to_string();
        assert!(error.contains(reason), "{args:?}: {error}");
    }
}

#[test]
#[ignore = "requires a GPU adapter and PATINAE_TEST_BUILD_DIR from make test-gpu"]
fn gpu_headless_ray_exports_follow_scene_changes() {
    use std::env::consts::{DLL_PREFIX, DLL_SUFFIX, EXE_SUFFIX};
    use std::fs;
    use std::path::PathBuf;
    use std::process::{Command as Process, Stdio};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    struct Workspace(PathBuf);
    impl Drop for Workspace {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let build =
        PathBuf::from(std::env::var_os("PATINAE_TEST_BUILD_DIR").expect("run make test-gpu"));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("patinae-ray-{}-{nanos}", std::process::id()));
    // Fails instead of reusing a directory that belongs to another run.
    fs::create_dir(&dir).unwrap();
    let work = Workspace(dir);
    let dir = work.0.as_path();
    for child in ["bin", "config", "libraries"] {
        fs::create_dir(dir.join(child)).unwrap();
    }
    // The staged executable has no adjacent plugin directory to discover.
    let exe = dir
        .join("bin")
        .join(format!("patinae-headless{EXE_SUFFIX}"));
    fs::copy(build.join(exe.file_name().unwrap()), &exe).unwrap();
    let library = format!("{DLL_PREFIX}raytracer_plugin{DLL_SUFFIX}");
    fs::copy(build.join(&library), dir.join("libraries").join(&library)).unwrap();
    fs::write(
        dir.join("model.xyz"),
        "3\nAsymmetric geometry for camera and color checks\n\
         C -2.0 0.0 0.0\nO  1.0 0.0 0.0\nN  0.0 2.0 1.0\n",
    )
    .unwrap();
    // `ray` is the first GPU command, so the plugin brings up the device.
    fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/resources/headless.pml"),
        dir.join("ray.pml"),
    )
    .unwrap();

    let mut child = Process::new(&exe)
        .arg("ray.pml")
        .current_dir(dir)
        .env("PATINAE_CONFIG_DIR", dir.join("config"))
        .env("PATINAE_PLUGIN_DIR", dir.join("libraries"))
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("patinae-headless timed out");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "patinae-headless failed: {status}");

    let read = |name: &str| {
        image::open(dir.join(name))
            .unwrap_or_else(|error| panic!("cannot read capture {name}: {error}"))
            .into_rgba8()
    };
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
    let ortho = read("ortho-ray.png");
    let raster = read("ortho-raster.png");
    let silhouette_difference = |ray: &image::RgbaImage| {
        assert_eq!(ray.dimensions(), raster.dimensions());
        ray.pixels()
            .zip(raster.pixels())
            .filter(|(a, b)| (a[3] > 128) != (b[3] > 128))
            .count()
    };
    assert!(
        silhouette_difference(&ortho) < silhouette_difference(&red),
        "switching projection should bring the ray silhouette closer to the orthographic raster"
    );
}

// ---------------------------------------------------------------------------
// Helper: expand ~ in paths
// ---------------------------------------------------------------------------

fn expand_path(path: &str) -> std::path::PathBuf {
    if path.starts_with('~') {
        if let Some(home) = dirs_hint() {
            return std::path::PathBuf::from(path.replacen('~', &home, 1));
        }
    }
    std::path::PathBuf::from(path)
}

fn dirs_hint() -> Option<String> {
    std::env::var("HOME").ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ray_png_reports_final_flush_failure() {
        let sink = std::io::Cursor::new(&mut [][..]);
        let error = write_png(std::io::BufWriter::new(sink), &[255; 4], 1, 1).unwrap_err();
        assert!(
            matches!(error, png::EncodingError::IoError(e) if e.kind() == std::io::ErrorKind::WriteZero)
        );
    }

    #[test]
    fn ray_png_reports_transient_end_chunk_failure() {
        use std::io::{self, BufWriter, Write};

        struct FailOnce(bool);

        impl Write for FailOnce {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if !self.0 {
                    self.0 = true;
                    return Err(io::Error::other("transient write failure"));
                }
                Ok(bytes.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let mut png = Vec::new();
        write_png(&mut png, &[255; 4], 1, 1).unwrap();
        // Force the first buffered write during IEND, before the final flush.
        let output = BufWriter::with_capacity(png.len() - 1, FailOnce(false));
        assert!(write_png(output, &[255; 4], 1, 1).is_err());
    }

    #[test]
    fn ray_command_requests_native_gpu_artifacts() {
        let requirements = RayCommand.runtime_requirements();

        assert!(requirements.contains(CommandRuntimeRequirements::GPU_COMMANDS));
        assert!(requirements.contains(CommandRuntimeRequirements::RENDER_ARTIFACTS));
        assert!(!requirements.contains(CommandRuntimeRequirements::TRACE_GEOMETRY_STREAM));
        assert!(!requirements.contains(CommandRuntimeRequirements::DISPLAYED_GEOMETRY));
        assert!(!requirements.contains(CommandRuntimeRequirements::FULL_SESSION));
    }
}
