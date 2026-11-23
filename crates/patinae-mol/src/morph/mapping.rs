//! Atom correspondence and residue-local motion for morph trajectories.

use super::{graph, guides};

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::{is_amino_acid, residue_to_char, Atom, Element, ObjectMolecule};
use patinae_algos::{global_align, AlignedPair, AlignmentScoring};

use super::{Anchors, Pairing};
use patinae_algos::morph::GuideSegment;

pub(super) type Pairs = Vec<(usize, usize)>;
type ChainKey = (String, String);
pub(super) type Chains = BTreeMap<ChainKey, Vec<Residue>>;

pub(super) struct Mapping {
    pub(super) pairs: Pairs,
    pub(super) gaps: Vec<String>,
    pub(super) segments: Vec<GuideSegment>,
}

#[derive(Debug)]
pub(super) struct Residue {
    pub(super) number: i32,
    pub(super) insertion: char,
    pub(super) name: String,
    pub(super) atoms: Vec<usize>,
}

impl Residue {
    pub(super) fn label(&self) -> String {
        format!("{} {}{}", self.name, self.number, self.insertion)
            .trim_end()
            .into()
    }
}

pub(super) fn protein(atom: &Atom) -> bool {
    atom.state.flags.contains(crate::AtomFlags::PROTEIN) || is_amino_acid(&atom.residue.resn)
}

fn chains(mol: &ObjectMolecule) -> Chains {
    let mut grouped = BTreeMap::new();
    for (index, atom) in mol.atoms().enumerate().filter(|(_, atom)| protein(atom)) {
        let r = &atom.residue;
        grouped
            .entry((r.chain.clone(), r.segi.clone()))
            .or_insert_with(BTreeMap::new)
            .entry((r.resv, r.inscode, r.resn.clone()))
            .or_insert_with(Vec::new)
            .push(index);
    }
    grouped
        .into_iter()
        .map(|(key, residues)| {
            let residues = residues
                .into_iter()
                .map(|((number, insertion, name), atoms)| Residue {
                    number,
                    insertion,
                    name,
                    atoms,
                })
                .collect();
            (key, residues)
        })
        .collect()
}

fn guide_atom(atom: &Atom, anchors: Anchors) -> bool {
    let name = atom.name.trim();
    match anchors {
        Anchors::All => true,
        Anchors::Ca => protein(atom) && name == "CA" && atom.element == Element::Carbon,
        Anchors::Backbone => {
            protein(atom)
                && matches!(
                    (name, atom.element),
                    ("CA" | "C", Element::Carbon)
                        | ("N", Element::Nitrogen)
                        | ("O", Element::Oxygen)
                )
        }
    }
}

fn sequence(chain: &[Residue]) -> Vec<char> {
    chain.iter().map(|r| residue_to_char(&r.name)).collect()
}

fn protein_pairs(
    source: &ObjectMolecule,
    target: &ObjectMolecule,
    sources: &Chains,
    targets: &Chains,
    anchors: Anchors,
    residue_order: bool,
) -> Result<Pairs, String> {
    if residue_order
        && (matches!(anchors, Anchors::All) || sources.len() != 1 || targets.len() != 1)
    {
        return Err("pairs=residue_order requires backbone or CA anchors and one protein chain on each side".into());
    }
    if sources.len() != targets.len() {
        return Err(
            "Different numbers of protein chains. Select one chain on each side or specify pairs"
                .into(),
        );
    }
    let mut output = Vec::new();
    let mut used = HashSet::new();
    for (key, chain) in sources {
        let seq = sequence(chain);
        let other_key = if targets.contains_key(key) {
            key
        } else {
            let free: Vec<_> = targets
                .keys()
                .filter(|k| !sources.contains_key(*k) && !used.contains(*k))
                .collect();
            if free.len() == 1 {
                free[0]
            } else {
                let matching: Vec<_> = free
                    .into_iter()
                    .filter(|k| sequence(&targets[*k]) == seq)
                    .collect();
                if matching.len() != 1 {
                    return Err(format!("Ambiguous target chain for '{}'. Select one chain on each side or specify pairs",key.0));
                }
                matching[0]
            }
        };
        used.insert(other_key.clone());
        let other = &targets[other_key];
        let target_seq = sequence(other);
        if residue_order && seq.len() != target_seq.len() {
            return Err(format!(
                "pairs=residue_order requires equal residue counts, got {} and {}",
                seq.len(),
                target_seq.len()
            ));
        }
        let residue_pairs: Pairs = if residue_order || seq == target_seq {
            (0..seq.len()).map(|i| (i, i)).collect()
        } else {
            // The shared aligner keeps six full dynamic-programming matrices.
            if seq
                .len()
                .saturating_add(1)
                .saturating_mul(target_seq.len().saturating_add(1))
                > 8_000_000
            {
                return Err("Sequence alignment exceeds the morph workspace. Narrow the selection or specify pairs".into());
            }
            global_align(&seq, &target_seq, &AlignmentScoring::default())
                .pairs
                .into_iter()
                .filter_map(|p| match p {
                    AlignedPair::Match { source, target } => Some((source, target)),
                    _ => None,
                })
                .collect()
        };
        for (a, b) in residue_pairs {
            let src = &chain[a];
            let dst = &other[b];
            let mut names = HashMap::new();
            for &j in &dst.atoms {
                let atom = &target.atoms_slice()[j];
                if guide_atom(atom, anchors)
                    && names
                        .insert((atom.name.trim(), atom.element, atom.alt), j)
                        .is_some()
                {
                    return Err(format!(
                        "Duplicate atom '{}' in target residue {}. Specify pairs",
                        atom.name,
                        dst.label()
                    ));
                }
            }
            let mut count = 0;
            for &i in &src.atoms {
                let atom = &source.atoms_slice()[i];
                if !guide_atom(atom, anchors) {
                    continue;
                }
                if let Some(&j) = names.get(&(atom.name.trim(), atom.element, atom.alt)) {
                    output.push((i, j));
                    count += 1;
                } else if matches!(anchors, Anchors::All) {
                    return Err(format!(
                        "Missing target for {} {} (alt '{}') in residue {}",
                        src.label(),
                        atom.name,
                        atom.alt,
                        dst.label()
                    ));
                }
            }
            if count == 0 && !matches!(anchors, Anchors::All) {
                return Err(format!("No shared guide atoms for aligned residues {} and {}. Check the selection and alternate locations",src.label(),dst.label()));
            }
        }
    }
    Ok(output)
}

