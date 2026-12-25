//! Rewrite named selection expressions for storage and replay.

use std::collections::BTreeSet;
use std::fmt::Write;

use crate::pattern::{IntItem, Pattern, ResiItem};
use crate::{format_exact_selector_value, parse, SelectionExpr};
use crate::{parser, ParseError};

/// Replaces references to named selections in `input`, keeping all other text.
///
/// References are exactly the positions the parser reads as named selections:
/// `%name`, `pk*`, and bare names that are not arguments of
/// a selector. Values such as `chain A`, `name sele` or quoted strings are never
/// references. For each reference, `replace` receives the selection name and
/// returns its substitute expression, inserted in parentheses, or `None` to keep
/// the original text.
///
/// # Errors
///
/// Returns the parse error when `input` is not a valid selection expression.
///
/// # Examples
///
/// ```
/// let expanded = patinae_select::replace_selection_references(
///     "sele or (chain sele and name CA)",
///     |name| (name == "sele").then(|| "resi 5".to_owned()),
/// )
/// .unwrap();
/// assert_eq!(expanded, "(resi 5) or (chain sele and name CA)");
/// ```
pub fn replace_selection_references(
    input: &str,
    replace: impl FnMut(&str) -> Option<String>,
) -> Result<String, ParseError> {
    let (_, references) = parser::parse_with_references(input)?;
    Ok(substitute(input, references, replace))
}

fn substitute(
    input: &str,
    references: parser::SelectionReferences,
    mut replace: impl FnMut(&str) -> Option<String>,
) -> String {
    let mut output = String::with_capacity(input.len());
    let mut copied = 0;
    for (span, name) in references {
        if let Some(substitute) = replace(&name) {
            output.push_str(&input[copied..span.start]);
            output.push('(');
            output.push_str(&substitute);
            output.push(')');
            copied = span.end;
        }
    }
    output.push_str(&input[copied..]);
    output
}

/// Parse an update once for evaluating the original query against the previous
/// membership, and expand references to the previous definition in its
/// printable form.
///
/// Updates `name or (picks)` and `name and not (picks)` with exact pick
/// selectors are stored in a normal form instead of nesting the whole
/// previous text: an optional base expression followed by alternating unions
/// that are added or removed, each exact selector appearing at most once.
/// Repeating or reverting a pick therefore never grows the stored text.
/// An unparseable previous definition is never inserted; the reference is kept.
///
/// # Errors
/// Returns the parse error for an invalid new expression.
pub fn parse_redefinition(
    name: &str,
    previous: &str,
    input: &str,
) -> Result<(SelectionExpr, String), ParseError> {
    let (expr, references) = parser::parse_with_references(input)?;
    let display = compact_update(name, previous, &expr).unwrap_or_else(|| {
        let mut valid = None;
        substitute(input, references, |reference| {
            (reference == name && *valid.get_or_insert_with(|| parse(previous).is_ok()))
                .then(|| previous.to_owned())
        })
    });
    Ok((expr, display))
}

