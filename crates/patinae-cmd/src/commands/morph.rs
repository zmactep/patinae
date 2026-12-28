//! Create a multi-state molecular object from two scene selections.

use patinae_mol::morph::{morph, Endpoint, Options};
use patinae_scene::MoleculeObject;
use patinae_select::SelectionResult;

use super::selecting;
use crate::args::{ArgValue, ParsedCommand};
use crate::command::{ArgHint, Command, CommandContext, CommandRegistry, ViewerLike};
use crate::command_help;
use crate::error::{CmdError, CmdResult};
pub(super) fn register(registry: &mut CommandRegistry) {
    registry.register(Morph);
}

struct Morph;

impl Command for Morph {
    fn name(&self) -> &str {
        "morph"
    }

    fn arg_hints(&self) -> &[ArgHint] {
        &[ArgHint::None, ArgHint::Selection, ArgHint::Selection]
    }

    command_help! {
        CMD "morph"
        DESCRIPTION [
            "creates a new molecular object with steps + 2 coordinate states.",
            "The source supplies atoms and bonds. Matched atoms reach target positions in scene coordinates.",
            "All requires a bijection. Backbone matches N/CA/C/O. CA transfers the source residues using CA guides.",
            "Auto uses internal rotations for matched groups. Cartesian linearly interpolates matched atom positions.",
            "Use loop to close a peptide segment at the immediately adjacent flanking residues in every state.",
        ]
        REQUIRED [
            { "name", "string", "new object name" },
            { "source", "selection", "atoms to copy into the output" },
            { "target", "selection", "target conformation" },
            { "steps", "integer", "number of intermediate states, including zero" },
        ]
        OPTIONAL [
            { "anchors", "all|backbone|CA", "atom correspondence", "all" },
            { "interpolation", "auto|internal|cartesian", "interpolation method", "auto" },
            { "source_state", "integer", "one-based source coordinate state", "displayed" },
            { "target_state", "integer", "one-based target coordinate state", "displayed" },
            { "pairs", "string", "1-based positions, e.g. '1:3+2:1+3:2', or residue_order for equal-length chains in backbone/CA mode", "" },
            { "loop", "selection", "mobile source residues between the two flanks", "" },
            { "flanks", "fixed|moving", "flank behavior for loop closure", "fixed" },
        ]
        EXAMPLES [
            "morph rotamer, prot, prot, steps=30, source_state=1, target_state=2",
            "morph domain, VHH, VH, steps=30, anchors=backbone",
            "morph poses, ligA, ligB, steps=12",
            "morph closed, chainA, chainB, steps=30, loop=(chainA and resi 95-102)",
        ]
    }

    fn execute<'v, 'r>(
        &self,
        ctx: &mut CommandContext<'v, 'r, dyn ViewerLike + 'v>,
        args: &ParsedCommand,
    ) -> CmdResult {
        let mut call = Call::parse(args)?;
        let name = call.name;
        if ctx.viewer.objects().contains(name) || ctx.viewer.selections().contains(name) {
            return Err(CmdError::invalid_arg(
                "name",
                format!("'{name}' already exists"),
            ));
        }
        let source = Selection::read(ctx.viewer, call.source, call.source_state)?;
        let target = Selection::read(ctx.viewer, call.target, call.target_state)?;
        call.options.mobile = call
            .mobile
            .map(|expr| {
                let selected = Selection::read(ctx.viewer, expr, call.source_state)?;
                if !std::ptr::eq(selected.object, source.object) || selected.copy != source.copy {
                    return Err(CmdError::invalid_arg(
                        "loop",
                        "select mobile residues in the source object and copy",
                    ));
                }
                Ok(selected.atoms.indices().collect())
            })
            .transpose()?;
        let reps = source.object.visible_reps();
        let closure = if call.mobile.is_some() {
            " + peptide closure"
        } else {
            ""
        };
        let result = morph(
            source.endpoint(call.source_state)?,
            target.endpoint(call.target_state)?,
            call.options,
        )
        .map_err(CmdError::execution)?;
        let mol = result.molecule;
        if !ctx.quiet {
            ctx.print(&format!(
                " Created {name}: {} states, {} pairs, {} carried atoms, {}{closure}",
                mol.state_count(),
                result.matched,
                mol.atom_count() - result.matched,
                result.method
            ));
            for gap in result.gaps {
                ctx.print(&gap);
            }
        }
        let mut object = MoleculeObject::from_raw_with_name(mol, name);
        object.set_visible_reps(reps);
        ctx.viewer.insert_object(Box::new(object));
        ctx.viewer.update_movie_state_count();
        ctx.viewer.request_redraw();
        Ok(())
    }
}

