//! Secondary structure assignment bridge
//!
//! Extracts backbone data from an [`ObjectMolecule`], delegates to a
//! [`SecondaryStructureAssigner`] implementation in `patinae-algos`, and applies
//! the results back to the molecule.

use lin_alg::f32::Vec3;
use patinae_algos::dss::{
    BackboneResidue, Dssp, NoOp, PyMolDss, SecondaryStructureAssigner, SsType,
};
use patinae_settings::DssAlgorithm;

use crate::coordset::CoordSet;
use crate::index::AtomIndex;
use crate::molecule::ObjectMolecule;
use crate::residue::{atoms_same_residue, is_amino_acid};
use crate::secondary::SecondaryStructure;

// ============================================================================
// Public API
// ============================================================================

/// Create a secondary structure assigner from the `dss_algorithm` setting value.
pub fn assigner_for(algorithm: DssAlgorithm) -> Box<dyn SecondaryStructureAssigner> {
    match algorithm {
        DssAlgorithm::PyMol => Box::new(PyMolDss::default()),
        DssAlgorithm::Dssp => Box::new(Dssp::default()),
        DssAlgorithm::None => Box::new(NoOp),
    }
}

/// Assign secondary structure to a molecule using the given assigner.
///
/// Extracts backbone residue data, runs the assigner, and writes the resulting
/// secondary structure assignments back to each atom's `ss_type`.
///
/// Returns the number of atoms whose secondary structure was changed.
pub fn assign_secondary_structure(
    molecule: &mut ObjectMolecule,
    state: usize,
    assigner: &dyn SecondaryStructureAssigner,
) -> usize {
    let backbone = extract_backbone(molecule, state);
    if backbone.is_empty() {
        return 0;
    }

    let assignments = assigner.assign(&backbone);

    apply_ss(molecule, &backbone, &assignments)
}

// ============================================================================
// Backbone Extraction
// ============================================================================

fn extract_backbone(molecule: &ObjectMolecule, state: usize) -> Vec<BackboneResidue> {
    let Some(coord_set) = molecule.get_coord_set(state) else {
        return Vec::new();
    };

    let mut previous = None;
    molecule
        .residues()
        .filter(|r| is_amino_acid(r.resn()))
        .filter_map(|residue| {
            let (ca_idx, _) = residue.ca()?;
            let (n_idx, _) = residue.find_by_name("N")?;
            let (c_idx, carbon) = residue.find_by_name("C")?;
            let (o_idx, _) = residue.find_by_name("O")?;
            let backbone = BackboneResidue {
                ca: coord_set.get_atom_coord(ca_idx)?,
                n: coord_set.get_atom_coord(n_idx)?,
                c: coord_set.get_atom_coord(c_idx)?,
                o: coord_set.get_atom_coord(o_idx)?,
                bonded_to_prev: previous.is_some_and(|(chain, prev_c)| {
                    chain == residue.chain() && molecule.find_bond(prev_c, n_idx).is_some()
                }),
                nh_direction: compute_nh_direction(molecule, coord_set, n_idx),
                chain: residue.key.chain,
                resv: residue.key.resv,
            };
            previous = Some((carbon.residue.chain.as_str(), c_idx));
            Some(backbone)
        })
        .collect()
}

/// Compute the N-H bond direction for a nitrogen atom.
///
/// If an explicit hydrogen is bonded to N, uses the N→H direction.
/// Otherwise approximates from the average of heavy-atom bond directions.
fn compute_nh_direction(
    molecule: &ObjectMolecule,
    coord_set: &CoordSet,
    n_idx: AtomIndex,
) -> Option<Vec3> {
    let n_pos = coord_set.get_atom_coord(n_idx)?;
    let bonded: smallvec::SmallVec<[AtomIndex; 4]> = molecule.bonded_atoms_iter(n_idx).collect();
    if bonded.is_empty() {
        return None;
    }

    // Check if there's a bonded hydrogen — use its position directly
    for &b_idx in &bonded {
        if let Some(b_atom) = molecule.get_atom(b_idx) {
            if b_atom.is_hydrogen() {
                if let Some(h_pos) = coord_set.get_atom_coord(b_idx) {
                    let d = h_pos - n_pos;
                    let len = d.magnitude();
                    if len > 1e-6 {
                        return Some(d * (1.0 / len));
                    }
                }
            }
        }
    }

    // No hydrogen found — approximate from heavy atom geometry
    let mut avg_dir = Vec3::new(0.0, 0.0, 0.0);
    let mut count = 0;
    for &b_idx in &bonded {
        if let Some(b_pos) = coord_set.get_atom_coord(b_idx) {
            let d = b_pos - n_pos;
            let len = d.magnitude();
            if len > 1e-6 {
                avg_dir += d * (1.0 / len);
                count += 1;
            }
        }
    }
    if count == 0 {
        return None;
    }
    let h_dir = avg_dir * -1.0;
    let len = h_dir.magnitude();
    if len < 1e-6 {
        return None;
    }
    Some(h_dir * (1.0 / len))
}

