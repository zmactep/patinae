//! Evaluation of indexed molecule, chain, segment, residue and atom-index selectors.

use patinae_mol::AtomRun;

use crate::ast::SelectionExpr;
use crate::context::EvalContext;
use crate::error::EvalResult;
use crate::pattern::{IntItem, IntSpec, Pattern, ResiSpec};
use crate::result::SelectionResult;

/// Evaluate model/object selection
pub(super) fn model(ctx: &EvalContext, pattern: &Pattern) -> EvalResult<SelectionResult> {
    let mut result = SelectionResult::new(ctx.total_atoms());

    for (mol, offset) in ctx.molecules_with_offsets() {
        if pattern.matches(&mol.name, !ctx.options.ignore_case) {
            result.set_range(offset..offset + mol.atom_count());
        }
    }

    Ok(result)
}

fn set_runs(result: &mut SelectionResult, offset: usize, runs: &[AtomRun]) {
    for run in runs {
        result.set_range(offset + run.start as usize..offset + run.end as usize);
    }
}

fn eval_named_runs<'a, I>(
    ctx: &'a EvalContext<'a>,
    pattern: &Pattern,
    exact: impl Fn(&'a patinae_mol::AtomHierarchyIndex, &str) -> Option<&'a [AtomRun]>,
    iter_all: impl Fn(&'a patinae_mol::AtomHierarchyIndex) -> I,
) -> EvalResult<SelectionResult>
where
    I: Iterator<Item = (&'a str, &'a [AtomRun])>,
{
    let mut result = SelectionResult::new(ctx.total_atoms());
    let case_sensitive = !ctx.options.ignore_case_chain;
    for (mol, offset) in ctx.molecules_with_offsets() {
        let index = mol.hierarchy_index();
        if case_sensitive {
            if let Pattern::Exact(name) = pattern {
                if let Some(runs) = exact(index, name) {
                    set_runs(&mut result, offset, runs);
                }
                continue;
            }
        }
        for (name, runs) in iter_all(index) {
            if pattern.matches(name, case_sensitive) {
                set_runs(&mut result, offset, runs);
            }
        }
    }
    Ok(result)
}

pub(super) fn chain(ctx: &EvalContext, pattern: &Pattern) -> EvalResult<SelectionResult> {
    eval_named_runs(
        ctx,
        pattern,
        |idx, name| idx.chain(name).map(patinae_mol::ChainIndex::runs),
        |idx| idx.chains().map(|(n, c)| (n, c.runs())),
    )
}

pub(super) fn segi(ctx: &EvalContext, pattern: &Pattern) -> EvalResult<SelectionResult> {
    eval_named_runs(
        ctx,
        pattern,
        |idx, name| idx.segment(name),
        |idx| idx.segments(),
    )
}

pub(super) struct ResidueQuery<'a> {
    model: Option<&'a Pattern>,
    chain: Option<&'a Pattern>,
    residues: &'a ResiSpec,
}

impl<'a> ResidueQuery<'a> {
    pub(super) fn all_chains(residues: &'a ResiSpec) -> Self {
        Self {
            model: None,
            chain: None,
            residues,
        }
    }

    pub(super) fn select(&self, ctx: &EvalContext) -> SelectionResult {
        let mut result = SelectionResult::new(ctx.total_atoms());
        self.select_into(ctx, &mut result);
        result
    }

    /// Recognize the chain-qualified residue selector written by a pick.
    pub(super) fn from_expr(expr: &'a SelectionExpr) -> Option<Self> {
        use SelectionExpr::{And, Chain, Model, Resi};
        let And(scope, residue) = expr else {
            return None;
        };
        let Resi(residues) = residue.as_ref() else {
            return None;
        };
        let (model, chain) = match scope.as_ref() {
            Chain(chain) => (None, chain),
            And(model, chain) => match (model.as_ref(), chain.as_ref()) {
                (Model(model), Chain(chain)) => (Some(model), chain),
                _ => return None,
            },
            _ => return None,
        };
        Some(Self {
            model,
            chain: Some(chain),
            residues,
        })
    }

    pub(super) fn select_into(&self, ctx: &EvalContext, result: &mut SelectionResult) {
        for (mol, offset) in ctx.molecules_with_offsets() {
            if self
                .model
                .is_some_and(|p| !p.matches(&mol.name, !ctx.options.ignore_case))
            {
                continue;
            }
            let index = mol.hierarchy_index();
            let mut select_chain = |chain: &patinae_mol::ChainIndex| {
                for item in &self.residues.items {
                    let (lo, hi) = item.bounds();
                    for span in chain.residues_between(lo, hi) {
                        result.set_range(
                            offset + span.run.start as usize..offset + span.run.end as usize,
                        );
                    }
                }
            };
            let case_sensitive = !ctx.options.ignore_case_chain;
            if let (true, Some(Pattern::Exact(name))) = (case_sensitive, self.chain) {
                if let Some(chain) = index.chain(name) {
                    select_chain(chain);
                }
            } else {
                for (name, chain) in index.chains() {
                    if self.chain.is_none_or(|p| p.matches(name, case_sensitive)) {
                        select_chain(chain);
                    }
                }
            }
        }
    }
}

pub(super) fn index(ctx: &EvalContext, spec: &IntSpec) -> EvalResult<SelectionResult> {
    let mut result = SelectionResult::new(ctx.total_atoms());
    for (mol, offset) in ctx.molecules_with_offsets() {
        let atom_count = mol.atom_count();
        for item in &spec.items {
            match *item {
                IntItem::Single(idx) if idx >= 0 && (idx as usize) < atom_count => {
                    result.set_index(offset + idx as usize);
                }
                IntItem::Range(start, end) if start <= end && end >= 0 && atom_count > 0 => {
                    let s = start.max(0) as usize;
                    let e = ((end as usize) + 1).min(atom_count);
                    if s < e {
                        result.set_range(offset + s..offset + e);
                    }
                }
                _ => {}
            }
        }
    }
    Ok(result)
}