struct Selection<'a> {
    object: &'a MoleculeObject,
    copy: Option<u32>,
    atoms: SelectionResult,
}

impl<'a> Selection<'a> {
    fn read(viewer: &'a dyn ViewerLike, expr: &str, state: Option<usize>) -> CmdResult<Self> {
        let mut rows = selecting::query(viewer, expr, state)?
            .into_rows()
            .filter(|(_, _, atoms)| atoms.any());
        let (name, copy, atoms) = rows
            .next()
            .ok_or_else(|| CmdError::selection(format!("no atoms match '{expr}'")))?;
        if rows.next().is_some() {
            return Err(CmdError::selection(format!(
                "'{expr}' spans multiple objects or assembly copies"
            )));
        }
        let object = viewer
            .objects()
            .get_molecule(name)
            .ok_or_else(|| CmdError::object_not_found(name))?;
        Ok(Self {
            object,
            copy,
            atoms,
        })
    }

    fn endpoint(self, state: Option<usize>) -> CmdResult<Endpoint<'a>> {
        let mol = self.object.molecule();
        let state = state.unwrap_or_else(|| self.object.display_state());
        if state >= mol.state_count() {
            return Err(CmdError::execution(format!(
                "object '{}' has no state {}",
                mol.name,
                state + 1
            )));
        }
        let indices: Vec<_> = self.atoms.indices().collect();
        let coords = indices
            .iter()
            .map(|&i| {
                self.object
                    .instance_world_coord_at(i, self.copy, state)
                    .ok_or_else(|| {
                        CmdError::execution(format!(
                            "missing coordinate for '{}' atom {} in state {}",
                            mol.name,
                            i.as_usize() + 1,
                            state + 1
                        ))
                    })
            })
            .collect::<CmdResult<_>>()?;
        Endpoint::new(mol, indices, coords).map_err(CmdError::execution)
    }
}

#[derive(Default)]
struct Call<'a> {
    name: &'a str,
    source: &'a str,
    target: &'a str,
    source_state: Option<usize>,
    target_state: Option<usize>,
    mobile: Option<&'a str>,
    options: Options,
}

impl<'a> Call<'a> {
    fn parse(args: &'a ParsedCommand) -> CmdResult<Self> {
        const NAMES: [&str; 11] = [
            "name",
            "source",
            "target",
            "steps",
            "anchors",
            "interpolation",
            "source_state",
            "target_state",
            "pairs",
            "loop",
            "flanks",
        ];
        let mut call = Self::default();
        let mut seen = std::collections::HashSet::new();
        let mut positions = NAMES.into_iter();
        for (key, value) in &args.args {
            let name = match key {
                Some(key) => key.as_str(),
                None => positions
                    .next()
                    .ok_or_else(|| CmdError::execution("extra morph argument"))?,
            };
            if !seen.insert(name) {
                return Err(CmdError::invalid_arg(name, "duplicate argument"));
            }
            let text = || {
                value
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| {
                        CmdError::invalid_arg(name, "expected a nonempty string or selection")
                    })
            };
            let count = || {
                match value {
                    ArgValue::Int(n) => usize::try_from(*n).ok(),
                    ArgValue::String(s) => s.parse::<usize>().ok(),
                    _ => None,
                }
                .ok_or_else(|| CmdError::invalid_arg(name, "expected a nonnegative integer"))
            };
            let state = || {
                count()?
                    .checked_sub(1)
                    .ok_or_else(|| CmdError::invalid_arg(name, "state numbers start at 1"))
            };
            match name {
                "name" => call.name = text()?,
                "source" => call.source = text()?,
                "target" => call.target = text()?,
                "steps" => call.options.steps = count()?,
                "source_state" => call.source_state = Some(state()?),
                "target_state" => call.target_state = Some(state()?),
                "loop" => call.mobile = Some(text()?),
                "anchors" => call.options.anchors = parse(text()?, name)?,
                "interpolation" => call.options.interpolation = parse(text()?, name)?,
                "pairs" => call.options.pairs = parse(text()?, name)?,
                "flanks" => {
                    call.options.moving_flanks = match text()? {
                        "fixed" => false,
                        "moving" => true,
                        _ => return Err(CmdError::invalid_arg(name, "expected fixed or moving")),
                    }
                }
                _ => return Err(CmdError::invalid_arg(name, "unknown morph option")),
            }
        }
        for name in &NAMES[..4] {
            if !seen.contains(name) {
                return Err(CmdError::missing_argument(*name));
            }
        }
        if seen.contains("flanks") && call.mobile.is_none() {
            return Err(CmdError::invalid_arg("flanks", "requires loop selection"));
        }
        Ok(call)
    }
}

