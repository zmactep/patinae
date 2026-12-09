//! Ordered UI ingress, independent of rendering and application borrows.

use super::{bridges, App, AppWindow};
use slint::ComponentHandle;
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::{Rc, Weak},
    time::Instant,
};

/// Bound each turn so a burst of input cannot starve the native event loop.
const EVENTS_PER_TURN: usize = 256;

#[derive(Debug)]
pub(crate) enum GuiEvent {
    Close,
    HostTick,
    SaveResponse {
        request: super::SaveFileRequest,
        path: Option<String>,
    },
    Input(super::input_events::Event),
    Objects(bridges::objects::events::Event),
    Movie(bridges::movie::events::Event),
    Repl(bridges::repl::events::Event),
    Plugins(bridges::plugins::gui_events::Event),
    Layout(bridges::layout::events::Event),
    Sequence(bridges::sequence::events::Event),
    Notification(String),
    Menu(super::native_menu::events::Event),
    PluginList(bridges::plugin_list::events::Event),
    FileChosen {
        path: std::path::PathBuf,
        script: bool,
    },
    Command(String),
    Warning(String),
}

type Target = (Weak<RefCell<App>>, slint::Weak<AppWindow>);

struct QueuedEvent {
    event: GuiEvent,
    timing: Option<(&'static str, Instant)>,
}

fn input_timing(event: &GuiEvent) -> Option<(&'static str, Instant)> {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ENABLED.get_or_init(|| std::env::var_os("PATINAE_INPUT_TIMING").is_some()) {
        return None;
    }
    let kind = match event {
        GuiEvent::Input(super::input_events::Event::Pointer(_)) => "pointer",
        GuiEvent::Input(super::input_events::Event::Key { .. }) => "key",
        GuiEvent::Input(super::input_events::Event::Scroll { .. }) => "scroll",
        GuiEvent::Sequence(bridges::sequence::events::Event::Pointer { .. }) => "sequence-pointer",
        GuiEvent::Sequence(bridges::sequence::events::Event::ClearHover) => "sequence-refresh",
        _ => return None,
    };
    Some((kind, Instant::now()))
}

#[derive(Default)]
struct Inbox {
    pending: RefCell<VecDeque<QueuedEvent>>,
    frame_timings: RefCell<Vec<(&'static str, Instant, f64)>>,
    native_modifiers: Cell<Option<patinae_scene::Modifiers>>,
    scheduled: Cell<bool>,
    draining: Cell<bool>,
    closed: Cell<bool>,
    target: RefCell<Option<Target>>,
}

/// Callbacks can submit events but cannot read or mutate application state.
#[derive(Clone, Default)]
pub(crate) struct EventSender(Rc<Inbox>);

impl EventSender {
    pub(super) fn bind(&self, app: &Rc<RefCell<App>>, window: &AppWindow) {
        *self.0.target.borrow_mut() = Some((Rc::downgrade(app), window.as_weak()));
        self.schedule();
    }

    pub(crate) fn send(&self, event: GuiEvent) {
        if self.0.closed.get() {
            return;
        }
        match &event {
            GuiEvent::Input(super::input_events::Event::Modifiers(value)) => {
                self.0.native_modifiers.set(Some(*value));
            }
            GuiEvent::Input(super::input_events::Event::Focus(false)) => {
                self.reset_captured_modifiers();
            }
            _ => {}
        }
        let timing = input_timing(&event);
        self.0
            .pending
            .borrow_mut()
            .push_back(QueuedEvent { event, timing });
        self.schedule();
    }

    pub(super) fn reset_captured_modifiers(&self) {
        self.0
            .native_modifiers
            .set(Some(patinae_scene::Modifiers::EMPTY));
    }

    pub(super) fn captured_modifiers(&self) -> Option<patinae_scene::Modifiers> {
        self.0.native_modifiers.get()
    }

