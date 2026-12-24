//! Scene commands: scene (store/recall/delete/list/rename/clear)

use patinae_scene::SceneStoreMask;

use crate::args::{ArgValue, ParsedCommand};
use crate::command::{ArgHint, Command, CommandContext, CommandRegistry, ViewerLike};
use crate::command_help;
use crate::error::{CmdError, CmdResult};

/// Register scene commands
pub fn register(registry: &mut CommandRegistry) {
    registry.register(SceneCommand);
}

// ============================================================================
// scene command
// ============================================================================

struct SceneCommand;

fn scene_mask(args: &ParsedCommand) -> CmdResult<SceneStoreMask> {
    let mut mask = SceneStoreMask::ALL;
    for (pos, name, flag) in [
        (3, "view", SceneStoreMask::VIEW),
        (4, "color", SceneStoreMask::COLOR),
        (5, "rep", SceneStoreMask::REP),
        (6, "frame", SceneStoreMask::FRAME),
    ] {
        let Some(value) = args.arg(pos, name).filter(|v| v.is_some()) else {
            continue;
        };
        let enabled = match value {
            ArgValue::Bool(enabled) => *enabled,
            _ => match value.as_float() {
                Some(0.0) => false,
                Some(1.0) => true,
                _ => {
                    return Err(CmdError::invalid_arg(
                        name,
                        format!("expected 0 or 1, got {value}"),
                    ))
                }
            },
        };
        mask.set(flag, enabled);
    }
    Ok(mask)
}

impl Command for SceneCommand {
    fn name(&self) -> &str {
        "scene"
    }

    command_help! {
        CMD "scene"
        DESCRIPTION [
            "saves and recalls named scenes.",
            "",
            "A scene stores the camera view, object states, colors, representations,",
            "and current movie frame. Flags can limit both storage and recall.",
        ]
        USAGE [
            "scene key [, action [, message [, view [, color [, rep [, frame [, animate ]]]]]]]",
        ]
        REQUIRED [
            { "key", "string", "scene name" },
        ]
        OPTIONAL [
            { "action", "string", "store, recall, delete, clear, list, rename", "recall" },
            { "message", "string", "message to display when recalled", "\"\"" },
            { "view", "0/1", "store/recall view", "1" },
            { "color", "0/1", "store/recall colors", "1" },
            { "rep", "0/1", "store/recall representations", "1" },
            { "frame", "0/1", "store/recall movie position and object states", "1" },
            { "animate", "float", "animation duration in seconds", "0.5" },
        ]
        NOTES("ACTIONS") [
            "store   - save current state as named scene",
            "recall  - recall a named scene (default)",
            "delete  - delete a named scene (use key=\"*\" for all)",
            "clear   - delete all scenes",
            "list    - list all stored scenes",
            "rename  - rename a scene (new_key as third positional arg)",
        ]
        EXAMPLES [
            "scene F1, store         # Store current view as \"F1\"",
            "scene F1                # Recall scene \"F1\"",
            "scene F1, recall        # Same as above",
            "scene F1, recall, color=0  # Keep the current colors",
            "scene F1, delete        # Delete scene \"F1\"",
            "scene *, delete         # Delete all scenes",
            "scene action=clear      # Clear all scenes",
            "scene action=list       # List all scenes",
            "scene F1, rename, F2    # Rename \"F1\" to \"F2\"",
        ]
        SEE ALSO [
            "get_view, set_view, rock, mplay",
        ]
    }

    fn arg_hints(&self) -> &[ArgHint] {
        &[
            ArgHint::None,
            ArgHint::Keywords(&["store", "recall", "delete", "clear", "list", "rename"]),
        ]
    }

