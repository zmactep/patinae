//! Bind residue-local frames to paired protein atoms.
use super::mapping::{Chains, Residue};
use super::Anchors;
use crate::{AtomIndex, ObjectMolecule};
use lin_alg::f32::Vec3;
use patinae_algos::morph::{Guide, GuideSegment};
use std::collections::HashMap;
fn named(residue: &Residue, mol: &ObjectMolecule, name: &str) -> Option<usize> {
    residue
        .atoms
        .iter()
        .copied()
        .find(|&i| mol.atoms_slice()[i].name.trim() == name)
}

// A CA-only selection loses peptide bonds. In that case infer continuity
// conservatively from sequence adjacency and the distance across the junction.
fn consecutive(left: &Residue, right: &Residue, mol: &ObjectMolecule, coords: &[Vec3]) -> bool {
    if let (Some(c), Some(n)) = (named(left, mol, "C"), named(right, mol, "N")) {
        if mol.bond_count() > 0 {
            return mol
                .find_bond(AtomIndex(c as u32), AtomIndex(n as u32))
                .is_some();
        }
    }
    let same_number = left.number == right.number && left.insertion != right.insertion;
    if !same_number && left.number.checked_add(1) != Some(right.number) {
        return false;
    }
    let dist = named(left, mol, "CA")
        .zip(named(right, mol, "CA"))
        .and_then(|(i, j)| Some((*coords.get(i)? - *coords.get(j)?).magnitude()));
    dist.is_none_or(|d| d <= 4.6)
}

pub(super) fn segments(
    source: &ObjectMolecule,
    target: &ObjectMolecule,
    chains: &Chains,
    target_chains: &Chains,
    pairs: &[(usize, usize)],
    anchors: Anchors,
    coords: (&[Vec3], &[Vec3]),
) -> Result<(Vec<GuideSegment>, Vec<String>), String> {
    let by_source: HashMap<_, _> = pairs.iter().copied().collect();
    let mut target_segment = vec![0; target.atom_count()];
    let mut id = 0;
    for chain in target_chains.values() {
        for (k, residue) in chain.iter().enumerate() {
            if k == 0 || !consecutive(&chain[k - 1], residue, target, coords.1) {
                id += 1;
            }
            for &atom in &residue.atoms {
                target_segment[atom] = id;
            }
        }
    }
    let mut segments = Vec::new();
    let mut gaps = Vec::new();
    for ((chain, _), residues) in chains {
        let mut begin = 0;
        while begin < residues.len() {
            let mut end = begin + 1;
            while end < residues.len()
                && consecutive(&residues[end - 1], &residues[end], source, coords.0)
            {
                end += 1;
            }
            let segment = &residues[begin..end];
            let mut guides = Vec::new();
            let mut gap_start = None;
            for (k, r) in segment.iter().enumerate() {
                let mut named_pairs = HashMap::new();
                let mut target_res = None;
                for &i in &r.atoms {
                    if let Some(&j) = by_source.get(&i) {
                        let name = source.atoms_slice()[i].name.trim();
                        if named_pairs.insert(name, (i, j)).is_some() {
                            return Err(format!(
                                "More than one '{name}' guide in {}. Select one alternate location",
                                r.label()
                            ));
                        }
                        let atom = &target.atoms_slice()[j];
                        let key = &atom.residue;
                        if target_res.replace(key).is_some_and(|prev| prev != key) {
                            return Err(format!(
                                "Guides for {} map to multiple target residues",
                                r.label()
                            ));
                        }
                    }
                }
                if named_pairs.is_empty() {
                    gap_start.get_or_insert(k);
                    continue;
                }
                if let Some(start) = gap_start.take() {
                    gaps.push(format!(
                        "chain {chain} {} through {}: no target pairs",
                        segment[start].label(),
                        segment[k - 1].label()
                    ));
                }
                let center = *named_pairs.get("CA").ok_or_else(|| {
                    format!(
                        "Missing Cα guide in {}. Select matching backbone atoms",
                        r.label()
                    )
                })?;
                let directions = if matches!(anchors, Anchors::Backbone) {
                    let (Some(&n), Some(&c)) = (named_pairs.get("N"), named_pairs.get("C")) else {
                        return Err(format!("Missing N/Cα/C guide frame in {}. Select the complete backbone or use anchors=CA",r.label()));
                    };
                    if !named_pairs.contains_key("O") {
                        gaps.push(format!(
                            "chain {chain} {}: O omitted from anchors",
                            r.label()
                        ));
                    }
                    vec![n, c]
                } else {
                    Vec::new()
                };
                guides.push((k, Guide { center, directions }));
            }
            if let Some(start) = gap_start {
                gaps.push(format!(
                    "chain {chain} {} through {}: no target pairs",
                    segment[start].label(),
                    segment.last().unwrap().label()
                ));
            }
            if guides.is_empty() {
                return Err(format!(
                    "No guides for continuous segment of chain {chain} starting at {}",
                    segment[0].label()
                ));
            }
            if matches!(anchors, Anchors::Ca) {
                let centers: Vec<_> = guides.iter().map(|(_, g)| g.center).collect();
                for (p, (_, guide)) in guides.iter_mut().enumerate() {
                    // Take the nearest two distinct neighbors, preferring opposite sides.
                    let same_segment =
                        |&j: &usize| target_segment[centers[j].1] == target_segment[guide.center.1];
                    let left = p.checked_sub(1).filter(same_segment);
                    let right = (p + 1 < centers.len())
                        .then_some(p + 1)
                        .filter(same_segment);
                    let indices = match (left, right) {
                        (Some(l), Some(r)) => [Some(l), Some(r)],
                        (Some(l), None) => [Some(l), l.checked_sub(1).filter(same_segment)],
                        (None, Some(r)) => [
                            Some(r),
                            (r + 1 < centers.len())
                                .then_some(r + 1)
                                .filter(same_segment),
                        ],
                        _ => [None, None],
                    };
                    guide.directions = indices.into_iter().flatten().map(|j| centers[j]).collect();
                }
            }
            segments.push(GuideSegment {
                residues: segment.iter().map(|r| r.atoms.clone()).collect(),
                guides,
            });
            begin = end;
        }
    }
    Ok((segments, gaps))
}
