//! Row-local groups, object expansion and bond traversal.

use std::borrow::Borrow;
use std::hash::Hash;
use std::sync::Arc;

use ahash::AHashSet;
use lin_alg::f32::Vec3;
use patinae_mol::{Atom, AtomIndex, ObjectMolecule};

use super::{
    single_molecule, EvalContext, EvalResult, Masks, Rows, SelectionExpr, SelectionResult,
};

impl<'r, 'a, R, C> Rows<'r, R, C>
where
    R: Borrow<EvalContext<'a>>,
    C: Fn(usize, AtomIndex) -> Option<Vec3>,
{
    /// Selects left atoms whose residue name occurs among right atoms of the same row.
    pub(super) fn like(
        &self,
        left: &SelectionExpr,
        right: &SelectionExpr,
        sel: &[usize],
    ) -> EvalResult<Masks> {
        let left = self.eval(left, sel)?;
        let right = self.eval(right, sel)?;
        Ok(sel
            .iter()
            .zip(left)
            .zip(&right)
            .map(|((&row, left), right)| {
                let ctx = self.ctx(row);
                let mut names = AHashSet::new();
                for_each_selected_atom(ctx, right, |atom, _| {
                    names.insert(atom.residue.resn.as_str());
                });
                let mut selected = SelectionResult::new(ctx.total_atoms());
                if !names.is_empty() {
                    for_each_selected_atom(ctx, &left, |atom, global| {
                        if names.contains(atom.residue.resn.as_str()) {
                            selected.set_index(global);
                        }
                    });
                }
                selected
            })
            .collect())
    }

    /// Expands to whole objects, including every copy of a selected object.
    pub(super) fn byobject(&self, inner: &SelectionExpr, sel: &[usize]) -> EvalResult<Masks> {
        let inner = self.eval(inner, sel)?;
        let objects: AHashSet<*const ObjectMolecule> = sel
            .iter()
            .zip(&inner)
            .filter(|(_, mask)| mask.any())
            .filter_map(|(&row, _)| single_molecule(self.ctx(row)).map(std::ptr::from_ref))
            .collect();
        Ok(sel
            .iter()
            .zip(inner)
            .map(|(&row, mask)| {
                let ctx = self.ctx(row);
                match single_molecule(ctx) {
                    Some(mol) if objects.contains(&std::ptr::from_ref(mol)) => self.physical(row),
                    Some(_) => SelectionResult::new(ctx.total_atoms()),
                    None => self.clip(row, byobject(ctx, &mask)),
                }
            })
            .collect())
    }
}

/// Visits selected atoms in ascending flattened order as `(molecule, offset, local index)`.
fn for_each_selected<'c>(
    ctx: &'c EvalContext,
    mask: &SelectionResult,
    mut visit: impl FnMut(&'c ObjectMolecule, usize, usize),
) {
    let mut parts = ctx.molecules_with_offsets();
    let Some((mut mol, mut offset)) = parts.next() else {
        return;
    };
    for global in mask.raw_indices() {
        while global >= offset + mol.atom_count() {
            let Some(next) = parts.next() else {
                return;
            };
            (mol, offset) = next;
        }
        visit(mol, offset, global - offset);
    }
}

/// Visits selected atoms with their flattened indices.
fn for_each_selected_atom<'c>(
    ctx: &'c EvalContext,
    mask: &SelectionResult,
    mut visit: impl FnMut(&'c Atom, usize),
) {
    for_each_selected(ctx, mask, |mol, offset, local| {
        if let Some(atom) = mol.get_atom(AtomIndex::from(local)) {
            visit(atom, offset + local);
        }
    });
}

/// Selects every atom whose group key matches a selected atom of the same molecule.
fn expand_groups<'c, K: Eq + Hash>(
    ctx: &'c EvalContext,
    inner: &SelectionResult,
    key: impl Fn(&'c Atom) -> K,
) -> SelectionResult {
    let mut result = SelectionResult::new(ctx.total_atoms());
    let mut chosen = inner.raw_indices().peekable();
    for (mol, offset) in ctx.molecules_with_offsets() {
        let end = offset + mol.atom_count();
        let atoms = mol.atoms_slice();
        // Hashing keeps expansion linear when many groups contain selected atoms.
        let mut selected = AHashSet::new();
        while let Some(global) = chosen.next_if(|&global| global < end) {
            if let Some(atom) = atoms.get(global - offset) {
                selected.insert(key(atom));
            }
        }
        if selected.is_empty() {
            continue;
        }
        // Atoms sharing one residue record share the key; equal keys may still recur apart.
        let mut start = offset;
        for run in atoms.chunk_by(|a, b| Arc::ptr_eq(&a.residue, &b.residue)) {
            if selected.contains(&key(&run[0])) {
                result.set_range(start..start + run.len());
            }
            start += run.len();
        }
    }
    result
}

