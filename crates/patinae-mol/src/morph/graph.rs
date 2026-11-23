//! Topology checks and bounded chemical-graph correspondence for renamed ligands.

use super::mapping::{protein, Pairs};
use crate::{Atom, AtomIndex, ObjectMolecule};
use crate::{Bond, BondOrder, BondStereo, Chirality, Stereo};
use std::collections::HashMap;

fn compatible_atoms(a: &Atom, b: &Atom) -> bool {
    let known = |v| matches!(v, Chirality::R | Chirality::S);
    a.element == b.element
        && a.formal_charge == b.formal_charge
        && (!known(a.chirality) || !known(b.chirality) || a.chirality == b.chirality)
}

fn get_bond(mol: &ObjectMolecule, a: usize, b: usize) -> Option<&Bond> {
    mol.find_bond(AtomIndex(a as u32), AtomIndex(b as u32))
        .and_then(|i| mol.get_bond(i))
}

fn compatible_bonds(a: &Bond, b: &Bond) -> bool {
    (a.order == b.order || a.order == BondOrder::Unknown || b.order == BondOrder::Unknown)
        && (a.stereo == b.stereo
            || matches!(a.stereo, BondStereo::None | BondStereo::Either)
            || matches!(b.stereo, BondStereo::None | BondStereo::Either))
}

// SDF parity is relative to neighbor order, unlike the absolute R/S annotation.
fn parity_matches(
    source: &ObjectMolecule,
    target: &ObjectMolecule,
    map: &[usize],
    i: usize,
) -> bool {
    let a = source.atoms_slice()[i].stereo;
    let b = target.atoms_slice()[map[i]].stereo;
    if !matches!(a, Stereo::Odd | Stereo::Even) || !matches!(b, Stereo::Odd | Stereo::Even) {
        return true;
    }
    let mut neighbors = source.bonded_atoms(AtomIndex(i as u32));
    neighbors.sort_unstable_by_key(|idx| idx.0);
    if !(3..=4).contains(&neighbors.len()) {
        return a == b;
    }
    let mapped: Vec<_> = neighbors.iter().map(|idx| map[idx.as_usize()]).collect();
    let inversions: usize = mapped
        .iter()
        .enumerate()
        .map(|(k, v)| mapped[k + 1..].iter().filter(|&w| w < v).count())
        .sum();
    (a == b) == inversions.is_multiple_of(2)
}

pub(super) fn validate_complete(
    source: &ObjectMolecule,
    target: &ObjectMolecule,
    pairs: &[(usize, usize)],
) -> Result<(), String> {
    if source.bond_count() != target.bond_count() {
        return Err(format!(
            "Bond graphs differ ({} vs {} bonds)",
            source.bond_count(),
            target.bond_count()
        ));
    }
    let mut map = vec![0; source.atom_count()];
    for &(i, j) in pairs {
        if !compatible_atoms(&source.atoms_slice()[i], &target.atoms_slice()[j]) {
            return Err(format!(
                "Atom chemistry differs for pair {}:{}",
                i + 1,
                j + 1
            ));
        }
        map[i] = j;
    }
    for bond in source.bonds() {
        let (a, b) = (bond.atom1.as_usize(), bond.atom2.as_usize());
        if !get_bond(target, map[a], map[b]).is_some_and(|other| compatible_bonds(bond, other)) {
            return Err(format!(
                "Target bond missing or incompatible for source bond {}-{}",
                a + 1,
                b + 1
            ));
        }
    }
    if let Some(i) = (0..map.len()).find(|&i| !parity_matches(source, target, &map, i)) {
        return Err(format!("Stereochemistry differs at source atom {}", i + 1));
    }
    Ok(())
}

pub(super) fn named_nonprotein(
    source: &ObjectMolecule,
    target: &ObjectMolecule,
) -> Result<Pairs, String> {
    fn key(atom: &Atom) -> (&str, &str, i32, char, &str, &str, char) {
        let r = &atom.residue;
        (
            &r.chain,
            &r.segi,
            r.resv,
            r.inscode,
            &r.resn,
            atom.name.trim(),
            atom.alt,
        )
    }
    let mut names = HashMap::new();
    for (j, atom) in target.atoms().enumerate().filter(|(_, a)| !protein(a)) {
        if names.insert(key(atom), j).is_some() {
            return Err("Ambiguous ligand/solvent labels in target. Specify atom pairs".into());
        }
    }
    let mut pairs = Vec::new();
    for (i, atom) in source
        .atoms()
        .enumerate()
        .filter(|(_, atom)| !protein(atom))
    {
        let j = names.get(&key(atom)).ok_or(
            "Unmatched ligand or solvent in complex. Select components separately or specify atom pairs",
        )?;
        pairs.push((i, *j));
    }
    Ok(pairs)
}

