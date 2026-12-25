//! Selection expression evaluator
//!
//! Expressions are evaluated over rows. A row is one evaluation context limited
//! to its physical atoms: a molecule, or one copy of an instanced molecule.
//! Every node result stays inside those atoms, so complements, grouping and
//! bond traversal never reach atoms that a copy lacks. Distance and coordinate
//! selectors compare positions across all rows. Single-context evaluation is
//! the one-row case with coordinates from the context state.

mod geometry;
mod groups;
mod hierarchy;
mod properties;

use ahash::AHashMap;
use lin_alg::f32::Vec3;
use patinae_mol::{AtomIndex, InstanceTable, ObjectMolecule};
use std::borrow::Borrow;

use crate::ast::SelectionExpr;
use crate::context::EvalContext;
use crate::error::{EvalError, EvalResult};
use crate::pattern::{IntSpec, Pattern};
use crate::result::SelectionResult;

use geometry::{checked_distance, StateCoords};
use groups::{bycalpha, bychain, bymolecule, byres, bysegment, extend, neighbors};
use hierarchy::ResidueQuery;
use properties::eval_leaf;

/// One mask per evaluated row, in row order.
type Masks = Vec<SelectionResult>;

/// Evaluate a selection expression against a context
pub fn evaluate(expr: &SelectionExpr, ctx: &EvalContext) -> EvalResult<SelectionResult> {
    if ctx.molecule_count() == 0 {
        return Err(EvalError::NoMolecules);
    }
    let coords = StateCoords::new(ctx);
    Rows::new(std::slice::from_ref(ctx), |_, atom| coords.get(atom))
        .evaluate(expr)?
        .pop()
        .ok_or_else(|| EvalError::Internal("missing row result".to_string()))
}

/// Evaluates an expression over physical scene rows.
///
/// Each row is, or borrows, a prepared context for one molecule or one copy of an instanced
/// molecule, with that row's state, named masks and labels. Copies of one
/// instanced molecule share the same `ObjectMolecule`; `byobject` expands to all
/// of them. `coord(row, atom)` returns the world position of an atom in a row.
/// Distance and coordinate selectors use it and therefore act across objects
/// and copies. All other selectors act within a row and never reach atoms
/// outside the row's copy. `first` and `last` follow row order.
///
/// Returns one source-indexed mask per row, in row order.
///
/// # Errors
/// Returns [`EvalError::NoMolecules`] without rows, [`EvalError::InvalidDistance`]
/// for a negative or non-finite radius, and the first other evaluation error.
/// A reference fails only when no row resolves it.
pub fn evaluate_scene<'a, R: Borrow<EvalContext<'a>>>(
    expr: &SelectionExpr,
    rows: &[R],
    coord: impl Fn(usize, AtomIndex) -> Option<Vec3>,
) -> EvalResult<Vec<SelectionResult>> {
    if rows.is_empty() {
        return Err(EvalError::NoMolecules);
    }
    Rows::new(rows, coord).evaluate(expr)
}

/// Atoms present in the context's active copy; `None` means every atom.
fn physical_atoms(ctx: &EvalContext) -> Option<SelectionResult> {
    let (Some(table), Some(copy)) = (ctx.instances, ctx.active_instance) else {
        return None;
    };
    let count = ctx.total_atoms();
    match table.copy_indices(copy) {
        Some([]) => None,
        Some(indices) => Some(SelectionResult::from_indices(
            count,
            indices.iter().map(|&index| AtomIndex(index)),
        )),
        None => Some(SelectionResult::none(count)),
    }
}

/// Inputs that fix copy-independent results of a single-molecule row.
#[derive(PartialEq, Eq, Hash)]
struct ClassKey {
    molecule: *const ObjectMolecule,
    state: usize,
    ignore_case: bool,
    ignore_case_chain: bool,
    palette: *const patinae_color::NamedPalette,
    copy_group: Option<(*const InstanceTable, u32)>,
}

impl ClassKey {
    fn of(ctx: &EvalContext) -> Option<Self> {
        let molecule = single_molecule(ctx)?;
        Some(Self {
            molecule: std::ptr::from_ref(molecule),
            state: ctx.effective_state(molecule),
            ignore_case: ctx.options.ignore_case,
            ignore_case_chain: ctx.options.ignore_case_chain,
            palette: std::ptr::from_ref(ctx.palette()),
            copy_group: match (ctx.instances, ctx.active_instance) {
                (Some(table), Some(copy)) => Some((
                    std::ptr::from_ref(table),
                    table
                        .copies
                        .get(copy as usize)
                        .map_or(u32::MAX, |instance| instance.group),
                )),
                _ => None,
            },
        })
    }
}

fn single_molecule<'c>(ctx: &'c EvalContext) -> Option<&'c ObjectMolecule> {
    (ctx.molecule_count() == 1)
        .then(|| ctx.first_molecule())
        .flatten()
}

/// Rows with their physical atoms and classes of rows with identical local inputs.
struct Rows<'r, R, C> {
    rows: &'r [R],
    coord: C,
    /// Class of each row. Rows of one class share molecule, state, matching
    /// options and physical atoms, so row-invariant nodes agree on them.
    class: Vec<usize>,
    /// Number of classes.
    class_count: usize,
    /// Physical atoms of each class; `None` means every atom.
    domains: Vec<Option<SelectionResult>>,
}

