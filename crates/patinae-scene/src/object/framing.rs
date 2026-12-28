//! Bounds of displayed molecules and assembly copies for automatic clipping.

use lin_alg::f32::{Mat4, Vec3};
use patinae_mol::{Atom, AtomIndex, RepMask};
use patinae_settings::{ResolvedSettings, Settings};

use super::{MoleculeObject, Object, ObjectRegistry};

const BOND_REPS: RepMask = RepMask::STICKS.union(RepMask::LINES);

impl ObjectRegistry {
    /// Return the rotation radius of molecules intersecting the sides of the view.
    pub(crate) fn visible_molecule_radius(
        &self,
        origin: Vec3,
        view_projection: Mat4,
        settings: &Settings,
    ) -> f32 {
        let columns: [[f32; 4]; 4] = view_projection.into();
        // Clip-space w ± x, w ± y and w. The last rejects copies entirely behind
        // the eye in perspective and is always positive in orthographic views.
        // Deliberately omit both depth planes: these are what we are fitting.
        let planes = [(0, 1.), (0, -1.), (1, 1.), (1, -1.), (3, 0.)].map(|(row, sign)| {
            let [x, y, z, offset] = columns.map(|c| c[3] + sign * c[row]);
            let normal = Vec3::new(x, y, z);
            (normal, offset, normal.magnitude())
        });
        let mut radius = 0.0_f32;
        for object in self.enabled_objects() {
            let Some(mol) = object.as_any().downcast_ref::<MoleculeObject>() else {
                continue;
            };
            if mol.effective_reps().is_empty() {
                continue;
            }
            let Some(coords) = mol.display_coord_set() else {
                continue;
            };
            let settings = ResolvedSettings::resolve(settings, mol.overrides());
            let molecule = mol.molecule();
            let bonds = mol.effective_reps().intersection(BOND_REPS);
            let bond_padding = settings.stick.bond_padding();
            let padding = |index: AtomIndex, subset: &[u32]| {
                let atom = molecule.get_atom(index)?;
                let reps = mol.effective_atom_reps(atom).difference(RepMask::LABELS);
                // Both bond builders emit the entire segment if either end
                // is shown. Only direct neighbors in this copy can contribute.
                let endpoint = reps.is_visible(BOND_REPS)
                    || (!bonds.is_empty()
                        && molecule.bonded_atoms_iter(index).any(|other| {
                            molecule
                                .get_atom(other)
                                .is_some_and(|a| a.repr.visible_reps.is_visible(bonds))
                                && (subset.is_empty() || subset.binary_search(&other.0).is_ok())
                                && coords.atom_to_coord(other).is_some()
                        }));
                if reps.is_empty() && !endpoint {
                    return None;
                }
                let pad = atom_padding(atom, reps, &settings);
                Some(if endpoint { pad.max(bond_padding) } else { pad })
            };
            if let Some(table) = &mol.state().instances {
                mol.visit_copy_bounds(table, padding, |corners, pad| {
                    let points = corners.into_iter().map(|p| (p, pad));
                    radius = radius.max(visible_radius(origin, &planes, points));
                });
            } else {
                let points = coords.iter_with_atoms().filter_map(|(index, point)| {
                    let pad = padding(index, &[])?;
                    Some((mol.world_point(point), pad))
                });
                radius = radius.max(visible_radius(origin, &planes, points));
            }
        }
        radius
    }
}

// Reject a whole object or copy only when a single plane separates it.
// The remaining points can rotate onto the view axis without another fit.
fn visible_radius(
    origin: Vec3,
    planes: &[(Vec3, f32, f32); 5],
    points: impl Iterator<Item = (Vec3, f32)>,
) -> f32 {
    let mut outside = [true; 5];
    let mut radius = 0.0_f32;
    for (point, pad) in points {
        let reach = (point - origin).magnitude() + pad;
        if !reach.is_finite() {
            continue;
        }
        radius = radius.max(reach);
        if outside.contains(&true) {
            for (excluded, &(normal, offset, length)) in outside.iter_mut().zip(planes) {
                *excluded &= normal.dot(point) + offset < -length * pad;
            }
        }
    }
    if outside.contains(&true) {
        0.
    } else {
        radius
    }
}

// Use atom envelopes for generated shapes, without building any geometry.
fn atom_padding(atom: &Atom, reps: RepMask, settings: &ResolvedSettings) -> f32 {
    let vdw = atom.effective_vdw();
    let mut pad = vdw;
    if reps.is_visible(RepMask::SPHERES) {
        pad = pad.max(vdw * atom.repr.sphere_scale.unwrap_or(1.) * settings.sphere.scale);
    }
    if reps.is_visible(RepMask::DOTS) {
        pad = pad.max(vdw * atom.repr.sphere_scale.unwrap_or(1.));
    }
    if reps.is_visible(RepMask::CARTOON) {
        let c = &settings.cartoon;
        pad = pad
            .max(c.loop_radius)
            .max(c.oval_length)
            .max(c.oval_width)
            .max((c.rect_length * c.arrow_tip_scale.max(1.)).hypot(c.rect_width));
    }
    if reps.is_visible(RepMask::RIBBON) {
        pad = pad.max(settings.ribbon.radius);
    }
    if reps.is_visible(RepMask::SURFACE) && settings.surface.solvent {
        pad = pad.max(vdw + settings.surface.solvent_radius);
    }
    if reps.is_visible(RepMask::MESH) && settings.mesh.solvent {
        pad = pad.max(vdw + settings.mesh.solvent_radius);
    }
    pad
}