/// A selection scoped to one model and optionally one assembly copy.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Term<'a> {
    model: &'a str,
    instance: Option<i32>,
    site: Site<'a>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Site<'a> {
    /// Inclusive atom index range; a single index has equal bounds.
    Atoms(i32, i32),
    Residue(ResidueFilter<'a>, &'a ResiItem),
    Chain(&'a str),
    Segment(&'a str),
    Object,
    /// Connected component containing this seed atom.
    Molecule(i32),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct ResidueFilter<'a> {
    chain: &'a str,
    name: Option<&'a str>,
}

impl Term<'_> {
    fn shares_list(&self, other: &Self) -> bool {
        self.model == other.model
            && self.instance == other.instance
            && match (self.site, other.site) {
                (Site::Atoms(..), Site::Atoms(..)) => true,
                (Site::Residue(a, _), Site::Residue(b, _)) => a == b,
                _ => false,
            }
    }

    /// Disjoint even if the session ignores the case of model or chain names.
    /// Atom and residue selectors are never known to be disjoint.
    fn disjoint(&self, other: &Self) -> bool {
        if !self.model.eq_ignore_ascii_case(other.model)
            || matches!((self.instance, other.instance), (Some(a), Some(b)) if a != b)
        {
            return true;
        }
        match (self.site, other.site) {
            (Site::Atoms(a0, a1), Site::Atoms(b0, b1)) => a1 < b0 || b1 < a0,
            (Site::Residue(a, x), Site::Residue(b, y)) => {
                let (x0, x1) = x.bounds();
                let (y0, y1) = y.bounds();
                !a.chain.eq_ignore_ascii_case(b.chain) || x1 < y0 || y1 < x0
            }
            _ => false,
        }
    }
}

// A click assigns membership to all atoms in its selector. Only its last
// assignment matters, even when other selectors overlap it.
type Terms<'a> = BTreeSet<Term<'a>>;

#[derive(Default, PartialEq)]
struct PickSelection<'a> {
    base: Option<&'a str>,
    runs: Vec<(bool, Terms<'a>)>,
}

fn operation(expr: &SelectionExpr) -> Option<(&SelectionExpr, bool, &SelectionExpr)> {
    match expr {
        SelectionExpr::Or(left, right) => Some((left, true, right)),
        SelectionExpr::And(left, right) => match right.as_ref() {
            SelectionExpr::Not(removed) => Some((left, false, removed)),
            _ => None,
        },
        _ => None,
    }
}

fn grouped_operator(add: bool) -> &'static str {
    if add {
        ") or ("
    } else {
        ") and not ("
    }
}

impl<'a> PickSelection<'a> {
    fn read(source: &'a str, mut expr: &'a SelectionExpr) -> Self {
        let mut text = source;
        let mut selection = Self::default();
        loop {
            if let Some(terms) = exact_terms(expr) {
                if !terms.is_empty() {
                    selection.runs.push((true, terms));
                }
                break;
            }
            // Peel only operations whose spelling we can reproduce. Everything
            // inside is a valid base, including arbitrary user selection text.
            let step = operation(expr).and_then(|(left, add, right)| {
                let terms = exact_terms(right)?;
                let union = render_union(terms.iter());
                let prefix = text
                    .strip_prefix('(')?
                    .strip_suffix(')')?
                    .strip_suffix(&union)?
                    .strip_suffix(grouped_operator(add))?;
                Some((left, prefix, add, terms))
            });
            let Some((left, prefix, add, terms)) = step else {
                selection.base = Some(text);
                break;
            };
            selection.runs.push((add, terms));
            text = prefix;
            expr = left;
        }
        if selection.runs.len() > 1 {
            // An older PRS can contain several assignments of the same term.
            // We peeled the latest operation first.
            let mut seen = BTreeSet::new();
            for (_, terms) in &mut selection.runs {
                terms.retain(|term| seen.insert(*term));
            }
        }
        if selection.base.is_some()
            && text.len() != source.len()
            && !parse(text).is_ok_and(|base| base == *expr)
        {
            return Self {
                base: Some(source),
                runs: Vec::new(),
            };
        }
        selection.runs.reverse();
        selection.coalesce();
        selection
    }

    fn assign(&mut self, add: bool, mut changes: Terms<'a>) {
        if let [(sign, terms)] = self.runs.as_mut_slice() {
            if *sign == add {
                terms.extend(changes);
                return;
            }
        }
        // Remove all previous assignments of these terms, of either sign.
        for (_, terms) in &mut self.runs {
            terms.retain(|term| !changes.contains(term));
        }

        if self.base.is_none() && !add {
            changes.retain(|term| {
                self.runs
                    .iter()
                    .any(|(sign, terms)| *sign && terms.iter().any(|other| !term.disjoint(other)))
            });
        }
        if !changes.is_empty() {
            self.runs.push((add, changes));
        }
        self.coalesce();
    }

    fn coalesce(&mut self) {
        self.runs.retain(|(_, terms)| !terms.is_empty());
        if self.base.is_none() {
            let leading = self.runs.iter().take_while(|(sign, _)| !sign).count();
            self.runs.drain(..leading);
        }
        self.runs.dedup_by(|later, earlier| {
            if later.0 != earlier.0 {
                return false;
            }
            earlier.1.append(&mut later.1);
            true
        });
    }

