//! Spatial index for fixed-radius neighbor queries.

use ahash::AHashMap;
use lin_alg::f32::Vec3;

/// Smallest cell edge used for degenerate or very small search radii.
const MIN_CELL_SIZE: f32 = 1.0e-3;

type Column = (i32, i32);

/// Maps an (x, y) column to a slot in the offset table.
#[derive(Debug)]
enum Columns {
    Dense {
        origin: Column,
        width: usize,
        height: usize,
    },
    Sparse(AHashMap<Column, usize>),
}

impl Columns {
    fn new(keys: &[(Column, i32)]) -> Self {
        let (mut x0, mut y0) = (i32::MAX, i32::MAX);
        let (mut x1, mut y1) = (i32::MIN, i32::MIN);
        for &((x, y), _) in keys {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
        let width = (x1.abs_diff(x0) as usize).saturating_add(1);
        let height = (y1.abs_diff(y0) as usize).saturating_add(1);
        // Direct addressing costs at most one offset per point, even when the
        // full 3D bounding box contains many more cells than points.
        if width.saturating_mul(height) <= keys.len() {
            return Self::Dense {
                origin: (x0, y0),
                width,
                height,
            };
        }
        let mut occupied: Vec<_> = keys.iter().map(|&(xy, _)| xy).collect();
        occupied.sort_unstable();
        occupied.dedup();
        let mut index = AHashMap::with_capacity(occupied.len());
        index.extend(occupied.into_iter().enumerate().map(|(i, xy)| (xy, i)));
        Self::Sparse(index)
    }

    fn len(&self) -> usize {
        match self {
            Self::Dense { width, height, .. } => width * height,
            Self::Sparse(index) => index.len(),
        }
    }

    #[inline]
    fn slot(&self, (x, y): Column) -> Option<usize> {
        match self {
            Self::Dense {
                origin: (x0, y0),
                width,
                height,
            } => {
                let x = x.wrapping_sub(*x0) as u32 as usize;
                let y = y.wrapping_sub(*y0) as u32 as usize;
                (x < *width && y < *height).then(|| x * height + y)
            }
            Self::Sparse(index) => index.get(&(x, y)).copied(),
        }
    }
}

/// Groups points by (x, y) column and orders them by z cell.
///
/// A query visits the 3×3×3 neighborhood in x, y, z order, preserving input
/// order within a cell. Callers apply their own exact distance test.
#[derive(Debug)]
pub struct SpatialGrid {
    cell_size: f32,
    columns: Columns,
    offsets: Vec<usize>,
    // Positions span all copies or states in the input and can exceed AtomIndex.
    entries: Vec<(i32, usize)>,
}

fn cell_key(pos: Vec3, cell_size: f32) -> (Column, i32) {
    // Float casts saturate at the i32 limits and map NaN to zero.
    (
        (
            (pos.x / cell_size).floor() as i32,
            (pos.y / cell_size).floor() as i32,
        ),
        (pos.z / cell_size).floor() as i32,
    )
}

impl SpatialGrid {
    /// Indexes points by input position, using the search radius as the cell edge.
    ///
    /// Small or negative sizes use the minimum edge. Non-finite sizes use
    /// `f32::MAX`. Queries always cover just the adjacent cells and the center.
    pub fn new(cell_size: f32, points: impl IntoIterator<Item = Vec3>) -> Self {
        let cell_size = if cell_size.is_finite() {
            cell_size.max(MIN_CELL_SIZE)
        } else {
            f32::MAX
        };
        let keys: Vec<_> = points.into_iter().map(|p| cell_key(p, cell_size)).collect();
        let columns = Columns::new(&keys);
        let slot = |xy| columns.slot(xy).expect("input column is indexed");
        let mut offsets = vec![0; columns.len() + 1];
        for &(xy, _) in &keys {
            offsets[slot(xy)] += 1;
        }
        // Prefix sums give each column's end. Filling backwards turns those
        // cursors into starting offsets and leaves the final sentinel intact.
        for i in 1..offsets.len() {
            offsets[i] += offsets[i - 1];
        }
        let mut entries = vec![(0, 0); keys.len()];
        for (i, (xy, z)) in keys.into_iter().enumerate().rev() {
            let cursor = &mut offsets[slot(xy)];
            *cursor -= 1;
            entries[*cursor] = (z, i);
        }
        for pair in offsets.windows(2) {
            entries[pair[0]..pair[1]].sort_unstable();
        }
        Self {
            cell_size,
            columns,
            offsets,
            entries,
        }
    }

    /// Replaces `out` with the indices in the 3×3×3 neighborhood of `pos`.
    pub fn query_neighbors(&self, pos: Vec3, out: &mut Vec<usize>) {
        out.clear();
        self.any_neighbor(pos, |index| {
            out.push(index);
            false
        });
    }

