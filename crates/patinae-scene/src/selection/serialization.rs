//! Session file encoding of fixed selection membership.
//!
//! Masks are checked structurally while reading and against the scene before
//! they are expanded.

use patinae_select::SelectionResult;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use super::membership::{ObjectMembers, SelectionMembers};
use crate::object::{Object, ObjectRegistry};
use ahash::AHashMap;

/// One object's membership as written to a session file.
#[derive(Deserialize)]
struct WireObject {
    object: String,
    masks: Vec<WireMask>,
    #[serde(default)]
    shared: Option<u32>,
    #[serde(default)]
    copies: Vec<(u32, u32)>,
}

#[derive(Serialize)]
struct WireObjectRef<'a> {
    object: &'a str,
    masks: Vec<WireMask>,
    #[serde(skip_serializing_if = "Option::is_none")]
    shared: Option<u32>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    copies: &'a [(u32, u32)],
}

/// A mask as alternating unselected/selected run lengths or as packed bits.
#[derive(Serialize, Deserialize)]
struct WireMask {
    len: u32,
    /// Run lengths starting with unselected atoms; trailing unselected atoms are implicit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runs: Option<Vec<u32>>,
    /// Least-significant-bit-first bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bits: Option<PackedBits>,
}

#[derive(Debug, PartialEq)]
struct PackedBits(Vec<u8>);

impl Serialize for PackedBits {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(&self.0)
    }
}

impl<'de> Deserialize<'de> for PackedBits {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = PackedBits;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("packed selection bits")
            }

            fn visit_bytes<E: serde::de::Error>(self, bytes: &[u8]) -> Result<PackedBits, E> {
                Ok(PackedBits(bytes.to_vec()))
            }

            fn visit_byte_buf<E: serde::de::Error>(self, bytes: Vec<u8>) -> Result<PackedBits, E> {
                Ok(PackedBits(bytes))
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<PackedBits, A::Error> {
                let mut bytes = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(1 << 16));
                while let Some(byte) = seq.next_element()? {
                    bytes.push(byte);
                }
                Ok(PackedBits(bytes))
            }
        }
        deserializer.deserialize_bytes(Visitor)
    }
}

/// MessagePack size of an unsigned integer.
fn encoded_size(value: u32) -> usize {
    match value {
        0..=127 => 1,
        128..=255 => 2,
        256..=65535 => 3,
        _ => 5,
    }
}

impl WireMask {
    fn encode(mask: &SelectionResult) -> Self {
        let len = mask.atom_count();
        let len32 = u32::try_from(len).unwrap_or(u32::MAX);
        let bit_bytes = len.div_ceil(8);
        if let Some(runs) = Self::runs_within(mask, bit_bytes) {
            return Self {
                len: len32,
                runs: Some(runs),
                bits: None,
            };
        }
        let mut bytes = vec![0u8; bit_bytes];
        for index in mask.raw_indices() {
            bytes[index / 8] |= 1 << (index % 8);
        }
        Self {
            len: len32,
            runs: None,
            bits: Some(PackedBits(bytes)),
        }
    }

    /// Run lengths, or `None` as soon as they need more than `limit` bytes.
    fn runs_within(mask: &SelectionResult, limit: usize) -> Option<Vec<u32>> {
        let mut runs = Vec::new();
        let mut size = 0usize;
        let mut push = |runs: &mut Vec<u32>, gap: usize, run: usize| {
            for value in [gap, run] {
                let value = u32::try_from(value).ok()?;
                size += encoded_size(value);
                runs.push(value);
            }
            (size <= limit).then_some(())
        };
        let mut cursor = 0usize;
        let mut run: Option<(usize, usize)> = None;
        for index in mask.raw_indices() {
            match run {
                Some((start, end)) if index == end => run = Some((start, end + 1)),
                Some((start, end)) => {
                    push(&mut runs, start - cursor, end - start)?;
                    cursor = end;
                    run = Some((index, index + 1));
                }
                None => run = Some((index, index + 1)),
            }
        }
        if let Some((start, end)) = run {
            push(&mut runs, start - cursor, end - start)?;
        }
        Some(runs)
    }

