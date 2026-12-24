//! Scene snapshot management
//!
//! This module provides named scene snapshots for storing and recalling
//! visualization states (named state snapshots).

use ahash::AHashMap;
use bitflags::bitflags;
use patinae_color::ColorValue;
use patinae_mol::RepMask;
use serde::{Deserialize, Serialize};

use crate::camera::{Camera, SceneView};
use crate::error::{SceneError, SceneResult};
use crate::object::{DirtyFlags, MoleculeObject, ObjectRegistry};

bitflags! {
    /// Flags indicating what to store in a scene
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SceneStoreMask: u32 {
        /// Store camera view
        const VIEW = 0x01;
        /// Store object enabled/disabled state
        const ACTIVE = 0x02;
        /// Store colors
        const COLOR = 0x04;
        /// Store representation visibility
        const REP = 0x08;
        /// Store frame/state index
        const FRAME = 0x10;
        /// Store thumbnail image
        const THUMBNAIL = 0x20;
        /// Store everything
        const ALL = 0x3F;
    }
}

impl Default for SceneStoreMask {
    fn default() -> Self {
        SceneStoreMask::ALL
    }
}

/// Per-atom stored properties within an object
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScenePerAtomData {
    /// All atom color assignments, including representation overrides
    pub colors: patinae_mol::AtomColors,
    /// Visible representations
    pub visible_reps: RepMask,
    /// Legacy scenes restore only the base color, preserving representation edits.
    #[serde(default)]
    pub base_color_only: bool,
}

impl ScenePerAtomData {
    fn restore_colors(&self, colors: &mut patinae_mol::AtomColors) {
        if self.base_color_only {
            colors.base = self.colors.base;
        } else {
            colors.clone_from(&self.colors);
        }
    }
}

/// Per-object stored properties in a scene
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SceneObjectData {
    /// Object enabled state
    pub enabled: bool,
    /// Object color
    pub color: ColorValue,
    /// Visible representations
    pub visible_reps: RepMask,
    /// Object-level draw mask.
    #[serde(default)]
    pub draw_reps: Option<RepMask>,
    /// Draw-mask reps that may be restored without per-atom rewrites.
    #[serde(default)]
    pub draw_mask_restorable_reps: Option<RepMask>,
    /// Current state index
    pub current_state: usize,
    /// Per-atom data (indexed parallel to molecule atoms)
    /// Only populated for molecule objects when COLOR or REP flags are set
    pub per_atom_data: Vec<ScenePerAtomData>,
}

impl SceneObjectData {
    fn restore_atoms(&self, object: &mut MoleculeObject, dirty: DirtyFlags) {
        if self.per_atom_data.is_empty()
            || object.molecule().atom_count() != self.per_atom_data.len()
        {
            object.invalidate(dirty);
            return;
        }

        let mol = object.molecule_mut_with_dirty(dirty);
        if dirty == DirtyFlags::COLOR {
            // Preserve structural caches when only recoloring.
            for ((_, colors), stored) in mol.atom_colors_mut().zip(&self.per_atom_data) {
                stored.restore_colors(colors);
            }
        } else {
            for (atom, stored) in mol.atoms_mut().zip(&self.per_atom_data) {
                if dirty.contains(DirtyFlags::COLOR) {
                    stored.restore_colors(&mut atom.repr.colors);
                }
                atom.repr.visible_reps = stored.visible_reps;
            }
        }
    }
}

/// A stored scene snapshot
///
/// A scene captures the visualization state at a particular moment,
/// including camera position, object visibility, colors, and representations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Scene {
    /// Scene name/key
    pub name: String,
    /// What was stored in this scene
    pub storemask: SceneStoreMask,
    /// Camera view state
    pub view: SceneView,
    /// Zero-based movie position, independent of each object's display state.
    pub frame: usize,
    /// Message to display when scene is recalled
    pub message: String,
    /// Optional thumbnail image (PNG data)
    pub thumbnail: Option<Vec<u8>>,
    /// Per-object data (keyed by object name)
    pub object_data: AHashMap<String, SceneObjectData>,
}

