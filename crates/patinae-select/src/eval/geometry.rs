//! World-space queries across rows and state coordinates for a single context.

use std::borrow::Borrow;

use super::{EvalContext, Masks, Rows, SelectionResult};
use patinae_mol::{AtomIndex, CoordSet};

use lin_alg::f32::Vec3;
use patinae_mol::spatial::SpatialGrid;

use crate::error::{EvalError, EvalResult};

/// State coordinates of a context's molecules, addressed by flattened atom index.
pub(super) struct StateCoords<'c> {
    parts: Vec<(std::ops::Range<usize>, Option<&'c CoordSet>)>,
}

impl<'c> StateCoords<'c> {
    pub(super) fn new(ctx: &'c EvalContext) -> Self {
        let parts = ctx
            .molecules_with_offsets()
            .map(|(mol, offset)| {
                (
                    offset..offset + mol.atom_count(),
                    mol.get_coord_set(ctx.effective_state(mol)),
                )
            })
            .collect();
        Self { parts }
    }

    pub(super) fn get(&self, atom: AtomIndex) -> Option<Vec3> {
        let global = atom.as_usize();
        let (range, coords) = self
            .parts
            .iter()
            .find(|(range, _)| range.contains(&global))?;
        coords
            .as_ref()?
            .get_atom_coord(AtomIndex::from(global - range.start))
    }
}

impl<'r, 'a, R, C> Rows<'r, R, C>
where
    R: Borrow<EvalContext<'a>>,
    C: Fn(usize, AtomIndex) -> Option<Vec3>,
{
    fn position(&self, row: usize, atom: usize) -> Option<Vec3> {
        (self.coord)(row, AtomIndex::from(atom))
    }

    /// Indexes finite target positions of all rows inside `reach`, if given.
    fn target_index(
        &self,
        sel: &[usize],
        targets: &Masks,
        dist: f32,
        reach: Option<&Bounds>,
    ) -> Option<TargetIndex> {
        let mut points = Vec::new();
        if reach.is_none() {
            points.reserve(targets.iter().map(SelectionResult::count).sum());
        }
        for (&row, mask) in sel.iter().zip(targets) {
            points.extend(
                mask.raw_indices()
                    .filter_map(|atom| self.position(row, atom))
                    .filter(|&point| reach.map_or_else(|| is_finite(point), |b| b.contains(point))),
            );
        }
        TargetIndex::new(points, dist)
    }

    /// Query atoms within `dist` of any target.
    ///
    /// The smaller side decides the work: with fewer queries than targets, only
    /// targets inside the queries' reach enter the index, so a sparse query
    /// against many copies indexes only the copies near it.
    fn near(&self, sel: &[usize], dist: f32, queries: &Masks, targets: &Masks) -> Masks {
        let mut selected = self.empty(sel);
        let query_count: usize = queries.iter().map(SelectionResult::count).sum();
        if query_count == 0 {
            return selected;
        }
        let reach = if query_count < targets.iter().map(SelectionResult::count).sum() {
            let mut bounds = Bounds::empty();
            for (&row, query) in sel.iter().zip(queries) {
                for atom in query.raw_indices() {
                    if let Some(point) = self.position(row, atom) {
                        bounds.include(point);
                    }
                }
            }
            if bounds.is_empty() {
                return selected;
            }
            Some(bounds.grown(dist))
        } else {
            None
        };
        let Some(index) = self.target_index(sel, targets, dist, reach.as_ref()) else {
            return selected;
        };
        for ((&row, query), mask) in sel.iter().zip(queries).zip(selected.iter_mut()) {
            for atom in query.raw_indices() {
                if self.position(row, atom).is_some_and(|p| index.reaches(p)) {
                    mask.set_index(atom);
                }
            }
        }
        selected
    }

    /// Physical atoms outside the targets within `dist` of any target.
    pub(super) fn around(&self, sel: &[usize], dist: f32, targets: &Masks) -> Masks {
        let candidates: Masks = sel
            .iter()
            .zip(targets)
            .map(|(&row, target)| {
                let mut candidates = self.physical(row);
                candidates.subtract(target);
                candidates
            })
            .collect();
        self.near(sel, dist, &candidates, targets)
    }

    /// Source atoms within `dist` of any target.
    pub(super) fn within(
        &self,
        sel: &[usize],
        dist: f32,
        sources: &Masks,
        targets: &Masks,
    ) -> Masks {
        let mut selected = Vec::with_capacity(sel.len());
        let mut rest = Vec::with_capacity(sel.len());
        for ((&row, source), target) in sel.iter().zip(sources).zip(targets) {
            // A positioned atom of both operands lies at zero distance from itself.
            let mut hits = SelectionResult::new(source.atom_count());
            for atom in source.intersection_indices(target) {
                if self.position(row, atom).is_some_and(is_finite) {
                    hits.set_index(atom);
                }
            }
            selected.push(hits);
            rest.push(source.difference(target));
        }
        for (mask, near) in selected
            .iter_mut()
            .zip(self.near(sel, dist, &rest, targets))
        {
            mask.union_with(&near);
        }
        selected
    }

    pub(super) fn coordinate(&self, sel: &[usize], accept: impl Fn(Vec3) -> bool) -> Masks {
        let mut selected = self.empty(sel);
        for (&row, mask) in sel.iter().zip(selected.iter_mut()) {
            self.for_each_physical(row, |atom| {
                if self.position(row, atom).is_some_and(&accept) {
                    mask.set_index(atom);
                }
            });
        }
        selected
    }
}