    fn render(&self) -> String {
        let mut runs = self.runs.iter();
        let base = match self.base {
            Some(base) => base.to_owned(),
            None => runs
                .next()
                .map_or_else(|| "none".into(), |(_, terms)| render_union(terms.iter())),
        };
        let mut text = "(".repeat(runs.len());
        text.push_str(&base);
        for (add, terms) in runs {
            text.push_str(grouped_operator(*add));
            text.push_str(&render_union(terms.iter()));
            text.push(')');
        }
        text
    }
}

fn compact_update(name: &str, previous: &str, update: &SelectionExpr) -> Option<String> {
    let (left, add, delta) = operation(update)?;
    if !matches!(left, SelectionExpr::Selection(reference) if reference == name) {
        return None;
    }
    let changes = exact_terms(delta)?;
    let previous_expr = parse(previous).ok()?;
    let mut selection = PickSelection::read(previous, &previous_expr);
    selection.assign(add, changes);
    let text = selection.render();
    let parsed = parse(&text).ok()?;
    (PickSelection::read(&text, &parsed) == selection).then_some(text)
}

fn exact_terms(expr: &SelectionExpr) -> Option<Terms<'_>> {
    let mut terms = BTreeSet::new();
    collect_terms(expr, &mut terms)?;
    Some(terms)
}

fn collect_terms<'a>(expr: &'a SelectionExpr, terms: &mut BTreeSet<Term<'a>>) -> Option<()> {
    use SelectionExpr::{ByMolecule, Chain, Index, Instance, Model, Name, Or, Resi, Segi};

    match expr {
        Or(left, right) => {
            collect_terms(left, terms)?;
            return collect_terms(right, terms);
        }
        SelectionExpr::None => return Some(()),
        _ => {}
    }
    let mut conjuncts = Vec::new();
    conjunction(expr, &mut conjuncts);
    // AND is commutative. Match each supported shape once in selector order.
    conjuncts.sort_unstable_by_key(|term| match term {
        Instance(_) => 0,
        Model(_) => 1,
        Chain(_) => 2,
        Resi(_) => 3,
        _ => 4,
    });
    let (instance, predicates) = match conjuncts.as_slice() {
        [Instance(spec), rest @ ..] => {
            let [IntItem::Single(copy)] = spec.items.as_slice() else {
                return None;
            };
            (Some(*copy), rest)
        }
        rest => (None, rest),
    };
    if let [ByMolecule(inner)] = predicates {
        let SelectionExpr::And(object, atoms) = inner.as_ref() else {
            return None;
        };
        let (Model(Pattern::Exact(model)), Index(spec)) = (object.as_ref(), atoms.as_ref()) else {
            return None;
        };
        let [IntItem::Single(seed)] = spec.items.as_slice() else {
            return None;
        };
        terms.insert(Term {
            model,
            instance,
            site: Site::Molecule(*seed),
        });
        return Some(());
    }

    let [Model(Pattern::Exact(model)), rest @ ..] = predicates else {
        return None;
    };
    let mut insert = |site| {
        terms.insert(Term {
            model,
            instance,
            site,
        });
    };
    match rest {
        [] => insert(Site::Object),
        [Chain(Pattern::Exact(chain))] => insert(Site::Chain(chain)),
        [Segi(Pattern::Exact(segment))] => insert(Site::Segment(segment)),
        [Index(spec)] => {
            for item in &spec.items {
                let (first, last) = match *item {
                    IntItem::Single(index) => (index, index),
                    IntItem::Range(first, last) => (first, last),
                };
                insert(Site::Atoms(first, last));
            }
        }
        [Chain(Pattern::Exact(chain)), Resi(spec), qualifiers @ ..] => {
            let name = match qualifiers {
                [] => None,
                [Name(Pattern::Exact(name))] => Some(name.as_str()),
                _ => return None,
            };
            for item in &spec.items {
                insert(Site::Residue(ResidueFilter { chain, name }, item));
            }
        }
        _ => return None,
    }
    Some(())
}

fn conjunction<'a>(expr: &'a SelectionExpr, out: &mut Vec<&'a SelectionExpr>) {
    if let SelectionExpr::And(left, right) = expr {
        conjunction(left, out);
        conjunction(right, out);
    } else {
        out.push(expr);
    }
}