    fn execute<'v, 'r>(
        &self,
        ctx: &mut CommandContext<'v, 'r, dyn ViewerLike + 'v>,
        args: &ParsedCommand,
    ) -> CmdResult {
        let key = args.str_arg_or(0, "key", "");
        let action = args.str_arg_or(1, "action", "recall");

        match action.to_lowercase().as_str() {
            "store" | "recall" | "" | "delete" | "rename" if key.is_empty() => {
                return Err(CmdError::missing_argument("key"));
            }
            "store" => {
                let message = args
                    .arg(2, "message")
                    .and_then(ArgValue::to_string_repr)
                    .unwrap_or_default();
                ctx.viewer
                    .scene_store_with_message(key, scene_mask(args)?, message);
                if !ctx.quiet {
                    ctx.print(&format!(" Scene \"{}\" stored.", key));
                }
            }

            "recall" | "" => {
                let animate = args.float_arg_or(7, "animate", 0.5) as f32;
                ctx.viewer
                    .scene_recall_masked(key, scene_mask(args)?, true, animate)
                    .map_err(|e| CmdError::invalid_arg("key", e))?;
                if !ctx.quiet {
                    ctx.print(&format!(" Scene \"{}\" recalled.", key));
                    if let Some(scene) = ctx
                        .viewer
                        .scenes()
                        .get(key)
                        .filter(|s| !s.message.is_empty())
                    {
                        ctx.print_message(crate::OutputMessage::info(&scene.message));
                    }
                }
            }

            "delete" => {
                if key == "*" {
                    ctx.viewer.scene_clear();
                    if !ctx.quiet {
                        ctx.print(" All scenes deleted.");
                    }
                } else if ctx.viewer.scene_delete(key) {
                    if !ctx.quiet {
                        ctx.print(&format!(" Scene \"{}\" deleted.", key));
                    }
                } else {
                    return Err(CmdError::invalid_arg(
                        "key",
                        format!("Scene '{}' not found.", key),
                    ));
                }
            }

            "clear" => {
                ctx.viewer.scene_clear();
                if !ctx.quiet {
                    ctx.print(" All scenes cleared.");
                }
            }

            "list" => {
                let scenes = ctx.viewer.scene_list();
                if scenes.is_empty() {
                    ctx.print(" No scenes stored.");
                } else {
                    ctx.print(&format!(" Scenes: {}", scenes.join(", ")));
                }
            }

            "rename" => {
                let new_key = args
                    .str_arg(2, "new_key")
                    .filter(|key| !key.is_empty())
                    .ok_or_else(|| CmdError::missing_argument("new_key"))?;

                ctx.viewer
                    .scene_rename(key, new_key)
                    .map_err(|e| CmdError::invalid_arg("key", e))?;

                if !ctx.quiet {
                    ctx.print(&format!(" Scene \"{}\" renamed to \"{}\".", key, new_key));
                }
            }

            _ => {
                return Err(CmdError::invalid_arg(
                    "action",
                    format!("Unknown action: '{}'", action),
                ));
            }
        }

        Ok(())
    }
}

#[cfg(test)]
fn scene_viewer<'a>(
    session: &'a mut patinae_scene::Session,
    needs_redraw: &'a mut bool,
) -> patinae_scene::SessionAdapter<'a> {
    patinae_scene::SessionAdapter {
        session,
        render_context: None,
        default_size: (64, 64),
        needs_redraw,
    }
}

