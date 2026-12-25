//! Named selection management
//!
//! A named selection keeps its expression for display and the fixed physical
//! atoms it selected. Object lifecycle edits carry that membership along
//! without evaluating the expression again.

mod import;
mod membership;
mod query;
mod serialization;

use ahash::AHashMap;
use serde::Serialize;

use crate::recent_atoms::RecentAtomAliases;
use crate::Session;
use membership::SelectionMembers;
#[doc(inline)]
pub use query::{SceneSelection, SelectionQuery};
pub(crate) use serialization::SavedSelections;

/// Entry for a named selection
#[derive(Debug, Clone, Serialize)]
pub struct SelectionEntry {
    /// The selection expression
    pub expression: String,
    /// Whether the selection indicators are visible
    pub visible: bool,
    /// Fixed membership; possibly empty.
    members: SelectionMembers,
}

/// Manager for named selections
///
/// Stores named selections with their fixed membership; it never evaluates expressions.
#[derive(Debug, Default, Clone, Serialize)]
pub struct SelectionManager {
    /// Named selections (name -> entry with expression and visibility)
    selections: AHashMap<String, SelectionEntry>,
    /// Generation counter, incremented on structural changes (add/remove/rename)
    #[serde(skip)]
    generation: u64,
}

impl SelectionManager {
    /// Create a new empty selection manager
    pub fn new() -> Self {
        Self::default()
    }

    /// Get the generation counter (incremented on structural changes)
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Force observers that track `generation()` to resync.
    pub fn invalidate(&mut self) {
        self.generation += 1;
    }

    /// Get a selection entry by name
    pub fn get(&self, name: &str) -> Option<&SelectionEntry> {
        self.selections.get(name)
    }

    /// Get a selection expression by name
    pub fn get_expression(&self, name: &str) -> Option<&str> {
        self.selections.get(name).map(|e| e.expression.as_str())
    }

    fn insert(
        &mut self,
        name: String,
        expression: String,
        visible: bool,
        members: SelectionMembers,
    ) {
        self.selections.insert(
            name,
            SelectionEntry {
                expression,
                visible,
                members,
            },
        );
        self.generation += 1;
    }

    #[cfg(test)]
    pub(crate) fn define_snapshot(
        &mut self,
        name: &str,
        expression: &str,
        rows: Vec<(&str, Option<u32>, patinae_select::SelectionResult)>,
    ) {
        self.insert(
            name.to_owned(),
            expression.to_owned(),
            true,
            SelectionMembers::from_rows(rows),
        );
    }

    /// Remove a named selection
    ///
    /// Returns true if the selection existed and was removed.
    pub fn remove(&mut self, name: &str) -> bool {
        let removed = self.selections.remove(name).is_some();
        if removed {
            self.generation += 1;
        }
        removed
    }

    /// Get all selection names
    pub fn names(&self) -> Vec<String> {
        self.selections.keys().cloned().collect()
    }

    /// Rename a named selection
    ///
    /// Returns true if the selection existed and was renamed.
    pub fn rename(&mut self, old_name: &str, new_name: &str) -> bool {
        if let Some(entry) = self.selections.remove(old_name) {
            self.selections.insert(new_name.to_string(), entry);
            self.generation += 1;
            true
        } else {
            false
        }
    }

    /// Check if a selection exists
    pub fn contains(&self, name: &str) -> bool {
        self.selections.contains_key(name)
    }

    /// Get the number of selections
    pub fn len(&self) -> usize {
        self.selections.len()
    }

    /// Check if there are no selections
    pub fn is_empty(&self) -> bool {
        self.selections.is_empty()
    }

    /// Set the visibility of a named selection's indicators
    pub fn set_visible(&mut self, name: &str, visible: bool) {
        if let Some(entry) = self.selections.get_mut(name) {
            if entry.visible != visible {
                entry.visible = visible;
                self.generation += 1;
            }
        }
    }

    /// Check if a named selection's indicators are visible
    pub fn is_visible(&self, name: &str) -> bool {
        self.selections
            .get(name)
            .map(|e| e.visible)
            .unwrap_or(false)
    }

    /// Clear all selection indicators (hide all visible selections)
    pub fn clear_indication(&mut self) {
        let had_visible = self.selections.values().any(|e| e.visible);
        for entry in self.selections.values_mut() {
            entry.visible = false;
        }
        if had_visible {
            self.generation += 1;
        }
    }

    /// Get the currently indicated selection expression
    ///
    /// Returns the first visible selection expression for backwards compatibility.
    pub fn indicated_selection(&self) -> Option<&str> {
        self.selections
            .values()
            .find(|e| e.visible)
            .map(|e| e.expression.as_str())
    }

    /// Get an iterator over all selections
    pub fn iter(&self) -> impl Iterator<Item = (&String, &SelectionEntry)> {
        self.selections.iter()
    }

