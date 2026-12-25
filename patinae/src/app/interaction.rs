//! Interaction for the native application.

use super::*;

impl App {
    /// Clear hover indicators and reset hover state.
    pub(super) fn clear_hover_indicators(&mut self) {
        self.kernel.session.clear_hover();
        self.kernel.viewport.hover_hit = None;
        self.interaction.last_hover_mode = None;
        if let Some(renderer) = self.rendering.renderer.as_mut() {
            renderer.invalidate_hover_pick();
        }
    }

    /// Process hover indicators: ray-cast each frame when no button is pressed.
    pub(super) fn process_hover(&mut self, vw: u32, vh: u32, sf: f32, scene_origin: (f32, f32)) {
        if self.kernel.viewport.input.any_button_pressed() {
            return;
        }
        if self.rendering.renderer.is_none() {
            return;
        }
        if !self.interaction.cursor_known.get() {
            return;
        }

        // Cursor position from winit (physical pixels, window-relative).
        // Convert to viewport-relative by subtracting sidebar.
        let (wx, wy) = self.interaction.cursor_pos.get();
        let mx = wx - scene_origin.0 * sf;
        let my = wy - scene_origin.1 * sf;
        if mx < 0.0 || mx > vw as f32 || my < 0.0 || my > vh as f32 {
            // Cursor is outside the viewport (over sidebar, dock, etc.)
            if self.kernel.viewport.hover_hit.is_some() {
                self.clear_hover_indicators();
            }
            return;
        }

        // Async hover pick: returns `None` when no fresh result is ready
        // this frame — keep the existing hover indicator until the next pick
        // resolves. `Some(_)` carries a fresh hit/miss to apply.
        let resolved = self
            .rendering
            .renderer
            .as_mut()
            .and_then(|r| r.poll_hover_pick(&self.kernel.session, mx as u32, my as u32));
        if let Some(new_hit) = resolved {
            self.apply_hover_result(new_hit);
        } else {
            self.refresh_cached_hover_mode();
        }
    }

    pub(super) fn effective_hover_mode(&self) -> MouseSelectionMode {
        if self.kernel.viewport.input.ctrl_or_cmd_held() {
            MouseSelectionMode::Atoms
        } else {
            self.kernel.session.settings.ui.mouse_selection_mode
        }
    }

    pub(super) fn apply_hover_result(&mut self, new_hit: Option<PickHit>) {
        let mode = self.effective_hover_mode();
        let hit_changed = self
            .kernel
            .viewport
            .hover_hit
            .as_ref()
            .map(PickHit::source_atom)
            != new_hit.as_ref().map(PickHit::source_atom);
        if !hit_changed && self.interaction.last_hover_mode == Some(mode) {
            return;
        }

        self.kernel
            .session
            .set_hover_from_pick(new_hit.as_ref(), mode);
        self.kernel.viewport.hover_hit = new_hit;
        self.interaction.last_hover_mode = Some(mode);
    }

    pub(super) fn refresh_cached_hover_mode(&mut self) {
        let mode = self.effective_hover_mode();
        if self.interaction.last_hover_mode == Some(mode) {
            return;
        }

        self.kernel
            .session
            .set_hover_from_pick(self.kernel.viewport.hover_hit.as_ref(), mode);
        self.interaction.last_hover_mode = Some(mode);
    }

