//! Per-atom marker pre-resolution. Owns the buffers so `RenderInput`'s
//! borrowed slices stay valid during `RenderState::sync`.
//!
//! Markers carry UI state (selected / hover / recent atom)
//! per atom. Bit layout lives in `patinae_render::scene_store::marker`;
//! this bridge sets bits 0 (selected), 1 (hover), and 2 (recent atom). Indexed by
//! object-local atom id; the renderer offsets to global on upload.
//!
//! Copies of an assembly share source atom ids. The selected bit is the union
//! over copies; atoms selected only in some copies and recent picks are also
//! passed with their copy identity as [`CopyMarkers`].
//!
//! Replaces the old `apply_highlight()` flow which wrote to a flat,
//! object-aliased `SelectionState` bitset (multi-object scenes had atom
//! id N in object A and atom id N in object B sharing the same bit). The
//! renderer's scene-wide `marker_lut` is indexed by **global** atom id,
//! so per-object markers compose without aliasing.

use std::borrow::Cow;
use std::collections::{hash_map::DefaultHasher, HashMap, HashSet};
use std::hash::{Hash, Hasher};

use patinae_mol::{AtomIndex, DirtyFlags};
pub use patinae_render::scene_store::marker::MARKER_RECENT;
use patinae_render::{CopyAtomRange, CopyMarkers, MarkerUpdate, RecentAtomMarker};
use patinae_select::SelectionResult;

use crate::object::{Object, ObjectRegistry};
use crate::selection::{SelectionEntry, SelectionManager};
use crate::session::{HoverTarget, Session};

/// Marker bit 0 — atom is in some visible host selection.
pub const MARKER_SELECTED: u32 = 1 << 0;
/// Marker bit 1 — atom is the current hover target.
pub const MARKER_HOVER: u32 = 1 << 1;
const MARKER_SCREEN_OVERLAY: u32 = MARKER_SELECTED | MARKER_HOVER;

/// Pre-packed per-atom marker bits keyed by object name. Same caching
/// shape as [`super::ResolvedSceneColors`] — owned `Vec`s persist between
/// frames; only objects with a marker-state change get repacked.
#[derive(Default)]
pub struct ResolvedSceneMarkers {
    by_object: HashMap<String, Vec<u32>>,
    hashes: HashMap<String, u64>,
    dirty_objects: HashSet<String>,
    dirty_flags_by_object: HashMap<String, DirtyFlags>,
    updates_by_object: HashMap<String, Vec<MarkerUpdate>>,
    screen_overlay_marker_counts: HashMap<String, usize>,
    last_selection_atoms: Vec<(String, u32)>,
    last_recent_atoms: Vec<(String, u32)>,
    last_hover_atoms: Vec<(String, u32)>,
    last_registry_generation: Option<u64>,
    last_selection_generation: Option<u64>,
    /// A restored session can have picks at (0, 0). Only standalone rebuilds use None.
    last_recent_observation: Option<(u64, u64)>,
    last_hover_hash: u64,
    /// Atoms selected only in some copies, by object.
    copy_selected: HashMap<String, CopySelection>,
    /// Exact recent picks by object; present only for session-prepared markers.
    recent_copies: HashMap<String, Vec<RecentAtomMarker>>,
    recent_targets: Vec<(String, AtomIndex)>,
}

/// Source atoms selected only in some copies of one object.
///
/// Copies with equal membership share one range of `atoms`.
#[derive(Debug, Default, PartialEq, Eq)]
struct CopySelection {
    atoms: Vec<u32>,
    copies: Vec<CopyAtomRange>,
    /// Packed bitset (`1 << (atom & 31)` at `atom >> 5`) of all atoms in `atoms`.
    partial_mask: Vec<u32>,
}

impl ResolvedSceneMarkers {
    /// In-place rebuild from already-frozen selection snapshots and hover.
    ///
    /// Drops entries for objects that are gone / disabled / coordless, then
    /// walks visible selection snapshots + hover and ORs their bits into
    /// per-object slices.
    pub fn rebuild(
        &mut self,
        selections: &SelectionManager,
        registry: &ObjectRegistry,
        hover: Option<&HoverTarget>,
    ) {
        self.recent_targets.clear();
        self.recent_copies.clear();
        self.rebuild_with_recent(selections, registry, &[], None, hover);
    }

