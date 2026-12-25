//! Local predicates evaluated against one context.

use crate::ast::{CompareOp, MacroSpec, PropertyValue, SelectionExpr};
use crate::pattern::{IntSpec, Pattern};
use patinae_mol::{three_to_one, Atom, AtomFlags, AtomIndex, SecondaryStructure};

use super::{
    hierarchy::{self, ResidueQuery},
    single_molecule, EvalContext, EvalError, EvalResult, SelectionResult,
};

/// Evaluates a selector that reads one context and no other selector.
pub(super) fn eval_leaf(expr: &SelectionExpr, ctx: &EvalContext) -> EvalResult<SelectionResult> {
    match expr {
        // Property selectors
        SelectionExpr::Name(pattern) => eval_property(ctx, |atom, _| {
            pattern.matches(&atom.name, !ctx.options.ignore_case)
        }),
        SelectionExpr::Resn(pattern) => eval_property(ctx, |atom, _| {
            pattern.matches(&atom.residue.resn, !ctx.options.ignore_case)
        }),
        SelectionExpr::Resi(spec) => Ok(ResidueQuery::all_chains(spec).select(ctx)),
        SelectionExpr::Chain(pattern) => hierarchy::chain(ctx, pattern),
        SelectionExpr::Segi(pattern) => hierarchy::segi(ctx, pattern),
        SelectionExpr::Elem(pattern) => {
            let sensitive = !ctx.options.ignore_case;
            if let Pattern::Exact(symbol) = pattern {
                // The input reader accepts aliases such as D for H. Selection
                // matches canonical symbols only, with the session's case rule.
                if let Some(element) = patinae_mol::Element::from_symbol(symbol)
                    .filter(|element| pattern.matches(element.symbol(), sensitive))
                {
                    return eval_property(ctx, |atom, _| atom.element == element);
                }
            }
            eval_property(ctx, |atom, _| {
                pattern.matches(atom.element.symbol(), sensitive)
            })
        }
        SelectionExpr::Alt(pattern) => eval_property(ctx, |atom, _| {
            pattern.matches(&atom.alt.to_string(), !ctx.options.ignore_case)
        }),
        SelectionExpr::Model(pattern) => hierarchy::model(ctx, pattern),
        SelectionExpr::Index(spec) => hierarchy::index(ctx, spec),
        SelectionExpr::Id(spec) => eval_property(ctx, |atom, _| spec.matches(atom.id)),
        SelectionExpr::Rank(spec) => eval_property(ctx, |atom, _| spec.matches(atom.rank)),
        SelectionExpr::SecondaryStructure(pattern) => eval_property(ctx, |atom, _| {
            let ss_str = match atom.ss_type {
                SecondaryStructure::Helix => "H",
                SecondaryStructure::Sheet => "S",
                SecondaryStructure::Loop => "L",
                SecondaryStructure::Turn => "T",
                SecondaryStructure::Helix310 => "G",
                SecondaryStructure::HelixPi => "I",
                SecondaryStructure::Bend => "B",
                SecondaryStructure::NucleicRibbon => "N",
            };
            pattern.matches(ss_str, !ctx.options.ignore_case)
        }),
        SelectionExpr::State(spec) => {
            eval_property(ctx, |atom, _| spec.matches(atom.discrete_state))
        }
        SelectionExpr::Flag(spec) => eval_property(ctx, |atom, _| {
            // Check if any flag in the spec matches
            spec.items.iter().any(|item| match item {
                crate::pattern::IntItem::Single(flag) => {
                    (atom.state.flags.bits() & (1 << flag)) != 0
                }
                crate::pattern::IntItem::Range(start, end) => {
                    (*start..=*end).any(|flag| (atom.state.flags.bits() & (1 << flag)) != 0)
                }
            })
        }),
        SelectionExpr::Rep(pattern) => eval_property(ctx, |atom, _| {
            // Map representation names to their bitmask values
            use patinae_mol::RepMask;
            let rep_map: &[(&str, RepMask)] = &[
                ("lines", RepMask::LINES),
                ("line", RepMask::LINES),
                ("spheres", RepMask::SPHERES),
                ("sphere", RepMask::SPHERES),
                ("surface", RepMask::SURFACE),
                ("surf", RepMask::SURFACE),
                ("labels", RepMask::LABELS),
                ("label", RepMask::LABELS),
                ("nonbonded", RepMask::NONBONDED),
                ("nb_spheres", RepMask::NONBONDED),
                ("cartoon", RepMask::CARTOON),
                ("cart", RepMask::CARTOON),
                ("ribbon", RepMask::RIBBON),
                ("ribb", RepMask::RIBBON),
                ("sticks", RepMask::STICKS),
                ("stick", RepMask::STICKS),
                ("mesh", RepMask::MESH),
                ("dots", RepMask::DOTS),
                ("dot", RepMask::DOTS),
            ];
            // Check if the atom has the specific representation visible
            rep_map.iter().any(|(rep_name, rep_mask)| {
                pattern.matches(rep_name, !ctx.options.ignore_case)
                    && atom.repr.visible_reps.is_visible(*rep_mask)
            })
        }),
        SelectionExpr::Color(pattern) => {
            let matcher = ColorMatcher::new(pattern, ctx);
            eval_property(ctx, |atom, _| matcher.matches(atom.repr.colors.base))
        }
        SelectionExpr::CartoonColor(pattern) => {
            let matcher = ColorMatcher::new(pattern, ctx);
            eval_property(ctx, |atom, _| matcher.matches(atom.repr.colors.cartoon))
        }
        SelectionExpr::RibbonColor(pattern) => {
            let matcher = ColorMatcher::new(pattern, ctx);
            eval_property(ctx, |atom, _| matcher.matches(atom.repr.colors.ribbon))
        }
        SelectionExpr::Label(pattern) => eval_property(ctx, |_, info| {
            ctx.atom_labels(info.global_idx)
                .any(|label| pattern.matches(label, !ctx.options.ignore_case))
        }),
        SelectionExpr::Custom(pattern) => eval_property(ctx, |atom, _| {
            // Custom properties would need additional support
            pattern.matches(&atom.repr.text_type, !ctx.options.ignore_case)
        }),
        SelectionExpr::TextType(pattern) => eval_property(ctx, |atom, _| {
            pattern.matches(&atom.repr.text_type, !ctx.options.ignore_case)
        }),
        SelectionExpr::NumericType(pattern) => eval_property(ctx, |atom, _| {
            // Numeric type is typically an integer
            pattern.matches(&atom.repr.text_type, !ctx.options.ignore_case)
        }),
        SelectionExpr::Stereo(pattern) => eval_property(ctx, |atom, _| {
            let stereo_str = format!("{:?}", atom.stereo);
            pattern.matches(&stereo_str, !ctx.options.ignore_case)
        }),
        SelectionExpr::PepSeq(pattern) => eval_pepseq(ctx, pattern),

        // Numeric comparisons
        SelectionExpr::BFactor(op, val) => {
            eval_property(ctx, |atom, _| op.compare_f32(atom.b_factor, *val))
        }
        SelectionExpr::Occupancy(op, val) => {
            eval_property(ctx, |atom, _| op.compare_f32(atom.occupancy, *val))
        }
        SelectionExpr::PartialCharge(op, val) => {
            eval_property(ctx, |atom, _| op.compare_f32(atom.partial_charge, *val))
        }
        SelectionExpr::FormalCharge(op, val) => eval_property(ctx, |atom, _| {
            op.compare_i32(atom.formal_charge as i32, *val)
        }),

        // Property access
        SelectionExpr::Property(name, op, value) => eval_generic_property(ctx, name, *op, value),

        // Special selections
        SelectionExpr::All => Ok(SelectionResult::all(ctx.total_atoms())),
        SelectionExpr::None => Ok(SelectionResult::none(ctx.total_atoms())),
        SelectionExpr::Visible => eval_property(ctx, |atom, _| atom.repr.visible_reps.0 != 0),
        SelectionExpr::Enabled => eval_property(ctx, |atom, _| !atom.repr.masked),
        SelectionExpr::Hydrogens => eval_property(ctx, |atom, _| atom.element.is_hydrogen()),
        SelectionExpr::Hetatm => eval_property(ctx, |atom, _| atom.state.hetatm),
        SelectionExpr::Bonded => eval_property(ctx, |atom, _| atom.state.bonded),
        SelectionExpr::Polymer => {
            eval_property(ctx, |atom, _| atom.state.flags.contains(AtomFlags::POLYMER))
        }
        SelectionExpr::PolymerProtein => {
            eval_property(ctx, |atom, _| atom.state.flags.contains(AtomFlags::PROTEIN))
        }
        SelectionExpr::PolymerNucleic => {
            eval_property(ctx, |atom, _| atom.state.flags.contains(AtomFlags::NUCLEIC))
        }
        SelectionExpr::Organic => {
            eval_property(ctx, |atom, _| atom.state.flags.contains(AtomFlags::ORGANIC))
        }
        SelectionExpr::Inorganic => eval_property(ctx, |atom, _| {
            atom.state.flags.contains(AtomFlags::INORGANIC)
        }),
        SelectionExpr::Solvent => {
            eval_property(ctx, |atom, _| atom.state.flags.contains(AtomFlags::SOLVENT))
        }
        SelectionExpr::Metals => eval_property(ctx, |atom, _| atom.element.is_metal()),
        SelectionExpr::Backbone => eval_property(ctx, |atom, _| atom.is_backbone()),
        SelectionExpr::Sidechain => eval_property(ctx, |atom, _| atom.is_sidechain()),
        SelectionExpr::Donors => eval_property(ctx, |atom, _| atom.state.hb_donor),
        SelectionExpr::Acceptors => eval_property(ctx, |atom, _| atom.state.hb_acceptor),
        SelectionExpr::Delocalized => eval_property(ctx, |_atom, _| {
            // Simplified: check if atom is in aromatic system
            // In reality, this needs bond analysis
            false
        }),
        SelectionExpr::Fixed => {
            eval_property(ctx, |atom, _| atom.state.flags.contains(AtomFlags::FIX))
        }
        SelectionExpr::Restrained => eval_property(ctx, |atom, _| {
            atom.state.flags.contains(AtomFlags::RESTRAIN)
        }),
        SelectionExpr::Masked => eval_property(ctx, |atom, _| atom.repr.masked),
        SelectionExpr::Protected => {
            eval_property(ctx, |atom, _| atom.state.flags.contains(AtomFlags::EXCLUDE))
        }
        SelectionExpr::Present => eval_present(ctx),
        SelectionExpr::Guide => {
            eval_property(ctx, |atom, _| atom.state.flags.contains(AtomFlags::GUIDE))
        }
        SelectionExpr::Origin => {
            // Origin is a special point, not atom selection
            // Return empty for now - needs special handling in distance ops
            Ok(SelectionResult::none(ctx.total_atoms()))
        }
        SelectionExpr::Center => {
            // Center is a special point, not atom selection
            Ok(SelectionResult::none(ctx.total_atoms()))
        }
        SelectionExpr::Macro(spec) => eval_macro(ctx, spec),
        SelectionExpr::Instance(_)
        | SelectionExpr::And(..)
        | SelectionExpr::Or(..)
        | SelectionExpr::Not(_)
        | SelectionExpr::In(..)
        | SelectionExpr::Like(..)
        | SelectionExpr::Around(..)
        | SelectionExpr::Expand(..)
        | SelectionExpr::Extend(..)
        | SelectionExpr::Gap(..)
        | SelectionExpr::Within(..)
        | SelectionExpr::Beyond(..)
        | SelectionExpr::NearTo(..)
        | SelectionExpr::X(..)
        | SelectionExpr::Y(..)
        | SelectionExpr::Z(..)
        | SelectionExpr::ByRes(_)
        | SelectionExpr::ByChain(_)
        | SelectionExpr::ByObject(_)
        | SelectionExpr::ByMolecule(_)
        | SelectionExpr::BySegment(_)
        | SelectionExpr::ByFragment(_)
        | SelectionExpr::ByCAlpha(_)
        | SelectionExpr::ByRing(_)
        | SelectionExpr::ByCell(_)
        | SelectionExpr::Neighbor(_)
        | SelectionExpr::BoundTo(_)
        | SelectionExpr::First(_)
        | SelectionExpr::Last(_)
        | SelectionExpr::Selection(_) => Err(EvalError::Internal(
            "composite selector evaluated as a leaf".to_string(),
        )),
    }
}