    /// Checks the encoding without allocating the mask.
    fn check(&self) -> Result<(), String> {
        let len = self.len as usize;
        match (&self.runs, &self.bits) {
            (Some(runs), None) => {
                let total = runs
                    .iter()
                    .try_fold(0usize, |total, &run| total.checked_add(run as usize));
                if total.is_none_or(|total| total > len) {
                    return Err("selection runs exceed the atom count".into());
                }
            }
            (None, Some(PackedBits(bytes))) => {
                if bytes.len() != len.div_ceil(8) {
                    return Err("selection bits do not match the atom count".into());
                }
                let spare = (8 - len % 8) % 8;
                if bytes
                    .last()
                    .is_some_and(|&last| spare > 0 && last >> (8 - spare) != 0)
                {
                    return Err("selection bits exceed the atom count".into());
                }
            }
            _ => return Err("selection mask needs exactly one of runs or bits".into()),
        }
        Ok(())
    }

    /// Expands a mask accepted by [`Self::check`].
    fn decode(&self) -> SelectionResult {
        let len = self.len as usize;
        let mut mask = SelectionResult::none(len);
        if let Some(runs) = &self.runs {
            let mut cursor = 0usize;
            for (i, &run) in runs.iter().enumerate() {
                let end = (cursor + run as usize).min(len);
                if i % 2 == 1 {
                    mask.set_range(cursor..end);
                }
                cursor = end;
            }
        } else if let Some(PackedBits(bytes)) = &self.bits {
            for (byte_index, &byte) in bytes.iter().enumerate() {
                let mut byte = byte;
                while byte != 0 {
                    let index = byte_index * 8 + byte.trailing_zeros() as usize;
                    if index < len {
                        mask.set_index(index);
                    }
                    byte &= byte - 1;
                }
            }
        }
        mask
    }
}

impl WireObject {
    /// Structural checks that need neither the scene nor expanded masks.
    fn check(&self) -> Result<(), String> {
        let object = &self.object;
        if self.shared.is_some() && !self.copies.is_empty() {
            return Err(format!("mixed explicit and numbered rows for '{object}'"));
        }
        if self.masks.is_empty() {
            return Err(format!("selection members of '{object}' have no masks"));
        }
        for mask in &self.masks {
            mask.check()?;
        }
        if self.masks.windows(2).any(|w| w[0].len != w[1].len) {
            return Err(format!(
                "selection masks of '{object}' have different atom counts"
            ));
        }
        let mut used = vec![false; self.masks.len()];
        for index in self
            .shared
            .into_iter()
            .chain(self.copies.iter().map(|&(_, mask)| mask))
        {
            match used.get_mut(index as usize) {
                Some(used) => *used = true,
                None => return Err(format!("invalid selection copy rows for '{object}'")),
            }
        }
        if self.copies.windows(2).any(|w| w[0].0 >= w[1].0) || used.contains(&false) {
            return Err(format!("invalid selection copy rows for '{object}'"));
        }
        Ok(())
    }

    /// Matches saved rows to the scene object before expanding any mask.
    fn restore(&self, registry: &ObjectRegistry) -> Result<Option<ObjectMembers>, String> {
        let object = &self.object;
        let molecule = registry
            .get_molecule(object)
            .ok_or_else(|| format!("object '{object}' is missing"))?;
        let source_count = molecule.molecule().atom_count();
        if self.masks[0].len as usize != source_count {
            return Err(format!(
                "'{object}' has {source_count} atoms, the saved selection has {}",
                self.masks[0].len
            ));
        }
        let table = molecule.state().instances.as_ref();
        // Copies always carry their numbers; a row for every copy would skip subset checks.
        if table.is_some() && self.shared.is_some() {
            return Err(format!("copies of '{object}' need numbered rows"));
        }
        let copy_indices = |copy: u32| table.and_then(|table| table.copy_indices(copy));
        if let Some(&(copy, _)) = self
            .copies
            .iter()
            .find(|&&(copy, _)| copy_indices(copy).is_none())
        {
            return Err(format!("'{object}' has no copy {}", u64::from(copy) + 1));
        }
        if self.shared.is_some() {
            return Ok(ObjectMembers::explicit(self.masks[0].decode()));
        }
        let masks: Vec<_> = self
            .masks
            .iter()
            .map(|mask| mask.decode().into_shared())
            .collect();
        for &(copy, mask) in &self.copies {
            let indices = copy_indices(copy).unwrap_or_default();
            if !indices.is_empty()
                && masks[mask as usize]
                    .raw_indices()
                    .any(|atom| indices.binary_search(&(atom as u32)).is_err())
            {
                return Err(format!(
                    "the saved selection of '{object}' copy {} includes atoms outside the copy",
                    u64::from(copy) + 1
                ));
            }
        }
        Ok(ObjectMembers::copies(self.copies.iter().map(
            |&(copy, index)| (copy, masks[index as usize].clone()),
        )))
    }
}