    /// Rebuilds session markers with exact copy identity from frozen snapshots.
    ///
    /// Recent picks are resolved again only when the registry or the recent
    /// pick list changes.
    pub(super) fn prepare(&mut self, session: &Session) {
        let recent_observation = Some((
            session.recent_atoms.incarnation(),
            session.recent_atoms.generation(),
        ));
        if self.last_registry_generation != Some(session.registry.generation())
            || self.last_recent_observation != recent_observation
        {
            self.recent_targets.clear();
            self.recent_copies.clear();
            for anchor in session.resolved_recent_atom_anchors() {
                self.recent_copies
                    .entry(anchor.object_name.clone())
                    .or_default()
                    .push(RecentAtomMarker {
                        atom_index: anchor.atom_index.as_u32(),
                        instance: anchor.instance,
                    });
                self.recent_targets
                    .push((anchor.object_name, anchor.atom_index));
            }
        }
        let recent_targets = std::mem::take(&mut self.recent_targets);
        self.rebuild_with_recent(
            &session.selections,
            &session.registry,
            &recent_targets,
            recent_observation,
            session.hover_target.as_ref(),
        );
        self.recent_targets = recent_targets;
    }

    /// Rebuilds marker state including resolved recent atom targets.
    pub(super) fn rebuild_with_recent(
        &mut self,
        selections: &SelectionManager,
        registry: &ObjectRegistry,
        recent_atoms: &[(String, patinae_mol::AtomIndex)],
        recent_observation: Option<(u64, u64)>,
        hover: Option<&HoverTarget>,
    ) {
        self.dirty_objects.clear();
        self.dirty_flags_by_object.clear();
        self.updates_by_object.clear();
        let registry_generation = registry.generation();
        let selection_generation = selections.generation();
        let hover_hash = hash_hover(hover);
        let registry_unchanged = self.last_registry_generation == Some(registry_generation);
        let selection_unchanged = self.last_selection_generation == Some(selection_generation);
        let recent_unchanged = self.last_recent_observation == recent_observation;
        let cache_matches_registry = self.cache_matches_registry(registry);
        if registry_unchanged && selection_unchanged && cache_matches_registry {
            if !recent_unchanged {
                self.rebuild_recent_only(recent_atoms, recent_observation);
            }
            if self.last_hover_hash == hover_hash {
                return;
            }
            self.rebuild_hover_only(hover, hover_hash);
            self.invalidate_dirty_hashes();
            return;
        }

        if registry_unchanged && recent_unchanged && cache_matches_registry {
            self.rebuild_selection_only(
                selections,
                registry,
                hover,
                selection_generation,
                hover_hash,
            );
            self.last_registry_generation = Some(registry_generation);
            return;
        }

        self.by_object.retain(|name, _| {
            registry
                .get_molecule(name)
                .map(|mol_obj| mol_obj.state().enabled && mol_obj.display_coord_set().is_some())
                .unwrap_or(false)
        });
        let by_object = &self.by_object;
        self.hashes.retain(|name, _| by_object.contains_key(name));
        self.screen_overlay_marker_counts
            .retain(|name, _| by_object.contains_key(name));
        self.dirty_flags_by_object
            .retain(|name, _| by_object.contains_key(name));

        // Allocate / clear per-object marker buffers up front. Objects with
        // no selection or hover hits keep an all-zero slice.
        for name in registry.names() {
            let Some(mol_obj) = registry.get_molecule(name) else {
                continue;
            };
            if !mol_obj.state().enabled {
                continue;
            }
            if mol_obj.display_coord_set().is_none() {
                continue;
            }
            let n_atoms = mol_obj.molecule().atom_count();
            let entry = self.by_object.entry(name.to_string()).or_default();
            entry.clear();
            entry.resize(n_atoms, 0);
        }

        // Selection bits — the union of visible selections over each object's copies.
        self.last_selection_atoms.clear();
        let visible = self.visible_selections(selections, registry);
        for (obj_name, sel_result) in &visible {
            let Some(buf) = self.by_object.get_mut(obj_name) else {
                continue;
            };
            for atom in sel_result.indices() {
                let id = atom.as_u32() as usize;
                if id < buf.len() && (buf[id] & MARKER_SELECTED) == 0 {
                    buf[id] |= MARKER_SELECTED;
                    self.last_selection_atoms
                        .push((obj_name.clone(), atom.as_u32()));
                }
            }
        }

        self.last_recent_atoms.clear();
        for (object_name, atom_index) in recent_atoms {
            let Some(buf) = self.by_object.get_mut(object_name) else {
                continue;
            };
            let id = atom_index.as_usize();
            if id < buf.len() {
                buf[id] |= MARKER_RECENT;
                self.last_recent_atoms
                    .push((object_name.clone(), atom_index.as_u32()));
            }
        }

        // Hover — at most one atom per scene, scoped to a specific object.
        self.last_hover_atoms.clear();
        if let Some(hover) = hover {
            if let Some(buf) = self.by_object.get_mut(&hover.object) {
                for atom in hover.selection.indices() {
                    let id = atom.as_u32() as usize;
                    if id < buf.len() {
                        buf[id] |= MARKER_HOVER;
                        self.last_hover_atoms
                            .push((hover.object.clone(), atom.as_u32()));
                    }
                }
            }
        }

        for (name, buf) in &self.by_object {
            let hash = marker_hash(buf);
            if self.hashes.get(name).copied() != Some(hash) {
                self.dirty_objects.insert(name.clone());
                self.dirty_flags_by_object
                    .insert(name.clone(), DirtyFlags::SELECTION | DirtyFlags::HOVER);
            }
            self.hashes.insert(name.clone(), hash);
            self.screen_overlay_marker_counts.insert(
                name.clone(),
                buf.iter()
                    .filter(|&&bits| bits & MARKER_SCREEN_OVERLAY != 0)
                    .count(),
            );
        }
        self.last_registry_generation = Some(registry_generation);
        self.last_selection_generation = Some(selection_generation);
        self.last_recent_observation = recent_observation;
        self.last_hover_hash = hover_hash;
    }

