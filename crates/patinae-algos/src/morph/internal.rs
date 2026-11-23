//! Interpolation of connected rigid fragments through joint-local rotations.

use std::collections::HashSet;

use lin_alg::f32::{Quaternion, Vec3};

/// Joint-local rotations and local endpoint geometries for a molecular morph.
#[derive(Debug)]
pub struct InternalPath {
    source: Vec<Vec3>,
    target: Vec<Vec3>,
    fragments: Vec<Fragment>,
}

#[derive(Debug)]
struct Fragment {
    parent: Option<usize>,
    // In the parent's source coordinate system. Root origins are in world space.
    origin: Endpoints,
    relative_rotation: Quaternion,
    atoms: Vec<(usize, Endpoints)>,
}

#[derive(Clone, Copy, Debug)]
struct Endpoints(Vec3, Vec3);

impl Endpoints {
    fn at(self, t: f32) -> Vec3 {
        self.0 * (1.0 - t) + self.1 * t
    }
}

impl InternalPath {
    /// Prepare a path between two corresponding sets of atoms.
    ///
    /// Bond indices refer to the input slices. A true flag permits a torsion
    /// only if cutting that bond separates the connected component.
    ///
    /// # Errors
    /// Returns an error for invalid coordinates, invalid topology, or a changing ring shape.
    pub fn new(
        source: &[Vec3],
        target: &[Vec3],
        bonds: &[(usize, usize, bool)],
    ) -> Result<Self, String> {
        if source.is_empty() || source.len() != target.len() {
            return Err(
                "Internal interpolation requires matching, nonempty coordinate sets".into(),
            );
        }
        if source.iter().chain(target).any(|p| !finite(*p)) {
            return Err("Nonfinite morph coordinate".into());
        }
        let mut adj = vec![Vec::new(); source.len()];
        let mut seen = HashSet::new();
        for (edge, &(a, b, _)) in bonds.iter().enumerate() {
            if a >= source.len()
                || b >= source.len()
                || a == b
                || !seen.insert((a.min(b), a.max(b)))
            {
                return Err(format!("Invalid or duplicate morph bond {a}-{b}"));
            }
            adj[a].push((b, edge));
            adj[b].push((a, edge));
        }
        let bridges = find_bridges(&adj, bonds.len());
        let hinges: Vec<_> = bonds
            .iter()
            .enumerate()
            .map(|(i, &(a, b, allowed))| {
                bridges[i] && allowed && adj[a].len() > 1 && adj[b].len() > 1
            })
            .collect();

        // Check the cyclic cores independently of experimental changes at attachment atoms.
        let (_, cores) = components(&adj, |edge| !bridges[edge]);
        for core in cores.iter().filter(|g| g.len() >= 3) {
            let center = core[0];
            let rotation = fragment_rotation(source, target, core, center);
            // Larger nonrigid residuals indicate a ring flip or a different conformation.
            const MAX_RING_RESIDUAL_ANGSTROM: f32 = 0.3;
            if core.iter().any(|&i| {
                let moved = rotation.rotate_vec(source[i] - source[center]);
                (moved - (target[i] - target[center])).magnitude() > MAX_RING_RESIDUAL_ANGSTROM
            }) {
                return Err(format!(
                    "Ring conformation changes near atom {}. Use interpolation=cartesian",
                    center + 1
                ));
            }
        }

        let (membership, groups) = components(&adj, |edge| !hinges[edge]);
        let mut joints = vec![Vec::new(); groups.len()];
        for (&(a, b, _), &hinge) in bonds.iter().zip(&hinges) {
            if !hinge {
                continue;
            }
            joints[membership[a]].push((membership[b], b));
            joints[membership[b]].push((membership[a], a));
        }

        // Start each component at an atom that moves least. A fixed scaffold
        // thereby stays stationary while a branch sweeps around its joint.
        let mut order: Vec<_> = (0..source.len()).collect();
        order.sort_by(|&a, &b| {
            (source[a] - target[a])
                .magnitude_squared()
                .total_cmp(&(source[b] - target[b]).magnitude_squared())
        });
        let mut visited = vec![false; groups.len()];
        let mut fragments = Vec::new();
        for root in order {
            let group = membership[root];
            if visited[group] {
                continue;
            }
            let mut stack = vec![(group, root, None::<(usize, usize, Quaternion)>)];
            while let Some((g, pivot, parent)) = stack.pop() {
                if visited[g] {
                    continue;
                }
                visited[g] = true;
                let mut markers = groups[g].clone();
                // Both endpoints of every joint move rigidly with either side.
                // Including the neighboring endpoints fixes the orientation of
                // small fragments such as a single branched tetrahedral atom.
                markers.extend(joints[g].iter().map(|&(_, atom)| atom));
                let rotation = fragment_rotation(source, target, &markers, pivot);
                let local = |atom: usize| {
                    Endpoints(
                        source[atom] - source[pivot],
                        rotation.inverse().rotate_vec(target[atom] - target[pivot]),
                    )
                };
                let (origin, relative_rotation, parent_index) = match parent {
                    Some((index, parent_pivot, inverse)) => (
                        Endpoints(
                            source[pivot] - source[parent_pivot],
                            inverse.rotate_vec(target[pivot] - target[parent_pivot]),
                        ),
                        (inverse * rotation).to_normalized(),
                        Some(index),
                    ),
                    None => (Endpoints(source[pivot], target[pivot]), rotation, None),
                };
                let index = fragments.len();
                fragments.push(Fragment {
                    parent: parent_index,
                    origin,
                    relative_rotation,
                    atoms: groups[g].iter().map(|&atom| (atom, local(atom))).collect(),
                });
                for &(child, child_pivot) in &joints[g] {
                    if !visited[child] {
                        stack.push((child, child_pivot, Some((index, pivot, rotation.inverse()))));
                    }
                }
            }
        }
        Ok(Self {
            source: source.to_vec(),
            target: target.to_vec(),
            fragments,
        })
    }