#[cfg(test)]
pub(super) fn map_atoms(
    source: &ObjectMolecule,
    target: &ObjectMolecule,
    identity: Option<&[Option<usize>]>,
    anchors: Anchors,
    explicit: Option<&str>,
) -> Result<Mapping, String> {
    map_atoms_with_coords(
        source,
        target,
        identity,
        anchors,
        explicit.map(str::parse).transpose()?.unwrap_or_default(),
        &[],
        &[],
    )
}

pub(super) fn map_atoms_with_coords(
    source: &ObjectMolecule,
    target: &ObjectMolecule,
    identity: Option<&[Option<usize>]>,
    anchors: Anchors,
    pairing: Pairing,
    source_coords: &[lin_alg::f32::Vec3],
    target_coords: &[lin_alg::f32::Vec3],
) -> Result<Mapping, String> {
    let all = matches!(anchors, Anchors::All);
    if all && source.atom_count() != target.atom_count() {
        return Err(format!("anchors=all requires a bijection, got {} source and {} target atoms. Select matching atoms on both sides",source.atom_count(),target.atom_count()));
    }
    let src_chains = chains(source);
    let dst_chains = chains(target);
    let mut pairs = if matches!(pairing, Pairing::ResidueOrder) {
        protein_pairs(source, target, &src_chains, &dst_chains, anchors, true)?
    } else if let Pairing::Explicit(pairs) = pairing {
        pairs
    } else if let Some(ids) = identity {
        ids.iter()
            .enumerate()
            .filter_map(|(i, j)| j.map(|j| (i, j)))
            .filter(|&(i, _)| guide_atom(&source.atoms_slice()[i], anchors))
            .collect()
    } else if !src_chains.is_empty() && !dst_chains.is_empty() {
        let mut paired = protein_pairs(source, target, &src_chains, &dst_chains, anchors, false)?;
        if all && source.atoms().any(|a| !protein(a)) {
            // Exact residue identifiers disambiguate repeated water/ligand names in complexes.
            let other = graph::named_nonprotein(source, target)?;
            paired.extend(other);
        }
        paired
    } else if all {
        graph::ligand_pairs(source, target)?
    } else {
        return Err("Protein guide modes require protein residues on both sides".into());
    };
    if pairs.is_empty() {
        return Err("No matching anchor atoms".into());
    }
    pairs.sort_unstable();
    let mut seen_src = HashSet::new();
    let mut seen_dst = HashSet::new();
    for &(i, j) in &pairs {
        if i >= source.atom_count() || j >= target.atom_count() {
            return Err(format!(
                "Atom pair outside the selected range: {}:{}",
                i.saturating_add(1),
                j.saturating_add(1)
            ));
        }
        if !seen_src.insert(i) || !seen_dst.insert(j) {
            return Err("An atom occurs more than once in the correspondence".into());
        }
        let a = &source.atoms_slice()[i];
        let b = &target.atoms_slice()[j];
        if !guide_atom(a, anchors)
            || !guide_atom(b, anchors)
            || a.element != b.element
            || (!all && a.name.trim() != b.name.trim())
        {
            return Err(format!(
                "Incompatible anchor pair {}:{} ({} to {})",
                i + 1,
                j + 1,
                a.name,
                b.name
            ));
        }
    }
    if all {
        if pairs.len() != source.atom_count() {
            let missing = source
                .atoms()
                .enumerate()
                .find(|(i, _)| !seen_src.contains(i))
                .map(|(i, a)| format!("{} ({}, {})", i + 1, a.residue.resn, a.name))
                .unwrap_or_default();
            return Err(format!("Incomplete anchors=all correspondence: matched {} of {} atoms; missing source atom {missing}",pairs.len(),source.atom_count()));
        }
        graph::validate_complete(source, target, &pairs)?;
        return Ok(Mapping {
            pairs,
            gaps: Vec::new(),
            segments: Vec::new(),
        });
    }
    if source.atoms().any(|a| !protein(a)) {
        return Err("Guide modes require a protein source selection. Select the protein separately from ligands and solvent".into());
    }
    let (segments, gaps) = guides::segments(
        source,
        target,
        &src_chains,
        &dst_chains,
        &pairs,
        anchors,
        (source_coords, target_coords),
    )?;
    Ok(Mapping {
        pairs,
        gaps,
        segments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AtomIndex, BondOrder};
    use lin_alg::f32::Vec3;

    fn mol(atoms: &[(&str, &str, i32, &str)]) -> ObjectMolecule {
        let mut m = ObjectMolecule::new("fixture");
        for &(name, resn, resi, elem) in atoms {
            let mut a = Atom::new(name, Element::from_symbol(elem).unwrap());
            a.set_residue(resn, resi, "A");
            m.add_atom(a);
        }
        m
    }

    fn bond(m: &mut ObjectMolecule, i: u32, j: u32) {
        m.add_bond(AtomIndex(i), AtomIndex(j), BondOrder::Single)
            .unwrap();
    }

    #[test]
    fn renamed_ligand_uses_connectivity_and_refuses_unlabeled_symmetry() {
        let mut a = mol(&[
            ("a", "LIG", 1, "C"),
            ("b", "LIG", 1, "C"),
            ("c", "LIG", 1, "O"),
        ]);
        let mut b = mol(&[
            ("d", "LIG", 1, "O"),
            ("e", "LIG", 1, "C"),
            ("f", "LIG", 1, "C"),
        ]);
        bond(&mut a, 0, 1);
        bond(&mut a, 1, 2);
        bond(&mut b, 2, 1);
        bond(&mut b, 1, 0);
        assert_eq!(
            map_atoms(&a, &b, None, Anchors::All, None).unwrap().pairs,
            vec![(0, 2), (1, 1), (2, 0)]
        );
        let mut c = mol(&[("a", "LIG", 1, "C"), ("b", "LIG", 1, "C")]);
        let mut d = mol(&[("x", "LIG", 1, "C"), ("y", "LIG", 1, "C")]);
        bond(&mut c, 0, 1);
        bond(&mut d, 0, 1);
        assert!(map_atoms(&c, &d, None, Anchors::All, None)
            .err()
            .unwrap()
            .contains("Ambiguous"));
        assert_eq!(
            map_atoms(&c, &d, None, Anchors::All, Some("1:2+2:1"))
                .unwrap()
                .pairs,
            vec![(0, 1), (1, 0)]
        );
        assert!(map_atoms(&c, &d, None, Anchors::All, Some("1:2+2:2")).is_err());
    }

    #[test]
    fn backbone_carries_sidechain_when_target_atoms_are_permuted() {
        let a = mol(&[
            ("CA", "PHE", 101, "C"),
            ("N", "PHE", 101, "N"),
            ("CB", "PHE", 101, "C"),
            ("C", "PHE", 101, "C"),
        ]);
        let b = mol(&[
            ("C", "VAL", 17, "C"),
            ("N", "VAL", 17, "N"),
            ("CA", "VAL", 17, "C"),
        ]);
        let mapping = map_atoms(&a, &b, None, Anchors::Backbone, None).unwrap();
        let p = [
            Vec3::new(0., 0., 0.),
            Vec3::new(0., 1., 0.),
            Vec3::new(-1., 0., 0.),
            Vec3::new(1., 0., 0.),
        ];
        let q = [
            Vec3::new(2., 1., 0.),
            Vec3::new(1., 0., 0.),
            Vec3::new(2., 0., 0.),
        ];
        let end = end_frame(&mapping, &p, &q);
        assert_eq!(mapping.pairs, vec![(0, 2), (1, 1), (3, 0)]);
        assert!((end[2] - Vec3::new(2., -1., 0.)).magnitude() < 0.00001);
    }

    #[test]
    fn source_gap_moves_between_nearest_guides_and_preserves_residue_shape() {
        let a = mol(&[
            ("CA", "ALA", 1, "C"),
            ("CA", "SER", 2, "C"),
            ("CB", "SER", 2, "C"),
            ("CA", "VAL", 3, "C"),
        ]);
        let b = mol(&[("CA", "ALA", 10, "C"), ("CA", "VAL", 11, "C")]);
        let m = map_atoms(&a, &b, None, Anchors::Ca, None).unwrap();
        assert_eq!(m.pairs, vec![(0, 0), (3, 1)]);
        assert!(m.gaps.iter().any(|g| g.contains("SER 2")));
        let p = [
            Vec3::new(0., 0., 0.),
            Vec3::new(2., 0., 0.),
            Vec3::new(2., 1., 0.),
            Vec3::new(4., 0., 0.),
        ];
        let q = [Vec3::new(0., 0., 0.), Vec3::new(6., 0., 0.)];
        let end = end_frame(&m, &p, &q);
        assert_eq!(end[1], Vec3::new(3., 0., 0.));
        assert_eq!(end[2], Vec3::new(3., 1., 0.));
    }

    #[test]
    fn source_break_prevents_unanchored_fragment_from_borrowing_a_guide() {
        let a = mol(&[("CA", "ALA", 1, "C"), ("CA", "ALA", 9, "C")]);
        let b = mol(&[("CA", "ALA", 1, "C")]);
        assert!(map_atoms(&a, &b, None, Anchors::Ca, Some("1:1"))
            .err()
            .unwrap()
            .contains("No guides for continuous segment"));
    }

    #[test]
    fn identity_and_complete_labels_do_not_use_record_position() {
        let a = mol(&[("O1", "LIG", 1, "O"), ("C1", "LIG", 1, "C")]);
        let b = mol(&[("C1", "LIG", 1, "C"), ("O1", "LIG", 1, "O")]);
        assert_eq!(
            map_atoms(&a, &b, None, Anchors::All, None).unwrap().pairs,
            vec![(0, 1), (1, 0)]
        );
        assert!(map_atoms(&a, &b, Some(&[Some(1), None]), Anchors::All, None).is_err());
    }

    #[test]
    fn ca_trace_break_is_detected_in_the_requested_coordinate_state() {
        let a = mol(&[("CA", "ALA", 1, "C"), ("CA", "ALA", 2, "C")]);
        let b = mol(&[("CA", "ALA", 1, "C")]);
        let p = [Vec3::new(0., 0., 0.), Vec3::new(21., 0., 0.)];
        let q = [Vec3::new(1., 0., 0.)];
        let err = map_atoms_with_coords(&a, &b, None, Anchors::Ca, "1:1".parse().unwrap(), &p, &q)
            .err()
            .unwrap();
        assert!(err.contains("No guides for continuous segment"));
    }

    #[test]
    fn ordered_guides_pair_by_residue_rank_then_atom_name() {
        let a = mol(&[
            ("CA", "ALA", 1, "C"),
            ("C", "ALA", 1, "C"),
            ("N", "ALA", 1, "N"),
            ("CA", "TYR", 2, "C"),
            ("C", "TYR", 2, "C"),
            ("N", "TYR", 2, "N"),
        ]);
        let b = mol(&[
            ("N", "TRP", 80, "N"),
            ("CA", "TRP", 80, "C"),
            ("C", "TRP", 80, "C"),
            ("N", "GLY", 81, "N"),
            ("CA", "GLY", 81, "C"),
            ("C", "GLY", 81, "C"),
        ]);
        let mode = Some("residue_order");
        assert_eq!(
            map_atoms(&a, &b, None, Anchors::Backbone, mode)
                .unwrap()
                .pairs,
            vec![(0, 1), (1, 2), (2, 0), (3, 4), (4, 5), (5, 3)]
        );
        assert!(map_atoms(&a, &b, None, Anchors::All, mode).is_err());
        assert!(map_atoms(&a, &mol(&[("CA", "ALA", 9, "C")]), None, Anchors::Ca, mode).is_err());
    }

    #[test]
    fn repeated_nucleotide_atom_names_are_disambiguated_by_residue() {
        let a = mol(&[("P", "DA", 1, "P"), ("P", "DA", 2, "P")]);
        let b = mol(&[("P", "DA", 2, "P"), ("P", "DA", 1, "P")]);
        assert_eq!(
            map_atoms(&a, &b, None, Anchors::All, None).unwrap().pairs,
            vec![(0, 1), (1, 0)]
        );
    }

    fn end_frame(m: &Mapping, source: &[Vec3], target: &[Vec3]) -> Vec<Vec3> {
        let path = patinae_algos::morph::Trajectory {
            source,
            target,
            pairs: &m.pairs,
            segments: &m.segments,
            internal_bonds: None,
            peptide: None,
        };
        let mut end = Vec::new();
        path.generate(0, |p| end = p.to_vec()).unwrap();
        end
    }
}