impl Scene {
    /// Create a new empty scene
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            storemask: SceneStoreMask::default(),
            view: SceneView::default(),
            frame: 0,
            message: String::new(),
            thumbnail: None,
            object_data: AHashMap::new(),
        }
    }

    /// Create a scene by capturing current state
    pub fn capture(
        name: impl Into<String>,
        storemask: SceneStoreMask,
        camera: &Camera,
        registry: &ObjectRegistry,
    ) -> Self {
        let mut scene = Self::new(name);
        scene.storemask = storemask;

        // Capture view
        if storemask.contains(SceneStoreMask::VIEW) {
            scene.view = camera.current_view();
        }

        // Capture object states
        if storemask.intersects(
            SceneStoreMask::ACTIVE
                | SceneStoreMask::COLOR
                | SceneStoreMask::REP
                | SceneStoreMask::FRAME,
        ) {
            let color = storemask.contains(SceneStoreMask::COLOR);
            let rep = storemask.contains(SceneStoreMask::REP);
            for obj in registry.iter() {
                let state = obj.state();
                let mut obj_data = SceneObjectData {
                    enabled: storemask.contains(SceneStoreMask::ACTIVE) && state.enabled,
                    color: if color {
                        state.color
                    } else {
                        ColorValue::INHERIT
                    },
                    visible_reps: if rep {
                        state.visible_reps
                    } else {
                        RepMask::NONE
                    },
                    draw_reps: rep.then_some(state.draw_reps),
                    draw_mask_restorable_reps: rep.then_some(state.draw_mask_restorable_reps),
                    current_state: if storemask.contains(SceneStoreMask::FRAME) {
                        obj.current_state()
                    } else {
                        0
                    },
                    per_atom_data: Vec::new(),
                };
                if color || rep {
                    if let Some(mol) = obj.as_any().downcast_ref::<MoleculeObject>() {
                        obj_data.per_atom_data = mol
                            .molecule()
                            .atoms()
                            .map(|atom| ScenePerAtomData {
                                colors: if color {
                                    atom.repr.colors.clone()
                                } else {
                                    Default::default()
                                },
                                visible_reps: if rep {
                                    atom.repr.visible_reps
                                } else {
                                    RepMask::NONE
                                },
                                base_color_only: false,
                            })
                            .collect();
                    }
                }
                scene.object_data.insert(obj.name().to_string(), obj_data);
            }
        }

        scene
    }

    /// Apply this scene to the camera and registry
    pub fn apply(
        &self,
        camera: &mut Camera,
        registry: &mut ObjectRegistry,
        animate: bool,
        duration: f32,
    ) {
        self.apply_masked(camera, registry, SceneStoreMask::ALL, animate, duration);
    }

    // Movie playback applies the snapshot without seeking. Explicit recalls
    // also use the returned frame to restore the movie cursor.
    fn apply_masked(
        &self,
        camera: &mut Camera,
        registry: &mut ObjectRegistry,
        requested: SceneStoreMask,
        animate: bool,
        duration: f32,
    ) -> Option<usize> {
        let mask = self.storemask & requested;
        if mask.contains(SceneStoreMask::VIEW) {
            if animate && duration > 0.0 {
                camera.animate_to(self.view.clone(), duration);
            } else {
                camera.set_view(self.view.clone());
            }
        }

        let color = mask.contains(SceneStoreMask::COLOR);
        let rep = mask.contains(SceneStoreMask::REP);
        let mut dirty = DirtyFlags::empty();
        dirty.set(DirtyFlags::COLOR, color);
        dirty.set(DirtyFlags::REPS, rep);
        for (name, obj_data) in &self.object_data {
            let Some(obj) = registry.get_mut(name) else {
                continue;
            };
            if !dirty.is_empty() {
                if let Some(mol) = obj.as_any_mut().downcast_mut::<MoleculeObject>() {
                    obj_data.restore_atoms(mol, dirty);
                }
            }

            let state = obj.state_mut();
            if mask.contains(SceneStoreMask::ACTIVE) {
                state.enabled = obj_data.enabled;
            }
            if color {
                state.color = obj_data.color;
            }
            if rep {
                state.visible_reps = obj_data.visible_reps;
                state.draw_reps = obj_data.draw_reps.unwrap_or(obj_data.visible_reps);
                state.draw_mask_restorable_reps = obj_data
                    .draw_mask_restorable_reps
                    .unwrap_or(RepMask::NONE)
                    .intersection(RepMask::DRAW_MASK_REPS);
            }
            if mask.contains(SceneStoreMask::FRAME) {
                obj.set_current_state(obj_data.current_state);
            }
        }
        mask.contains(SceneStoreMask::FRAME).then_some(self.frame)
    }
}