/// Union of matching copies when the context spans the whole assembly.
pub(super) fn instance_union(ctx: &EvalContext, spec: &IntSpec) -> SelectionResult {
    let count = ctx.total_atoms();
    let mut result = SelectionResult::none(count);
    let Some(table) = ctx.instances else {
        return result;
    };
    for copy in 0..table.copies.len() {
        if !spec.matches(copy as i32 + 1) {
            continue;
        }
        match table.copy_indices(copy as u32) {
            Some([]) => return SelectionResult::all(count),
            Some(indices) => {
                for &index in indices {
                    result.set_index(index as usize);
                }
            }
            None => {}
        }
    }
    result
}

/// Compile names and literals once, before scanning atoms.
enum ColorMatcher<'a> {
    Exact(Option<patinae_color::ColorValue>),
    List(Vec<Self>),
    Range(u32, u32),
    Text(&'a Pattern, &'a patinae_color::NamedPalette, bool),
}

impl<'a> ColorMatcher<'a> {
    fn new(pattern: &'a Pattern, ctx: &'a EvalContext) -> Self {
        match pattern {
            Pattern::Exact(text) => Self::Exact(ctx.palette().parse_color(text).ok()),
            Pattern::List(items) => Self::List(items.iter().map(|p| Self::new(p, ctx)).collect()),
            Pattern::Range(start, end) => match (start.parse(), end.parse()) {
                (Ok(start), Ok(end)) => Self::Range(start, end),
                _ => Self::Text(pattern, ctx.palette(), !ctx.options.ignore_case),
            },
            _ => Self::Text(pattern, ctx.palette(), !ctx.options.ignore_case),
        }
    }