impl Serialize for SelectionMembers {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().map(|(object, members)| {
            let (masks, shared, copies) = match members {
                ObjectMembers::Explicit(mask) => (std::slice::from_ref(mask), Some(0), &[][..]),
                ObjectMembers::Copies { masks, copies, .. } => {
                    (masks.as_slice(), None, copies.as_slice())
                }
            };
            WireObjectRef {
                object,
                masks: masks.iter().map(WireMask::encode).collect(),
                shared,
                copies,
            }
        }))
    }
}

/// File membership that passed the structural checks.
#[derive(Deserialize)]
#[serde(try_from = "Vec<WireObject>")]
struct CheckedWire(Vec<WireObject>);

impl TryFrom<Vec<WireObject>> for CheckedWire {
    type Error = String;

    fn try_from(objects: Vec<WireObject>) -> Result<Self, String> {
        let mut names = std::collections::HashSet::new();
        for object in &objects {
            object.check()?;
            if !names.insert(object.object.as_str()) {
                return Err(format!(
                    "duplicate selection members for '{}'",
                    object.object
                ));
            }
        }
        Ok(Self(objects))
    }
}

impl CheckedWire {
    /// Expands the membership once it matches `registry`.
    fn restore(&self, registry: &ObjectRegistry) -> Result<SelectionMembers, String> {
        let mut result = BTreeMap::new();
        for object in &self.0 {
            if let Some(members) = object.restore(registry)? {
                result.insert(object.object.clone(), members);
            }
        }
        Ok(SelectionMembers(result))
    }
}

/// Named selections as read from a session file, before they meet the scene.
#[derive(Deserialize)]
#[serde(rename = "SelectionManager")]
pub(crate) struct SavedSelections {
    selections: AHashMap<String, SavedEntry>,
}

#[derive(Deserialize)]
#[serde(rename = "SelectionEntry")]
struct SavedEntry {
    expression: String,
    visible: bool,
    /// Absent in files written before membership was stored.
    #[serde(default)]
    members: Option<CheckedWire>,
}

impl SavedSelections {
    /// Adds saved membership to `session` once it matches the scene, then
    /// resolves the entries saved without membership.
    ///
    /// # Errors
    /// Describes the first saved membership that does not match the scene.
    pub(crate) fn restore(self, session: &mut crate::Session) -> Result<(), String> {
        let mut legacy = Vec::new();
        for (name, entry) in self.selections {
            let Some(wire) = entry.members else {
                legacy.push((name, entry.expression, entry.visible));
                continue;
            };
            let members = wire
                .restore(&session.registry)
                .map_err(|error| format!("selection '{name}': {error}"))?;
            session
                .selections
                .insert(name, entry.expression, entry.visible, members);
        }
        session.import_selections(legacy);
        Ok(())
    }
}

#[cfg(test)]
use super::{
    membership::{mask, test_molecule},
    SelectionManager,
};
#[cfg(test)]
use patinae_mol::InstanceTable;

#[test]
fn run_collection_stops_once_packed_bits_are_smaller() {
    let alternating = (0..64).step_by(2).collect::<Vec<_>>();
    let limit = 64usize.div_ceil(8);
    assert_eq!(WireMask::runs_within(&mask(64, &alternating), limit), None);
    assert_eq!(
        WireMask::runs_within(&mask(64, &[3, 4, 5, 60]), limit),
        Some(vec![3, 3, 54, 1])
    );
    let wire = WireMask::encode(&mask(64, &alternating));
    assert_eq!(wire.bits, Some(PackedBits(vec![0x55; 8])));
    assert_eq!(wire.decode(), mask(64, &alternating));
}

#[test]
fn saved_membership_must_match_the_scene_before_expansion() {
    let registry = copies_registry();
    let runs = |len: u32| serde_json::json!({"len": len, "runs": [3, 1]});
    for (members, reason) in [
        (
            serde_json::json!([{"object": "missing", "masks": [runs(8)], "shared": 0}]),
            "missing",
        ),
        (
            serde_json::json!([{"object": "b", "masks": [runs(9)], "shared": 0}]),
            "8 atoms",
        ),
        (
            serde_json::json!([{"object": "b", "masks": [runs(8)], "copies": [[0, 0]]}]),
            "no copy 1",
        ),
        (
            serde_json::json!([{"object": "a", "masks": [runs(1000)], "copies": [[3, 0]]}]),
            "no copy 4",
        ),
        (
            serde_json::json!([{"object": "a", "masks": [{"len": 1000, "runs": [13, 1]}], "copies": [[2, 0]]}]),
            "outside the copy",
        ),
        (
            serde_json::json!([{"object": "a", "masks": [runs(1000)], "shared": 0}]),
            "numbered rows",
        ),
    ] {
        let wire: CheckedWire = serde_json::from_value(members).unwrap();
        let error = wire.restore(&registry).unwrap_err();
        assert!(error.contains(reason), "{error}");
    }
}