    /// Both render paths supply copy selections, even without recent picks.
    pub(super) fn copy_markers(&self, name: &str) -> CopyMarkers<'_> {
        CopyMarkers {
            recent: self.recent_copies.get(name).map_or(&[], Vec::as_slice),
            selection: self
                .copy_selected
                .get(name)
                .map_or_else(Default::default, |selected| patinae_render::CopySelection {
                    atoms: &selected.atoms,
                    copies: &selected.copies,
                    partial_mask: &selected.partial_mask,
                }),
        }
    }

    pub fn get(&self, name: &str) -> Option<&[u32]> {
        self.by_object.get(name).map(|v| v.as_slice())
    }

    pub fn updates(&self, name: &str) -> Option<&[MarkerUpdate]> {
        self.updates_by_object.get(name).map(|v| v.as_slice())
    }

    /// Returns whether an object needs the selection and hover screen overlay.
    pub fn has_markers(&self, name: &str) -> bool {
        self.screen_overlay_marker_counts
            .get(name)
            .copied()
            .unwrap_or(0)
            > 0
    }

    pub fn dirty_flags(&self, name: &str) -> DirtyFlags {
        self.dirty_flags_by_object
            .get(name)
            .copied()
            .unwrap_or_else(DirtyFlags::empty)
    }

    pub fn is_dirty(&self, name: &str) -> bool {
        self.dirty_objects.contains(name)
    }

    fn rebuild_hover_only(&mut self, hover: Option<&HoverTarget>, hover_hash: u64) {
        let previous = std::mem::take(&mut self.last_hover_atoms);
        for (object, atom_index) in previous {
            if let Some(bits) = self.marker_bits(&object, atom_index) {
                self.set_marker_bits(&object, atom_index, bits & !MARKER_HOVER);
            }
        }

        if let Some(hover) = hover {
            let object = hover.object.as_str();
            for atom in hover.selection.indices() {
                let atom_index = atom.as_u32();
                if let Some(bits) = self.marker_bits(object, atom_index) {
                    self.set_marker_bits(object, atom_index, bits | MARKER_HOVER);
                    self.last_hover_atoms
                        .push((hover.object.clone(), atom_index));
                }
            }
        }

        self.last_hover_hash = hover_hash;
    }

    fn rebuild_recent_only(
        &mut self,
        recent_atoms: &[(String, patinae_mol::AtomIndex)],
        recent_observation: Option<(u64, u64)>,
    ) {
        let previous = std::mem::take(&mut self.last_recent_atoms);
        let next = recent_atoms
            .iter()
            .filter_map(|(object, atom_index)| {
                let atom_index = atom_index.as_u32();
                self.marker_bits(object, atom_index)
                    .is_some()
                    .then(|| (object.clone(), atom_index))
            })
            .collect::<Vec<_>>();
        {
            let previous_set = previous
                .iter()
                .map(|(object, atom_index)| (object.as_str(), *atom_index))
                .collect::<HashSet<_>>();
            let next_set = next
                .iter()
                .map(|(object, atom_index)| (object.as_str(), *atom_index))
                .collect::<HashSet<_>>();

            for (object, atom_index) in &previous {
                if !next_set.contains(&(object.as_str(), *atom_index)) {
                    if let Some(bits) = self.marker_bits(object, *atom_index) {
                        self.set_marker_bits(object, *atom_index, bits & !MARKER_RECENT);
                    }
                }
            }

            for (object, atom_index) in &next {
                if !previous_set.contains(&(object.as_str(), *atom_index)) {
                    if let Some(bits) = self.marker_bits(object, *atom_index) {
                        self.set_marker_bits(object, *atom_index, bits | MARKER_RECENT);
                    }
                }
            }
        }

        self.last_recent_atoms = next;
        self.invalidate_dirty_hashes();
        self.last_recent_observation = recent_observation;
    }

    fn rebuild_selection_only(
        &mut self,
        selections: &SelectionManager,
        registry: &ObjectRegistry,
        hover: Option<&HoverTarget>,
        selection_generation: u64,
        hover_hash: u64,
    ) {
        let previous = std::mem::take(&mut self.last_selection_atoms);
        for (object, atom_index) in previous {
            if let Some(bits) = self.marker_bits(&object, atom_index) {
                self.set_marker_bits(&object, atom_index, bits & !MARKER_SELECTED);
            }
        }

        let visible = self.visible_selections(selections, registry);
        for (obj_name, sel_result) in &visible {
            for atom in sel_result.indices() {
                let atom_index = atom.as_u32();
                if let Some(bits) = self.marker_bits(obj_name, atom_index) {
                    if bits & MARKER_SELECTED == 0 {
                        self.set_marker_bits(obj_name, atom_index, bits | MARKER_SELECTED);
                        self.last_selection_atoms
                            .push((obj_name.clone(), atom_index));
                    }
                }
            }
        }

        if self.last_hover_hash != hover_hash {
            self.rebuild_hover_only(hover, hover_hash);
        } else {
            self.last_hover_hash = hover_hash;
        }
        self.invalidate_dirty_hashes();
        self.last_selection_generation = Some(selection_generation);
    }

    /// Resolves visible frozen selections of displayed objects to source masks.
    ///
    /// Records atoms selected only in some copies and marks objects whose copy
    /// membership changed even when the source mask did not.
    fn visible_selections<'s>(
        &mut self,
        selections: &'s SelectionManager,
        registry: &ObjectRegistry,
    ) -> Vec<(String, Cow<'s, SelectionResult>)> {
        let entries = selections
            .iter()
            .filter(|(_, entry)| entry.visible)
            .map(|(_, entry)| entry)
            .collect::<Vec<_>>();
        let mut previous = std::mem::take(&mut self.copy_selected);
        let mut visible = Vec::new();
        for name in registry.names() {
            let Some(atom_count) = self.by_object.get(name).map(Vec::len) else {
                continue;
            };
            let copies = registry
                .get_molecule(name)
                .and_then(|object| object.state().instances.as_ref())
                .map(|table| table.copies.len());
            let mut limited = CopySelection::default();
            if let Some(mask) = object_selection(&entries, name, atom_count, copies, &mut limited) {
                visible.push((name.to_string(), mask));
            }
            if previous.remove(name).unwrap_or_default() != limited {
                self.dirty_objects.insert(name.to_string());
                *self
                    .dirty_flags_by_object
                    .entry(name.to_string())
                    .or_insert_with(DirtyFlags::empty) |= DirtyFlags::SELECTION;
            }
            if !limited.atoms.is_empty() {
                self.copy_selected.insert(name.to_string(), limited);
            }
        }
        visible
    }

    fn marker_bits(&self, object: &str, atom_index: u32) -> Option<u32> {
        self.by_object
            .get(object)
            .and_then(|buf| buf.get(atom_index as usize).copied())
    }

    fn set_marker_bits(&mut self, object: &str, atom_index: u32, bits: u32) {
        let Some(buf) = self.by_object.get_mut(object) else {
            return;
        };
        let Some(slot) = buf.get_mut(atom_index as usize) else {
            return;
        };
        let old = *slot;
        if old == bits {
            return;
        }
        *slot = bits;
        let count = self
            .screen_overlay_marker_counts
            .entry(object.to_string())
            .or_default();
        match (
            old & MARKER_SCREEN_OVERLAY == 0,
            bits & MARKER_SCREEN_OVERLAY == 0,
        ) {
            (true, false) => *count = count.saturating_add(1),
            (false, true) => *count = count.saturating_sub(1),
            _ => {}
        }
        self.dirty_objects.insert(object.to_string());
        let changed = old ^ bits;
        let mut dirty = DirtyFlags::empty();
        if changed & MARKER_SELECTED != 0 {
            dirty |= DirtyFlags::SELECTION;
        }
        if changed & MARKER_HOVER != 0 {
            dirty |= DirtyFlags::HOVER;
        }
        if changed & MARKER_RECENT != 0 {
            dirty |= DirtyFlags::SELECTION;
        }
        self.dirty_flags_by_object
            .entry(object.to_string())
            .and_modify(|flags| *flags |= dirty)
            .or_insert(dirty);
        self.updates_by_object
            .entry(object.to_string())
            .or_default()
            .push(MarkerUpdate { atom_index, bits });
    }

    fn invalidate_dirty_hashes(&mut self) {
        for object in &self.dirty_objects {
            self.hashes.remove(object);
        }
    }

    fn cache_matches_registry(&self, registry: &ObjectRegistry) -> bool {
        let mut alive_count = 0usize;
        for name in registry.names() {
            let Some(mol_obj) = registry.get_molecule(name) else {
                continue;
            };
            if !mol_obj.state().enabled || mol_obj.display_coord_set().is_none() {
                continue;
            }
            alive_count += 1;
            let Some(buf) = self.by_object.get(name) else {
                return false;
            };
            if buf.len() != mol_obj.molecule().atom_count() {
                return false;
            }
        }

        self.by_object.len() == alive_count
    }
}

