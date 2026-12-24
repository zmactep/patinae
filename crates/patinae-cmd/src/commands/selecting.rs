//! Selection commands: select, deselect, indicate

use crate::args::ParsedCommand;
use crate::command::{Command, CommandContext, CommandRegistry, ViewerLike};
use crate::command_help;
use crate::error::{CmdError, CmdResult};
use crate::ArgHint;

use patinae_scene::{Object, RecentAtomAliases};
use patinae_select::{SelectionOptions, SelectionResult};

/// Build a `select sele, ...` command that adds to, removes from,
/// or creates the `sele` selection.
///
/// Returns `None` when `exclude=true` but no `sele` exists yet (nothing to exclude from).
pub fn build_sele_command(expr: &str, exclude: bool, has_sele: bool) -> Option<String> {
    if exclude {
        has_sele.then(|| format!("select sele, sele and not ({expr})"))
    } else if has_sele {
        Some(format!("select sele, sele or ({expr})"))
    } else {
        Some(format!("select sele, {expr}"))
    }
}

/// Register selection commands
pub fn register(registry: &mut CommandRegistry) {
    registry.register(SelectCommand);
    registry.register(DeselectCommand);
    registry.register(IndicateCommand);
}

// ============================================================================
// Selection evaluation helper
// ============================================================================

/// Evaluate a selection expression with support for named selections from the viewer.
///
/// This function:
/// 1. Gathers all molecules from the viewer's object registry
/// 2. Builds an EvalContext with all molecules
/// 3. Pre-evaluates stored named selections and adds them to the context
/// 4. Evaluates the target selection
/// 5. Returns the total count and a mapping of object name to SelectionResult
///
/// # Arguments
/// * `viewer` - The viewer providing objects and named selections
/// * `selection` - The selection expression to evaluate
///
/// # Returns
/// * Total atom count across all objects
/// * A vector of (object_name, SelectionResult) pairs
pub fn select_with_context(
    viewer: &dyn ViewerLike,
    selection: &str,
) -> CmdResult<(usize, Vec<(String, SelectionResult)>)> {
    let selected = project_selection(viewer, selection)?;
    Ok((selected.count, selected.results))
}

struct EvaluatedSelection<'a> {
    count: usize,
    results: Vec<(String, SelectionResult)>,
    aliases: RecentAtomAliases<'a>,
}

fn project_selection<'a>(
    viewer: &'a dyn ViewerLike,
    selection: &str,
) -> CmdResult<EvaluatedSelection<'a>> {
    let mut results: Vec<(String, SelectionResult)> = Vec::new();
    let aliases =
        visit_selected_instances_at_state(viewer, selection, None, |name, _, _, atoms| {
            // Copies are emitted consecutively for each object. Project only after
            // each copy's Boolean expression and membership have been resolved.
            if let Some((_, projected)) =
                results.last_mut().filter(|(previous, _)| previous == name)
            {
                projected.union_with(&atoms);
            } else {
                results.push((name.to_owned(), atoms));
            }
        })?;
    let count = results.iter().map(|(_, atoms)| atoms.count()).sum();
    Ok(EvaluatedSelection {
        count,
        results,
        aliases,
    })
}

/// Visit source-indexed selections while retaining copy identity.
///
/// This is the shared evaluation path for source styling, geometry, and
/// persistent anchors. Only the current copy's bitset is retained by evaluation.
/// Consumers must finish validation before applying scene mutations.
pub(crate) fn visit_selected_instances(
    viewer: &dyn ViewerLike,
    selection: &str,
    visit: impl FnMut(&str, &patinae_scene::MoleculeObject, Option<u32>, SelectionResult),
) -> CmdResult {
    visit_selected_instances_at_state(viewer, selection, None, visit).map(|_| ())
}