#[test]
fn scene_masks_and_message_survive_rename_and_prs() {
    use patinae_mol::{Atom, Element, ObjectMolecule, RepMask};
    use patinae_scene::{MoleculeObject, Session};

    let mut mol = ObjectMolecule::new("mol");
    mol.add_atom(Atom::new("C", Element::Carbon));
    let mut session = Session::new();
    let mut redraw = false;
    let mut viewer = scene_viewer(&mut session, &mut redraw);
    viewer.session.registry.add(MoleculeObject::new(mol));
    let mut executor = crate::CommandExecutor::new();
    for line in [
        "mset 3",
        "frame 2",
        "color red, all",
        "as spheres, all",
        "scene full, store",
        r#"scene step, store, "Step, one", color=0"#,
        "scene step, rename, lesson",
        "frame 1",
        "color blue, all",
        "as sticks, all",
    ] {
        executor.do_(&mut viewer, line).unwrap();
    }
    let count = |v: &dyn ViewerLike, selection: &str| {
        super::selecting::select_with_context(v, selection)
            .unwrap()
            .0
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scene.prs");
    patinae_session::save_prs(viewer.session, &path).unwrap();
    viewer.replace_session(patinae_session::load_prs(&path).unwrap());
    let output = executor
        .do_with_options(&mut viewer, "scene lesson, recall, color=1", false)
        .unwrap();
    assert_eq!(count(&viewer, "color blue"), 1);
    assert_eq!(viewer.movie_current_frame(), 1);
    assert_eq!(
        viewer.objects().get_molecule("mol").unwrap().draw_reps(),
        RepMask::SPHERES
    );
    assert_eq!(
        output
            .messages
            .iter()
            .filter(|m| m.text == "Step, one")
            .count(),
        1
    );
    assert!(executor
        .do_with_options(&mut viewer, "scene lesson", true)
        .unwrap()
        .messages
        .is_empty());

    executor.do_(&mut viewer, "as sticks, all").unwrap();
    executor
        .do_(&mut viewer, "scene full, recall, color=0")
        .unwrap();
    assert_eq!(count(&viewer, "color blue"), 1);
    executor.do_(&mut viewer, "as sticks, all").unwrap();
    executor
        .do_(&mut viewer, "scene full, recall, rep=0")
        .unwrap();
    assert_eq!(count(&viewer, "color red"), 1);
    assert_eq!(
        viewer.objects().get_molecule("mol").unwrap().draw_reps(),
        RepMask::STICKS
    );
    executor.do_(&mut viewer, "scene lesson, store").unwrap();
    assert!(viewer.scenes().get("lesson").unwrap().message.is_empty());
}

#[test]
fn scene_restores_movie_position_and_independent_object_state() {
    use lin_alg::f32::Vec3;
    use patinae_mol::{Atom, CoordSet, Element, ObjectMolecule};
    use patinae_scene::{MoleculeObject, Session};

    let mut mol = ObjectMolecule::new("mol");
    mol.add_atom(Atom::new("C", Element::Carbon));
    for x in [0., 8.] {
        mol.add_coord_set(CoordSet::from_vec3(&[Vec3::new(x, 0., 0.)]));
    }
    let mut session = Session::new();
    let mut redraw = false;
    let mut viewer = scene_viewer(&mut session, &mut redraw);
    viewer.session.registry.add(MoleculeObject::new(mol));
    let mut executor = crate::CommandExecutor::new();
    for line in [
        "mset 1 1 2 1",
        "frame 2",
        "state 2, mol",
        "scene full, store",
        r#"scene partial, store, "", 1, 1, 1, 0"#,
        "frame 1",
    ] {
        executor.do_(&mut viewer, line).unwrap();
    }
    for (line, frame, state) in [
        ("scene partial", 1, 1),
        ("scene full, recall, frame=0", 1, 1),
        ("scene full", 2, 2),
        ("forward", 3, 2),
        ("mview store, 4, scene=full", 3, 2),
        ("frame 4", 4, 1),
    ] {
        executor.do_(&mut viewer, line).unwrap();
        assert_eq!(viewer.movie_current_frame() + 1, frame, "{line}");
        assert_eq!(
            viewer
                .objects()
                .get_molecule("mol")
                .unwrap()
                .display_state()
                + 1,
            state,
            "{line}"
        );
    }
}

#[test]
fn scene_without_view_preserves_animation_and_uses_current_camera_for_mview() {
    let mut session = patinae_scene::Session::new();
    let mut redraw = false;
    let mut viewer = scene_viewer(&mut session, &mut redraw);
    let mut executor = crate::CommandExecutor::new();
    executor.do_(&mut viewer, "mset 3").unwrap();
    viewer.camera_mut().view_mut().origin.x = 2.;
    executor.do_(&mut viewer, "scene full, store").unwrap();
    executor
        .do_(&mut viewer, "scene partial, store, view=0")
        .unwrap();
    let mut target = viewer.camera().current_view();
    target.origin.x = 7.;
    viewer.camera_mut().animate_to(target, 1.);
    for line in [
        "scene partial, recall, animate=0",
        "scene full, recall, view=0, animate=0",
    ] {
        executor.do_(&mut viewer, line).unwrap();
        assert!(viewer.camera().is_animating());
    }
    viewer.camera_mut().update(1.);
    assert_eq!(viewer.camera().current_view().origin.x, 7.);
    executor
        .do_(&mut viewer, "mview store, 2, scene=partial")
        .unwrap();
    executor
        .do_(&mut viewer, "scene full, recall, animate=0")
        .unwrap();
    assert_eq!(viewer.camera().current_view().origin.x, 2.);
    executor.do_(&mut viewer, "frame 2").unwrap();
    assert_eq!(viewer.camera().current_view().origin.x, 7.);
}

#[test]
fn scene_rejects_bad_flags_and_missing_keys_before_mutating() {
    let mut session = patinae_scene::Session::new();
    let mut redraw = false;
    let mut viewer = scene_viewer(&mut session, &mut redraw);
    let mut executor = crate::CommandExecutor::new();
    executor
        .do_(&mut viewer, "scene keep, store, message=original")
        .unwrap();
    *viewer.needs_redraw = false;
    let revision = viewer.session.mutation_revision();
    for line in [
        "scene keep, store, color=2",
        "scene keep, recall, rep=bad",
        "scene keep, recall, view=0.5",
        "scene missing",
    ] {
        let error = executor.do_(&mut viewer, line).unwrap_err();
        assert!(error.is_invalid_argument(), "{line}");
    }
    assert!(executor.do_(&mut viewer, r#"scene "", delete"#).is_err());
    assert_eq!(viewer.session.mutation_revision(), revision);
    assert!(!*viewer.needs_redraw);
    assert_eq!(viewer.scenes().current(), None);
    assert_eq!(viewer.scenes().get("keep").unwrap().message, "original");
}