    fn matches(&self, color: patinae_color::ColorValue) -> bool {
        match self {
            Self::Exact(value) => *value == Some(color),
            Self::List(items) => items.iter().any(|item| item.matches(color)),
            Self::Range(start, end) => color
                .palette_index()
                .is_some_and(|id| (*start..=*end).contains(&id)),
            Self::Text(pattern, palette, sensitive) => {
                pattern.matches(&palette.format_color(color), *sensitive)
                    || pattern.matches(&color.to_string(), *sensitive)
                    || color
                        .palette_index()
                        .is_some_and(|id| pattern.matches(&id.to_string(), *sensitive))
            }
        }
    }
}

/// Information about an atom during evaluation
struct AtomInfo {
    global_idx: usize,
    mol_idx: usize,
}

/// Evaluate a property-based selection
fn eval_property<F>(ctx: &EvalContext, predicate: F) -> EvalResult<SelectionResult>
where
    F: Fn(&Atom, &AtomInfo) -> bool,
{
    if let Some(mol) = single_molecule(ctx) {
        let atoms = mol.atoms_slice();
        return Ok(SelectionResult::from_predicate(atoms.len(), |global_idx| {
            predicate(
                &atoms[global_idx],
                &AtomInfo {
                    global_idx,
                    mol_idx: 0,
                },
            )
        }));
    }
    let mut result = SelectionResult::new(ctx.total_atoms());

    for (mol_idx, (mol, offset)) in ctx.molecules_with_offsets().enumerate() {
        for (local_idx, atom) in mol.atoms().enumerate() {
            let global_idx = offset + local_idx;
            let info = AtomInfo {
                global_idx,
                mol_idx,
            };
            if predicate(atom, &info) {
                result.set_index(global_idx);
            }
        }
    }

    Ok(result)
}