    /// Get selection names matching a wildcard pattern.
    ///
    /// Supports `*` (any characters) and `?` (single character) via
    /// `patinae_select::Pattern::Wildcard`. Pattern `*` or `all` matches everything.
    pub fn matching(&self, pattern: &str) -> Vec<&str> {
        let matches = name_pattern(pattern);
        self.selections
            .keys()
            .map(String::as_str)
            .filter(|name| matches(name))
            .collect()
    }

    /// Get an iterator over visible selections
    pub fn visible_selections(&self) -> impl Iterator<Item = (&str, &str)> {
        self.selections
            .iter()
            .filter(|(_, entry)| entry.visible)
            .map(|(name, entry)| (name.as_str(), entry.expression.as_str()))
    }

    /// Clear all selections
    pub fn clear(&mut self) {
        if !self.selections.is_empty() {
            self.selections.clear();
            self.generation += 1;
        }
    }
}

/// Matches selection names: `*` and `all` match every name, otherwise wildcards apply.
fn name_pattern(pattern: &str) -> impl Fn(&str) -> bool {
    let all = pattern == "*" || pattern == "all";
    let wildcard = patinae_select::Pattern::Wildcard(pattern.to_string());
    move |name| all || wildcard.matches(name, false)
}

impl Session {
    /// Returns the stored definition visible under this selection name.
    pub fn referenced_selection(&self, name: &str) -> Option<&str> {
        if RecentAtomAliases::suffix(name).is_some() {
            return None;
        }
        self.selections.get_expression(name)
    }

    pub(crate) fn selection_options(&self) -> patinae_select::SelectionOptions {
        query::options(&self.settings)
    }

    /// Borrow the inputs of a scene selection without changing displayed states.
    pub fn selection_query(&self) -> SelectionQuery<'_> {
        SelectionQuery::new(
            &self.registry,
            &self.selections,
            &self.recent_atoms,
            &self.settings,
            &self.named_palette,
        )
    }

    /// Store the current physical membership and return its source atom count.
    ///
    /// An empty result removes `name` instead, so the scene changes once.
    ///
    /// # Errors
    /// Invalid expressions and states leave the previous definition untouched.
    pub fn store_selection(
        &mut self,
        name: &str,
        expression: &str,
        state: Option<usize>,
    ) -> Result<usize, String> {
        // Evaluate references against the previous snapshot. Only the printable
        // definition is rewritten to keep repeated interactive picks compact.
        let query = self.selection_query();
        let update = self.referenced_selection(name).and_then(|previous| {
            patinae_select::parse_redefinition(name, previous, expression).ok()
        });
        let (expr, display) = match update {
            Some(update) => update,
            None => {
                let (expr, display) = query.parse_text(expression, &[], None)?;
                (expr, display.into_owned())
            }
        };
        let selected = query.evaluate_parsed(&expr, state)?;
        let display = selected
            .aliases
            .freeze(display)
            .map_err(|e| e.to_string())?;
        let members = selected.into_snapshot();
        let count = members.count();
        if count == 0 {
            self.selections.remove(name);
            return Ok(0);
        }
        self.selections
            .insert(name.to_owned(), display, true, members);
        Ok(count)
    }
}

#[test]
fn test_selection_manager_basic() {
    let mut manager = SelectionManager::new();

    manager.define_snapshot("sel1", "chain A", Vec::new());
    assert!(manager.contains("sel1"));
    assert_eq!(manager.get_expression("sel1"), Some("chain A"));

    manager.define_snapshot("sel2", "resn ALA", Vec::new());
    assert_eq!(manager.len(), 2);

    assert!(manager.remove("sel1"));
    assert!(!manager.contains("sel1"));
    assert_eq!(manager.len(), 1);
}

#[test]
fn test_selection_visibility() {
    let mut manager = SelectionManager::new();

    manager.define_snapshot("sel1", "chain A", Vec::new());
    assert!(manager.is_visible("sel1"));

    manager.set_visible("sel1", false);
    assert!(!manager.is_visible("sel1"));

    manager.set_visible("sel1", true);
    assert!(manager.is_visible("sel1"));
}

#[test]
fn indicated_selection_is_the_first_visible_expression() {
    let mut manager = SelectionManager::new();

    manager.define_snapshot("indicate", "chain B", Vec::new());
    assert!(manager.contains("indicate"));
    assert_eq!(manager.get_expression("indicate"), Some("chain B"));
    assert_eq!(manager.indicated_selection(), Some("chain B"));
}

#[test]
fn test_clear_indication() {
    let mut manager = SelectionManager::new();

    manager.define_snapshot("sel1", "chain A", Vec::new());
    manager.define_snapshot("sel2", "chain B", Vec::new());

    manager.clear_indication();

    assert!(!manager.is_visible("sel1"));
    assert!(!manager.is_visible("sel2"));
    assert!(manager.indicated_selection().is_none());
}
