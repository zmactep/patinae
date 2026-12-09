//! Recent for ObjectsBridge.

use super::*;

impl ObjectsBridge {
    pub(super) fn sync_recent_atoms(&mut self, recent_atoms: &RecentAtoms) -> bool {
        self.dock_dirty.set(true);
        let observation = (recent_atoms.incarnation(), recent_atoms.generation());
        if self.recent.last_recent_observation == Some(observation) {
            return false;
        }

        let first_observation = self.recent.last_recent_observation.is_none();
        let previous_operands = self.recent.recent_operands.clone();
        let previous_anchor = self.recent.recent_anchor;
        let replaced = self
            .recent
            .last_recent_observation
            .is_some_and(|(incarnation, _)| incarnation != observation.0);
        let appended_one =
            self.recent
                .last_recent_observation
                .is_some_and(|(incarnation, generation)| {
                    incarnation == observation.0
                        && generation.checked_add(1) == Some(observation.1)
                        && self.recent.recent_bindings.len().checked_add(1)
                            == Some(recent_atoms.len())
                });
        if replaced {
            self.recent.recent_operands.clear();
            self.recent.recent_anchor = None;
        }

        self.recent.last_recent_observation = Some(observation);
        if first_observation || replaced {
            self.recent.recent_bindings.clear();
            for row in recent_atoms.rows() {
                let key = self.allocate_recent_key();
                self.recent.recent_bindings.push(RecentAtomBinding {
                    key,
                    id: row.id(),
                    path: row.path().to_string(),
                });
            }
            self.reset_recent_atoms_model();
        } else if appended_one {
            let row = recent_atoms
                .rows()
                .last()
                .expect("single recent atom append has a final row");
            let binding = RecentAtomBinding {
                key: self.allocate_recent_key(),
                id: row.id(),
                path: row.path().to_string(),
            };
            let model_row = recent_atom_item(&binding, &self.recent.recent_operands);
            self.recent.recent_bindings.push(binding);
            self.recent_atoms_model.push(model_row);
        } else {
            let live_ids = recent_atoms
                .rows()
                .iter()
                .map(|row| row.id())
                .collect::<HashSet<_>>();
            self.recent
                .recent_operands
                .retain(|id| live_ids.contains(id));
            if self
                .recent
                .recent_anchor
                .is_some_and(|id| !live_ids.contains(&id))
            {
                self.recent.recent_anchor = None;
            }
            self.reconcile_recent_atoms_model(recent_atoms, &previous_operands, &live_ids);
        }

        self.recent.recent_operands != previous_operands
            || self.recent.recent_anchor != previous_anchor
    }

    pub(super) fn allocate_recent_key(&mut self) -> String {
        let key = format!("recent-atom-{}", self.recent.next_recent_key);
        self.recent.next_recent_key = self
            .recent
            .next_recent_key
            .checked_add(1)
            .expect("recent atom desktop row keys exhausted");
        key
    }

    pub(super) fn reset_recent_atoms_model(&self) {
        let rows = self
            .recent
            .recent_bindings
            .iter()
            .map(|binding| recent_atom_item(binding, &self.recent.recent_operands))
            .collect();
        replace_model(&self.recent_atoms_model, rows);
    }

    pub(super) fn reconcile_recent_atoms_model(
        &mut self,
        recent_atoms: &RecentAtoms,
        previous_operands: &[RecentAtomId],
        live_ids: &HashSet<RecentAtomId>,
    ) {
        for index in (0..self.recent.recent_bindings.len()).rev() {
            if !live_ids.contains(&self.recent.recent_bindings[index].id) {
                self.recent.recent_bindings.remove(index);
                self.recent_atoms_model.remove(index);
            }
        }

        let survivor_count = self.recent.recent_bindings.len();
        assert!(
            survivor_count <= recent_atoms.len()
                && self
                    .recent
                    .recent_bindings
                    .iter()
                    .zip(recent_atoms.rows())
                    .all(|(binding, row)| binding.id == row.id()),
            "recent atom mutations must preserve survivor order"
        );

        for index in 0..survivor_count {
            let next_row = &recent_atoms.rows()[index];
            let path_changed = self.recent.recent_bindings[index].path != next_row.path();
            let operand_changed =
                recent_operand_position(self.recent.recent_bindings[index].id, previous_operands)
                    != recent_operand_position(
                        self.recent.recent_bindings[index].id,
                        &self.recent.recent_operands,
                    );
            if path_changed {
                self.recent.recent_bindings[index].path = next_row.path().to_string();
            }
            if path_changed || operand_changed {
                self.update_recent_atom_model_row(index);
            }
        }

        for next_row in &recent_atoms.rows()[survivor_count..] {
            let binding = RecentAtomBinding {
                key: self.allocate_recent_key(),
                id: next_row.id(),
                path: next_row.path().to_string(),
            };
            let row = recent_atom_item(&binding, &self.recent.recent_operands);
            self.recent.recent_bindings.push(binding);
            self.recent_atoms_model.push(row);
        }
    }