#[test]
fn malformed_membership_is_rejected() {
    for members in [
        serde_json::json!([{"object": "a", "masks": [{"len": 2, "runs": [1, 1]}], "shared": 0, "copies": [[0, 0]]}]),
        serde_json::json!([{"object": "a", "masks": [{"len": 2, "runs": [1, 2]}], "shared": 0}]),
        serde_json::json!([{"object": "a", "masks": [{"len": 9, "bits": [1]}], "shared": 0}]),
        serde_json::json!([{"object": "a", "masks": [{"len": 4, "bits": [16]}], "shared": 0}]),
        serde_json::json!([{"object": "a", "masks": [{"len": 2, "runs": [0, 1]}], "shared": 1}]),
        serde_json::json!([{"object": "a", "masks": [{"len": 2, "runs": [0, 1]}, {"len": 2, "runs": [1, 1]}], "shared": 0}]),
        serde_json::json!([{"object": "a", "masks": [{"len": 2}], "shared": 0}]),
        serde_json::json!([{"object": "a", "masks": [], "copies": []}]),
        serde_json::json!([
            {"object": "a", "masks": [{"len": 2, "runs": [0, 1]}], "shared": 0},
            {"object": "a", "masks": [{"len": 2, "runs": [0, 1]}], "shared": 0},
        ]),
    ] {
        assert!(serde_json::from_value::<CheckedWire>(members).is_err());
    }
}

#[cfg(test)]
fn copies_registry() -> ObjectRegistry {
    use crate::object::Object;
    use patinae_mol::{InstanceGroup, ObjectInstance, IDENTITY_INSTANCE};

    let mut assembly = test_molecule("a", 1000);
    assembly.state_mut().instances = Some(InstanceTable {
        groups: vec![
            InstanceGroup::default(),
            InstanceGroup {
                indices: vec![10, 11, 12, 900],
            },
        ],
        copies: [0, 0, 1]
            .map(|group| ObjectInstance {
                group,
                transform: IDENTITY_INSTANCE,
            })
            .to_vec(),
    });
    let mut registry = ObjectRegistry::new();
    registry.add(assembly);
    registry.add(test_molecule("b", 8));
    registry
}

#[test]
fn saved_selections_restore_membership_and_resolve_expression_only_entries() {
    let scattered = (0..400).filter(|i| i % 3 == 0).collect::<Vec<_>>();
    let mut manager = SelectionManager::new();
    manager.define_snapshot(
        "sel",
        "x",
        vec![
            ("a", Some(0), mask(1000, &[10, 11, 12, 900])),
            ("a", Some(1), mask(1000, &scattered)),
            ("a", Some(2), mask(1000, &[10, 11, 12, 900])),
            ("b", None, mask(8, &[7])),
        ],
    );
    manager.define_snapshot("empty", "none", Vec::new());

    let mut encoded = serde_json::to_value(&manager).unwrap();
    let objects = &encoded["selections"]["sel"]["members"];
    assert!(objects[0]["masks"][0]["runs"].is_array());
    assert!(objects[0]["masks"][1]["bits"].is_array());
    assert_eq!(
        encoded["selections"]["empty"]["members"],
        serde_json::json!([])
    );
    // Files written before membership was stored carry only the expression.
    encoded["selections"]["legacy"] =
        serde_json::json!({"expression": "chain A", "visible": false});

    let saved: SavedSelections = serde_json::from_value(encoded).unwrap();
    let mut session = crate::Session::new();
    session.registry = copies_registry();
    saved.restore(&mut session).unwrap();
    let restored = &session.selections;
    assert_eq!(
        restored.get("sel").unwrap().members,
        manager.get("sel").unwrap().members
    );
    assert_eq!(restored.get("empty").unwrap().projections().count(), 0);
    let legacy = restored.get("legacy").unwrap();
    assert_eq!(
        (legacy.expression.as_str(), legacy.visible),
        ("chain A", false)
    );
    assert_eq!(legacy.projections().count(), 0);
}