    /// Process a click and report whether ordinary hover should be reset.
    pub(super) fn process_click(&mut self, click: PendingClick, viewport: (u32, u32)) -> bool {
        let clear_hover = !click.ctrl_or_cmd;
        let click_pos = click.position;
        // Ignore clicks outside the 3D viewport. The popover-dismiss backdrop
        // (layout.slint) forwards pointer-down/up to ViewportState so a drag
        // through the backdrop rotates the camera; a plain dismiss-click
        // would otherwise be seen here as a viewport miss and run
        // `deselect sele`, wiping the user's selection.
        let (vw, vh) = viewport;
        if click_pos.0 < 0.0
            || click_pos.0 >= vw as f32
            || click_pos.1 < 0.0
            || click_pos.1 >= vh as f32
        {
            return clear_hover;
        }

        if self.dismiss_viewport_image() {
            return false;
        }

        if let Some(renderer) = self.rendering.renderer.as_mut() {
            let outcome = renderer.pick_at_click(
                &self.kernel.session,
                click_pos.0 as u32,
                click_pos.1 as u32,
            );
            if let Some(hit) = outcome.resolved() {
                self.apply_pick_result(hit.as_ref(), click.ctrl_or_cmd);
            }
        }
        clear_hover
    }

    pub(super) fn apply_pick_result(&mut self, hit: Option<&PickHit>, ctrl_or_cmd: bool) {
        if ctrl_or_cmd {
            if let Some(hit) = hit {
                self.pick_recent_atom(hit);
            }
            return;
        }

        let command = self.kernel.mutate_viewer(None, (0, 0), |viewer| {
            patinae_cmd::commands::picking::selection_command_for_pick(viewer, hit)
        });
        match command {
            Ok(Some(cmd)) => self.kernel.bus.execute_command(cmd),
            Ok(None) => {}
            Err(err) => self.kernel.bus.print_warning(err.to_string()),
        }
    }

    pub(super) fn pick_recent_atom(&mut self, hit: &PickHit) {
        let Some(molecule) = self.kernel.session.registry.get_molecule(&hit.object_name) else {
            self.kernel.bus.print_warning(
                "Recent atom pick was rejected: picked object is not a loaded molecule",
            );
            return;
        };
        let path = match canonical_atom_path_for_hit(hit, molecule.molecule()) {
            Ok(path) => path,
            Err(error) => {
                self.kernel
                    .bus
                    .print_warning(format!("Recent atom pick was rejected: {error}"));
                return;
            }
        };
        let command = if self.kernel.session.recent_atoms.row_id(&path).is_some() {
            "unpick"
        } else {
            "pick"
        };
        self.kernel
            .bus
            .execute_command(format!("{command} {}", quote_command_arg(&path)));
    }

    pub(super) fn dismiss_viewport_image(&mut self) -> bool {
        let had_cpu_image = self.kernel.session.viewport_image.take().is_some();
        let had_gpu_image = self
            .rendering
            .renderer
            .as_mut()
            .is_some_and(|renderer| renderer.clear_viewport_gpu_image());
        let had_image = had_cpu_image || had_gpu_image;
        if had_image {
            self.clear_hover_indicators();
        }
        had_image
    }

    pub(super) fn viewport_size(app: &AppWindow) -> (u32, u32) {
        viewport_size_from_parts(
            app.get_scene_width(),
            app.get_scene_height(),
            app.window().scale_factor(),
        )
    }
}

pub(super) fn viewport_size_from_parts(
    width_lp: f32,
    height_lp: f32,
    scale_factor: f32,
) -> (u32, u32) {
    let scale_factor = scale_factor.max(0.0);
    (
        (width_lp * scale_factor).max(1.0) as u32,
        (height_lp * scale_factor).max(1.0) as u32,
    )
}

pub(super) fn normalized_slint_shortcut_text(
    key: patinae_scene::KeyCode,
    shift: bool,
    ctrl: bool,
    alt: bool,
    super_key: bool,
) -> Option<&'static str> {
    if alt || !platform_shortcut_modifier_active(ctrl, super_key) {
        return None;
    }

    key.canonical_shortcut_text(shift)
}

#[cfg(target_os = "macos")]
pub(super) fn platform_shortcut_modifier_active(_ctrl: bool, super_key: bool) -> bool {
    super_key
}

#[cfg(not(target_os = "macos"))]
pub(super) fn platform_shortcut_modifier_active(ctrl: bool, _super_key: bool) -> bool {
    ctrl
}