    pub(super) fn update_recent_atom_model_row(&self, index: usize) {
        let Some(binding) = self.recent.recent_bindings.get(index) else {
            return;
        };
        let next = recent_atom_item(binding, &self.recent.recent_operands);
        if self.recent_atoms_model.row_data(index) != Some(next.clone()) {
            self.recent_atoms_model.set_row_data(index, next);
        }
    }

    pub(super) fn update_recent_operand_rows(&self, previous_operands: &[RecentAtomId]) {
        let affected: HashSet<RecentAtomId> = previous_operands
            .iter()
            .chain(&self.recent.recent_operands)
            .copied()
            .collect();
        for (index, binding) in self.recent.recent_bindings.iter().enumerate() {
            if affected.contains(&binding.id) {
                self.update_recent_atom_model_row(index);
            }
        }
    }

    pub(super) fn click_recent_atom(
        &mut self,
        target: RecentAtomId,
        shift: bool,
        meta: bool,
    ) -> bool {
        debug_assert!(self
            .recent
            .recent_bindings
            .iter()
            .any(|binding| binding.id == target));
        let previous_operands = self.recent.recent_operands.clone();
        if shift {
            let anchor_index = self.recent.recent_anchor.and_then(|anchor| {
                self.recent
                    .recent_bindings
                    .iter()
                    .position(|binding| binding.id == anchor)
            });
            let target_index = self
                .recent
                .recent_bindings
                .iter()
                .position(|binding| binding.id == target);
            match (anchor_index, target_index) {
                (Some(anchor), Some(target)) => {
                    let (lo, hi) = if anchor <= target {
                        (anchor, target)
                    } else {
                        (target, anchor)
                    };
                    let start = (hi + 1).saturating_sub(MAX_RECENT_OPERANDS).max(lo);
                    self.recent.recent_operands = self.recent.recent_bindings[start..=hi]
                        .iter()
                        .map(|binding| binding.id)
                        .collect();
                }
                _ => {
                    self.recent.recent_operands = vec![target];
                    self.recent.recent_anchor = Some(target);
                }
            }
        } else {
            handle_click(
                &mut self.recent.recent_operands,
                target,
                target,
                |_| None,
                &[],
                false,
                meta,
                &mut self.recent.recent_anchor,
            );
        }
        retain_newest_operands(&mut self.recent.recent_operands);
        if self.recent.recent_operands == previous_operands {
            return false;
        }
        self.update_recent_operand_rows(&previous_operands);
        true
    }

    pub(super) fn clear_recent_operands(&mut self) -> bool {
        let previous_operands = std::mem::take(&mut self.recent.recent_operands);
        self.recent.recent_anchor = None;
        if previous_operands.is_empty() {
            return false;
        }
        self.update_recent_operand_rows(&previous_operands);
        true
    }

    pub(super) fn recent_id_for_key(&self, key: &str) -> Option<RecentAtomId> {
        self.recent
            .recent_bindings
            .iter()
            .find(|binding| binding.key == key)
            .map(|binding| binding.id)
    }

    pub(super) fn recent_path_for_key(&self, key: &str) -> Option<&str> {
        self.recent
            .recent_bindings
            .iter()
            .find(|binding| binding.key == key)
            .map(|binding| binding.path.as_str())
    }