/// Emit one selector per group, combining compatible index and residue lists.
fn render_union<'t, 'a: 't>(terms: impl IntoIterator<Item = &'t Term<'a>>) -> String {
    let mut terms = terms.into_iter().peekable();
    let mut groups = Vec::new();
    let mut group = String::new();
    while let Some(term) = terms.next() {
        let first = group.is_empty();
        if first {
            if let Some(copy) = term.instance {
                write!(group, "instance {copy} and ").unwrap();
            }
            if matches!(term.site, Site::Molecule(_)) {
                group.push_str("bymolecule (");
            }
            write!(group, "model {}", format_exact_selector_value(term.model)).unwrap();
        }
        let last = !terms.peek().is_some_and(|next| term.shares_list(next));
        match term.site {
            Site::Object => {}
            Site::Chain(chain) => {
                write!(group, " and chain {}", format_exact_selector_value(chain)).unwrap()
            }
            Site::Segment(segment) => {
                write!(group, " and segi {}", format_exact_selector_value(segment)).unwrap()
            }
            Site::Molecule(seed) => write!(group, " and index {seed})").unwrap(),
            Site::Atoms(a, b) => {
                if first {
                    group.push_str(" and index ");
                }
                write!(group, "{a}").unwrap();
                if a != b {
                    write!(group, "-{b}").unwrap();
                }
            }
            Site::Residue(filter, item) => {
                if first {
                    write!(
                        group,
                        " and chain {} and resi ",
                        format_exact_selector_value(filter.chain)
                    )
                    .unwrap();
                }
                write!(group, "{item}").unwrap();
                if last {
                    if let Some(name) = filter.name {
                        write!(group, " and name {}", format_exact_selector_value(name)).unwrap();
                    }
                }
            }
        }
        if last {
            groups.push(std::mem::take(&mut group));
        } else {
            group.push('+');
        }
    }
    match groups.as_slice() {
        [] => "none".into(),
        [group] => group.clone(),
        _ => format!("({})", groups.join(") or (")),
    }
}

#[test]
fn selection_references_exclude_selector_values_and_keep_source_text() {
    let expand = |input: &str| {
        replace_selection_references(input, |name| match name {
            "A" | "sele" => Some("S".to_owned()),
            "pk*" => Some("P".to_owned()),
            "pk2" => Some("Q".to_owned()),
            _ => None,
        })
    };
    for (input, expected) in [
        // Bare and `%` references; values of selectors stay literal.
        ("A or (chain A and name CA)", "(S) or (chain A and name CA)"),
        ("%A or chain \"A\"", "(S) or chain \"A\""),
        (
            "sele and not (name sele or resn sele or segi sele)",
            "(S) and not (name sele or resn sele or segi sele)",
        ),
        (
            "model sele and resi 2 or sele",
            "model sele and resi 2 or (S)",
        ),
        // Macros name models, not selections.
        ("(sele/CA) or sele", "(sele/CA) or (S)"),
        ("(/sele//A/2) and %sele", "(/sele//A/2) and (S)"),
        // Distance operands and recent-atom aliases.
        (
            "byres A or sele within 3 of A",
            "byres (S) or (S) within 3 of (S)",
        ),
        ("pk* and (pk1 or pk2)", "(P) and (pk1 or (Q))"),
        // Unrelated names and whitespace are copied verbatim.
        ("  selected   or  sele2 ", "  selected   or  sele2 "),
    ] {
        assert_eq!(expand(input).unwrap(), expected, "{input}");
    }
    assert!(expand("A or (chain A").is_err());
}

#[test]
fn accumulation_falls_back_outside_its_acceptance_limits() {
    let residue_10 = "model prot and chain A and resi 10";
    for (previous, selection) in [
        // Operands that are not exact selectors.
        (residue_10, "sele or (resn ALA)"),
        (residue_10, "sele or (model prot and chain A+B and resi 10)"),
        (residue_10, "sele or (model prot and index 1 and name CA)"),
        (residue_10, "sele and not (model prot and resi 10)"),
        // Not a self-reference of `sele`.
        (residue_10, "model prot and chain A and resi 11"),
        (residue_10, "model sele and chain A and resi 11"),
        (residue_10, "sele and (model prot and index 1)"),
    ] {
        assert_eq!(
            compact_update("sele", previous, &parse(selection).unwrap()),
            None,
            "{previous} | {selection}"
        );
    }
    // A model or chain literally named `sele` is a value, not the selection.
    let quoted = compact_update(
        "sele",
        residue_10,
        &parse("sele or (model \"sele\" and chain sele and resi 2)").unwrap(),
    );
    assert_eq!(
        quoted.as_deref(),
        Some("(model prot and chain A and resi 10) or (model sele and chain sele and resi 2)")
    );
}

