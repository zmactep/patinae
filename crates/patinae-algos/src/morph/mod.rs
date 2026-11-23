//! Coordinate trajectories over matched atoms, rigid fragments and constrained peptide loops.

mod guides;
pub mod internal;
pub mod peptide;

pub use guides::{Guide, GuideSegment};
use internal::InternalPath;
use lin_alg::f32::Vec3;
pub use peptide::{PeptideResidue, PeptideSegment};

/// Geometry for one fixed-topology trajectory. All atom indices are zero-based.
#[derive(Debug)]
pub struct Trajectory<'a> {
    pub source: &'a [Vec3],
    pub target: &'a [Vec3],
    /// One-to-one correspondence between subsets of the source and target atoms.
    pub pairs: &'a [(usize, usize)],
    /// Continuous residue segments for transporting atoms without a direct target.
    pub segments: &'a [GuideSegment],
    /// Source-indexed bonds and their rotatability. None selects Cartesian interpolation.
    pub internal_bonds: Option<Vec<(usize, usize, bool)>>,
    pub peptide: Option<PeptideSegment>,
}

impl Trajectory<'_> {
    /// Emit both endpoint frames and the requested number of intermediate frames.
    ///
    /// # Errors
    /// Returns an error for invalid geometry or unsolved constraints. Callers must
    /// discard earlier frames on failure.
    pub fn generate(mut self, steps: usize, mut emit: impl FnMut(&[Vec3])) -> Result<(), String> {
        let frames = steps.checked_add(2).ok_or("Too many morph states")?;
        let valid_pair = |&(a, b): &(usize, usize)| a < self.source.len() && b < self.target.len();
        if self.pairs.is_empty() || !self.pairs.iter().all(valid_pair) {
            return Err("Missing or invalid morph atom pairs".into());
        }
        let mut seen_source = vec![false; self.source.len()];
        let mut seen_target = vec![false; self.target.len()];
        for &(a, b) in self.pairs {
            if seen_source[a] || seen_target[b] {
                return Err("An atom occurs more than once in the correspondence".into());
            }
            seen_source[a] = true;
            seen_target[b] = true;
        }
        for segment in self.segments {
            if segment.guides.is_empty()
                || segment
                    .residues
                    .iter()
                    .any(|r| r.is_empty() || r.iter().any(|&i| i >= self.source.len()))
                || segment.guides.windows(2).any(|w| w[0].0 >= w[1].0)
                || segment.guides.iter().any(|(i, g)| {
                    *i >= segment.residues.len()
                        || !valid_pair(&g.center)
                        || !g.directions.iter().all(valid_pair)
                })
            {
                return Err("Invalid residue guide segment".into());
            }
        }
        let mut peptide = self
            .peptide
            .as_ref()
            .map(|s| s.path(self.source, self.target).map(|p| (s, p)))
            .transpose()?;
        let internal = self
            .internal_bonds
            .take()
            .map(|bonds| {
                let mut positions = vec![None; self.source.len()];
                let (start, end): (Vec<_>, Vec<_>) = self
                    .pairs
                    .iter()
                    .enumerate()
                    .map(|(k, &(i, j))| {
                        positions[i] = Some(k);
                        (self.source[i], self.target[j])
                    })
                    .unzip();
                let mut matched_bonds = Vec::new();
                for (a, b, rotatable) in bonds {
                    let a = positions.get(a).ok_or("Invalid source bond index")?;
                    let b = positions.get(b).ok_or("Invalid source bond index")?;
                    if let (&Some(i), &Some(j)) = (a, b) {
                        matched_bonds.push((i, j, rotatable));
                    }
                }
                InternalPath::new(&start, &end, &matched_bonds)
            })
            .transpose()?;
        for i in 0..frames {
            let t = (i as f64 / (frames - 1) as f64) as f32;
            let result = self.frame(internal.as_ref(), t).and_then(|mut coords| {
                if let Some((segment, path)) = &mut peptide {
                    segment.apply(path, self.source, &mut coords, t)?;
                }
                if !coords
                    .iter()
                    .all(|p| p.x.is_finite() && p.y.is_finite() && p.z.is_finite())
                {
                    return Err("interpolation produced a non-finite coordinate".into());
                }
                emit(&coords);
                Ok(())
            });
            result.map_err(|err| format!("morph state {}/{}: {err}", i + 1, frames))?;
        }
        Ok(())
    }

    fn frame(&self, internal: Option<&InternalPath>, t: f32) -> Result<Vec<Vec3>, String> {
        if t == 0. {
            return Ok(self.source.to_vec());
        }
        if self.segments.is_empty() {
            let mut coords = self.source.to_vec();
            if let Some(path) = internal {
                for (&(a, _), p) in self.pairs.iter().zip(path.frame(t)?) {
                    coords[a] = p;
                }
            } else {
                for &(a, b) in self.pairs {
                    coords[a] = self.source[a] * (1. - t) + self.target[b] * t;
                }
            }
            return Ok(coords);
        }
        if let Some(path) = internal {
            let mut guides = self.target.to_vec();
            for (&(_, b), p) in self.pairs.iter().zip(path.frame(t)?) {
                guides[b] = p;
            }
            Ok(guides::guided_frame(
                self.segments,
                self.pairs,
                self.source,
                &guides,
                1.,
            ))
        } else {
            Ok(guides::guided_frame(
                self.segments,
                self.pairs,
                self.source,
                self.target,
                t,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_atoms_on_either_side_fail_before_emitting_frames() {
        let coords = [Vec3::new_zero(); 2];
        for pairs in [[(0, 0), (0, 1)], [(0, 1), (1, 1)], [(1, 0), (1, 0)]] {
            let trajectory = Trajectory {
                source: &coords,
                target: &coords,
                pairs: &pairs,
                segments: &[],
                internal_bonds: None,
                peptide: None,
            };
            let error = trajectory
                .generate(1, |_| panic!("emitted an invalid frame"))
                .unwrap_err();
            assert!(error.contains("more than once"), "{error}");
        }
    }
}
