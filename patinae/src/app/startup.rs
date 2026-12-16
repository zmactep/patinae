//! Startup for the native application.

use super::*;

impl App {
    pub(super) fn run_startup_actions(&mut self, viewport_size: (u32, u32)) {
        if !self.plugin_runtime.plugin_startup.ready() || self.rendering.renderer_startup.is_some()
        {
            return;
        }
        while let Some(action) = self.startup_actions.pop_front() {
            match action {
                StartupAction::CheckUpdates => self.updates.check_on_startup(&self.kernel),
                StartupAction::Warning(message) => {
                    self.kernel.bus.print_warning(message);
                }
                StartupAction::RunPatinaerc(path) => {
                    let path_text = path.to_string_lossy();
                    let command = format!("run {}", quote_command_arg(path_text.as_ref()));
                    let rc: Option<&mut dyn CaptureRenderer> = self
                        .rendering
                        .renderer
                        .as_mut()
                        .map(|r| r as &mut dyn CaptureRenderer);
                    let _ = self.kernel.execute_command_warning_on_error(
                        &command,
                        false,
                        rc,
                        viewport_size,
                    );
                }
                StartupAction::RouteArgvFile(path) => {
                    enqueue_file_action(&mut self.kernel, &path, NativeFileSource::StartupArgv);
                }
            }
        }
        while let Some((path, source)) = self.file_actions.deferred_file_actions.pop_front() {
            enqueue_file_action(&mut self.kernel, &path, source);
        }
    }
}

pub(super) fn startup_actions(
    patinaerc: PatinaercPath,
    argv_files: Vec<PathBuf>,
) -> VecDeque<StartupAction> {
    let mut actions = VecDeque::new();

    match patinaerc.path.try_exists() {
        Ok(true) | Err(_) => actions.push_back(StartupAction::RunPatinaerc(patinaerc.path)),
        Ok(false) if patinaerc.source == PatinaercSource::Env => {
            actions.push_back(StartupAction::Warning(format!(
                "PATINAERC startup rc script not found: {}",
                patinaerc.path.display()
            )));
        }
        Ok(false) => {}
    }

    for path in argv_files {
        actions.push_back(StartupAction::RouteArgvFile(path));
    }

    actions
}

#[cfg(test)]
pub(super) fn temp_startup_path(name: &str) -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock should be after Unix epoch")
        .as_nanos();
    std::env::temp_dir().join(format!("patinae-{name}-{nonce}"))
}

#[cfg(test)]
fn write_startup_file(name: &str) -> PathBuf {
    let path = temp_startup_path(name);
    std::fs::write(&path, "# startup rc\n").expect("startup rc test file should be writable");
    path
}

#[test]
fn startup_work_waits_for_plugins_and_drains_once_in_order() {
    let mut app = App::new();
    let rc = write_startup_file("plugin-startup-rc");
    std::fs::write(&rc, "set sphere_scale, 2\n").unwrap();
    let argv = PathBuf::from("/tmp/startup molecule.pdb");
    let deferred = PathBuf::from("/tmp/user script.fixture");
    app.startup_actions = VecDeque::from([
        StartupAction::RunPatinaerc(rc.clone()),
        StartupAction::RouteArgvFile(argv.clone()),
    ]);
    app.route_native_file(&deferred, NativeFileSource::DragDrop);
    app.kernel.bus.drain_outbox();
    app.run_startup_actions((800, 600));
    assert_eq!(app.startup_actions.len(), 2);
    assert_eq!(app.file_actions.deferred_file_actions.len(), 1);
    app.plugin_runtime.plugin_startup.after_frame();
    app.run_startup_actions((800, 600));
    assert_eq!(app.startup_actions.len(), 2);
    app.plugin_runtime.plugin_startup.finish();
    app.rendering.renderer_startup = Some(crate::renderer_startup::RendererStartup::new(|| {
        panic!("This test must not start GPU preparation")
    }));
    app.run_startup_actions((800, 600));
    assert_eq!(app.startup_actions.len(), 2);
    app.rendering.renderer_startup = None;
    app.run_startup_actions((800, 600));
    assert!(app.startup_actions.is_empty());
    assert!(app.file_actions.deferred_file_actions.is_empty());
    let messages = app.kernel.bus.drain_outbox();
    let commands: Vec<_> = messages
        .iter()
        .filter_map(|message| match message {
            AppMessage::ExecuteCommand { command, .. } => Some(command.as_str()),
            _ => None,
        })
        .collect();
    // The custom format is unsupported in this empty host: the queued file is
    // resolved after readiness, then reports a warning rather than vanishing.
    assert_eq!(
        commands.last().copied(),
        Some("load \"/tmp/startup molecule.pdb\"")
    );
    assert!(messages.iter().any(|message| matches!(message, AppMessage::PrintWarning(text) if text.contains("user script.fixture"))));
    app.run_startup_actions((800, 600));
    assert!(app.kernel.bus.drain_outbox().is_empty());
    std::fs::remove_file(rc).unwrap();
}

#[test]
fn startup_actions_skip_missing_default_patinaerc() {
    let path = temp_startup_path("missing-default-patinaerc");
    let actions = startup_actions(
        PatinaercPath {
            path,
            source: PatinaercSource::Default,
        },
        Vec::new(),
    );

    assert!(actions.is_empty());
}

#[test]
fn startup_actions_warn_for_missing_explicit_patinaerc() {
    let path = temp_startup_path("missing-explicit-patinaerc");
    let actions: Vec<_> = startup_actions(
        PatinaercPath {
            path: path.clone(),
            source: PatinaercSource::Env,
        },
        Vec::new(),
    )
    .into_iter()
    .collect();

    assert!(matches!(
        actions.as_slice(),
        [StartupAction::Warning(message)]
            if message.contains("PATINAERC") && message.contains(&path.display().to_string())
    ));
}

#[test]
fn startup_actions_run_patinaerc_before_argv_load() {
    let path = write_startup_file("existing-patinaerc");
    let actions: Vec<_> = startup_actions(
        PatinaercPath {
            path: path.clone(),
            source: PatinaercSource::Default,
        },
        vec![PathBuf::from("input.pdb")],
    )
    .into_iter()
    .collect();
    let _ = std::fs::remove_file(&path);

    assert_eq!(
        actions,
        vec![
            StartupAction::RunPatinaerc(path),
            StartupAction::RouteArgvFile(PathBuf::from("input.pdb"))
        ]
    );
}

#[test]
fn startup_actions_keep_multiple_argv_files_in_order() {
    let actions: Vec<_> = startup_actions(
        PatinaercPath {
            path: temp_startup_path("missing-default-patinaerc"),
            source: PatinaercSource::Default,
        },
        vec![PathBuf::from("first.pdb"), PathBuf::from("second.pml")],
    )
    .into_iter()
    .collect();

    assert_eq!(
        actions,
        vec![
            StartupAction::RouteArgvFile(PathBuf::from("first.pdb")),
            StartupAction::RouteArgvFile(PathBuf::from("second.pml")),
        ]
    );
}

#[test]
fn startup_command_paths_with_spaces_are_quoted() {
    assert_eq!(
        quote_command_arg("/tmp/patinae startup/patinaerc"),
        "\"/tmp/patinae startup/patinaerc\""
    );
}
