//! Resolve legacy expressions once, after their dependencies are available.

use patinae_select::SelectionExpr;

use super::SelectionMembers;
use crate::Session;

impl Session {
    /// Resolves selections that older files store only as `(name, expression,
    /// visible)`, once, against the current scene.
    ///
    /// Names may refer to each other in any order. Invalid expressions, cycles
    /// and selections that depend on them keep their names as fixed empty
    /// selections.
    pub fn import_selections(&mut self, entries: impl IntoIterator<Item = (String, String, bool)>) {
        // Recent-atom aliases bind before stored names, so they are never dependencies.
        fn stored_names(expr: &SelectionExpr) -> impl Iterator<Item = &str> {
            expr.selection_references()
                .into_iter()
                .filter(|name| crate::recent_atoms::RecentAtomAliases::suffix(name).is_none())
        }
        // Later entries replace earlier ones with the same name.
        let mut pending: ahash::AHashMap<String, (String, bool, Option<SelectionExpr>)> = entries
            .into_iter()
            .map(|(name, expression, visible)| (name, (expression, visible, None)))
            .collect();
        let batch: Vec<String> = pending.keys().cloned().collect();
        let batch: Vec<&str> = batch.iter().map(String::as_str).collect();
        let query = self.selection_query();
        for (name, (expression, _, expr)) in &mut pending {
            *expr = query
                .parse_imported(expression, &batch, name)
                .map_err(|error| log::warn!("Cannot restore selection '{name}': {error}"))
                .ok();
        }
        let mut failed = ahash::AHashSet::new();
        loop {
            // Each pass resolves the names whose references are all resolved.
            let ready: Vec<String> = pending
                .iter()
                .filter(|(_, (_, _, expr))| {
                    expr.as_ref().is_some_and(|expr| {
                        stored_names(expr).all(|name| !pending.contains_key(name))
                    })
                })
                .map(|(name, _)| name.clone())
                .collect();
            if ready.is_empty() {
                break;
            }
            for name in ready {
                let Some((expression, visible, Some(expr))) = pending.remove(&name) else {
                    continue;
                };
                let members = if stored_names(&expr).any(|name| failed.contains(name)) {
                    failed.insert(name.clone());
                    SelectionMembers::default()
                } else {
                    match self.selection_query().evaluate_parsed(&expr, None) {
                        Ok(selected) => selected.into_snapshot(),
                        Err(error) => {
                            log::warn!("Cannot restore selection '{name}': {error}");
                            failed.insert(name.clone());
                            SelectionMembers::default()
                        }
                    }
                };
                self.selections.insert(name, expression, visible, members);
            }
        }
        // Invalid and circular definitions, and everything depending on them.
        for (name, (expression, visible, expr)) in pending {
            if expr.is_some() {
                log::warn!("Cannot restore selection '{name}': unresolved or cyclic reference");
            }
            self.selections
                .insert(name, expression, visible, SelectionMembers::default());
        }
    }
}
#[cfg(test)]
use crate::session::{selected, selection_lifecycle_session};

#[test]
fn imported_expressions_resolve_dependencies_once_in_any_order() {
    let mut session = selection_lifecycle_session(0);
    let entry = |name: &str, expression: &str, visible: bool| {
        (name.to_owned(), expression.to_owned(), visible)
    };
    session.import_selections([
        // Wildcards match names of the same import, but not the name being defined.
        entry("bundle", "pickme*", true),
        entry("pickme_a", "b and name CA", true),
        entry("pickme_b", "b and name CB", true),
        entry("outer", "inner and name CB+CG", false),
        entry("inner", "b and name CA+CB", true),
        entry("loop1", "loop2 or a", true),
        entry("loop2", "loop1", true),
        entry("after_loop", "loop1 or b", true),
        entry("broken", "(((", true),
        entry("after_broken", "broken or b", true),
        entry("nothing", "none", false),
    ]);

    assert_eq!(selected(&session, "inner", "b"), Some(vec![0, 1]));
    assert_eq!(selected(&session, "bundle", "b"), Some(vec![0, 1]));
    let saved = serde_json::to_value(&session).unwrap();
    let reloaded: Session = serde_json::from_value(saved).unwrap();
    assert_eq!(selected(&reloaded, "bundle", "b"), Some(vec![0, 1]));
    assert_eq!(
        reloaded.selections.get_expression("bundle"),
        Some("pickme*")
    );
    assert_eq!(selected(&session, "outer", "b"), Some(vec![1]));
    for name in [
        "loop1",
        "loop2",
        "after_loop",
        "broken",
        "after_broken",
        "nothing",
    ] {
        let entry = session.selections.get(name).unwrap();
        assert_eq!(entry.projections().count(), 0, "{name}");
    }
    let visible = |name| session.selections.is_visible(name);
    assert!(!visible("outer") && visible("inner") && visible("broken") && !visible("nothing"));
    assert_eq!(session.selections.get_expression("loop2"), Some("loop1"));

    // Membership is fixed: renamed atoms and new objects do not change it.
    session
        .registry
        .get_molecule_mut("b")
        .unwrap()
        .molecule_mut()
        .get_atom_mut(patinae_mol::AtomIndex(2))
        .unwrap()
        .name = "CB".into();
    let replacement = selection_lifecycle_session(0).registry.remove("a").unwrap();
    session.insert_object(replacement);
    assert_eq!(selected(&session, "outer", "b"), Some(vec![1]));
    assert_eq!(selected(&session, "nothing", "a"), None);
}

#[test]
fn imported_recent_atom_aliases_take_precedence_over_saved_names() {
    let mut session = selection_lifecycle_session(0);
    let molecule = session.registry.get_molecule("b").unwrap().molecule();
    let path =
        crate::canonical_atom_path_for_atom("b", molecule, patinae_mol::AtomIndex(2)).unwrap();
    session
        .recent_atoms
        .insert(path, patinae_settings::groups::RecentPickLimit::Unlimited);
    session.import_selections([
        ("indicate".into(), "pk1".into(), true),
        ("pk1".into(), "(((".into(), false),
    ]);

    assert_eq!(selected(&session, "indicate", "b"), Some(vec![2]));
    assert_eq!(
        session.selections.get("pk1").unwrap().projections().count(),
        0
    );
}
