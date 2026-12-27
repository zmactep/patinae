//! Reclaims unused allocator pages after native scene changes on the main thread.
//!
//! The policy is inert until a binary registers the collector of the
//! allocator it installed, so hosts call it unconditionally.

use std::cell::Cell;

use patinae_scene::{MoleculeObject, Session};

thread_local! {
    static COLLECT: Cell<Option<fn()>> = const { Cell::new(None) };
}

/// Installs the binary's collector on the thread running its host loop.
pub fn register_collector(collect: fn()) {
    COLLECT.set(Some(collect));
}

/// Bind mimalloc only in executables that install it as their global allocator.
#[macro_export]
macro_rules! register_mimalloc {
    () => {
        $crate::memory::register_collector(|| {
            unsafe extern "C" {
                fn mi_collect(force: bool);
            }
            // SAFETY: The executable links mimalloc v3 via its global allocator.
            // This matches void mi_collect(bool) in mimalloc.h, takes no pointers
            // and collects the calling thread's heap and shared arenas.
            unsafe { mi_collect(true) }
        });
    };
}

// About 64 MiB of atoms on macOS. Purging smaller imports made subsequent
// fragment copies slower. Reclaim half that much on partial deletion.
const LARGE_MOLECULE: usize = 262_144;
// Multi-state imports can parse many coordinate rows per stored atom.
// At this scale our CIF ensemble retained about 16 MiB of temporary pages.
const LARGE_ENSEMBLE_POSITIONS: usize = 16_384;

/// Tracks structural changes for one native session.
#[derive(Debug, Default)]
pub struct MemoryReclaim {
    revision: (u64, u64),
    atoms: usize,
}

impl MemoryReclaim {
    /// Run once after dispatching messages and applying task results.
    pub fn maintain(&mut self, session: &mut Session) {
        let Some(collect) = COLLECT.get() else {
            return;
        };
        if self.should_collect(session, LARGE_MOLECULE) {
            let start = std::time::Instant::now();
            collect();
            log::trace!("Collected unused pages in {:?}", start.elapsed());
        }
    }

    fn should_collect(&mut self, session: &mut Session, threshold: usize) -> bool {
        let revision = (session.task_epoch(), session.registry.generation());
        if self.revision == revision {
            return false;
        }
        let mut atoms = 0;
        let mut largest = 0;
        for object in session.registry.iter() {
            if let Some(molecule) = object.as_any().downcast_ref::<MoleculeObject>() {
                let count = molecule.molecule().atom_count();
                atoms += count;
                largest = largest.max(count);
            }
        }
        let removed = self.atoms.saturating_sub(atoms);
        let imported = session.take_import_sizes();
        let replaced = revision.0 != self.revision.0;
        self.revision = revision;
        self.atoms = atoms;
        imported.atoms >= threshold
            || imported.extra_positions >= LARGE_ENSEMBLE_POSITIONS
            || (replaced && largest >= threshold)
            || removed >= threshold.div_ceil(2)
            || (removed > 0 && atoms == 0)
    }
}

#[test]
fn imports_collect_once_without_waiting_for_messages_or_collecting_copies() {
    let mut kernel = crate::native_kernel();
    let mut policy = MemoryReclaim::default();
    let file = tempfile::Builder::new().suffix(".xyz").tempfile().unwrap();
    std::fs::write(file.path(), "2\nseed\nC 0 0 0\nO 1 0 0\n").unwrap();
    let load = format!("load {}, seed", file.path().display());
    for (command, collect) in [
        (load.as_str(), true),
        ("copy part, seed", false),
        (&load, true),
    ] {
        kernel.execute_command(command, true, None, (1, 1)).unwrap();
        assert_eq!(policy.should_collect(&mut kernel.session, 2), collect);
        kernel.process_messages(None, (1, 1));
        assert!(!policy.should_collect(&mut kernel.session, 2));
    }
}

#[test]
fn only_the_largest_import_in_a_batch_matters() {
    let mut session = Session::new();
    let mut policy = MemoryReclaim::default();
    session.import_molecules([Box::new(molecule("a", 2)), Box::new(molecule("b", 2))]);
    assert!(!policy.should_collect(&mut session, 3));
    session.import_molecules([Box::new(molecule("large", 3))]);
    session.import_molecules([Box::new(molecule("small", 1))]);
    assert!(policy.should_collect(&mut session, 3));
    session.registry.invalidate();
    assert!(!policy.should_collect(&mut session, 3));
    let mut replacement = Session::new();
    replacement.registry.add(molecule("restored", 8));
    session.replace_contents(replacement);
    assert!(policy.should_collect(&mut session, 3));
}

#[test]
fn multi_state_imports_account_for_coordinates_beyond_the_first_model() {
    let mut session = Session::new();
    let mut policy = MemoryReclaim::default();
    let mut ensemble = molecule("ensemble", 512);
    let state = patinae_mol::CoordSet::from_vec3(&[lin_alg::f32::Vec3::default(); 512]);
    for _ in 0..33 {
        ensemble.molecule_mut().add_coord_set(state.clone());
    }
    session.import_molecules([Box::new(ensemble)]);
    assert!(policy.should_collect(&mut session, LARGE_MOLECULE));
    assert!(!policy.should_collect(&mut session, LARGE_MOLECULE));
}

#[test]
fn large_removal_and_empty_scene_collect_once_even_across_session_replacement() {
    let mut session = Session::new();
    let mut policy = MemoryReclaim::default();
    session.registry.add(molecule("seed", 3));
    session.registry.add(molecule("kept", 1));
    session.registry.add(molecule("tiny", 1));
    assert!(!policy.should_collect(&mut session, 3));
    session.remove_object("tiny");
    assert!(!policy.should_collect(&mut session, 3));
    session.remove_object("seed");
    assert!(policy.should_collect(&mut session, 3));
    assert!(!policy.should_collect(&mut session, 3));
    let generation = session.registry.generation();
    session.replace_contents(Session::new());
    // A replacement may reach the previous generation before the next tick.
    while session.registry.generation() < generation {
        session.registry.invalidate();
    }
    assert_eq!(session.registry.generation(), generation);
    assert!(policy.should_collect(&mut session, 3));
    assert!(!policy.should_collect(&mut session, 3));
}

#[cfg(test)]
fn molecule(name: &str, count: usize) -> MoleculeObject {
    let mut molecule = patinae_mol::ObjectMolecule::new(name);
    for _ in 0..count {
        molecule.add_atom(patinae_mol::Atom::new("CA", patinae_mol::Element::Carbon));
    }
    MoleculeObject::from_raw(molecule)
}