pub(super) fn map_winit_key(
    key: slint::winit_030::winit::keyboard::KeyCode,
) -> Option<patinae_scene::KeyCode> {
    use patinae_scene::KeyCode as Pk;
    use slint::winit_030::winit::keyboard::KeyCode as Wk;

    Some(match key {
        Wk::Digit0 => Pk::Digit0,
        Wk::Digit1 => Pk::Digit1,
        Wk::Digit2 => Pk::Digit2,
        Wk::Digit3 => Pk::Digit3,
        Wk::Digit4 => Pk::Digit4,
        Wk::Digit5 => Pk::Digit5,
        Wk::Digit6 => Pk::Digit6,
        Wk::Digit7 => Pk::Digit7,
        Wk::Digit8 => Pk::Digit8,
        Wk::Digit9 => Pk::Digit9,
        Wk::KeyA => Pk::KeyA,
        Wk::KeyB => Pk::KeyB,
        Wk::KeyC => Pk::KeyC,
        Wk::KeyD => Pk::KeyD,
        Wk::KeyE => Pk::KeyE,
        Wk::KeyF => Pk::KeyF,
        Wk::KeyG => Pk::KeyG,
        Wk::KeyH => Pk::KeyH,
        Wk::KeyI => Pk::KeyI,
        Wk::KeyJ => Pk::KeyJ,
        Wk::KeyK => Pk::KeyK,
        Wk::KeyL => Pk::KeyL,
        Wk::KeyM => Pk::KeyM,
        Wk::KeyN => Pk::KeyN,
        Wk::KeyO => Pk::KeyO,
        Wk::KeyP => Pk::KeyP,
        Wk::KeyQ => Pk::KeyQ,
        Wk::KeyR => Pk::KeyR,
        Wk::KeyS => Pk::KeyS,
        Wk::KeyT => Pk::KeyT,
        Wk::KeyU => Pk::KeyU,
        Wk::KeyV => Pk::KeyV,
        Wk::KeyW => Pk::KeyW,
        Wk::KeyX => Pk::KeyX,
        Wk::KeyY => Pk::KeyY,
        Wk::KeyZ => Pk::KeyZ,
        Wk::F1 => Pk::F1,
        Wk::F2 => Pk::F2,
        Wk::F3 => Pk::F3,
        Wk::F4 => Pk::F4,
        Wk::F5 => Pk::F5,
        Wk::F6 => Pk::F6,
        Wk::F7 => Pk::F7,
        Wk::F8 => Pk::F8,
        Wk::F9 => Pk::F9,
        Wk::F10 => Pk::F10,
        Wk::F11 => Pk::F11,
        Wk::F12 => Pk::F12,
        Wk::Escape => Pk::Escape,
        Wk::Space => Pk::Space,
        Wk::Enter => Pk::Enter,
        Wk::Backspace => Pk::Backspace,
        Wk::Tab => Pk::Tab,
        Wk::Delete => Pk::Delete,
        Wk::ArrowUp => Pk::ArrowUp,
        Wk::ArrowDown => Pk::ArrowDown,
        Wk::ArrowLeft => Pk::ArrowLeft,
        Wk::ArrowRight => Pk::ArrowRight,
        Wk::Home => Pk::Home,
        Wk::End => Pk::End,
        Wk::PageUp => Pk::PageUp,
        Wk::PageDown => Pk::PageDown,
        Wk::Minus => Pk::Minus,
        Wk::Equal => Pk::Equal,
        Wk::BracketLeft => Pk::BracketLeft,
        Wk::BracketRight => Pk::BracketRight,
        Wk::Comma => Pk::Comma,
        Wk::Period => Pk::Period,
        Wk::Slash => Pk::Slash,
        Wk::Backslash => Pk::Backslash,
        Wk::Semicolon => Pk::Semicolon,
        Wk::Quote => Pk::Quote,
        Wk::Backquote => Pk::Backquote,
        _ => return None,
    })
}