    pub(super) fn recent_operand_paths(&self) -> Option<Vec<String>> {
        self.recent
            .recent_operands
            .iter()
            .map(|id| {
                self.recent
                    .recent_bindings
                    .iter()
                    .find(|binding| binding.id == *id)
                    .map(|binding| binding.path.clone())
            })
            .collect()
    }

    pub(super) fn measurement_request(
        &self,
        target: MeasurementTarget,
    ) -> Option<MeasurementRequest> {
        let operands = self.recent_operand_paths()?;
        (2..=4)
            .contains(&operands.len())
            .then(|| MeasurementRequest::new(operands, target))
    }

    pub(super) fn label_request(
        &self,
        expression: LabelExpression,
        target: LabelTarget,
    ) -> Option<LabelRequest> {
        let operands = self.recent_operand_paths()?;
        (1..=4)
            .contains(&operands.len())
            .then(|| LabelRequest::new(operands, expression, target))
    }

    pub(super) fn compatible_measurement_targets(&self, registry: &ObjectRegistry) -> Vec<String> {
        let Ok(kind) = patinae_cmd::measurement_kind_for_count(self.recent.recent_operands.len())
        else {
            return Vec::new();
        };
        registry
            .names()
            .filter(|name| {
                registry
                    .get_measurement(name)
                    .is_some_and(|measurement| measurement.kind() == kind)
            })
            .map(str::to_string)
            .collect()
    }

    pub(super) fn label_targets(&self, registry: &ObjectRegistry) -> Vec<String> {
        registry
            .names()
            .filter(|name| registry.get_label(name).is_some())
            .map(str::to_string)
            .collect()
    }
}
pub(super) fn recent_atom_item(
    binding: &RecentAtomBinding,
    recent_operands: &[RecentAtomId],
) -> RecentAtomItem {
    let operand_position = recent_operand_position(binding.id, recent_operands);
    RecentAtomItem {
        key: binding.key.clone().into(),
        path: binding.path.clone().into(),
        display_path: display_atom_path(&binding.path).into(),
        selected: operand_position > 0,
        operand_position,
    }
}

pub(super) fn recent_operand_position(id: RecentAtomId, recent_operands: &[RecentAtomId]) -> i32 {
    recent_operands
        .iter()
        .position(|operand| operand == &id)
        .map_or(0, |position| position as i32 + 1)
}

pub(super) fn retain_newest_operands(operands: &mut Vec<RecentAtomId>) {
    let excess = operands.len().saturating_sub(MAX_RECENT_OPERANDS);
    operands.drain(..excess);
}

pub(super) fn label_expression_from_key(key: &str, literal: &str) -> Option<LabelExpression> {
    if key == "literal" {
        let literal = literal.trim();
        return (!literal.is_empty()).then(|| LabelExpression::Literal(literal.to_string()));
    }
    LabelExpression::from_builtin_key(key)
}

pub(super) fn label_popover_targets_invalidated(
    shown_targets: &ModelRc<AnnotationTargetItem>,
    live_targets: &[String],
) -> bool {
    if shown_targets.row_count() != live_targets.len() {
        return true;
    }

    let shown_names = (0..shown_targets.row_count())
        .filter_map(|index| shown_targets.row_data(index))
        .map(|target| target.name.to_string())
        .collect::<HashSet<_>>();
    let live_names = live_targets.iter().cloned().collect::<HashSet<_>>();
    shown_names != live_names
}

pub(super) fn annotation_target_model(names: Vec<String>) -> ModelRc<AnnotationTargetItem> {
    let rows = names
        .into_iter()
        .map(|name| AnnotationTargetItem { name: name.into() })
        .collect::<Vec<_>>();
    ModelRc::from(Rc::new(VecModel::from(rows)))
}

/// State of the recent domain.
pub(super) struct RecentSelection {
    pub(super) recent_bindings: Vec<RecentAtomBinding>,
    pub(super) recent_operands: Vec<RecentAtomId>,
    pub(super) recent_anchor: Option<RecentAtomId>,
    pub(super) last_recent_observation: Option<(u64, u64)>,
    pub(super) next_recent_key: u64,
}