/// Evaluate at an explicit coordinate state without changing the displayed frame.
pub(crate) fn visit_selected_instances_at_state<'a>(
    viewer: &'a dyn ViewerLike,
    selection: &str,
    state: Option<usize>,
    mut visit: impl FnMut(&str, &patinae_scene::MoleculeObject, Option<u32>, SelectionResult),
) -> CmdResult<RecentAtomAliases<'a>> {
    let mut recent = RecentAtomAliases::new(viewer.session());
    // Gather all molecules from the registry
    let object_names: Vec<String> = viewer.objects().names().map(|s| s.to_string()).collect();

    // Parse the selection expression upfront (validates syntax even with no molecules)
    let parsed_expr = match patinae_select::parse(selection) {
        Ok(expr) => expr,
        Err(parse_err) => {
            // If parsing fails and the input contains wildcard characters,
            // try to interpret it as an object/selection name pattern
            if selection.contains('*') || selection.contains('?') {
                let (_, sources) = evaluate_wildcard_pattern(viewer, selection, &object_names)?;
                for (name, atoms) in sources {
                    let Some(object) = viewer.objects().get_molecule(&name) else {
                        continue;
                    };
                    if let Some(table) = &object.state().instances {
                        for copy in 0..table.copies.len() {
                            visit(
                                &name,
                                object,
                                Some(copy as u32),
                                restrict_to_copy(&atoms, table, copy as u32),
                            );
                        }
                        if table.copies.is_empty() {
                            visit(
                                &name,
                                object,
                                None,
                                SelectionResult::none(atoms.atom_count()),
                            );
                        }
                    } else {
                        visit(&name, object, None, atoms);
                    }
                }
                return Ok(recent);
            }
            return Err(CmdError::invalid_arg(
                "selection",
                format!("parse error: {:?}", parse_err),
            ));
        }
    };

    // Only refresh names reachable from this expression in the requested state.
    let mut named = Vec::new();
    let mut visited = ahash::AHashSet::new();
    let references = parsed_expr.selection_references();
    let mut pending: Vec<_> = references.iter().map(|name| (*name).to_owned()).collect();
    while let Some(name) = pending.pop() {
        if !visited.insert(name.clone()) {
            continue;
        }
        if recent.bind(&name).map_err(CmdError::selection)? {
            continue;
        }
        if let Some(entry) = viewer.selections().get(&name) {
            if let Ok(ast) = patinae_select::parse(&entry.expression) {
                pending.extend(ast.selection_references().into_iter().map(str::to_owned));
                named.push((name, ast));
            }
        } else if !viewer.objects().contains(&name) && references.contains(&name.as_str()) {
            return Err(CmdError::invalid_arg(
                "selection",
                format!("'{}' is not a known selection or object name", name),
            ));
        }
    }

    if object_names.is_empty() {
        return Ok(recent);
    }

    let labels_by_source =
        if parsed_expr.uses_atom_labels() || named.iter().any(|(_, ast)| ast.uses_atom_labels()) {
            let mut labels =
                ahash::AHashMap::<&str, Vec<(patinae_mol::AtomIndex, Option<u32>, &str)>>::new();
            for label_name in viewer.objects().names() {
                let Some(label_object) = viewer.objects().get_label(label_name) else {
                    continue;
                };
                for entity in label_object.entities() {
                    let anchor = entity.anchor();
                    if !anchor.is_orphaned() {
                        labels.entry(&anchor.object_name).or_default().push((
                            anchor.atom_index,
                            anchor.instance,
                            entity.text(),
                        ));
                    }
                }
            }
            labels
        } else {
            ahash::AHashMap::new()
        };

    let options = SelectionOptions {
        ignore_case: viewer.settings().behavior.ignore_case,
        ignore_case_chain: viewer.settings().behavior.ignore_case_chain,
    };

    for obj_name in &object_names {
        let Some(mol_obj) = viewer.objects().get_molecule(obj_name) else {
            continue;
        };
        let mol = mol_obj.molecule();

        // Evaluate copy identity and Boolean algebra before projecting to the
        // source style table. Projection cannot commute with NOT or difference.
        let table = mol_obj.state().instances.as_ref();
        let copies: Vec<Option<u32>> = table.map_or_else(
            || vec![None],
            |table| {
                (0..table.copies.len())
                    .map(|copy| Some(copy as u32))
                    .collect()
            },
        );
        if copies.is_empty() {
            // Keep the empty source result without inventing a displayed copy.
            visit(
                obj_name,
                mol_obj,
                None,
                SelectionResult::none(mol.atom_count()),
            );
        }
        for instance in copies {
            let mut ctx = viewer.selections().build_eval_context(
                mol,
                state.unwrap_or_else(|| mol_obj.display_state()),
                obj_name,
                &object_names,
                options,
                viewer.named_palette(),
            );
            ctx.instances = table;
            ctx.active_instance = instance;
            recent.add_to_context(&mut ctx, obj_name);
            if let Some(labels) = labels_by_source.get(obj_name.as_str()) {
                for &(atom_index, copy, text) in labels {
                    if copy == instance && mol.get_atom(atom_index).is_some() {
                        ctx.add_atom_label(atom_index.as_usize(), text);
                    }
                }
            }
            ctx.resolve_named_expressions_with_inputs(&named, state.is_some(), |name| {
                recent.is_bound(name)
            })
            .map_err(|error| CmdError::selection(error.to_string()))?;
            let selected = match patinae_select::evaluate(&parsed_expr, &ctx) {
                Ok(result) => result,
                Err(error) => {
                    log::debug!("Selection evaluation error for {}: {:?}", obj_name, error);
                    SelectionResult::none(mol.atom_count())
                }
            };
            let selected = match (table, instance) {
                (Some(table), Some(copy)) => restrict_to_copy(&selected, table, copy),
                _ => selected,
            };
            visit(obj_name, mol_obj, instance, selected);
        }
    }

    Ok(recent)
}

/// Clip a source-indexed result to the atoms actually present in a copy.
fn restrict_to_copy(
    atoms: &SelectionResult,
    table: &patinae_mol::InstanceTable,
    copy: u32,
) -> SelectionResult {
    SelectionResult::from_indices(
        atoms.atom_count(),
        atoms
            .indices()
            .filter(|atom| table.contains(copy, atom.0, atoms.atom_count())),
    )
}

/// Evaluate a wildcard pattern against object names and named selections.
///
/// When a selection expression fails to parse but contains `*` or `?`,
/// this function matches the pattern against object and named selection
/// names, returning all atoms from matching objects and the union of
/// cached results from matching named selections.
fn evaluate_wildcard_pattern(
    viewer: &dyn ViewerLike,
    pattern: &str,
    object_names: &[String],
) -> CmdResult<(usize, Vec<(String, SelectionResult)>)> {
    let matching_objects: Vec<&str> = viewer.objects().matching(pattern);
    let matching_selections: Vec<&str> = viewer.selections().matching(pattern);

    if matching_objects.is_empty() && matching_selections.is_empty() {
        return Err(CmdError::selection(format!(
            "No objects or selections matching pattern '{}'",
            pattern
        )));
    }

    let mut total_count = 0;
    let mut results: Vec<(String, SelectionResult)> = Vec::new();

    for obj_name in object_names {
        let Some(mol_obj) = viewer.objects().get_molecule(obj_name) else {
            continue;
        };
        let atom_count = mol_obj.molecule().atom_count();

        // Select all atoms if this object matches the pattern
        let mut combined = if matching_objects.iter().any(|&m| m == obj_name) {
            SelectionResult::all(atom_count)
        } else {
            SelectionResult::none(atom_count)
        };

        // Union with cached results from matching named selections
        for &sel_name in &matching_selections {
            if let Some(entry) = viewer.selections().get(sel_name) {
                if let Some(cached) = entry.cached_results.get(obj_name) {
                    if cached.atom_count() == atom_count {
                        combined.union_with(cached);
                    }
                }
            }
        }

        if combined.any() {
            total_count += combined.count();
            results.push((obj_name.clone(), combined));
        }
    }

    Ok((total_count, results))
}