impl<'r, 'a, R, C> Rows<'r, R, C>
where
    R: Borrow<EvalContext<'a>>,
    C: Fn(usize, AtomIndex) -> Option<Vec3>,
{
    fn new(rows: &'r [R], coord: C) -> Self {
        if rows.len() == 1
            || rows
                .iter()
                .all(|ctx| ctx.borrow().active_instance.is_none())
        {
            // Only copies can share a class or need their physical domain clipped.
            return Self {
                rows,
                coord,
                class: Vec::new(),
                class_count: rows.len(),
                domains: physical_atoms(rows[0].borrow())
                    .map_or_else(Vec::new, |mask| vec![Some(mask)]),
            };
        }
        let mut keys = AHashMap::new();
        let mut class = Vec::with_capacity(rows.len());
        let mut domains = Vec::new();
        for ctx in rows.iter().map(Borrow::borrow) {
            let key = ClassKey::of(ctx);
            let shared = key.as_ref().and_then(|key| keys.get(key).copied());
            let position = shared.unwrap_or_else(|| {
                domains.push(physical_atoms(ctx));
                domains.len() - 1
            });
            if let (None, Some(key)) = (shared, key) {
                keys.insert(key, position);
            }
            class.push(position);
        }
        Self {
            rows,
            coord,
            class,
            class_count: domains.len(),
            domains,
        }
    }

    fn ctx(&self, row: usize) -> &EvalContext<'a> {
        self.rows[row].borrow()
    }

    fn evaluate(&self, expr: &SelectionExpr) -> EvalResult<Masks> {
        if self.rows.len() == 1 {
            return self.eval(expr, &[0]);
        }
        let rows: Vec<usize> = (0..self.rows.len()).collect();
        self.eval(expr, &rows)
    }

    fn domain(&self, row: usize) -> Option<&SelectionResult> {
        if self.class.is_empty() {
            return self.domains.first()?.as_ref();
        }
        self.domains[self.class[row]].as_ref()
    }

    fn clip(&self, row: usize, mut mask: SelectionResult) -> SelectionResult {
        if let Some(domain) = self.domain(row) {
            mask.intersect_with(domain);
        }
        mask
    }

    /// Replaces each row's mask with `apply(row, mask)` clipped to its physical atoms.
    fn clip_all(
        &self,
        sel: &[usize],
        masks: &mut Masks,
        apply: impl Fn(usize, SelectionResult) -> SelectionResult,
    ) {
        for (&row, mask) in sel.iter().zip(masks.iter_mut()) {
            *mask = self.clip(row, apply(row, std::mem::take(mask)));
        }
    }

    fn physical(&self, row: usize) -> SelectionResult {
        self.domain(row)
            .cloned()
            .unwrap_or_else(|| SelectionResult::all(self.ctx(row).total_atoms()))
    }

    fn for_each_physical(&self, row: usize, visit: impl FnMut(usize)) {
        match self.domain(row) {
            Some(domain) => domain.raw_indices().for_each(visit),
            None => (0..self.ctx(row).total_atoms()).for_each(visit),
        }
    }

    fn empty(&self, sel: &[usize]) -> Masks {
        sel.iter()
            .map(|&row| SelectionResult::new(self.ctx(row).total_atoms()))
            .collect()
    }

    /// Evaluates `expr` for the rows `sel`, once per class when rows cannot differ.
    fn eval(&self, expr: &SelectionExpr, sel: &[usize]) -> EvalResult<Masks> {
        if sel.len() > self.class_count && is_row_invariant(expr) {
            let mut slot = vec![usize::MAX; self.class_count];
            let mut shared_rows = Vec::with_capacity(self.class_count);
            for &row in sel {
                let class = self.class[row];
                if slot[class] == usize::MAX {
                    slot[class] = shared_rows.len();
                    shared_rows.push(row);
                }
            }
            let shared: Vec<_> = self
                .eval_node(expr, &shared_rows)?
                .into_iter()
                .map(SelectionResult::into_shared)
                .collect();
            return Ok(sel
                .iter()
                .map(|&row| shared[slot[self.class[row]]].clone())
                .collect());
        }
        self.eval_node(expr, sel)
    }

    fn eval_node(&self, expr: &SelectionExpr, sel: &[usize]) -> EvalResult<Masks> {
        use SelectionExpr as E;
        match expr {
            E::And(left, right) | E::In(left, right) => {
                if let Some(query) = matches!(expr, E::And(..))
                    .then(|| ResidueQuery::from_expr(expr))
                    .flatten()
                {
                    return self.leaf(sel, |ctx| Ok(query.select(ctx)));
                }
                let mut selected = self.eval(left, sel)?;
                for (mask, other) in selected.iter_mut().zip(self.eval(right, sel)?) {
                    mask.intersect_with(&other);
                }
                Ok(selected)
            }
            E::Or(..) => {
                let mut selected = self.empty(sel);
                self.append_union(expr, sel, &mut selected)?;
                self.clip_all(sel, &mut selected, |_, mask| mask);
                Ok(selected)
            }
            E::Not(inner) => self.unary(inner, sel, |_, mask, _| mask.complement()),
            E::Like(left, right) => self.like(left, right, sel),

            // Distance and coordinate selectors use positions of all rows.
            // `gap` keeps the `around` semantics.
            E::Around(dist, inner) | E::Gap(dist, inner) => {
                let dist = checked_distance(*dist)?;
                let targets = self.eval(inner, sel)?;
                Ok(self.around(sel, dist, &targets))
            }
            E::Expand(dist, inner) => {
                let dist = checked_distance(*dist)?;
                let mut selected = self.eval(inner, sel)?;
                let around = self.around(sel, dist, &selected);
                for (mask, near) in selected.iter_mut().zip(&around) {
                    mask.union_with(near);
                }
                Ok(selected)
            }
            E::Within(dist, source, target) | E::NearTo(dist, source, target) => {
                let dist = checked_distance(*dist)?;
                let sources = self.eval(source, sel)?;
                let targets = self.eval(target, sel)?;
                Ok(self.within(sel, dist, &sources, &targets))
            }
            E::Beyond(dist, source, target) => {
                let dist = checked_distance(*dist)?;
                let mut sources = self.eval(source, sel)?;
                let targets = self.eval(target, sel)?;
                let near = self.within(sel, dist, &sources, &targets);
                for (mask, near) in sources.iter_mut().zip(&near) {
                    mask.subtract(near);
                }
                Ok(sources)
            }
            E::X(op, value) => Ok(self.coordinate(sel, |p| op.compare_f32(p.x, *value))),
            E::Y(op, value) => Ok(self.coordinate(sel, |p| op.compare_f32(p.y, *value))),
            E::Z(op, value) => Ok(self.coordinate(sel, |p| op.compare_f32(p.z, *value))),

            // Grouping and bonds stay within each row's physical atoms.
            E::Extend(steps, inner) => self.unary(inner, sel, |ctx, mask, domain| {
                extend(ctx, mask, *steps, domain)
            }),
            E::ByRes(inner) => self.unary(inner, sel, |ctx, mask, _| byres(ctx, &mask)),
            E::ByChain(inner) => self.unary(inner, sel, |ctx, mask, _| bychain(ctx, &mask)),
            E::BySegment(inner) => self.unary(inner, sel, |ctx, mask, _| bysegment(ctx, &mask)),
            E::ByMolecule(inner) | E::ByFragment(inner) => {
                self.unary(inner, sel, |ctx, mask, domain| {
                    bymolecule(ctx, mask, domain)
                })
            }
            E::ByCAlpha(inner) => self.unary(inner, sel, |ctx, mask, _| bycalpha(ctx, &mask)),
            // Ring and unit-cell grouping are not implemented; they return the input.
            E::ByRing(inner) | E::ByCell(inner) => self.eval(inner, sel),
            E::Neighbor(inner) => self.unary(inner, sel, |ctx, mask, _| neighbors(ctx, &mask)),
            E::BoundTo(inner) => self.unary(inner, sel, |ctx, mut mask, _| {
                let bonded = neighbors(ctx, &mask);
                mask.union_with(&bonded);
                mask
            }),
            E::ByObject(inner) => self.byobject(inner, sel),
            E::First(inner) => self.single_atom(inner, sel, true),
            E::Last(inner) => self.single_atom(inner, sel, false),
            E::Instance(spec) => Ok(sel
                .iter()
                .map(|&row| self.eval_instance(row, spec))
                .collect()),
            E::Selection(name) => self.reference(name, sel),
            _ => self.leaf(sel, |ctx| eval_leaf(expr, ctx)),
        }
    }

    /// An active row already has its physical domain. Only an unbound context
    /// needs to traverse the table and combine several copies.
    fn eval_instance(&self, row: usize, spec: &IntSpec) -> SelectionResult {
        let ctx = self.ctx(row);
        match ctx.active_instance {
            None => properties::instance_union(ctx, spec),
            Some(copy)
                if ctx.instances.is_some()
                    && copy < i32::MAX as u32
                    && spec.matches(copy as i32 + 1) =>
            {
                self.physical(row)
            }
            Some(_) => SelectionResult::none(ctx.total_atoms()),
        }
    }

    fn leaf(
        &self,
        sel: &[usize],
        select: impl Fn(&EvalContext) -> EvalResult<SelectionResult>,
    ) -> EvalResult<Masks> {
        sel.iter()
            .map(|&row| Ok(self.clip(row, select(self.ctx(row))?)))
            .collect()
    }

    fn unary(
        &self,
        inner: &SelectionExpr,
        sel: &[usize],
        apply: impl Fn(&EvalContext, SelectionResult, Option<&SelectionResult>) -> SelectionResult,
    ) -> EvalResult<Masks> {
        let mut selected = self.eval(inner, sel)?;
        self.clip_all(sel, &mut selected, |row, mask| {
            apply(self.ctx(row), mask, self.domain(row))
        });
        Ok(selected)
    }

    /// Appends disjuncts directly to the destination masks. A union of residues
    /// from different chains needs only one allocation per row.
    fn append_union(
        &self,
        expr: &SelectionExpr,
        sel: &[usize],
        selected: &mut Masks,
    ) -> EvalResult<()> {
        if let SelectionExpr::Or(left, right) = expr {
            self.append_union(left, sel, selected)?;
            self.append_union(right, sel, selected)?;
        } else if let Some(query) = ResidueQuery::from_expr(expr) {
            for (&row, mask) in sel.iter().zip(selected.iter_mut()) {
                query.select_into(self.ctx(row), mask);
            }
        } else {
            for (mask, other) in selected.iter_mut().zip(self.eval(expr, sel)?) {
                mask.union_with(&other);
            }
        }
        Ok(())
    }

    /// Resolves a name to each row's named mask, or else to matching objects.
    fn reference(&self, name: &str, sel: &[usize]) -> EvalResult<Masks> {
        let mut model = None;
        let mut found = false;
        let mut selected = Vec::with_capacity(sel.len());
        for &row in sel {
            let ctx = self.ctx(row);
            let mask = match ctx.get_selection(name) {
                Some(mask) if mask.atom_count() == ctx.total_atoms() => {
                    found = true;
                    mask.clone()
                }
                Some(mask) => {
                    return Err(EvalError::Internal(format!(
                        "selection '{name}' covers {} atoms, expected {}",
                        mask.atom_count(),
                        ctx.total_atoms()
                    )))
                }
                None => {
                    let model = model.get_or_insert_with(|| Pattern::Exact(name.to_string()));
                    let mask = hierarchy::model(ctx, model)?;
                    found |= mask.any();
                    mask
                }
            };
            selected.push(self.clip(row, mask));
        }
        if found {
            Ok(selected)
        } else {
            Err(EvalError::SelectionNotFound(name.to_string()))
        }
    }

    /// Keeps the first or last selected atom in row order.
    fn single_atom(&self, inner: &SelectionExpr, sel: &[usize], first: bool) -> EvalResult<Masks> {
        let mut selected = self.eval(inner, sel)?;
        let chosen = if first {
            selected.iter().position(SelectionResult::any)
        } else {
            selected.iter().rposition(SelectionResult::any)
        };
        for (position, mask) in selected.iter_mut().enumerate() {
            let atom = match (Some(position) == chosen, first) {
                (false, _) => None,
                (true, true) => mask.first(),
                (true, false) => mask.last(),
            };
            mask.clear();
            if let Some(atom) = atom {
                mask.set(atom);
            }
        }
        Ok(selected)
    }
}