/// Scene manager for storing and recalling named scenes
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SceneManager {
    /// Stored scenes by name
    scenes: AHashMap<String, Scene>,
    /// Ordered list of scene names
    scene_order: Vec<String>,
    /// Currently active scene (if any)
    current: Option<String>,
}

impl SceneManager {
    /// Create a new empty scene manager
    pub fn new() -> Self {
        Self::default()
    }

    /// Get the number of stored scenes
    pub fn len(&self) -> usize {
        self.scenes.len()
    }

    /// Check if there are no stored scenes
    pub fn is_empty(&self) -> bool {
        self.scenes.is_empty()
    }

    /// Store a new scene or update an existing one
    pub fn store(
        &mut self,
        key: &str,
        storemask: SceneStoreMask,
        camera: &Camera,
        registry: &ObjectRegistry,
    ) {
        self.store_with_message(key, storemask, camera, registry, 0, String::new());
    }

    pub(crate) fn store_with_message(
        &mut self,
        key: &str,
        storemask: SceneStoreMask,
        camera: &Camera,
        registry: &ObjectRegistry,
        frame: usize,
        message: String,
    ) {
        let mut scene = Scene::capture(key, storemask, camera, registry);
        if storemask.contains(SceneStoreMask::FRAME) {
            scene.frame = frame;
        }
        scene.message = message;

        // Update order if new scene
        if !self.scenes.contains_key(key) {
            self.scene_order.push(key.to_string());
        }

        self.scenes.insert(key.to_string(), scene);
    }

    /// Recall a scene by name.
    ///
    /// # Errors
    ///
    /// Returns an error if no scene exists for `key`.
    pub fn recall(
        &mut self,
        key: &str,
        camera: &mut Camera,
        registry: &mut ObjectRegistry,
        animate: bool,
        duration: f32,
    ) -> SceneResult<()> {
        self.recall_masked(
            key,
            camera,
            registry,
            SceneStoreMask::ALL,
            animate,
            duration,
        )?;
        Ok(())
    }

    pub(crate) fn recall_masked(
        &mut self,
        key: &str,
        camera: &mut Camera,
        registry: &mut ObjectRegistry,
        mask: SceneStoreMask,
        animate: bool,
        duration: f32,
    ) -> SceneResult<Option<usize>> {
        let scene = self.require(key)?;
        let frame = scene.apply_masked(camera, registry, mask, animate, duration);
        self.current = Some(key.to_string());
        Ok(frame)
    }

    pub(crate) fn require(&self, key: &str) -> SceneResult<&Scene> {
        self.get(key)
            .ok_or_else(|| SceneError::scene_not_found(key))
    }

    /// Get a scene by name
    pub fn get(&self, key: &str) -> Option<&Scene> {
        self.scenes.get(key)
    }

    /// Get a mutable scene by name
    pub fn get_mut(&mut self, key: &str) -> Option<&mut Scene> {
        self.scenes.get_mut(key)
    }

    /// Delete a scene by name
    pub fn delete(&mut self, key: &str) -> Option<Scene> {
        self.scene_order.retain(|k| k != key);
        if self.current.as_deref() == Some(key) {
            self.current = None;
        }
        self.scenes.remove(key)
    }

    /// Get the list of scene names in order
    pub fn list(&self) -> &[String] {
        &self.scene_order
    }