/// Evaluate peptide sequence selection (single-letter amino acid codes)
fn eval_pepseq(ctx: &EvalContext, pattern: &Pattern) -> EvalResult<SelectionResult> {
    let mut result = SelectionResult::new(ctx.total_atoms());

    for (mol, offset) in ctx.molecules_with_offsets() {
        for (local_idx, atom) in mol.atoms().enumerate() {
            if let Some(code) = three_to_one(&atom.residue.resn) {
                if pattern.matches(&code.to_string(), !ctx.options.ignore_case) {
                    result.set_index(offset + local_idx);
                }
            }
        }
    }

    Ok(result)
}

/// Evaluate generic property access
fn eval_generic_property(
    ctx: &EvalContext,
    name: &str,
    op: CompareOp,
    value: &PropertyValue,
) -> EvalResult<SelectionResult> {
    // Map property names to atom fields
    match name.to_lowercase().as_str() {
        "b" | "b_factor" => {
            if let PropertyValue::Float(v) = value {
                eval_property(ctx, |atom, _| op.compare_f32(atom.b_factor, *v))
            } else {
                Err(EvalError::TypeMismatch {
                    expected: "float".to_string(),
                    got: format!("{:?}", value),
                })
            }
        }
        "q" | "occupancy" => {
            if let PropertyValue::Float(v) = value {
                eval_property(ctx, |atom, _| op.compare_f32(atom.occupancy, *v))
            } else {
                Err(EvalError::TypeMismatch {
                    expected: "float".to_string(),
                    got: format!("{:?}", value),
                })
            }
        }
        "name" => {
            if let PropertyValue::String(v) = value {
                let pattern = Pattern::Exact(v.clone());
                eval_property(ctx, |atom, _| {
                    pattern.matches(&atom.name, !ctx.options.ignore_case)
                })
            } else {
                Err(EvalError::TypeMismatch {
                    expected: "string".to_string(),
                    got: format!("{:?}", value),
                })
            }
        }
        _ => Err(EvalError::InvalidProperty(name.to_string())),
    }
}

