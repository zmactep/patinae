//! Spatial hash grid for efficient neighbor queries
//!
//! Used by bond generation, H-bond detection, and other distance-based algorithms.

use ahash::AHashMap;
use lin_alg::f32::Vec3;

/// Smallest cell edge; finer cells only add hash entries without pruning more pairs.
const MIN_CELL_SIZE: f32 = 1.0e-3;

/// Simple spatial hash grid for efficient neighbor queries
///
/// Divides 3D space into uniform cubic cells. Each cell stores indices of
/// points that fall within it. Neighbor queries check the 3×3×3 neighborhood
/// of cells around the query point, guaranteeing all points within `cell_size`
/// distance are found.
///
/// Any cell size and coordinate are accepted without panicking. Cell sizes
/// below `MIN_CELL_SIZE`, including zero, use that minimum; non-finite sizes
/// place every point in one cell. Cell keys saturate at the `i32` range.
pub struct SpatialGrid {
    cells: AHashMap<(i32, i32, i32), Vec<usize>>,
    cell_size: f32,
}

impl SpatialGrid {
    pub fn with_capacity(cell_size: f32, expected_atoms: usize) -> Self {
        let cell_size = if cell_size.is_finite() {
            cell_size.max(MIN_CELL_SIZE)
        } else {
            f32::MAX
        };
        Self {
            cells: AHashMap::with_capacity(expected_atoms),
            cell_size,
        }
    }

    fn cell_key(&self, pos: Vec3) -> (i32, i32, i32) {
        // `as` saturates at the i32 range and maps NaN to zero.
        (
            (pos.x / self.cell_size).floor() as i32,
            (pos.y / self.cell_size).floor() as i32,
            (pos.z / self.cell_size).floor() as i32,
        )
    }

    pub fn insert(&mut self, pos: Vec3, idx: usize) {
        let key = self.cell_key(pos);
        self.cells.entry(key).or_default().push(idx);
    }

    /// Visits each cell of the 3×3×3 neighborhood once, stopping when `visit` returns true.
    ///
    /// Offsets wrap at the i32 range, so edge cells stay distinct and never overflow.
    #[inline]
    fn visit_neighborhood(&self, pos: Vec3, mut visit: impl FnMut(&[usize]) -> bool) -> bool {
        let (cx, cy, cz) = self.cell_key(pos);
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let key = (
                        cx.wrapping_add(dx),
                        cy.wrapping_add(dy),
                        cz.wrapping_add(dz),
                    );
                    if let Some(indices) = self.cells.get(&key) {
                        if visit(indices) {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    /// Iterate over all indices in the 3×3×3 neighborhood of the given position
    pub fn query_neighbors(&self, pos: Vec3, out: &mut Vec<usize>) {
        out.clear();
        self.visit_neighborhood(pos, |indices| {
            out.extend_from_slice(indices);
            false
        });
    }

    /// Returns whether `hit` accepts any index in the 3×3×3 neighborhood of `pos`.
    ///
    /// Candidates are visited without allocation; the search stops at the first hit.
    pub fn any_neighbor(&self, pos: Vec3, mut hit: impl FnMut(usize) -> bool) -> bool {
        self.visit_neighborhood(pos, |indices| indices.iter().any(|&idx| hit(idx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_insert_and_query() {
        let mut grid = SpatialGrid::with_capacity(2.0, 10);
        grid.insert(Vec3::new(0.0, 0.0, 0.0), 0);
        grid.insert(Vec3::new(1.0, 0.0, 0.0), 1);
        grid.insert(Vec3::new(0.0, 1.0, 0.0), 2);

        let mut neighbors = Vec::new();
        grid.query_neighbors(Vec3::new(0.5, 0.5, 0.0), &mut neighbors);
        neighbors.sort();

        assert_eq!(neighbors, vec![0, 1, 2]);
    }

    #[test]
    fn test_query_no_neighbors() {
        let mut grid = SpatialGrid::with_capacity(1.0, 10);
        grid.insert(Vec3::new(0.0, 0.0, 0.0), 0);

        let mut neighbors = Vec::new();
        // Query far away — outside 3x3x3 neighborhood
        grid.query_neighbors(Vec3::new(100.0, 100.0, 100.0), &mut neighbors);

        assert!(neighbors.is_empty());
    }

    #[test]
    fn test_all_atoms_same_cell() {
        let mut grid = SpatialGrid::with_capacity(10.0, 5);
        for i in 0..5 {
            grid.insert(Vec3::new(0.1 * i as f32, 0.0, 0.0), i);
        }

        let mut neighbors = Vec::new();
        grid.query_neighbors(Vec3::new(0.0, 0.0, 0.0), &mut neighbors);
        neighbors.sort();

        assert_eq!(neighbors, vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn test_negative_coordinates() {
        let mut grid = SpatialGrid::with_capacity(2.0, 4);
        grid.insert(Vec3::new(-1.0, -1.0, -1.0), 0);
        grid.insert(Vec3::new(1.0, 1.0, 1.0), 1);

        let mut neighbors = Vec::new();
        grid.query_neighbors(Vec3::new(0.0, 0.0, 0.0), &mut neighbors);
        neighbors.sort();

        assert_eq!(neighbors, vec![0, 1]);
    }
}

#[test]
fn degenerate_cells_and_extreme_coordinates_do_not_panic_or_duplicate() {
    for cell in [0.0, -1.0, f32::NAN, f32::INFINITY, 1.0e-30] {
        let mut grid = SpatialGrid::with_capacity(cell, 0);
        grid.insert(Vec3::new(1.0, 2.0, 3.0), 0);
        grid.insert(Vec3::new(f32::MAX, -f32::MAX, f32::NAN), 1);
        let mut neighbors = Vec::new();
        grid.query_neighbors(Vec3::new(1.0, 2.0, 3.0), &mut neighbors);
        assert!(neighbors.contains(&0), "cell size {cell}");
        grid.query_neighbors(Vec3::new(f32::MAX, -f32::MAX, f32::NAN), &mut neighbors);
        assert_eq!(neighbors.iter().filter(|&&idx| idx == 1).count(), 1);
    }
}

#[test]
fn any_neighbor_stops_at_first_hit() {
    let mut grid = SpatialGrid::with_capacity(1.0, 0);
    for idx in 0..4 {
        grid.insert(Vec3::new(0.0, 0.0, 0.0), idx);
    }
    let mut visited = 0;
    assert!(grid.any_neighbor(Vec3::new(0.1, 0.0, 0.0), |_| {
        visited += 1;
        true
    }));
    assert_eq!(visited, 1);
    assert!(!grid.any_neighbor(Vec3::new(50.0, 0.0, 0.0), |_| true));
}