    /// Get an iterator over all scenes
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Scene)> {
        self.scene_order
            .iter()
            .filter_map(|k| self.scenes.get(k).map(|s| (k.as_str(), s)))
    }

    /// Get the currently active scene name
    pub fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    /// Get the next scene in the list (wrapping around)
    pub fn next(&self) -> Option<&str> {
        if self.scene_order.is_empty() {
            return None;
        }

        let current_idx = self
            .current
            .as_ref()
            .and_then(|c| self.scene_order.iter().position(|k| k == c))
            .unwrap_or(self.scene_order.len() - 1);

        let next_idx = (current_idx + 1) % self.scene_order.len();
        Some(&self.scene_order[next_idx])
    }

    /// Get the previous scene in the list (wrapping around)
    pub fn prev(&self) -> Option<&str> {
        if self.scene_order.is_empty() {
            return None;
        }

        let current_idx = self
            .current
            .as_ref()
            .and_then(|c| self.scene_order.iter().position(|k| k == c))
            .unwrap_or(0);

        let prev_idx = if current_idx == 0 {
            self.scene_order.len() - 1
        } else {
            current_idx - 1
        };

        Some(&self.scene_order[prev_idx])
    }

    /// Recall the next scene.
    ///
    /// # Errors
    ///
    /// Returns an error if no scenes are stored.
    pub fn recall_next(
        &mut self,
        camera: &mut Camera,
        registry: &mut ObjectRegistry,
        animate: bool,
        duration: f32,
    ) -> SceneResult<()> {
        let key = self
            .next()
            .ok_or_else(|| SceneError::scene_not_found("no scenes"))?
            .to_string();
        self.recall(&key, camera, registry, animate, duration)
    }

    /// Recall the previous scene.
    ///
    /// # Errors
    ///
    /// Returns an error if no scenes are stored.
    pub fn recall_prev(
        &mut self,
        camera: &mut Camera,
        registry: &mut ObjectRegistry,
        animate: bool,
        duration: f32,
    ) -> SceneResult<()> {
        let key = self
            .prev()
            .ok_or_else(|| SceneError::scene_not_found("no scenes"))?
            .to_string();
        self.recall(&key, camera, registry, animate, duration)
    }

    /// Clear all scenes
    pub fn clear(&mut self) {
        self.scenes.clear();
        self.scene_order.clear();
        self.current = None;
    }

    /// Rename a scene.
    ///
    /// # Errors
    ///
    /// Returns an error if `old_key` does not exist.
    pub fn rename(&mut self, old_key: &str, new_key: &str) -> SceneResult<()> {
        if !self.scenes.contains_key(old_key) {
            return Err(SceneError::scene_not_found(old_key));
        }

        if let Some(mut scene) = self.scenes.remove(old_key) {
            scene.name = new_key.to_string();
            self.scenes.insert(new_key.to_string(), scene);

            // Update order
            for k in &mut self.scene_order {
                if k == old_key {
                    *k = new_key.to_string();
                }
            }

            // Update current
            if self.current.as_deref() == Some(old_key) {
                self.current = Some(new_key.to_string());
            }
        }

        Ok(())
    }

    /// Reorder scenes
    pub fn set_order(&mut self, order: &[&str]) {
        let mut new_order = Vec::new();
        let mut used = std::collections::HashSet::new();

        // Add scenes in the specified order
        for key in order {
            if self.scenes.contains_key(*key) && !used.contains(*key) {
                new_order.push((*key).to_string());
                used.insert(*key);
            }
        }

        // Add any remaining scenes at the end
        for key in &self.scene_order {
            if !used.contains(key.as_str()) {
                new_order.push(key.clone());
            }
        }

        self.scene_order = new_order;
    }
}