// ============================================================================
// Apply Assignments
// ============================================================================

fn apply_ss(
    molecule: &mut ObjectMolecule,
    backbone: &[BackboneResidue],
    assignments: &[SsType],
) -> usize {
    let mut ss_map = ahash::AHashMap::with_capacity(backbone.len().min(assignments.len()));
    for (bb, &ss) in backbone.iter().zip(assignments.iter()) {
        ss_map.insert((bb.chain.as_str(), bb.resv), SecondaryStructure::from(ss));
    }

    let mut updated_count = 0;
    for atoms in molecule.atoms_slice_mut().chunk_by_mut(atoms_same_residue) {
        let residue = &atoms[0].residue;
        let key = (residue.chain.as_str(), residue.resv);
        if let Some(&ss) = ss_map.get(&key) {
            for atom in atoms {
                if atom.ss_type != ss {
                    atom.ss_type = ss;
                    updated_count += 1;
                }
            }
        }
    }

    updated_count
}

#[cfg(test)]
fn glycine_chain(residues: &[(&str, i32, char)]) -> ObjectMolecule {
    use crate::{Atom, AtomResidue, Element};
    use std::sync::Arc;

    let mut mol = ObjectMolecule::new("glycine");
    for &(chain, resv, insertion) in residues {
        let residue = Arc::new(AtomResidue::from_parts(chain, "GLY", resv, insertion, ""));
        for (name, element) in [
            ("N", Element::Nitrogen),
            ("CA", Element::Carbon),
            ("C", Element::Carbon),
            ("O", Element::Oxygen),
        ] {
            mol.add_atom(Atom::with_residue(name, element, Arc::clone(&residue)));
        }
    }
    mol.add_coord_set(CoordSet::from_coords(vec![0.0; 3 * mol.atom_count()]));
    mol
}

#[test]
fn backbone_checks_connectivity_between_complete_residues_in_the_same_chain() {
    use crate::BondOrder;

    let mut mol = glycine_chain(&[
        ("A", 1, ' '),
        ("A", 2, ' '),
        ("A", 3, ' '),
        ("A", 4, ' '),
        ("B", 5, ' '),
    ]);
    mol.atoms[7].name = "OXT".into(); // Residue 2 lacks O.
    mol.add_bond(AtomIndex(2), AtomIndex(8), BondOrder::Single)
        .unwrap();
    mol.add_bond(AtomIndex(14), AtomIndex(16), BondOrder::Single)
        .unwrap();

    let backbone = extract_backbone(&mol, 0);
    let links: Vec<_> = backbone
        .iter()
        .map(|r| (r.resv, r.bonded_to_prev))
        .collect();
    assert_eq!(links, [(1, false), (3, true), (4, false), (5, false)]);
    assert!(extract_backbone(&mol, 1).is_empty());
}

#[test]
fn apply_ss_uses_last_assignment_per_chain_and_number_and_counts_changes() {
    let mut mol = glycine_chain(&[("A", 1, ' '), ("A", 1, 'B'), ("B", 1, ' '), ("C", 1, ' ')]);
    let backbone = extract_backbone(&mol, 0);
    let assignments = [SsType::Loop, SsType::Sheet, SsType::Helix];
    assert_eq!(apply_ss(&mut mol, &backbone, &assignments), 12);
    assert_eq!(apply_ss(&mut mol, &backbone, &assignments), 0);
    for atom in mol.atoms() {
        let expected = match atom.residue.chain.as_str() {
            "A" => SecondaryStructure::Sheet,
            "B" => SecondaryStructure::Helix,
            _ => SecondaryStructure::Loop,
        };
        assert_eq!(atom.ss_type, expected);
    }
}
