//! Match molecular fragments and build a new multi-state molecule.

mod graph;
mod guides;
mod mapping;
mod peptide;

use crate::{AtomIndex, BondOrder, CoordSet, Element, ObjectMolecule};
use lin_alg::f32::Vec3;
use patinae_algos::morph::Trajectory;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Anchors {
    #[default]
    All,
    Backbone,
    Ca,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Interpolation {
    #[default]
    Auto,
    Internal,
    Cartesian,
}

impl std::str::FromStr for Anchors {
    type Err = &'static str;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "all" => Ok(Self::All),
            "backbone" => Ok(Self::Backbone),
            "ca" => Ok(Self::Ca),
            _ => Err("expected all, backbone, or CA"),
        }
    }
}

impl std::str::FromStr for Interpolation {
    type Err = &'static str;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "cartesian" => Ok(Self::Cartesian),
            "internal" => Ok(Self::Internal),
            _ => Err("expected auto, internal, or cartesian"),
        }
    }
}

/// How to select corresponding atoms in the two fragments.
#[derive(Debug, Default)]
pub enum Pairing {
    #[default]
    Automatic,
    ResidueOrder,
    /// Zero-based atom positions in the source and target selections.
    Explicit(Vec<(usize, usize)>),
}

impl std::str::FromStr for Pairing {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.eq_ignore_ascii_case("residue_order") {
            return Ok(Self::ResidueOrder);
        }
        let index = |s: &str| {
            s.trim()
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .ok_or_else(|| format!("Expected a positive atom pair index, got '{s}'"))
        };
        let pairs = value
            .split('+')
            .map(|pair| {
                let (a, b) = pair
                    .split_once(':')
                    .ok_or("Expected atom pairs in the form 1:4+2:3")?;
                Ok((index(a)?, index(b)?))
            })
            .collect::<Result<_, String>>()?;
        Ok(Self::Explicit(pairs))
    }
}

/// A selected fragment with coordinates in the common output reference frame.
#[derive(Debug)]
pub struct Endpoint<'a> {
    original: &'a ObjectMolecule,
    indices: Vec<AtomIndex>,
    topology: ObjectMolecule,
    coords: Vec<Vec3>,
}

impl<'a> Endpoint<'a> {
    /// Copy the selected topology and retain its original atom indices.
    ///
    /// # Errors
    /// Requires sorted, distinct atom indices and one finite coordinate per atom.
    pub fn new(
        original: &'a ObjectMolecule,
        indices: Vec<AtomIndex>,
        coords: Vec<Vec3>,
    ) -> Result<Self, String> {
        if indices.is_empty() || indices.len() != coords.len() {
            return Err("Expected one coordinate per selected atom".into());
        }
        if coords
            .iter()
            .any(|p| !p.x.is_finite() || !p.y.is_finite() || !p.z.is_finite())
        {
            return Err("Invalid morph coordinate".into());
        }
        let mut topology = original
            .copy_topology(&indices, &original.name)
            .map_err(|e| e.to_string())?;
        for atom in topology.atoms_mut() {
            atom.discrete_state = 0;
        }
        topology.classify_atoms();
        Ok(Self {
            original,
            indices,
            topology,
            coords,
        })
    }
}

#[derive(Debug, Default)]
pub struct Options {
    pub steps: usize,
    pub anchors: Anchors,
    pub interpolation: Interpolation,
    pub pairs: Pairing,
    /// Atom indices in the original source molecule.
    pub mobile: Option<Vec<AtomIndex>>,
    pub moving_flanks: bool,
}

#[derive(Debug)]
pub struct MorphResult {
    pub molecule: ObjectMolecule,
    pub matched: usize,
    pub method: &'static str,
    pub gaps: Vec<String>,
}