/// Combines visible selections of one object.
///
/// Returns the source mask selected in any copy. Atoms selected only in some
/// copies are appended to `limited` once per distinct copy membership.
fn object_selection<'s>(
    entries: &[&'s SelectionEntry],
    name: &str,
    atom_count: usize,
    copies: Option<usize>,
    limited: &mut CopySelection,
) -> Option<Cow<'s, SelectionResult>> {
    fn add<'s>(union: &mut Option<Cow<'s, SelectionResult>>, mask: &'s SelectionResult) {
        match union {
            Some(union) => union.to_mut().union_with(mask),
            None => *union = Some(Cow::Borrowed(mask)),
        }
    }
    let fits = |mask: &&SelectionResult| mask.atom_count() == atom_count;
    let Some(copies) = copies.filter(|&copies| copies > 0) else {
        let mut union = None;
        for entry in entries {
            if let Some(mask) = entry.projected(name).filter(fits) {
                add(&mut union, mask);
            }
        }
        return union.filter(|union| union.any());
    };

    // Snapshots share one mask between copies with equal membership, so the
    // mask addresses identify copies that need no separate comparison.
    let mut keys = HashMap::<Vec<*const SelectionResult>, usize>::new();
    let mut members: Vec<Option<Cow<'s, SelectionResult>>> = Vec::new();
    let mut copy_members = Vec::with_capacity(copies);
    let mut masks = Vec::with_capacity(entries.len());
    let mut key = Vec::with_capacity(entries.len());
    for copy in 0..copies {
        masks.clear();
        masks.extend(
            entries
                .iter()
                .filter_map(|entry| entry.snapshot_atoms(name, u32::try_from(copy).ok()))
                .filter(fits),
        );
        key.clear();
        key.extend(masks.iter().map(|&mask| std::ptr::from_ref(mask)));
        let member = if let Some(&member) = keys.get(&key) {
            member
        } else {
            let mut union = None;
            for &mask in &masks {
                add(&mut union, mask);
            }
            let member = members.len();
            members.push(union);
            keys.insert(key.clone(), member);
            member
        };
        copy_members.push(member);
    }
    if members.len() == 1 {
        return members.pop().flatten().filter(|union| union.any());
    }

    // Atoms selected in every copy keep the shared marker path.
    let common = members
        .iter()
        .try_fold(None::<SelectionResult>, |common, member| {
            let member = member.as_deref()?;
            Some(Some(match common {
                Some(mut common) => {
                    common.intersect_with(member);
                    common
                }
                None => member.clone(),
            }))
        })
        .flatten();
    let mut union: Option<SelectionResult> = None;
    let mut ranges = Vec::with_capacity(members.len());
    for member in &members {
        let start = limited.atoms.len() as u32;
        if let Some(member) = member.as_deref() {
            limited.atoms.extend(
                member
                    .raw_indices()
                    .filter(|&atom| !common.as_ref().is_some_and(|c| c.contains_index(atom)))
                    .map(|atom| atom as u32),
            );
            match union.as_mut() {
                Some(union) => union.union_with(member),
                None => union = Some(member.clone()),
            }
        }
        ranges.push((start, limited.atoms.len() as u32));
    }
    for (copy, &member) in copy_members.iter().enumerate() {
        let (start, end) = ranges[member];
        if start < end {
            limited.copies.push(CopyAtomRange {
                copy: copy as u32,
                start,
                end,
            });
        }
    }
    if let Some(ref union) = union {
        if !limited.atoms.is_empty() {
            limited.partial_mask.resize(atom_count.div_ceil(32), 0);
            for atom in union.raw_indices() {
                if !common.as_ref().is_some_and(|c| c.contains_index(atom)) {
                    limited.partial_mask[atom >> 5] |= 1u32 << (atom & 31);
                }
            }
        }
    }
    union.filter(SelectionResult::any).map(Cow::Owned)
}