/// Evaluate a selection expression and return results per object.
///
/// This is a convenience wrapper that evaluates a selection and returns
/// a mapping from object names to their selection results.
///
/// # Arguments
/// * `viewer` - The viewer providing objects and named selections
/// * `selection` - The selection expression to evaluate
///
/// # Returns
/// * A vector of (object_name, SelectionResult) pairs for objects with matches
pub fn evaluate_selection(
    viewer: &dyn ViewerLike,
    selection: &str,
) -> CmdResult<Vec<(String, SelectionResult)>> {
    let (_, results) = select_with_context(viewer, selection)?;
    Ok(results)
}

// ============================================================================
// select command
// ============================================================================

struct SelectCommand;

impl Command for SelectCommand {
    fn name(&self) -> &str {
        "select"
    }

    fn arg_hints(&self) -> &[ArgHint] {
        &[ArgHint::None, ArgHint::Selection]
    }

    command_help! {
        CMD "select"
        DESCRIPTION [
            "creates a named selection of atoms.",
        ]
        REQUIRED [
            { "name", "string", "selection name" },
            { "selection", "string", "selection expression" },
        ]
        OPTIONAL [
            { "enable", "0/1", "enable the selection", "1" },
            { "quiet", "0/1", "suppress feedback", "0" },
            { "merge", "0/1", "merge with existing selection", "0" },
            { "state", "integer", "state for selection (-1 = all)", "-1" },
        ]
        EXAMPLES [
            "select backbone, name C+CA+N+O",
            "select chain_A, chain A",
            "select active_site, byres (organic around 4)",
        ]
    }

    fn execute<'v, 'r>(
        &self,
        ctx: &mut CommandContext<'v, 'r, dyn ViewerLike + 'v>,
        args: &ParsedCommand,
    ) -> CmdResult {
        let name = args
            .str_arg(0, "name")
            .ok_or_else(|| CmdError::missing_argument("name".to_string()))?;

        let selection = args
            .str_arg(1, "selection")
            .ok_or_else(|| CmdError::missing_argument("selection".to_string()))?;

        // Store a self-contained expression that can be replayed after loading a session.
        let expanded = if let Some(old_expr) = ctx.viewer.session().referenced_selection(name) {
            patinae_select::redefine_selection(name, old_expr, selection)
                .unwrap_or_else(|_| selection.to_owned())
        } else {
            selection.to_string()
        };

        let EvaluatedSelection {
            count: total_count,
            results,
            aliases,
        } = project_selection(ctx.viewer, &expanded)?;

        if total_count == 0 {
            // Remove empty selections instead of keeping them around
            ctx.viewer.remove_selection(name);
            if !ctx.quiet {
                ctx.print(&format!(
                    " Selector: selection \"{}\" defined with 0 atoms.",
                    name
                ));
            }
        } else {
            let expanded = aliases
                .freeze(expanded)
                .map_err(|error| CmdError::selection(error.to_string()))?;
            ctx.viewer
                .define_selection_with_results(name, &expanded, results);

            // Ensure the selection is visible (show indicators)
            ctx.viewer.set_selection_visible(name, true);

            if !ctx.quiet {
                ctx.print(&format!(
                    " Selector: selection \"{}\" defined with {} atoms.",
                    name, total_count
                ));
            }
        }

        Ok(())
    }
}

// ============================================================================
// deselect command
// ============================================================================

struct DeselectCommand;

impl Command for DeselectCommand {
    fn name(&self) -> &str {
        "deselect"
    }

    fn arg_hints(&self) -> &[ArgHint] {
        &[ArgHint::NamedSelection]
    }

    command_help! {
        CMD "deselect"
        DESCRIPTION [
            "removes a named selection or clears all selections.",
        ]
        REQUIRED []
        OPTIONAL [
            { "selection", "string", "name of selection to remove", "all selections" },
        ]
        EXAMPLES [
            "deselect chainA",
            "deselect",
        ]
    }

    fn execute<'v, 'r>(
        &self,
        ctx: &mut CommandContext<'v, 'r, dyn ViewerLike + 'v>,
        args: &ParsedCommand,
    ) -> CmdResult {
        // Get optional selection name
        let name = args.str_arg(0, "selection");

        if let Some(name) = name {
            // Remove specific selection
            let existed = ctx.viewer.remove_selection(name);
            if !ctx.quiet {
                if existed {
                    ctx.print(&format!(" Selection \"{}\" deleted.", name));
                } else {
                    ctx.print_error(&format!(" Selection \"{}\" not found.", name));
                }
            }
        } else {
            // Remove all selections
            let names = ctx.viewer.selection_names();
            let count = names.len();
            for name in names {
                ctx.viewer.remove_selection(&name);
            }
            if !ctx.quiet {
                if count > 0 {
                    ctx.print(&format!(" {} selection(s) cleared.", count));
                } else {
                    ctx.print(" No selections to clear.");
                }
            }
        }

        Ok(())
    }
}