/// Build all coordinate sets on a detached copy of the source fragment.
///
/// # Errors
/// Rejects incompatible endpoints, unsolved constraints and oversized trajectories.
pub fn morph(
    source: Endpoint<'_>,
    target: Endpoint<'_>,
    options: Options,
) -> Result<MorphResult, String> {
    // Include per-state storage, even for a single selected atom.
    let bytes_per_frame = size_of_val(source.coords.as_slice()) + size_of::<CoordSet>();
    if options
        .steps
        .checked_add(2)
        .and_then(|n| n.checked_mul(bytes_per_frame))
        .is_none_or(|n| n > 512 * 1024 * 1024)
    {
        return Err("trajectory exceeds the 512 MiB coordinate budget".into());
    }
    if options.mobile.is_some() && options.anchors == Anchors::Ca {
        return Err("peptide closure requires N, CA and C; use backbone or all anchors".into());
    }
    if options.moving_flanks && options.mobile.is_none() {
        return Err("moving flanks require a loop selection".into());
    }
    let use_internal = options.interpolation != Interpolation::Cartesian
        && options.anchors != Anchors::Ca
        && options.steps > 0;
    if use_internal || options.mobile.is_some() {
        for endpoint in [&source, &target] {
            if let Some(bond) = endpoint.topology.bonds().find(|b| b.has_symop()) {
                return Err(format!(
                    "Bond {}-{} in '{}' connects a symmetry mate. Internal interpolation and loop closure require bonds within one copy",
                    endpoint.indices[bond.atom1.as_usize()].as_usize() + 1,
                    endpoint.indices[bond.atom2.as_usize()].as_usize() + 1,
                    endpoint.original.name,
                ));
            }
        }
    }
    let identity = std::ptr::eq(source.original, target.original).then(|| {
        source
            .indices
            .iter()
            .map(|i| target.indices.binary_search(i).ok())
            .collect::<Vec<_>>()
    });
    let map = mapping::map_atoms_with_coords(
        &source.topology,
        &target.topology,
        identity.as_deref(),
        options.anchors,
        options.pairs,
        &source.coords,
        &target.coords,
    )?;
    let peptide = options
        .mobile
        .map(|atoms| {
            let local = atoms
                .iter()
                .map(|i| {
                    source
                        .indices
                        .binary_search(i)
                        .map_err(|_| "loop includes atoms outside source")
                })
                .collect::<Result<Vec<_>, _>>()?;
            peptide::bind(&source, &target, &map, &local, options.moving_flanks)
        })
        .transpose()?;
    let internal_bonds = use_internal.then(|| {
        source
            .topology
            .bonds()
            .map(|bond| {
                let (a, b) = (bond.atom1.as_usize(), bond.atom2.as_usize());
                let rotatable = bond.order == BondOrder::Single
                    && !amide_bond(source.original, source.indices[a], source.indices[b]);
                (a, b, rotatable)
            })
            .collect()
    });
    let path = Trajectory {
        source: &source.coords,
        target: &target.coords,
        pairs: &map.pairs,
        segments: &map.segments,
        internal_bonds,
        peptide,
    };
    let mut molecule = source.topology;
    path.generate(options.steps, |coords| {
        molecule.add_coord_set(CoordSet::from_vec3(coords));
    })?;
    let method = if use_internal {
        "internal"
    } else if options.anchors == Anchors::Ca {
        "CA guides"
    } else {
        "cartesian"
    };
    Ok(MorphResult {
        molecule,
        matched: map.pairs.len(),
        method,
        gaps: map.gaps,
    })
}