/// Whether rows of one class always agree on `expr`.
///
/// Named masks, labels and copy identity differ between copies; positions are
/// per-copy world coordinates; `first` and `last` depend on row order. Every
/// other selector reads only the molecule, state, options and physical atoms.
fn is_row_invariant(expr: &SelectionExpr) -> bool {
    use SelectionExpr as E;
    // Keep this match exhaustive so new selectors must declare their dependencies.
    match expr {
        E::And(..)
        | E::Or(..)
        | E::In(..)
        | E::Like(..)
        | E::Not(_)
        | E::Extend(..)
        | E::ByRes(_)
        | E::ByChain(_)
        | E::ByObject(_)
        | E::ByMolecule(_)
        | E::BySegment(_)
        | E::ByFragment(_)
        | E::ByCAlpha(_)
        | E::ByRing(_)
        | E::ByCell(_)
        | E::Neighbor(_)
        | E::BoundTo(_) => expr.children().all(is_row_invariant),
        E::Name(_)
        | E::Resn(_)
        | E::Resi(_)
        | E::Chain(_)
        | E::Segi(_)
        | E::Elem(_)
        | E::Alt(_)
        | E::Model(_)
        | E::Index(_)
        | E::Id(_)
        | E::Rank(_)
        | E::SecondaryStructure(_)
        | E::State(_)
        | E::Flag(_)
        | E::Rep(_)
        | E::Color(_)
        | E::CartoonColor(_)
        | E::RibbonColor(_)
        | E::Custom(_)
        | E::TextType(_)
        | E::NumericType(_)
        | E::Stereo(_)
        | E::PepSeq(_)
        | E::BFactor(..)
        | E::Occupancy(..)
        | E::PartialCharge(..)
        | E::FormalCharge(..)
        | E::Property(..)
        | E::Macro(_)
        | E::All
        | E::None
        | E::Visible
        | E::Enabled
        | E::Hydrogens
        | E::Hetatm
        | E::Bonded
        | E::Polymer
        | E::PolymerProtein
        | E::PolymerNucleic
        | E::Organic
        | E::Inorganic
        | E::Solvent
        | E::Metals
        | E::Backbone
        | E::Sidechain
        | E::Donors
        | E::Acceptors
        | E::Delocalized
        | E::Fixed
        | E::Restrained
        | E::Masked
        | E::Protected
        | E::Present
        | E::Guide
        | E::Origin
        | E::Center => true,
        E::Instance(_)
        | E::Label(_)
        | E::Selection(_)
        | E::First(_)
        | E::Last(_)
        | E::X(..)
        | E::Y(..)
        | E::Z(..)
        | E::Around(..)
        | E::Expand(..)
        | E::Gap(..)
        | E::Within(..)
        | E::Beyond(..)
        | E::NearTo(..) => false,
    }
}

