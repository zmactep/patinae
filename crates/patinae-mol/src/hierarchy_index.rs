//! Compact, lazily-built hierarchy index for [`ObjectMolecule`](crate::ObjectMolecule).
//!
//! Groups contiguous atom runs by chain, residue `(resv, inscode)`, and
//! segment (`segi`). Each chain's residue spans are sorted by
//! `(resv, inscode, run.start)` so exact lookups, insertion codes, ranges, and
//! noncontiguous residues resolve via binary search.

use std::ops::Range;
use std::sync::Arc;

use ahash::AHashMap;

use crate::atom::Atom;

/// Half-open contiguous range of atom indices `[start, end)` within a molecule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtomRun {
    pub start: u32,
    pub end: u32,
}

impl AtomRun {
    #[inline]
    #[must_use]
    const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }

    #[inline]
    #[must_use]
    pub const fn as_range(self) -> Range<usize> {
        self.start as usize..self.end as usize
    }
}

/// Contiguous atom run belonging to a single `(resv, inscode)` within a chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResidueSpan {
    pub resv: i32,
    pub inscode: char,
    pub run: AtomRun,
}

/// Contiguous atom runs and sorted residue spans for one chain.
#[derive(Debug, Clone, Default)]
pub struct ChainIndex {
    runs: Vec<AtomRun>,
    residues: Vec<ResidueSpan>,
}

impl ChainIndex {
    /// Contiguous atom runs belonging to this chain.
    #[inline]
    #[must_use]
    pub fn runs(&self) -> &[AtomRun] {
        &self.runs
    }

    /// Residue spans whose `(resv, inscode)` lies in the inclusive range `start..=end`.
    #[inline]
    #[must_use]
    pub fn residues_between(&self, start: (i32, char), end: (i32, char)) -> &[ResidueSpan] {
        if start > end {
            return &[];
        }
        let lo = self
            .residues
            .partition_point(|r| (r.resv, r.inscode) < start);
        let hi = lo + self.residues[lo..].partition_point(|r| (r.resv, r.inscode) <= end);
        &self.residues[lo..hi]
    }
}

/// Compact run-based index of chains, residues, and segments in a molecule.
#[derive(Debug, Clone, Default)]
pub struct AtomHierarchyIndex {
    chains: AHashMap<Box<str>, ChainIndex>,
    segments: AHashMap<Box<str>, Vec<AtomRun>>,
}

#[inline]
fn push_coalesced_run(runs: &mut Vec<AtomRun>, run: AtomRun) {
    if let Some(last) = runs.last_mut() {
        if last.end == run.start {
            last.end = run.end;
            return;
        }
    }
    runs.push(run);
}

impl AtomHierarchyIndex {
    /// Build the hierarchy index from a molecule's atom slice in a single pass.
    #[must_use]
    pub(crate) fn from_atoms(atoms: &[Atom]) -> Self {
        let mut chains: AHashMap<Box<str>, ChainIndex> = AHashMap::new();
        let mut segments: AHashMap<Box<str>, Vec<AtomRun>> = AHashMap::new();
        let mut offset = 0u32;

        for chunk in atoms.chunk_by(|a, b| {
            Arc::ptr_eq(&a.residue, &b.residue)
                || (a.residue.key.chain == b.residue.key.chain
                    && a.residue.key.resv == b.residue.key.resv
                    && a.residue.key.inscode == b.residue.key.inscode
                    && a.residue.segi == b.residue.segi)
        }) {
            let start = offset;
            let end = start + chunk.len() as u32;
            offset = end;

            let res = &chunk[0].residue;
            let run = AtomRun::new(start, end);

            let chain_entry = if let Some(entry) = chains.get_mut(res.key.chain.as_str()) {
                entry
            } else {
                chains.entry(res.key.chain.as_str().into()).or_default()
            };
            push_coalesced_run(&mut chain_entry.runs, run);
            match chain_entry.residues.last_mut() {
                Some(last)
                    if (last.resv, last.inscode, last.run.end)
                        == (res.key.resv, res.key.inscode, start) =>
                {
                    last.run.end = end;
                }
                _ => chain_entry.residues.push(ResidueSpan {
                    resv: res.key.resv,
                    inscode: res.key.inscode,
                    run,
                }),
            }

            let seg_runs = if let Some(runs) = segments.get_mut(res.segi.as_str()) {
                runs
            } else {
                segments.entry(res.segi.as_str().into()).or_default()
            };
            push_coalesced_run(seg_runs, run);
        }

        for chain in chains.values_mut() {
            chain
                .residues
                .sort_unstable_by_key(|r| (r.resv, r.inscode, r.run.start));
        }

        Self { chains, segments }
    }