fn marker_hash(markers: &[u32]) -> u64 {
    let mut h = DefaultHasher::new();
    markers.hash(&mut h);
    h.finish()
}

fn hash_hover(hover: Option<&HoverTarget>) -> u64 {
    let mut h = DefaultHasher::new();
    if let Some(hover) = hover {
        hover.object.hash(&mut h);
        for atom in hover.selection.indices() {
            atom.as_u32().hash(&mut h);
        }
    }
    h.finish()
}

#[test]
fn rebuild_and_prepare_read_only_frozen_snapshots_without_evaluating_expressions() {
    use lin_alg::f32::Vec3;
    use patinae_mol::{Atom, Element, MoleculeBuilder};

    let mol = MoleculeBuilder::new("obj")
        .add_atom(Atom::new("CA", Element::Carbon), Vec3::new(0.0, 0.0, 0.0))
        .add_atom(Atom::new("CB", Element::Carbon), Vec3::new(1.0, 0.0, 0.0))
        .build();
    let mut session = Session::new();
    session
        .registry
        .add(crate::MoleculeObject::with_name(mol, "obj"));
    session.store_selection("sel", "name CA", None).unwrap();
    // Swap the names: evaluating `name CA` again would select atom 1 instead.
    let molecule = session
        .registry
        .get_molecule_mut("obj")
        .unwrap()
        .molecule_mut();
    for (atom, name) in molecule.atoms_slice_mut().iter_mut().zip(["CB", "CA"]) {
        atom.name = name.into();
    }
    let stored = Some([MARKER_SELECTED, 0].as_slice());
    let mut markers = ResolvedSceneMarkers::default();

    markers.rebuild(&session.selections, &session.registry, None);
    assert_eq!(markers.get("obj"), stored);

    markers.prepare(&session);
    assert_eq!(markers.get("obj"), stored);
}
