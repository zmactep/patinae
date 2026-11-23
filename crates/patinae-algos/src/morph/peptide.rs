//! Peptide backbone interpolation with two constrained flank frames.
//!
//! Internal coordinates preserve measured bond geometry. At each continuation
//! step CCD corrects the backbone torsions to close the C-terminal frame.

use std::f64::consts::{FRAC_PI_2, PI, TAU};

use lin_alg::f32::Vec3;
use lin_alg::f64::{Quaternion, Vec3 as Point};

type Triple = [Point; 3];

// Distances in angstroms. Solve more tightly than the public 0.01 Å
// acceptance tolerance so attaching the right flank introduces negligible error.
const CLOSURE_TOLERANCE: f64 = 0.00002;
const FIXED_TOLERANCE: f64 = 0.0001;
// A large jump in a single internal step can switch the closure solution.
const MAX_TORSION_STEP: f64 = PI / 12.0;
const MAX_BISECTIONS: usize = 10;

fn wrapped(angle: f64) -> f64 {
    (angle + PI).rem_euclid(TAU) - PI
}

fn mix(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

fn unit(v: Point) -> Result<Point, String> {
    let n = v.magnitude();
    if n.is_finite() && n > 1e-8 {
        Ok(v * n.recip())
    } else {
        Err("Degenerate or non-finite peptide backbone coordinates".into())
    }
}

// The new bond direction is expressed in the frame of three preceding atoms.
fn axes(a: Point, b: Point, c: Point) -> Result<Triple, String> {
    let x = unit(c - b)?;
    let z = unit(x.cross(a - b))?;
    Ok([x, z.cross(x), z])
}

#[derive(Clone, Copy, Debug)]
struct BondStep {
    length: f64,
    angle: f64,
    torsion: f64,
}

impl BondStep {
    fn measure(a: Point, b: Point, c: Point, d: Point) -> Result<Self, String> {
        let [x, y, z] = axes(a, b, c)?;
        let dir = unit(d - c)?;
        let sine = x.cross(dir).magnitude();
        if sine < 1e-8 {
            return Err("Collinear peptide atoms leave a backbone torsion undefined".into());
        }
        Ok(Self {
            length: (d - c).magnitude(),
            angle: sine.atan2(-x.dot(dir)),
            torsion: dir.dot(z).atan2(dir.dot(y)),
        })
    }

    fn place(self, a: Point, b: Point, c: Point) -> Result<Point, String> {
        let [x, y, z] = axes(a, b, c)?;
        let (sin, cos) = self.angle.sin_cos();
        let (twist_sin, twist_cos) = self.torsion.sin_cos();
        Ok(c + (x * -cos + (y * twist_cos + z * twist_sin) * sin) * self.length)
    }
}

fn build(root: Triple, steps: &[BondStep]) -> Result<Vec<Point>, String> {
    let mut chain = Vec::with_capacity(steps.len() + 3);
    chain.extend(root);
    for &step in steps {
        let n = chain.len();
        chain.push(step.place(chain[n - 3], chain[n - 2], chain[n - 1])?);
    }
    Ok(chain)
}

fn end_frame(chain: &[Point]) -> Triple {
    let n = chain.len();
    [chain[n - 3], chain[n - 2], chain[n - 1]]
}

fn error(actual: Triple, target: Triple) -> f64 {
    actual
        .into_iter()
        .zip(target)
        .map(|(a, b)| (a - b).magnitude())
        .fold(0.0, f64::max)
}

#[derive(Debug)]
struct Flank {
    start: Triple,
    end: Triple,
    rotation: Quaternion,
    normal: Point,
    angles: [f64; 2],
}

impl Flank {
    fn new(start: Triple, end: Triple) -> Result<Self, String> {
        // One axis follows CA -> N. The second constrains the peptide plane.
        let frame = |[n, ca, c]: Triple| -> Result<_, String> {
            let axis = unit(n - ca)?;
            let other = unit(c - ca)?;
            let normal = unit(axis.cross(other))?;
            Ok((
                axis,
                normal,
                axis.cross(other).magnitude().atan2(axis.dot(other)),
            ))
        };
        let (x, z, a) = frame(start)?;
        let (u, w, b) = frame(end)?;
        let first = if x.dot(u) <= -1.0 + 1e-12 {
            Quaternion::from_axis_angle(z, PI)
        } else {
            Quaternion::from_unit_vecs(x, u)
        };
        let rotated = first.rotate_vec(z);
        let second = Quaternion::from_axis_angle(u, u.dot(rotated.cross(w)).atan2(rotated.dot(w)));
        Ok(Self {
            start,
            end,
            rotation: (second * first).to_normalized(),
            normal: z,
            angles: [a, b],
        })
    }

    fn at(&self, t: f64) -> Triple {
        let rot = Quaternion::new_identity()
            .slerp(self.rotation, t)
            .to_normalized();
        let ca = self.start[1] + (self.end[1] - self.start[1]) * t;
        let axis = (self.start[0] - self.start[1]).to_normalized();
        let perpendicular = self.normal.cross(axis);
        let length = |i: usize| {
            mix(
                (self.start[i] - self.start[1]).magnitude(),
                (self.end[i] - self.end[1]).magnitude(),
                t,
            )
        };
        let (s, c) = mix(self.angles[0], self.angles[1], t).sin_cos();
        [
            ca + rot.rotate_vec(axis) * length(0),
            ca,
            ca + rot.rotate_vec(axis * c + perpendicular * s) * length(2),
        ]
    }
}

fn movable(step: usize) -> bool {
    // Steps place N, CA, C in order; placing CA measures omega about C-N.
    step % 3 != 1
}

// A reverse sweep keeps all unvisited pivot axes stationary. Rotate only the
// endpoint markers until the full chain is reconstructed from updated torsions.
fn ccd_sweep(steps: &mut [BondStep], chain: &[Point], target: Triple) {
    let mut end = end_frame(chain);
    for i in (0..steps.len()).rev().filter(|&i| movable(i)) {
        let origin = chain[i + 1];
        let axis = (chain[i + 2] - origin).to_normalized();
        let mut cosine = 0.0;
        let mut sine = 0.0;
        for (&p, q) in end.iter().zip(target) {
            let p = p - origin;
            let q = q - origin;
            cosine += (p - axis * p.dot(axis)).dot(q);
            sine += axis.cross(p).dot(q);
        }
        let turn = sine
            .atan2(cosine)
            .clamp(-MAX_TORSION_STEP, MAX_TORSION_STEP);
        steps[i].torsion += turn;
        let rotation = Quaternion::from_axis_angle(axis, turn);
        for p in &mut end {
            *p = origin + rotation.rotate_vec(*p - origin);
        }
    }
}

// Simultaneous damped torsion corrections accelerate the slow tail of CCD when
// translation is nearly correct but the three end markers still need rotation.
fn coupled_correction(
    steps: &mut [BondStep],
    chain: &[Point],
    target: Triple,
) -> Result<(), String> {
    let end = end_frame(chain);
    let columns: Vec<_> = (0..steps.len())
        .filter(|&i| movable(i))
        .map(|i| {
            let origin = chain[i + 1];
            let axis = (chain[i + 2] - origin).to_normalized();
            (i, end.map(|point| axis.cross(point - origin)))
        })
        .collect();
    let dot = |a: Triple, b: Triple| a.into_iter().zip(b).map(|(x, y)| x.dot(y)).sum::<f64>();
    let residual = std::array::from_fn(|j| target[j] - end[j]);
    // Conjugate gradients solves (JJᵀ + λI)x = residual in nine dimensions.
    let mut solution = [Point::new_zero(); 3];
    let mut r = residual;
    let mut direction = r;
    let mut rr = dot(r, r);
    for _ in 0..18 {
        if rr < 1e-20 {
            break;
        }
        let mut product = direction.map(|d| d * 1e-5);
        for &(_, column) in &columns {
            let scale = dot(column, direction);
            for j in 0..3 {
                product[j] += column[j] * scale;
            }
        }
        let alpha = rr / dot(direction, product);
        for j in 0..3 {
            solution[j] += direction[j] * alpha;
            r[j] -= product[j] * alpha;
        }
        let next_rr = dot(r, r);
        direction = std::array::from_fn(|j| r[j] + direction[j] * (next_rr / rr));
        rr = next_rr;
    }
    let updates: Vec<_> = columns
        .iter()
        .map(|&(i, col)| (i, dot(col, solution)))
        .collect();
    let largest = updates.iter().map(|(_, d)| d.abs()).fold(0.0, f64::max);
    let mut scale = (MAX_TORSION_STEP / largest).min(1.);
    let initial = error(end, target);
    let root = [chain[0], chain[1], chain[2]];
    for _ in 0..5 {
        for &(i, d) in &updates {
            steps[i].torsion += d * scale;
        }
        if error(end_frame(&build(root, steps)?), target) < initial {
            break;
        }
        for &(i, d) in &updates {
            steps[i].torsion -= d * scale;
        }
        scale *= 0.5;
    }
    Ok(())
}

/// Interpolates a continuous peptide between two flank frames.
#[derive(Debug)]
pub struct LoopPath {
    left: Flank,
    right: Flank,
    target: Vec<[Vec3; 3]>,
    geometry: Vec<(BondStep, BondStep)>,
    last_t: f64,
    steps: Vec<BondStep>,
    frame: Vec<[Vec3; 3]>,
}

impl LoopPath {
    /// Prepares a backbone path including both flanking residues.
    ///
    /// Residues must follow covalent order. Each triple contains N, CA and C.
    ///
    /// # Errors
    /// Returns an error for incomplete or degenerate geometry, incompatible
    /// fixed flanks or a transition that changes a peptide's cis/trans class.
    pub fn new(
        source: &[[Vec3; 3]],
        target: &[[Vec3; 3]],
        moving_flanks: bool,
    ) -> Result<Self, String> {
        if source.len() != target.len() || source.len() < 3 {
            return Err("Loop requires matching backbone triples for two flanks and at least one interior residue".into());
        }
        let flatten = |r: &[[Vec3; 3]]| {
            r.iter()
                .flatten()
                .copied()
                .map(Point::from)
                .collect::<Vec<_>>()
        };
        let a = flatten(source);
        let b = flatten(target);
        let flank = |p: Triple, q: Triple| {
            let distance = error(p, q);
            if !moving_flanks && distance > FIXED_TOLERANCE {
                return Err(format!("Fixed loop flank differs by {distance:.5} Å; align both flanks or specify moving flanks"));
            }
            Flank::new(p, if moving_flanks { q } else { p })
        };
        let left = flank([a[0], a[1], a[2]], [b[0], b[1], b[2]])?;
        let right = if moving_flanks {
            // Interpolate relative to the left flank. A global rigid rotation
            // must carry both flanks together instead of shortening the loop.
            let local_end = end_frame(&b)
                .map(|p| left.start[1] + left.rotation.inverse().rotate_vec(p - left.end[1]));
            Flank::new(end_frame(&a), local_end)?
        } else {
            flank(end_frame(&a), end_frame(&b))?
        };
        let mut geometry = Vec::with_capacity(a.len() - 3);
        for (i, (s, t)) in a.windows(4).zip(b.windows(4)).enumerate() {
            let start = BondStep::measure(s[0], s[1], s[2], s[3])?;
            let end = BondStep::measure(t[0], t[1], t[2], t[3])?;
            if !movable(i) && (start.torsion.abs() < FRAC_PI_2) != (end.torsion.abs() < FRAC_PI_2) {
                return Err(format!(
                    "Unsupported cis/trans change at loop peptide bond {}",
                    i / 3 + 1
                ));
            }
            geometry.push((start, end));
        }
        let steps = geometry.iter().map(|(s, _)| *s).collect();
        Ok(Self {
            left,
            right,
            target: target.to_vec(),
            geometry,
            last_t: 0.,
            steps,
            frame: source.to_vec(),
        })
    }

    fn advance(&mut self, t: f64) -> Result<(), String> {
        let root = self.left.at(t);
        let orientation = Quaternion::new_identity()
            .slerp(self.left.rotation, t)
            .to_normalized();
        let target = self
            .right
            .at(t)
            .map(|p| root[1] + orientation.rotate_vec(p - self.left.start[1]));
        let blend = (t - self.last_t) / (1.0 - self.last_t);
        let mut steps: Vec<_> = self
            .geometry
            .iter()
            .zip(&self.steps)
            .map(|(&(a, b), prev)| {
                // Continue the last closed solution toward the chosen target-angle branch.
                let end_angle = a.torsion + wrapped(b.torsion - a.torsion);
                BondStep {
                    length: mix(a.length, b.length, t),
                    angle: mix(a.angle, b.angle, t),
                    torsion: mix(prev.torsion, end_angle, blend),
                }
            })
            .collect();
        for _ in 0..96 {
            let mut chain = build(root, &steps)?;
            let deviation = error(end_frame(&chain), target);
            if deviation <= CLOSURE_TOLERANCE {
                if steps
                    .iter()
                    .zip(&self.steps)
                    .any(|(a, b)| wrapped(a.torsion - b.torsion).abs() > MAX_TORSION_STEP)
                {
                    return Err(format!(
                        "Loop closure would switch torsion branch at t={t:.5}"
                    ));
                }
                // Pin the flank markers to suppress numerical seam drift; the
                // final joining bond changes by at most CLOSURE_TOLERANCE.
                let n = chain.len();
                chain[n - 3..].copy_from_slice(&target);
                self.frame = chain
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|s| [s[0].into(), s[1].into(), s[2].into()])
                    .collect();
                self.steps = steps;
                self.last_t = t;
                return Ok(());
            }
            ccd_sweep(&mut steps, &chain, target);
            let chain = build(root, &steps)?;
            if error(end_frame(&chain), target) > CLOSURE_TOLERANCE {
                coupled_correction(&mut steps, &chain, target)?;
            }
        }
        let deviation = error(end_frame(&build(root, &steps)?), target);
        Err(format!(
            "Loop closure at t={t:.5} failed; worst flank error {deviation:.5} Å"
        ))
    }

    fn subdivide(&mut self, t: f64, depth: usize) -> Result<(), String> {
        match self.advance(t) {
            Ok(()) => Ok(()),
            Err(_) if depth < MAX_BISECTIONS => {
                self.subdivide((t + self.last_t) * 0.5, depth + 1)?;
                self.subdivide(t, depth + 1)
            }
            Err(e) => Err(e),
        }
    }

    /// Returns a closed frame, advancing monotonically from source to target.
    ///
    /// # Errors
    /// Returns an error for out-of-order fractions or unsatisfied closure or
    /// continuity constraints. Discard the path after a failed continuation.
    pub fn frame(&mut self, t: f32) -> Result<Vec<[Vec3; 3]>, String> {
        let t = f64::from(t);
        if !(self.last_t..=1.).contains(&t) {
            return Err("Loop frame fraction must increase from zero to one".into());
        }
        // Bound internal continuation spacing independently of output frame count.
        while self.last_t < t {
            self.subdivide(t.min(self.last_t + 1. / 32.), 0)?;
        }
        if t == 1. {
            let disagreement = self
                .frame
                .iter()
                .flatten()
                .zip(self.target.iter().flatten())
                .map(|(a, b)| (*a - *b).magnitude())
                .fold(0.0f32, f32::max);
            if disagreement > FIXED_TOLERANCE as f32 {
                return Err(format!(
                    "Closed loop missed target by {disagreement:.5} Å at final frame"
                ));
            }
            return Ok(self.target.clone());
        }
        Ok(self.frame.clone())
    }
}