    /// Visits candidate indices in query order, stopping at the first hit.
    #[inline]
    pub fn any_neighbor(&self, pos: Vec3, mut hit: impl FnMut(usize) -> bool) -> bool {
        let ((cx, cy), cz) = cell_key(pos, self.cell_size);
        let first = cz.wrapping_sub(1);
        let last = cz.wrapping_add(1);
        for dx in -1..=1 {
            for dy in -1..=1 {
                let key = (cx.wrapping_add(dx), cy.wrapping_add(dy));
                let Some(i) = self.columns.slot(key) else {
                    continue;
                };
                let column = &self.entries[self.offsets[i]..self.offsets[i + 1]];
                let start = column.partition_point(|&(z, _)| z < first);
                // At either i32 limit the neighborhood continues at the other end.
                let mut visit = |entries: &[(i32, usize)], end| {
                    entries
                        .iter()
                        .take_while(|&&(z, _)| z <= end)
                        .any(|&(_, i)| hit(i))
                };
                if first <= last {
                    if visit(&column[start..], last) {
                        return true;
                    }
                } else if visit(&column[start..], i32::MAX) || visit(column, last) {
                    return true;
                }
            }
        }
        false
    }
}

#[test]
fn empty_grid_clears_previous_results() {
    let grid = SpatialGrid::new(1.0, []);
    let point = Vec3::new(0.0, 0.0, 0.0);
    let mut out = vec![42];
    grid.query_neighbors(point, &mut out);
    assert!(out.is_empty());
    assert!(!grid.any_neighbor(point, |_| true));
}

#[test]
fn single_point_is_found_only_in_its_neighborhood() {
    let point = Vec3::new(-1.0, -1.0, -1.0);
    let grid = SpatialGrid::new(2.0, [point]);
    let mut out = Vec::new();
    grid.query_neighbors(point, &mut out);
    assert_eq!(out, [0]);
    assert!(grid.any_neighbor(Vec3::new(0.0, 0.0, 0.0), |i| i == 0));
    grid.query_neighbors(Vec3::new(100.0, 100.0, 100.0), &mut out);
    assert!(out.is_empty());
}

#[test]
fn cell_boundaries_preserve_xyz_then_input_order() {
    let points = [
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(0.0, 0.0, 0.9),
        Vec3::new(-1.0, 1.0, 1.0),
        Vec3::new(-1.01, 0.0, 0.0),
        Vec3::new(0.0, 0.0, -0.01),
        Vec3::new(0.0, -1.0, 1.0),
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(0.0, 0.0, 1.0),
        Vec3::new(2.0, 0.0, 0.0),
    ];
    let grid = SpatialGrid::new(1.0, points);
    let origin = Vec3::new(0.0, 0.0, 0.0);
    let mut out = Vec::new();
    grid.query_neighbors(origin, &mut out);
    assert_eq!(out, [2, 5, 4, 1, 6, 7, 0]);
    let mut seen = Vec::new();
    assert!(grid.any_neighbor(origin, |idx| {
        seen.push(idx);
        idx == 6
    }));
    assert_eq!(seen, out[..5]);
}

#[test]
fn distant_outlier_does_not_change_neighbors_in_dense_columns() {
    let origin = Vec3::new(0.0, 0.0, 0.0);
    let points = [
        Vec3::new(1.0, 0.0, -1.0),
        Vec3::new(0.0, -1.0, 1.0),
        Vec3::new(1.0, 0.0, -2.0),
        Vec3::new(0.0, -1.0, -1.0),
        Vec3::new(0.0, -1.0, -1.0),
        Vec3::new(f32::MAX, f32::MIN, 0.0),
    ];
    let mut out = Vec::new();
    for input in [&points[..5], &points[..]] {
        let grid = SpatialGrid::new(1.0, input.iter().copied());
        grid.query_neighbors(origin, &mut out);
        assert_eq!(out, [3, 4, 1, 0]);
    }
}

#[test]
fn radius_larger_than_one_cell_still_checks_only_adjacent_cells() {
    let points = [Vec3::new(0.0, 0.0, 1.9), Vec3::new(0.0, 0.0, 2.0)];
    let origin = Vec3::new(0.0, 0.0, 0.0);
    let mut out = Vec::new();
    SpatialGrid::new(1.0, points).query_neighbors(origin, &mut out);
    assert_eq!(out, [0]);
    // Callers use the full search radius as the cell size.
    let radius = 3.0;
    SpatialGrid::new(radius, points).query_neighbors(origin, &mut out);
    assert_eq!(out, [0, 1]);
}

#[test]
fn extreme_cell_neighbors_wrap_in_offset_order() {
    let low = Vec3::new(0.0, 0.0, f32::MIN);
    let high = Vec3::new(0.0, 0.0, f32::MAX);
    let grid = SpatialGrid::new(1.0, [low, high]);
    let mut out = Vec::new();
    for pos in [low, high] {
        grid.query_neighbors(pos, &mut out);
        assert_eq!(out, [1, 0]);
    }
}

#[test]
fn degenerate_cells_and_extreme_coordinates_do_not_panic_or_duplicate() {
    for cell in [0.0, -1.0, f32::NAN, f32::INFINITY, 1.0e-30] {
        let point = Vec3::new(1.0, 2.0, 3.0);
        let extreme = Vec3::new(f32::MAX, -f32::MAX, f32::NAN);
        let grid = SpatialGrid::new(cell, [point, extreme]);
        let mut neighbors = Vec::new();
        grid.query_neighbors(point, &mut neighbors);
        assert!(neighbors.contains(&0), "cell size {cell}");
        grid.query_neighbors(extreme, &mut neighbors);
        assert_eq!(neighbors.iter().filter(|&&idx| idx == 1).count(), 1);
    }
}

#[test]
fn points_in_one_cell_keep_their_order_and_stop_at_first_hit() {
    let point = Vec3::new(0.0, 0.0, 0.0);
    let grid = SpatialGrid::new(1.0, [point; 5]);
    let mut out = Vec::new();
    grid.query_neighbors(point, &mut out);
    assert_eq!(out, [0, 1, 2, 3, 4]);
    let mut visited = 0;
    assert!(grid.any_neighbor(Vec3::new(0.1, 0.0, 0.0), |_| {
        visited += 1;
        true
    }));
    assert_eq!(visited, 1);
    assert!(!grid.any_neighbor(Vec3::new(50.0, 0.0, 0.0), |_| true));
}
