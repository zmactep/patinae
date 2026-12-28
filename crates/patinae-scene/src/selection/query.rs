//! Resolve names and coordinates once for a selection over the scene.

use ahash::AHashMap;
use lin_alg::f32::Vec3;
use patinae_mol::AtomIndex;
use std::borrow::Cow;

use patinae_select::{
    format_exact_selector_value, parse, EvalContext, SelectionExpr, SelectionOptions,
    SelectionResult,
};
use patinae_settings::Settings;

use crate::recent_atoms::RecentAtomAliases;
use crate::{
    MoleculeObject, NamedPalette, Object, ObjectRegistry, RecentAtoms, SelectionEntry,
    SelectionManager,
};

pub(super) fn options(settings: &Settings) -> SelectionOptions {
    SelectionOptions {
        ignore_case: settings.behavior.ignore_case,
        ignore_case_chain: settings.behavior.ignore_case_chain,
    }
}

/// Scene inputs available to both command handlers and read-only atom streams.
pub struct SelectionQuery<'a> {
    registry: &'a ObjectRegistry,
    selections: &'a SelectionManager,
    recent: &'a RecentAtoms,
    options: SelectionOptions,
    palette: &'a NamedPalette,
}

type AtomLabels<'a> = AHashMap<(&'a str, Option<u32>), Vec<(AtomIndex, &'a str)>>;

struct Bindings<'a, 'e> {
    aliases: RecentAtomAliases<'a>,
    names: AHashMap<&'e str, Option<&'a SelectionEntry>>,
    labels: AtomLabels<'a>,
}

/// One physical copy and the coordinate state used to evaluate it.
struct Row<'a> {
    name: &'a str,
    object: &'a MoleculeObject,
    copy: Option<u32>,
    state: usize,
    local: bool,
}

impl Row<'_> {
    fn position(&self, atom: AtomIndex) -> Option<Vec3> {
        if self.local {
            self.object.molecule().get_coord(atom, self.state)
        } else {
            self.object
                .instance_world_coord_at(atom, self.copy, self.state)
        }
    }
}

/// One source-indexed mask per physical copy, in registry order.
pub struct SceneSelection<'a> {
    rows: Vec<Row<'a>>,
    // Keep the evaluator's masks in row order without repacking or cloning them.
    masks: Vec<SelectionResult>,
    explicit_state: bool,
    // Assemblies with no copies have a source table but no physical row.
    empty_objects: Vec<(usize, &'a str, usize)>,
    /// Bindings used when retaining a printable definition of a saved selection.
    pub(super) aliases: RecentAtomAliases<'a>,
}

impl<'a> SceneSelection<'a> {
    /// Yields source masks in registry order, then by zero-based copy number.
    pub fn into_rows(self) -> impl Iterator<Item = (&'a str, Option<u32>, SelectionResult)> {
        self.rows
            .into_iter()
            .zip(self.masks)
            .map(|(row, atoms)| (row.name, row.copy, atoms))
    }

    /// Iterate selected atom centers in world space, preserving assembly copies.
    ///
    /// Read the displayed state or the explicit state resolved for each object.
    /// With `all_states`, visit every state without reevaluating membership.
    pub fn world_coords(&self, all_states: bool) -> impl Iterator<Item = Vec3> + '_ {
        self.rows
            .iter()
            .zip(&self.masks)
            .flat_map(move |(row, atoms)| {
                let states = if all_states {
                    0..row.object.molecule().state_count()
                } else {
                    // A deleted display state must not silently select the last frame.
                    let state = if self.explicit_state {
                        row.state
                    } else {
                        row.object.display_state()
                    };
                    state..state + 1
                };
                atoms.indices().flat_map(move |atom| {
                    states.clone().filter_map(move |state| {
                        row.object.instance_world_coord_at(atom, row.copy, state)
                    })
                })
            })
    }

    /// Project only at the boundary of a source-indexed consumer.
    pub fn project(self) -> Vec<(String, SelectionResult)> {
        let mut results: Vec<(String, SelectionResult)> = Vec::with_capacity(self.rows.len());
        for (row, atoms) in self.rows.into_iter().zip(self.masks) {
            let name = row.name;
            if let Some((_, prev)) = results.last_mut().filter(|(n, _)| n == name) {
                prev.union_with(&atoms);
            } else {
                results.push((name.to_owned(), atoms));
            }
        }
        for (index, name, count) in self.empty_objects {
            results.insert(index, (name.to_owned(), SelectionResult::none(count)));
        }
        results
    }

    /// Keep copy identities when defining a selection, including an empty snapshot.
    pub(super) fn into_snapshot(self) -> super::SelectionMembers {
        super::SelectionMembers::from_rows(self.into_rows())
    }
}