/// Backbone correspondences in N, CA, C order and atoms carried by their frame.
#[derive(Debug)]
pub struct PeptideResidue {
    pub source: [usize; 3],
    pub target: [usize; 3],
    pub attached: Vec<usize>,
}

/// Peptide residues in covalent order, including both flanks.
#[derive(Debug)]
pub struct PeptideSegment {
    pub residues: Vec<PeptideResidue>,
    pub fixed: Vec<usize>,
    pub moving_flanks: bool,
}

impl PeptideSegment {
    pub(super) fn path(&self, source: &[Vec3], target: &[Vec3]) -> Result<LoopPath, String> {
        if self.fixed.iter().any(|&i| i >= source.len())
            || self.residues.iter().any(|r| {
                r.source
                    .iter()
                    .chain(&r.attached)
                    .any(|&i| i >= source.len())
                    || r.target.iter().any(|&i| i >= target.len())
            })
        {
            return Err("Invalid peptide attachment indices".into());
        }
        let (from, to): (Vec<_>, Vec<_>) = self
            .residues
            .iter()
            .map(|r| (r.source.map(|i| source[i]), r.target.map(|i| target[i])))
            .unzip();
        LoopPath::new(&from, &to, self.moving_flanks)
    }

    pub(super) fn apply(
        &self,
        path: &mut LoopPath,
        source: &[Vec3],
        coords: &mut [Vec3],
        t: f32,
    ) -> Result<(), String> {
        for (residue, goal) in self.residues.iter().zip(path.frame(t)?) {
            let original = residue.source.map(|i| coords[i]);
            let from = basis(original)?;
            let to = basis(goal)?;
            for &i in &residue.attached {
                let offset = coords[i] - original[1];
                coords[i] = goal[1]
                    + to[0] * offset.dot(from[0])
                    + to[1] * offset.dot(from[1])
                    + to[2] * offset.dot(from[2]);
            }
            for (&i, point) in residue.source.iter().zip(goal) {
                coords[i] = point;
            }
        }
        for &i in &self.fixed {
            coords[i] = source[i];
        }
        Ok(())
    }
}