#[cfg(test)]
use patinae_mol::{Atom, CoordSet};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pattern::ResiSpec;
    use patinae_mol::{AtomFlags, AtomResidue, BondOrder, Element, ObjectMolecule};
    use std::sync::Arc;

    fn create_test_molecule() -> ObjectMolecule {
        let mut mol = ObjectMolecule::new("test");

        // Create shared residues
        let ala_res = Arc::new(AtomResidue::from_parts("A", "ALA", 1, ' ', ""));
        let gly_res = Arc::new(AtomResidue::from_parts("A", "GLY", 2, ' ', ""));

        // Create a simple peptide-like structure
        let atoms = vec![
            ("N", ala_res.clone(), Element::Nitrogen),
            ("CA", ala_res.clone(), Element::Carbon),
            ("C", ala_res.clone(), Element::Carbon),
            ("O", ala_res.clone(), Element::Oxygen),
            ("N", gly_res.clone(), Element::Nitrogen),
            ("CA", gly_res.clone(), Element::Carbon),
            ("C", gly_res.clone(), Element::Carbon),
            ("O", gly_res.clone(), Element::Oxygen),
            ("H", gly_res.clone(), Element::Hydrogen),
        ];

        for (name, residue, elem) in atoms {
            let mut atom = Atom::new(name, elem);
            atom.residue = residue;
            atom.state.flags = AtomFlags::PROTEIN;
            mol.add_atom(atom);
        }

        // Add some bonds
        mol.add_bond(AtomIndex(0), AtomIndex(1), BondOrder::Single)
            .ok();
        mol.add_bond(AtomIndex(1), AtomIndex(2), BondOrder::Single)
            .ok();
        mol.add_bond(AtomIndex(2), AtomIndex(3), BondOrder::Double)
            .ok();
        mol.add_bond(AtomIndex(2), AtomIndex(4), BondOrder::Single)
            .ok();
        mol.add_bond(AtomIndex(4), AtomIndex(5), BondOrder::Single)
            .ok();
        mol.add_bond(AtomIndex(5), AtomIndex(6), BondOrder::Single)
            .ok();
        mol.add_bond(AtomIndex(6), AtomIndex(7), BondOrder::Double)
            .ok();
        mol.add_bond(AtomIndex(5), AtomIndex(8), BondOrder::Single)
            .ok();

        // Add coordinates
        let coords = vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.5, 0.0, 0.0),
            Vec3::new(2.5, 1.0, 0.0),
            Vec3::new(2.5, 2.0, 0.0),
            Vec3::new(3.5, 0.5, 0.0),
            Vec3::new(4.5, 1.5, 0.0),
            Vec3::new(5.5, 1.0, 0.0),
            Vec3::new(6.5, 1.5, 0.0),
            Vec3::new(4.5, 2.5, 0.0),
        ];
        mol.add_coord_set(CoordSet::from_vec3(&coords));

        mol
    }

    #[test]
    fn test_eval_all() {
        let mol = create_test_molecule();
        let ctx = EvalContext::single(&mol);
        let result = evaluate(&SelectionExpr::All, &ctx).unwrap();
        assert_eq!(result.count(), 9);
    }

    #[test]
    fn test_eval_none() {
        let mol = create_test_molecule();
        let ctx = EvalContext::single(&mol);
        let result = evaluate(&SelectionExpr::None, &ctx).unwrap();
        assert_eq!(result.count(), 0);
    }

    #[test]
    fn test_eval_name() {
        let mol = create_test_molecule();
        let ctx = EvalContext::single(&mol);
        let expr = SelectionExpr::Name(Pattern::Exact("CA".to_string()));
        let result = evaluate(&expr, &ctx).unwrap();
        assert_eq!(result.count(), 2); // Two CA atoms
    }

    #[test]
    fn label_predicate_uses_context_labels_not_atom_render_state() {
        let mut mol = create_test_molecule();
        mol.get_atom_mut(AtomIndex(0)).unwrap().repr.label = "legacy".to_string();
        let mut ctx = EvalContext::single(&mol);
        ctx.add_atom_label(1, "semantic");

        let semantic = SelectionExpr::Label(Pattern::Exact("semantic".to_string()));
        let semantic_result = evaluate(&semantic, &ctx).unwrap();
        assert_eq!(
            semantic_result.indices().collect::<Vec<_>>(),
            vec![AtomIndex(1)]
        );

        let legacy = SelectionExpr::Label(Pattern::Exact("legacy".to_string()));
        assert_eq!(evaluate(&legacy, &ctx).unwrap().count(), 0);
    }

    #[test]
    fn test_eval_resn() {
        let mol = create_test_molecule();
        let ctx = EvalContext::single(&mol);
        let expr = SelectionExpr::Resn(Pattern::Exact("ALA".to_string()));
        let result = evaluate(&expr, &ctx).unwrap();
        assert_eq!(result.count(), 4); // ALA has 4 atoms
    }

    #[test]
    fn test_eval_resi() {
        let mol = create_test_molecule();
        let ctx = EvalContext::single(&mol);
        let expr = SelectionExpr::Resi(ResiSpec::single(2));
        let result = evaluate(&expr, &ctx).unwrap();
        assert_eq!(result.count(), 5); // GLY has 5 atoms
    }

    #[test]
    fn test_eval_and() {
        let mol = create_test_molecule();
        let ctx = EvalContext::single(&mol);
        let expr = SelectionExpr::And(
            Box::new(SelectionExpr::Name(Pattern::Exact("CA".to_string()))),
            Box::new(SelectionExpr::Resn(Pattern::Exact("ALA".to_string()))),
        );
        let result = evaluate(&expr, &ctx).unwrap();
        assert_eq!(result.count(), 1); // Only one CA in ALA
    }

    #[test]
    fn test_eval_or() {
        let mol = create_test_molecule();
        let ctx = EvalContext::single(&mol);
        let expr = SelectionExpr::Or(
            Box::new(SelectionExpr::Name(Pattern::Exact("CA".to_string()))),
            Box::new(SelectionExpr::Name(Pattern::Exact("N".to_string()))),
        );
        let result = evaluate(&expr, &ctx).unwrap();
        assert_eq!(result.count(), 4); // Two CA and two N
    }

    #[test]
    fn test_eval_not() {
        let mol = create_test_molecule();
        let ctx = EvalContext::single(&mol);
        let expr = SelectionExpr::Not(Box::new(SelectionExpr::Hydrogens));
        let result = evaluate(&expr, &ctx).unwrap();
        assert_eq!(result.count(), 8); // All except 1 hydrogen
    }

    #[test]
    fn test_eval_hydrogens() {
        let mol = create_test_molecule();
        let ctx = EvalContext::single(&mol);
        let result = evaluate(&SelectionExpr::Hydrogens, &ctx).unwrap();
        assert_eq!(result.count(), 1);
    }

    #[test]
    fn test_eval_byres() {
        let mol = create_test_molecule();
        let ctx = EvalContext::single(&mol);
        // Select CA of ALA, expand to full residue
        let expr = SelectionExpr::ByRes(Box::new(SelectionExpr::And(
            Box::new(SelectionExpr::Name(Pattern::Exact("CA".to_string()))),
            Box::new(SelectionExpr::Resn(Pattern::Exact("ALA".to_string()))),
        )));
        let result = evaluate(&expr, &ctx).unwrap();
        assert_eq!(result.count(), 4); // Full ALA residue
    }

    #[test]
    fn byres_preserves_residue_identity_and_object_boundaries() {
        let mut mol = ObjectMolecule::new("first");
        // Residue name and Arc identity do not define residue membership. The
        // other identity fields do, including case and insertion codes.
        for (chain, resn, resv, inscode, segi) in [
            ("A", "ALA", 1, ' ', "S"),
            ("A", "GLY", 1, ' ', "S"),
            ("B", "ALA", 1, ' ', "S"),
            ("A", "ALA", 2, ' ', "S"),
            ("A", "ALA", 1, 'A', "S"),
            ("A", "ALA", 1, ' ', "T"),
            ("a", "ALA", 1, ' ', "S"),
            ("A", "ALA", 1, ' ', "S"),
        ] {
            let mut atom = Atom::new("C", Element::Carbon);
            atom.residue = Arc::new(AtomResidue::from_parts(chain, resn, resv, inscode, segi));
            mol.add_atom(atom);
        }
        let mut other = mol.clone();
        other.name = "second".to_string();
        let mut ctx = EvalContext::multi(vec![&mol, &other]);
        ctx.add_selection(
            "seed".to_string(),
            SelectionResult::from_indices(
                ctx.total_atoms(),
                [AtomIndex(0), AtomIndex(7)].into_iter(),
            ),
        );
        let result = evaluate(&crate::parse("byres seed").unwrap(), &ctx).unwrap();
        assert_eq!(result.raw_indices().collect::<Vec<_>>(), [0, 1, 7]);
        let all = evaluate(&crate::parse("byres all").unwrap(), &ctx).unwrap();
        assert_eq!(all, SelectionResult::all(ctx.total_atoms()));
        let none = evaluate(&crate::parse("byres none").unwrap(), &ctx).unwrap();
        assert!(none.is_empty());
    }

    #[test]
    fn test_eval_neighbor() {
        let mol = create_test_molecule();
        let ctx = EvalContext::single(&mol);
        // Neighbors of CA in ALA
        let expr = SelectionExpr::Neighbor(Box::new(SelectionExpr::And(
            Box::new(SelectionExpr::Name(Pattern::Exact("CA".to_string()))),
            Box::new(SelectionExpr::Resn(Pattern::Exact("ALA".to_string()))),
        )));
        let result = evaluate(&expr, &ctx).unwrap();
        assert_eq!(result.count(), 2); // N and C bonded to CA
    }

    #[test]
    fn test_eval_first_last() {
        let mol = create_test_molecule();
        let ctx = EvalContext::single(&mol);

        let first_expr = SelectionExpr::First(Box::new(SelectionExpr::All));
        let first_result = evaluate(&first_expr, &ctx).unwrap();
        assert_eq!(first_result.count(), 1);
        assert!(first_result.contains(AtomIndex(0)));

        let last_expr = SelectionExpr::Last(Box::new(SelectionExpr::All));
        let last_result = evaluate(&last_expr, &ctx).unwrap();
        assert_eq!(last_result.count(), 1);
        assert!(last_result.contains(AtomIndex(8)));
    }

    #[test]
    fn test_unknown_name_in_compound_expr() {
        let mol = create_test_molecule();
        let mut ctx = EvalContext::single(&mol);
        ctx.add_selection("obj1".to_string(), SelectionResult::all(mol.atom_count()));

        let expr = crate::parse("chain A or blabla").unwrap();
        assert!(evaluate(&expr, &ctx).is_err());
    }

    #[test]
    fn test_unknown_name_standalone() {
        let mol = create_test_molecule();
        let mut ctx = EvalContext::single(&mol);
        ctx.add_selection("obj1".to_string(), SelectionResult::all(mol.atom_count()));

        let expr = crate::parse("blabla").unwrap();
        assert!(evaluate(&expr, &ctx).is_err());
    }

    #[test]
    fn test_eval_macro_leading_slash() {
        // /test///1/CA → model=test, resi=1, name=CA → 1 atom (CA in ALA resi 1)
        let mol = create_test_molecule();
        let ctx = EvalContext::single(&mol);
        let expr = crate::parse("/test///1/CA").unwrap();
        let result = evaluate(&expr, &ctx).unwrap();
        assert_eq!(result.count(), 1);
        assert!(result.contains(AtomIndex(1))); // CA in ALA (resi 1)
    }

    #[test]
    fn test_eval_macro_no_leading_slash() {
        // A/1/CA → chain=A, resi=1, name=CA (right-to-left)
        let mol = create_test_molecule();
        let ctx = EvalContext::single(&mol);
        let expr = crate::parse("A/1/CA").unwrap();
        let result = evaluate(&expr, &ctx).unwrap();
        assert_eq!(result.count(), 1);
        assert!(result.contains(AtomIndex(1))); // CA in chain A, resi 1
    }

    #[test]
    fn test_eval_macro_resn() {
        // /test//A/ALA/ → model=test, chain=A, resn=ALA → all ALA atoms in chain A
        let mol = create_test_molecule();
        let ctx = EvalContext::single(&mol);
        let expr = crate::parse("/test//A/ALA/").unwrap();
        let result = evaluate(&expr, &ctx).unwrap();
        assert_eq!(result.count(), 4); // All 4 atoms in ALA residue
    }

    /// Create a molecule with two chains differing only by case: "A" and "a"
    fn create_mixed_case_chain_molecule() -> ObjectMolecule {
        let mut mol = ObjectMolecule::new("test");

        let chain_upper = Arc::new(AtomResidue::from_parts("A", "ALA", 1, ' ', ""));
        let chain_lower = Arc::new(AtomResidue::from_parts("a", "GLY", 1, ' ', ""));

        for (name, residue, elem) in [
            ("N", chain_upper.clone(), Element::Nitrogen),
            ("CA", chain_upper.clone(), Element::Carbon),
            ("N", chain_lower.clone(), Element::Nitrogen),
            ("CA", chain_lower.clone(), Element::Carbon),
        ] {
            let mut atom = Atom::new(name, elem);
            atom.residue = residue;
            mol.add_atom(atom);
        }

        mol
    }

    fn create_blank_and_named_chain_molecule() -> ObjectMolecule {
        let mut mol = ObjectMolecule::new("test");

        let blank_chain = Arc::new(AtomResidue::from_parts("", "THR", 4, ' ', ""));
        let named_chain = Arc::new(AtomResidue::from_parts("A", "THR", 4, ' ', ""));

        for (name, residue, elem) in [
            ("N", blank_chain.clone(), Element::Nitrogen),
            ("CA", blank_chain.clone(), Element::Carbon),
            ("N", named_chain.clone(), Element::Nitrogen),
            ("CA", named_chain.clone(), Element::Carbon),
        ] {
            let mut atom = Atom::new(name, elem);
            atom.residue = residue;
            mol.add_atom(atom);
        }

        mol
    }

    #[test]
    fn test_chain_empty_string_selects_only_blank_chain() {
        let mol = create_blank_and_named_chain_molecule();
        let ctx = EvalContext::single(&mol);

        let expr = crate::parse("chain \"\" and resi 4").unwrap();
        let result = evaluate(&expr, &ctx).unwrap();
        assert_eq!(result.count(), 2);
        assert!(result.contains(AtomIndex(0)));
        assert!(result.contains(AtomIndex(1)));
        assert!(!result.contains(AtomIndex(2)));
        assert!(!result.contains(AtomIndex(3)));
    }

    #[test]
    fn test_chain_selection_case_sensitive_by_default() {
        let mol = create_mixed_case_chain_molecule();
        let ctx = EvalContext::single(&mol); // defaults: ignore_case_chain = false

        // "chain A" should only match chain "A", not "a"
        let expr = SelectionExpr::Chain(Pattern::Exact("A".to_string()));
        let result = evaluate(&expr, &ctx).unwrap();
        assert_eq!(result.count(), 2); // Only the 2 atoms in chain "A"

        // "chain a" should only match chain "a", not "A"
        let expr = SelectionExpr::Chain(Pattern::Exact("a".to_string()));
        let result = evaluate(&expr, &ctx).unwrap();
        assert_eq!(result.count(), 2); // Only the 2 atoms in chain "a"
    }

    #[test]
    fn test_chain_selection_case_insensitive_when_setting_enabled() {
        let mol = create_mixed_case_chain_molecule();
        let mut ctx = EvalContext::single(&mol);
        ctx.options.ignore_case_chain = true; // override: make chain matching case-insensitive

        // "chain A" should now match both "A" and "a"
        let expr = SelectionExpr::Chain(Pattern::Exact("A".to_string()));
        let result = evaluate(&expr, &ctx).unwrap();
        assert_eq!(result.count(), 4); // All 4 atoms
    }
}