/// Residue identity; residue name and `Arc` identity do not define membership.
fn residue_key(atom: &Atom) -> (&str, i32, char, &str) {
    (
        atom.residue.chain.as_str(),
        atom.residue.resv,
        atom.residue.inscode,
        atom.residue.segi.as_str(),
    )
}

/// Expand to complete residues
pub(super) fn byres(ctx: &EvalContext, inner: &SelectionResult) -> SelectionResult {
    expand_groups(ctx, inner, residue_key)
}

/// Expand to complete chains
pub(super) fn bychain(ctx: &EvalContext, inner: &SelectionResult) -> SelectionResult {
    expand_groups(ctx, inner, |atom| {
        (atom.residue.chain.as_str(), atom.residue.segi.as_str())
    })
}

/// Expand to complete segments
pub(super) fn bysegment(ctx: &EvalContext, inner: &SelectionResult) -> SelectionResult {
    expand_groups(ctx, inner, |atom| atom.residue.segi.as_str())
}

/// Expand to complete molecules of the context, testing each molecule once
fn byobject(ctx: &EvalContext, inner: &SelectionResult) -> SelectionResult {
    let mut result = SelectionResult::new(ctx.total_atoms());
    for (mol, offset) in ctx.molecules_with_offsets() {
        let atoms = offset..offset + mol.atom_count();
        if inner.any_in(atoms.clone()) {
            result.set_range(atoms);
        }
    }
    result
}

/// Expand to bonded fragments, connected only through physical atoms
pub(super) fn bymolecule(
    ctx: &EvalContext,
    inner: SelectionResult,
    domain: Option<&SelectionResult>,
) -> SelectionResult {
    let mut result = inner;
    let mut stack = Vec::new();
    for (mol, offset) in ctx.molecules_with_offsets() {
        let end = offset + mol.atom_count();
        stack.extend(
            result
                .raw_indices()
                .skip_while(|&atom| atom < offset)
                .take_while(|&atom| atom < end),
        );
        while let Some(atom) = stack.pop() {
            for bonded in mol.bonded_atoms_iter(AtomIndex::from(atom - offset)) {
                let bonded = offset + bonded.as_usize();
                if bonded < end
                    && !result.contains_index(bonded)
                    && domain.is_none_or(|domain| domain.contains_index(bonded))
                {
                    result.set_index(bonded);
                    stack.push(bonded);
                }
            }
        }
    }
    result
}

/// Select C-alpha atoms of residues
pub(super) fn bycalpha(ctx: &EvalContext, inner: &SelectionResult) -> SelectionResult {
    let residues = byres(ctx, inner);
    let mut result = SelectionResult::new(ctx.total_atoms());
    for_each_selected_atom(ctx, &residues, |atom, global| {
        if atom.is_ca() {
            result.set_index(global);
        }
    });
    result
}

/// Atoms bonded to the selection, excluding it
pub(super) fn neighbors(ctx: &EvalContext, inner: &SelectionResult) -> SelectionResult {
    let mut result = SelectionResult::new(ctx.total_atoms());
    for_each_selected(ctx, inner, |mol, offset, local| {
        for bonded in mol.bonded_atoms_iter(AtomIndex::from(local)) {
            let bonded = offset + bonded.as_usize();
            if !inner.contains_index(bonded) {
                result.set_index(bonded);
            }
        }
    });
    result
}

/// Expand the selection by up to `steps` bonds through physical atoms
pub(super) fn extend(
    ctx: &EvalContext,
    inner: SelectionResult,
    steps: u32,
    domain: Option<&SelectionResult>,
) -> SelectionResult {
    let mut result = inner;
    let mut frontier = result.clone();
    for _ in 0..steps {
        let mut added = neighbors(ctx, &frontier);
        added.subtract(&result);
        if let Some(domain) = domain {
            added.intersect_with(domain);
        }
        if added.is_empty() {
            break;
        }
        result.union_with(&added);
        frontier = added;
    }
    result
}