    /// Reconstruct a frame at a fraction of the morph.
    ///
    /// # Errors
    /// Returns an error for fractions outside the closed unit interval or coordinate overflow.
    pub fn frame(&self, t: f32) -> Result<Vec<Vec3>, String> {
        if !(0.0..=1.0).contains(&t) {
            return Err("Morph frame fraction must be between 0 and 1".into());
        }
        if t == 0.0 {
            return Ok(self.source.clone());
        }
        if t == 1.0 {
            return Ok(self.target.clone());
        }
        let mut poses: Vec<(Vec3, Quaternion)> = Vec::with_capacity(self.fragments.len());
        let mut result = vec![Vec3::new_zero(); self.source.len()];
        for fragment in &self.fragments {
            let rotation = Quaternion::new_identity().slerp(fragment.relative_rotation, t);
            let origin = fragment.origin.at(t);
            let (origin, rotation) = if let Some(parent) = fragment.parent {
                let (p, q) = poses[parent];
                (p + q.rotate_vec(origin), (q * rotation).to_normalized())
            } else {
                (origin, rotation)
            };
            poses.push((origin, rotation));
            for &(atom, local) in &fragment.atoms {
                result[atom] = origin + rotation.rotate_vec(local.at(t));
            }
        }
        if result.iter().any(|p| !finite(*p)) {
            return Err("Morph geometry exceeded the coordinate range".into());
        }
        Ok(result)
    }
}

fn finite(p: Vec3) -> bool {
    p.x.is_finite() && p.y.is_finite() && p.z.is_finite()
}

type Adjacency = [Vec<(usize, usize)>];

/// Iterative low-link traversal avoids recursion on polymer-length chains.
fn find_bridges(adj: &Adjacency, n_edges: usize) -> Vec<bool> {
    let mut bridge = vec![false; n_edges];
    let mut visit = vec![0; adj.len()];
    let mut low = vec![0; adj.len()];
    let mut time = 0;
    for root in 0..adj.len() {
        if visit[root] != 0 {
            continue;
        }
        time += 1;
        visit[root] = time;
        low[root] = time;
        let mut stack = vec![(root, usize::MAX, 0)];
        while let Some(&mut (v, incoming, ref mut next)) = stack.last_mut() {
            if let Some(&(w, e)) = adj[v].get(*next) {
                *next += 1;
                if e == incoming {
                    continue;
                }
                if visit[w] == 0 {
                    time += 1;
                    visit[w] = time;
                    low[w] = time;
                    stack.push((w, e, 0));
                } else {
                    low[v] = low[v].min(visit[w]);
                }
            } else {
                stack.pop();
                if let Some(&(parent, _, _)) = stack.last() {
                    bridge[incoming] = low[v] > visit[parent];
                    low[parent] = low[parent].min(low[v]);
                }
            }
        }
    }
    bridge
}

fn components(adj: &Adjacency, traverse: impl Fn(usize) -> bool) -> (Vec<usize>, Vec<Vec<usize>>) {
    let mut membership = vec![usize::MAX; adj.len()];
    let mut groups = Vec::new();
    for root in 0..adj.len() {
        if membership[root] != usize::MAX {
            continue;
        }
        let id = groups.len();
        let mut group = Vec::new();
        membership[root] = id;
        let mut stack = vec![root];
        while let Some(v) = stack.pop() {
            group.push(v);
            for &(w, e) in &adj[v] {
                if membership[w] == usize::MAX && traverse(e) {
                    membership[w] = id;
                    stack.push(w);
                }
            }
        }
        groups.push(group);
    }
    (membership, groups)
}