/// Applies `(remove, pick)` clicks to `start` and returns every stored text.
#[cfg(test)]
fn accumulate(start: &str, clicks: &[(bool, &str)]) -> Vec<String> {
    let mut stored = start.to_owned();
    let mut history = Vec::new();
    for (remove, pick) in clicks {
        let operator = if *remove { "and not" } else { "or" };
        stored = parse_redefinition("sele", &stored, &format!("sele {operator} ({pick})"))
            .unwrap()
            .1;
        history.push(stored.clone());
    }
    history
}

#[test]
fn accumulation_keeps_an_arbitrary_base_and_bounds_repeated_clicks() {
    let picks = [
        "model m and chain A and resi 10",
        "model m and index 3",
        "model m and chain A and resi 10-12",
    ];
    for base in ["resn ALA and not hydro", "x > 1", "(chain A) or (resn GLY)"] {
        let mut clicks = Vec::new();
        for round in 0..30 {
            for (step, pick) in picks.iter().enumerate() {
                clicks.push(((round + step) % 2 == 1, *pick));
            }
        }
        let stored = accumulate(base, &clicks);
        let longest = stored.iter().map(String::len).max().unwrap();
        assert!(
            longest < base.len() + 200,
            "{base}: grew to {longest} bytes"
        );
        // The base text is kept once and never rewritten.
        for text in &stored {
            assert_eq!(text.matches(base).count(), 1, "{text}");
        }
    }
}

#[test]
fn accumulation_normalizes_previous_substitution_chains() {
    // Text stored by plain substitution before this normal form existed.
    let previous = "(((model m and chain A and resi 10) and not (model m and index 3)) \
                    or (model m and index 3)) and not (model m and index 3)";
    let stored = accumulate(previous, &[(false, "model m and index 4")]);
    assert_eq!(stored[0].matches("model m and index 3").count(), 1);
}

#[test]
fn self_reference_expands_only_complete_selection_names() {
    for (input, previous, expected) in [
        ("sele or resi 24", "chain A", "(chain A) or resi 24"),
        (
            "sele and not sele",
            "chain A",
            "(chain A) and not (chain A)",
        ),
        ("chain A or resi 24", "chain B", "chain A or resi 24"),
        ("selected or resi 24", "chain A", "selected or resi 24"),
        ("resi 24 or sele", "chain A", "resi 24 or (chain A)"),
        ("sele or resi 24", "(((", "sele or resi 24"),
    ] {
        assert_eq!(
            parse_redefinition("sele", previous, input).unwrap().1,
            expected,
            "{input}"
        );
    }
}

#[test]
fn mixed_accumulation_keeps_only_distinct_selectors() {
    let residue = |number: i32| format!("model m and chain A and resi {number}");
    let mut clicks = Vec::new();
    for round in 0..20 {
        clicks.push((false, residue(11 + round)));
        for (remove, pick) in [
            (false, "model m and index 3".to_owned()),
            (true, "model m and index 3".to_owned()),
            (true, residue(10)),
            (false, residue(10)),
        ] {
            clicks.push((remove, pick));
        }
    }
    let clicks: Vec<_> = clicks
        .iter()
        .map(|(remove, pick)| (*remove, pick.as_str()))
        .collect();
    let stored = accumulate(&residue(10), &clicks);
    let residues: Vec<String> = (11..=30).map(|number| number.to_string()).collect();
    assert_eq!(
        stored.last().unwrap(),
        &format!(
            "((model m and chain A and resi {}) and not (model m and index 3)) \
             or (model m and chain A and resi 10)",
            residues.join("+")
        )
    );
    // Each stored text lists every residue once plus at most three selectors.
    let longest = stored.iter().map(String::len).max().unwrap();
    assert!(longest < 200, "stored expression grew to {longest} bytes");
}