#[cfg(test)]
use patinae_scene::{
    canonical_atom_path_for_hit, LabelObject, MeasurementObject, ObjectType, PickHit, Session,
};

#[cfg(test)]
use patinae_settings::groups::RecentPickLimit;

#[cfg(test)]
use lin_alg::f32::Vec3;

#[cfg(test)]
use patinae_mol::{AtomBuilder, CoordSet, Element, ObjectMolecule};

#[cfg(test)]
use std::collections::HashMap;

#[cfg(test)]
use patinae_cmd::{LabelTarget, MeasurementTarget};

#[cfg(test)]
fn recent_atoms(paths: &[&str]) -> RecentAtoms {
    let mut recent = RecentAtoms::new();
    for path in paths {
        recent.insert(*path, RecentPickLimit::Unlimited);
    }
    recent
}

#[cfg(test)]
fn recent_ids(recent: &RecentAtoms) -> Vec<RecentAtomId> {
    recent.rows().iter().map(|row| row.id()).collect()
}

#[cfg(test)]
fn recent_model_rows(bridge: &ObjectsBridge) -> Vec<RecentAtomItem> {
    (0..bridge.recent_atoms_model.row_count())
        .filter_map(|index| bridge.recent_atoms_model.row_data(index))
        .collect()
}

#[cfg(test)]
fn single_atom_session(object_name: &str) -> (Session, String) {
    let mut molecule = ObjectMolecule::new(object_name);
    molecule.add_atom(
        AtomBuilder::new()
            .name("CA")
            .element(Element::Carbon)
            .resn("GLY")
            .resv(1)
            .chain("A")
            .build(),
    );
    molecule.add_coord_set(CoordSet::from_vec3(&[Vec3::new(0.0, 0.0, 0.0)]));
    let mut session = Session::new();
    session
        .registry
        .add(MoleculeObject::with_name(molecule, object_name));
    let path = canonical_atom_path_for_hit(
        &PickHit {
            instance: None,
            object_name: object_name.to_string(),
            object_type: ObjectType::Molecule,
            atom_index: Some(patinae_mol::AtomIndex(0)),
            position: Vec3::new(0.0, 0.0, 0.0),
            distance: 0.0,
        },
        session
            .registry
            .get_molecule(object_name)
            .expect("test molecule")
            .molecule(),
    )
    .expect("canonical atom path");
    session
        .recent_atoms
        .insert(path.clone(), RecentPickLimit::Unlimited);
    (session, path)
}

#[test]
fn recent_rows_refresh_on_generation_and_preserve_operand_on_rewrite() {
    let (mut session, _) = single_atom_session("old");
    let ids = recent_ids(&session.recent_atoms);
    let mut bridge = ObjectsBridge::new();
    assert!(!bridge.sync_recent_atoms(&session.recent_atoms));
    let first_key = recent_model_rows(&bridge)[0].key.clone();

    bridge.click_recent_atom(ids[0], false, false);
    session.rename_object("old", "renamed").unwrap();

    assert!(!bridge.sync_recent_atoms(&session.recent_atoms));
    assert_eq!(bridge.recent.recent_operands, [ids[0]]);
    let rows = recent_model_rows(&bridge);
    assert_eq!(rows[0].key, first_key);
    assert!(rows[0].path.starts_with("/renamed/"));
    assert_eq!(rows[0].operand_position, 1);
    assert!(rows[0].selected);
}