#[test]
fn masked_recall_keeps_atom_colors_and_draw_masks_independent() {
    use crate::object::Object;

    let mut mol = patinae_mol::ObjectMolecule::new("mol");
    mol.add_atom(patinae_mol::Atom::default());
    let mut object = MoleculeObject::new(mol);
    object.show(RepMask::CARTOON);
    object.hide(RepMask::CARTOON);
    let mut registry = ObjectRegistry::new();
    registry.add(object);
    let mut camera = Camera::new();
    let scene = Scene::capture("saved", SceneStoreMask::ALL, &camera, &registry);
    let object = registry.get_molecule_mut("mol").unwrap();
    object.show(RepMask::STICKS);
    let blue = ColorValue::rgb(0, 0, 255);
    object.molecule_mut().atoms_slice_mut()[0].repr.colors.stick = blue;
    object.clear_dirty();

    scene.apply_masked(&mut camera, &mut registry, SceneStoreMask::VIEW, false, 0.);
    assert!(registry
        .get_molecule("mol")
        .unwrap()
        .dirty_flags()
        .is_empty());
    scene.apply_masked(&mut camera, &mut registry, SceneStoreMask::REP, false, 0.);
    let object = registry.get_molecule_mut("mol").unwrap();
    let atom = &object.molecule().atoms_slice()[0];
    assert_eq!(atom.repr.colors.stick, blue);
    assert!(!atom.repr.visible_reps.is_visible(RepMask::STICKS));
    assert!(object.state().can_restore_draw_mask(RepMask::CARTOON));
    assert!(!object.draw_reps().is_visible(RepMask::CARTOON));
    assert_eq!(object.dirty_flags(), DirtyFlags::REPS);

    object.show(RepMask::STICKS);
    object.clear_dirty();
    scene.apply_masked(&mut camera, &mut registry, SceneStoreMask::COLOR, false, 0.);
    let object = registry.get_molecule("mol").unwrap();
    let atom = &object.molecule().atoms_slice()[0];
    assert_ne!(atom.repr.colors.stick, blue);
    assert!(atom.repr.visible_reps.is_visible(RepMask::STICKS));
    assert!(object.draw_reps().is_visible(RepMask::STICKS));
    assert_eq!(object.dirty_flags(), DirtyFlags::COLOR);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::Camera;
    use crate::object::ObjectRegistry;

    #[test]
    fn recall_restores_every_atom_color_field() {
        let mut mol = patinae_mol::ObjectMolecule::new("mol");
        mol.add_atom(patinae_mol::Atom::default());
        let mut registry = ObjectRegistry::new();
        registry.add(crate::MoleculeObject::new(mol));
        let fields = [
            "cartoon_color",
            "ribbon_color",
            "stick_color",
            "line_color",
            "surface_color",
            "mesh_color",
            "sphere_color",
            "dot_color",
            "ellipsoid_color",
        ];
        let original = {
            let mol = registry.get_molecule_mut("mol").unwrap().molecule_mut();
            let (_, colors) = mol.get_atom_colors_mut(patinae_mol::AtomIndex(0)).unwrap();
            colors.base = patinae_color::ColorValue::rgb(1, 2, 3);
            for (index, name) in fields.iter().enumerate() {
                *patinae_mol::AtomColors::representation_field(name).unwrap()(colors) =
                    patinae_color::ColorValue::palette(index as u32);
            }
            colors.clone()
        };
        let mut camera = Camera::new();
        let saved = Scene::capture("saved", SceneStoreMask::COLOR, &camera, &registry);
        *registry
            .get_molecule_mut("mol")
            .unwrap()
            .molecule_mut()
            .get_atom_colors_mut(patinae_mol::AtomIndex(0))
            .unwrap()
            .1 = Default::default();
        saved.apply(&mut camera, &mut registry, false, 0.0);
        assert_eq!(
            registry
                .get_molecule("mol")
                .unwrap()
                .molecule()
                .atoms_slice()[0]
                .repr
                .colors,
            original
        );
    }

    #[test]
    fn test_scene_store_recall() {
        let mut manager = SceneManager::new();
        let camera = Camera::new();
        let registry = ObjectRegistry::new();

        manager.store("scene1", SceneStoreMask::ALL, &camera, &registry);
        assert_eq!(manager.len(), 1);
        assert!(manager.get("scene1").is_some());
    }

    #[test]
    fn test_scene_navigation() {
        let mut manager = SceneManager::new();
        let camera = Camera::new();
        let registry = ObjectRegistry::new();

        manager.store("s1", SceneStoreMask::ALL, &camera, &registry);
        manager.store("s2", SceneStoreMask::ALL, &camera, &registry);
        manager.store("s3", SceneStoreMask::ALL, &camera, &registry);

        assert_eq!(manager.next(), Some("s1"));

        manager.current = Some("s1".to_string());
        assert_eq!(manager.next(), Some("s2"));
        assert_eq!(manager.prev(), Some("s3")); // wraps around
    }

    #[test]
    fn test_scene_delete() {
        let mut manager = SceneManager::new();
        let camera = Camera::new();
        let registry = ObjectRegistry::new();

        manager.store("s1", SceneStoreMask::ALL, &camera, &registry);
        manager.store("s2", SceneStoreMask::ALL, &camera, &registry);

        manager.delete("s1");
        assert_eq!(manager.len(), 1);
        assert!(manager.get("s1").is_none());
        assert!(manager.get("s2").is_some());
    }

    #[test]
    fn test_scene_rename() {
        let mut manager = SceneManager::new();
        let camera = Camera::new();
        let registry = ObjectRegistry::new();

        manager.store("old", SceneStoreMask::ALL, &camera, &registry);
        manager.rename("old", "new").unwrap();

        assert!(manager.get("old").is_none());
        assert!(manager.get("new").is_some());
    }

    #[test]
    fn test_storemask() {
        let mask = SceneStoreMask::VIEW | SceneStoreMask::ACTIVE;
        assert!(mask.contains(SceneStoreMask::VIEW));
        assert!(mask.contains(SceneStoreMask::ACTIVE));
        assert!(!mask.contains(SceneStoreMask::COLOR));
    }
}