    /// Exact case-sensitive chain lookup.
    #[inline]
    #[must_use]
    pub fn chain(&self, name: &str) -> Option<&ChainIndex> {
        self.chains.get(name)
    }

    /// Iterate over all `(chain_name, ChainIndex)` pairs.
    #[inline]
    pub fn chains(&self) -> impl Iterator<Item = (&str, &ChainIndex)> {
        self.chains
            .iter()
            .map(|(name, chain)| (name.as_ref(), chain))
    }

    /// Exact case-sensitive segment (`segi`) lookup.
    #[inline]
    #[must_use]
    pub fn segment(&self, name: &str) -> Option<&[AtomRun]> {
        self.segments.get(name).map(Vec::as_slice)
    }

    /// Iterate over all `(segment_name, runs)` pairs.
    #[inline]
    pub fn segments(&self) -> impl Iterator<Item = (&str, &[AtomRun])> {
        self.segments
            .iter()
            .map(|(name, runs)| (name.as_ref(), runs.as_slice()))
    }
}

#[test]
fn hierarchy_index_handles_noncontiguous_runs_inscodes_and_mutation() {
    use crate::{AtomBuilder, AtomIndex, Element, ObjectMolecule};

    let mut mol = ObjectMolecule::new("noncontig");
    for (name, chain, resv, inscode, segi) in [
        ("N", "A", 10, ' ', "S1"),
        ("CA", "A", 10, ' ', "S1"),
        ("N", "A", 10, 'A', "S1"),
        ("CA", "B", 10, ' ', "S2"),
        ("CB", "A", 10, ' ', "S1"),
        ("O", "A", 5, ' ', "S2"),
    ] {
        mol.add_atom(
            AtomBuilder::new()
                .name(name)
                .element(Element::Carbon)
                .chain(chain)
                .resn("ALA")
                .resv(resv)
                .inscode(inscode)
                .segi(segi)
                .build(),
        );
    }

    let idx = mol.hierarchy_index();
    let chain_a = idx.chain("A").unwrap();
    assert_eq!(chain_a.runs(), &[AtomRun::new(0, 3), AtomRun::new(4, 6)]);
    assert_eq!(
        chain_a
            .residues_between((10, ' '), (10, ' '))
            .iter()
            .map(|s| s.run)
            .collect::<Vec<_>>(),
        vec![AtomRun::new(0, 2), AtomRun::new(4, 5)]
    );
    assert_eq!(
        chain_a
            .residues_between((10, 'A'), (10, 'A'))
            .iter()
            .map(|s| s.run)
            .collect::<Vec<_>>(),
        vec![AtomRun::new(2, 3)]
    );
    assert_eq!(
        chain_a
            .residues_between((10, '\0'), (10, char::MAX))
            .iter()
            .map(|s| s.run)
            .collect::<Vec<_>>(),
        vec![AtomRun::new(0, 2), AtomRun::new(4, 5), AtomRun::new(2, 3)]
    );
    assert_eq!(
        idx.segment("S2"),
        Some(&[AtomRun::new(3, 4), AtomRun::new(5, 6)][..])
    );

    let atom = mol.get_atom_mut(AtomIndex(3)).unwrap();
    let mut updated = (*atom.residue).clone();
    updated.key.chain = "C".to_string();
    atom.residue = Arc::new(updated);

    let rebuilt = mol.hierarchy_index();
    assert!(rebuilt.chain("B").is_none());
    assert_eq!(rebuilt.chain("C").unwrap().runs(), &[AtomRun::new(3, 4)]);
}