// ============================================================================
// indicate command
// ============================================================================

struct IndicateCommand;

impl Command for IndicateCommand {
    fn name(&self) -> &str {
        "indicate"
    }

    command_help! {
        CMD "indicate"
        DESCRIPTION [
            "shows a visual indicator (pink/magenta dots) for the specified",
            "selection in the 3D viewport. This helps visualize which atoms are",
            "currently selected.",
        ]
        REQUIRED []
        OPTIONAL [
            { "selection", "string", "selection to indicate", "sele" } => [
                "Use \"none\" or empty to clear the indication.",
            ],
        ]
        EXAMPLES [
            "indicate chain A",
            "indicate organic",
            "indicate sele",
            "indicate none",
        ]
    }

    fn arg_hints(&self) -> &[ArgHint] {
        &[ArgHint::Selection]
    }

    fn execute<'v, 'r>(
        &self,
        ctx: &mut CommandContext<'v, 'r, dyn ViewerLike + 'v>,
        args: &ParsedCommand,
    ) -> CmdResult {
        let selection = args.str_arg(0, "selection");

        match selection {
            Some("none") | Some("") => {
                // Clear indication when "none" or empty is specified
                ctx.viewer.clear_indication();
                if !ctx.quiet {
                    ctx.print(" Indication cleared.");
                }
            }
            None => {
                // No arguments - default to "sele"
                let sel = "sele";

                // Check if "sele" is a named selection that exists
                if ctx.viewer.get_selection(sel).is_some() {
                    // Make the existing selection visible
                    ctx.viewer.set_selection_visible(sel, true);
                    let (count, _) = select_with_context(ctx.viewer, sel)?;
                    if !ctx.quiet {
                        ctx.print(&format!(" Indicating \"{}\" ({} atoms)", sel, count));
                    }
                } else {
                    // "sele" doesn't exist - create it with "all" as default
                    let (count, results) = select_with_context(ctx.viewer, "all")?;
                    ctx.viewer
                        .define_selection_with_results(sel, "all", results);
                    ctx.viewer.set_selection_visible(sel, true);
                    if !ctx.quiet {
                        ctx.print(&format!(" Indicating \"{}\" ({} atoms)", sel, count));
                    }
                }
            }
            Some(sel) => {
                if ctx.viewer.session().referenced_selection(sel).is_some() {
                    // Make the existing selection visible
                    ctx.viewer.set_selection_visible(sel, true);
                    let (count, _) = select_with_context(ctx.viewer, sel)?;
                    if !ctx.quiet {
                        ctx.print(&format!(" Indicating \"{}\" ({} atoms)", sel, count));
                    }
                } else {
                    // It's a selection expression - create/update "indicate" selection
                    let EvaluatedSelection {
                        count,
                        results,
                        aliases,
                    } = project_selection(ctx.viewer, sel)?;
                    let stored = aliases
                        .freeze(sel.to_owned())
                        .map_err(|error| CmdError::selection(error.to_string()))?;
                    ctx.viewer
                        .define_selection_with_results("indicate", &stored, results);
                    ctx.viewer.set_selection_visible("indicate", true);
                    if !ctx.quiet {
                        ctx.print(&format!(" Indicating \"{}\" ({} atoms)", sel, count));
                    }
                }
            }
        }

        Ok(())
    }
}

/// Resolves geometric operands while retaining assembly copy identities.
///
/// # Errors
/// Returns selection errors before any scene changes are made.
pub fn evaluate_atom_anchors(
    viewer: &dyn ViewerLike,
    selection: &str,
) -> CmdResult<Vec<patinae_scene::AtomAnchor>> {
    let mut anchors = Vec::new();
    visit_selected_instances(viewer, selection, |name, _, instance, atoms| {
        anchors.extend(
            atoms
                .indices()
                .map(|index| patinae_scene::AtomAnchor::with_instance(name, index, instance)),
        );
    })?;
    Ok(anchors)
}