pub(super) fn ligand_pairs(
    source: &ObjectMolecule,
    target: &ObjectMolecule,
) -> Result<Pairs, String> {
    let n = source.atom_count();
    let mut names = HashMap::new();
    let unique = target
        .atoms()
        .enumerate()
        .all(|(j, a)| names.insert((a.name.trim(), a.alt), j).is_none());
    if unique {
        let mut seen = vec![false; n];
        let proposed: Option<Pairs> = source
            .atoms()
            .enumerate()
            .map(|(i, a)| {
                let j = *names.get(&(a.name.trim(), a.alt))?;
                if seen[j] || !compatible_atoms(a, &target.atoms_slice()[j]) {
                    return None;
                }
                seen[j] = true;
                Some((i, j))
            })
            .collect();
        if let Some(pairs) = proposed {
            if validate_complete(source, target, &pairs).is_ok() {
                return Ok(pairs);
            }
        }
    }
    // Across multiple residues (e.g. RNA or waters), atom names alone repeat.
    if !unique && !source.atoms().any(protein) && !target.atoms().any(protein) {
        if let Ok(pairs) = named_nonprotein(source, target) {
            let unique = pairs
                .iter()
                .map(|(_, j)| *j)
                .collect::<std::collections::HashSet<_>>();
            if unique.len() == n && validate_complete(source, target, &pairs).is_ok() {
                return Ok(pairs);
            }
        }
    }
    if source.bond_count() != target.bond_count() {
        return Err("Ligand bond counts differ".into());
    }
    // Build a candidate list only for small-molecule graphs. Larger objects with
    // consistent atom names take the linear path above.
    if n.saturating_mul(n) > 1_000_000 {
        return Err("Renamed ligand is too large for graph matching. Specify atom pairs".into());
    }
    let degree = |m: &ObjectMolecule| {
        (0..n)
            .map(|i| m.bonded_atoms(AtomIndex(i as u32)).len())
            .collect::<Vec<_>>()
    };
    let sd = degree(source);
    let td = degree(target);
    let candidates: Vec<Vec<_>> = source
        .atoms()
        .enumerate()
        .map(|(i, a)| {
            target
                .atoms()
                .enumerate()
                .filter(|(j, b)| td[*j] == sd[i] && compatible_atoms(a, b))
                .map(|(j, _)| j)
                .collect()
        })
        .collect();
    let mut order: Vec<_> = (0..n).collect();
    order.sort_by_key(|&i| (candidates[i].len(), std::cmp::Reverse(sd[i])));
    if n == 0 || candidates[order[0]].is_empty() {
        return Err("Ligand graphs have no compatible atom mapping".into());
    }
    let mut map = vec![usize::MAX; n];
    let mut used = vec![false; n];
    let mut next = vec![0; n];
    let mut depth = 0;
    let mut first = None;
    let mut work = 0usize;
    loop {
        let i = order[depth];
        if next[depth] == candidates[i].len() {
            next[depth] = 0;
            if depth == 0 {
                break;
            }
            depth -= 1;
            let prev = order[depth];
            used[map[prev]] = false;
            map[prev] = usize::MAX;
            continue;
        }
        let j = candidates[i][next[depth]];
        next[depth] += 1;
        work += 1;
        if work > 1_000_000 {
            return Err("Ligand graph search exceeded its budget. Specify atom pairs".into());
        }
        if used[j] {
            continue;
        }
        let fits = source
            .bonded_atoms(AtomIndex(i as u32))
            .into_iter()
            .map(|v| v.as_usize())
            .filter(|&v| map[v] != usize::MAX)
            .all(|v| {
                get_bond(target, j, map[v])
                    .zip(get_bond(source, i, v))
                    .is_some_and(|(a, b)| compatible_bonds(a, b))
            });
        if !fits {
            continue;
        }
        map[i] = j;
        if depth + 1 == n {
            if (0..n).all(|v| parity_matches(source, target, &map, v)) {
                if first.is_some() {
                    return Err("Ambiguous ligand atom mapping (symmetry or repeated names). Specify atom pairs".into());
                }
                first = Some(map.iter().copied().enumerate().collect());
            }
            map[i] = usize::MAX;
        } else {
            used[j] = true;
            depth += 1;
        }
    }
    first.ok_or_else(|| "Ligand graphs have no compatible atom mapping".into())
}