impl<'a> SelectionQuery<'a> {
    /// Build a borrowed query from the components of a single scene snapshot.
    pub fn new(
        registry: &'a ObjectRegistry,
        selections: &'a SelectionManager,
        recent: &'a RecentAtoms,
        settings: &Settings,
        palette: &'a NamedPalette,
    ) -> Self {
        Self {
            registry,
            selections,
            recent,
            options: options(settings),
            palette,
        }
    }

    /// Parse a selection imported with `batch` names still to be defined.
    ///
    /// Wildcards also match the batch, except `own`, the name being defined.
    pub(super) fn parse_imported(
        &self,
        text: &str,
        batch: &[&str],
        own: &str,
    ) -> Result<SelectionExpr, String> {
        self.parse_text(text, batch, Some(own))
            .map(|(expr, _)| expr)
    }

    /// Parse an expression, or expand a wildcard name pattern into the
    /// equivalent printable expression over the names it matches now.
    pub(super) fn parse_text<'t>(
        &self,
        text: &'t str,
        batch: &[&str],
        own: Option<&str>,
    ) -> Result<(SelectionExpr, Cow<'t, str>), String> {
        match parse(text) {
            Ok(expr) => Ok((expr, Cow::Borrowed(text))),
            Err(_) if text.contains(['*', '?']) => {
                let objects = self
                    .registry
                    .matching(text)
                    .into_iter()
                    .map(|name| format!("(model {})", format_exact_selector_value(name)));
                let matches = super::name_pattern(text);
                let mut names: Vec<&str> = self
                    .selections
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .chain(batch.iter().copied())
                    .filter(|&name| Some(name) != own && matches(name))
                    .collect();
                names.sort_unstable();
                names.dedup();
                let selections = names.into_iter().map(|name| format!("%{name}"));
                let expanded = objects.chain(selections).collect::<Vec<_>>().join(" or ");
                if expanded.is_empty() {
                    return Err(format!(
                        "No objects or selections matching pattern '{text}'"
                    ));
                }
                let expr = parse(&expanded)
                    .map_err(|error| format!("cannot expand '{text}': {error:?}"))?;
                Ok((expr, Cow::Owned(expanded)))
            }
            Err(error) => Err(format!("parse error: {error:?}")),
        }
    }

    /// Bind the names an expression mentions; every stored name has fixed members.
    fn bindings<'e>(&self, expr: &'e SelectionExpr) -> Result<Bindings<'a, 'e>, String> {
        let mut aliases = RecentAtomAliases::new(self.registry, self.recent, self.options);
        // Allocates only when the expression mentions a stored or object name.
        let mut names = AHashMap::new();
        for name in expr.selection_references() {
            if names.contains_key(name) || aliases.bind(name)? {
                continue;
            }
            let entry = self.selections.get(name);
            if entry.is_none() && !self.registry.contains(name) {
                return Err(format!("'{name}' is not a known selection or object name"));
            }
            names.insert(name, entry);
        }

        let needs_labels = expr.uses_atom_labels();
        let mut labels = AHashMap::new();
        if needs_labels {
            for name in self.registry.names() {
                if let Some(object) = self.registry.get_label(name) {
                    for entity in object.entities() {
                        let anchor = entity.anchor();
                        if !anchor.is_orphaned() {
                            labels
                                .entry((anchor.object_name.as_str(), anchor.instance))
                                .or_insert_with(Vec::new)
                                .push((anchor.atom_index, entity.text()));
                        }
                    }
                }
            }
        }

        Ok(Bindings {
            aliases,
            names,
            labels,
        })
    }

    /// Evaluate an expression at each object's displayed state or a requested state.
    ///
    /// # Errors
    /// Returns a diagnostic for malformed input, missing names and evaluation errors.
    pub fn evaluate(&self, text: &str, state: Option<usize>) -> Result<SceneSelection<'a>, String> {
        self.evaluate_parsed(&self.parse_text(text, &[], None)?.0, state)
    }

    pub(super) fn evaluate_parsed(
        &self,
        expr: &SelectionExpr,
        state: Option<usize>,
    ) -> Result<SceneSelection<'a>, String> {
        let Bindings {
            aliases,
            names,
            labels,
        } = self.bindings(expr)?;
        if let Some(state) = state {
            let available = self
                .registry
                .names()
                .filter_map(|name| self.registry.get_molecule(name))
                .map(|object| object.molecule().state_count())
                .max()
                .unwrap_or(0);
            if state >= available {
                return Err(format!(
                    "state {} is out of range; the scene has {available} states",
                    state + 1
                ));
            }
        }
        let mut rows = Vec::with_capacity(self.registry.len());
        let mut contexts = Vec::with_capacity(self.registry.len());
        let mut empty_objects = Vec::new();
        let molecules = self
            .registry
            .names()
            .filter_map(|name| Some((name, self.registry.get_molecule(name)?)));
        for (slot, (name, object)) in molecules.enumerate() {
            let mol = object.molecule();
            let table = object.state().instances.as_ref();
            if table.is_some_and(|t| t.copies.is_empty()) {
                empty_objects.push((slot, name, mol.atom_count()));
                continue;
            }
            let requested = state.unwrap_or_else(|| object.display_state());
            // Shared by every copy, and created only when a name needs one.
            let (mut all, mut none) = (None, None);
            for i in 0..table.map_or(1, |t| t.copies.len()) {
                let copy = table.map(|_| i as u32);
                let mut ctx = EvalContext::single(mol).with_state(requested);
                // Geometry and `present` read the same state; a static object
                // keeps its only state while a trajectory advances.
                let current = ctx.effective_state(mol);
                ctx.instances = table;
                ctx.active_instance = copy;
                ctx.options = self.options;
                ctx.named_palette = Some(self.palette);
                for (&key, &entry) in &names {
                    let count = mol.atom_count();
                    let stored = entry
                        .and_then(|entry| entry.snapshot_atoms(name, copy))
                        .filter(|atoms| atoms.atom_count() == count);
                    let atoms = match stored {
                        Some(atoms) => atoms.clone(),
                        None if entry.is_none() && name == key => all
                            .get_or_insert_with(|| SelectionResult::all(count).into_shared())
                            .clone(),
                        None => none
                            .get_or_insert_with(|| SelectionResult::none(count).into_shared())
                            .clone(),
                    };
                    ctx.add_selection(key, atoms);
                }
                aliases.add_to_context(&mut ctx, name);
                if let Some(entries) = labels.get(&(name, copy)) {
                    for &(atom, label) in entries {
                        ctx.add_atom_label(atom.as_usize(), label);
                    }
                }
                let local = copy.is_none()
                    && object.state().transform.data == lin_alg::f32::Mat4::new_identity().data;
                contexts.push(ctx);
                rows.push(Row {
                    name,
                    object,
                    copy,
                    state: current,
                    local,
                });
            }
        }
        let masks = if rows.is_empty() {
            Vec::new()
        } else {
            patinae_select::evaluate_scene(expr, &contexts, |i, atom| rows[i].position(atom))
                .map_err(|e| e.to_string())?
        };
        Ok(SceneSelection {
            rows,
            masks,
            explicit_state: state.is_some(),
            empty_objects,
            aliases,
        })
    }
}