/// Rejects structural mutations for every selected object before applying changes.
pub(crate) fn require_explicit_selection(
    viewer: &dyn ViewerLike,
    results: &[(String, SelectionResult)],
) -> CmdResult {
    for (name, selection) in results {
        if selection.is_empty() {
            continue;
        }
        if let Some(object) = viewer.objects().get_molecule(name) {
            object.require_explicit().map_err(CmdError::execution)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lin_alg::f32::Vec3;
    use patinae_mol::{Atom, AtomIndex, CoordSet, Element, ObjectMolecule};
    use patinae_scene::{canonical_atom_path_for_atom, MoleculeObject, Session, SessionAdapter};
    use patinae_settings::groups::RecentPickLimit;

    fn recent_atom_session() -> Session {
        let mut molecule = ObjectMolecule::new("source");
        for name in ["A", "B", "C", "D", "E"] {
            molecule.add_atom(Atom::new(name, Element::Carbon));
        }
        molecule.add_coord_set(CoordSet::from_vec3(&[
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(2.0, 0.0, 0.0),
            Vec3::new(3.0, 0.0, 0.0),
            Vec3::new(4.0, 0.0, 0.0),
        ]));

        let mut session = Session::new();
        session
            .registry
            .add(MoleculeObject::with_name(molecule, "source"));
        for index in 0usize..5 {
            let molecule = session.registry.get_molecule("source").unwrap();
            let path =
                canonical_atom_path_for_atom("source", molecule.molecule(), AtomIndex::from(index))
                    .unwrap();
            session
                .recent_atoms
                .insert(path, RecentPickLimit::Unlimited);
        }
        session
    }

    fn evaluate_recent(
        session: &mut Session,
        selection: &str,
    ) -> CmdResult<(usize, Vec<(String, SelectionResult)>)> {
        let mut needs_redraw = false;
        let adapter = SessionAdapter {
            session,
            render_context: None,
            default_size: (64, 64),
            needs_redraw: &mut needs_redraw,
        };
        select_with_context(&adapter, selection)
    }

    #[test]
    fn explicit_selection_matches_identity_copy_projection() {
        use patinae_mol::{InstanceGroup, InstanceTable, ObjectInstance, IDENTITY_INSTANCE};
        let mut explicit = recent_atom_session();
        let mut instanced = recent_atom_session();
        instanced
            .registry
            .get_molecule_mut("source")
            .unwrap()
            .state_mut()
            .instances = Some(InstanceTable {
            groups: vec![InstanceGroup::default()],
            copies: vec![ObjectInstance {
                group: 0,
                transform: IDENTITY_INSTANCE,
            }],
        });
        for expression in [
            "all",
            "none",
            "not name A",
            "name A or name C",
            "x > 2",
            "source and not name B",
        ] {
            let (count, results) = evaluate_recent(&mut explicit, expression).unwrap();
            let (copy_count, copy_results) = evaluate_recent(&mut instanced, expression).unwrap();
            assert_eq!(count, copy_count, "{expression}");
            assert_eq!(
                results[0].1.indices().collect::<Vec<_>>(),
                copy_results[0].1.indices().collect::<Vec<_>>(),
                "{expression}"
            );
        }
    }

    #[test]
    fn test_coordinate_selection_uses_display_state() {
        use patinae_mol::AtomBuilder;

        let mut mol = ObjectMolecule::new("obj");
        mol.add_atom(AtomBuilder::new().name("CA").element_symbol("C").build());
        mol.add_coord_set(CoordSet::from_vec3(&[Vec3::new(0.0, 0.0, 0.0)]));
        mol.add_coord_set(CoordSet::from_vec3(&[Vec3::new(8.0, 0.0, 0.0)]));

        let mut obj = MoleculeObject::with_name(mol, "obj");
        assert!(obj.set_display_state(1));

        let mut session = Session::new();
        session.registry.add(obj);
        let mut needs_redraw = false;
        let adapter = SessionAdapter {
            session: &mut session,
            render_context: None,
            default_size: (800, 600),
            needs_redraw: &mut needs_redraw,
        };

        let (count, results) = select_with_context(&adapter, "x > 4").unwrap();

        assert_eq!(count, 1);
        assert_eq!(results[0].1.count(), 1);
        assert_eq!(
            adapter
                .session
                .registry
                .get_molecule("obj")
                .unwrap()
                .molecule()
                .current_state,
            0
        );
    }

    #[test]
    fn recent_atom_aliases_follow_list_order_and_algebra() {
        let mut session = recent_atom_session();

        let (count, results) = evaluate_recent(&mut session, "pk2").unwrap();
        assert_eq!(count, 1);
        assert!(results[0].1.contains(AtomIndex::from(1usize)));

        let (count, results) = evaluate_recent(&mut session, "pk* and name A+E").unwrap();
        assert_eq!(count, 2);
        assert!(results[0].1.contains(AtomIndex::from(0usize)));
        assert!(results[0].1.contains(AtomIndex::from(4usize)));

        let (count, results) = evaluate_recent(&mut session, "pk5").unwrap();
        assert_eq!(count, 1);
        assert!(results[0].1.contains(AtomIndex::from(4usize)));

        let (_, stored_results) = evaluate_recent(&mut session, "name E").unwrap();
        session
            .selections
            .define_with_results("pk2", "name E", stored_results);
        let (_, results) = evaluate_recent(&mut session, "pk2").unwrap();
        assert!(results[0].1.contains(AtomIndex::from(1usize)));
        assert!(!results[0].1.contains(AtomIndex::from(4usize)));
    }

    #[test]
    fn recent_atom_aliases_compact_and_report_missing_rows() {
        let mut session = recent_atom_session();
        let first = session.recent_atoms.paths().next().unwrap().to_string();
        assert!(session.recent_atoms.remove_path(&first));

        let (count, results) = evaluate_recent(&mut session, "pk1").unwrap();
        assert_eq!(count, 1);
        assert!(results[0].1.contains(AtomIndex::from(1usize)));

        let error = evaluate_recent(&mut session, "pk5").unwrap_err();
        assert!(error.to_string().contains("pk5"));
        assert!(error.to_string().contains("4 entries"));

        assert!(session.recent_atoms.clear());
        let (count, results) = evaluate_recent(&mut session, "pk*").unwrap();
        assert_eq!(count, 0);
        assert_eq!(results[0].1.count(), 0);
    }
}

/// Two objects: `prot` has chains `A`, `a`, `B`, insertion code `10A` and two
/// copies; `lig` has no copies.
#[cfg(test)]
fn accumulation_session(ignore_case_chain: bool) -> patinae_scene::Session {
    use lin_alg::f32::Vec3;
    use patinae_mol::{AtomBuilder, InstanceGroup, InstanceTable, MoleculeBuilder, ObjectInstance};
    use patinae_scene::{MoleculeObject, Object};

    let mut prot = MoleculeBuilder::new("prot");
    let residues = [
        ("A", 10, ' '),
        ("A", 10, 'A'),
        ("A", 11, ' '),
        ("a", 10, ' '),
        ("B", 5, ' '),
    ];
    for (slot, (chain, resv, inscode)) in residues.into_iter().enumerate() {
        for (offset, name) in ["N", "CA"].into_iter().enumerate() {
            let atom = AtomBuilder::new()
                .name(name)
                .element_symbol(&name[..1])
                .chain(chain)
                .resv(resv)
                .inscode(inscode)
                .build();
            prot = prot.add_atom(atom, Vec3::new((2 * slot + offset) as f32, 0.0, 0.0));
        }
    }
    let prot = prot.build();
    let atom_count = prot.atom_count() as u32;
    let lig = MoleculeBuilder::new("lig")
        .add_atom(
            AtomBuilder::new()
                .name("C1")
                .element_symbol("C")
                .chain("A")
                .resv(1)
                .build(),
            Vec3::new(0.0, 3.0, 0.0),
        )
        .build();

    let mut session = patinae_scene::Session::new();
    session.settings.behavior.ignore_case_chain = ignore_case_chain;
    session
        .registry
        .add(MoleculeObject::with_name(prot, "prot"));
    session.registry.add(MoleculeObject::with_name(lig, "lig"));
    let copy = ObjectInstance {
        group: 0,
        transform: patinae_mol::IDENTITY_INSTANCE,
    };
    session
        .registry
        .get_molecule_mut("prot")
        .unwrap()
        .state_mut()
        .instances = Some(InstanceTable {
        groups: vec![InstanceGroup {
            indices: (0..atom_count).collect(),
        }],
        copies: vec![copy.clone(), copy],
    });
    session
}

#[cfg(test)]
fn run_command(session: &mut patinae_scene::Session, command: &str) {
    try_run_command(session, command).unwrap_or_else(|error| panic!("{command}: {error}"));
}

#[cfg(test)]
fn try_run_command(session: &mut patinae_scene::Session, command: &str) -> CmdResult {
    let mut redraw = false;
    let mut adapter = patinae_scene::SessionAdapter {
        session,
        render_context: None,
        default_size: (64, 64),
        needs_redraw: &mut redraw,
    };
    crate::CommandExecutor::new()
        .execute_captured(&mut adapter, command, true, None)
        .result
}

#[test]
fn parenthesized_selection_evaluates_and_stores_the_entire_expression() {
    use lin_alg::f32::Vec3;
    use patinae_mol::{AtomBuilder, AtomIndex, MoleculeBuilder};

    let mut pair = MoleculeBuilder::new("pair");
    for (resi, x) in [(1, 0.0), (2, 4.0)] {
        let atom = AtomBuilder::new()
            .name("CA")
            .element_symbol("C")
            .resv(resi)
            .build();
        pair = pair.add_atom(atom, Vec3::new(x, 0.0, 0.0));
    }
    let mut session = patinae_scene::Session::new();
    session
        .registry
        .add(patinae_scene::MoleculeObject::with_name(
            pair.build(),
            "pair",
        ));
    for (expr, expected) in [
        ("(resi 1) within 5 of (resi 2)", 0usize),
        ("(resi 1) AND none or (resi 2)", 1),
        ("(all) beyond 3 of (resi 2)", 0),
    ] {
        run_command(&mut session, &format!("select hit, {expr}"));
        let hit = session.selections.get("hit").unwrap();
        assert_eq!(hit.expression, expr);
        let atoms = &hit.cached_results["pair"];
        assert_eq!(atoms.count(), 1);
        assert!(atoms.contains(AtomIndex::from(expected)));
    }
    run_command(
        &mut session,
        "select hit, selection=(resi 1) within 3 of (resi 2)",
    );
    assert!(!session.selections.contains("hit"));
}

#[test]
fn parenthesized_selection_with_invalid_tail_preserves_previous_selection() {
    let mut session = accumulation_session(false);
    run_command(&mut session, "select hit, name CA");
    let generation = session.selections.generation();
    for suffix in ["within 3 of", "and", "not (name CA)", "! (name CA)"] {
        let cmd = format!("select hit, (name N) {suffix}");
        let error = try_run_command(&mut session, &cmd).unwrap_err();
        assert_eq!(error.argument_name(), Some("selection"));
        assert_eq!(session.selections.generation(), generation);
        assert_eq!(session.selections.get_expression("hit"), Some("name CA"));
    }
}

/// Keep copy identity when comparing a stored expression with its expanded form.
#[cfg(test)]
fn selected_atoms(
    session: &mut patinae_scene::Session,
    expression: &str,
) -> Option<Vec<patinae_scene::AtomAnchor>> {
    let mut redraw = false;
    let adapter = patinae_scene::SessionAdapter {
        session,
        render_context: None,
        default_size: (64, 64),
        needs_redraw: &mut redraw,
    };
    let atoms = evaluate_atom_anchors(&adapter, expression).unwrap();
    (!atoms.is_empty()).then_some(atoms)
}

/// Clicks a script and checks every step against the atom set that textual
/// substitution denotes, `previous or pick` or `previous and not pick`.
/// Returns the longest stored expression.
#[cfg(test)]
fn assert_matches_substitution(ignore_case_chain: bool, script: &[(bool, &str)]) -> usize {
    use std::collections::HashSet;

    let mut longest = 0;
    let mut session = accumulation_session(ignore_case_chain);
    let mut expected = HashSet::new();
    for (step, (exclude, pick)) in script.iter().enumerate() {
        let has_sele = session.selections.contains("sele");
        assert_eq!(has_sele, !expected.is_empty(), "step {step}");
        let Some(command) = build_sele_command(pick, *exclude, has_sele) else {
            continue;
        };
        run_command(&mut session, &command);
        let picked = selected_atoms(&mut session, pick).unwrap_or_default();
        if *exclude {
            expected.retain(|atom| !picked.contains(atom));
        } else {
            expected.extend(picked);
        }
        let stored = session.selections.get_expression("sele").map(str::to_owned);
        longest = longest.max(stored.as_deref().map_or(0, str::len));
        let stored_atoms: HashSet<_> = stored
            .as_deref()
            .and_then(|stored| selected_atoms(&mut session, stored))
            .unwrap_or_default()
            .into_iter()
            .collect();
        assert_eq!(stored_atoms, expected, "step {step}: {stored:?}");
    }
    longest
}

#[cfg(test)]
const MIXED_CLICKS: &[(bool, &str)] = &[
    (false, "model prot and chain A and resi 10"),
    (false, "model prot and chain A and resi 10A"),
    (false, "instance 2 and (model prot and chain B and resi 5)"),
    (false, "model lig and index 0"),
    (true, "model prot and chain A and resi 10A"),
    (false, "model prot and chain a and resi 10"),
    (true, "model prot and chain A and resi 10"),
    (false, "instance 1 and (model prot and index 9)"),
    (true, "instance 2 and (model prot and chain B and resi 5)"),
    (true, "model prot and index 1"),
    (false, "model prot and chain A and resi 11"),
    (true, "model lig and index 0"),
    (true, "model prot and chain a and resi 10"),
    (true, "instance 1 and (model prot and index 9)"),
    (true, "model prot and chain A and resi 11"),
    (false, "model prot and chain B and resi 5"),
];

#[test]
fn accumulated_selection_matches_substitution_for_mixed_clicks_and_copies() {
    for ignore_case_chain in [false, true] {
        assert_matches_substitution(ignore_case_chain, MIXED_CLICKS);
    }
}

#[test]
fn repeated_mixed_clicks_match_substitution_without_growth() {
    // Atom and residue toggles inside one residue, overlapping insertion codes
    // and copies, repeated in both orders.
    let toggles: &[(bool, &str)] = &[
        (true, "model prot and index 1"),
        (true, "model prot and chain A and resi 10A"),
        (false, "model prot and index 1"),
        (true, "instance 1 and (model prot and chain A and resi 10)"),
        (false, "model prot and chain A and resi 10A"),
        (false, "instance 1 and (model prot and chain A and resi 10)"),
        (true, "model prot and chain a and resi 10"),
        (false, "model prot and chain a and resi 10"),
    ];
    let script = |rounds: usize| {
        let mut script = vec![(false, "model prot and chain A and resi 10")];
        for round in 0..rounds {
            script.extend_from_slice(toggles);
            if round % 2 == 1 {
                script.extend(toggles.iter().rev());
            }
            script.extend_from_slice(MIXED_CLICKS);
        }
        script
    };
    for ignore_case_chain in [false, true] {
        // Both orders of the toggles have been seen after two rounds.
        let settled = assert_matches_substitution(ignore_case_chain, &script(2));
        let longest = assert_matches_substitution(ignore_case_chain, &script(12));
        assert_eq!(longest, settled, "ignore_case_chain = {ignore_case_chain}");
    }
}

#[test]
fn repeated_toggles_do_not_grow_the_stored_expression() {
    let mut session = accumulation_session(false);
    let picks = [
        "model prot and chain A and resi 10",
        "model prot and chain B and resi 5",
        "instance 2 and (model prot and chain A and resi 11)",
        "model lig and index 0",
    ];
    run_command(&mut session, &format!("select sele, {}", picks[0]));
    let mut longest = 0;
    for round in 0..100 {
        for pick in &picks[1..] {
            let exclude = round % 2 == 1;
            let command = build_sele_command(pick, exclude, true).unwrap();
            run_command(&mut session, &command);
            longest = longest.max(session.selections.get_expression("sele").unwrap().len());
        }
    }
    assert!(longest < 260, "stored expression grew to {longest} bytes");
}

#[test]
fn repeated_picks_in_every_mouse_mode_preserve_membership_and_bound_history() {
    use patinae_settings::{MouseSelectionMode, SettingEnum};

    let session = accumulation_session(false);
    let molecule = session.registry.get_molecule("prot").unwrap().molecule();
    let mut hit = patinae_scene::PickHit {
        object_name: "prot".to_owned(),
        object_type: patinae_scene::ObjectType::Molecule,
        atom_index: Some(patinae_mol::AtomIndex(1)),
        instance: None,
        position: lin_alg::f32::Vec3::default(),
        distance: 0.0,
    };
    let mut picks = Vec::new();
    for instance in [None, Some(1)] {
        hit.instance = instance;
        for &mode in MouseSelectionMode::variants() {
            picks
                .push(patinae_scene::pick_expression_for_hit(&hit, mode.into(), molecule).unwrap());
        }
    }
    let script = |rounds| {
        let mut steps = vec![(false, "model lig and name C1")];
        for _ in 0..rounds {
            steps.extend(picks.iter().map(|pick| (false, pick.as_str())));
            steps.extend(picks.iter().rev().map(|pick| (true, pick.as_str())));
        }
        steps
    };
    for ignore_case_chain in [false, true] {
        let settled = assert_matches_substitution(ignore_case_chain, &script(2));
        assert_eq!(
            assert_matches_substitution(ignore_case_chain, &script(4)),
            settled
        );
    }
}

/// Literal values equal to the selection name stay values on both select paths.
#[test]
fn self_reference_and_equal_literals_agree_on_both_select_paths() {
    let count = |session: &mut patinae_scene::Session, name: &str| {
        selected_atoms(session, &format!("%{name}")).map_or(0, |atoms| atoms.len())
    };
    for (name, chain, resi) in [("A", "\"A\"", "10A"), ("A", "A", "10A"), ("B", "B", "5")] {
        let mut session = accumulation_session(false);
        for command in [
            format!("select {name}, model prot and index 0"),
            // Pick-group operand: compact accumulation path.
            format!("select {name}, {name} or (model prot and chain {chain} and resi {resi})"),
            format!("select refset, %{name} or (model prot and chain {chain} and name CA)"),
            // Other operand: general substitution path.
            format!("select {name}, {name} or (model prot and chain {chain} and name CA)"),
        ] {
            run_command(&mut session, &command);
        }
        let expected = count(&mut session, "refset");
        assert!(
            expected > 2,
            "{name}/{chain}: reference selection too small"
        );
        assert_eq!(count(&mut session, name), expected, "{name}/{chain}");

        // Explicit references and values of other selectors.
        for (command, reference) in [
            (
                format!("select {name}, %{name} and not (name CA and resi 11)"),
                "%refset and not (name CA and resi 11)".to_owned(),
            ),
            (
                format!("select {name}, %{name} or (name {name} or resn {name})"),
                format!("(%refset and not (name CA and resi 11)) or name {name} or resn {name}"),
            ),
        ] {
            run_command(&mut session, &command);
            let expected = selected_atoms(&mut session, &reference);
            let stored = session.selections.get_expression(name).unwrap().to_owned();
            assert_eq!(selected_atoms(&mut session, &stored), expected, "{stored}");
        }
    }
}

#[test]
fn recent_alias_wins_over_a_copy_sensitive_selection_in_pick_and_select() {
    let mut session = accumulation_session(false);
    run_command(&mut session, "pick model prot and instance 1 and index 1");
    let picked = selected_atoms(&mut session, "pk1").unwrap();
    run_command(
        &mut session,
        "select pk1, model prot and instance 2 and index 1",
    );
    run_command(&mut session, "select saved, %pk1");
    run_command(&mut session, "indicate pk1");
    run_command(&mut session, "pick pk1");
    assert_eq!(
        session.recent_atoms.len(),
        1,
        "picking the same atom is a no-op"
    );
    assert_eq!(selected_atoms(&mut session, "saved"), Some(picked.clone()));
    assert_eq!(
        selected_atoms(&mut session, "indicate"),
        Some(picked.clone())
    );

    run_command(&mut session, "select pk1, pk1");
    let stored = session.selections.get_expression("pk1").unwrap().to_owned();
    run_command(&mut session, "unpick");
    assert_eq!(selected_atoms(&mut session, &stored), Some(picked.clone()));
    assert_eq!(selected_atoms(&mut session, "saved"), Some(picked));
}

#[test]
fn nested_stored_references_follow_the_bound_copy_even_with_cached_results() {
    let mut session = accumulation_session(false);
    run_command(&mut session, "pick model prot and instance 1 and index 1");
    run_command(
        &mut session,
        "select pk1, model prot and instance 2 and index 1",
    );
    // Older sessions can store raw recent aliases, including in the indicate selection.
    for (name, expression) in [("indicate", "pk1"), ("outer", "%indicate")] {
        run_command(&mut session, &format!("select {name}, model lig"));
        session.selections.get_mut(name).unwrap().expression = expression.to_owned();
    }
    let expected = selected_atoms(&mut session, "model prot and instance 1 and index 1").unwrap();
    assert_eq!(selected_atoms(&mut session, "outer"), Some(expected));
}

#[test]
fn live_and_stored_aliases_skip_the_same_stale_rows() {
    let mut session = accumulation_session(false);
    session.recent_atoms.insert(
        "/missing",
        patinae_settings::groups::RecentPickLimit::Unlimited,
    );
    run_command(&mut session, "pick model prot and instance 2 and index 1");
    let atom = selected_atoms(&mut session, "pk1").unwrap();
    run_command(&mut session, "select saved, pk1 and pk*");
    run_command(&mut session, "unpick");
    assert_eq!(selected_atoms(&mut session, "saved"), Some(atom));
}

/// `select` freezes recent-atom aliases into atom paths in one pass.
#[test]
fn select_freezes_recent_atom_aliases_once() {
    let mut session = accumulation_session(false);
    run_command(&mut session, "select s, pk* or (name pk and chain pk)");
    assert_eq!(
        session.selections.get_expression("s"),
        None,
        "pk* without recent atoms selects nothing"
    );
    run_command(&mut session, "select s, pk* or model lig");
    assert_eq!(
        session.selections.get_expression("s"),
        Some("(none) or model lig")
    );

    run_command(&mut session, "pick model prot and instance 1 and index 0");
    run_command(&mut session, "pick model prot and instance 2 and index 3");
    let paths: Vec<_> = session.recent_atoms.paths().map(str::to_owned).collect();
    run_command(&mut session, "select s, pk2 or pk* or chain pk");
    let expected = format!(
        "({}) or (({}) or ({})) or chain pk",
        paths[1], paths[0], paths[1]
    );
    assert_eq!(
        session.selections.get_expression("s"),
        Some(expected.as_str())
    );
}