    fn schedule(&self) {
        if self.0.closed.get()
            || self.0.draining.get()
            || self.0.pending.borrow().is_empty()
            || self.0.target.borrow().is_none()
            || self.0.scheduled.replace(true)
        {
            return;
        }
        let weak = Rc::downgrade(&self.0);
        // Native dialogs run a nested event loop. Dispatching from a Slint timer
        // would reenter its timer activation and panic while a dialog is open.
        let scheduled = slint::spawn_local(async move {
            if let Some(inbox) = weak.upgrade() {
                let sender = Self(inbox);
                sender.0.scheduled.set(false);
                sender.drain();
            }
        });
        if scheduled.is_err() {
            // A headless test may intentionally have no event-loop provider.
            // Keep the pending events available to explicit dispatch/teardown.
            self.0.scheduled.set(false);
        }
    }

    /// Processes only the batch present at entry. Reentrant events wait their turn.
    pub(crate) fn drain(&self) {
        if self.0.closed.get() || self.0.draining.replace(true) {
            return;
        }
        let target = self.0.target.borrow().clone();
        let Some((app, window)) = target.and_then(|(a, w)| Some((a.upgrade()?, w.upgrade()?)))
        else {
            self.close();
            return;
        };
        let Ok(mut state) = app.try_borrow_mut() else {
            self.0.draining.set(false);
            self.schedule();
            return;
        };
        let count = self.0.pending.borrow().len().min(EVENTS_PER_TURN);
        for _ in 0..count {
            let event = self.0.pending.borrow_mut().pop_front();
            if let Some(QueuedEvent { event, timing }) = event {
                if let Some((kind, started)) = timing {
                    let queue_ms = started.elapsed().as_secs_f64() * 1000.0;
                    self.0
                        .frame_timings
                        .borrow_mut()
                        .push((kind, started, queue_ms));
                }
                let closing = matches!(event, GuiEvent::Close);
                state.dispatch(event, &window);
                if !closing {
                    if let Some(visible) = state.process_commands(&window) {
                        state
                            .effects
                            .push(super::effects::Effect::Visibility(visible));
                    }
                }
                if closing {
                    self.0.closed.set(true);
                    self.0.pending.borrow_mut().clear();
                    break;
                }
            }
        }
        let effects = std::mem::take(&mut state.effects);
        drop(state);
        for effect in effects {
            effect.execute(&window, self);
        }
        self.0.draining.set(false);
        window.window().request_redraw();
        self.schedule();
    }

    pub(crate) fn close(&self) {
        self.0.closed.set(true);
        self.0.draining.set(false);
        self.0.pending.borrow_mut().clear();
        self.0.target.borrow_mut().take();
        self.0.frame_timings.borrow_mut().clear();
    }

