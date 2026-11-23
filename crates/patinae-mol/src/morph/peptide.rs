//! Identify peptide flanks and the atoms carried with each backbone frame.
use super::{mapping::Mapping, Endpoint};
use crate::{AtomIndex, Element};
use patinae_algos::morph::{PeptideResidue, PeptideSegment};
use std::collections::{HashMap, HashSet, VecDeque};

pub(super) fn bind(
    src: &Endpoint,
    tgt: &Endpoint,
    map: &Mapping,
    selected: &[usize],
    moving: bool,
) -> Result<PeptideSegment, String> {
    let mol = &src.topology;
    let mut membership = Vec::with_capacity(mol.atom_count());
    let mut residues: Vec<Vec<usize>> = Vec::new();
    let mut keys = HashMap::new();
    for (i, atom) in mol.atoms().enumerate() {
        let id = *keys
            .entry((&atom.residue.segi, &atom.residue.key))
            .or_insert_with(|| {
                residues.push(Vec::new());
                residues.len() - 1
            });
        membership.push(id);
        residues[id].push(i);
    }
    let mobile: HashSet<_> = selected.iter().map(|&i| membership[i]).collect();
    let mut prev = vec![None; residues.len()];
    let mut next = vec![None; residues.len()];
    let mut other_links = Vec::new();
    for bond in mol.bonds() {
        let (mut a, mut b) = (bond.atom1.as_usize(), bond.atom2.as_usize());
        if membership[a] == membership[b] {
            continue;
        }
        if mol.atoms_slice()[a].name.trim() == "N" {
            std::mem::swap(&mut a, &mut b);
        }
        let (c, n) = (&mol.atoms_slice()[a], &mol.atoms_slice()[b]);
        if c.name.trim() == "C"
            && n.name.trim() == "N"
            && c.element == Element::Carbon
            && n.element == Element::Nitrogen
            && c.residue.chain == n.residue.chain
            && c.residue.segi == n.residue.segi
        {
            let (from, to) = (membership[a], membership[b]);
            let extra_successor = next[from].replace(to).is_some();
            let extra_predecessor = prev[to].replace(from).is_some();
            if (extra_successor || extra_predecessor)
                && (mobile.contains(&from) || mobile.contains(&to))
            {
                return Err("branched or alternate peptide path. Select one conformer".into());
            }
        } else {
            other_links.push((membership[a], membership[b]));
        }
    }
    let starts: Vec<_> = mobile
        .iter()
        .copied()
        .filter(|&r| prev[r].is_none_or(|p| !mobile.contains(&p)))
        .collect();
    let [first] = starts.as_slice() else {
        return Err("loop must select a single continuous peptide segment".into());
    };
    let left = prev[*first].ok_or("missing peptide bond to left flank in source")?;
    let mut chain = vec![left];
    let mut current = *first;
    while mobile.contains(&current) && chain.len() <= mobile.len() {
        chain.push(current);
        current = next[current].ok_or("missing peptide bond to right flank in source")?;
    }
    if chain.len() != mobile.len() + 1 || current == left || mobile.contains(&current) {
        return Err("loop residues must form one continuous segment with distinct flanks".into());
    }
    chain.push(current);
    if other_links
        .iter()
        .any(|(a, b)| mobile.contains(a) || mobile.contains(b))
    {
        return Err("loop has additional covalent links that constrain its motion".into());
    }
    let mut pairs = vec![None; mol.atom_count()];
    for &(a, b) in &map.pairs {
        pairs[a] = Some(b);
    }
    let mut segment = Vec::with_capacity(chain.len());
    for &r in &chain {
        let atoms = &residues[r];
        let label = &mol.atoms_slice()[atoms[0]].residue.key;
        if mobile.contains(&r) && label.resn == "PRO" {
            return Err(format!("proline ring closure is unsupported at {label}"));
        }
        let mut triad = [0; 3];
        let mut dest = [0; 3];
        for (j, name) in ["N", "CA", "C"].into_iter().enumerate() {
            let mut matches = atoms
                .iter()
                .copied()
                .filter(|&i| mol.atoms_slice()[i].name.trim() == name);
            let i = matches
                .next()
                .ok_or_else(|| format!("missing {name} at {label}"))?;
            if matches.next().is_some() {
                return Err(format!(
                    "ambiguous {name} at {label}. Select a single alternate location"
                ));
            }
            triad[j] = i;
            dest[j] = pairs[i]
                .ok_or_else(|| format!("loop closure requires a matched {name} at {label}"))?;
        }
        segment.push(PeptideResidue {
            source: triad,
            target: dest,
            attached: atoms.clone(),
        });
    }
    for (topology, path) in [
        (
            mol,
            segment.iter().flat_map(|r| r.source).collect::<Vec<_>>(),
        ),
        (
            &tgt.topology,
            segment.iter().flat_map(|r| r.target).collect(),
        ),
    ] {
        let mol = topology;
        for edge in path.windows(2) {
            if mol
                .find_bond(AtomIndex(edge[0] as u32), AtomIndex(edge[1] as u32))
                .is_none()
            {
                return Err(format!(
                    "peptide path broken in '{}' at selection positions {} and {}",
                    mol.name,
                    edge[0] + 1,
                    edge[1] + 1
                ));
            }
        }
    }
    let mut fixed = Vec::new();
    if moving {
        // Carry each connected exterior with its flank. This keeps both *outer*
        // seams intact even if the unconstrained path moves that flank differently.
        let mut owner = vec![None; residues.len()];
        let mut queue = VecDeque::new();
        let mut edges = vec![Vec::new(); residues.len()];
        for bond in mol.bonds() {
            let (a, b) = (
                membership[bond.atom1.as_usize()],
                membership[bond.atom2.as_usize()],
            );
            if a != b && !mobile.contains(&a) && !mobile.contains(&b) {
                edges[a].push(b);
                edges[b].push(a);
            }
        }
        for side in [0, chain.len() - 1] {
            owner[chain[side]] = Some(side);
            queue.push_back((chain[side], side));
        }
        while let Some((r, side)) = queue.pop_front() {
            for &n in &edges[r] {
                match owner[n] {
                    Some(s) if s != side => {
                        return Err("moving flanks are covalently joined outside the loop".into())
                    }
                    Some(_) => (),
                    None => {
                        owner[n] = Some(side);
                        segment[side].attached.extend_from_slice(&residues[n]);
                        queue.push_back((n, side));
                    }
                }
            }
        }
    } else {
        for (i, &r) in membership.iter().enumerate() {
            if mobile.contains(&r) {
                continue;
            }
            if pairs[i].is_some_and(|j| (src.coords[i] - tgt.coords[j]).magnitude() > 0.0001) {
                return Err(format!("fixed environment differs at source atom {}. Align the endpoints or use flanks=moving",i+1));
            }
            fixed.push(i);
        }
    }
    Ok(PeptideSegment {
        residues: segment,
        fixed,
        moving_flanks: moving,
    })
}