fn parse<T: std::str::FromStr>(value: &str, name: &str) -> CmdResult<T>
where
    T::Err: std::fmt::Display,
{
    value
        .parse::<T>()
        .map_err(|err| CmdError::invalid_arg(name, err.to_string()))
}

#[cfg(test)]
mod tests {
    use crate::{CmdResult, CommandExecutor};
    use lin_alg::f32::Vec3;
    use patinae_mol::{Atom, AtomIndex, BondOrder, CoordSet, Element, ObjectMolecule};
    use patinae_scene::{MoleculeObject, Object, Session, SessionAdapter};

    pub(super) fn run(s: &mut Session, line: &str) -> CmdResult {
        let mut viewer = SessionAdapter {
            session: s,
            render_context: None,
            default_size: (800, 600),
            needs_redraw: &mut false,
        };
        CommandExecutor::new().do_(&mut viewer, line)
    }

    pub(super) fn ligand(name: &str, names: [&str; 2]) -> MoleculeObject {
        let mut mol = ObjectMolecule::new(name);
        let [a, b] = names.map(|n| mol.add_atom(Atom::new(n, Element::Carbon)));
        mol.add_bond(a, b, BondOrder::Single).unwrap();
        for x in [[8., 1.], [0., 9.]] {
            mol.add_coord_set(CoordSet::from_vec3(&x.map(|x| Vec3::new(x, 0., 0.))));
        }
        MoleculeObject::new(mol)
    }

    #[test]
    fn selected_states_and_world_coordinates_survive_prs() {
        let mut s = Session::new();
        let mut object = ligand("mol", ["C1", "C2"]);
        object.state_mut().transform.data[13] = 12.;
        s.registry.add(object);
        run(&mut s, "label mol, name").unwrap();
        run(&mut s, "select chosen, (label C1 and x > 4)").unwrap();
        run(&mut s, "select nested, chosen").unwrap();
        s.import_selections([("unrelated".into(), "missing_object".into(), true)]);
        s.registry
            .get_molecule_mut("mol")
            .unwrap()
            .set_display_state(1);
        run(
            &mut s,
            "morph trajectory, nested, (mol and x < 4), source_state=1, steps=1",
        )
        .unwrap();
        assert_eq!(s.registry.get_molecule("mol").unwrap().display_state(), 1);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("morph.prs");
        patinae_session::save_prs(&s, &file).unwrap();
        let mut restored = patinae_session::load_prs(&file).unwrap();
        run(&mut restored, "frame 2").unwrap();
        let out = restored.registry.get_molecule("trajectory").unwrap();
        assert_eq!(restored.movie.effective_frame_count(), 3);
        assert_eq!(out.display_state(), 1);
        assert_eq!(out.molecule().atom_count(), 1);
        assert_eq!(out.molecule().atoms_slice()[0].name.as_ref(), "C1");
        for (frame, x) in [8., 4., 0.].into_iter().enumerate() {
            assert_eq!(
                out.instance_world_coord_at(AtomIndex(0), None, frame),
                Some(Vec3::new(x, 12., 0.))
            );
        }
    }

    #[test]
    fn invalid_calls_leave_the_scene_intact() {
        let mut s = Session::new();
        s.registry.add(ligand("molA", ["A", "B"]));
        s.registry.add(ligand("molB", ["X", "Y"]));
        for args in [
            "molA, molB, 2",
            "molA, molB, -1",
            "molA, molA, 0, source_state=3",
            "molA, (molA and name A), 0",
            "all, molB, 0",
            "molA, molB, 0, pairs=1:2+2:2",
            "molA, molA, 3, steps=2",
            "molA, molA, 1, unknown=1",
            "molA, molA, 1, flanks=fixed",
        ] {
            assert!(
                run(&mut s, &format!("morph out, {args}")).is_err(),
                "{args}"
            );
            assert!(s.registry.get_molecule("out").is_none());
        }
        run(&mut s, "morph out, molA, molB, steps=1, pairs=1:2+2:1").unwrap();
        assert!(run(&mut s, "morph out, molA, molA, 0").is_err());
        let out = s.registry.get_molecule("out").unwrap().molecule();
        assert_eq!(out.state_count(), 3);
        assert_eq!(out.bond_count(), 1);
        assert_eq!(out.get_coord(AtomIndex(0), 2), Some(Vec3::new(1., 0., 0.)));
    }
}

