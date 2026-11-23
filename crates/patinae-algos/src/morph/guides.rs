//! Transport unmatched atoms in residue-local reference frames.
use lin_alg::f32::{Quaternion, Vec3};
type Pair = (usize, usize);

#[derive(Debug)]
pub struct Guide {
    pub center: Pair,
    pub directions: Vec<Pair>,
}

#[derive(Debug)]
pub struct GuideSegment {
    pub residues: Vec<Vec<usize>>,
    pub guides: Vec<(usize, Guide)>,
}

fn rotation(a: Vec3, b: Vec3, second: Option<(Vec3, Vec3)>) -> Quaternion {
    const SMALL: f32 = 1e-5;
    if a.magnitude() < SMALL || b.magnitude() < SMALL {
        return Quaternion::new_identity();
    }
    let a = a.to_normalized();
    let b = b.to_normalized();
    let swing = if a.dot(b) < -1.0 + 1e-6 {
        let ref_axis = if a.x.abs() < 0.8 {
            Vec3::new(1., 0., 0.)
        } else {
            Vec3::new(0., 1., 0.)
        };
        Quaternion::from_axis_angle(a.cross(ref_axis).to_normalized(), std::f32::consts::PI)
    } else {
        Quaternion::from_unit_vecs(a, b)
    };
    let Some((v, w)) = second else {
        return swing;
    };
    let v = swing.rotate_vec(v);
    let v = v - b * v.dot(b);
    let w = w - b * w.dot(b);
    if v.magnitude() < SMALL || w.magnitude() < SMALL {
        return swing;
    }
    let angle = b.dot(v.cross(w)).atan2(v.dot(w));
    (Quaternion::from_axis_angle(b, angle) * swing).to_normalized()
}

struct Motion {
    origin: Vec3,
    dest: Vec3,
    rotation: Quaternion,
}

impl Motion {
    fn apply(&self, point: Vec3) -> Vec3 {
        self.dest + self.rotation.rotate_vec(point - self.origin)
    }
}

impl Guide {
    fn motion(&self, source: &[Vec3], target: &[Vec3], t: f32) -> Motion {
        let (i, j) = self.center;
        let (s, d) = (source[i], target[j]);
        let mut dirs = self
            .directions
            .iter()
            .map(|&(u, v)| (source[u] - s, target[v] - d));
        let turn = match dirs.next() {
            Some((a, b)) => rotation(a, b, dirs.next()),
            None => Quaternion::new_identity(),
        };
        Motion {
            origin: s,
            dest: s * (1. - t) + d * t,
            rotation: Quaternion::new_identity().slerp(turn, t).to_normalized(),
        }
    }
}

pub(super) fn guided_frame(
    segments: &[GuideSegment],
    pairs: &[Pair],
    source: &[Vec3],
    target: &[Vec3],
    t: f32,
) -> Vec<Vec3> {
    if t == 0. {
        return source.to_vec();
    }
    let mut out = source.to_vec();
    for segment in segments {
        let motions: Vec<_> = segment
            .guides
            .iter()
            .map(|(k, g)| (*k, g.motion(source, target, t)))
            .collect();
        let mut next = 0;
        for (k, atoms) in segment.residues.iter().enumerate() {
            while next < motions.len() && motions[next].0 < k {
                next += 1;
            }
            let right = motions.get(next);
            let left = next.checked_sub(1).map(|i| &motions[i]);
            if let (Some((l, a)), Some((r, b))) = (left, right) {
                if *r != k {
                    let weight = (k - *l) as f32 / (*r - *l) as f32;
                    let origin = source[atoms[0]];
                    let dest = a.apply(origin) * (1. - weight) + b.apply(origin) * weight;
                    let turn = a.rotation.slerp(b.rotation, weight).to_normalized();
                    for &i in atoms {
                        out[i] = dest + turn.rotate_vec(source[i] - origin);
                    }
                    continue;
                }
            }
            let (_, motion) = right.or(left).expect("every segment has a guide");
            for &i in atoms {
                out[i] = motion.apply(source[i]);
            }
        }
    }
    for &(i, j) in pairs {
        out[i] = if t == 1. {
            target[j]
        } else {
            source[i] * (1. - t) + target[j] * t
        };
    }
    out
}