#[test]
fn recent_model_reconciles_large_history_without_rekeying_survivors() {
    let mut recent = RecentAtoms::new();
    for index in 0..2_000 {
        recent.insert(
            format!("/object/chain/residue/{index}/atom"),
            RecentPickLimit::Unlimited,
        );
    }
    let mut bridge = ObjectsBridge::new();
    bridge.sync_recent_atoms(&recent);
    let original_keys = bridge
        .recent
        .recent_bindings
        .iter()
        .map(|binding| (binding.id, binding.key.clone()))
        .collect::<HashMap<_, _>>();

    recent.insert("/object/chain/residue/new/atom", RecentPickLimit::Unlimited);
    bridge.sync_recent_atoms(&recent);
    let removed_path = recent.rows()[10].path().to_string();
    let removed_id = recent.row_id(&removed_path).unwrap();
    recent.remove_path(&removed_path);
    bridge.sync_recent_atoms(&recent);

    assert_eq!(bridge.recent_atoms_model.row_count(), 2_000);
    assert!(bridge.recent.recent_bindings.iter().all(|binding| {
        original_keys
            .get(&binding.id)
            .is_none_or(|key| key == &binding.key)
    }));
    assert!(bridge
        .recent
        .recent_bindings
        .iter()
        .all(|binding| binding.id != removed_id));
}

#[test]
fn literal_labels_require_trimmed_nonempty_text() {
    assert!(label_expression_from_key("literal", " \n\t ").is_none());
    assert_eq!(
        label_expression_from_key("literal", "  active site  "),
        Some(LabelExpression::Literal("active site".to_string()))
    );
}

#[test]
fn label_target_picker_is_invalidated_only_when_live_names_change() {
    let shown = annotation_target_model(vec!["labels-a".to_string(), "labels-b".to_string()]);

    assert!(!label_popover_targets_invalidated(
        &shown,
        &["labels-b".to_string(), "labels-a".to_string()]
    ));
    assert!(label_popover_targets_invalidated(
        &shown,
        &["labels-a".to_string()]
    ));
    assert!(label_popover_targets_invalidated(
        &shown,
        &["labels-a".to_string(), "labels-c".to_string()]
    ));
}