#[test]
fn morph_rejects_multiple_copies_of_one_source() {
    use patinae_mol::{InstanceGroup, InstanceTable, ObjectInstance, IDENTITY_INSTANCE};
    use patinae_scene::{Object, Session};

    let mut s = Session::new();
    let mut mol = tests::ligand("mol", ["C1", "C2"]);
    mol.state_mut().instances = Some(InstanceTable {
        groups: vec![InstanceGroup::default()],
        copies: vec![
            ObjectInstance {
                group: 0,
                transform: IDENTITY_INSTANCE
            };
            2
        ],
    });
    s.registry.add(mol);
    let error = tests::run(&mut s, "morph out, mol, (mol and instance 1), 1").unwrap_err();
    assert!(error.to_string().contains("spans multiple"), "{error}");
    assert!(!s.registry.contains("out"));
}

#[test]
fn explicit_state_keeps_named_source_and_target_frozen_unlike_raw_x() {
    use lin_alg::f32::Vec3;
    use patinae_mol::AtomIndex;
    use patinae_scene::Session;

    let mut s = Session::new();
    // State 1: C1@8, C2@1. State 2: C1@0, C2@9.
    s.registry.add(tests::ligand("mol", ["C1", "C2"]));
    tests::run(&mut s, "select chosen, (mol and x > 4)").unwrap();
    tests::run(&mut s, "select nested, chosen").unwrap();
    tests::run(&mut s, "state 2, mol").unwrap();

    // Named source/target and nested refs stay frozen on C1 under explicit state=2
    // (matching implicit state=2), while raw x > 4 evaluates in the requested state.
    let (raw, s2t2, s2t1, s1t2) = (
        "(mol and x > 4)",
        "source_state=2, target_state=2, ",
        "source_state=2, target_state=1, ",
        "source_state=1, target_state=2, ",
    );
    for (name, src, tgt, states, atom, xs) in [
        ("src_impl", "nested", raw, "", "C1", [0., 4.5, 9.]),
        ("src_expl", "nested", raw, s2t2, "C1", [0., 4.5, 9.]),
        ("src_raw1", "chosen", raw, s2t1, "C1", [0., 4., 8.]),
        ("tgt_impl", raw, "nested", "", "C2", [9., 4.5, 0.]),
        ("tgt_expl", raw, "nested", s2t2, "C2", [9., 4.5, 0.]),
        ("tgt_raw1", raw, "chosen", s1t2, "C1", [8., 4., 0.]),
    ] {
        let cmd = format!("morph {name}, {src}, {tgt}, {states}steps=1, pairs=1:1");
        tests::run(&mut s, &cmd).unwrap();
        let out = s.registry.get_molecule(name).unwrap();
        assert_eq!(out.molecule().atom_count(), 1, "{name}");
        assert_eq!(
            out.molecule().atoms_slice()[0].name.as_ref(),
            atom,
            "{name}"
        );
        for (frame, x) in xs.into_iter().enumerate() {
            assert_eq!(
                out.instance_world_coord_at(AtomIndex(0), None, frame),
                Some(Vec3::new(x, 0., 0.)),
                "{name} frame {frame}"
            );
        }
    }
}

#[test]
fn explicit_state_reads_static_neighbors_but_endpoints_stay_strict() {
    use lin_alg::f32::Vec3;
    use patinae_mol::{Atom, CoordSet, Element, ObjectMolecule};
    use patinae_scene::{MoleculeObject, Session};

    let mut s = Session::new();
    // State 2 of `traj`: C1@0, C2@9. The static `lig` has one state at x=1.
    s.registry.add(tests::ligand("traj", ["C1", "C2"]));
    let mut lig = ObjectMolecule::new("lig");
    lig.add_atom(Atom::new("C9", Element::Carbon));
    lig.add_coord_set(CoordSet::from_vec3(&[Vec3::new(1., 0., 0.)]));
    s.registry.add(MoleculeObject::new(lig));

    let near = "(traj within 3 of lig)";
    tests::run(
        &mut s,
        &format!("morph m, {near}, {near}, source_state=2, target_state=2, steps=1"),
    )
    .unwrap();
    let out = s.registry.get_molecule("m").unwrap().molecule();
    assert_eq!(out.atoms_slice()[0].name.as_ref(), "C1");

    let error = tests::run(&mut s, "morph n, lig, lig, source_state=2, steps=1").unwrap_err();
    assert!(error.to_string().contains("no state 2"), "{error}");
}