/// Rejects radii that cannot describe a closed ball.
pub(super) fn checked_distance(dist: f32) -> EvalResult<f32> {
    if dist.is_finite() && dist >= 0.0 {
        Ok(dist)
    } else {
        Err(EvalError::InvalidDistance(dist))
    }
}

/// Whether a position can lie within a finite radius of another position.
fn is_finite(point: Vec3) -> bool {
    point.x.is_finite() && point.y.is_finite() && point.z.is_finite()
}

/// Axis-aligned box of finite positions; empty until a position is included.
#[derive(Clone, Copy)]
struct Bounds {
    lower: Vec3,
    upper: Vec3,
}

impl Bounds {
    fn empty() -> Self {
        Self {
            lower: Vec3::new(f32::INFINITY, f32::INFINITY, f32::INFINITY),
            upper: Vec3::new(f32::NEG_INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY),
        }
    }

    /// Extends the box to `point`; non-finite positions are ignored.
    fn include(&mut self, point: Vec3) {
        if is_finite(point) {
            self.lower = Vec3::new(
                self.lower.x.min(point.x),
                self.lower.y.min(point.y),
                self.lower.z.min(point.z),
            );
            self.upper = Vec3::new(
                self.upper.x.max(point.x),
                self.upper.y.max(point.y),
                self.upper.z.max(point.z),
            );
        }
    }

    fn is_empty(&self) -> bool {
        self.lower.x > self.upper.x
    }

    /// The box of positions within `dist` of this box along each axis.
    fn grown(self, dist: f32) -> Self {
        let margin = Vec3::new(dist, dist, dist);
        Self {
            lower: self.lower - margin,
            upper: self.upper + margin,
        }
    }

    /// Whether `point` lies in the closed box; false for non-finite positions.
    fn contains(&self, point: Vec3) -> bool {
        (self.lower.x..=self.upper.x).contains(&point.x)
            && (self.lower.y..=self.upper.y).contains(&point.y)
            && (self.lower.z..=self.upper.z).contains(&point.z)
    }

    /// Number of grid cells of edge `cell` the box touches, saturating.
    fn cells(&self, cell: f32) -> usize {
        let axis =
            |lower: f32, upper: f32| (f64::from(upper - lower) / f64::from(cell)).floor() + 1.0;
        let cells = axis(self.lower.x, self.upper.x)
            * axis(self.lower.y, self.upper.y)
            * axis(self.lower.z, self.upper.z);
        if cells < usize::MAX as f64 {
            cells as usize
        } else {
            usize::MAX
        }
    }
}

/// Target positions of one distance node, indexed once and queried per source atom.
struct TargetIndex {
    grid: SpatialGrid,
    points: Vec<Vec3>,
    reach: Bounds,
    dist_sq: f32,
}

impl TargetIndex {
    /// Indexes finite target positions, or returns `None` without any.
    ///
    /// A zero radius selects only coincident positions.
    fn new(mut points: Vec<Vec3>, dist: f32) -> Option<Self> {
        points.retain(|&point| is_finite(point));
        let mut bounds = Bounds::empty();
        for &point in &points {
            bounds.include(point);
        }
        if bounds.is_empty() {
            return None;
        }
        // Size the table by occupied cells, not points: dense targets share cells.
        let capacity = points.len().min(bounds.cells(dist.max(1.0e-3)));
        let mut grid = SpatialGrid::with_capacity(dist, capacity);
        for (index, &point) in points.iter().enumerate() {
            grid.insert(point, index);
        }
        Some(Self {
            grid,
            points,
            reach: bounds.grown(dist),
            dist_sq: dist * dist,
        })
    }

    /// Returns whether any target lies within the radius of `point`.
    fn reaches(&self, point: Vec3) -> bool {
        self.reach.contains(point)
            && self.grid.any_neighbor(point, |index| {
                (point - self.points[index]).magnitude_squared() <= self.dist_sq
            })
    }
}

#[test]
fn target_index_handles_zero_radius_and_bounds() {
    let index = TargetIndex::new(vec![Vec3::new(1.0, 2.0, 3.0)], 0.0).unwrap();
    assert!(index.reaches(Vec3::new(1.0, 2.0, 3.0)));
    assert!(!index.reaches(Vec3::new(1.0, 2.0, 3.0001)));
    assert!(TargetIndex::new(Vec::new(), 1.0).is_none());
    assert!(TargetIndex::new(vec![Vec3::new(f32::NAN, 0.0, 0.0)], 1.0).is_none());

    let index = TargetIndex::new(vec![Vec3::new(0.0, 0.0, 0.0)], 2.0).unwrap();
    assert!(index.reaches(Vec3::new(0.0, 2.0, 0.0)));
    assert!(!index.reaches(Vec3::new(1.5, 1.5, 0.0)));
    assert!(!index.reaches(Vec3::new(f32::NAN, 0.0, 0.0)));
    assert!(!index.reaches(Vec3::new(f32::INFINITY, 0.0, 0.0)));
}

#[test]
fn checked_distance_rejects_negative_and_non_finite() {
    assert_eq!(checked_distance(0.0), Ok(0.0));
    for dist in [-0.5, f32::NAN, f32::INFINITY] {
        assert!(matches!(
            checked_distance(dist),
            Err(EvalError::InvalidDistance(_))
        ));
    }
}