#[test]
fn recent_atom_display_path_hides_canonical_blank_sentinels() {
    assert_eq!(
        display_atom_path(r#"/1fsd/""/A/LYS`"16 "/HZ2`" ""#),
        "/1fsd//A/LYS`16/HZ2"
    );
    assert_eq!(
        display_atom_path(r#"/ordinary/""/A/GLY`"42 "/CA`" ""#),
        "/ordinary//A/GLY`42/CA"
    );
    assert_eq!(
        display_atom_path(r#"/ordinary/""/""/GLY`42/CA`"""#),
        "/ordinary///GLY`42/CA"
    );
    assert_eq!(
        display_atom_path(r#"/"model/\"quoted\""/"*"/A/GLY`42/CA`" ""#),
        r#"/"model/\"quoted\""/"*"/A/GLY`42/CA"#
    );
    assert_eq!(
        display_atom_path(r#"/ordinary/""/A/GLY`"42A"/CA`B"#),
        "/ordinary//A/GLY`42A/CA`B"
    );
}

#[test]
fn recent_clicks_use_unique_meta_and_range_selection_semantics() {
    let recent = recent_atoms(&["/1", "/2", "/3"]);
    let ids = recent_ids(&recent);
    let mut bridge = ObjectsBridge::new();
    bridge.sync_recent_atoms(&recent);

    bridge.click_recent_atom(ids[0], false, false);
    bridge.click_recent_atom(ids[1], false, false);
    assert_eq!(bridge.recent.recent_operands, [ids[1]]);

    bridge.click_recent_atom(ids[0], false, true);
    assert_eq!(bridge.recent.recent_operands, [ids[1], ids[0]]);

    bridge.click_recent_atom(ids[2], true, false);
    assert_eq!(bridge.recent.recent_operands, ids);

    bridge.clear_recent_operands();
    assert!(bridge.recent.recent_operands.is_empty());
    assert!(bridge.recent.recent_anchor.is_none());
    assert!(recent_model_rows(&bridge)
        .iter()
        .all(|row| !row.selected && row.operand_position == 0));
}

#[test]
fn panel_background_clicks_clear_only_their_selection_domain() {
    let recent = recent_atoms(&["/1"]);
    let ids = recent_ids(&recent);
    let mut bridge = ObjectsBridge::new();
    bridge.sync_recent_atoms(&recent);
    bridge.scene_selection.selection_level = SelectionLevel::Objects;
    bridge
        .scene_selection
        .selected_objects
        .push("object".to_string());
    bridge
        .named_selection
        .selected_selections
        .push("selection".to_string());
    bridge.click_recent_atom(ids[0], false, false);

    bridge.clear_scene_selection();
    assert_eq!(bridge.scene_selection.selection_level, SelectionLevel::None);
    assert!(bridge.scene_selection.selected_objects.is_empty());
    assert_eq!(bridge.named_selection.selected_selections, ["selection"]);
    assert_eq!(bridge.recent.recent_operands, ids);

    bridge.clear_named_selection();
    assert!(bridge.named_selection.selected_selections.is_empty());
    assert_eq!(bridge.recent.recent_operands, ids);

    bridge.clear_recent_operands();
    assert!(bridge.recent.recent_operands.is_empty());
}

#[test]
fn recent_clicks_enforce_four_operand_limit_for_meta_and_shift_ranges() {
    let recent = recent_atoms(&["/1", "/2", "/3", "/4", "/5", "/6"]);
    let ids = recent_ids(&recent);
    let mut bridge = ObjectsBridge::new();
    bridge.sync_recent_atoms(&recent);

    assert!(bridge.click_recent_atom(ids[0], false, false));
    assert_eq!(bridge.recent.recent_operands, [ids[0]]);
    assert!(!bridge.click_recent_atom(ids[0], false, false));
    assert_eq!(bridge.recent.recent_operands, [ids[0]]);
    assert!(bridge.clear_recent_operands());
    assert!(!bridge.clear_recent_operands());

    for id in &ids[..5] {
        bridge.click_recent_atom(*id, false, true);
    }
    assert_eq!(bridge.recent.recent_operands, ids[1..5]);
    bridge.click_recent_atom(ids[2], false, true);
    assert_eq!(bridge.recent.recent_operands, [ids[1], ids[3], ids[4]]);

    bridge.click_recent_atom(ids[0], false, false);
    bridge.click_recent_atom(ids[5], true, false);
    assert_eq!(bridge.recent.recent_operands, ids[2..6]);
    bridge.click_recent_atom(ids[4], true, false);
    assert_eq!(bridge.recent.recent_operands, ids[1..5]);
}

#[test]
fn large_recent_shift_range_keeps_only_the_last_four_visible_ids() {
    let mut recent = RecentAtoms::new();
    for index in 0..10_000 {
        recent.insert(format!("/{index}"), RecentPickLimit::Unlimited);
    }
    let ids = recent_ids(&recent);
    let mut bridge = ObjectsBridge::new();
    bridge.sync_recent_atoms(&recent);

    bridge.click_recent_atom(ids[0], false, false);
    bridge.click_recent_atom(ids[9_999], true, false);

    assert_eq!(bridge.recent.recent_operands, ids[9_996..]);
}

#[test]
fn recent_mutations_prune_and_compact_operands_without_touching_general_selection() {
    let mut recent = recent_atoms(&["/1", "/2", "/3", "/4", "/5"]);
    let ids = recent_ids(&recent);
    let mut bridge = ObjectsBridge::new();
    bridge
        .scene_selection
        .selected_objects
        .push("object".to_string());
    bridge
        .named_selection
        .selected_selections
        .push("named".to_string());
    bridge.sync_recent_atoms(&recent);
    for id in &ids[..4] {
        bridge.click_recent_atom(*id, false, true);
    }

    recent.remove_path("/2");
    assert!(bridge.sync_recent_atoms(&recent));
    assert_eq!(bridge.recent.recent_operands, [ids[0], ids[2], ids[3]]);
    assert_eq!(
        recent_model_rows(&bridge)
            .iter()
            .map(|row| row.operand_position)
            .collect::<Vec<_>>(),
        [1, 2, 3, 0]
    );

    recent.remove_path("/3");
    bridge.sync_recent_atoms(&recent);
    recent.insert("/6", RecentPickLimit::Bounded(1));
    bridge.sync_recent_atoms(&recent);
    assert!(bridge.recent.recent_operands.is_empty());
    assert_eq!(bridge.scene_selection.selected_objects, ["object"]);
    assert_eq!(bridge.named_selection.selected_selections, ["named"]);

    recent.clear();
    bridge.sync_recent_atoms(&recent);
    assert!(recent_model_rows(&bridge).is_empty());
}

#[test]
fn recent_row_key_resolves_its_durable_path_without_changing_operands() {
    let recent = recent_atoms(&["/1", "/2", "/3"]);
    let ids = recent_ids(&recent);
    let mut bridge = ObjectsBridge::new();
    bridge.sync_recent_atoms(&recent);
    bridge.click_recent_atom(ids[0], false, false);
    let second_key = bridge.recent.recent_bindings[1].key.clone();

    assert_eq!(bridge.recent.recent_operands, [ids[0]]);
    assert_eq!(bridge.recent_path_for_key(&second_key), Some("/2"));
}

#[test]
fn replacement_clears_operands_when_generation_and_row_ids_collide() {
    let (mut current, _) = single_atom_session("old");
    let old_id = current.recent_atoms.rows()[0].id();
    let mut bridge = ObjectsBridge::new();
    bridge.sync_recent_atoms(&current.recent_atoms);
    bridge.click_recent_atom(old_id, false, false);

    let (replacement, replacement_path) = single_atom_session("new");
    assert_eq!(replacement.recent_atoms.rows()[0].id(), old_id);
    assert_eq!(
        replacement.recent_atoms.generation(),
        current.recent_atoms.generation()
    );
    current.replace_contents(replacement);

    assert!(bridge.sync_recent_atoms(&current.recent_atoms));
    assert!(bridge.recent.recent_operands.is_empty());
    assert_eq!(
        current.recent_atoms.paths().collect::<Vec<_>>(),
        [replacement_path]
    );
    assert_eq!(recent_model_rows(&bridge)[0].operand_position, 0);
}

#[test]
fn recent_annotation_requests_use_only_numbered_operands_in_display_order() {
    let recent = recent_atoms(&["/1", "/2", "/3", "/4"]);
    let ids = recent_ids(&recent);
    let mut bridge = ObjectsBridge::new();
    bridge
        .scene_selection
        .selected_objects
        .push("ordinary-object".to_string());
    bridge
        .named_selection
        .selected_selections
        .push("ordinary-selection".to_string());
    bridge.sync_recent_atoms(&recent);
    for id in [ids[2], ids[0], ids[3]] {
        bridge.click_recent_atom(id, false, true);
    }

    let measurement = bridge
        .measurement_request(MeasurementTarget::New)
        .expect("three selected operands");
    assert_eq!(measurement.operands, ["/3", "/1", "/4"]);
    assert_eq!(measurement.inferred_kind().unwrap(), MeasurementKind::Angle);
    let label = bridge
        .label_request(LabelExpression::Name, LabelTarget::New)
        .expect("three selected operands");
    assert_eq!(label.operands, ["/3", "/1", "/4"]);
    assert_eq!(bridge.recent.recent_operands, [ids[2], ids[0], ids[3]]);
    assert_eq!(bridge.scene_selection.selected_objects, ["ordinary-object"]);
    assert_eq!(
        bridge.named_selection.selected_selections,
        ["ordinary-selection"]
    );
}

#[test]
fn recent_annotation_target_models_filter_measurement_kind_and_labels() {
    let recent = recent_atoms(&["/1", "/2", "/3"]);
    let ids = recent_ids(&recent);
    let mut bridge = ObjectsBridge::new();
    bridge.sync_recent_atoms(&recent);
    for id in ids {
        bridge.click_recent_atom(id, false, true);
    }
    let mut registry = ObjectRegistry::new();
    registry.add(MeasurementObject::new(
        "distance",
        MeasurementKind::Distance,
    ));
    registry.add(MeasurementObject::new("angle", MeasurementKind::Angle));
    registry.add(MeasurementObject::new(
        "dihedral",
        MeasurementKind::Dihedral,
    ));
    registry.add(LabelObject::new("labels"));

    assert_eq!(bridge.compatible_measurement_targets(&registry), ["angle"]);
    assert_eq!(bridge.label_targets(&registry), ["labels"]);

    bridge.recent.recent_operands.pop();
    assert_eq!(
        bridge.compatible_measurement_targets(&registry),
        ["distance"]
    );
}