/// Evaluate "present" - atoms with coordinates in current state
fn eval_present(ctx: &EvalContext) -> EvalResult<SelectionResult> {
    let mut result = SelectionResult::new(ctx.total_atoms());

    for (mol, offset) in ctx.molecules_with_offsets() {
        let state = ctx.effective_state(mol);
        if let Some(cs) = mol.get_coord_set(state) {
            for local_idx in 0..mol.atom_count() {
                if cs.get_atom_coord(AtomIndex(local_idx as u32)).is_some() {
                    result.set_index(offset + local_idx);
                }
            }
        }
    }

    Ok(result)
}

/// Evaluate macro (slash) notation
fn eval_macro(ctx: &EvalContext, spec: &MacroSpec) -> EvalResult<SelectionResult> {
    eval_property(ctx, |atom, info| {
        // Check each component
        if let Some(ref pattern) = spec.model {
            if let Some(mol) = ctx.molecule(info.mol_idx) {
                if !pattern.matches(&mol.name, !ctx.options.ignore_case) {
                    return false;
                }
            }
        }
        if let Some(ref pattern) = spec.segi {
            if !pattern.matches(&atom.residue.segi, !ctx.options.ignore_case_chain) {
                return false;
            }
        }
        if let Some(ref pattern) = spec.chain {
            if !pattern.matches(&atom.residue.chain, !ctx.options.ignore_case_chain) {
                return false;
            }
        }
        if let Some(ref pattern) = spec.resn {
            if !pattern.matches(&atom.residue.resn, !ctx.options.ignore_case) {
                return false;
            }
        }
        if let Some(ref resi_spec) = spec.resi {
            if !resi_spec.matches(atom.residue.resv, atom.residue.inscode) {
                return false;
            }
        }
        if let Some(ref pattern) = spec.name {
            if !pattern.matches(&atom.name, !ctx.options.ignore_case) {
                return false;
            }
        }
        if let Some(ref pattern) = spec.alt {
            if !pattern.matches(&atom.alt.to_string(), !ctx.options.ignore_case) {
                return false;
            }
        }
        true
    })
}