#[test]
fn indexed_hierarchy_selectors_handle_edge_cases_and_mutations() {
    use crate::{parse, SelectionOptions};
    use patinae_mol::{AtomBuilder, Element, ObjectMolecule};
    use std::sync::Arc;

    let mut mol = ObjectMolecule::new("m1");
    for (name, chain, resn, resv, inscode, segi) in [
        ("N", "A", "ALA", 10, ' ', "S1"),
        ("CA", "A", "ALA", 10, ' ', "S1"),
        ("CA", "A", "ALA", 10, 'A', "S1"),
        ("CA", "a", "GLY", 10, ' ', "S1"),
        ("CB", "A", "ALA", 10, ' ', "S2"), // noncontiguous A:10
        ("CA", "AB", "VAL", 12, ' ', "S2"),
    ] {
        mol.add_atom(
            AtomBuilder::new()
                .name(name)
                .element(Element::Carbon)
                .chain(chain)
                .resn(resn)
                .resv(resv)
                .inscode(inscode)
                .segi(segi)
                .build(),
        );
    }

    let mut ctx = EvalContext::single(&mol);
    assert_eq!(
        evaluate(&parse("model m1 and chain A and resi 10").unwrap(), &ctx)
            .unwrap()
            .raw_indices()
            .collect::<Vec<_>>(),
        vec![0, 1, 2, 4]
    );
    assert_eq!(
        evaluate(&parse("chain A and resi 10A").unwrap(), &ctx)
            .unwrap()
            .raw_indices()
            .collect::<Vec<_>>(),
        vec![2]
    );
    assert_eq!(
        evaluate(
            &parse("model m1 and chain A and resi 10 and name CA").unwrap(),
            &ctx
        )
        .unwrap()
        .raw_indices()
        .collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(
        evaluate(&parse("chain A* and name CA").unwrap(), &ctx)
            .unwrap()
            .raw_indices()
            .collect::<Vec<_>>(),
        vec![1, 2, 5]
    );

    ctx.options = SelectionOptions {
        ignore_case: true,
        ignore_case_chain: true,
    };
    assert_eq!(
        evaluate(&parse("chain A and resi 10 and name CA").unwrap(), &ctx)
            .unwrap()
            .raw_indices()
            .collect::<Vec<_>>(),
        vec![1, 2, 3]
    );

    // Fallback to standard evaluator preserves error semantics
    ctx.options = SelectionOptions::default();
    assert!(evaluate(&parse("model m1 and nonexistent_sel").unwrap(), &ctx).is_err());

    // Mutation invalidates cached hierarchy index
    let atom = mol.get_atom_mut(AtomIndex(3)).unwrap();
    let mut updated = (*atom.residue).clone();
    updated.key.chain = "Z".to_string();
    atom.residue = Arc::new(updated);

    let ctx_after = EvalContext::single(&mol);
    assert_eq!(
        evaluate(&parse("chain Z and resi 10").unwrap(), &ctx_after)
            .unwrap()
            .raw_indices()
            .collect::<Vec<_>>(),
        vec![3]
    );
    assert!(evaluate(&parse("chain a").unwrap(), &ctx_after)
        .unwrap()
        .is_empty());
}

#[test]
fn scoped_residue_unions_respect_object_offsets_and_chain_case() {
    use patinae_mol::{AtomBuilder, ObjectMolecule};

    let make_molecule = |name: &str| {
        let mut mol = ObjectMolecule::new(name);
        for (chain, insertion) in [("A", ' '), ("a", ' '), ("A", 'A')] {
            mol.add_atom(
                AtomBuilder::new()
                    .name("CA")
                    .chain(chain)
                    .resv(10)
                    .inscode(insertion)
                    .build(),
            );
        }
        mol
    };
    let first = make_molecule("first");
    let second = make_molecule("second");
    let mut ctx = EvalContext::multi(vec![&first, &second]);
    let expr = crate::parse(
        "(model first and chain A and resi 10) or (model second and chain A and resi 10A)",
    )
    .unwrap();
    for (ignore_case, expected) in [(false, vec![0, 2, 5]), (true, vec![0, 1, 2, 5])] {
        ctx.options.ignore_case_chain = ignore_case;
        assert_eq!(
            evaluate(&expr, &ctx)
                .unwrap()
                .raw_indices()
                .collect::<Vec<_>>(),
            expected
        );
    }
}

#[cfg(test)]
fn scene_molecule(name: &str, atoms: &[(&str, &str, [f32; 3])]) -> ObjectMolecule {
    let mut mol = ObjectMolecule::new(name);
    for &(atom, chain, _) in atoms {
        mol.add_atom(
            patinae_mol::AtomBuilder::new()
                .name(atom)
                .chain(chain)
                .resv(1)
                .build(),
        );
    }
    let coords: Vec<Vec3> = atoms
        .iter()
        .map(|&(_, _, [x, y, z])| Vec3::new(x, y, z))
        .collect();
    mol.add_coord_set(CoordSet::from_vec3(&coords));
    mol
}

#[cfg(test)]
fn scene_indices(masks: &[SelectionResult]) -> Vec<Vec<usize>> {
    masks
        .iter()
        .map(|mask| mask.raw_indices().collect())
        .collect()
}

#[test]
fn element_selection_matches_symbols_without_reader_aliases() {
    use patinae_mol::Element;
    let mut mol = ObjectMolecule::new("obj");
    mol.add_atom(Atom::new("H1", Element::Hydrogen));
    mol.add_atom(Atom::new("CA", Element::Calcium));
    let mut ctx = EvalContext::single(&mol);
    for (symbol, ignore_case, count) in [
        ("H", false, 1),
        ("D", true, 0),
        ("CA", false, 0),
        ("CA", true, 1),
        ("Ca", false, 1),
    ] {
        ctx.options.ignore_case = ignore_case;
        let expr = SelectionExpr::Elem(Pattern::exact(symbol));
        assert_eq!(evaluate(&expr, &ctx).unwrap().count(), count, "{symbol}");
    }
}

#[test]
fn scene_distance_uses_world_positions_across_objects() {
    let receptor = scene_molecule(
        "rec",
        &[
            ("N", "A", [0.0, 0.0, 0.0]),
            ("CA", "A", [1.0, 0.0, 0.0]),
            ("N", "B", [10.0, 0.0, 0.0]),
            ("CA", "B", [11.0, 0.0, 0.0]),
            ("N", "C", [20.0, 0.0, 0.0]),
        ],
    );
    let ligand = scene_molecule("lig", &[("C1", "L", [0.0, 0.0, 0.0])]);
    let rows = [EvalContext::single(&receptor), EvalContext::single(&ligand)];
    // The ligand's object transform moves it beside chain B.
    let coord = |row: usize, atom: AtomIndex| {
        let mol = [&receptor, &ligand][row];
        let local = mol.get_coord_set(0)?.get_atom_coord(atom)?;
        Some(if row == 1 {
            local + Vec3::new(13.0, 0.0, 0.0)
        } else {
            local
        })
    };
    let select = |text: &str| {
        evaluate_scene(&crate::parse(text).unwrap(), &rows, coord).map(|m| scene_indices(&m))
    };

    let pocket = vec![vec![2, 3], vec![]];
    assert_eq!(select("byres (rec within 5 of lig)").unwrap(), pocket);
    // Rows may also be borrowed, for example from caller-owned row records.
    let borrowed: Vec<&EvalContext> = rows.iter().collect();
    let expr = crate::parse("byres (rec within 5 of lig)").unwrap();
    assert_eq!(
        scene_indices(&evaluate_scene(&expr, &borrowed, coord).unwrap()),
        pocket
    );
    assert_eq!(select("byres (rec and around 5 lig)").unwrap(), pocket);
    assert_eq!(
        select("rec beyond 5 of lig").unwrap(),
        [vec![0, 1, 4], vec![]]
    );
    assert_eq!(select("expand 2.5 lig").unwrap(), [vec![3], vec![0]]);
    assert_eq!(select("x > 12").unwrap(), [vec![4], vec![0]]);
    assert_eq!(
        select("first (all within 5 of lig)").unwrap(),
        [vec![2], vec![]]
    );
    assert_eq!(
        select("last (all within 5 of lig)").unwrap(),
        [vec![], vec![0]]
    );
    assert!(matches!(
        select("missing"),
        Err(EvalError::SelectionNotFound(_))
    ));
    for dist in [-1.0, f32::NAN, f32::INFINITY] {
        let expr = SelectionExpr::Around(dist, Box::new(SelectionExpr::All));
        assert!(matches!(
            evaluate_scene(&expr, &rows, coord),
            Err(EvalError::InvalidDistance(_))
        ));
    }
    assert!(matches!(
        evaluate_scene(&SelectionExpr::All, &[] as &[EvalContext], coord),
        Err(EvalError::NoMolecules)
    ));
}

#[test]
fn scene_copies_keep_physical_atoms_and_share_object_identity() {
    use patinae_mol::{
        transform_instance_point, BondOrder, InstanceGroup, ObjectInstance, IDENTITY_INSTANCE,
    };

    let mut mol = scene_molecule(
        "asm",
        &[
            ("N", "A", [0.0, 0.0, 0.0]),
            ("CA", "A", [1.0, 0.0, 0.0]),
            ("N", "B", [1.5, 0.0, 0.0]),
            ("CA", "B", [2.5, 0.0, 0.0]),
        ],
    );
    for (left, right) in [(0, 1), (1, 2), (2, 3)] {
        mol.add_bond(AtomIndex(left), AtomIndex(right), BondOrder::Single)
            .unwrap();
    }
    let shifted = |x: f32| {
        let mut transform = IDENTITY_INSTANCE;
        transform[3][0] = x;
        transform
    };
    // Copies 1 and 2 hold only chain A; copy 3 holds the whole source.
    let table = InstanceTable {
        groups: vec![
            InstanceGroup { indices: vec![] },
            InstanceGroup {
                indices: vec![0, 1],
            },
        ],
        copies: vec![
            ObjectInstance {
                group: 1,
                transform: IDENTITY_INSTANCE,
            },
            ObjectInstance {
                group: 1,
                transform: shifted(100.0),
            },
            ObjectInstance {
                group: 0,
                transform: shifted(99.0),
            },
        ],
    };
    let sites = [vec![1], vec![], vec![3]];
    let rows: Vec<EvalContext> = (0..table.copies.len())
        .map(|copy| {
            let mut ctx = EvalContext::single(&mol);
            ctx.instances = Some(&table);
            ctx.active_instance = Some(copy as u32);
            ctx.add_selection(
                "site",
                SelectionResult::from_indices(
                    mol.atom_count(),
                    sites[copy].iter().map(|&atom| AtomIndex(atom)),
                ),
            );
            ctx
        })
        .collect();
    let coord = |row: usize, atom: AtomIndex| {
        let local = mol.get_coord_set(0)?.get_atom_coord(atom)?;
        Some(transform_instance_point(
            &table.copies[row].transform,
            local,
        ))
    };
    let select = |text: &str| {
        scene_indices(&evaluate_scene(&crate::parse(text).unwrap(), &rows, coord).unwrap())
    };

    assert_eq!(select("all"), [vec![0, 1], vec![0, 1], vec![0, 1, 2, 3]]);
    assert_eq!(select("instance 2"), [vec![], vec![0, 1], vec![]]);
    let mut assembly = EvalContext::single(&mol);
    assembly.instances = Some(&table);
    let subset = evaluate(&crate::parse("instance 2").unwrap(), &assembly).unwrap();
    assert_eq!(subset.raw_indices().collect::<Vec<_>>(), [0, 1]);
    let full = evaluate(&crate::parse("instance 2+3").unwrap(), &assembly).unwrap();
    assert_eq!(full.count(), 4);
    // An invalid active copy has an empty physical domain.
    assembly.active_instance = Some(i32::MAX as u32);
    assert!(!evaluate(&crate::parse("instance 1").unwrap(), &assembly)
        .unwrap()
        .any());
    assert_eq!(select("not chain A"), [vec![], vec![], vec![2, 3]]);
    assert_eq!(
        select("neighbor (name CA and chain A)"),
        [vec![0], vec![0], vec![0, 2]]
    );
    assert_eq!(
        select("bound_to (name CA and chain A)"),
        [vec![0, 1], vec![0, 1], vec![0, 1, 2]]
    );
    assert_eq!(
        select("extend 2 (name N and chain A)"),
        [vec![0, 1], vec![0, 1], vec![0, 1, 2]]
    );
    assert_eq!(
        select("bymolecule (name N and chain A)"),
        [vec![0, 1], vec![0, 1], vec![0, 1, 2, 3]]
    );
    assert_eq!(select("byres site"), [vec![0, 1], vec![], vec![2, 3]]);
    assert_eq!(select("bychain site"), [vec![0, 1], vec![], vec![2, 3]]);
    // Copy 2 places its N at x = 100; a zero radius matches only that position.
    assert_eq!(
        select("around 0 (instance 2 and name N)"),
        [vec![], vec![], vec![1]]
    );
    assert_eq!(
        select("all within 0.6 of (instance 2 and name N)"),
        [vec![], vec![0], vec![1, 2]]
    );
    assert_eq!(
        select("byobject (instance 2 and name N)"),
        [vec![0, 1], vec![0, 1], vec![0, 1, 2, 3]]
    );
    assert_eq!(select("first all"), [vec![0], vec![], vec![]]);
    assert_eq!(select("last all"), [vec![], vec![], vec![3]]);
    assert_eq!(select("x > 99.5"), [vec![], vec![0, 1], vec![1, 2, 3]]);
    // `like` matches residue names within each copy; copy 2 has no site.
    assert_eq!(select("name CA like site"), [vec![1], vec![], vec![1, 3]]);

    // A single copy context sees only its physical atoms as well.
    let single = evaluate(&crate::parse("not name N").unwrap(), &rows[0]).unwrap();
    assert_eq!(single.raw_indices().collect::<Vec<_>>(), [1]);
}

#[test]
fn scene_rejects_named_masks_of_another_size() {
    let mol = scene_molecule("m", &[("N", "A", [0.0, 0.0, 0.0])]);
    let mut ctx = EvalContext::single(&mol);
    ctx.add_selection("stale", SelectionResult::all(3));
    let result = evaluate_scene(
        &crate::parse("stale").unwrap(),
        std::slice::from_ref(&ctx),
        |_, _| None,
    );
    assert!(matches!(result, Err(EvalError::Internal(_))));
}

#[test]
fn copy_bond_traversal_does_not_pass_through_absent_atoms() {
    use patinae_mol::{BondOrder, InstanceGroup, ObjectInstance, IDENTITY_INSTANCE};

    let mut mol = scene_molecule(
        "chain",
        &[
            ("N", "A", [0.0, 0.0, 0.0]),
            ("CA", "A", [1.0, 0.0, 0.0]),
            ("C", "A", [2.0, 0.0, 0.0]),
            ("O", "A", [3.0, 0.0, 0.0]),
        ],
    );
    for (left, right) in [(0, 1), (1, 2), (2, 3)] {
        mol.add_bond(AtomIndex(left), AtomIndex(right), BondOrder::Single)
            .unwrap();
    }
    // The copy lacks atom 2, which alone links atom 3 to the rest.
    let table = InstanceTable {
        groups: vec![InstanceGroup {
            indices: vec![0, 1, 3],
        }],
        copies: vec![ObjectInstance {
            group: 0,
            transform: IDENTITY_INSTANCE,
        }],
    };
    let mut ctx = EvalContext::single(&mol);
    ctx.instances = Some(&table);
    ctx.active_instance = Some(0);
    let select = |text: &str| {
        evaluate(&crate::parse(text).unwrap(), &ctx)
            .unwrap()
            .raw_indices()
            .collect::<Vec<_>>()
    };

    assert_eq!(select("extend 3 name N"), [0, 1]);
    assert_eq!(select("bymolecule name N"), [0, 1]);
    assert_eq!(select("bound_to name O"), [3]);
    assert_eq!(select("not name N"), [1, 3]);
}

#[test]
fn scene_distance_shortcuts_keep_errors_and_missing_positions() {
    let receptor = scene_molecule(
        "rec",
        &[
            ("N", "A", [0.0, 0.0, 0.0]),
            ("CA", "A", [1.0, 0.0, 0.0]),
            ("C", "A", [100.0, 0.0, 0.0]),
            ("O", "A", [200.0, 0.0, 0.0]),
        ],
    );
    let ligand = scene_molecule(
        "lig",
        &[("C1", "L", [0.5, 0.0, 0.0]), ("C2", "L", [0.0; 3])],
    );
    let rows = [EvalContext::single(&receptor), EvalContext::single(&ligand)];
    // Ligand atom C2 has no position in this state.
    let coord = |row: usize, atom: AtomIndex| {
        if row == 1 && atom.as_usize() == 1 {
            return None;
        }
        [&receptor, &ligand][row]
            .get_coord_set(0)?
            .get_atom_coord(atom)
    };
    let select = |text: &str| {
        evaluate_scene(&crate::parse(text).unwrap(), &rows, coord).map(|m| scene_indices(&m))
    };
    let nothing: [Vec<usize>; 2] = [vec![], vec![]];

    // Shared atoms match themselves only when positioned.
    assert_eq!(
        select("all within 5 of all").unwrap(),
        [vec![0, 1, 2, 3], vec![0]]
    );
    assert_eq!(select("around 5 all").unwrap(), nothing);
    // A sparse source indexes only nearby targets.
    assert_eq!(select("lig within 1 of rec").unwrap(), [vec![], vec![0]]);
    assert_eq!(select("lig within 1 of (rec and x > 50)").unwrap(), nothing);
    assert_eq!(
        select("rec within 0.6 of lig").unwrap(),
        [vec![0, 1], vec![]]
    );
    assert_eq!(select("name C2 within 9 of rec").unwrap(), nothing);
    // Operands are checked before empty work is skipped.
    for text in [
        "none within 5 of missing",
        "around 5 missing",
        "missing beyond 1 of none",
    ] {
        assert!(matches!(select(text), Err(EvalError::SelectionNotFound(_))));
    }

    // A flat context expands each selected molecule once.
    let flat = EvalContext::multi(vec![&receptor, &ligand]);
    let objects = evaluate(&crate::parse("byobject name O").unwrap(), &flat).unwrap();
    assert_eq!(objects.raw_indices().collect::<Vec<_>>(), [0, 1, 2, 3]);
}