fn basis([n, ca, c]: [Vec3; 3]) -> Result<[Vec3; 3], String> {
    let x = c - ca;
    let z = x.cross(n - ca);
    if x.magnitude_squared() < 1e-12 || z.magnitude_squared() < 1e-12 {
        return Err("degenerate N–CA–C geometry during closure".into());
    }
    let x = x.to_normalized();
    let z = z.to_normalized();
    Ok([x, z.cross(x), z])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peptide() -> Vec<[Vec3; 3]> {
        let root = [
            Point::new(0., 0., 0.),
            Point::new(1.46, 0., 0.),
            Point::new(2.0, 1.43, 0.),
        ];
        let steps: Vec<_> = (0..18)
            .map(|i| {
                let (length, angle, torsion): (f64, f64, f64) = match i % 3 {
                    0 => (1.33, 116., -40.),
                    1 => (1.46, 122., 179.),
                    _ => (1.53, 111., -70.),
                };
                BondStep {
                    length,
                    angle: angle.to_radians(),
                    torsion: torsion.to_radians(),
                }
            })
            .collect();
        build(root, &steps)
            .unwrap()
            .as_chunks::<3>()
            .0
            .iter()
            .map(|r| [r[0].into(), r[1].into(), r[2].into()])
            .collect()
    }

    fn max_distance(a: &[[Vec3; 3]], b: &[[Vec3; 3]]) -> f32 {
        a.iter()
            .flatten()
            .zip(b.iter().flatten())
            .map(|(a, b)| (*a - *b).magnitude())
            .fold(0., f32::max)
    }

    #[test]
    fn closes_each_frame_of_a_crankshaft_move() {
        let source = peptide();
        let mut target = source.clone();
        // Turn all atoms between two interior CA pivots around their common
        // line. This independently constructs two closed loops of equal bond lengths.
        let origin = Point::from(source[1][1]);
        let rotation =
            Quaternion::from_axis_angle((Point::from(source[5][1]) - origin).to_normalized(), 0.7);
        for p in target.iter_mut().flatten().skip(5).take(11) {
            *p = (origin + rotation.rotate_vec(Point::from(*p) - origin)).into();
        }
        assert!(max_distance(&source, &target) > 1.0);
        let mut path = LoopPath::new(&source, &target, false).unwrap();
        let mut previous = path.frame(0.).unwrap();
        for i in 1..=32 {
            let frame = path.frame(i as f32 / 32.).unwrap();
            for end in [0, source.len() - 1] {
                assert!(max_distance(&frame[end..=end], &source[end..=end]) < 1e-5);
            }
            let chain: Vec<_> = frame.iter().flatten().copied().collect();
            let reference: Vec<_> = source.iter().flatten().copied().collect();
            for (a, b) in chain.windows(2).zip(reference.windows(2)) {
                assert!(((a[0] - a[1]).magnitude() - (b[0] - b[1]).magnitude()).abs() < 0.0001);
            }
            assert!(max_distance(&previous, &frame) < 0.5);
            previous = frame;
        }
        assert_eq!(previous, target);
    }

    #[test]
    fn interpolates_the_measured_length_of_a_peptide_bond() {
        let source = peptide();
        let mut target = source.clone();
        let carbon = source[2][2];
        let nitrogen = source[3][0];
        let direction = (nitrogen - carbon).to_normalized();
        target[3][0] += direction * 0.03;
        let mut path = LoopPath::new(&source, &target, false).unwrap();
        for i in 0..=8 {
            let t = i as f32 / 8.;
            let frame = path.frame(t).unwrap();
            let length = (frame[3][0] - frame[2][2]).magnitude();
            let expected = (nitrogen - carbon).magnitude() + 0.03 * t;
            assert!((length - expected).abs() < 0.0001);
        }
    }

    #[test]
    fn moving_flanks_follow_a_common_rigid_turn() {
        let source = peptide();
        let ca = Point::from(source[0][1]);
        let delta = Point::new(-1., 2., -0.5);
        let rotate = |t: f64| {
            let r = Quaternion::from_axis_angle(Point::new(0., 0., 1.), 1.8 * t);
            source
                .iter()
                .map(|row| row.map(|p| (ca + delta * t + r.rotate_vec(Point::from(p) - ca)).into()))
                .collect::<Vec<[Vec3; 3]>>()
        };
        let target = rotate(1.);
        assert!(LoopPath::new(&source, &target, false)
            .unwrap_err()
            .contains("flank"));
        let mut path = LoopPath::new(&source, &target, true).unwrap();
        assert!(max_distance(&path.frame(0.5).unwrap(), &rotate(0.5)) < 0.0001);
        assert!(path.frame(0.25).is_err());
        assert_eq!(path.frame(1.).unwrap(), target);
    }

    #[test]
    fn rejects_degenerate_geometry_and_cis_trans_switch() {
        let source = peptide();
        let mut bad = source.clone();
        bad[2][1] = bad[2][0];
        assert!(LoopPath::new(&source, &bad, false).is_err());
        let n = Point::from(source[3][0]);
        let axis = (n - Point::from(source[2][2])).to_normalized();
        let flip = Quaternion::from_axis_angle(axis, PI);
        let mut cis = source.clone();
        for p in cis.iter_mut().flatten().skip(3 * 3 + 1) {
            *p = (n + flip.rotate_vec(Point::from(*p) - n)).into();
        }
        assert!(LoopPath::new(&source, &cis, true)
            .unwrap_err()
            .contains("cis/trans"));
    }
}