    /// Measures Rust ingress to Slint AfterRendering, not display scan-out.
    pub(super) fn frame_rendered(&self) {
        let now = Instant::now();
        for (kind, started, queue_ms) in self.0.frame_timings.borrow_mut().drain(..) {
            let frame_ms = now.duration_since(started).as_secs_f64() * 1000.0;
            eprintln!("[patinae-input] kind={kind} queue_ms={queue_ms:.3} frame_ms={frame_ms:.3}");
        }
    }
}

impl App {
    fn dispatch(&mut self, event: GuiEvent, window: &AppWindow) {
        match event {
            GuiEvent::Close => {
                self.plugin_runtime.plugin_startup.cancel();
                self.rendering.renderer_startup = None;
                self.host_timer.stop();
                self.effects.push(super::effects::Effect::Quit);
            }
            GuiEvent::HostTick => {
                if let Some(visible) = self.pump_host(window) {
                    self.effects
                        .push(super::effects::Effect::Visibility(visible));
                }
                if !self.file_actions.save_file_dialog_scheduled {
                    if let Some(request) = self.file_actions.pending_save_file_requests.pop_front()
                    {
                        self.file_actions.save_file_dialog_scheduled = true;
                        self.effects
                            .push(super::effects::Effect::PluginSave(request));
                    }
                }
            }
            GuiEvent::SaveResponse { request, path } => {
                self.file_actions.save_file_dialog_scheduled = false;
                if let Some(path) = path {
                    self.plugin_runtime
                        .plugins
                        .queue_panel_event(super::files::save_file_response_event(&request, path));
                }
            }

            GuiEvent::Input(event) => super::input_events::dispatch(event, self, window),
            GuiEvent::Sequence(event) => bridges::sequence::events::dispatch(event, self, window),
            GuiEvent::Notification(message) => {
                self.kernel.bus.print_info(message.clone());
                self.notify_short(message);
            }
            GuiEvent::Menu(event) => super::native_menu::events::dispatch(event, self, window),
            GuiEvent::PluginList(event) => {
                bridges::plugin_list::events::dispatch(event, self, window)
            }
            GuiEvent::Command(command) => self.kernel.bus.execute_command(command),
            GuiEvent::Warning(message) => self.kernel.bus.print_warning(message),
            GuiEvent::FileChosen { path, script } => {
                if script {
                    self.route_menu_run_script(path);
                } else {
                    self.route_menu_open_file(path);
                }
            }
            GuiEvent::Objects(event) => bridges::objects::events::dispatch(
                event,
                &mut self.objects,
                &mut self.kernel,
                &mut self.file_actions.pending_annotation_requests,
                window,
            ),
            GuiEvent::Movie(event) => bridges::movie::events::dispatch(event, self, window),
            GuiEvent::Repl(event) => bridges::repl::events::dispatch(event, self, window),
            GuiEvent::Plugins(event) => bridges::plugins::gui_events::dispatch(event, self, window),
            GuiEvent::Layout(event) => bridges::layout::events::dispatch(event, self, window),
        }
    }
}

#[cfg(test)]
use crate::{ReplState, SequenceState};

#[cfg(test)]
fn fixture() -> (Rc<RefCell<App>>, AppWindow, EventSender) {
    i_slint_backend_testing::init_no_event_loop();
    let window = AppWindow::new().unwrap();
    let app = Rc::new(RefCell::new(App::new()));
    let sender = app.borrow().events.clone();
    sender.bind(&app, &window);
    bridges::repl::setup_callbacks(sender.clone(), &window);
    (app, window, sender)
}

#[test]
fn selected_scripts_keep_their_menu_origin_while_startup_is_pending() {
    let (app, _window, sender) = fixture();
    let path = std::env::temp_dir().join("dialog-selected script.pml");
    for (script, source) in [
        (
            false,
            crate::native_file_actions::NativeFileSource::MenuOpen,
        ),
        (
            true,
            crate::native_file_actions::NativeFileSource::MenuRunScript,
        ),
    ] {
        sender.send(GuiEvent::FileChosen {
            path: path.clone(),
            script,
        });
        sender.drain();
        assert_eq!(
            app.borrow_mut()
                .file_actions
                .deferred_file_actions
                .pop_front(),
            Some((path.clone(), source))
        );
    }
}

#[test]
fn cancelled_dialogs_release_their_pending_state() {
    let (app, window, sender) = fixture();
    app.borrow_mut().file_actions.save_file_dialog_scheduled = true;
    sender.send(GuiEvent::SaveResponse {
        request: super::SaveFileRequest {
            panel_id: "render".into(),
            reply_control_id: "output".into(),
            title: "Save render".into(),
            default_file_name: "render.png".into(),
            allowed_extensions: vec!["png".into()],
        },
        path: None,
    });
    let plugins = window.global::<crate::PluginListState>();
    plugins.set_picking(true);
    sender.send(GuiEvent::PluginList(
        bridges::plugin_list::events::Event::Picked(Ok(Vec::new())),
    ));
    sender.drain();
    assert!(!app.borrow().file_actions.save_file_dialog_scheduled);
    assert!(!plugins.get_picking());
}

#[test]
fn pending_dialog_allows_ui_events_and_delivers_completion_through_the_inbox() {
    const CHILD: &str = "PATINAE_ASYNC_DIALOG_TEST";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "app::events::pending_dialog_allows_ui_events_and_delivers_completion_through_the_inbox",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let window = AppWindow::new().unwrap();
    let app = Rc::new(RefCell::new(App::new()));
    let sender = app.borrow().events.clone();
    sender.bind(&app, &window);
    let next = sender.clone();
    let state = app.clone();
    let ready = Rc::new(Cell::new(false));
    let completed = ready.clone();
    super::effects::spawn_dialog(&sender, None, async move {
        let mut scheduled = false;
        std::future::poll_fn(move |cx| {
            if ready.get() {
                return std::task::Poll::Ready(());
            }
            if !scheduled {
                scheduled = true;
                let ready = ready.clone();
                let state = state.clone();
                let next = next.clone();
                let wake = cx.waker().clone();
                slint::spawn_local(async move {
                    // A pending native dialog must not hold an application borrow.
                    drop(state.borrow_mut());
                    next.send(GuiEvent::Repl(bridges::repl::events::Event::Submit(
                        "set stick_radius, 0.4".into(),
                    )));
                    ready.set(true);
                    wake.wake();
                })
                .unwrap();
            }
            std::task::Poll::Pending
        })
        .await;
        Some(GuiEvent::Close)
    });
    slint::run_event_loop().unwrap();
    assert!(completed.get());
    assert!(sender.0.closed.get());
    assert_eq!(
        app.borrow().kernel.command_line.history,
        ["set stick_radius, 0.4"]
    );
}

#[test]
fn representation_popover_reads_the_requested_kind_on_first_open_and_switch() {
    let (app, window, sender) = fixture();
    let molecule = patinae_mol::MoleculeBuilder::new("mol")
        .add_atom(
            patinae_mol::AtomBuilder::new()
                .name("CA")
                .element_symbol("C")
                .resn("ALA")
                .resv(1)
                .chain("A")
                .flags(patinae_mol::AtomFlags::PROTEIN | patinae_mol::AtomFlags::POLYMER)
                .build(),
            lin_alg::f32::Vec3::new(0.0, 0.0, 0.0),
        )
        .build();
    {
        let mut host = app.borrow_mut();
        host.kernel
            .session
            .registry
            .add(patinae_scene::MoleculeObject::with_name(
                molecule.clone(),
                "mol",
            ));
        host.kernel
            .session
            .registry
            .add(patinae_scene::MoleculeObject::with_name(molecule, "other"));
        for command in [
            "hide everything, all",
            "show cartoon, all",
            "select named, mol",
        ] {
            host.kernel
                .execute_command(command, false, None, (800, 600))
                .unwrap();
        }
    }
    bridges::objects::setup_callbacks(sender.clone(), &window);
    let objects = window.global::<crate::ObjectsState>();
    for (source, target, entry, clause) in [
        ("object", "mol", -1, ""),
        ("object", "mol", 0, "chain A"),
        ("selection", "named", -1, ""),
    ] {
        for previous in ["", "C"] {
            objects.set_popover_kind(previous.into());
            objects.set_popover_rep_cartoon(false);
            objects.set_popover_rep_sticks(true);
            objects.invoke_row_btn_clicked(
                "R".into(),
                source.into(),
                target.into(),
                "A".into(),
                "".into(),
                "biopolymer".into(),
                entry,
                clause.into(),
            );
            sender.drain();
            assert_eq!(objects.get_popover_kind(), "R");
            assert!(
                objects.get_popover_rep_cartoon(),
                "{source}/{entry} from {previous}"
            );
            assert!(!objects.get_popover_rep_sticks());
        }
    }
    // The next row may already be queued while an action still belongs to the
    // old visible popover. Execute that action without projecting it onto other.
    objects.set_popover_cmd_preview("hide cartoon, named".into());
    objects.invoke_row_btn_clicked(
        "R".into(),
        "object".into(),
        "other".into(),
        "".into(),
        "".into(),
        "".into(),
        -1,
        "".into(),
    );
    objects.invoke_popover_execute();
    sender.drain();
    assert_eq!(objects.get_popover_target(), "other");
    assert!(objects.get_popover_rep_cartoon());
    assert!(!app
        .borrow()
        .kernel
        .session
        .registry
        .get_molecule("mol")
        .unwrap()
        .effective_reps()
        .is_visible(patinae_mol::RepMask::CARTOON));
}

#[test]
fn fifo_is_bounded_and_commands_work_without_frames() {
    let (app, window, sender) = fixture();
    for index in 1..=300 {
        window
            .global::<ReplState>()
            .invoke_submit(format!("set stick_radius, {}", index as f32 / 100.0).into());
    }
    assert!(app.borrow().kernel.command_line.history.is_empty());
    sender.drain();
    assert_eq!(
        app.borrow().kernel.command_line.history.len(),
        EVENTS_PER_TURN
    );
    assert_eq!(sender.0.pending.borrow().len(), 44);
    sender.drain();
    let app = app.borrow();
    assert_eq!(app.kernel.command_line.history.len(), 300);
    for (index, command) in app.kernel.command_line.history.iter().enumerate() {
        assert_eq!(
            command,
            &format!("set stick_radius, {}", (index + 1) as f32 / 100.0)
        );
    }
}

#[test]
fn busy_and_reentrant_dispatch_preserve_pending_input() {
    let (app, window, sender) = fixture();
    window
        .global::<ReplState>()
        .invoke_submit("set stick_radius, 0.2".into());
    let borrow = app.borrow_mut();
    sender.drain();
    assert_eq!(sender.0.pending.borrow().len(), 1);
    drop(borrow);
    sender.0.draining.set(true);
    sender.drain();
    assert_eq!(sender.0.pending.borrow().len(), 1);
    sender.0.draining.set(false);
    sender.drain();
    assert_eq!(app.borrow().kernel.command_line.history.len(), 1);
}

#[test]
fn close_cancels_pending_work_and_future_sends() {
    let (app, window, sender) = fixture();
    sender.send(GuiEvent::Close);
    window
        .global::<ReplState>()
        .invoke_submit("set stick_radius, 0.2".into());
    sender.drain();
    window
        .global::<ReplState>()
        .invoke_submit("set stick_radius, 0.3".into());
    sender.drain();
    assert!(sender.0.closed.get());
    assert!(sender.0.pending.borrow().is_empty());
    assert!(app.borrow().kernel.command_line.history.is_empty());
}

#[test]
fn effect_callbacks_are_deferred_until_the_next_turn() {
    let (app, window, sender) = fixture();
    let weak = Rc::downgrade(&app);
    let next = sender.clone();
    window
        .global::<ReplState>()
        .on_request_keyboard_modifier_reset(move || {
            // This effect may synchronously call back into the application.
            let host = weak.upgrade().unwrap();
            let _borrow = host.borrow_mut();
            next.send(GuiEvent::Repl(bridges::repl::events::Event::Submit(
                "set stick_radius, 0.4".into(),
            )));
            next.drain();
        });
    window.global::<ReplState>().invoke_request_focus();
    sender.drain();
    assert!(app.borrow().kernel.command_line.history.is_empty());
    assert_eq!(sender.0.pending.borrow().len(), 1);
    sender.drain();
    assert_eq!(app.borrow().kernel.command_line.history.len(), 1);
}

#[test]
fn event_loop_delivers_input_and_allows_nested_timer_activation_without_frames() {
    // Slint's event-loop proxy is process-global. Other unit tests deliberately
    // exercise quit, so keep the real-loop regression in an isolated process.
    const CHILD: &str = "PATINAE_QUEUE_EVENT_LOOP_TEST";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "app::events::event_loop_delivers_input_and_allows_nested_timer_activation_without_frames",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let window = AppWindow::new().unwrap();
    let app = Rc::new(RefCell::new(App::new()));
    let sender = app.borrow().events.clone();
    sender.bind(&app, &window);
    bridges::repl::setup_callbacks(sender, &window);
    let nested = Rc::new(Cell::new(false));
    let observed = nested.clone();
    window
        .global::<ReplState>()
        .on_request_keyboard_modifier_reset(move || {
            // Like an AppKit modal loop, process due timers inside a native effect.
            slint::Timer::single_shot(std::time::Duration::ZERO, || {});
            slint::platform::update_timers_and_animations();
            observed.set(true);
            slint::quit_event_loop().unwrap();
        });
    window
        .global::<ReplState>()
        .invoke_submit("set stick_radius, 0.2".into());
    window.global::<ReplState>().invoke_request_focus();
    slint::run_event_loop().unwrap();
    assert!(nested.get());
    assert_eq!(app.borrow().kernel.command_line.history.len(), 1);
}

#[test]
fn stale_sequence_commit_is_cancelled_without_leaving_preview() {
    let (app, window, sender) = fixture();
    let sequence = window.global::<SequenceState>();
    sequence.set_commit_pending(true);
    sender.send(GuiEvent::Sequence(bridges::sequence::events::Event::Cancel));
    sender.send(GuiEvent::Sequence(
        bridges::sequence::events::Event::Commit {
            id: 1,
            row: 0,
            start: 0,
            end: 10,
            exclude: false,
            generation: 0,
        },
    ));
    sender.drain();
    assert!(!sequence.get_commit_pending());
    assert!(!app.borrow().kernel.session.selections.contains("sele"));
}

#[test]
fn completion_uses_the_item_and_input_captured_by_the_callback() {
    let (_app, window, sender) = fixture();
    let repl = window.global::<ReplState>();
    repl.set_input_text("he".into());
    repl.set_completion_start_pos(0);
    repl.set_completion_items(slint::ModelRc::new(slint::VecModel::from(vec![
        crate::CompletionItem {
            text: "help".into(),
            ..Default::default()
        },
    ])));
    repl.invoke_completion_accept(0);
    repl.set_input_text("other".into());
    repl.set_completion_items(slint::ModelRc::default());
    sender.drain();
    assert_eq!(repl.get_input_text(), "help ");
}

#[test]
fn consecutive_movie_toggles_see_the_previous_command() {
    let (app, window, sender) = fixture();
    app.borrow_mut()
        .kernel
        .execute_command("mset 1 x10", false, None, (800, 600))
        .unwrap();
    bridges::movie::setup_callbacks(sender.clone(), &window);
    let movie = window.global::<crate::MovieState>();
    movie.invoke_toggle_play();
    movie.invoke_toggle_play();
    sender.drain();
    assert!(!app.borrow().kernel.session.movie.is_playing());
    movie.invoke_toggle_play();
    sender.drain();
    assert!(app.borrow().kernel.session.movie.is_playing());
}

#[test]
fn repl_focus_reset_clears_native_capture_metadata_too() {
    let (_app, window, sender) = fixture();
    sender.send(GuiEvent::Input(super::input_events::Event::Modifiers(
        patinae_scene::Modifiers::SUPER,
    )));
    window
        .global::<ReplState>()
        .invoke_request_keyboard_modifier_reset();
    sender.drain();
    let flags = sender.captured_modifiers().unwrap();
    assert!(!flags.shift && !flags.ctrl && !flags.alt && !flags.logo);
    sender.send(GuiEvent::Input(super::input_events::Event::Modifiers(
        patinae_scene::Modifiers::SUPER,
    )));
    sender.send(GuiEvent::Input(super::input_events::Event::Focus(false)));
    // Capture for a following native event must be reset before dispatch runs.
    assert!(!sender.captured_modifiers().unwrap().logo);
}
