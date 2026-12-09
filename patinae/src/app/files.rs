//! Files for the native application.

use super::*;

impl App {
    pub(super) fn submit_repl_command(&mut self, cmd: String, app: &AppWindow) {
        self.execute_repl_input(cmd, Self::viewport_size(app));
    }

    pub(super) fn execute_repl_input(&mut self, cmd: String, viewport_size: (u32, u32)) {
        self.kernel.command_line.input = cmd;
        let cmd = self.kernel.command_line.take_command();
        if cmd.is_empty() {
            return;
        }
        self.kernel.command_line.add_to_history(cmd.clone());
        let rc: Option<&mut dyn CaptureRenderer> = self
            .rendering
            .renderer
            .as_mut()
            .map(|r| r as &mut dyn CaptureRenderer);
        let result = self.kernel.execute_command(&cmd, false, rc, viewport_size);
        if !self.plugin_runtime.plugin_startup.ready()
            && result.is_err_and(|error| error.is_unknown_command())
        {
            self.kernel.bus.print_info(
                "Plugins are still loading; unavailable commands are not retried automatically",
            );
        }
    }

    /// Route a native menu Open selection through the shared file router.
    pub(super) fn route_menu_open_file(&mut self, path: PathBuf) {
        self.route_native_file(path.as_path(), NativeFileSource::MenuOpen);
    }

    /// Route a native menu Run Script selection through the shared file router.
    pub(super) fn route_menu_run_script(&mut self, path: PathBuf) {
        self.route_native_file(path.as_path(), NativeFileSource::MenuRunScript);
    }

    pub(super) fn route_dropped_file(&mut self, path: &std::path::Path) {
        self.route_native_file(path, NativeFileSource::DragDrop);
    }

    pub(super) fn route_native_file(&mut self, path: &std::path::Path, source: NativeFileSource) {
        if (!self.plugin_runtime.plugin_startup.ready()
            || self.rendering.renderer_startup.is_some())
            && crate::native_file_actions::needs_plugin_startup(&self.kernel.executor, path)
        {
            self.file_actions
                .deferred_file_actions
                .push_back((path.to_path_buf(), source));
            self.kernel
                .bus
                .print_info("File queued until startup completes");
        } else {
            enqueue_file_action(&mut self.kernel, path, source);
        }
    }

    pub(super) fn open_recent_file(&mut self, app: &AppWindow, path: &str) {
        let path = PathBuf::from(path);
        match path.try_exists() {
            Ok(true) => {
                self.route_native_file(&path, NativeFileSource::RecentFile);
            }
            Ok(false) => {
                if let Err(err) = self.file_actions.recent_files.remove(&path, app) {
                    self.kernel.bus.print_warning(format!(
                        "Could not update recent files after missing file: {err}"
                    ));
                }
                self.kernel.bus.print_warning(format!(
                    "Recent file is no longer available: {}",
                    path.display()
                ));
            }
            Err(err) => {
                self.kernel.bus.print_warning(format!(
                    "Could not check recent file {}: {err}",
                    path.display()
                ));
            }
        }
        self.kernel.bus.request_redraw();
        app.window().request_redraw();
    }

    #[cfg(test)]
    /// Queues one native-only typed annotation request.
    pub(super) fn queue_annotation_request(&mut self, request: AnnotationRequest) {
        self.file_actions
            .pending_annotation_requests
            .push_back(request);
    }

    pub(super) fn drain_annotation_requests(&mut self) -> usize {
        let mut processed = 0;
        while let Some(request) = self.file_actions.pending_annotation_requests.pop_front() {
            let _ = self.kernel.execute_annotation_request(&request);
            processed += 1;
        }
        processed
    }

    pub(super) fn queue_save_file_request(&mut self, msg: &AppMessage) -> bool {
        let Some(request) = topics::subscribe::<SaveFileRequest>(msg, SAVE_FILE_REQUEST_TOPIC)
        else {
            return false;
        };

        self.file_actions
            .pending_save_file_requests
            .push_back(request);
        true
    }

    pub(super) fn dispatch_recent_file_message(
        &mut self,
        msg: &AppMessage,
        app: &AppWindow,
    ) -> bool {
        let AppMessage::RecordRecentFile { path, command } = msg else {
            return false;
        };

        if command != "load" {
            return true;
        }

        if let Err(err) = self
            .file_actions
            .recent_files
            .record(PathBuf::from(path), app)
        {
            self.kernel
                .bus
                .print_warning(format!("Could not save recent files: {err}"));
        } else {
            self.file_actions.pending_recent_thumbnail = Some(PathBuf::from(path));
        }
        true
    }

    pub(super) fn capture_pending_recent_thumbnail(&mut self, app: &AppWindow) {
        let Some(path) = self.file_actions.pending_recent_thumbnail.take() else {
            return;
        };
        if self.kernel.session.registry.is_empty() {
            return;
        }

        let paths = match self.file_actions.recent_files.thumbnail_write_paths(&path) {
            Ok(paths) => paths,
            Err(err) => {
                self.kernel
                    .bus
                    .print_warning(format!("Could not prepare recent thumbnail cache: {err}"));
                return;
            }
        };
        let Some(renderer) = self.rendering.renderer.as_mut() else {
            return;
        };

        let session = &mut self.kernel.session;
        let capture = renderer.capture_png(
            &paths.temp_path,
            RECENT_THUMBNAIL_WIDTH,
            RECENT_THUMBNAIL_HEIGHT,
            &mut session.camera,
            &mut session.registry,
            &session.settings,
            &session.named_palette,
            &session.palette,
            session.clear_color,
        );

        if let Err(err) = capture.and_then(|_| {
            paths
                .commit()
                .map_err(|err| patinae_scene::ViewerError::capture_error(err.to_string()))
        }) {
            paths.cleanup_temp();
            self.kernel
                .bus
                .print_warning(format!("Could not save recent thumbnail: {err}"));
            return;
        }

        self.file_actions.recent_files.refresh(app);
    }
}