/// Match two well-separated direction vectors, with a one-axis fallback for rods.
fn fragment_rotation(
    source: &[Vec3],
    target: &[Vec3],
    markers: &[usize],
    origin: usize,
) -> Quaternion {
    let vectors = |i| (source[i] - source[origin], target[i] - target[origin]);
    let length = |v: Vec3| v.magnitude_squared();
    let Some(&first) = markers.iter().max_by(|&&a, &&b| {
        let (s, t) = vectors(a);
        let (u, v) = vectors(b);
        length(s)
            .min(length(t))
            .total_cmp(&length(u).min(length(v)))
    }) else {
        return Quaternion::new_identity();
    };
    let (a, b) = vectors(first);
    const MIN_LENGTH_SQ: f32 = 1e-12;
    if length(a).min(length(b)) < MIN_LENGTH_SQ {
        return Quaternion::new_identity();
    }
    let (a, b) = (a.to_normalized(), b.to_normalized());
    let cross = a.cross(b);
    let align = if cross.magnitude_squared() > MIN_LENGTH_SQ {
        Quaternion::from_axis_angle(cross.to_normalized(), cross.magnitude().atan2(a.dot(b)))
    } else if a.dot(b) < 0.0 {
        let reference = if a.x.abs() < 0.8 {
            Vec3::new(1., 0., 0.)
        } else {
            Vec3::new(0., 1., 0.)
        };
        Quaternion::from_axis_angle(a.cross(reference).to_normalized(), std::f32::consts::PI)
    } else {
        Quaternion::new_identity()
    };
    let perpendiculars = |i| {
        let (s, t) = vectors(i);
        (align.rotate_vec(s - a * a.dot(s)), t - b * b.dot(t))
    };
    let mut best = 0.0_f32;
    let mut twist = 0.0;
    for &i in markers {
        let (s, t) = perpendiculars(i);
        let score = length(s).min(length(t));
        if score > best.max(MIN_LENGTH_SQ) {
            best = score;
            twist = b.dot(s.cross(t)).atan2(s.dot(t));
        }
    }
    (Quaternion::from_axis_angle(b, twist) * align).to_normalized()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::{FRAC_PI_2, PI, TAU};

    fn phe() -> (Vec<Vec3>, Vec<(usize, usize, bool)>) {
        let mut atoms = vec![
            Vec3::new(0., 1., 0.),
            Vec3::new_zero(),
            Vec3::new(0., 0., 1.),
            Vec3::new(1., 0., 0.),
        ];
        for i in 0..6 {
            let phi = -FRAC_PI_2 + i as f32 * TAU / 6.;
            atoms.push(Vec3::new(1. + phi.cos(), 2. + phi.sin(), 0.));
        }
        let mut bonds = vec![(0, 1, false), (2, 1, false), (1, 3, true), (3, 4, true)];
        // Mark every cycle edge as a candidate. Cyclic connectivity must veto these hinges.
        for i in 0..6 {
            bonds.push((4 + i, 4 + (i + 1) % 6, true));
        }
        (atoms, bonds)
    }

    fn rotated_phe(source: &[Vec3], chi1: f32, chi2: f32) -> Vec<Vec3> {
        let q1 = Quaternion::from_axis_angle(Vec3::new(1., 0., 0.), chi1);
        let q2 = Quaternion::from_axis_angle((source[4] - source[3]).to_normalized(), chi2);
        let mut out = source.to_vec();
        for i in 4..source.len() {
            out[i] = q1.rotate_vec(source[3] + q2.rotate_vec(source[i] - source[3]));
        }
        out
    }

    #[test]
    fn aromatic_ring_rotates_about_nested_bonds() {
        let (src, bonds) = phe();
        for (chi1, chi2) in [(0., FRAC_PI_2), (PI / 3., -FRAC_PI_2)] {
            let target = rotated_phe(&src, chi1, chi2);
            let path = InternalPath::new(&src, &target, &bonds).unwrap();
            for i in 0..=20 {
                let t = i as f32 / 20.;
                let frame = path.frame(t).unwrap();
                for (p, q) in frame.iter().zip(rotated_phe(&src, t * chi1, t * chi2)) {
                    assert!((*p - q).magnitude() < 1e-4, "{t}: {p:?} vs {q:?}");
                }
            }
        }
    }

    #[test]
    fn experimental_bond_lengths_interpolate_in_the_rotating_frame() {
        let src = [Vec3::new_zero(), Vec3::new(1.50, 0., 0.)];
        let target = [Vec3::new_zero(), Vec3::new(-1.52, 0., 0.)];
        let path = InternalPath::new(&src, &target, &[(0, 1, false)]).unwrap();
        let middle = path.frame(0.5).unwrap();
        assert!(((middle[1] - middle[0]).magnitude() - 1.51).abs() < 1e-5);
        assert_eq!(path.frame(1.0).unwrap(), target);
    }

    #[test]
    fn changing_ring_pucker_is_reported() {
        let (mut src, bonds) = phe();
        for (i, p) in src[4..].iter_mut().enumerate() {
            p.z = if i % 2 == 0 { 0.45 } else { -0.45 };
        }
        let target: Vec<_> = src.iter().map(|p| Vec3::new(p.x, p.y, -p.z)).collect();
        assert!(InternalPath::new(&src, &target, &bonds)
            .unwrap_err()
            .contains("Ring conformation"));
    }
}
