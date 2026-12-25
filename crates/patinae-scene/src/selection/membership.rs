//! Fixed source masks and their projections across numbered assembly copies.

use ahash::AHashMap;
use patinae_mol::{AtomRemap, InstanceTable};
use patinae_select::SelectionResult;
use std::collections::BTreeMap;

use super::{SelectionEntry, SelectionManager};

impl SelectionEntry {
    /// Source-indexed atoms of one copy, or of an explicit object when `copy` is `None`.
    ///
    /// An explicit object never supplies a mask for a numbered copy.
    pub(crate) fn snapshot_atoms(
        &self,
        object: &str,
        copy: Option<u32>,
    ) -> Option<&SelectionResult> {
        self.members.0.get(object)?.copy(copy)
    }

    /// Source atoms selected in any copy of `object`, or `None` without members.
    pub fn projected(&self, object: &str) -> Option<&SelectionResult> {
        self.members.0.get(object).map(ObjectMembers::projected)
    }

    /// Source atoms selected in each object with members.
    pub fn projections(&self) -> impl Iterator<Item = (&str, &SelectionResult)> {
        self.members
            .0
            .iter()
            .map(|(object, members)| (object.as_str(), members.projected()))
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct SelectionMembers(pub(super) BTreeMap<String, ObjectMembers>);

impl SelectionMembers {
    /// Each object contributes either one explicit row or ordered assembly copies.
    pub(super) fn from_rows<'a>(
        rows: impl IntoIterator<Item = (&'a str, Option<u32>, SelectionResult)>,
    ) -> Self {
        let mut rows = rows.into_iter().peekable();
        let mut members = BTreeMap::new();
        while let Some(&(name, copy, _)) = rows.peek() {
            let object = match copy {
                None => {
                    let (_, _, atoms) = rows.next().expect("peeked explicit row");
                    ObjectMembers::explicit(atoms)
                }
                Some(_) => ObjectMembers::copies(std::iter::from_fn(|| {
                    rows.next_if(|row| row.0 == name).map(|(_, copy, atoms)| {
                        (copy.expect("assembly row has a copy number"), atoms)
                    })
                })),
            };
            if let Some(object) = object {
                members.insert(name.to_owned(), object);
            }
        }
        Self(members)
    }

    pub(super) fn count(&self) -> usize {
        self.0
            .values()
            .map(|object| object.projected().count())
            .sum()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum ObjectMembers {
    Explicit(SelectionResult),
    Copies {
        masks: Vec<SelectionResult>,
        /// Sorted (copy number, mask index) pairs.
        copies: Vec<(u32, u32)>,
        union: SelectionResult,
    },
}

impl ObjectMembers {
    pub(super) fn explicit(mask: SelectionResult) -> Option<Self> {
        mask.any().then(|| Self::Explicit(mask.into_shared()))
    }

    /// Keep a single shared mask per distinct nonempty set of source atoms.
    pub(super) fn copies(rows: impl Iterator<Item = (u32, SelectionResult)>) -> Option<Self> {
        let mut masks = Vec::new();
        let mut copies = Vec::new();
        let mut buckets: AHashMap<(usize, usize), Vec<u32>> = AHashMap::new();
        for (copy, mask) in rows {
            // Uniform assemblies reuse the same CoW storage across rows.
            let index = if masks.len() == 1 && masks[0] == mask {
                0
            } else {
                let Some(first) = mask.raw_indices().next() else {
                    continue;
                };
                let bucket = buckets.entry((first, mask.count())).or_default();
                if let Some(&index) = bucket.iter().find(|&&i| masks[i as usize] == mask) {
                    index
                } else {
                    let index = u32::try_from(masks.len()).ok()?;
                    masks.push(mask.into_shared());
                    bucket.push(index);
                    index
                }
            };
            copies.push((copy, index));
        }
        debug_assert!(copies.windows(2).all(|pair| pair[0].0 < pair[1].0));
        let mut union = masks.first()?.clone();
        for mask in &masks[1..] {
            union.union_with(mask);
        }
        Some(Self::Copies {
            masks,
            copies,
            union: union.into_shared(),
        })
    }

    fn copy(&self, copy: Option<u32>) -> Option<&SelectionResult> {
        match (self, copy) {
            (Self::Explicit(mask), None) => Some(mask),
            (Self::Copies { masks, copies, .. }, Some(copy)) => {
                let row = copies.binary_search_by_key(&copy, |&(copy, _)| copy).ok()?;
                Some(&masks[copies[row].1 as usize])
            }
            _ => None,
        }
    }

    fn projected(&self) -> &SelectionResult {
        match self {
            Self::Explicit(mask) => mask,
            Self::Copies { union, .. } => union,
        }
    }

    /// Applies one topology edit to each distinct mask.
    fn remap(self, remap: &AtomRemap, atom_count: usize) -> Option<Self> {
        let map = |mask: SelectionResult| {
            SelectionResult::from_indices(
                atom_count,
                mask.indices().filter_map(|atom| remap.remap(atom)),
            )
            .into_shared()
        };
        match self {
            Self::Explicit(mask) => Self::explicit(map(mask)),
            Self::Copies { masks, copies, .. } => {
                let masks: Vec<_> = masks.into_iter().map(map).collect();
                Self::copies(
                    copies
                        .into_iter()
                        .map(|(copy, index)| (copy, masks[index as usize].clone())),
                )
            }
        }
    }

    /// Combines copy masks into one mask over the expanded explicit atoms.
    fn materialize(
        &self,
        table: &InstanceTable,
        source_count: usize,
        atom_count: usize,
    ) -> Option<Self> {
        let mut expanded = SelectionResult::none(atom_count);
        // Walk selected atoms only; sparse selections of large assemblies stay cheap.
        for (copy, layout) in (0u32..).zip(table.materialized_copies(source_count)) {
            let Some(mask) = self
                .copy(Some(copy))
                .filter(|mask| mask.atom_count() == source_count)
            else {
                continue;
            };
            for atom in mask.indices() {
                if let Some(index) = layout.index(atom) {
                    expanded.set(index);
                }
            }
        }
        Self::explicit(expanded)
    }
}

impl SelectionManager {
    fn edit_members(&mut self, mut edit: impl FnMut(&mut BTreeMap<String, ObjectMembers>) -> bool) {
        let mut changed = false;
        for entry in self.selections.values_mut() {
            changed |= edit(&mut entry.members.0);
        }
        if changed {
            self.generation += 1;
        }
    }

    /// Moves fixed membership to a renamed object.
    pub(crate) fn rename_object(&mut self, old_name: &str, new_name: &str) {
        if old_name == new_name {
            return;
        }
        self.edit_members(|members| {
            let moved = members.remove(old_name);
            let changed = members.remove(new_name).is_some() || moved.is_some();
            if let Some(moved) = moved {
                members.insert(new_name.to_owned(), moved);
            }
            changed
        });
    }

    /// Drops fixed membership of a removed or replaced object.
    pub(crate) fn remove_object(&mut self, name: &str) {
        self.edit_members(|members| members.remove(name).is_some());
    }

    /// Drops fixed membership of every object.
    pub(crate) fn clear_objects(&mut self) {
        self.edit_members(|members| {
            let changed = !members.is_empty();
            members.clear();
            changed
        });
    }

    /// Carries fixed membership through one topology edit of `name`.
    pub(crate) fn remap_object(&mut self, name: &str, remap: &AtomRemap, atom_count: usize) {
        self.edit_members(|members| {
            let Some(object) = members.remove(name) else {
                return false;
            };
            if let Some(object) = object.remap(remap, atom_count) {
                members.insert(name.to_owned(), object);
            }
            true
        });
    }

    /// Moves copy membership of `name` onto its expanded explicit atoms.
    pub(crate) fn materialize_object(
        &mut self,
        name: &str,
        table: &InstanceTable,
        source_count: usize,
        atom_count: usize,
    ) {
        self.edit_members(|members| {
            let Some(object) = members.remove(name) else {
                return false;
            };
            if let Some(expanded) = object.materialize(table, source_count, atom_count) {
                members.insert(name.to_owned(), expanded);
            }
            true
        });
    }
}

#[cfg(test)]
pub(super) fn mask(count: usize, atoms: &[usize]) -> SelectionResult {
    let mut mask = SelectionResult::none(count);
    for &atom in atoms {
        mask.set_index(atom);
    }
    mask
}

#[cfg(test)]
pub(super) fn test_molecule(name: &str, count: usize) -> crate::object::MoleculeObject {
    use lin_alg::f32::Vec3;
    use patinae_mol::{Atom, CoordSet, Element, ObjectMolecule};

    let mut mol = ObjectMolecule::new(name);
    for _ in 0..count {
        mol.add_atom(Atom::new("CA", Element::Carbon));
    }
    let coords = (0..count)
        .map(|i| Vec3::new(i as f32, 0.0, 0.0))
        .collect::<Vec<_>>();
    mol.add_coord_set(CoordSet::from_vec3(&coords));
    crate::object::MoleculeObject::with_name(mol, name)
}

#[test]
fn snapshot_shares_equal_copy_masks_and_projects_copy_differences() {
    let mut manager = SelectionManager::new();
    let rows = (0..4)
        .map(|copy| ("capsid", Some(copy), mask(5, &[1, 2])))
        .chain([("capsid", Some(7), mask(5, &[4]))])
        .chain([("ligand", None, mask(3, &[0]))])
        .chain([("ligand_empty", None, mask(3, &[]))])
        .collect();
    manager.define_snapshot("pocket", "pocket", rows);
    let entry = manager.get("pocket").unwrap();
    let members = &entry.members.0;

    let ObjectMembers::Copies { masks, .. } = &members["capsid"] else {
        panic!("expected copies")
    };
    assert_eq!(masks.len(), 2);
    assert!(matches!(members["ligand"], ObjectMembers::Explicit(_)));
    assert_eq!(entry.snapshot_atoms("ligand", Some(0)), None);
    assert!(!members.contains_key("ligand_empty"));
    assert_eq!(
        entry.snapshot_atoms("capsid", Some(3)),
        Some(&mask(5, &[1, 2]))
    );
    assert_eq!(
        entry.snapshot_atoms("capsid", Some(7)),
        Some(&mask(5, &[4]))
    );
    assert_eq!(entry.snapshot_atoms("capsid", Some(5)), None);
    assert_eq!(entry.snapshot_atoms("capsid", None), None);
    assert_eq!(entry.projected("capsid"), Some(&mask(5, &[1, 2, 4])));
    assert_eq!(entry.snapshot_atoms("ligand", None), Some(&mask(3, &[0])));
    assert_eq!(entry.projected("missing"), None);

    manager.define_snapshot("nothing", "none", Vec::new());
    let empty = manager.get("nothing").unwrap();
    assert_eq!(empty.projections().count(), 0);
}

#[test]
fn object_lifecycle_moves_fixed_membership() {
    let mut manager = SelectionManager::new();
    manager.define_snapshot(
        "sel",
        "x",
        vec![("a", None, mask(4, &[0, 2, 3])), ("b", None, mask(2, &[1]))],
    );
    let generation = manager.generation();

    manager.rename_object("a", "renamed");
    assert!(manager.generation() > generation);
    let entry = manager.get("sel").unwrap();
    assert_eq!(entry.projected("a"), None);
    assert_eq!(entry.projected("renamed"), Some(&mask(4, &[0, 2, 3])));

    let mut mol = test_molecule("renamed", 4).molecule().clone();
    let remap = mol.remove_atoms(&[patinae_mol::AtomIndex(0)]);
    manager.remap_object("renamed", &remap, mol.atom_count());
    assert_eq!(
        manager.get("sel").unwrap().projected("renamed"),
        Some(&mask(3, &[1, 2]))
    );

    let remap = mol.remove_atoms(&[patinae_mol::AtomIndex(1), patinae_mol::AtomIndex(2)]);
    manager.remap_object("renamed", &remap, mol.atom_count());
    assert_eq!(manager.get("sel").unwrap().projected("renamed"), None);

    manager.remove_object("b");
    assert_eq!(manager.get("sel").unwrap().projections().count(), 0);
    assert!(manager.contains("sel"));

    manager.define_snapshot("again", "x", vec![("c", None, mask(1, &[0]))]);
    manager.clear_objects();
    assert_eq!(manager.get("again").unwrap().projections().count(), 0);
}

#[test]
fn remap_merges_masks_that_become_equal() {
    let mut manager = SelectionManager::new();
    manager.define_snapshot(
        "sel",
        "x",
        vec![
            ("a", Some(0), mask(3, &[0, 1])),
            ("a", Some(1), mask(3, &[1])),
        ],
    );
    let mut mol = test_molecule("a", 3).molecule().clone();
    let remap = mol.remove_atoms(&[patinae_mol::AtomIndex(0)]);
    manager.remap_object("a", &remap, mol.atom_count());
    let members = &manager.get("sel").unwrap().members.0["a"];

    let ObjectMembers::Copies {
        masks,
        copies,
        union,
    } = members
    else {
        panic!("expected copies")
    };
    assert_eq!(masks, &[mask(2, &[0])]);
    assert_eq!(union, &masks[0]);
    assert_eq!(copies, &[(0, 0), (1, 0)]);
}

#[test]
fn materialize_matches_materialized_index_for_subset_groups() {
    use patinae_mol::{AtomIndex, InstanceGroup, ObjectInstance, IDENTITY_INSTANCE};

    let table = InstanceTable {
        groups: vec![
            InstanceGroup { indices: vec![] },
            InstanceGroup {
                indices: vec![1, 3],
            },
        ],
        copies: [0, 1, 0, 1]
            .map(|group| ObjectInstance {
                group,
                transform: IDENTITY_INSTANCE,
            })
            .to_vec(),
    };
    let source_count = 4;
    let rows = vec![
        ("a", Some(0), mask(4, &[0, 3])),
        ("a", Some(1), mask(4, &[1, 2, 3])),
        ("a", Some(3), mask(4, &[3])),
    ];
    let count = table.displayed_count(source_count).unwrap();
    let mut manager = SelectionManager::new();
    manager.define_snapshot("sel", "x", rows.clone());
    manager.materialize_object("a", &table, source_count, count);

    let mut expected = SelectionResult::none(count);
    for (_, copy, atoms) in &rows {
        for atom in atoms.indices() {
            if let Some(index) = table.materialized_index(copy.unwrap(), atom, source_count) {
                expected.set(index);
            }
        }
    }
    let entry = manager.get("sel").unwrap();
    assert_eq!(entry.snapshot_atoms("a", None), Some(&expected));
    assert_eq!(entry.projected("a"), Some(&expected));
    assert!(expected.contains(AtomIndex(11)));
    assert_eq!(expected.count(), 5);
}