/// Owns interaction state.
pub(super) struct Interaction {
    pub(super) input: InputBridge,
    pub(super) manipulation: ViewportManipulation,
    pub(super) last_hover_mode: Option<MouseSelectionMode>,
    pub(super) winit_modifiers: Cell<(bool, bool, bool, bool)>,
    pub(super) cursor_pos: Cell<(f32, f32)>,
    pub(super) cursor_known: Cell<bool>,
}

#[cfg(test)]
use patinae_mol::{Atom, AtomIndex, Element, ObjectMolecule};

#[cfg(test)]
use lin_alg::f32::Vec3;

#[cfg(test)]
use patinae_scene::{KeyCode, Modifiers, MoleculeObject, ObjectType, PickHit};

#[cfg(test)]
fn drain_command_messages(app: &mut App) -> Vec<(String, bool)> {
    app.kernel
        .bus
        .drain_outbox()
        .into_iter()
        .filter_map(|message| match message {
            AppMessage::ExecuteCommand { command, silent } => Some((command, silent)),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
fn drain_commands(app: &mut App) -> Vec<String> {
    drain_command_messages(app)
        .into_iter()
        .map(|(command, _)| command)
        .collect()
}

#[cfg(test)]
fn drain_warnings(app: &mut App) -> Vec<String> {
    app.kernel
        .bus
        .drain_outbox()
        .into_iter()
        .filter_map(|message| match message {
            AppMessage::PrintWarning(message) => Some(message),
            _ => None,
        })
        .collect()
}

#[test]
fn modified_atom_hit_queues_pick_then_unpick_without_named_selection() {
    let mut app = app_with_atoms([Atom::new("CA", Element::Carbon)]);
    let hit = atom_hit(0);
    let path = canonical_atom_path_for_hit(
        &hit,
        app.kernel
            .session
            .registry
            .get_molecule("mol")
            .unwrap()
            .molecule(),
    )
    .unwrap();

    app.apply_pick_result(Some(&hit), true);
    assert_eq!(
        drain_command_messages(&mut app),
        [(format!("pick {}", quote_command_arg(&path)), false)]
    );
    let limit = app.kernel.session.settings.behavior.recent_pick_limit();
    app.kernel.session.recent_atoms.insert(path.clone(), limit);
    app.apply_pick_result(Some(&hit), true);

    assert!(!app.kernel.session.selections.contains("sele"));
    assert_eq!(
        drain_command_messages(&mut app),
        [(format!("unpick {}", quote_command_arg(&path)), false)]
    );
}

#[test]
fn modified_atom_hit_quotes_a_reserved_model_name_via_the_slash_path() {
    let mut app = App::new();
    let mut molecule = ObjectMolecule::new("of");
    molecule.add_atom(Atom::new("CA", Element::Carbon));
    app.kernel
        .session
        .registry
        .add(MoleculeObject::from_raw(molecule));
    let hit = PickHit {
        instance: None,
        object_name: "of".to_string(),
        object_type: ObjectType::Molecule,
        atom_index: Some(AtomIndex::from(0usize)),
        position: Vec3::new(0.0, 0.0, 0.0),
        distance: 1.0,
    };
    let path = canonical_atom_path_for_hit(
        &hit,
        app.kernel
            .session
            .registry
            .get_molecule("of")
            .unwrap()
            .molecule(),
    )
    .unwrap();

    app.apply_pick_result(Some(&hit), true);

    assert_eq!(
        drain_command_messages(&mut app),
        [(format!("pick {}", quote_command_arg(&path)), false)]
    );
}

#[test]
fn modified_miss_is_no_op_and_ordinary_click_semantics_remain() {
    let mut app = app_with_atoms([Atom::new("CA", Element::Carbon)]);
    app.apply_pick_result(Some(&atom_hit(0)), true);
    assert!(drain_commands(&mut app)[0].starts_with("pick \"/mol/"));

    app.apply_pick_result(None, true);
    assert!(app.kernel.session.recent_atoms.is_empty());
    assert!(drain_commands(&mut app).is_empty());

    app.apply_pick_result(Some(&atom_hit(0)), false);
    assert_eq!(
        drain_commands(&mut app),
        ["select sele, model mol and chain \"\" and resi 0"]
    );

    app.kernel
        .session
        .store_selection("sele", "model mol", None)
        .unwrap();
    app.apply_pick_result(None, false);
    assert_eq!(drain_commands(&mut app), ["deselect sele"]);
}

#[test]
fn modified_pick_is_always_atomic_regardless_of_mouse_selection_mode() {
    let atoms = ["CA", "CB"].map(|name| Atom::new(name, Element::Carbon));
    let mut app = app_with_atoms(atoms);
    app.kernel.session.settings.ui.mouse_selection_mode = MouseSelectionMode::Objects;

    app.apply_pick_result(Some(&atom_hit(1)), true);

    assert!(drain_commands(&mut app)[0].starts_with("pick \"/mol/"));
}

#[test]
fn stationary_modifier_transitions_reexpand_cached_hover_hit() {
    let mut app = app_with_atoms([
        Atom::new("CA", Element::Carbon),
        Atom::new("CB", Element::Carbon),
    ]);
    app.apply_hover_result(Some(atom_hit(0)));
    assert_eq!(
        app.kernel
            .session
            .hover_target
            .as_ref()
            .unwrap()
            .selection
            .count(),
        2
    );

    app.kernel
        .viewport
        .input
        .handle_modifiers(Modifiers::CONTROL);
    app.refresh_cached_hover_mode();
    assert_eq!(
        app.kernel
            .session
            .hover_target
            .as_ref()
            .unwrap()
            .selection
            .count(),
        1
    );

    app.kernel.viewport.input.handle_modifiers(Modifiers::EMPTY);
    app.refresh_cached_hover_mode();
    assert_eq!(
        app.kernel
            .session
            .hover_target
            .as_ref()
            .unwrap()
            .selection
            .count(),
        2
    );
}

#[test]
fn modified_non_atom_hit_warns_without_queuing_a_command() {
    let mut app = app_with_atoms([Atom::new("CA", Element::Carbon)]);
    let mut hit = atom_hit(0);
    hit.atom_index = None;

    app.apply_pick_result(Some(&hit), true);

    assert_eq!(drain_warnings(&mut app).len(), 1);
    assert!(drain_commands(&mut app).is_empty());
}

#[test]
fn viewport_size_scales_actual_slint_bounds() {
    assert_eq!(viewport_size_from_parts(752.0, 500.0, 1.0), (752, 500));
    assert_eq!(viewport_size_from_parts(752.0, 500.0, 1.5), (1128, 750));
    assert_eq!(viewport_size_from_parts(752.0, 500.0, 2.0), (1504, 1000));
}

#[test]
fn viewport_size_clamps_to_one_physical_pixel() {
    assert_eq!(viewport_size_from_parts(0.0, -10.0, 2.0), (1, 1));
}

#[cfg(test)]
fn platform_modifiers() -> (bool, bool) {
    #[cfg(target_os = "macos")]
    {
        (false, true)
    }
    #[cfg(not(target_os = "macos"))]
    {
        (true, false)
    }
}

#[test]
fn normalizes_common_platform_shortcuts() {
    let (ctrl, super_key) = platform_modifiers();

    for (key, text) in [
        (KeyCode::KeyA, "a"),
        (KeyCode::KeyC, "c"),
        (KeyCode::KeyL, "l"),
        (KeyCode::KeyV, "v"),
        (KeyCode::KeyX, "x"),
        (KeyCode::KeyZ, "z"),
        (KeyCode::KeyU, "u"),
    ] {
        assert_eq!(
            normalized_slint_shortcut_text(key, false, ctrl, false, super_key),
            Some(text)
        );
    }
}

#[test]
fn normalizes_shifted_printable_shortcuts() {
    let (ctrl, super_key) = platform_modifiers();

    assert_eq!(
        normalized_slint_shortcut_text(KeyCode::KeyZ, true, ctrl, false, super_key),
        Some("Z")
    );
    assert_eq!(
        normalized_slint_shortcut_text(KeyCode::Digit1, true, ctrl, false, super_key),
        Some("!")
    );
    assert_eq!(
        normalized_slint_shortcut_text(KeyCode::Slash, true, ctrl, false, super_key),
        Some("?")
    );
}

#[test]
fn skips_shortcuts_without_platform_modifier() {
    assert_eq!(
        normalized_slint_shortcut_text(KeyCode::KeyA, false, false, false, false),
        None
    );

    #[cfg(target_os = "macos")]
    assert_eq!(
        normalized_slint_shortcut_text(KeyCode::KeyA, false, true, false, false),
        None
    );

    #[cfg(not(target_os = "macos"))]
    assert_eq!(
        normalized_slint_shortcut_text(KeyCode::KeyA, false, false, false, true),
        None
    );
}

#[test]
fn skips_alt_and_non_printable_shortcuts() {
    let (ctrl, super_key) = platform_modifiers();

    assert_eq!(
        normalized_slint_shortcut_text(KeyCode::KeyA, false, ctrl, true, super_key),
        None
    );
    assert_eq!(
        normalized_slint_shortcut_text(KeyCode::Escape, false, ctrl, false, super_key),
        None
    );
    assert_eq!(
        normalized_slint_shortcut_text(KeyCode::F1, false, ctrl, false, super_key),
        None
    );
}

#[test]
fn ordinary_click_toggles_the_hit_copy_of_a_named_selection() {
    use patinae_mol::{InstanceGroup, InstanceTable, ObjectInstance, IDENTITY_INSTANCE};
    use patinae_scene::Object;
    let mut app = app_with_atoms([Atom::new("CA", Element::Carbon)]);
    let molecule = app.kernel.session.registry.get_molecule_mut("mol").unwrap();
    molecule.state_mut().instances = Some(InstanceTable {
        groups: vec![InstanceGroup::default()],
        copies: vec![
            ObjectInstance {
                group: 0,
                transform: IDENTITY_INSTANCE
            };
            2
        ],
    });
    let size = (64, 64);
    for command in [
        "select original, instance 1 and model mol",
        "select sele, original",
    ] {
        app.kernel
            .execute_command(command, false, None, size)
            .unwrap();
    }

    // Add the second copy, remove the first, then remove the second.
    for (copy, expected) in [(1, vec![0, 1]), (0, vec![1]), (1, vec![])] {
        let mut hit = atom_hit(0);
        hit.instance = Some(copy);
        app.apply_pick_result(Some(&hit), false);
        let commands = drain_commands(&mut app);
        assert_eq!(commands.len(), 1);
        app.kernel
            .execute_command(&commands[0], false, None, size)
            .unwrap();
        let copies = app.kernel.mutate_viewer(None, size, |viewer| {
            if !viewer.selections().contains("sele") {
                return Vec::new();
            }
            patinae_cmd::commands::selecting::evaluate_atom_anchors(viewer, "%sele")
                .unwrap()
                .into_iter()
                .map(|anchor| anchor.instance.unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(copies, expected, "after clicking copy {}", copy + 1);
    }
}

#[test]
fn click_without_a_renderer_preserves_the_selection() {
    let mut app = app_with_atoms([Atom::new("CA", Element::Carbon)]);
    let viewport = (64, 64);
    app.kernel
        .execute_command("select sele, all", false, None, viewport)
        .unwrap();
    app.process_click(
        PendingClick {
            position: (30.0, 30.0),
            ctrl_or_cmd: false,
        },
        viewport,
    );
    assert!(drain_commands(&mut app).is_empty());
    assert!(app.kernel.session.selections.contains("sele"));
}