pub(super) fn save_file_response_event(request: &SaveFileRequest, path: String) -> PanelEvent {
    PanelEvent {
        panel_id: request.panel_id.clone(),
        control_id: request.reply_control_id.clone(),
        kind: PanelEventKind::TextCommit,
        value: PanelValue::Text(path),
    }
}

/// Owns file actions state.
pub(super) struct FileActions {
    pub(super) recent_files: RecentFilesBridge,
    pub(super) pending_recent_thumbnail: Option<PathBuf>,
    pub(super) deferred_file_actions: VecDeque<(PathBuf, NativeFileSource)>,
    pub(super) pending_save_file_requests: VecDeque<SaveFileRequest>,
    pub(super) pending_annotation_requests: VecDeque<AnnotationRequest>,
    pub(super) save_file_dialog_scheduled: bool,
}

#[cfg(test)]
use lin_alg::f32::Vec3;

#[cfg(test)]
use patinae_cmd::{MeasurementRequest, MeasurementTarget};

#[cfg(test)]
use patinae_mol::{Atom, Element};

#[test]
fn native_annotation_queue_executes_in_order_without_app_messages() {
    let mut app = app_with_atoms([
        Atom::new("A", Element::Carbon),
        Atom::new("B", Element::Carbon),
    ]);
    app.kernel
        .session
        .registry
        .get_molecule_mut("mol")
        .unwrap()
        .molecule_mut()
        .add_coord_set(patinae_mol::CoordSet::from_vec3(&[
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
        ]));
    for _ in 0..2 {
        app.queue_annotation_request(AnnotationRequest::Measurement(MeasurementRequest::new(
            ["name A", "name B"],
            MeasurementTarget::New,
        )));
    }

    assert_eq!(app.drain_annotation_requests(), 2);

    assert!(app
        .kernel
        .session
        .registry
        .get_measurement("distance01")
        .is_some());
    assert!(app
        .kernel
        .session
        .registry
        .get_measurement("distance02")
        .is_some());
    assert!(app.kernel.bus.drain_outbox().is_empty());
}

#[test]
fn save_file_response_targets_originating_panel() {
    let request = SaveFileRequest {
        panel_id: "fixture-panel".into(),
        reply_control_id: "save_file_selected".into(),
        title: "Save image".into(),
        default_file_name: "image.png".into(),
        allowed_extensions: vec!["png".into()],
    };

    let event = save_file_response_event(&request, "/tmp/render.png".into());

    assert_eq!(event.panel_id, "fixture-panel");
    assert_eq!(event.control_id, "save_file_selected");
    assert_eq!(event.kind, PanelEventKind::TextCommit);
    assert!(matches!(event.value, PanelValue::Text(path) if path == "/tmp/render.png"));
}

#[test]
fn save_file_requests_are_deferred_out_of_render_path() {
    let request = SaveFileRequest {
        panel_id: "fixture-panel".into(),
        reply_control_id: "save_file_selected".into(),
        title: "Save image".into(),
        default_file_name: "image.png".into(),
        allowed_extensions: vec!["png".into()],
    };
    let mut bus = patinae_framework::message::MessageBus::new();
    topics::publish(&mut bus, SAVE_FILE_REQUEST_TOPIC, &request);
    let messages = bus.drain_outbox();

    let mut app = App::new();

    assert!(app.queue_save_file_request(&messages[0]));
    assert_eq!(
        app.file_actions.pending_save_file_requests.pop_front(),
        Some(request)
    );
    assert!(!app.file_actions.save_file_dialog_scheduled);
}

#[test]
fn unknown_repl_commands_explain_loading_without_replay() {
    let mut app = App::new();
    app.execute_repl_input("not_registered_yet".into(), (800, 600));
    assert!(app.kernel.bus.drain_outbox().iter().any(
        |message| matches!(message, AppMessage::PrintInfo(text) if text.contains("still loading"))
    ));
    app.execute_repl_input("set sphere_scale, 2".into(), (800, 600));
    assert!(!app.kernel.bus.drain_outbox().iter().any(
        |message| matches!(message, AppMessage::PrintInfo(text) if text.contains("still loading"))
    ));
    app.plugin_runtime.plugin_startup.finish();
    app.execute_repl_input("not_registered_yet".into(), (800, 600));
    assert!(!app.kernel.bus.drain_outbox().iter().any(
        |message| matches!(message, AppMessage::PrintInfo(text) if text.contains("still loading"))
    ));
    assert!(app.startup_actions.is_empty());
}

#[test]
fn recent_open_uses_shared_file_router() {
    let mut app = App::new();
    let path = PathBuf::from("/tmp/recent files/script.py");
    app.route_native_file(&path, NativeFileSource::RecentFile);
    assert_eq!(app.file_actions.deferred_file_actions.len(), 1);
}