// Inspect the original neighbors even when the carbonyl oxygen was omitted.
fn amide_bond(mol: &ObjectMolecule, a: AtomIndex, b: AtomIndex) -> bool {
    let atoms = mol.atoms_slice();
    let (c, n) = match (atoms[a.as_usize()].element, atoms[b.as_usize()].element) {
        (Element::Carbon, Element::Nitrogen) => (a, b),
        (Element::Nitrogen, Element::Carbon) => (b, a),
        _ => return false,
    };
    let (carbon, nitrogen) = (&atoms[c.as_usize()], &atoms[n.as_usize()]);
    if carbon.name.as_ref() == "C"
        && nitrogen.name.as_ref() == "N"
        && carbon.residue.key != nitrogen.residue.key
        && mapping::protein(carbon)
        && mapping::protein(nitrogen)
    {
        return true;
    }
    mol.atom_bond_indices(c)
        .iter()
        .filter_map(|&index| mol.get_bond(index))
        .filter(|neighbor| neighbor.order == BondOrder::Double)
        .filter_map(|neighbor| neighbor.other(c))
        .any(|i| {
            matches!(
                atoms[i.as_usize()].element,
                Element::Oxygen | Element::Sulfur
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AtomBuilder;
    use lin_alg::f32::Quaternion;
    fn molecule(
        name: &str,
        residue: &str,
        names: &[(&str, &str)],
        states: &[&[Vec3]],
    ) -> ObjectMolecule {
        let mut mol = ObjectMolecule::new(name);
        for &(atom, element) in names {
            mol.add_atom(
                AtomBuilder::new()
                    .name(atom)
                    .element_symbol(element)
                    .resn(residue)
                    .resv(1)
                    .chain("A")
                    .build(),
            );
        }
        for coords in states {
            mol.add_coord_set(CoordSet::from_vec3(coords));
        }
        mol
    }

    fn bond(mol: &mut ObjectMolecule, a: u32, b: u32, order: BondOrder) {
        mol.add_bond(AtomIndex(a), AtomIndex(b), order).unwrap();
    }

    fn coord(mol: &ObjectMolecule, frame: usize, atom: usize) -> Vec3 {
        mol.get_coord_set(frame)
            .unwrap()
            .get_atom_coord(atom.into())
            .unwrap()
    }

    fn endpoint(mol: &ObjectMolecule, state: usize) -> Endpoint<'_> {
        let atoms: Vec<_> = mol.atoms_indexed().map(|(i, _)| i).collect();
        let coords = atoms
            .iter()
            .map(|&i| mol.get_coord(i, state).unwrap())
            .collect();
        Endpoint::new(mol, atoms, coords).unwrap()
    }
    #[test]
    fn amide_fragment_keeps_its_rigid_bond_when_oxygen_is_omitted() {
        let start = [
            Vec3::new(-0.5, -1., 0.), // Carbonyl oxygen, outside the selection
            Vec3::new(-1., 1., 0.),
            Vec3::new(0., 0., 0.),
            Vec3::new(1.3, 0., 0.),
            Vec3::new(2.3, 1., 0.),
        ];
        let mut end = start;
        end[4] = Vec3::new(2.3, 0., 1.);
        let mut mol = molecule(
            "amide",
            "LIG",
            &[("O", "O"), ("A", "C"), ("C", "C"), ("N", "N"), ("B", "C")],
            &[&start, &end],
        );
        bond(&mut mol, 0, 2, BondOrder::Double);
        for i in 1..4 {
            bond(&mut mol, i, i + 1, BondOrder::Single);
        }
        let fragment = |coords: &[Vec3]| {
            Endpoint::new(&mol, (1..5).map(AtomIndex).collect(), coords[1..].to_vec()).unwrap()
        };
        let result = morph(
            fragment(&start),
            fragment(&end),
            Options {
                steps: 1,
                ..Options::default()
            },
        )
        .unwrap();
        let rigid = patinae_algos::morph::internal::InternalPath::new(
            &start[1..],
            &end[1..],
            &[(0, 1, true), (1, 2, false), (2, 3, true)],
        )
        .unwrap()
        .frame(0.5)
        .unwrap();
        for (i, expected) in rigid.into_iter().enumerate() {
            assert!((coord(&result.molecule, 1, i) - expected).magnitude() < 1e-5);
        }
    }

    #[test]
    fn internal_interpolation_requires_local_bonds_at_both_endpoints() {
        let points = [Vec3::new_zero(), Vec3::new(1., 0., 0.)];
        let mut local = molecule("local", "LIG", &[("A", "C"), ("B", "C")], &[&points]);
        let index = local
            .add_bond(AtomIndex(0), AtomIndex(1), BondOrder::Single)
            .unwrap();
        local.get_bond_mut(index).unwrap().symop = crate::SymOp::from_pdb_string("1_555").unwrap();
        let mut periodic = local.clone();
        periodic.get_bond_mut(index).unwrap().symop =
            crate::SymOp::from_pdb_string("1_655").unwrap();
        let build = |from, to, interpolation, steps| {
            morph(
                endpoint(from, 0),
                endpoint(to, 0),
                Options {
                    steps,
                    interpolation,
                    ..Options::default()
                },
            )
        };
        for (from, to) in [(&local, &periodic), (&periodic, &local)] {
            for mode in [Interpolation::Auto, Interpolation::Internal] {
                assert!(build(from, to, mode, 1).unwrap_err().contains("symmetry"));
            }
            assert_eq!(
                build(from, to, Interpolation::Cartesian, 1)
                    .unwrap()
                    .molecule
                    .state_count(),
                3
            );
            assert_eq!(
                build(from, to, Interpolation::Auto, 0)
                    .unwrap()
                    .molecule
                    .state_count(),
                2
            );
        }
        build(&local, &local, Interpolation::Internal, 1).unwrap();
    }

    #[test]
    fn default_phe_rotamer_preserves_ring_and_all_bonds() {
        // The CG-CB axis is Y. All six ring atoms initially lie in XY.
        let start = [
            Vec3::new(0., 1., 0.),
            Vec3::new(0., 0., 0.),
            Vec3::new(0., 0., 1.),
            Vec3::new(1., 0., 0.),
            Vec3::new(1., 1., 0.),
            Vec3::new(2., 1.5, 0.),
            Vec3::new(2., 2.5, 0.),
            Vec3::new(1., 3., 0.),
            Vec3::new(0., 2.5, 0.),
            Vec3::new(0., 1.5, 0.),
        ];
        let pose = |atom: usize, t: f32| {
            let p = start[atom];
            if atom < 4 {
                return p;
            }
            let (sin, cos) = (t * std::f32::consts::FRAC_PI_2).sin_cos();
            Vec3::new(1. + (p.x - 1.) * cos, p.y, -(p.x - 1.) * sin)
        };
        let end: Vec<_> = (0..start.len()).map(|i| pose(i, 1.)).collect();
        let names = [
            ("N", "N"),
            ("CA", "C"),
            ("C", "C"),
            ("CB", "C"),
            ("CG", "C"),
            ("CD1", "C"),
            ("CE1", "C"),
            ("CZ", "C"),
            ("CE2", "C"),
            ("CD2", "C"),
        ];
        let mut phe = molecule("phe", "PHE", &names, &[&start, &end]);
        for (a, b) in [(0, 1), (1, 2), (1, 3), (3, 4)] {
            bond(&mut phe, a, b, BondOrder::Single);
        }
        for i in 0..6 {
            bond(&mut phe, 4 + i, 4 + (i + 1) % 6, BondOrder::Aromatic);
        }
        let result = morph(
            endpoint(&phe, 0),
            endpoint(&phe, 1),
            Options {
                steps: 30,
                ..Options::default()
            },
        )
        .unwrap();
        let mol = result.molecule;
        assert_eq!(mol.state_count(), 32);

        assert_eq!(mol.atom_count(), names.len());
        assert_eq!(mol.bond_count(), 10);
        for i in 0..6 {
            let ring_bond = mol
                .find_bond(AtomIndex(4 + i), AtomIndex(4 + (i + 1) % 6))
                .unwrap();
            assert_eq!(mol.get_bond(ring_bond).unwrap().order, BondOrder::Aromatic);
        }
        for frame in 0..32 {
            for (i, (name, _)) in names.iter().enumerate() {
                assert_eq!(&*mol.atoms_slice()[i].name, *name);
                assert!((coord(&mol, frame, i) - pose(i, frame as f32 / 31.)).magnitude() < 1e-4);
            }
        }
    }
    // N, CA, C of the first nine residues of the 1FSD test structure. Coordinates
    // are included here so this command test also runs from a packaged checkout.
    const BACKBONE: [[f32; 3]; 27] = [
        [-12.847, 1.105, -0.052],
        [-13.417, 2.471, -0.238],
        [-12.292, 3.498, -0.389],
        [-11.357, 3.509, 0.529],
        [-10.228, 4.486, 0.440],
        [-9.370, 4.187, -0.796],
        [-8.500, 3.206, -0.717],
        [-7.642, 2.866, -1.891],
        [-7.939, 1.446, -2.365],
        [-8.405, 1.319, -3.578],
        [-8.732, -0.031, -4.131],
        [-7.461, -0.817, -4.482],
        [-6.306, -0.213, -4.349],
        [-5.033, -0.921, -4.683],
        [-4.836, -2.148, -3.786],
        [-5.483, -3.239, -4.102],
        [-5.324, -4.469, -3.274],
        [-3.994, -5.145, -3.617],
        [-2.898, -4.476, -3.355],
        [-1.549, -5.058, -3.669],
        [-1.420, -6.475, -3.066],
        [-0.865, -6.620, -1.892],
        [-0.749, -7.976, -1.288],
        [-2.148, -8.526, -0.994],
        [-3.098, -7.651, -0.764],
        [-4.489, -8.101, -0.474],
        [-5.093, -7.218, 0.620],
    ];

    fn specimen() -> (ObjectMolecule, Vec<Vec3>, Vec<Vec3>, Vec<Vec3>) {
        let source: Vec<_> = BACKBONE.map(Vec3::from).into();
        let mut closed = source.clone();
        // Rotate the interior between CA of residues 3 and 7. Residues 2 and 8
        // flank the closure; residues 1 and 9 exercise the two outer C-N seams.
        let first = 7;
        let last = 19;
        let crank =
            Quaternion::from_axis_angle((source[last] - source[first]).to_normalized(), 0.55);
        for p in &mut closed[first + 1..last] {
            *p = source[first] + crank.rotate_vec(*p - source[first]);
        }
        let turn = Quaternion::from_axis_angle(Vec3::new(0., 0., 1.), 0.9);
        let moved: Vec<_> = closed
            .iter()
            .map(|p| turn.rotate_vec(*p) + Vec3::new(1., 3., 0.))
            .collect();

        let mut mol = ObjectMolecule::new("chainA");
        for i in 0..source.len() {
            let (name, element) = [("N", "N"), ("CA", "C"), ("C", "C")][i % 3];
            mol.add_atom(
                AtomBuilder::new()
                    .name(name)
                    .element_symbol(element)
                    .chain("A")
                    .resn("ALA")
                    .resv((1 + i / 3) as i32)
                    .build(),
            );
            if i > 0 {
                bond(&mut mol, (i - 1) as u32, i as u32, BondOrder::Single);
            }
        }
        for coords in [&source, &closed, &moved] {
            mol.add_coord_set(CoordSet::from_vec3(coords));
        }
        (mol, source, closed, moved)
    }

    #[test]
    fn fixed_and_moving_peptide_junctions_survive_morph() {
        let (mol, source, closed, moved) = specimen();
        let build = |state, moving_flanks| {
            morph(
                endpoint(&mol, 0),
                endpoint(&mol, state),
                Options {
                    steps: 14,
                    mobile: Some((6..21).map(AtomIndex).collect()),
                    moving_flanks,
                    ..Options::default()
                },
            )
        };

        for (state, policy, target) in [(1, "fixed", &closed), (2, "moving", &moved)] {
            let result = &build(state, policy == "moving").unwrap().molecule;
            assert_eq!(result.state_count(), 16);

            for t in 0..result.state_count() {
                for i in 0..source.len() {
                    let p = coord(result, t, i);
                    if t == 0 || (policy == "fixed" && !(6..21).contains(&i)) {
                        assert!(
                            (p - source[i]).magnitude() < 0.0001,
                            "{policy}: source, state {t}, atom {i}"
                        );
                    }
                    if t == 15 {
                        assert!(
                            (p - target[i]).magnitude() < 0.0001,
                            "{policy}: target, atom {i}"
                        );
                    }
                    if i > 0 {
                        let length = (p - coord(result, t, i - 1)).magnitude();
                        let expected = (source[i] - source[i - 1]).magnitude();
                        assert!(
                            (length - expected).abs() < 0.001,
                            "{policy}: bond {}/{} in state {t}: {length}, expected {expected}",
                            i - 1,
                            i
                        );
                    }
                }
            }
            assert!((coord(result, 8, 12) - source[12]).magnitude() > 0.05);
        }

        let error = build(2, false).unwrap_err();
        assert!(error.to_ascii_lowercase().contains("fixed"), "{error}");
        assert_eq!(mol.state_count(), 3);
    }
}
